//! 生产运行时能力及用户手动架构图检查。
//!
//! `PipelineSpec` 是应用按需装配行情 Adapter 的输入；测试核对实际 Port 实现以及总览、执行图
//! 与 HTML 的语义。图中按职责聚合组件，不强制每个实现类型单独画节点。本模块不启动任务、
//! 不定义策略；图文检查保持 ignored，仅由用户手动执行。

use arb_domain::{MarketType, Venue};

/// 一条受支持物理行情管线的代码侧身份契约。
///
/// `arb-engine` 使用这些值校验按需创建的 Adapter 身份并为活动路由启动唯一 Consumer。所有
/// 活动实时管线最终进入同一个 `MarketIngestor`，由其先提交 `TickStore`，再发布允许合并的
/// 版本通知和按需逐帧历史流；参考数据则终止于 `MarketStore`。用户手动架构检查会把同一组能力与 Archify
/// 源文件的路由清单和渲染 HTML 对照。
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct PipelineSpec {
    pub runtime_name: &'static str,
    pub venue: Venue,
    pub market_type: MarketType,
}

macro_rules! pipeline {
    ($name:ident, $runtime:literal, $venue:expr, $market:expr) => {
        pub const $name: PipelineSpec = PipelineSpec {
            runtime_name: $runtime,
            venue: $venue,
            market_type: $market,
        };
    };
}

// 每个常量对应惰性工厂可创建的一条真实物理 Adapter 生命周期；不能只为文档占位。
pipeline!(OKX_PIPELINE, "OKX Swap", Venue::Okx, MarketType::Swap);
pipeline!(
    BINANCE_SPOT_PIPELINE,
    "Binance Spot",
    Venue::Binance,
    MarketType::Spot
);
pipeline!(
    BINANCE_CROSS_MARGIN_PIPELINE,
    "Binance Cross Margin",
    Venue::Binance,
    MarketType::CrossMargin
);
pipeline!(
    BINANCE_FUTURES_PIPELINE,
    "Binance USDⓈ-M",
    Venue::Binance,
    MarketType::UsdmFutures
);
pipeline!(OKX_SPOT_PIPELINE, "OKX Spot", Venue::Okx, MarketType::Spot);
pipeline!(
    OKX_CROSS_MARGIN_PIPELINE,
    "OKX Cross Margin",
    Venue::Okx,
    MarketType::CrossMargin
);
pipeline!(
    BINANCE_STOCK_PIPELINE,
    "Binance Stock",
    Venue::Binance,
    MarketType::Stock
);
pipeline!(
    BYBIT_FUTURES_PIPELINE,
    "Bybit Futures",
    Venue::Bybit,
    MarketType::Futures
);
pipeline!(
    BYBIT_SPOT_PIPELINE,
    "Bybit Spot",
    Venue::Bybit,
    MarketType::Spot
);
pipeline!(
    BITGET_FUTURES_PIPELINE,
    "Bitget Futures",
    Venue::Bitget,
    MarketType::Futures
);
pipeline!(
    BITGET_SPOT_PIPELINE,
    "Bitget Spot",
    Venue::Bitget,
    MarketType::Spot
);
pipeline!(
    GATE_FUTURES_PIPELINE,
    "Gate Futures",
    Venue::Gate,
    MarketType::Futures
);
pipeline!(
    GATE_SPOT_PIPELINE,
    "Gate Spot",
    Venue::Gate,
    MarketType::Spot
);
pipeline!(
    GATE_STOCK_PIPELINE,
    "Gate Stock",
    Venue::Gate,
    MarketType::Stock
);
pipeline!(
    GATE_CROSSEX_FUTURES_PIPELINE,
    "Gate CrossEx Futures",
    Venue::GateCrossEx,
    MarketType::Futures
);
pipeline!(
    GATE_CROSSEX_SPOT_PIPELINE,
    "Gate CrossEx Spot",
    Venue::GateCrossEx,
    MarketType::Spot
);
pipeline!(
    HYPERLIQUID_FUTURES_PIPELINE,
    "Hyperliquid Futures",
    Venue::Hyperliquid,
    MarketType::Futures
);
pipeline!(
    HYPERLIQUID_SPOT_PIPELINE,
    "Hyperliquid Spot",
    Venue::Hyperliquid,
    MarketType::Spot
);
pipeline!(
    KRAKEN_FUTURES_PIPELINE,
    "Kraken Futures",
    Venue::Kraken,
    MarketType::Futures
);
pipeline!(
    KRAKEN_SPOT_PIPELINE,
    "Kraken Spot",
    Venue::Kraken,
    MarketType::Spot
);
pipeline!(
    ASTER_FUTURES_PIPELINE,
    "Aster Futures",
    Venue::Aster,
    MarketType::Futures
);
pipeline!(
    ASTER_SPOT_PIPELINE,
    "Aster Spot",
    Venue::Aster,
    MarketType::Spot
);

