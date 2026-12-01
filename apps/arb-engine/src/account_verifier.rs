//! 账户发现、只读验证与产品 Adapter 工厂的应用层路由表。
//!
//! 本模块通过 Venue 注册表或旧工厂选择身份/钱包能力发现器，并按精确 `Venue + MarketType` 构造账户快照、
//! 私有流和下单执行 Port；显式维护的查询绑定不要求双向模式且不进入执行 Registry。受管合约的模式检查通过后才供 `AccountRuntimeManager` 启动产品 Supervisor。它集中约束凭据
//! 形状和受支持产品，但不保存账户、不持有长期任务，也不把首次产品快照误当成保存门禁；
//! HTTP 签名、响应解析和协议重连仍由各交易所 Adapter 实现。

use crate::{
    account_runtime::AccountExecutionPorts,
    account_store::{AccountWalletProfile, RuntimeAccount},
};
use adapter_binance::{
    BinanceConnectionDiagnostics, BinanceConnectionDiagnosticsAdapter, BinanceCredentials,
    BinanceCrossMarginAccountAdapter, BinanceSpotAccountAdapter, BinanceSpotOrderAdapter,
    BinanceStockAccountAdapter, BinanceStockOrderAdapter, BinanceUsdmFuturesAccountAdapter,
    BinanceUsdmFuturesOrderAdapter,
};
use adapter_bitget::{
    BitgetConnectionDiagnostics, BitgetConnectionDiagnosticsAdapter, BitgetCredentials,
    BitgetFuturesAccountAdapter, BitgetFuturesOrderAdapter, BitgetSpotAccountAdapter,
    BitgetSpotOrderAdapter,
};
use adapter_bybit::{
    BybitConnectionDiagnostics, BybitConnectionDiagnosticsAdapter, BybitCredentials,
    BybitCrossMarginAccountAdapter, BybitFuturesAccountAdapter, BybitFuturesOrderAdapter,
    BybitSpotAccountAdapter, BybitSpotOrderAdapter,
};
use adapter_gate::{
    GateConnectionDiagnostics, GateConnectionDiagnosticsAdapter, GateContractSpec, GateCredentials,
    GateCrossExContractSpec, GateCrossExCrossMarginAccountAdapter,
    GateCrossExFuturesAccountAdapter, GateCrossExFuturesOrderAdapter,
    GateCrossExSpotAccountAdapter, GateCrossExSpotOrderAdapter, GateCrossExSwapAccountAdapter,
    GateCrossMarginAccountAdapter, GateFuturesAccountAdapter, GateFuturesOrderAdapter,
    GateSpotAccountAdapter, GateSpotOrderAdapter, GateStockAccountAdapter, GateStockOrderAdapter,
    GateSwapAccountAdapter, GateUsdmFuturesAccountAdapter,
};
use adapter_hyperliquid::{
    HyperliquidConnectionDiagnostics, HyperliquidConnectionDiagnosticsAdapter,
    HyperliquidCredentials, HyperliquidFuturesAccountAdapter, HyperliquidFuturesOrderAdapter,
    HyperliquidSpotAccountAdapter, HyperliquidSpotOrderAdapter,
};
use adapter_kraken::{
    KrakenConnectionDiagnostics, KrakenConnectionDiagnosticsAdapter, KrakenCredentials,
    KrakenFuturesAccountAdapter, KrakenFuturesOrderAdapter, KrakenSpotAccountAdapter,
    KrakenSpotOrderAdapter,
};
use adapter_okx::{
    OkxConnectionDiagnostics, OkxConnectionDiagnosticsAdapter, OkxCredentials,
    OkxCrossMarginAccountAdapter, OkxSpotAccountAdapter, OkxSpotOrderAdapter,
    OkxSwapAccountAdapter, OkxSwapContractSpec, OkxSwapOrderAdapter,
};
use arb_domain::{
    AccountInstrument, AccountInstrumentKey, AccountScope, AccountSnapshotRequest, MarketType,
    ReferenceData, Venue,
};
use arb_engine_core::MarketStore;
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
    /// 将同时实现快照和私有流契约的 Adapter 拆成两个 trait object。
    ///
    /// 端口共享同一个 `Arc` 实例，因此鉴权会话、连接缓存等 Adapter 内部
    /// 状态不会因端口拆分而复制；生命周期由上层 Supervisor 持有。
    fn from_adapter<T>(request: AccountSnapshotRequest, adapter: T) -> Self
    where
        T: AccountSnapshotPort + AccountEventStreamPort + 'static,
    {
        Self::from_ports(request, AccountPorts::from_adapter(adapter))
    }

    fn from_ports(request: AccountSnapshotRequest, ports: AccountPorts) -> Self {
        Self {
            request,
            snapshot_port: ports.snapshot,
            stream_port: ports.stream,
        }
    }
}

