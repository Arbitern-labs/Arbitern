//! 通过 Venue 注册表装配账户、权益查询及执行端口。
//!
//! 先从 `MarketStore` 采集产品范围，再构造端口并等待产品初始化。Supervisor 拥有长期任务、
//! 取消和 join；恢复端口不进入实时执行 Registry，协议鉴权与账户诊断由 Adapter 负责。

use crate::account_runtime::AccountExecutionPorts;
use arb_domain::AccountWalletProfile;
use arb_domain::{
    AccountInstrument, AccountInstrumentKey, AccountScope, AccountSnapshotRequest,
    InstrumentMetadata, MarketType, ReferenceData, Venue,
};
use arb_engine_core::MarketStore;
use arb_ports::account_repository::RuntimeAccount;
pub(crate) use arb_ports::venue_module::AccountWalletEquityKind;
use arb_ports::{
    AccountDataError, AccountEventStreamPort, AccountSnapshotPort,
    venue_module::{AccountFactoryContext, AccountPorts, ExecutionContext, ExecutionPurpose},
};
use rust_decimal::Decimal;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum CredentialProfile {
    /// 交易所只需要 API Key + Secret。
    ApiKeySecret,
    /// 交易所还要求独立的 passphrase。
    ApiKeySecretPassphrase,
    /// Hyperliquid 使用钱包私钥签名，并以地址/子账户标识请求。
    Hyperliquid,
    /// Aster 与 `arbitern` 一致只接收一个 EVM API Wallet 私钥。
    Aster,
    /// Kraken Spot/Futures 需要两组独立的 Key/Secret。
    Kraken,
}

impl CredentialProfile {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ApiKeySecret => "api_key_secret",
            Self::ApiKeySecretPassphrase => "api_key_secret_passphrase",
            Self::Hyperliquid => "hyperliquid",
            Self::Aster => "aster",
            Self::Kraken => "kraken",
        }
    }
}

/// 一个可被发现、验证并装配的产品级账户路由。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct SupportedAccountRoute {
    /// 外部交易所身份。
    pub(crate) venue: Venue,
    /// 该身份下允许使用的账户产品。
    pub(crate) market_type: MarketType,
    /// 保存/发现阶段应展示的凭据形状。
    pub(crate) credential_profile: CredentialProfile,
}

macro_rules! route {
    ($venue:expr, $market_type:expr, $credentials:expr) => {
        SupportedAccountRoute {
            venue: $venue,
            market_type: $market_type,
            credential_profile: $credentials,
        }
    };
}

// 该表逐项列出支持的账户 market 注册表；协议兼容别名不进入用户产品面。
pub(crate) const SUPPORTED_ACCOUNT_ROUTES: [SupportedAccountRoute; 20] = [
    route!(
        Venue::Binance,
        MarketType::Spot,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Binance,
        MarketType::UsdmFutures,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Binance,
        MarketType::Stock,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Okx,
        MarketType::Spot,
        CredentialProfile::ApiKeySecretPassphrase
    ),
    route!(
        Venue::Okx,
        MarketType::Swap,
        CredentialProfile::ApiKeySecretPassphrase
    ),
    route!(
        Venue::Bybit,
        MarketType::Spot,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Bybit,
        MarketType::Futures,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Bitget,
        MarketType::Spot,
        CredentialProfile::ApiKeySecretPassphrase
    ),
    route!(
        Venue::Bitget,
        MarketType::Futures,
        CredentialProfile::ApiKeySecretPassphrase
    ),
    route!(
        Venue::Gate,
        MarketType::Spot,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Gate,
        MarketType::Futures,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Gate,
        MarketType::Stock,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Gate,
        MarketType::CrossExFutures,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Gate,
        MarketType::CrossExSpot,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Hyperliquid,
        MarketType::Spot,
        CredentialProfile::Hyperliquid
    ),
    route!(
        Venue::Hyperliquid,
        MarketType::Futures,
        CredentialProfile::Hyperliquid
    ),
    route!(Venue::Aster, MarketType::Futures, CredentialProfile::Aster),
    route!(Venue::Aster, MarketType::Spot, CredentialProfile::Aster),
    route!(Venue::Kraken, MarketType::Spot, CredentialProfile::Kraken),
    route!(
        Venue::Kraken,
        MarketType::Futures,
        CredentialProfile::Kraken
    ),
];

pub(crate) fn supported_account_route(
    venue: Venue,
    market_type: MarketType,
) -> Option<SupportedAccountRoute> {
    // 线性查表虽小但最容易审计，避免通过字符串拼接意外落到错误产品 Adapter。
    SUPPORTED_ACCOUNT_ROUTES
        .iter()
        .copied()
        .find(|route| route.venue == venue && route.market_type == market_type)
}