/// 供惰性工厂与一致性测试枚举全部受支持生产管线的权威清单。
pub const PIPELINES: [PipelineSpec; 22] = [
    OKX_PIPELINE,
    BINANCE_SPOT_PIPELINE,
    BINANCE_CROSS_MARGIN_PIPELINE,
    BINANCE_FUTURES_PIPELINE,
    OKX_SPOT_PIPELINE,
    OKX_CROSS_MARGIN_PIPELINE,
    BINANCE_STOCK_PIPELINE,
    BYBIT_FUTURES_PIPELINE,
    BYBIT_SPOT_PIPELINE,
    BITGET_FUTURES_PIPELINE,
    BITGET_SPOT_PIPELINE,
    GATE_FUTURES_PIPELINE,
    GATE_SPOT_PIPELINE,
    GATE_STOCK_PIPELINE,
    GATE_CROSSEX_FUTURES_PIPELINE,
    GATE_CROSSEX_SPOT_PIPELINE,
    HYPERLIQUID_FUTURES_PIPELINE,
    HYPERLIQUID_SPOT_PIPELINE,
    KRAKEN_FUTURES_PIPELINE,
    KRAKEN_SPOT_PIPELINE,
    ASTER_FUTURES_PIPELINE,
    ASTER_SPOT_PIPELINE,
];

#[cfg(test)]
mod tests {
    // 保留真实 Adapter / Port 断言；绘图只检查聚合职责与重要关系，不约束旧图布局。
    use super::*;
    use crate::account_runtime::AccountRuntimeManager;
    use adapter_aster::{
        AsterFuturesAccountAdapter, AsterFuturesMarketDataAdapter, AsterFuturesOrderAdapter,
        AsterPairCatalogAdapter, AsterSpotAccountAdapter, AsterSpotMarketDataAdapter,
        AsterSpotOrderAdapter,
    };
    use adapter_binance::{
        BinanceCrossMarginAccountAdapter, BinanceCrossMarginMarketDataAdapter,
        BinancePairCatalogAdapter, BinanceSpotAccountAdapter, BinanceSpotMarketDataAdapter,
        BinanceSpotOrderAdapter, BinanceStockAccountAdapter, BinanceStockOrderAdapter,
        BinanceUsdmFuturesAccountAdapter, BinanceUsdmFuturesMarketDataAdapter,
        BinanceUsdmFuturesOrderAdapter,
    };
    use adapter_bitget::{
        BitgetFuturesAccountAdapter, BitgetFuturesOrderAdapter, BitgetPairCatalogAdapter,
        BitgetSpotAccountAdapter, BitgetSpotOrderAdapter,
    };
    use adapter_bybit::{
        BybitCrossMarginAccountAdapter, BybitCrossMarginOrderAdapter, BybitFuturesAccountAdapter,
        BybitFuturesOrderAdapter, BybitPairCatalogAdapter, BybitSpotAccountAdapter,
        BybitSpotOrderAdapter,
    };
    use adapter_gate::{
        GateCrossExCrossMarginAccountAdapter, GateCrossExCrossMarginOrderAdapter,
        GateCrossExFuturesAccountAdapter, GateCrossExFuturesOrderAdapter,
        GateCrossExPairCatalogAdapter, GateCrossExSpotAccountAdapter, GateCrossExSpotOrderAdapter,
        GateCrossExSwapAccountAdapter, GateCrossExSwapOrderAdapter, GateCrossMarginAccountAdapter,
        GateCrossMarginOrderAdapter, GateFuturesAccountAdapter, GateFuturesOrderAdapter,
        GatePairCatalogAdapter, GateSpotAccountAdapter, GateSpotOrderAdapter,
        GateStockOrderAdapter, GateSwapAccountAdapter, GateSwapOrderAdapter,
        GateUsdmFuturesAccountAdapter, GateUsdmFuturesOrderAdapter,
    };
    use adapter_hyperliquid::{
        HyperliquidFuturesAccountAdapter, HyperliquidFuturesOrderAdapter,
        HyperliquidPairCatalogAdapter, HyperliquidSpotAccountAdapter, HyperliquidSpotOrderAdapter,
    };
    use adapter_kraken::{
        KrakenFuturesAccountAdapter, KrakenFuturesOrderAdapter, KrakenPairCatalogAdapter,
        KrakenSpotAccountAdapter, KrakenSpotOrderAdapter,
    };
    use adapter_notification::NotificationHttpAdapter;
    use adapter_okx::{
        OkxCrossMarginAccountAdapter, OkxCrossMarginOrderAdapter, OkxPairCatalogAdapter,
        OkxSpotAccountAdapter, OkxSpotOrderAdapter, OkxSwapAccountAdapter,
        OkxSwapMarketDataAdapter, OkxSwapOrderAdapter,
    };
    use adapter_sqlite::SqlitePersistenceAdapter;
    use arb_domain::{MarketFrame, TICK_TYPE_COUNT};
    use arb_engine_core::{
        AccessTokenService, AccountSupervisor, EpisodeProjector, EpisodeReconciler, EpisodeSettler,
        HISTORICAL_RATE_SERIES_LIMIT, KLINE_SERIES_LIMIT, LedgerService, NotificationService,
    };
    use arb_ports::{
        AccessTokenStatePort, AccountCapabilityPort, AccountEventStreamPort, AccountSnapshotPort,
        ControlStatePort, EpisodeStatePort, ExecutionHistoryPort, ExecutionHistoryResolverPort,
        MarginAccountPort, MarketDataAdapter, NotificationDeliveryPort, NotificationStatePort,
        OperatorLogStatePort, OrderExecutionPort, OrderRecoveryPort, PairCatalogPort,
        PairCatalogStatePort, PersistencePort,
    };
    use serde::Deserialize;
    use std::collections::HashSet;
    use tokio::sync::mpsc;

