//! 应用层行情装配的集成验证，使用真实 SQLite 目录所有者和产品派生路由。
//! 验证保存状态与订阅协调及目录映射的连接；测试不访问交易所网络。

use adapter_gate::CrossExRouteTable;
use adapter_sqlite::SqlitePersistenceAdapter;
use anyhow::Result;
use arb_ports::{ControlStatePort, MarketPipelineControl, MarketRoute};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

use arb_domain::{
    Hedging, HedgingExecutionSettings, HedgingLeg, HedgingRecord, HedgingStatus, MarketType,
    PairCatalogEntry, StoredHedging, Subscription, Venue,
};
use arb_engine_core::{
    MarketChangeHub, MarketStore, PairCatalogStore, SubscriptionRegistry, TickStore,
    start_watched_scope_reconciliation,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use tokio::sync::Mutex;

async fn run_watched_pass(
    catalog: &Arc<PairCatalogStore>,
    state: &Arc<SqlitePersistenceAdapter>,
    registry: &Arc<SubscriptionRegistry>,
) {
    // The worker reconciles immediately, then observes cancellation before its next pass.
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    start_watched_scope_reconciliation(catalog.clone(), state.clone(), registry.clone(), shutdown)
        .join()
        .await;
}

#[derive(Default)]
struct FakePipelines(Mutex<HashMap<MarketRoute, HashSet<Subscription>>>);

#[async_trait]
impl MarketPipelineControl for FakePipelines {
    fn supports(&self, _route: MarketRoute) -> bool {
        true
    }

    async fn reconcile(&self, route: MarketRoute, desired: HashSet<Subscription>) -> Result<()> {
        self.0.lock().await.insert(route, desired);
        Ok(())
    }
}

#[tokio::test]
async fn disabled_hedgings_keep_shared_quotes_until_last_owner_is_deleted() {
    let database = std::env::temp_dir().join(format!(
        "arbitern-disabled-quote-owner-{}.sqlite3",
        std::process::id()
    ));
    let state = Arc::new(SqlitePersistenceAdapter::open(&database).unwrap());
    let legs = [Venue::Bybit, Venue::Bitget].map(|venue| HedgingLeg {
        venue,
        market_type: MarketType::Futures,
        instrument: "BTCUSDT".into(),
        account_id: "offline".into(),
    });
    for id in ["disabled-a", "disabled-b"] {
        state
            .insert_hedging(HedgingRecord {
                state: StoredHedging {
                    hedging: Hedging {
                        id: id.into(),
                        long: legs[0].clone(),
                        short: legs[1].clone(),
                        scale: Decimal::ONE,
                        quantity: Decimal::ZERO,
                        status: HedgingStatus::Disabled,
                        strategy: arb_domain::SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                        params: vec![Some(Decimal::ONE), Some(Decimal::ONE), Some(Decimal::ZERO)],
                        position_ladder: None,
                        created_at_ns: 1,
                    },
                    display_name: id.into(),
                    keyword: id.into(),
                    written_notional: None,
                },
                execution: HedgingExecutionSettings::default(),
            })
            .await
            .unwrap();
    }
    let catalog = Arc::new(PairCatalogStore::new());
    let changes = Arc::new(MarketChangeHub::new());
    let pipelines = Arc::new(FakePipelines::default());
    let registry = Arc::new(
        SubscriptionRegistry::new(
            legs.iter().map(|leg| (leg.venue, leg.market_type)),
            pipelines.clone(),
            Arc::new(TickStore::new()),
            changes.clone(),
            Arc::new(MarketStore::new()),
        )
        .unwrap(),
    );

    // Startup with disabled owners and an empty catalog must still admit both public legs.
    run_watched_pass(&catalog, &state, &registry).await;
    for leg in &legs {
        let entry = PairCatalogEntry::unclassified(leg.venue, leg.market_type, &leg.instrument);
        assert!(changes.subscribe(entry.pair_id()).await.is_some());
        assert_eq!(
            pipelines.0.lock().await[&(leg.venue, leg.market_type)].len(),
            1
        );
    }
    let subscribed = pipelines.0.lock().await.clone();
    state.delete_hedging("disabled-a").await.unwrap();
    run_watched_pass(&catalog, &state, &registry).await;
    assert_eq!(*pipelines.0.lock().await, subscribed);
    assert_eq!(
        state.list_hedgings().await.unwrap()[0].state.hedging.status,
        HedgingStatus::Disabled
    );
    state.delete_hedging("disabled-b").await.unwrap();
    run_watched_pass(&catalog, &state, &registry).await;
    assert!(pipelines.0.lock().await.values().all(HashSet::is_empty));
    for leg in &legs {
        let entry = PairCatalogEntry::unclassified(leg.venue, leg.market_type, &leg.instrument);
        assert!(changes.subscribe(entry.pair_id()).await.is_none());
    }
    std::fs::remove_file(database).unwrap();
}

#[tokio::test]
async fn route_reconciliation_reuses_upstream_group() {
    let catalog = Arc::new(PairCatalogStore::new());
    catalog
        .seed([
            PairCatalogEntry::new(
                Venue::Binance,
                MarketType::UsdmFutures,
                "BTCUSDT",
                "BTC",
                "USDT",
            ),
            PairCatalogEntry::new(
                Venue::GateCrossEx,
                MarketType::Futures,
                "BINANCE_FUTURE_BTC_USDT",
                "BTC",
                "USDT",
            ),
        ])
        .await;
    let routes = Arc::new(CrossExRouteTable::new());
    let (_, entries) = catalog.entries().await;
    assert!(routes.reconcile(&entries).is_empty());
}