/// 把账户身份、市场元数据和交易所 Adapter 组合起来的只读验证器。
pub(crate) struct AccountVerifier {
    market_store: Arc<MarketStore>,
}

/// 一个产品运行时所需的快照请求，以及共享同一 Adapter 的两个出站端口。
pub(crate) struct AccountRuntimePorts {
    /// 仅覆盖当前产品的账户身份和 Instrument 请求。
    pub(crate) request: AccountSnapshotRequest,
    /// 初始快照与后续周期性 REST 对账端口。
    pub(crate) snapshot_port: Arc<dyn AccountSnapshotPort>,
    /// 私有账户事件流端口。
    pub(crate) stream_port: Arc<dyn AccountEventStreamPort>,
}

impl AccountRuntimePorts {
    fn from_ports(request: AccountSnapshotRequest, ports: AccountPorts) -> Self {
        Self {
            request,
            snapshot_port: ports.snapshot,
            stream_port: ports.stream,
        }
    }
}

impl AccountVerifier {
    /// 创建绑定 `MarketStore` 的验证器；后者提供产品级账户快照范围。
    pub(crate) const fn new(market_store: Arc<MarketStore>) -> Self {
        Self { market_store }
    }

    /// Uses the wallet family selected by the control API's discovered topology.
    pub(crate) async fn wallet_equity(
        &self,
        account: &RuntimeAccount,
        wallet_profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        let module = crate::venue_registry::venue_module(account.venue).ok_or_else(|| {
            AccountDataError::InvalidRequest(format!(
                "unsupported arbitern wallet equity route {:?}/{wallet_profile:?}/{kind:?}",
                account.venue
            ))
        })?;
        module
            .wallet_equity(
                &account
                    .secrets
                    .venue_credentials(module.credential_schema()),
                &account.account_id,
                wallet_profile,
                kind,
            )
            .await
    }

    pub(crate) async fn market_metadata_ready(&self, account: &RuntimeAccount) -> bool {
        if crate::venue_registry::product_module(account.venue, account.market_type).is_some_and(
            arb_ports::venue_module::ProductModule::account_startup_without_public_metadata,
        ) {
            return true;
        }
        self.market_store
            .snapshot()
            .await
            .into_values()
            .any(|event| {
                matches!(
                    event.as_ref(),
                    ReferenceData::Instrument(metadata)
                        if metadata.venue == account.venue
                            && metadata.market_type == account.market_type
                )
            })
    }

    pub(crate) async fn build_runtime(
        &self,
        account: &RuntimeAccount,
    ) -> Result<AccountRuntimePorts, AccountDataError> {
        let Some(product) =
            crate::venue_registry::product_module(account.venue, account.market_type)
        else {
            return unsupported(account);
        };
        let (request, metadata) = self.runtime_context(account).await;
        let ports = product
            .account(
                &registered_credentials(account),
                account_factory_context(account, &metadata),
            )
            .await?;
        match ports {
            Some(ports) => Ok(AccountRuntimePorts::from_ports(request, ports)),
            None => unsupported(account),
        }
    }

    /// 返回账户 Supervisor 用于检测动态范围变化的 Instrument 集合。
    pub(crate) async fn runtime_instruments(
        &self,
        account: &RuntimeAccount,
    ) -> Result<Vec<AccountInstrument>, AccountDataError> {
        let (request, metadata) = self.runtime_context(account).await;
        if let Some(product) =
            crate::venue_registry::product_module(account.venue, account.market_type)
        {
            product.validate_account_metadata(&metadata)?;
        }
        Ok(request.instruments)
    }

    /// Builds and initializes the account-bound order product for the supervisor's exact scope.
    /// Hedge-mode validation must finish before the caller can publish these execution ports;
    /// routes without an implementation return `None`, never a substitute product adapter.
    pub(crate) async fn build_execution(
        &self,
        account: &RuntimeAccount,
        instruments: &[String],
    ) -> Result<Option<AccountExecutionPorts>, AccountDataError> {
        self.build_order_ports(account, instruments, false).await
    }

    /// Recovery clients never enter the live execution registry. A flat account can query/cancel
    /// orders without changing its position mode; submitting reductions still requires full init.
    pub(crate) async fn build_order_recovery(
        &self,
        account: &RuntimeAccount,
        instruments: &[String],
    ) -> Result<Option<AccountExecutionPorts>, AccountDataError> {
        self.build_order_ports(account, instruments, true).await
    }