    const ARCHITECTURE_JSON: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/system-architecture.architecture.json"
    ));
    const ARCHITECTURE_HTML: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/system-architecture.html"
    ));

    #[derive(Debug, Deserialize)]
    struct Diagram {
        meta: Meta,
        components: Vec<Component>,
        #[serde(default)]
        connections: Vec<Connection>,
        #[serde(default)]
        cards: Vec<Card>,
    }

    #[derive(Debug, Deserialize)]
    struct Meta {
        title: String,
        #[serde(default)]
        subtitle: String,
    }

    #[derive(Debug, Deserialize)]
    struct Component {
        id: String,
        r#type: String,
        label: String,
        #[serde(default)]
        sublabel: String,
        #[serde(default)]
        tag: String,
    }

    #[derive(Debug, Deserialize)]
    struct Connection {
        id: String,
        from: String,
        to: String,
        #[serde(default)]
        label: String,
    }

    #[derive(Debug, Deserialize)]
    struct Card {
        title: String,
        items: Vec<String>,
    }

    const EXECUTION_JSON: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/execution-architecture.architecture.json"
    ));
    const EXECUTION_HTML: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/execution-architecture.html"
    ));

    #[test]
    fn runtime_adapter_identities_match_pipeline_specs() {
        let (status_tx, _status_rx) = mpsc::channel(1);
        assert_adapter_identity(
            &OkxSwapMarketDataAdapter::new(status_tx.clone()),
            &OKX_PIPELINE,
        );
        assert_adapter_identity(
            &BinanceSpotMarketDataAdapter::new(status_tx.clone()),
            &BINANCE_SPOT_PIPELINE,
        );
        assert_adapter_identity(
            &BinanceCrossMarginMarketDataAdapter::new(status_tx.clone()),
            &BINANCE_CROSS_MARGIN_PIPELINE,
        );
        assert_adapter_identity(
            &BinanceUsdmFuturesMarketDataAdapter::new(status_tx.clone()),
            &BINANCE_FUTURES_PIPELINE,
        );
        let (status_tx, _status_rx) = mpsc::channel(32);
        assert_adapter_identity(
            &adapter_okx::new_spot_market_data_adapter(status_tx.clone()),
            &OKX_SPOT_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_okx::new_cross_margin_market_data_adapter(status_tx.clone()),
            &OKX_CROSS_MARGIN_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_binance::new_stock_market_data_adapter(status_tx.clone()),
            &BINANCE_STOCK_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_bybit::new_futures_market_data_adapter(status_tx.clone()),
            &BYBIT_FUTURES_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_bybit::new_spot_market_data_adapter(status_tx.clone()),
            &BYBIT_SPOT_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_bitget::new_futures_market_data_adapter(status_tx.clone()),
            &BITGET_FUTURES_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_bitget::new_spot_market_data_adapter(status_tx.clone()),
            &BITGET_SPOT_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_gate::new_futures_market_data_adapter(status_tx.clone()),
            &GATE_FUTURES_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_gate::new_spot_market_data_adapter(status_tx.clone()),
            &GATE_SPOT_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_gate::new_stock_market_data_adapter(status_tx.clone()),
            &GATE_STOCK_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_gate::new_cross_ex_futures_market_data_adapter(status_tx.clone()),
            &GATE_CROSSEX_FUTURES_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_gate::new_cross_ex_spot_market_data_adapter(status_tx.clone()),
            &GATE_CROSSEX_SPOT_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_hyperliquid::new_futures_market_data_adapter(status_tx.clone()),
            &HYPERLIQUID_FUTURES_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_hyperliquid::new_spot_market_data_adapter(status_tx.clone()),
            &HYPERLIQUID_SPOT_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_kraken::new_futures_market_data_adapter(status_tx.clone()),
            &KRAKEN_FUTURES_PIPELINE,
        );
        assert_adapter_identity(
            &adapter_kraken::new_spot_market_data_adapter(status_tx),
            &KRAKEN_SPOT_PIPELINE,
        );
        let (status_tx, _status_rx) = mpsc::channel(2);
        assert_adapter_identity(
            &AsterFuturesMarketDataAdapter::new(status_tx.clone()),
            &ASTER_FUTURES_PIPELINE,
        );
        assert_adapter_identity(
            &AsterSpotMarketDataAdapter::new(status_tx),
            &ASTER_SPOT_PIPELINE,
        );
    }
    #[test]
    fn pair_catalog_adapters_cover_every_runtime_venue() {
        fn assert_pair_catalog_state_adapter<T: PairCatalogStatePort>() {}

        assert_pair_catalog_state_adapter::<SqlitePersistenceAdapter>();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let adapters: [Box<dyn PairCatalogPort>; 9] = [
            Box::new(BinancePairCatalogAdapter::new()),
            Box::new(OkxPairCatalogAdapter::new()),
            Box::new(BybitPairCatalogAdapter::new()),
            Box::new(BitgetPairCatalogAdapter::new()),
            Box::new(GatePairCatalogAdapter::new()),
            Box::new(GateCrossExPairCatalogAdapter::new()),
            Box::new(HyperliquidPairCatalogAdapter::new()),
            Box::new(KrakenPairCatalogAdapter::new()),
            Box::new(AsterPairCatalogAdapter::new()),
        ];
        let venues = adapters
            .iter()
            .map(|adapter| adapter.venue())
            .collect::<HashSet<_>>();
        assert_eq!(venues.len(), adapters.len());
        assert_eq!(venues.len(), 9);

        let scopes = adapters
            .iter()
            .flat_map(|adapter| {
                adapter
                    .scopes()
                    .iter()
                    .map(move |scope| (adapter.venue(), scope))
            })
            .collect::<Vec<_>>();
        assert_eq!(scopes.len(), 19);
        let mut identities = HashSet::new();
        let mut routes = HashSet::new();
        for (venue, scope) in scopes {
            assert!(identities.insert((venue, scope.id)));
            assert!(!scope.label.is_empty());
            assert!(scope.endpoint.starts_with("https://"));
            assert!(!scope.market_types.is_empty());
            for &market_type in scope.market_types {
                assert!(routes.insert((venue, market_type)));
            }
        }
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn archify_source_matches_runtime_pipeline_contract() {
        let diagram = parse_diagram();

        let inventory = card_text(&diagram, "22 条受支持行情路由 · 不等于全部启动");
        for pipeline in PIPELINES {
            assert!(
                inventory.contains(pipeline.runtime_name),
                "missing {}",
                pipeline.runtime_name
            );
        }
        assert_connection(
            &diagram,
            "market-ingest",
            "market-pipelines",
            "market-state",
        );
        assert_connection(&diagram, "market-wake", "market-state", "trading-runtime");
        assert_card(
            &diagram,
            "行情 · 按需、内存、两条入口",
            &[
                "configured ∪ watched",
                "账户和 Episode 不拥有公共行情",
                "独立 9 个 PairCatalog Adapter / 19 个范围",
                "不产生 Tick",
                "PairStrategyWorker 仅监控价差",
            ],
        );
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn archify_source_matches_arbitern_order_and_history_adapter_contract() {
        fn assert_order_adapter<T: OrderExecutionPort + OrderRecoveryPort>() {}
        fn assert_arbitern_product<
            T: OrderExecutionPort + OrderRecoveryPort + ExecutionHistoryPort,
        >() {
        }

        assert_order_adapter::<BinanceSpotOrderAdapter>();
        assert_order_adapter::<BinanceUsdmFuturesOrderAdapter>();
        assert_order_adapter::<OkxSpotOrderAdapter>();
        assert_order_adapter::<OkxCrossMarginOrderAdapter>();
        assert_order_adapter::<OkxSwapOrderAdapter>();
        assert_order_adapter::<BybitSpotOrderAdapter>();
        assert_order_adapter::<BybitCrossMarginOrderAdapter>();
        assert_order_adapter::<BybitFuturesOrderAdapter>();
        assert_order_adapter::<BitgetSpotOrderAdapter>();
        assert_order_adapter::<BitgetFuturesOrderAdapter>();
        assert_order_adapter::<GateSpotOrderAdapter>();
        assert_order_adapter::<GateCrossMarginOrderAdapter>();
        assert_order_adapter::<GateSwapOrderAdapter>();
        assert_order_adapter::<GateFuturesOrderAdapter>();
        assert_order_adapter::<GateUsdmFuturesOrderAdapter>();
        assert_order_adapter::<GateCrossExSpotOrderAdapter>();
        assert_order_adapter::<GateCrossExCrossMarginOrderAdapter>();
        assert_order_adapter::<GateCrossExSwapOrderAdapter>();
        assert_order_adapter::<GateCrossExFuturesOrderAdapter>();
        assert_order_adapter::<HyperliquidSpotOrderAdapter>();
        assert_order_adapter::<HyperliquidFuturesOrderAdapter>();
        assert_order_adapter::<KrakenSpotOrderAdapter>();
        assert_order_adapter::<KrakenFuturesOrderAdapter>();

        assert_arbitern_product::<BinanceSpotOrderAdapter>();
        assert_arbitern_product::<BinanceUsdmFuturesOrderAdapter>();
        assert_arbitern_product::<BinanceStockOrderAdapter>();
        assert_arbitern_product::<BybitSpotOrderAdapter>();
        assert_arbitern_product::<BybitFuturesOrderAdapter>();
        assert_arbitern_product::<BitgetSpotOrderAdapter>();
        assert_arbitern_product::<BitgetFuturesOrderAdapter>();
        assert_arbitern_product::<GateSpotOrderAdapter>();
        assert_arbitern_product::<GateFuturesOrderAdapter>();
        assert_arbitern_product::<GateStockOrderAdapter>();
        assert_arbitern_product::<GateCrossExSpotOrderAdapter>();
        assert_arbitern_product::<GateCrossExFuturesOrderAdapter>();
        assert_arbitern_product::<OkxSpotOrderAdapter>();
        assert_arbitern_product::<OkxSwapOrderAdapter>();
        assert_arbitern_product::<HyperliquidSpotOrderAdapter>();
        assert_arbitern_product::<HyperliquidFuturesOrderAdapter>();
        assert_arbitern_product::<AsterSpotOrderAdapter>();
        assert_arbitern_product::<AsterFuturesOrderAdapter>();
        assert_arbitern_product::<KrakenSpotOrderAdapter>();
        assert_arbitern_product::<KrakenFuturesOrderAdapter>();
        let diagram = parse_diagram();
        assert_connection(
            &diagram,
            "execute-orders",
            "trading-runtime",
            "order-adapters",
        );
        assert_connection(
            &diagram,
            "send-orders",
            "order-adapters",
            "private-exchange",
        );
        assert_card(
            &diagram,
            "账户与执行 · 权威事实优先",
            &[
                "arbitern 20 个产品",
                "prepare/place/query/cancel/history",
                "ExecutionHistoryResolverPort",
                "精确账户与 MarketType",
                "Indeterminate",
            ],
        );
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn archify_source_matches_local_control_runtime_contract() {
        assert_local_control_adapter_contracts();
        let diagram = parse_diagram();
        assert_connection(&diagram, "ui-control", "control-ui", "control-api");
        assert_connection(&diagram, "control-sync", "control-api", "trading-runtime");
        assert_card(
            &diagram,
            "控制面 · 只负责控制与查询",
            &[
                "127.0.0.1:8787",
                "ARBITERN_AUTH_REQUIRED=true",
                "TOTP",
                "HttpOnly arbitern_session",
                "CSRF",
                "ControlStatePort",
                "arbitern_",
                "不提供通用 HTTP 下单端点",
            ],
        );
    }
    fn assert_local_control_adapter_contracts() {
        fn assert_control_state_adapter<T: ControlStatePort>() {}
        fn assert_notification_state_adapter<T: NotificationStatePort>() {}
        fn assert_access_token_state_adapter<T: AccessTokenStatePort>() {}
        fn assert_operator_log_state_adapter<T: OperatorLogStatePort>() {}
        fn assert_notification_delivery_adapter<T: NotificationDeliveryPort>() {}
        fn assert_object_safe<T: ?Sized>() {}

        assert_control_state_adapter::<SqlitePersistenceAdapter>();
        assert_notification_state_adapter::<SqlitePersistenceAdapter>();
        assert_access_token_state_adapter::<SqlitePersistenceAdapter>();
        assert_operator_log_state_adapter::<SqlitePersistenceAdapter>();
        assert_notification_delivery_adapter::<NotificationHttpAdapter>();
        assert_object_safe::<dyn ControlStatePort>();
        assert_object_safe::<dyn NotificationStatePort>();
        assert_object_safe::<dyn AccessTokenStatePort>();
        assert_object_safe::<dyn OperatorLogStatePort>();
        let _service_types = (
            std::any::TypeId::of::<NotificationService>(),
            std::any::TypeId::of::<AccessTokenService>(),
        );
    }
    fn assert_account_event_stream_implementations() {
        fn assert_port<T: AccountEventStreamPort>() {}

        assert_port::<BinanceSpotAccountAdapter>();
        assert_port::<BinanceCrossMarginAccountAdapter>();
        assert_port::<BinanceStockAccountAdapter>();
        assert_port::<BinanceUsdmFuturesAccountAdapter>();
        assert_port::<OkxSpotAccountAdapter>();
        assert_port::<OkxCrossMarginAccountAdapter>();
        assert_port::<OkxSwapAccountAdapter>();
        assert_port::<BybitSpotAccountAdapter>();
        assert_port::<BybitCrossMarginAccountAdapter>();
        assert_port::<BybitFuturesAccountAdapter>();
        assert_port::<BitgetSpotAccountAdapter>();
        assert_port::<BitgetFuturesAccountAdapter>();
        assert_port::<GateSpotAccountAdapter>();
        assert_port::<GateCrossMarginAccountAdapter>();
        assert_port::<GateSwapAccountAdapter>();
        assert_port::<GateFuturesAccountAdapter>();
        assert_port::<GateUsdmFuturesAccountAdapter>();
        assert_port::<GateCrossExSpotAccountAdapter>();
        assert_port::<GateCrossExCrossMarginAccountAdapter>();
        assert_port::<GateCrossExSwapAccountAdapter>();
        assert_port::<GateCrossExFuturesAccountAdapter>();
        assert_port::<HyperliquidSpotAccountAdapter>();
        assert_port::<HyperliquidFuturesAccountAdapter>();
        assert_port::<KrakenSpotAccountAdapter>();
        assert_port::<KrakenFuturesAccountAdapter>();
        assert_port::<AsterFuturesAccountAdapter>();
        assert_port::<AsterSpotAccountAdapter>();
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn archify_source_matches_hexagonal_account_convergence_contract() {
        fn assert_account_snapshot_port<T: AccountSnapshotPort>() {}
        fn assert_object_safe<T: ?Sized>() {}

        assert_account_snapshot_port::<BinanceSpotAccountAdapter>();
        assert_account_snapshot_port::<BinanceCrossMarginAccountAdapter>();
        assert_account_snapshot_port::<BinanceStockAccountAdapter>();
        assert_account_snapshot_port::<BinanceUsdmFuturesAccountAdapter>();
        assert_account_snapshot_port::<OkxSpotAccountAdapter>();
        assert_account_snapshot_port::<OkxCrossMarginAccountAdapter>();
        assert_account_snapshot_port::<OkxSwapAccountAdapter>();
        assert_account_snapshot_port::<BybitSpotAccountAdapter>();
        assert_account_snapshot_port::<BybitCrossMarginAccountAdapter>();
        assert_account_snapshot_port::<BybitFuturesAccountAdapter>();
        assert_account_snapshot_port::<BitgetSpotAccountAdapter>();
        assert_account_snapshot_port::<BitgetFuturesAccountAdapter>();
        assert_account_snapshot_port::<GateSpotAccountAdapter>();
        assert_account_snapshot_port::<GateCrossMarginAccountAdapter>();
        assert_account_snapshot_port::<GateSwapAccountAdapter>();
        assert_account_snapshot_port::<GateFuturesAccountAdapter>();
        assert_account_snapshot_port::<GateUsdmFuturesAccountAdapter>();
        assert_account_snapshot_port::<GateCrossExSpotAccountAdapter>();
        assert_account_snapshot_port::<GateCrossExCrossMarginAccountAdapter>();
        assert_account_snapshot_port::<GateCrossExSwapAccountAdapter>();
        assert_account_snapshot_port::<GateCrossExFuturesAccountAdapter>();
        assert_account_snapshot_port::<HyperliquidSpotAccountAdapter>();
        assert_account_snapshot_port::<HyperliquidFuturesAccountAdapter>();
        assert_account_snapshot_port::<KrakenSpotAccountAdapter>();
        assert_account_snapshot_port::<KrakenFuturesAccountAdapter>();
        assert_account_snapshot_port::<AsterFuturesAccountAdapter>();
        assert_account_snapshot_port::<AsterSpotAccountAdapter>();
        assert_account_event_stream_implementations();
        let _account_supervisor_type = std::any::TypeId::of::<AccountSupervisor>();
        let _account_runtime_manager_type = std::any::TypeId::of::<AccountRuntimeManager>();
        assert_object_safe::<dyn AccountEventStreamPort>();
        assert_object_safe::<dyn ExecutionHistoryPort>();
        assert_object_safe::<dyn ExecutionHistoryResolverPort>();
        assert_object_safe::<dyn AccountCapabilityPort>();
        assert_object_safe::<dyn MarginAccountPort>();
        let diagram = parse_diagram();
        assert_connection(
            &diagram,
            "exchange-facts",
            "private-exchange",
            "account-runtime",
        );
        assert_connection(&diagram, "apply-facts", "account-runtime", "account-mirror");
        assert_connection(&diagram, "read-mirror", "account-mirror", "trading-runtime");
        assert_card(
            &diagram,
            "账户与执行 · 权威事实优先",
            &[
                "首次快照成功后才注册",
                "Hyperliquid 5 秒",
                "私有流 / 产品轮询 + REST 对账",
            ],
        );
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn archify_source_matches_immutable_persistence_contract() {
        fn assert_persistence_adapter<T: PersistencePort>() {}

        assert_persistence_adapter::<SqlitePersistenceAdapter>();
        let _ledger_service_type = std::any::TypeId::of::<LedgerService>();
        let diagram = parse_diagram();
        assert_connection(
            &diagram,
            "archive-facts",
            "account-mirror",
            "background-persistence",
        );
        assert_connection(
            &diagram,
            "persist-background",
            "background-persistence",
            "sqlite",
        );
        assert_card(
            &diagram,
            "账户与执行 · 权威事实优先",
            &[
                "ExchangeEventHub",
                "LedgerService",
                "control/ledger.sqlite3",
                "成功后 EpisodeProjector 才折叠",
            ],
        );
        assert_card(
            &diagram,
            "后台三条独立分支 · 不是一个热路径服务",
            &["PersistencePort", "不可变事实", "日志不是交易事实源"],
        );
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn archify_source_matches_episode_projection_contract() {
        fn assert_episode_state_adapter<T: EpisodeStatePort>() {}

        assert_episode_state_adapter::<SqlitePersistenceAdapter>();
        let _projector_type = std::any::TypeId::of::<EpisodeProjector>();
        let _settler_type = std::any::TypeId::of::<EpisodeSettler>();
        let _reconciler_type = std::any::TypeId::of::<EpisodeReconciler>();
        let diagram = parse_diagram();
        assert_card(
            &diagram,
            "后台三条独立分支 · 不是一个热路径服务",
            &["EpisodeSettler / Reconciler", "EpisodeStatePort"],
        );
        assert_card(
            &diagram,
            "账户与执行 · 权威事实优先",
            &["多匹配不选首条", "成功后 EpisodeProjector 才折叠"],
        );
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn every_pipeline_converges_on_the_shared_ingestor_and_stores() {
        let diagram = parse_diagram();
        assert_card(
            &diagram,
            "行情 · 按需、内存、两条入口",
            &[
                "唯一 Consumer → MarketIngestor",
                "先原子提交唯一 TickStore，再发 Watch",
                "MarketStoreWriter 写唯一 MarketStore",
                "不走实时队列",
            ],
        );
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn architecture_exposes_the_shared_store_key_contract() {
        let diagram = parse_diagram();
        let text = card_text(&diagram, "行情 · 按需、内存、两条入口");
        for expected in [
            format!("{TICK_TYPE_COUNT} 个 Tick 槽"),
            format!("最多 {KLINE_SERIES_LIMIT} 条"),
            format!("最多 {HISTORICAL_RATE_SERIES_LIMIT} 条"),
            "Instrument / KlineSeries / HistoricalRateSeries".to_owned(),
            "同键到达覆盖".to_owned(),
        ] {
            assert!(text.contains(&expected), "missing {expected}");
        }
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn every_realtime_pipeline_exposes_exactly_one_consumer() {
        let (status_tx, _status_rx) = mpsc::channel(1);
        let adapters: Vec<Box<dyn MarketDataAdapter>> = vec![
            Box::new(OkxSwapMarketDataAdapter::new(status_tx.clone())),
            Box::new(BinanceSpotMarketDataAdapter::new(status_tx.clone())),
            Box::new(BinanceCrossMarginMarketDataAdapter::new(status_tx.clone())),
            Box::new(BinanceUsdmFuturesMarketDataAdapter::new(status_tx.clone())),
            Box::new(adapter_okx::new_spot_market_data_adapter(status_tx.clone())),
            Box::new(adapter_okx::new_cross_margin_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_binance::new_stock_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_bybit::new_futures_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_bybit::new_spot_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_bitget::new_futures_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_bitget::new_spot_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_gate::new_futures_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_gate::new_spot_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_gate::new_stock_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_gate::new_cross_ex_futures_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_gate::new_cross_ex_spot_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_hyperliquid::new_futures_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_hyperliquid::new_spot_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_kraken::new_futures_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(adapter_kraken::new_spot_market_data_adapter(
                status_tx.clone(),
            )),
            Box::new(AsterFuturesMarketDataAdapter::new(status_tx.clone())),
            Box::new(AsterSpotMarketDataAdapter::new(status_tx)),
        ];

        assert_eq!(adapters.len(), PIPELINES.len());
        for adapter in adapters {
            assert!(adapter.take_realtime_receiver().is_some());
            assert!(adapter.take_realtime_receiver().is_none());
        }
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn every_realtime_queue_ingress_is_a_fixed_market_frame() {
        let diagram = parse_diagram();
        let text = card_text(&diagram, "行情 · 按需、内存、两条入口");
        assert!(text.contains(&format!(
            "MarketFrame[{}B]",
            std::mem::size_of::<MarketFrame>()
        )));
        assert!(text.contains("容量 8192 MPSC"));
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn subscription_watch_is_internal_to_each_adapter_boundary() {
        let diagram = parse_diagram();
        assert_card(
            &diagram,
            "行情 · 按需、内存、两条入口",
            &["每个活动 Adapter：内部单一 subscription watch → WS / REST"],
        );
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn archify_source_matches_tick_repair_and_history_runtime() {
        let diagram: Diagram = serde_json::from_str(EXECUTION_JSON).expect("execution JSON");
        assert_connection(&diagram, "watch-normal", "market-watch", "hedging-runtime");
        assert_connection(
            &diagram,
            "normal-execute",
            "hedging-runtime",
            "pair-executor",
        );
        assert_connection(&diagram, "scan-repair", "repair-scan", "repair-coordinator");
        assert_connection(
            &diagram,
            "repair-execute",
            "repair-coordinator",
            "single-executor",
        );
        assert_connection(&diagram, "normal-lock", "hedging-runtime", "pair-locks");
        assert_connection(&diagram, "repair-lock", "repair-coordinator", "pair-locks");
        assert_connection(
            &diagram,
            "normal-order-port",
            "pair-executor",
            "order-adapters",
        );
        assert_connection(
            &diagram,
            "single-order-port",
            "single-executor",
            "order-adapters",
        );
        assert_connection(&diagram, "normal-log", "hedging-runtime", "trace-log");
        assert_connection(&diagram, "repair-log", "repair-coordinator", "trace-log");
        assert!(!diagram.connections.iter().any(|edge| matches!(
            edge.from.as_str(),
            "market-watch" | "hedging-runtime"
        ) && edge.to == "repair-coordinator"));
        assert_card(
            &diagram,
            "共享输入 · 只读进程内状态",
            &[
                "RuntimeHedgingStore",
                "Worker 内预编译 Formula",
                "不保存编译器或 Formula 程序",
                "不进入 Tick→place",
            ],
        );
        assert_card(
            &diagram,
            "正常路径 · 任一腿不就绪都不单独下单",
            &[
                "无 pending Intent",
                "按 scale 精确平衡",
                "不是仓位平衡容差",
                "两腿都 Ready",
                "全部必要 prepare 成功",
                "不创建、唤醒或移交补仓任务",
            ],
        );
        assert_card(
            &diagram,
            "独立补仓 · 自主发现、持锁到权威收敛",
            &[
                "每 150ms",
                "FillLess",
                "ReduceMore",
                "Indeterminate Intent 保留",
                "权威仓位恢复精确平衡",
                "才释放补仓锁",
            ],
        );
        assert_card(
            &diagram,
            "日志边界 · 返回不等于收敛",
            &[
                "一次批次 try_send",
                "不等待、重试",
                "trade.*.completed 只表示 Future 返回",
                "trade.*.converged 只表示权威事实确认平衡",
                "recover Trace",
            ],
        );
        let overview = parse_diagram();
        assert_connection(
            &overview,
            "archive-spreads",
            "market-state",
            "background-persistence",
        );
        assert_card(
            &overview,
            "后台三条独立分支 · 不是一个热路径服务",
            &[
                "SpreadHistoryPort",
                "control/spread-history.sqlite3",
                "每秒批写",
                "保留 30 天",
                "只保留 3 天",
            ],
        );
    }
    #[test]
    #[ignore = "run manually via scripts/check-architecture.sh"]
    fn rendered_html_matches_archify_source_semantics() {
        for (source, html) in [
            (ARCHITECTURE_JSON, ARCHITECTURE_HTML),
            (EXECUTION_JSON, EXECUTION_HTML),
        ] {
            let diagram: Diagram = serde_json::from_str(source).expect("diagram JSON");
            assert_rendered_html(&diagram, html);
        }
    }
    fn assert_rendered_html(diagram: &Diagram, html: &str) {
        let rendered_node_count = html
            .lines()
            .filter(|line| line.trim_start().starts_with("<g id=\"node-"))
            .count();
        assert_eq!(rendered_node_count, diagram.components.len());

        for component in &diagram.components {
            let marker = format!("<g id=\"node-{}\"", component.id);
            let line = html
                .lines()
                .find(|line| line.contains(&marker))
                .unwrap_or_else(|| panic!("HTML is missing component {}", component.id));
            for expected in [
                format!("data-node-id=\"{}\"", escape_html(&component.id)),
                format!("data-node-label=\"{}\"", escape_html(&component.label)),
                format!("data-node-kind=\"{}\"", escape_html(&component.r#type)),
            ] {
                assert!(
                    line.contains(&expected),
                    "HTML component {} is stale: missing {expected}",
                    component.id
                );
            }
            for (attribute, value) in [
                ("data-node-sublabel", component.sublabel.as_str()),
                ("data-node-tag", component.tag.as_str()),
            ] {
                if !value.is_empty() {
                    let expected = format!("{attribute}=\"{}\"", escape_html(value));
                    assert!(
                        line.contains(&expected),
                        "HTML component {} is stale: missing {expected}",
                        component.id
                    );
                }
            }
        }

        let rendered_edge_ids = html_attribute_values(html, "data-edge-id=\"");
        let source_edge_ids: HashSet<_> = diagram
            .connections
            .iter()
            .map(|connection| connection.id.as_str())
            .collect();
        assert_eq!(rendered_edge_ids, source_edge_ids);

        for connection in &diagram.connections {
            let edge_line = html
                .lines()
                .find(|line| {
                    line.contains(&format!("data-edge-id=\"{}\"", escape_html(&connection.id)))
                        && line.contains(&format!(
                            "data-edge-from=\"{}\"",
                            escape_html(&connection.from)
                        ))
                        && line
                            .contains(&format!("data-edge-to=\"{}\"", escape_html(&connection.to)))
                })
                .unwrap_or_else(|| panic!("HTML is missing connection {}", connection.id));
            if !connection.label.is_empty() {
                assert!(
                    edge_line.contains(&format!(
                        "data-edge-label=\"{}\"",
                        escape_html(&connection.label)
                    )),
                    "HTML connection {} has a stale label",
                    connection.id
                );
            }
        }

        for visible_text in std::iter::once(diagram.meta.title.as_str())
            .chain(std::iter::once(diagram.meta.subtitle.as_str()))
            .chain(diagram.cards.iter().flat_map(|card| {
                std::iter::once(card.title.as_str()).chain(card.items.iter().map(String::as_str))
            }))
        {
            assert!(
                html.contains(&escape_html(visible_text)),
                "HTML is missing architecture text: {visible_text}"
            );
        }
    }
    fn parse_diagram() -> Diagram {
        serde_json::from_str(ARCHITECTURE_JSON).expect("architecture JSON must parse")
    }
    fn assert_adapter_identity(adapter: &impl MarketDataAdapter, pipeline: &PipelineSpec) {
        assert_eq!(adapter.venue(), pipeline.venue);
        assert_eq!(adapter.market_type(), pipeline.market_type);
    }
    fn card_text(diagram: &Diagram, title: &str) -> String {
        diagram
            .cards
            .iter()
            .find(|card| card.title == title)
            .unwrap_or_else(|| panic!("missing card: {title}"))
            .items
            .join("\n")
    }
    fn assert_card(diagram: &Diagram, title: &str, facts: &[&str]) {
        let text = card_text(diagram, title);
        for fact in facts {
            assert!(text.contains(fact), "missing fact in {title}: {fact}");
        }
    }
    fn assert_connection(diagram: &Diagram, id: &str, from: &str, to: &str) {
        let edge = diagram
            .connections
            .iter()
            .find(|edge| edge.id == id)
            .unwrap_or_else(|| panic!("missing connection: {id}"));
        assert_eq!(edge.from, from, "{id}");
        assert_eq!(edge.to, to, "{id}");
        for endpoint in [from, to] {
            assert!(diagram.components.iter().any(|node| node.id == endpoint));
        }
    }
    fn escape_html(input: &str) -> String {
        input
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }
    fn html_attribute_values<'a>(html: &'a str, prefix: &str) -> HashSet<&'a str> {
        let mut values = HashSet::new();
        let mut remainder = html;
        while let Some(start) = remainder.find(prefix) {
            let value_start = start + prefix.len();
            let tail = &remainder[value_start..];
            let end = tail.find('"').expect("HTML attribute must be closed");
            values.insert(&tail[..end]);
            remainder = &tail[end + 1..];
        }
        values
    }
}