macro_rules! runtime {
    // 统一处理各 Adapter 的构造错误，并把成功实例送入同一端口包装器。
    ($request:ident, $adapter:expr) => {
        AccountRuntimePorts::from_adapter($request, $adapter?)
    };
}

impl AccountVerifier {
    /// 创建绑定 `MarketStore` 的验证器；后者提供产品级账户快照范围。
    pub(crate) const fn new(market_store: Arc<MarketStore>) -> Self {
        Self { market_store }
    }

    /// Executes the exact Venue wallet-equity closure selected by `arbitern`'s `create()` topology.
    ///
    /// Endpoint selection and response parsing remain inside each exchange Adapter; this app
    /// layer only binds the discovered account mode to the corresponding wallet family.
    #[allow(clippy::too_many_lines)] // One exhaustive arbitern Venue/profile/route table is auditable.
    pub(crate) async fn wallet_equity(
        &self,
        account: &RuntimeAccount,
        wallet_profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        if let Some(module) = crate::venue_registry::venue_module(account.venue) {
            return module
                .wallet_equity(
                    &account.secrets.aster_venue_credentials(),
                    &account.account_id,
                    wallet_profile,
                    kind,
                )
                .await;
        }
        match (account.venue, wallet_profile, kind) {
            (Venue::Binance, profile, AccountWalletEquityKind::Futures) => {
                BinanceConnectionDiagnosticsAdapter::new(BinanceCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                ))?
                .futures_wallet_equity(profile == AccountWalletProfile::BinancePortfolio)
                .await
            }
            (Venue::Binance, _, AccountWalletEquityKind::Spot) => {
                BinanceConnectionDiagnosticsAdapter::new(BinanceCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                ))?
                .spot_wallet_equity()
                .await
            }
            (Venue::Bybit, _, AccountWalletEquityKind::Unified) => {
                BybitConnectionDiagnosticsAdapter::new(BybitCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                ))?
                .unified_wallet_equity()
                .await
            }
            (
                Venue::Bitget,
                AccountWalletProfile::BitgetClassic,
                AccountWalletEquityKind::Futures,
            ) => {
                BitgetConnectionDiagnosticsAdapter::new(BitgetCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                    passphrase(account)?,
                ))?
                .classic_futures_wallet_equity()
                .await
            }
            (Venue::Bitget, AccountWalletProfile::BitgetClassic, AccountWalletEquityKind::Spot) => {
                BitgetConnectionDiagnosticsAdapter::new(BitgetCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                    passphrase(account)?,
                ))?
                .classic_spot_wallet_equity()
                .await
            }
            (
                Venue::Bitget,
                AccountWalletProfile::BitgetUnified,
                AccountWalletEquityKind::Unified,
            ) => {
                BitgetConnectionDiagnosticsAdapter::new(BitgetCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                    passphrase(account)?,
                ))?
                .unified_wallet_equity()
                .await
            }
            (
                Venue::Gate | Venue::GateCrossEx,
                AccountWalletProfile::GateUnified,
                AccountWalletEquityKind::Unified,
            ) => {
                GateConnectionDiagnosticsAdapter::new(GateCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                ))?
                .unified_wallet_equity()
                .await
            }
            (
                Venue::Gate | Venue::GateCrossEx,
                AccountWalletProfile::GateClassic,
                AccountWalletEquityKind::Futures,
            ) => {
                GateConnectionDiagnosticsAdapter::new(GateCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                ))?
                .classic_futures_wallet_equity()
                .await
            }
            (
                Venue::Gate | Venue::GateCrossEx,
                AccountWalletProfile::GateClassic,
                AccountWalletEquityKind::Spot,
            ) => {
                GateConnectionDiagnosticsAdapter::new(GateCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                ))?
                .classic_spot_wallet_equity()
                .await
            }
            (Venue::Gate | Venue::GateCrossEx, _, AccountWalletEquityKind::Stock) => {
                GateConnectionDiagnosticsAdapter::new(GateCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                ))?
                .stock_wallet_equity()
                .await
            }
            (Venue::Gate | Venue::GateCrossEx, _, AccountWalletEquityKind::CrossExchange) => {
                GateConnectionDiagnosticsAdapter::new(GateCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                ))?
                .cross_ex_wallet_equity()
                .await
            }
            (Venue::Okx, _, AccountWalletEquityKind::Unified) => {
                OkxConnectionDiagnosticsAdapter::new(OkxCredentials::new(
                    account.secrets.api_key.clone(),
                    account.secrets.api_secret.clone(),
                    passphrase(account)?,
                ))?
                .trading_wallet_equity()
                .await
            }
            (Venue::Hyperliquid, _, AccountWalletEquityKind::OnChain) => {
                HyperliquidConnectionDiagnosticsAdapter::new(
                    HyperliquidCredentials::new(account.secrets.api_secret.clone(), true),
                    account.account_id.clone(),
                )?
                .onchain_wallet_equity(&account.account_id)
                .await
            }
            (Venue::Kraken, _, AccountWalletEquityKind::Shared) => {
                KrakenConnectionDiagnosticsAdapter::new(kraken_credentials(account)?)?
                    .shared_wallet_equity()
                    .await
            }
            _ => Err(AccountDataError::InvalidRequest(format!(
                "unsupported arbitern wallet equity route {:?}/{wallet_profile:?}/{kind:?}",
                account.venue
            ))),
        }
    }

    pub(crate) async fn binance_connection_diagnostics(
        &self,
        account: &RuntimeAccount,
    ) -> Result<BinanceConnectionDiagnostics, AccountDataError> {
        // 连接诊断只验证凭据/基础接口，不把诊断结果误当作某个产品快照成功。
        if account.venue != Venue::Binance {
            return Err(AccountDataError::InvalidRequest(
                "Binance connection diagnostics received another venue".into(),
            ));
        }
        BinanceConnectionDiagnosticsAdapter::new(BinanceCredentials::new(
            account.secrets.api_key.clone(),
            account.secrets.api_secret.clone(),
        ))?
        .diagnose()
        .await
    }

    pub(crate) async fn bybit_connection_diagnostics(
        &self,
        account: &RuntimeAccount,
    ) -> Result<BybitConnectionDiagnostics, AccountDataError> {
        // 每个公开诊断入口先校验 Venue，防止控制 API 把一组密钥送进错误协议。
        if account.venue != Venue::Bybit {
            return Err(AccountDataError::InvalidRequest(
                "Bybit connection diagnostics received another venue".into(),
            ));
        }
        BybitConnectionDiagnosticsAdapter::new(BybitCredentials::new(
            account.secrets.api_key.clone(),
            account.secrets.api_secret.clone(),
        ))?
        .diagnose()
        .await
    }

    pub(crate) async fn okx_connection_diagnostics(
        &self,
        account: &RuntimeAccount,
    ) -> Result<OkxConnectionDiagnostics, AccountDataError> {
        if account.venue != Venue::Okx {
            return Err(AccountDataError::InvalidRequest(
                "OKX connection diagnostics received another venue".into(),
            ));
        }
        OkxConnectionDiagnosticsAdapter::new(OkxCredentials::new(
            account.secrets.api_key.clone(),
            account.secrets.api_secret.clone(),
            passphrase(account)?,
        ))?
        .diagnose()
        .await
    }

    pub(crate) async fn bitget_connection_diagnostics(
        &self,
        account: &RuntimeAccount,
    ) -> Result<BitgetConnectionDiagnostics, AccountDataError> {
        if account.venue != Venue::Bitget {
            return Err(AccountDataError::InvalidRequest(
                "Bitget connection diagnostics received another venue".into(),
            ));
        }
        BitgetConnectionDiagnosticsAdapter::new(BitgetCredentials::new(
            account.secrets.api_key.clone(),
            account.secrets.api_secret.clone(),
            passphrase(account)?,
        ))?
        .diagnose()
        .await
    }

    pub(crate) async fn gate_connection_diagnostics(
        &self,
        account: &RuntimeAccount,
    ) -> Result<GateConnectionDiagnostics, AccountDataError> {
        if account.venue != Venue::Gate {
            return Err(AccountDataError::InvalidRequest(
                "Gate connection diagnostics received another venue".into(),
            ));
        }
        GateConnectionDiagnosticsAdapter::new(GateCredentials::new(
            account.secrets.api_key.clone(),
            account.secrets.api_secret.clone(),
        ))?
        .diagnose()
        .await
    }

    pub(crate) async fn hyperliquid_connection_diagnostics(
        &self,
        account: &RuntimeAccount,
    ) -> Result<HyperliquidConnectionDiagnostics, AccountDataError> {
        if account.venue != Venue::Hyperliquid {
            return Err(AccountDataError::InvalidRequest(
                "Hyperliquid connection diagnostics received another venue".into(),
            ));
        }
        HyperliquidConnectionDiagnosticsAdapter::new(
            HyperliquidCredentials::new(account.secrets.api_secret.clone(), true),
            account.secrets.api_key.clone(),
        )?
        .diagnose()
        .await
    }

    pub(crate) async fn kraken_connection_diagnostics(
        &self,
        account: &RuntimeAccount,
    ) -> Result<KrakenConnectionDiagnostics, AccountDataError> {
        if account.venue != Venue::Kraken {
            return Err(AccountDataError::InvalidRequest(
                "Kraken connection diagnostics received another venue".into(),
            ));
        }
        KrakenConnectionDiagnosticsAdapter::new(kraken_credentials(account)?)?
            .diagnose()
            .await
    }

    pub(crate) async fn market_metadata_ready(&self, account: &RuntimeAccount) -> bool {
        // Hyperliquid Futures 钱包可独立读取余额和风险，执行端口自行加载 perp 元数据。
        // 已注册产品自行声明是否需要公共元数据，旧产品沿用应用规则。
        let can_start_unscoped =
            crate::venue_registry::product_module(account.venue, account.market_type).map_or_else(
                || {
                    (account.venue == Venue::Hyperliquid
                        && account.market_type == MarketType::Futures)
                        || matches!(
                            account.market_type,
                            MarketType::Spot | MarketType::CrossMargin | MarketType::Stock
                        )
                },
                arb_ports::venue_module::ProductModule::account_startup_without_public_metadata,
            );
        if can_start_unscoped {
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

    // 完整产品装配表集中在一个可审计的 match 中，避免路由逻辑散落到运行时。
    // 每个分支只负责“凭据 + 产品 Adapter + 账户请求”的组合，不在这里实现协议解析。
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn build_runtime(
        &self,
        account: &RuntimeAccount,
    ) -> Result<AccountRuntimePorts, AccountDataError> {
        // 先取得按产品筛选的请求和 Gate 合约乘数；稳定账户模式来自持久账户库。
        let (request, gate_contracts) = self.runtime_context(account).await?;
        let okx_swap_contracts = self.okx_swap_contracts(account).await?;
        if let Some(product) =
            crate::venue_registry::product_module(account.venue, account.market_type)
        {
            let ports = product
                .account(
                    &account.secrets.aster_venue_credentials(),
                    account_factory_context(account),
                )
                .await?;
            return match ports {
                Some(ports) => Ok(AccountRuntimePorts::from_ports(request, ports)),
                None => unsupported(account),
            };
        }
        let binance_portfolio_margin =
            account.wallet_profile == AccountWalletProfile::BinancePortfolio;
        if binance_portfolio_margin
            && matches!(
                (account.venue, account.market_type),
                (Venue::Binance, MarketType::CrossMargin)
            )
        {
            return Err(AccountDataError::InvalidRequest(
                "Binance Portfolio Margin only exposes the unified Spot and USDⓈ-M products; standalone Cross Margin is not a valid runtime route".into(),
            ));
        }
        // Kraken 的两组密钥只在最后路由到 Kraken Adapter；其他 Venue 不读取这些字段。
        let (api_key, api_secret) = (
            account.secrets.api_key.clone(),
            account.secrets.api_secret.clone(),
        );
        let kraken_futures_api_key = account.secrets.futures_api_key.clone().unwrap_or_default();
        let kraken_futures_api_secret = account
            .secrets
            .futures_api_secret
            .clone()
            .unwrap_or_default();
        // 下面的 match 是有意显式列出所有产品：新增 Venue/MarketType 时必须同时补齐路由和测试。
        Ok(match (account.venue, account.market_type) {
            (Venue::Binance, MarketType::Spot) => runtime!(
                request,
                BinanceSpotAccountAdapter::new(BinanceCredentials::new(api_key, api_secret))
            ),
            // Binance 的独立 Cross Margin 只属于 Classic 产品；Portfolio Margin 账户由发现
            // 固定暴露 Spot、USDⓈ-M 和 Stock，不把统一账户余额投影成 Cross Margin。
            (Venue::Binance, MarketType::CrossMargin) => runtime!(
                request,
                BinanceCrossMarginAccountAdapter::new(BinanceCredentials::new(api_key, api_secret))
            ),
            (Venue::Binance, MarketType::UsdmFutures) => runtime!(
                request,
                BinanceUsdmFuturesAccountAdapter::new(BinanceCredentials::new(api_key, api_secret))
                    .map(|adapter| if binance_portfolio_margin {
                        adapter.with_portfolio_margin()
                    } else {
                        adapter
                    })
            ),
            (Venue::Binance, MarketType::Stock) => runtime!(
                request,
                BinanceStockAccountAdapter::new(BinanceCredentials::new(api_key, api_secret))
            ),
            (Venue::Okx, MarketType::Spot) => runtime!(
                request,
                OkxSpotAccountAdapter::new(OkxCredentials::new(
                    api_key,
                    api_secret,
                    passphrase(account)?
                ))
            ),
            (Venue::Okx, MarketType::CrossMargin) => runtime!(
                request,
                OkxCrossMarginAccountAdapter::new(OkxCredentials::new(
                    api_key,
                    api_secret,
                    passphrase(account)?,
                ))
            ),
            (Venue::Okx, MarketType::Swap) => runtime!(
                request,
                OkxSwapAccountAdapter::new(OkxCredentials::new(
                    api_key,
                    api_secret,
                    passphrase(account)?
                ))
                .map(|adapter| adapter.with_contracts(okx_swap_contracts))
            ),
            (Venue::Bybit, MarketType::Spot) => runtime!(
                request,
                BybitSpotAccountAdapter::new(BybitCredentials::new(api_key, api_secret))
            ),
            (Venue::Bybit, MarketType::CrossMargin) => runtime!(
                request,
                BybitCrossMarginAccountAdapter::new(BybitCredentials::new(api_key, api_secret))
            ),
            (Venue::Bybit, MarketType::Futures) => runtime!(
                request,
                BybitFuturesAccountAdapter::new(BybitCredentials::new(api_key, api_secret))
            ),
            (Venue::Bitget, MarketType::Spot) => runtime!(
                request,
                BitgetSpotAccountAdapter::new(BitgetCredentials::new(
                    api_key,
                    api_secret,
                    passphrase(account)?
                ))
            ),
            (Venue::Bitget, MarketType::Futures) => runtime!(
                request,
                BitgetFuturesAccountAdapter::new(BitgetCredentials::new(
                    api_key,
                    api_secret,
                    passphrase(account)?
                ))
            ),
            (Venue::Gate, MarketType::Spot) => runtime!(
                request,
                GateSpotAccountAdapter::new(GateCredentials::new(api_key, api_secret))
            ),
            (Venue::Gate, MarketType::Stock) => runtime!(
                request,
                GateStockAccountAdapter::new(GateCredentials::new(api_key, api_secret))
            ),
            (Venue::Gate, MarketType::CrossMargin) => runtime!(
                request,
                GateCrossMarginAccountAdapter::new(GateCredentials::new(api_key, api_secret))
            ),
            // Gate 合约数量换算依赖 catalog 注入的 multiplier，不能在 Adapter 内猜默认值。
            (Venue::Gate, MarketType::Swap) => runtime!(
                request,
                GateSwapAccountAdapter::new(GateCredentials::new(api_key, api_secret))
                    .map(|adapter| adapter.with_contracts(gate_contracts))
            ),
            (Venue::Gate, MarketType::Futures) => runtime!(
                request,
                GateFuturesAccountAdapter::new(GateCredentials::new(api_key, api_secret))
                    .map(|adapter| adapter.with_contracts(gate_contracts))
            ),
            (Venue::Gate, MarketType::UsdmFutures) => runtime!(
                request,
                GateUsdmFuturesAccountAdapter::new(GateCredentials::new(api_key, api_secret))
                    .map(|adapter| adapter.with_contracts(gate_contracts))
            ),
            (Venue::GateCrossEx, MarketType::Spot) => runtime!(
                request,
                GateCrossExSpotAccountAdapter::new(GateCredentials::new(api_key, api_secret))
            ),
            (Venue::GateCrossEx, MarketType::CrossMargin) => {
                runtime!(
                    request,
                    GateCrossExCrossMarginAccountAdapter::new(GateCredentials::new(
                        api_key, api_secret
                    ))
                )
            }
            (Venue::GateCrossEx, MarketType::Swap) => runtime!(
                request,
                GateCrossExSwapAccountAdapter::new(GateCredentials::new(api_key, api_secret))
            ),
            (Venue::GateCrossEx, MarketType::Futures) => runtime!(
                request,
                GateCrossExFuturesAccountAdapter::new(GateCredentials::new(api_key, api_secret))
            ),
            (Venue::Hyperliquid, MarketType::Spot) => runtime!(
                request,
                HyperliquidSpotAccountAdapter::new(
                    &HyperliquidCredentials::new(api_secret, true),
                    account.account_id.clone(),
                )
            ),
            (Venue::Hyperliquid, MarketType::Futures) => {
                runtime!(
                    request,
                    HyperliquidFuturesAccountAdapter::new(
                        &HyperliquidCredentials::new(api_secret, true),
                        account.account_id.clone(),
                    )
                )
            }
            (Venue::Kraken, MarketType::Spot) => runtime!(
                request,
                KrakenSpotAccountAdapter::new(KrakenCredentials::new(
                    api_key,
                    api_secret,
                    kraken_futures_api_key,
                    kraken_futures_api_secret,
                ))
            ),
            (Venue::Kraken, MarketType::Futures) => runtime!(
                request,
                KrakenFuturesAccountAdapter::new(KrakenCredentials::new(
                    api_key,
                    api_secret,
                    kraken_futures_api_key,
                    kraken_futures_api_secret,
                ))
            ),
            _ => return unsupported(account),
        })
    }

    /// 返回当前产品由 `MarketStore` 管理的账户 Instrument 范围。账户运行时用它检测
    /// 动态监控增删，并在范围变化后重建静态 REST/私有流请求。
    pub(crate) async fn runtime_instruments(
        &self,
        account: &RuntimeAccount,
    ) -> Result<Vec<AccountInstrument>, AccountDataError> {
        self.runtime_context(account)
            .await
            .map(|(instruments, _)| instruments.instruments)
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

    #[allow(clippy::too_many_lines)]
    async fn build_order_ports(
        &self,
        account: &RuntimeAccount,
        instruments: &[String],
        recovery_only: bool,
    ) -> Result<Option<AccountExecutionPorts>, AccountDataError> {
        let (_, gate_contracts) = self.runtime_context(account).await?;
        let gate_cross_ex_contracts = self.gate_cross_ex_contracts(account).await;
        let okx_swap_contracts = self.okx_swap_contracts(account).await?;
        let set_balance_policy = |mut ports: AccountExecutionPorts| {
            // The verified product route selects both the protocol and funds semantics.
            ports.opening_balance_policy = crate::account_runtime::OpeningBalancePolicy::for_route(
                account.venue,
                account.market_type,
                account.wallet_profile,
            );
            ports
        };
        if let Some(product) =
            crate::venue_registry::product_module(account.venue, account.market_type)
        {
            let purpose = if recovery_only {
                ExecutionPurpose::Recovery
            } else {
                ExecutionPurpose::Trading
            };
            return Ok(product
                .execution(
                    &account.secrets.aster_venue_credentials(),
                    ExecutionContext {
                        account: account_factory_context(account),
                        instruments,
                        purpose,
                    },
                )
                .await?
                .map(AccountExecutionPorts::from_ports)
                .map(set_balance_policy));
        }
        let (api_key, api_secret) = (
            account.secrets.api_key.clone(),
            account.secrets.api_secret.clone(),
        );
        let ports = match (account.venue, account.market_type) {
            (Venue::Binance, MarketType::Spot) => {
                Some(AccountExecutionPorts::from_adapter_with_history(
                    BinanceSpotOrderAdapter::new(BinanceCredentials::new(api_key, api_secret))
                        .map_err(order_build_error)?,
                ))
            }
            (Venue::Binance, MarketType::UsdmFutures) => {
                let adapter = BinanceUsdmFuturesOrderAdapter::new(BinanceCredentials::new(
                    api_key, api_secret,
                ))
                .map_err(order_build_error)?;
                let adapter = if account.wallet_profile == AccountWalletProfile::BinancePortfolio {
                    adapter.with_portfolio_margin()
                } else {
                    adapter
                };
                let adapter = if recovery_only {
                    adapter
                } else {
                    adapter.initialize().await.map_err(order_build_error)?
                };
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Binance, MarketType::Stock) => {
                let adapter =
                    BinanceStockOrderAdapter::new(BinanceCredentials::new(api_key, api_secret))
                        .map_err(order_build_error)?
                        .initialize()
                        .await
                        .map_err(order_build_error)?;
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Hyperliquid, MarketType::Spot) => {
                let diagnostics = self.hyperliquid_connection_diagnostics(account).await?;
                let mut credentials = HyperliquidCredentials::new(api_secret, true)
                    .with_account_address(diagnostics.exchange_account_id);
                if let Some(vault_address) = diagnostics.vault_address {
                    credentials = credentials.with_vault_address(vault_address);
                }
                let adapter = HyperliquidSpotOrderAdapter::initialize(credentials)
                    .await
                    .map_err(order_build_error)?;
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Bybit, MarketType::Spot) => {
                Some(AccountExecutionPorts::from_adapter_with_history(
                    BybitSpotOrderAdapter::new(BybitCredentials::new(api_key, api_secret))
                        .map_err(order_build_error)?,
                ))
            }
            (Venue::Bybit, MarketType::Futures) => {
                let adapter =
                    BybitFuturesOrderAdapter::new(BybitCredentials::new(api_key, api_secret))
                        .map_err(order_build_error)?
                        .initialize(if recovery_only { &[] } else { instruments })
                        .await
                        .map_err(order_build_error)?;
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Bitget, MarketType::Spot) => {
                let adapter = BitgetSpotOrderAdapter::new(BitgetCredentials::new(
                    api_key,
                    api_secret,
                    passphrase(account)?,
                ))
                .map_err(order_build_error)?
                .initialize()
                .await
                .map_err(order_build_error)?;
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Bitget, MarketType::Futures) => {
                let adapter = BitgetFuturesOrderAdapter::new(BitgetCredentials::new(
                    api_key,
                    api_secret,
                    passphrase(account)?,
                ))
                .map_err(order_build_error)?;
                let adapter = if recovery_only {
                    adapter.initialize_recovery().await
                } else {
                    adapter.initialize(instruments).await
                }
                .map_err(order_build_error)?;
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Gate, MarketType::Spot) => {
                Some(AccountExecutionPorts::from_adapter_with_history(
                    GateSpotOrderAdapter::new(GateCredentials::new(api_key, api_secret))
                        .map_err(order_build_error)?,
                ))
            }
            (Venue::Gate, MarketType::Futures) => {
                let adapter =
                    GateFuturesOrderAdapter::new(GateCredentials::new(api_key, api_secret))
                        .map_err(order_build_error)?
                        .with_contracts(gate_contracts);
                let adapter = if recovery_only {
                    adapter
                } else {
                    adapter.initialize().await.map_err(order_build_error)?
                };
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Gate, MarketType::Stock) => {
                let adapter = GateStockOrderAdapter::new(GateCredentials::new(api_key, api_secret))
                    .map_err(order_build_error)?
                    .initialize()
                    .await
                    .map_err(order_build_error)?;
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::GateCrossEx, MarketType::Spot) => {
                Some(AccountExecutionPorts::from_adapter_with_history(
                    GateCrossExSpotOrderAdapter::new(GateCredentials::new(api_key, api_secret))
                        .map_err(order_build_error)?,
                ))
            }
            (Venue::GateCrossEx, MarketType::Futures) => {
                let adapter =
                    GateCrossExFuturesOrderAdapter::new(GateCredentials::new(api_key, api_secret))
                        .map_err(order_build_error)?
                        .with_contracts(gate_cross_ex_contracts);
                let adapter = if recovery_only {
                    adapter
                } else {
                    adapter.initialize().await.map_err(order_build_error)?
                };
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Okx, MarketType::Spot) => {
                Some(AccountExecutionPorts::from_adapter_with_history(
                    OkxSpotOrderAdapter::new(OkxCredentials::new(
                        api_key,
                        api_secret,
                        passphrase(account)?,
                    ))
                    .map_err(order_build_error)?,
                ))
            }
            (Venue::Okx, MarketType::Swap) => {
                let adapter = OkxSwapOrderAdapter::new(OkxCredentials::new(
                    api_key,
                    api_secret,
                    passphrase(account)?,
                ))
                .map_err(order_build_error)?
                .with_contracts(okx_swap_contracts);
                let adapter = if recovery_only {
                    adapter
                } else {
                    adapter.initialize().await.map_err(order_build_error)?
                };
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Hyperliquid, MarketType::Futures) => {
                let diagnostics = self.hyperliquid_connection_diagnostics(account).await?;
                let mut credentials = HyperliquidCredentials::new(api_secret, true)
                    .with_account_address(diagnostics.exchange_account_id);
                if let Some(vault_address) = diagnostics.vault_address {
                    credentials = credentials.with_vault_address(vault_address);
                }
                let adapter = HyperliquidFuturesOrderAdapter::initialize(credentials)
                    .await
                    .map_err(order_build_error)?;
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            (Venue::Kraken, MarketType::Spot) => {
                Some(AccountExecutionPorts::from_adapter_with_history(
                    KrakenSpotOrderAdapter::new(kraken_credentials(account)?)
                        .map_err(order_build_error)?,
                ))
            }
            (Venue::Kraken, MarketType::Futures) => {
                let adapter = KrakenFuturesOrderAdapter::new(kraken_credentials(account)?)
                    .map_err(order_build_error)?
                    .initialize()
                    .await
                    .map_err(order_build_error)?;
                Some(AccountExecutionPorts::from_adapter_with_history(adapter))
            }
            _ => None,
        };
        Ok(ports.map(set_balance_policy))
    }

    async fn gate_cross_ex_contracts(
        &self,
        account: &RuntimeAccount,
    ) -> Vec<GateCrossExContractSpec> {
        if account.venue != Venue::GateCrossEx || account.market_type != MarketType::Futures {
            return Vec::new();
        }
        self.market_store
            .snapshot()
            .await
            .into_values()
            .filter_map(|event| {
                let ReferenceData::Instrument(metadata) = event.as_ref() else {
                    return None;
                };
                (metadata.venue == account.venue && metadata.market_type == account.market_type)
                    .then(|| GateCrossExContractSpec {
                        instrument: metadata.instrument.clone(),
                        min_quantity: metadata.min_quantity,
                        min_notional: metadata.min_notional,
                    })
            })
            .collect()
    }

    async fn okx_swap_contracts(
        &self,
        account: &RuntimeAccount,
    ) -> Result<Vec<OkxSwapContractSpec>, AccountDataError> {
        if account.venue != Venue::Okx || account.market_type != MarketType::Swap {
            return Ok(Vec::new());
        }
        let mut contracts = Vec::new();
        for event in self.market_store.snapshot().await.into_values() {
            let ReferenceData::Instrument(metadata) = event.as_ref() else {
                continue;
            };
            if metadata.venue != account.venue || metadata.market_type != account.market_type {
                continue;
            }
            let contract_multiplier = metadata.contract_multiplier.ok_or_else(|| {
                AccountDataError::InvalidRequest(format!(
                    "OKX contract {} is missing its multiplier",
                    metadata.instrument
                ))
            })?;
            let instrument_family = metadata
                .instrument
                .strip_suffix("-SWAP")
                .ok_or_else(|| {
                    AccountDataError::InvalidRequest(format!(
                        "OKX swap instrument {} has no -SWAP suffix",
                        metadata.instrument
                    ))
                })?
                .to_owned();
            contracts.push(OkxSwapContractSpec {
                instrument: metadata.instrument.clone(),
                instrument_family,
                contract_multiplier,
            });
        }
        Ok(contracts)
    }

    async fn runtime_context(
        &self,
        account: &RuntimeAccount,
    ) -> Result<(AccountSnapshotRequest, Vec<GateContractSpec>), AccountDataError> {
        // 只收集当前账户产品已有的 Instrument 元数据。Hyperliquid Futures 允许空集合，
        // 此时 Adapter 仍同步账户级余额/风险；具体仓位和私有交易事实待有受管 instrument
        // 后再按范围收集。其他产品的空集合语义由各自的 market_metadata_ready 门槛约束。
        let mut instruments = Vec::new();
        let mut gate_contracts = Vec::new();
        for event in self.market_store.snapshot().await.into_values() {
            let ReferenceData::Instrument(metadata) = event.as_ref() else {
                continue;
            };
            if metadata.venue != account.venue || metadata.market_type != account.market_type {
                continue;
            }
            instruments.push(AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: metadata.market_type,
                    instrument: metadata.instrument.clone(),
                },
                base_asset: metadata.base_asset.clone(),
                quote_asset: metadata.quote_asset.clone(),
                settle_asset: metadata.settle_asset.clone(),
            });
            if account.venue == Venue::Gate
                && matches!(
                    account.market_type,
                    MarketType::Swap | MarketType::Futures | MarketType::UsdmFutures
                )
            {
                // Gate 的合约乘数是账户快照归一化所需的单位信息，缺失时宁可拒绝装配。
                let quanto_multiplier = metadata.contract_multiplier.ok_or_else(|| {
                    AccountDataError::InvalidRequest(format!(
                        "Gate contract {} is missing its multiplier",
                        metadata.instrument
                    ))
                })?;
                gate_contracts.push(GateContractSpec {
                    instrument: metadata.instrument.clone(),
                    quanto_multiplier,
                });
            }
        }
        instruments.sort_by(|left, right| {
            left.key
                .market_type
                .as_str()
                .cmp(right.key.market_type.as_str())
                .then_with(|| left.key.instrument.cmp(&right.key.instrument))
        });
        gate_contracts.sort_by(|left, right| left.instrument.cmp(&right.instrument));
        Ok((
            AccountSnapshotRequest {
                account: AccountScope {
                    venue: account.venue,
                    account_id: account.account_id.clone(),
                },
                instruments,
            },
            gate_contracts,
        ))
    }
}

fn account_factory_context(account: &RuntimeAccount) -> AccountFactoryContext<'_> {
    AccountFactoryContext {
        account_id: &account.account_id,
        wallet_profile: account.wallet_profile,
        metadata: &[],
    }
}

