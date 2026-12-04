//! 构造 Bybit 的产品端口，将账户诊断转换为统一的发现结果。
//! 每次创建独立实例，管线和私有任务由应用监督。

use crate::{
    BybitConnectionDiagnostics, BybitConnectionDiagnosticsAdapter, BybitCredentials,
    BybitCrossMarginAccountAdapter, BybitFuturesAccountAdapter, BybitFuturesOrderAdapter,
    BybitSpotAccountAdapter, BybitSpotOrderAdapter,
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

static SCHEMA: CredentialSchema = CredentialSchema::KEY_SECRET;

fn credentials(values: &VenueCredentials) -> BybitCredentials {
    BybitCredentials::new(
        values.get("api_key").unwrap_or_default().to_owned(),
        values.get("api_secret").unwrap_or_default().to_owned(),
    )
}

pub struct BybitVenueModule;
pub static MODULE: BybitVenueModule = BybitVenueModule;

#[async_trait]
impl VenueModule for BybitVenueModule {
    fn venue(&self) -> Venue {
        Venue::Bybit
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort> {
        Arc::new(crate::BybitPairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        &[&Product::Futures, &Product::Spot, &Product::CrossMargin]
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        let diagnostics = BybitConnectionDiagnosticsAdapter::new(credentials(values))?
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
            (_, AccountWalletEquityKind::Unified) => {
                BybitConnectionDiagnosticsAdapter::new(credentials(values))?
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
    CrossMargin,
}

#[async_trait]
impl ProductModule for Product {
    fn venue(&self) -> Venue {
        Venue::Bybit
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Futures => MarketType::Futures,
            Self::Spot => MarketType::Spot,
            Self::CrossMargin => MarketType::CrossMargin,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Futures => "Bybit Futures",
            Self::Spot => "Bybit Spot",
            Self::CrossMargin => "Bybit Cross Margin",
        }
    }

    fn capabilities(&self) -> ProductCapabilities {
        ProductCapabilities {
            market_data: matches!(self, Self::Futures | Self::Spot),
            account: true,
            execution: matches!(self, Self::Spot | Self::Futures),
        }
    }

    fn public_account_product(&self) -> bool {
        matches!(self, Self::Spot | Self::Futures)
    }

    fn account_startup_without_public_metadata(&self) -> bool {
        matches!(self, Self::Spot | Self::CrossMargin)
    }

    fn market_data(&self, ctx: MarketDataContext) -> Option<Arc<dyn MarketDataAdapter>> {
        Some(match self {
            Self::Futures => Arc::new(crate::new_futures_market_data_adapter(ctx.status)),
            Self::Spot => Arc::new(crate::new_spot_market_data_adapter(ctx.status)),
            Self::CrossMargin => return None,
        })
    }

    async fn account(
        &self,
        values: &VenueCredentials,
        _ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError> {
        let credentials = credentials(values);
        Ok(Some(match self {
            Self::Spot => AccountPorts::from_adapter(BybitSpotAccountAdapter::new(credentials)?),
            Self::CrossMargin => {
                AccountPorts::from_adapter(BybitCrossMarginAccountAdapter::new(credentials)?)
            }
            Self::Futures => {
                AccountPorts::from_adapter(BybitFuturesAccountAdapter::new(credentials)?)
            }
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let credentials = credentials(values);
        let recovery_only = ctx.purpose == arb_ports::venue_module::ExecutionPurpose::Recovery;
        Ok(match self {
            Self::Spot => Some(ExecutionPorts::from_adapter(
                BybitSpotOrderAdapter::new(credentials).map_err(AccountDataError::from)?,
            )),
            Self::Futures => {
                let adapter = BybitFuturesOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?
                    .initialize(if recovery_only { &[] } else { ctx.instruments })
                    .await
                    .map_err(AccountDataError::from)?;
                Some(ExecutionPorts::from_adapter(adapter))
            }
            Self::CrossMargin => None,
        })
    }
}

fn discovery(diagnostics: BybitConnectionDiagnostics) -> Result<AccountDiscovery, DiscoveryError> {
    if diagnostics.read_only {
        return Err(DiscoveryError::Permission { code: "bybit_read_only_key", message: ("Bybit API Key 验证成功，但它是只读 Key。arbitern 的账户初始化要求开启 Contract/Derivatives 或 Spot 交易权限。").into(), exchange_account_id: diagnostics.exchange_account_id });
    }
    let markets = bybit_markets_from_diagnostics(&diagnostics);
    if markets.is_empty() {
        return Err(DiscoveryError::Permission { code: "bybit_no_supported_products", message: ("Bybit API Key 验证成功，但没有发现 ContractTrade、Derivatives 或 Spot 交易权限。请在 Bybit API 管理中至少启用一个需要的产品。").into(), exchange_account_id: diagnostics.exchange_account_id });
    }
    let mut discovery =
        AccountDiscovery::standard(markets).with_funds_permission(diagnostics.withdraw_enabled);
    discovery.exchange_account_id = Some(diagnostics.exchange_account_id);
    Ok(discovery)
}

fn bybit_markets_from_diagnostics(diagnostics: &BybitConnectionDiagnostics) -> Vec<MarketType> {
    // arbitern 只把 query-api 的 Contract/Derivatives 映射为 Futures，把 Spot 映射为 Spot；
    // 不额外调用 spot-margin endpoint，也不从共享权限猜一个 Cross Margin 产品。
    let mut markets = Vec::new();
    if diagnostics.contract_trade || diagnostics.derivatives_trade {
        // 币本位 inverse 合约明确不在当前产品范围内，因此 Bybit 的共享合约权限只发现 linear 路由。
        markets.push(MarketType::Futures);
    }
    if diagnostics.spot_trade {
        markets.push(MarketType::Spot);
    }
    markets
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bybit_contract_permission_discovers_only_linear_products() {
        let markets = bybit_markets_from_diagnostics(&crate::BybitConnectionDiagnostics {
            exchange_account_id: "42".into(),
            read_only: false,
            contract_trade: true,
            derivatives_trade: false,
            spot_trade: false,
            withdraw_enabled: false,
        });
        assert_eq!(markets, vec![MarketType::Futures]);
    }

    #[test]
    fn bybit_spot_permission_does_not_invent_a_margin_product() {
        let markets = bybit_markets_from_diagnostics(&crate::BybitConnectionDiagnostics {
            exchange_account_id: "42".into(),
            read_only: false,
            contract_trade: false,
            derivatives_trade: false,
            spot_trade: true,
            withdraw_enabled: false,
        });
        assert_eq!(markets, vec![MarketType::Spot]);
    }
}
