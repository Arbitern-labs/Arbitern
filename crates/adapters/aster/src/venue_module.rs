//! Aster 的构造期装配入口，按产品创建独立的公开行情、私有账户和执行端口。
//! Venue 工厂把诊断结果映射为统一账户发现。协议、运行监督和订单路由由各自的模块负责。

use crate::{
    AsterConnectionDiagnostics, AsterConnectionDiagnosticsAdapter, AsterCredentials,
    AsterFuturesAccountAdapter, AsterFuturesMarketDataAdapter, AsterFuturesOrderAdapter,
    AsterSpotAccountAdapter, AsterSpotMarketDataAdapter, AsterSpotOrderAdapter,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, MarketType, Venue};
use arb_ports::venue_module::{DiscoveryErrorMessage, exchange_code, safe_exchange_message};
use arb_ports::{
    AccountDataError, MarketDataAdapter,
    venue_module::{
        AccountFactoryContext, AccountPorts, AccountWalletEquityKind, CredentialField,
        CredentialSchema, DiscoveryError, ExecutionContext, ExecutionPorts, ExecutionPurpose,
        MarketDataContext, ProductCapabilities, ProductModule, VenueCredentials, VenueModule,
    },
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;

pub struct AsterVenueModule;

pub static MODULE: AsterVenueModule = AsterVenueModule;

static SCHEMA: CredentialSchema = CredentialSchema {
    profile: arb_ports::venue_module::CredentialProfile::Aster,
    fields: &[CredentialField {
        name: "api_private_key",
        secret: true,
        optional: false,
    }],
};

static PRODUCTS: &[&dyn ProductModule] = &[&AsterProduct::Futures, &AsterProduct::Spot];

fn credentials(values: &VenueCredentials) -> Result<AsterCredentials, AccountDataError> {
    AsterCredentials::new(
        values
            .get(SCHEMA.fields[0].name)
            .unwrap_or_default()
            .to_owned(),
    )
}

fn discovery(diagnostics: AsterConnectionDiagnostics) -> AccountDiscovery {
    let mut discovery = AccountDiscovery::standard(vec![MarketType::Futures, MarketType::Spot]);
    discovery.exchange_account_id = Some(diagnostics.exchange_account_id);
    discovery
}

#[async_trait]
impl VenueModule for AsterVenueModule {
    fn venue(&self) -> Venue {
        Venue::Aster
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn arb_ports::PairCatalogPort> {
        Arc::new(crate::AsterPairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        PRODUCTS
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        AsterConnectionDiagnosticsAdapter::new(credentials(values)?)?
            .diagnose()
            .await
            .map(discovery)
            .map_err(Into::into)
    }

    fn account_error_message(&self, error: &AccountDataError) -> Option<DiscoveryErrorMessage> {
        Some(match error {
            AccountDataError::Rejected { code, message, .. } => {
                DiscoveryErrorMessage::unprocessable(
                    "aster_wallet_rejected",
                    format!(
                        "Aster API Wallet 验证被拒绝（{}）：{}。请确认填写的是 arbitern 使用的同一个 API Wallet 私钥，并确认该钱包仍被交易账户授权。",
                        exchange_code(code),
                        safe_exchange_message(message)
                    ),
                )
            }
            AccountDataError::Authentication(_) => DiscoveryErrorMessage::unprocessable(
                "aster_private_key_invalid",
                "Aster API Wallet 私钥无法解析或签名：必须是 0x 开头的 32 字节 secp256k1 私钥，且不能包含空格。",
            ),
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
        match kind {
            AccountWalletEquityKind::Futures => {
                AsterConnectionDiagnosticsAdapter::new(credentials(values)?)?
                    .futures_wallet_equity()
                    .await
            }
            AccountWalletEquityKind::Spot => {
                AsterConnectionDiagnosticsAdapter::new(credentials(values)?)?
                    .spot_wallet_equity()
                    .await
            }
            _ => Err(AccountDataError::InvalidRequest(format!(
                "unsupported arbitern wallet equity route {:?}/{profile:?}/{kind:?}",
                self.venue()
            ))),
        }
    }
}

enum AsterProduct {
    Futures,
    Spot,
}

#[async_trait]
impl ProductModule for AsterProduct {
    fn venue(&self) -> Venue {
        Venue::Aster
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Futures => MarketType::Futures,
            Self::Spot => MarketType::Spot,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Futures => "Aster Futures",
            Self::Spot => "Aster Spot",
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
            Self::Futures => Arc::new(AsterFuturesMarketDataAdapter::new(ctx.status)),
            Self::Spot => Arc::new(AsterSpotMarketDataAdapter::new(ctx.status)),
        })
    }

    async fn account(
        &self,
        values: &VenueCredentials,
        _ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError> {
        let credentials = credentials(values)?;
        Ok(Some(match self {
            Self::Futures => {
                AccountPorts::from_adapter(AsterFuturesAccountAdapter::new(credentials)?)
            }
            Self::Spot => AccountPorts::from_adapter(AsterSpotAccountAdapter::new(credentials)?),
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let credentials = credentials(values)?;
        Ok(Some(match self {
            Self::Futures => {
                let adapter = AsterFuturesOrderAdapter::new(credentials)?;
                let adapter = match ctx.purpose {
                    ExecutionPurpose::Trading => adapter.initialize().await?,
                    ExecutionPurpose::Recovery => adapter,
                };
                ExecutionPorts::from_adapter(adapter)
            }
            Self::Spot => {
                let adapter = AsterSpotOrderAdapter::new(credentials)?
                    .initialize()
                    .await?;
                ExecutionPorts::from_adapter(adapter)
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_adapter_testkit::{account_snapshot_request, install_tls_provider, submit_order};
    use arb_ports::OrderExecutionError;
    use tokio::sync::mpsc;

    fn fixture_credentials() -> VenueCredentials {
        // Public test scalar, never used to send a request.
        VenueCredentials::new([("api_private_key", format!("0x{:064x}", 1))])
    }

    fn account_context() -> AccountFactoryContext<'static> {
        AccountFactoryContext {
            account_id: "fixture",
            wallet_profile: AccountWalletProfile::Standard,
            metadata: &[],
        }
    }

    #[tokio::test]
    async fn constructs_public_and_private_ports_for_both_products() {
        install_tls_provider();
        let values = fixture_credentials();
        for product in MODULE.products() {
            let (status, _rx) = mpsc::channel(1);
            let adapter = product
                .market_data(MarketDataContext {
                    status,
                    scan_instruments: None,
                })
                .unwrap();
            assert_eq!(adapter.venue(), product.venue());
            assert_eq!(adapter.market_type(), product.market_type());

            let account = product
                .account(&values, account_context())
                .await
                .unwrap()
                .unwrap();
            let other_market = if product.market_type() == MarketType::Spot {
                MarketType::Futures
            } else {
                MarketType::Spot
            };
            let request = account_snapshot_request(Venue::Aster, other_market);
            assert!(matches!(
                account.snapshot.fetch_snapshot(&request).await,
                Err(AccountDataError::InvalidRequest(message))
                    if message.contains(&format!("{:?}", product.market_type()))
            ));
            assert_eq!(
                Arc::as_ptr(&account.snapshot).cast::<()>(),
                Arc::as_ptr(&account.stream).cast::<()>()
            );
        }
    }

    #[tokio::test]
    async fn futures_recovery_constructs_without_initialization() {
        install_tls_provider();
        let values = fixture_credentials();
        let ports = AsterProduct::Futures
            .execution(
                &values,
                ExecutionContext {
                    account: account_context(),
                    instruments: &[],
                    purpose: ExecutionPurpose::Recovery,
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ports
                .submit
                .submit_order(submit_order(Venue::Aster, MarketType::Spot))
                .await,
            Err(OrderExecutionError::UnsupportedMarket { venue: "aster", .. })
        ));
        let adapter = Arc::as_ptr(&ports.submit).cast::<()>();
        assert_eq!(adapter, Arc::as_ptr(&ports.prepare).cast::<()>());
        assert_eq!(adapter, Arc::as_ptr(&ports.recovery).cast::<()>());
        assert_eq!(adapter, Arc::as_ptr(&ports.history).cast::<()>());
    }

    #[test]
    fn maps_discovered_identity_and_product_order() {
        let credentials = credentials(&fixture_credentials()).unwrap();
        let result = discovery(AsterConnectionDiagnostics {
            exchange_account_id: credentials.address().to_owned(),
        });
        assert_eq!(
            result.exchange_account_id.as_deref(),
            Some("0x7e5f4552091a69125d5dfcb7b8c2659029395bdf")
        );
        assert_eq!(result.markets, [MarketType::Futures, MarketType::Spot]);
        assert_eq!(result.wallet_profile, AccountWalletProfile::Standard);
        assert!(!result.funds_permission_enabled);
    }

    #[test]
    fn credential_debug_redacts_values() {
        assert_eq!(
            format!("{:?}", fixture_credentials()),
            "VenueCredentials([redacted])"
        );
    }
}
