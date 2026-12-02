//! 應用層控制狀態集成測試，驗證 `OpportunityRuntime` 與 SQLite Port 的持久化邊界。
//!
//! 測試只使用目錄內的訂閱與行情 fake，不連接交易所；control-api crate 的單元測試
//! 使用 Port fake 保持協議測試隔離，而真實 SQLite reopen 語義在應用層保留。

use adapter_sqlite::SqlitePersistenceAdapter;
use anyhow::Result;
use arb_domain::{
    Hedging, HedgingExecutionSettings, HedgingLeg, HedgingRecord, HedgingStatus, MarketType,
    PairCatalogEntry, PairDefinitionLeg, SPREAD_THRESHOLD_POSITION_STRATEGY_ID, StoredHedging,
    Subscription, Venue,
};
use arb_engine_core::opportunity_runtime::{
    OpportunityObserver, OpportunityRequest, OpportunityRuntime,
};
use arb_engine_core::{
    MarketChangeHub, MarketStore, PairCatalogStore, SubscriptionRegistry, TickStore,
};
use arb_ports::{ControlStatePort, MarketPipelineControl, MarketRoute};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct FakePipelines;

#[async_trait]
impl MarketPipelineControl for FakePipelines {
    fn supports(&self, _: MarketRoute) -> bool {
        true
    }

    async fn reconcile(&self, _: MarketRoute, _: HashSet<Subscription>) -> Result<()> {
        Ok(())
    }
}

struct NoopObserver;

#[async_trait]
impl OpportunityObserver for NoopObserver {
    async fn observe(
        &self,
        _: arb_domain::PairDefinition,
        mut state: watch::Receiver<arb_engine_core::PairStrategyState>,
        shutdown: CancellationToken,
    ) {
        tokio::select! {
            () = shutdown.cancelled() => {},
            _ = state.changed() => {},
        }
    }

    async fn remove(&self, _: &str) {}
}

async fn runtime(
    state: Arc<SqlitePersistenceAdapter>,
    markets: &[(&str, Venue, MarketType)],
    shutdown: CancellationToken,
) -> OpportunityRuntime {
    let catalog = Arc::new(PairCatalogStore::new());
    catalog
        .seed(markets.iter().map(|(instrument, venue, market_type)| {
            PairCatalogEntry::unclassified(*venue, *market_type, *instrument)
        }))
        .await;
    let routes = markets
        .iter()
        .map(|(_, venue, market_type)| (*venue, *market_type))
        .collect::<HashSet<_>>();
    let pipelines = Arc::new(FakePipelines);
    let ticks = Arc::new(TickStore::new());
    let changes = Arc::new(MarketChangeHub::new());
    let subscriptions = Arc::new(
        SubscriptionRegistry::new(
            routes,
            pipelines,
            ticks.clone(),
            changes.clone(),
            Arc::new(MarketStore::new()),
        )
        .unwrap(),
    );
    OpportunityRuntime::new(
        Arc::new(NoopObserver),
        ticks,
        changes,
        catalog,
        subscriptions,
        None,
        shutdown.child_token(),
        state,
        shutdown,
    )
}