// Account adapter construction/initialization must preserve transient rejection classes so the
// supervisor can back off on read failures. This is pre-submit setup and never authorizes a
// submit retry or a new client order after an indeterminate submission.
#[allow(clippy::needless_pass_by_value)]
fn order_build_error(error: arb_ports::OrderExecutionError) -> AccountDataError {
    error.into()
}

fn passphrase(account: &RuntimeAccount) -> Result<String, AccountDataError> {
    // 统一在路由边界读取 passphrase，避免各 OKX/Bitget 分支分别处理缺失语义。
    account.secrets.passphrase.clone().ok_or_else(|| {
        AccountDataError::InvalidRequest(format!(
            "{} passphrase is required",
            account.venue.as_str()
        ))
    })
}

fn kraken_credentials(account: &RuntimeAccount) -> Result<KrakenCredentials, AccountDataError> {
    // Kraken 的双凭据要求在真正构造 Adapter 时再次确认，防止旧数据绕过保存校验。
    let futures_api_key = account.secrets.futures_api_key.clone().ok_or_else(|| {
        AccountDataError::InvalidRequest("Kraken futures API key is required".into())
    })?;
    let futures_api_secret = account.secrets.futures_api_secret.clone().ok_or_else(|| {
        AccountDataError::InvalidRequest("Kraken futures API secret is required".into())
    })?;
    Ok(KrakenCredentials::new(
        account.secrets.api_key.clone(),
        account.secrets.api_secret.clone(),
        futures_api_key,
        futures_api_secret,
    ))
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
    use crate::account_store::{AccountSecrets, RuntimeAccount};
    use arb_domain::{InstrumentKind, InstrumentMetadata, RiskLimitSource};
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

        let (request, gate_contracts) = verifier.runtime_context(&account).await.unwrap();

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
        let (request, contracts) = verifier.runtime_context(&account).await.unwrap();
        assert!(request.instruments.is_empty());
        assert!(contracts.is_empty());
    }

    #[test]
    fn hyperliquid_initialization_rate_limit_is_retryable_but_client_errors_are_not() {
        for (status, retryable) in [(429, true), (400, false), (401, false)] {
            let error = order_build_error(arb_ports::OrderExecutionError::rejected(
                status,
                "init",
                "Hyperliquid initialization response",
            ));
            assert_eq!(error.is_retryable_read(), retryable, "status={status}");
        }
    }
}