    async fn build_order_ports(
        &self,
        account: &RuntimeAccount,
        instruments: &[String],
        recovery_only: bool,
    ) -> Result<Option<AccountExecutionPorts>, AccountDataError> {
        let Some(product) =
            crate::venue_registry::product_module(account.venue, account.market_type)
        else {
            return Ok(None);
        };
        let metadata = self.product_metadata(account).await;
        let purpose = if recovery_only {
            ExecutionPurpose::Recovery
        } else {
            ExecutionPurpose::Trading
        };
        Ok(product
            .execution(
                &registered_credentials(account),
                ExecutionContext {
                    account: account_factory_context(account, &metadata),
                    instruments,
                    purpose,
                },
            )
            .await?
            .map(|ports| {
                let mut ports = AccountExecutionPorts::from_ports(ports);
                ports.opening_balance_policy =
                    crate::account_runtime::OpeningBalancePolicy::for_route(
                        account.venue,
                        account.market_type,
                        account.wallet_profile,
                    );
                ports
            }))
    }

    async fn product_metadata(&self, account: &RuntimeAccount) -> Vec<InstrumentMetadata> {
        self.market_store
            .snapshot()
            .await
            .into_values()
            .filter_map(|event| {
                let ReferenceData::Instrument(metadata) = event.as_ref() else {
                    return None;
                };
                (metadata.venue == account.venue && metadata.market_type == account.market_type)
                    .then(|| metadata.as_ref().clone())
            })
            .collect()
    }

    async fn runtime_context(
        &self,
        account: &RuntimeAccount,
    ) -> (AccountSnapshotRequest, Vec<InstrumentMetadata>) {
        let metadata = self.product_metadata(account).await;
        let mut instruments: Vec<_> = metadata
            .iter()
            .map(|metadata| AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: metadata.market_type,
                    instrument: metadata.instrument.clone(),
                },
                base_asset: metadata.base_asset.clone(),
                quote_asset: metadata.quote_asset.clone(),
                settle_asset: metadata.settle_asset.clone(),
            })
            .collect();
        instruments.sort_by(|left, right| left.key.instrument.cmp(&right.key.instrument));
        (
            AccountSnapshotRequest {
                account: AccountScope {
                    venue: account.venue,
                    account_id: account.account_id.clone(),
                },
                instruments,
            },
            metadata,
        )
    }
}

fn registered_credentials(account: &RuntimeAccount) -> arb_ports::venue_module::VenueCredentials {
    let module = crate::venue_registry::venue_module(account.venue)
        .expect("registered product must have a venue module");
    account
        .secrets
        .venue_credentials(module.credential_schema())
}

fn account_factory_context<'a>(
    account: &'a RuntimeAccount,
    metadata: &'a [InstrumentMetadata],
) -> AccountFactoryContext<'a> {
    AccountFactoryContext {
        account_id: &account.account_id,
        wallet_profile: account.wallet_profile,
        metadata,
    }
}

