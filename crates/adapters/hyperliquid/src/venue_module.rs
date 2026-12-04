//! 构造 Hyperliquid 的产品端口，将账户诊断转换为统一的发现结果。
//! 每次创建独立实例，管线和私有任务由应用监督。

use crate::{
    HyperliquidConnectionDiagnostics, HyperliquidConnectionDiagnosticsAdapter,
    HyperliquidCredentials, HyperliquidFuturesAccountAdapter, HyperliquidFuturesOrderAdapter,
    HyperliquidSpotAccountAdapter, HyperliquidSpotOrderAdapter,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, MarketType, Venue};
use arb_ports::venue_module::{DiscoveryErrorMessage, exchange_code, safe_exchange_message};
use arb_ports::{
    AccountDataError, MarketDataAdapter, PairCatalogPort,
    venue_module::{
        AccountFactoryContext, AccountPorts, AccountWalletEquityKind, CredentialField,
        CredentialSchema, DiscoveryError, ExecutionContext, ExecutionPorts, MarketDataContext,
        ProductCapabilities, ProductModule, VenueCredentials, VenueModule,
    },
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;

static SCHEMA: CredentialSchema = CredentialSchema {
    profile: arb_ports::venue_module::CredentialProfile::Hyperliquid,
    fields: &[
        CredentialField {
            name: "api_private_key",
            secret: true,
            optional: false,
        },
        CredentialField {
            name: "subaccount",
            secret: false,
            optional: true,
        },
    ],
};

fn credentials(values: &VenueCredentials) -> HyperliquidCredentials {
    // A missing key is handled by the signer credential validator.
    HyperliquidCredentials::new(
        values.get("api_private_key").unwrap_or_default().to_owned(),
        true,
    )
}

pub struct HyperliquidVenueModule;
pub static MODULE: HyperliquidVenueModule = HyperliquidVenueModule;

#[async_trait]
impl VenueModule for HyperliquidVenueModule {
    fn venue(&self) -> Venue {
        Venue::Hyperliquid
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort> {
        Arc::new(crate::HyperliquidPairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        &[&Product::Futures, &Product::Spot]
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        let diagnostics = diagnostics(values).await?;
        Ok(discovery(diagnostics))
    }

    fn account_error_message(&self, error: &AccountDataError) -> Option<DiscoveryErrorMessage> {
        Some(match error {
            AccountDataError::Rejected { code, message, .. }
                if code.starts_with("hyperliquid_") =>
            {
                let guidance = match code.as_str() {
                    "hyperliquid_account_mismatch" => {
                        "账户地址不是该私钥对应的主账户，也不是该主账户的子账户；不要填写 API Wallet 地址。"
                    }
                    "hyperliquid_agent_expired" => {
                        "API Wallet 授权已经过期，请在 Hyperliquid 重新生成并授权新的 API Wallet。"
                    }
                    "hyperliquid_unapproved_key" => {
                        "私钥派生地址不是有效的已授权 API Wallet，且该直签地址没有可用账户余额。"
                    }
                    "hyperliquid_invalid_signer_role" => {
                        "填写的私钥属于子账户或 vault；请使用主账户授权的 API Wallet 私钥。"
                    }
                    "hyperliquid_role_data_missing" => {
                        "交易所返回的 API Wallet owner 信息不完整，请确认 Wallet 仍在 API 页面中有效。"
                    }
                    _ => "请核对主账户/子账户地址与 API Wallet 私钥的归属关系。",
                };
                DiscoveryErrorMessage::unprocessable(
                    "hyperliquid_wallet_relationship_invalid",
                    format!(
                        "Hyperliquid API Wallet 与账户关系检查失败（{}）：{}。{}",
                        exchange_code(code),
                        safe_exchange_message(message),
                        guidance
                    ),
                )
            }
            _ => return None,
        })
    }

    async fn wallet_equity(
        &self,
        values: &VenueCredentials,
        account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        match (profile, kind) {
            (_, AccountWalletEquityKind::OnChain) => {
                HyperliquidConnectionDiagnosticsAdapter::new(
                    credentials(values),
                    account_id.to_owned(),
                )?
                .onchain_wallet_equity(account_id)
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
        Venue::Hyperliquid
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Futures => MarketType::Futures,
            Self::Spot => MarketType::Spot,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Futures => "Hyperliquid Futures",
            Self::Spot => "Hyperliquid Spot",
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
        true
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
        ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError> {
        Ok(Some(match self {
            Self::Spot => AccountPorts::from_adapter(HyperliquidSpotAccountAdapter::new(
                &credentials(values),
                ctx.account_id.to_owned(),
            )?),
            Self::Futures => AccountPorts::from_adapter(HyperliquidFuturesAccountAdapter::new(
                &credentials(values),
                ctx.account_id.to_owned(),
            )?),
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        _ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let diagnostics = diagnostics(values).await?;
        let mut credentials =
            credentials(values).with_account_address(diagnostics.exchange_account_id);
        if let Some(vault_address) = diagnostics.vault_address {
            credentials = credentials.with_vault_address(vault_address);
        }
        Ok(match self {
            Self::Spot => {
                let adapter = HyperliquidSpotOrderAdapter::initialize(credentials)
                    .await
                    .map_err(AccountDataError::from)?;
                Some(ExecutionPorts::from_adapter(adapter))
            }
            Self::Futures => {
                let adapter = HyperliquidFuturesOrderAdapter::initialize(credentials)
                    .await
                    .map_err(AccountDataError::from)?;
                Some(ExecutionPorts::from_adapter(adapter))
            }
        })
    }
}

async fn diagnostics(
    values: &VenueCredentials,
) -> Result<HyperliquidConnectionDiagnostics, AccountDataError> {
    HyperliquidConnectionDiagnosticsAdapter::new(
        credentials(values),
        // An empty selection lets diagnostics resolve the signer account.
        values.get("subaccount").unwrap_or_default().to_owned(),
    )?
    .diagnose()
    .await
}

fn discovery(diagnostics: HyperliquidConnectionDiagnostics) -> AccountDiscovery {
    let mut discovery = AccountDiscovery::standard(vec![MarketType::Futures, MarketType::Spot]);
    discovery.exchange_account_id = Some(diagnostics.exchange_account_id);
    discovery
}