fn leg(venue: Venue, market_type: MarketType, instrument: &str) -> PairDefinitionLeg {
    PairDefinitionLeg {
        venue,
        market_type,
        instrument: instrument.into(),
        slippage_ticks: None,
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn control_state_workflow_preserves_monitor_and_hedging_data_across_reopen() {
    let path = std::env::temp_dir().join(format!(
        "arbitern-control-state-{}-{}.sqlite3",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let _ = std::fs::remove_file(&path);
    let state = Arc::new(SqlitePersistenceAdapter::open(&path).unwrap());
    let shutdown = CancellationToken::new();
    let runtime = runtime(
        state.clone(),
        &[
            ("BTC-USDT-SWAP", Venue::Okx, MarketType::Swap),
            ("BTCUSDT", Venue::Binance, MarketType::UsdmFutures),
            ("ETHUSDT", Venue::Binance, MarketType::UsdmFutures),
        ],
        shutdown.clone(),
    )
    .await;

    let monitor = runtime
        .create(OpportunityRequest {
            first: leg(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP"),
            second: leg(Venue::Binance, MarketType::UsdmFutures, "BTCUSDT"),
            key_spread_threshold_bps: Some(Decimal::from(20_u32)),
            regression_ratio: None,
        })
        .await
        .unwrap();
    let original_created_at_ns = monitor.created_at_ns;
    let updated = runtime
        .update(
            &monitor.id,
            OpportunityRequest {
                first: leg(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP"),
                second: leg(Venue::Binance, MarketType::UsdmFutures, "ETHUSDT"),
                key_spread_threshold_bps: Some(Decimal::from(25_u32)),
                regression_ratio: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.id, monitor.id);
    assert_eq!(updated.created_at_ns, original_created_at_ns);
    assert_eq!(updated.second.instrument, "ETHUSDT");
    assert_eq!(state.list_pair_definitions().await.unwrap().len(), 1);

    runtime.delete(&monitor.id).await.unwrap();
    assert!(state.list_pair_definitions().await.unwrap().is_empty());
    assert_eq!(
        state.list_deleted_pair_definition_ids().await.unwrap(),
        vec![monitor.id.clone()]
    );
    shutdown.cancel();
    runtime.join().await;
    drop(runtime);
    drop(state);

    let reopened = Arc::new(SqlitePersistenceAdapter::open(&path).unwrap());
    assert!(reopened.list_pair_definitions().await.unwrap().is_empty());
    assert_eq!(
        reopened.list_deleted_pair_definition_ids().await.unwrap(),
        vec![monitor.id]
    );

    let hedging_id = "hedging-workflow-id";
    let long = HedgingLeg {
        venue: Venue::Binance,
        market_type: MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        account_id: "binance-main".into(),
    };
    let short = HedgingLeg {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: "BTC-USDT-SWAP".into(),
        account_id: "okx-main".into(),
    };
    reopened
        .insert_hedging(HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: hedging_id.into(),
                    long: long.clone(),
                    short: short.clone(),
                    scale: Decimal::ONE,
                    quantity: Decimal::ZERO,
                    status: HedgingStatus::Disabled,
                    strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                    params: vec![
                        Some(Decimal::from(1_000_u32)),
                        Some(Decimal::from(80_u32)),
                        Some(Decimal::from(10_u32)),
                    ],
                    position_ladder: None,
                    created_at_ns: 1_700_000_000_123_000_000,
                },
                display_name: "BTC 跨市场".into(),
                keyword: "btc-cross-market".into(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings::default(),
        })
        .await
        .unwrap();
    reopened.close_hedging(hedging_id).await.unwrap();
    let closed = reopened.load_hedging(hedging_id).await.unwrap().unwrap();
    assert_eq!(closed.state.hedging.status, HedgingStatus::ReduceOnly);
    assert_eq!(closed.state.hedging.quantity, Decimal::ZERO);
    assert_eq!(closed.state.hedging.long, long);
    assert_eq!(closed.state.hedging.short, short);

    let mut next = closed.state.hedging.clone();
    std::mem::swap(&mut next.long, &mut next.short);
    next.quantity = Decimal::ZERO;
    next.status = HedgingStatus::Disabled;
    next.params = vec![
        Some(Decimal::from(1_200_u32)),
        Some(Decimal::from(120_u32)),
        Some(Decimal::from(20_u32)),
    ];
    let updated_execution = HedgingExecutionSettings {
        mode: arb_domain::TradingMode::Slow,
        notional: Some(arb_domain::HedgingNotionalExecutionSettings {
            max_position_notional: Decimal::from(1_200_u32),
        }),
        long_slippage_ticks: 7,
        short_slippage_ticks: 7,
        ..HedgingExecutionSettings::default()
    };
    let updated = reopened
        .update_hedging(
            arb_domain::HedgingUpdate {
                id: hedging_id.into(),
                display_name: "BTC 跨市场换腿".into(),
                long: next.long.clone(),
                short: next.short.clone(),
                scale: next.scale,
                quantity: next.quantity,
                status: next.status,
                strategy: next.strategy.clone(),
                params: next.params.clone(),
                position_ladder: None,
                execution: updated_execution,
            },
            "btc-cross-market-updated".into(),
        )
        .await
        .unwrap();
    assert_eq!(updated.hedging.id, hedging_id);
    assert_eq!(updated.display_name, "BTC 跨市场换腿");
    assert_eq!(updated.hedging.long, short);
    assert_eq!(updated.hedging.short, long);
    assert_eq!(updated.hedging.params, next.params);
    let updated_record = reopened.load_hedging(hedging_id).await.unwrap().unwrap();
    assert_eq!(updated_record.state.hedging.status, HedgingStatus::Disabled);
    assert_eq!(
        updated_record
            .execution
            .notional
            .unwrap()
            .max_position_notional,
        Decimal::from(1_200_u32)
    );
    assert_eq!(updated_record.execution.long_slippage_ticks, 7);
    assert_eq!(updated_record.execution.short_slippage_ticks, 7);
    assert_eq!(updated_record.execution.mode, arb_domain::TradingMode::Slow);

    drop(reopened);
    let reopened = Arc::new(SqlitePersistenceAdapter::open(&path).unwrap());
    let persisted = reopened.load_hedging(hedging_id).await.unwrap().unwrap();
    assert_eq!(persisted.state.hedging.id, hedging_id);
    assert_eq!(persisted.state.display_name, "BTC 跨市场换腿");
    assert_eq!(persisted.state.hedging.long, short);
    assert_eq!(persisted.state.hedging.short, long);
    assert_eq!(persisted.state.hedging.status, HedgingStatus::Disabled);
    assert_eq!(persisted.state.hedging.params, next.params);
    assert_eq!(
        persisted.state.hedging.created_at_ns,
        1_700_000_000_123_000_000
    );
    assert_eq!(persisted.state.written_notional, None);
    assert_eq!(persisted.execution.long_slippage_ticks, 7);
    assert_eq!(persisted.execution.short_slippage_ticks, 7);
    assert_eq!(persisted.execution.mode, arb_domain::TradingMode::Slow);
    reopened.delete_hedging(hedging_id).await.unwrap();
    assert!(reopened.load_hedging(hedging_id).await.unwrap().is_none());
    drop(reopened);
    let reopened_after_delete = Arc::new(SqlitePersistenceAdapter::open(&path).unwrap());
    assert!(
        reopened_after_delete
            .load_hedging(hedging_id)
            .await
            .unwrap()
            .is_none()
    );
    let _ = std::fs::remove_file(path);
}