fn unsupported<T>(account: &RuntimeAccount) -> Result<T, AccountDataError> {
    // 理论上由 SUPPORTED_ACCOUNT_ROUTES 先过滤；保留显式失败以阻止未知路由启动。
    Err(AccountDataError::InvalidRequest(format!(
        "unsupported account route {} {}",
        account.venue.as_str(),
        account.market_type.as_str()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{InstrumentKind, RiskLimitSource};
    use arb_ports::account_repository::{AccountSecrets, RuntimeAccount};
    use std::collections::HashSet;

    #[tokio::test]
    async fn registered_aster_account_and_recovery_bindings_need_no_public_metadata() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let verifier = AccountVerifier::new(Arc::new(MarketStore::new()));
        let mut account = RuntimeAccount {
            venue: Venue::Aster,
            market_type: MarketType::Futures,
            account_id: "aster-recovery-fixture".into(),
            wallet_profile: AccountWalletProfile::Standard,
            secrets: AccountSecrets {
                api_key: String::new(),
                api_secret: format!("0x{:064x}", 1),
                passphrase: None,
                futures_api_key: None,
                futures_api_secret: None,
            },
        };
        assert!(verifier.market_metadata_ready(&account).await);
        let ports = verifier.build_runtime(&account).await.unwrap();
        assert_eq!(ports.request.account.venue, Venue::Aster);
        assert_eq!(ports.request.account.account_id, account.account_id);
        assert!(ports.request.instruments.is_empty());

        let recovery = verifier
            .build_order_recovery(&account, &[])
            .await
            .unwrap()
            .unwrap();
        assert!(recovery.recovery.is_some());
        assert!(recovery.history.is_some());

        account.market_type = MarketType::UsdmFutures;
        assert!(verifier.build_runtime(&account).await.is_err());
        assert!(
            verifier
                .build_order_recovery(&account, &[])
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn recovery_binding_does_not_require_derivative_position_mode_or_market_scope() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let verifier = AccountVerifier::new(Arc::new(MarketStore::new()));
        for (venue, market_type) in [
            (Venue::Binance, MarketType::UsdmFutures),
            (Venue::Gate, MarketType::Futures),
            (Venue::Okx, MarketType::Swap),
        ] {
            let account = RuntimeAccount {
                venue,
                market_type,
                account_id: "recovery-test".into(),
                wallet_profile: AccountWalletProfile::Standard,
                secrets: AccountSecrets {
                    api_key: "key".into(),
                    api_secret: "secret".into(),
                    passphrase: Some("passphrase".into()),
                    futures_api_key: None,
                    futures_api_secret: None,
                },
            };
            let ports = tokio::time::timeout(
                std::time::Duration::from_millis(200),
                verifier.build_order_recovery(&account, &[]),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
            assert!(ports.recovery.is_some());
            assert!(ports.supervisor.is_none());
        }
    }

    #[tokio::test]
    async fn builds_an_unscoped_credential_probe_without_active_market_metadata() {
        let verifier = AccountVerifier::new(Arc::new(MarketStore::new()));
        let account = RuntimeAccount {
            venue: Venue::Okx,
            market_type: MarketType::CrossMargin,
            account_id: "main".into(),
            wallet_profile: AccountWalletProfile::Standard,
            secrets: AccountSecrets {
                api_key: "key".into(),
                api_secret: "secret".into(),
                passphrase: Some("passphrase".into()),
                futures_api_key: None,
                futures_api_secret: None,
            },
        };

        let (request, gate_contracts) = verifier.runtime_context(&account).await;

        assert_eq!(request.account.venue, Venue::Okx);
        assert!(request.instruments.is_empty());
        assert!(gate_contracts.is_empty());
    }

    #[tokio::test]
    async fn runtime_waits_for_metadata_from_the_accounts_product() {
        let market_store = Arc::new(MarketStore::new());
        market_store
            .reset(HashSet::from([
                "binance:usdm_futures:BTCUSDT".into(),
                "gate:futures:BTC_USDT".into(),
            ]))
            .await;
        market_store
            .apply(ReferenceData::Instrument(Box::new(InstrumentMetadata {
                pair: "binance:usdm_futures:BTCUSDT".into(),
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
                instrument_kind: InstrumentKind::Perpetual,
                contract_multiplier: None,
                contract_multiplier_asset: None,
                price_tick: None,
                quantity_step: None,
                min_quantity: None,
                max_market_quantity: None,
                min_notional: None,
                status: "TRADING".into(),
                trading_status: arb_domain::InstrumentTradingStatus::Trading,
                maintenance_margin_tiers: None,
                risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
                time: 1,
                timeliness: 0,
                source: "test".into(),
            })))
            .await;
        let verifier = AccountVerifier::new(market_store);

        let mut account = RuntimeAccount {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            account_id: "main".into(),
            wallet_profile: AccountWalletProfile::Standard,
            secrets: AccountSecrets {
                api_key: "key".into(),
                api_secret: "secret".into(),
                passphrase: Some("passphrase".into()),
                futures_api_key: None,
                futures_api_secret: None,
            },
        };
        assert!(!verifier.market_metadata_ready(&account).await);

        account.venue = Venue::Binance;
        account.market_type = MarketType::UsdmFutures;
        // 无关的 active 路由可能仍缺少元数据，但不能阻塞自身目录范围已经就绪的账户产品。
        assert!(verifier.market_metadata_ready(&account).await);

        account.market_type = MarketType::Stock;
        // Binance Equity/Funding Wallet 与现金钱包快照一样，不需要先存在受监控的公共 instrument。
        assert!(verifier.market_metadata_ready(&account).await);
    }

    #[tokio::test]
    async fn hyperliquid_futures_account_runtime_starts_without_market_metadata() {
        let verifier = AccountVerifier::new(Arc::new(MarketStore::new()));
        let account = RuntimeAccount {
            venue: Venue::Hyperliquid,
            market_type: MarketType::Futures,
            account_id: "main".into(),
            wallet_profile: AccountWalletProfile::Standard,
            secrets: AccountSecrets {
                api_key: "unused".into(),
                api_secret: "private-key".into(),
                passphrase: None,
                futures_api_key: None,
                futures_api_secret: None,
            },
        };

        assert!(verifier.market_metadata_ready(&account).await);
        let (request, contracts) = verifier.runtime_context(&account).await;
        assert!(request.instruments.is_empty());
        assert!(contracts.is_empty());
    }

    #[test]
    fn hyperliquid_initialization_rate_limit_is_retryable_but_client_errors_are_not() {
        for (status, retryable) in [(429, true), (400, false), (401, false)] {
            let error = AccountDataError::from(arb_ports::OrderExecutionError::rejected(
                status,
                "init",
                "Hyperliquid initialization response",
            ));
            assert_eq!(error.is_retryable_read(), retryable, "status={status}");
        }
    }
}
