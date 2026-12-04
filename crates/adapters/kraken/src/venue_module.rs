//! 构造 Kraken 的产品端口，将账户诊断转换为统一的发现结果。
//! 每次创建独立实例，管线和私有任务由应用监督。

use crate::{
    KrakenConnectionDiagnostics, KrakenConnectionDiagnosticsAdapter, KrakenCredentials,
    KrakenFuturesAccountAdapter, KrakenFuturesOrderAdapter, KrakenSpotAccountAdapter,
    KrakenSpotOrderAdapter,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, MarketType, Venue};
use arb_ports::venue_module::{DiscoveryErrorMessage, safe_exchange_message};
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

static SCHEMA: CredentialSchema = CredentialSchema::TWO_KEY_PAIRS;

fn credentials(values: &VenueCredentials) -> KrakenCredentials {
    // Each product can be configured independently; the selected product validates its credentials.
    KrakenCredentials::new(
        values.get("api_key").unwrap_or_default().to_owned(),
        values.get("api_secret").unwrap_or_default().to_owned(),
        values.get("futures_api_key").unwrap_or_default().to_owned(),
        values
            .get("futures_api_secret")
            .unwrap_or_default()
            .to_owned(),
    )
}

fn required_credentials(values: &VenueCredentials) -> Result<KrakenCredentials, AccountDataError> {
    if values.get("futures_api_key").is_none() {
        return Err(AccountDataError::InvalidRequest(
            "Kraken futures API key is required".into(),
        ));
    }
    if values.get("futures_api_secret").is_none() {
        return Err(AccountDataError::InvalidRequest(
            "Kraken futures API secret is required".into(),
        ));
    }
    Ok(credentials(values))
}

pub struct KrakenVenueModule;
pub static MODULE: KrakenVenueModule = KrakenVenueModule;

#[async_trait]
impl VenueModule for KrakenVenueModule {
    fn venue(&self) -> Venue {
        Venue::Kraken
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort> {
        Arc::new(crate::KrakenPairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        &[&Product::Futures, &Product::Spot]
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        let diagnostics = KrakenConnectionDiagnosticsAdapter::new(required_credentials(values)?)?
            .diagnose()
            .await?;
        Ok(discovery(diagnostics))
    }

    fn account_error_message(&self, error: &AccountDataError) -> Option<DiscoveryErrorMessage> {
        Some(match error {
            AccountDataError::Rejected { code, message, .. } if code == "kraken_spot" => {
                DiscoveryErrorMessage::unprocessable(
                    "kraken_spot_credentials_rejected",
                    format!(
                        "Kraken 现货 API Key/Secret 验证失败：{}。请检查现货 Key 的 Query Funds 权限和 IP 限制。",
                        safe_exchange_message(message)
                    ),
                )
            }
            AccountDataError::Rejected { code, message, .. } if code == "kraken_futures" => {
                DiscoveryErrorMessage::unprocessable(
                    "kraken_futures_credentials_rejected",
                    format!(
                        "Kraken Futures API Key/Secret 验证失败：{}。请检查期货 Key 的 General API Full Access/只读账户历史权限和 IP 限制。",
                        safe_exchange_message(message)
                    ),
                )
            }
            _ => return None,
        })
    }

    async fn wallet_equity(
        &self,
        values: &VenueCredentials,
        _account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        match (profile, kind) {
            (_, AccountWalletEquityKind::Shared) => {
                KrakenConnectionDiagnosticsAdapter::new(required_credentials(values)?)?
                    .shared_wallet_equity()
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
        Venue::Kraken
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Futures => MarketType::Futures,
            Self::Spot => MarketType::Spot,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Futures => "Kraken Futures",
            Self::Spot => "Kraken Spot",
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
        let credentials = credentials(values);
        Ok(Some(match self {
            Self::Spot => AccountPorts::from_adapter(KrakenSpotAccountAdapter::new(credentials)?),
            Self::Futures => {
                AccountPorts::from_adapter(KrakenFuturesAccountAdapter::new(credentials)?)
            }
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        _ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let credentials = required_credentials(values)?;
        Ok(match self {
            Self::Spot => Some(ExecutionPorts::from_adapter(
                KrakenSpotOrderAdapter::new(credentials).map_err(AccountDataError::from)?,
            )),
            Self::Futures => {
                let adapter = KrakenFuturesOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?
                    .initialize()
                    .await
                    .map_err(AccountDataError::from)?;
                Some(ExecutionPorts::from_adapter(adapter))
            }
        })
    }
}

fn discovery(diagnostics: KrakenConnectionDiagnostics) -> AccountDiscovery {
    let mut discovery = AccountDiscovery::standard(vec![MarketType::Futures, MarketType::Spot]);
    discovery.exchange_account_id = Some(diagnostics.exchange_account_id);
    discovery
}
