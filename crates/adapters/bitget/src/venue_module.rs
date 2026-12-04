//! 构造 Bitget 的产品端口，将账户诊断转换为统一的发现结果。
//! 每次创建独立实例，管线和私有任务由应用监督。

use crate::{
    BitgetAccountMode, BitgetConnectionDiagnostics, BitgetConnectionDiagnosticsAdapter,
    BitgetCredentials, BitgetFuturesAccountAdapter, BitgetFuturesOrderAdapter,
    BitgetSpotAccountAdapter, BitgetSpotOrderAdapter,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, MarketType, Venue};
use arb_ports::{
    AccountDataError, MarketDataAdapter, PairCatalogPort,
    venue_module::{
        AccountFactoryContext, AccountPorts, AccountWalletEquityKind, CredentialSchema,
        DiscoveryError, ExecutionContext, ExecutionPorts, MarketDataContext, ProductCapabilities,
        ProductModule, VenueCredentials, VenueModule,
    },
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;

static SCHEMA: CredentialSchema = CredentialSchema::KEY_SECRET_PASSPHRASE;

fn credentials(values: &VenueCredentials) -> Result<BitgetCredentials, AccountDataError> {
    Ok(BitgetCredentials::new(
        values.get("api_key").unwrap_or_default().to_owned(),
        values.get("api_secret").unwrap_or_default().to_owned(),
        values
            .get("passphrase")
            .ok_or_else(|| {
                AccountDataError::InvalidRequest("bitget passphrase is required".into())
            })?
            .to_owned(),
    ))
}

pub struct BitgetVenueModule;
pub static MODULE: BitgetVenueModule = BitgetVenueModule;

#[async_trait]
impl VenueModule for BitgetVenueModule {
    fn venue(&self) -> Venue {
        Venue::Bitget
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort> {
        Arc::new(crate::BitgetPairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        &[&Product::Futures, &Product::Spot]
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        let diagnostics = BitgetConnectionDiagnosticsAdapter::new(credentials(values)?)?
            .diagnose()
            .await?;
        discovery(diagnostics)
    }

    async fn wallet_equity(
        &self,
        values: &VenueCredentials,
        _account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        match (profile, kind) {
            (AccountWalletProfile::BitgetClassic, AccountWalletEquityKind::Futures) => {
                BitgetConnectionDiagnosticsAdapter::new(credentials(values)?)?
                    .classic_futures_wallet_equity()
                    .await
            }
            (AccountWalletProfile::BitgetClassic, AccountWalletEquityKind::Spot) => {
                BitgetConnectionDiagnosticsAdapter::new(credentials(values)?)?
                    .classic_spot_wallet_equity()
                    .await
            }
            (AccountWalletProfile::BitgetUnified, AccountWalletEquityKind::Unified) => {
                BitgetConnectionDiagnosticsAdapter::new(credentials(values)?)?
                    .unified_wallet_equity()
                    .await
            }
            _ => Err(AccountDataError::InvalidRequest(format!(
                "unsupported arbitern wallet equity route {:?}/{profile:?}/{kind:?}",
                self.venue()
            ))),
        }
    }
}

enum Product {
    Futures,
    Spot,
}

#[async_trait]
impl ProductModule for Product {
    fn venue(&self) -> Venue {
        Venue::Bitget
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Futures => MarketType::Futures,
            Self::Spot => MarketType::Spot,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Futures => "Bitget Futures",
            Self::Spot => "Bitget Spot",
        }
    }

    fn capabilities(&self) -> ProductCapabilities {
        ProductCapabilities {
            market_data: true,
            account: true,
            execution: true,
        }
    }

    fn public_account_product(&self) -> bool {
        true
    }

    fn account_startup_without_public_metadata(&self) -> bool {
        matches!(self, Self::Spot)
    }

    fn market_data(&self, ctx: MarketDataContext) -> Option<Arc<dyn MarketDataAdapter>> {
        Some(match self {
            Self::Futures => Arc::new(crate::new_futures_market_data_adapter(ctx.status)),
            Self::Spot => Arc::new(crate::new_spot_market_data_adapter(ctx.status)),
        })
    }

    async fn account(
        &self,
        values: &VenueCredentials,
        _ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError> {
        let credentials = credentials(values)?;
        Ok(Some(match self {
            Self::Spot => AccountPorts::from_adapter(BitgetSpotAccountAdapter::new(credentials)?),
            Self::Futures => {
                AccountPorts::from_adapter(BitgetFuturesAccountAdapter::new(credentials)?)
            }
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let credentials = credentials(values)?;
        let recovery_only = ctx.purpose == arb_ports::venue_module::ExecutionPurpose::Recovery;
        Ok(match self {
            Self::Spot => {
                let adapter = BitgetSpotOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?
                    .initialize()
                    .await
                    .map_err(AccountDataError::from)?;
                Some(ExecutionPorts::from_adapter(adapter))
            }
            Self::Futures => {
                let adapter =
                    BitgetFuturesOrderAdapter::new(credentials).map_err(AccountDataError::from)?;
                let adapter = if recovery_only {
                    adapter.initialize_recovery().await
                } else {
                    adapter.initialize(ctx.instruments).await
                }
                .map_err(AccountDataError::from)?;
                Some(ExecutionPorts::from_adapter(adapter))
            }
        })
    }
}

fn discovery(diagnostics: BitgetConnectionDiagnostics) -> Result<AccountDiscovery, DiscoveryError> {
    let mut markets = Vec::new();
    if diagnostics.futures_trade {
        markets.push(MarketType::Futures);
    }
    if diagnostics.spot_trade {
        markets.push(MarketType::Spot);
    }
    if markets.is_empty() {
        let required = match diagnostics.account_mode {
            BitgetAccountMode::Classic => "coow（合约）或 stow（现货）",
            BitgetAccountMode::Unified => "uta_trade",
        };
        return Err(DiscoveryError::Permission {
            code: "bitget_trade_permission_missing",
            message: format!("Bitget API Key 验证成功，但没有 {required} 写权限。"),
            exchange_account_id: diagnostics.exchange_account_id,
        });
    }
    Ok(AccountDiscovery {
        exchange_account_id: Some(diagnostics.exchange_account_id),
        markets,
        wallet_profile: match diagnostics.account_mode {
            BitgetAccountMode::Classic => AccountWalletProfile::BitgetClassic,
            BitgetAccountMode::Unified => AccountWalletProfile::BitgetUnified,
        },
        funds_permission_enabled: diagnostics.withdraw_enabled,
    })
}
