//! 应用的静态 Venue 工厂注册表。按运行期产品身份查找构造器，供各装配入口调用。
//! 注册表不管理运行实例、账户发现重试或交易执行。

use arb_domain::{MarketType, Venue};
use arb_ports::venue_module::{ProductModule, VenueModule};

// Preserve startup ordering: Binance's larger catalog goes last.
static VENUE_MODULES: &[&dyn VenueModule] = &[
    &adapter_okx::MODULE,
    &adapter_bybit::MODULE,
    &adapter_bitget::MODULE,
    &adapter_gate::MODULE,
    &adapter_gate::CROSS_EX_MODULE,
    &adapter_hyperliquid::MODULE,
    &adapter_kraken::MODULE,
    &adapter_aster::MODULE,
    &adapter_binance::MODULE,
];

pub(crate) fn pair_catalog_adapters() -> Vec<std::sync::Arc<dyn arb_ports::PairCatalogPort>> {
    VENUE_MODULES
        .iter()
        .map(|module| module.pair_catalog())
        .collect()
}

pub(crate) fn venue_module(venue: Venue) -> Option<&'static dyn VenueModule> {
    VENUE_MODULES
        .iter()
        .copied()
        .find(|module| module.venue() == venue)
}

pub(crate) fn product_module(
    venue: Venue,
    market: MarketType,
) -> Option<&'static dyn ProductModule> {
    venue_module(venue)?
        .products()
        .iter()
        .copied()
        .find(|product| product.venue() == venue && product.market_type() == market)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::architecture_contract::PIPELINES;
    use arb_engine_core::account_discovery::SUPPORTED_ACCOUNT_ROUTES;
    use arb_ports::account_repository::runtime_product_identity;
    use std::collections::HashSet;

    #[test]
    fn registered_market_data_matches_pipeline_specs() {
        let mut identities = HashSet::new();
        let mut venues = HashSet::new();
        for module in VENUE_MODULES {
            assert!(
                venues.insert(module.venue()),
                "duplicate venue {:?}",
                module.venue()
            );
            for product in module.products() {
                assert_eq!(product.venue(), module.venue());
                let route = (product.venue(), product.market_type());
                assert!(identities.insert(route), "duplicate product {route:?}");
                if product.capabilities().market_data {
                    assert!(
                        PIPELINES.iter().any(|spec| {
                            (spec.venue, spec.market_type) == route
                                && spec.runtime_name == product.runtime_name()
                        }),
                        "missing spec for {route:?}"
                    );
                }
            }
        }
        for spec in &PIPELINES {
            let product = product_module(spec.venue, spec.market_type)
                .unwrap_or_else(|| panic!("missing market-data factory for {}", spec.runtime_name));
            assert!(product.capabilities().market_data);
            assert_eq!(product.runtime_name(), spec.runtime_name);
        }
    }

    #[test]
    fn registered_schemas_project_the_persisted_credentials() {
        let secrets = arb_ports::account_repository::AccountSecrets {
            api_key: "key".into(),
            api_secret: "secret".into(),
            passphrase: Some("passphrase".into()),
            futures_api_key: Some("futures-key".into()),
            futures_api_secret: Some("futures-secret".into()),
        };
        for module in VENUE_MODULES {
            let schema = module.credential_schema();
            let credentials = secrets.venue_credentials(schema);
            for field in schema.fields {
                let expected = match field.name {
                    "api_key" | "subaccount" => "key",
                    "api_secret" | "api_private_key" => "secret",
                    "passphrase" => "passphrase",
                    "futures_api_key" => "futures-key",
                    "futures_api_secret" => "futures-secret",
                    name => panic!("unknown persisted credential {name}"),
                };
                assert_eq!(credentials.get(field.name), Some(expected));
            }
            assert_eq!(
                credentials.get("futures_api_key").is_some(),
                module.venue() == Venue::Kraken
            );
            assert_eq!(
                credentials.get("passphrase").is_some(),
                matches!(module.venue(), Venue::Okx | Venue::Bitget)
            );
            assert_eq!(
                credentials.get("api_private_key").is_some(),
                matches!(module.venue(), Venue::Aster | Venue::Hyperliquid)
            );
        }
        let mut secrets = secrets;
        secrets.api_key.clear();
        let hyperliquid = venue_module(Venue::Hyperliquid).unwrap();
        let credentials = secrets.venue_credentials(hyperliquid.credential_schema());
        assert_eq!(credentials.get("subaccount"), None);
        assert_eq!(credentials.get("api_private_key"), Some("secret"));
    }

    #[tokio::test]
    async fn registered_public_account_routes_have_private_factories() {
        use arb_domain::AccountWalletProfile;
        use arb_ports::account_repository::AccountSecrets;
        use arb_ports::venue_module::AccountFactoryContext;
        use std::sync::Arc;

        let _ = rustls::crypto::ring::default_provider().install_default();
        for route in SUPPORTED_ACCOUNT_ROUTES {
            assert!(venue_module(route.venue).is_some());
            let (venue, market) = runtime_product_identity(route.venue, route.market_type);
            let module = venue_module(venue).unwrap();
            let product = product_module(venue, market)
                .unwrap_or_else(|| panic!("missing account factory for {venue:?}/{market:?}"));
            let capabilities = product.capabilities();
            assert!(capabilities.account && capabilities.execution);

            // Public test scalar and fixture credentials only construct clients. They stay offline.
            let api_secret = if matches!(venue, Venue::Aster | Venue::Hyperliquid) {
                format!("0x{:064x}", 1)
            } else {
                "c2VjcmV0".into()
            };
            let secrets = AccountSecrets {
                api_key: "fixture-key".into(),
                api_secret,
                passphrase: Some("fixture-passphrase".into()),
                futures_api_key: Some("fixture-futures-key".into()),
                futures_api_secret: Some("c2VjcmV0".into()),
            };
            let account = product
                .account(
                    &secrets.venue_credentials(module.credential_schema()),
                    AccountFactoryContext {
                        account_id: "0x0000000000000000000000000000000000000001",
                        wallet_profile: AccountWalletProfile::Standard,
                        metadata: &[],
                    },
                )
                .await
                .unwrap_or_else(|error| panic!("{venue:?}/{market:?}: {error}"))
                .unwrap();
            assert_eq!(
                Arc::as_ptr(&account.snapshot).cast::<()>(),
                Arc::as_ptr(&account.stream).cast::<()>()
            );
        }
    }

    #[tokio::test]
    async fn crossex_spot_execution_factory_provides_namespaced_cash_assets() {
        use arb_domain::AccountWalletProfile;
        use arb_ports::venue_module::{
            AccountFactoryContext, ExecutionContext, ExecutionPurpose, VenueCredentials,
        };

        let _ = rustls::crypto::ring::default_provider().install_default();
        let ports = product_module(Venue::GateCrossEx, MarketType::Spot)
            .unwrap()
            .execution(
                &VenueCredentials::new([
                    ("api_key", "fixture-key".into()),
                    ("api_secret", "fixture-secret".into()),
                ]),
                ExecutionContext {
                    account: AccountFactoryContext {
                        account_id: "cross-fixture",
                        wallet_profile: AccountWalletProfile::Standard,
                        metadata: &[],
                    },
                    instruments: &[],
                    purpose: ExecutionPurpose::Trading,
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ports
                .prepare
                .cash_balance_asset("BINANCE_SPOT_BTC_USDT", "USDT")
                .as_deref(),
            Some("BINANCE:USDT")
        );
    }

    #[test]
    fn okx_invalid_timestamp_is_not_reported_as_a_permission_problem() {
        let error = arb_engine_core::account_discovery::account_error_message(
            venue_module,
            Venue::Okx,
            arb_ports::AccountDataError::Rejected {
                status: 401,
                code: "50112".into(),
                message: "Invalid OK-ACCESS-TIMESTAMP".into(),
            },
        );
        assert_eq!(error.code, "exchange_timestamp_invalid");
        assert!(error.message.contains("UTC 毫秒格式"));
        assert!(!error.message.contains("白名单"));
    }

    #[test]
    fn hyperliquid_discovery_errors_identify_the_actual_wallet_problem() {
        let mismatch = arb_engine_core::account_discovery::account_error_message(
            venue_module,
            Venue::Hyperliquid,
            arb_ports::AccountDataError::Rejected {
                status: 200,
                code: "hyperliquid_account_mismatch".into(),
                message: "requested address is not a sub-account".into(),
            },
        );
        assert_eq!(mismatch.code, "hyperliquid_wallet_relationship_invalid");
        assert!(mismatch.message.contains("不要填写 API Wallet 地址"));

        let expired = arb_engine_core::account_discovery::account_error_message(
            venue_module,
            Venue::Hyperliquid,
            arb_ports::AccountDataError::Rejected {
                status: 200,
                code: "hyperliquid_agent_expired".into(),
                message: "authorization expired".into(),
            },
        );
        assert!(expired.message.contains("重新生成并授权"));

        let unapproved = arb_engine_core::account_discovery::account_error_message(
            venue_module,
            Venue::Hyperliquid,
            arb_ports::AccountDataError::Rejected {
                status: 200,
                code: "hyperliquid_unapproved_key".into(),
                message: "no supported balance".into(),
            },
        );
        assert!(unapproved.message.contains("不是有效的已授权 API Wallet"));
    }
}
