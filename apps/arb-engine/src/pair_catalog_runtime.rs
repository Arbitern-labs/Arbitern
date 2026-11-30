//! 交易对目录刷新、行情 owner scope 与 Gate `CrossEx` 路由协调。
//!
//! 本模块把每个 Venue 拆成可独立提交的子市场目录，错峰并限流刷新；成功时把实际返回条目
//! upsert 到 `SQLite` 与内存，未返回条目继续保留，失败时按指数退避并使用 last-known-good；
//! 正常刷新和短暂失败不写日志，同一子市场连续失败三次时才记录一次 `WARN`。
//! 同时为全部已保存 Hedging（含停用）和监控计算 watched scope，让 Gate `CrossEx` 上游映射
//! 与公共目录保持一致；停用只影响交易执行，删除最后一个 owner 才释放公共行情订阅。
//! 卡片腿涉及不同稳定币时，watched scope 同时包含对应的 `稳定币/USDT` 汇率来源现货对。
//! 它只协调目录和订阅所有权，不解析交易所目录响应、不消费实时行情，也不把目录缺失解释为
//! 停止交易的信号。

use crate::{
    runtime_support::{WorkerBackoff, unix_timestamp_ms, wait_or_cancel},
    subscription_registry::SubscriptionRegistry,
};
use adapter_gate::CrossExRouteTable;
use anyhow::{Result, anyhow};
use arb_domain::{HedgingLeg, MarketType, PairCatalogEntry, PairDefinitionLeg, Venue};
use arb_engine_core::PairCatalogStore;
use arb_ports::{
    ControlStatePort, PairCatalogError, PairCatalogPort, PairCatalogScope, PairCatalogStateError,
    PairCatalogStatePort,
};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt,
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Semaphore, task::JoinHandle};
use tokio_util::sync::CancellationToken;

/// `arbitern` 0.0.80 refreshes every exchange product catalog every five minutes (`ui = 300000`).
const REFRESH_INTERVAL: Duration = Duration::from_mins(5);
const CATALOG_START_STAGGER: Duration = Duration::from_millis(750);
const MAX_CONCURRENT_CATALOG_FETCHES: usize = 2;
const CROSS_EX_RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
const WATCHED_SCOPE_RECONCILE_INTERVAL: Duration = Duration::from_secs(1);
const CATALOG_WARN_AFTER_CONSECUTIVE_FAILURES: u32 = 3;

type MarketRoute = (Venue, MarketType);
type WatchedInstrument = (Venue, MarketType, String);

/// 所有 Venue 目录刷新任务的生命周期句柄。
pub(crate) struct RunningPairCatalog {
    tasks: Vec<JoinHandle<()>>,
}

#[derive(Debug)]
enum CatalogRefreshError {
    Fetch(PairCatalogError),
    State(PairCatalogStateError),
    Clock(String),
}

impl fmt::Display for CatalogRefreshError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(error) => error.fmt(formatter),
            Self::State(error) => error.fmt(formatter),
            Self::Clock(error) => {
                write!(formatter, "cannot timestamp pair catalog refresh: {error}")
            }
        }
    }
}

impl Error for CatalogRefreshError {}

pub(crate) struct RunningCrossExRouting {
    task: JoinHandle<()>,
}

impl RunningCrossExRouting {
    pub(crate) async fn join(self) {
        let _ = self.task.await;
    }
}

/// 让 Gate `CrossEx` 上游路由与进程级公共目录保持一致。
pub(crate) fn start_cross_ex_routing(
    catalog: Arc<PairCatalogStore>,
    routes: Arc<CrossExRouteTable>,
    shutdown: CancellationToken,
) -> RunningCrossExRouting {
    let task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(CROSS_EX_RECONCILE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut applied_version = None;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let (version, entries) = catalog.entries().await;
                    if applied_version == Some(version) {
                        continue;
                    }
                    let corrected = routes.reconcile(&entries);
                    if !corrected.is_empty() {
                        catalog.seed(corrected).await;
                    }
                    applied_version = Some(catalog.entries().await.0);
                }
            }
        }
    });
    RunningCrossExRouting { task }
}

impl RunningPairCatalog {
    pub(crate) async fn join(self) {
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

pub(crate) struct RunningWatchedScope {
    task: JoinHandle<()>,
}

impl RunningWatchedScope {
    pub(crate) async fn join(self) {
        let _ = self.task.await;
    }
}

/// 每秒重算全部已保存 Hedging 与 `market.watch` 明确拥有的 BBO 币对。
pub(crate) fn start_watched_scope_reconciliation(
    store: Arc<PairCatalogStore>,
    control: Arc<dyn ControlStatePort>,
    subscriptions: Arc<SubscriptionRegistry>,
    shutdown: CancellationToken,
) -> RunningWatchedScope {
    let task = tokio::spawn(async move {
        let mut backoff = WorkerBackoff::default();
        let mut applied_scope = None;
        loop {
            let delay = match reconcile_fast_scope(
                &store,
                control.as_ref(),
                &subscriptions,
                &mut applied_scope,
            )
            .await
            {
                Ok(()) => {
                    backoff.reset();
                    WATCHED_SCOPE_RECONCILE_INTERVAL
                }
                Err(error) => {
                    let delay = backoff.failure_delay();
                    tracing::warn!(%error, retry_ms = delay.as_millis(), "监控 BBO 范围协调失败，将退避后重试");
                    delay
                }
            };
            if !wait_or_cancel(&shutdown, delay).await {
                break;
            }
        }
    });
    RunningWatchedScope { task }
}

async fn reconcile_fast_scope(
    store: &PairCatalogStore,
    control: &dyn ControlStatePort,
    subscriptions: &SubscriptionRegistry,
    applied_scope: &mut Option<(u64, HashSet<WatchedInstrument>)>,
) -> Result<()> {
    let hedgings = control
        .list_hedgings()
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    let definitions = control
        .list_pair_definitions()
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    let mut targets = HashSet::new();
    for record in hedgings {
        targets.insert(hedging_leg_instrument(&record.state.hedging.long));
        targets.insert(hedging_leg_instrument(&record.state.hedging.short));
    }
    for definition in definitions {
        targets.insert(definition_leg_instrument(&definition.first));
        targets.insert(definition_leg_instrument(&definition.second));
    }
    if targets.is_empty()
        && applied_scope
            .as_ref()
            .is_some_and(|(_, previous)| previous.is_empty())
    {
        return Ok(());
    }
    let (version, entries) = store.entries().await;
    if applied_scope.as_ref() == Some(&(version, targets.clone())) {
        return Ok(());
    }
    let (mut watched, _) = resolve_watched_entries(&targets, entries.clone());
    // 跨稳定币卡片需要汇率来源盘口；它们与卡片腿共享同一 owner 生命周期。
    watched.extend(crate::stable_fx_runtime::fx_watch_entries(
        &entries, &watched,
    ));
    subscriptions.reconcile_watched_catalog(&watched).await?;
    *applied_scope = Some((version, targets));
    Ok(())
}

const fn normalize_route(venue: Venue, market_type: MarketType) -> MarketRoute {
    match (venue, market_type) {
        (Venue::Gate, MarketType::CrossExFutures) => (Venue::GateCrossEx, MarketType::Futures),
        (Venue::Gate, MarketType::CrossExSpot) => (Venue::GateCrossEx, MarketType::Spot),
        route => route,
    }
}

fn hedging_leg_instrument(leg: &HedgingLeg) -> WatchedInstrument {
    let (venue, market_type) = normalize_route(leg.venue, leg.market_type);
    (venue, market_type, leg.instrument.clone())
}

fn definition_leg_instrument(leg: &PairDefinitionLeg) -> WatchedInstrument {
    let (venue, market_type) = normalize_route(leg.venue, leg.market_type);
    (venue, market_type, leg.instrument.clone())
}

fn catalog_instrument(entry: &PairCatalogEntry) -> WatchedInstrument {
    (entry.venue, entry.market_type, entry.instrument.clone())
}

/// 目录只补充 owner 的展示元数据，不能决定持久化 owner 是否仍然有效。目录缓存尚未恢复、
/// 首刷失败或响应漏项时，使用保存的 identity 构造最小订阅，后续由实时行情是否到达决定状态。
fn resolve_watched_entries(
    targets: &HashSet<WatchedInstrument>,
    entries: Vec<PairCatalogEntry>,
) -> (Vec<PairCatalogEntry>, usize) {
    let mut catalog = entries
        .into_iter()
        .map(|entry| (catalog_instrument(&entry), entry))
        .collect::<HashMap<_, _>>();
    let mut fallback_count = 0;
    let mut resolved = targets
        .iter()
        .map(|(venue, market_type, instrument)| {
            catalog
                .remove(&(*venue, *market_type, instrument.clone()))
                .unwrap_or_else(|| {
                    fallback_count += 1;
                    PairCatalogEntry::unclassified(*venue, *market_type, instrument.clone())
                })
        })
        .collect::<Vec<_>>();
    resolved.sort_by_key(PairCatalogEntry::identity);
    (resolved, fallback_count)
}

/// 为每个 Adapter 子市场启动一条可取消刷新循环，并通过共享信号量限制外部请求并发。
pub(crate) fn start_pair_catalog_refresh(
    store: &Arc<PairCatalogStore>,
    state: &Arc<dyn PairCatalogStatePort>,
    adapters: Vec<Arc<dyn PairCatalogPort>>,
    shutdown: &CancellationToken,
) -> RunningPairCatalog {
    let limiter = Arc::new(Semaphore::new(MAX_CONCURRENT_CATALOG_FETCHES));
    let mut work_items = Vec::new();
    for adapter in adapters {
        for &scope in adapter.scopes() {
            work_items.push((Arc::clone(&adapter), scope));
        }
    }
    let mut tasks = Vec::new();
    for (scope_index, (adapter, scope)) in work_items.into_iter().enumerate() {
        let store = Arc::clone(store);
        let state = Arc::clone(state);
        let shutdown = shutdown.clone();
        let limiter = Arc::clone(&limiter);
        let initial_delay =
            CATALOG_START_STAGGER.saturating_mul(u32::try_from(scope_index).unwrap_or(u32::MAX));
        tasks.push(tokio::spawn(async move {
                let mut backoff = WorkerBackoff::default();
                let mut consecutive_failures = 0;
                let exchange = catalog_exchange_name(adapter.venue());
                if !wait_or_cancel(&shutdown, initial_delay).await {
                    return;
                }
                loop {
                    let permit = tokio::select! {
                        () = shutdown.cancelled() => break,
                        permit = Arc::clone(&limiter).acquire_owned() => match permit {
                            Ok(permit) => permit,
                            Err(_) => break,
                        },
                    };
                    let result = tokio::select! {
                        () = shutdown.cancelled() => break,
                        result = refresh_scope_once(&store, state.as_ref(), adapter.as_ref(), scope) => result,
                    };
                    drop(permit);
                    let delay = match result {
                        Ok(_) => {
                            consecutive_failures = 0;
                            backoff.reset();
                            // 成功后回到低频目录刷新；目录不承担实时行情职责。
                            REFRESH_INTERVAL
                        }
                        Err(error) => {
                            let delay = backoff.failure_delay();
                            if record_catalog_failure(&mut consecutive_failures) {
                                tracing::warn!(
                                    venue_id = adapter.venue().as_str(),
                                    scope_id = scope.id,
                                    endpoint = scope.endpoint,
                                    consecutive_failures,
                                    reason = catalog_error_summary(&error),
                                    retry_ms = delay.as_millis(),
                                    %error,
                                    "{} 交易所（{}）币对目录连续刷新失败；将保留旧快照并退避重试",
                                    exchange,
                                    scope.label,
                                );
                            }
                            // 失败不清空此 scope，控制面继续读取 last-known-good 快照。
                            delay
                        }
                    };
                    if !wait_or_cancel(&shutdown, delay).await {
                        break;
                    }
                }
        }));
    }
    RunningPairCatalog { tasks }
}

fn record_catalog_failure(consecutive_failures: &mut u32) -> bool {
    *consecutive_failures = consecutive_failures.saturating_add(1);
    *consecutive_failures == CATALOG_WARN_AFTER_CONSECUTIVE_FAILURES
}

/// 抓取一个子市场并持久化实际返回条目；遗漏条目不会从 `SQLite` 或内存删除。
async fn refresh_scope_once(
    store: &PairCatalogStore,
    state: &dyn PairCatalogStatePort,
    adapter: &dyn PairCatalogPort,
    scope: PairCatalogScope,
) -> Result<usize, CatalogRefreshError> {
    let entries = adapter
        .fetch_catalog(scope)
        .await
        .map_err(CatalogRefreshError::Fetch)?;
    let count = entries.len();
    let refreshed_at_ms =
        unix_timestamp_ms().map_err(|error| CatalogRefreshError::Clock(error.to_string()))?;
    state
        .upsert_pair_catalog(entries.clone(), refreshed_at_ms)
        .await
        .map_err(CatalogRefreshError::State)?;
    store.seed(entries).await;
    Ok(count)
}

const fn catalog_error_summary(error: &CatalogRefreshError) -> &'static str {
    match error {
        CatalogRefreshError::Fetch(PairCatalogError::Transport(_)) => "网络连接或响应读取失败",
        CatalogRefreshError::Fetch(PairCatalogError::Protocol(_)) => "交易所目录响应不符合预期格式",
        CatalogRefreshError::State(_) => "SQLite 币对缓存写入失败",
        CatalogRefreshError::Clock(_) => "系统时间不可用",
    }
}

/// 把内部 Venue 标识转换为操作者可直接理解的交易所名称。
const fn catalog_exchange_name(venue: Venue) -> &'static str {
    match venue {
        Venue::Binance => "Binance",
        Venue::Okx => "OKX",
        Venue::Bybit => "Bybit",
        Venue::Bitget => "Bitget",
        Venue::Gate | Venue::GateCrossEx => "Gate",
        Venue::Hyperliquid => "Hyperliquid",
        Venue::Aster => "Aster",
        Venue::Kraken => "Kraken",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_logs_name_the_exchange() {
        assert_eq!(catalog_exchange_name(Venue::Binance), "Binance");
        assert_eq!(catalog_exchange_name(Venue::GateCrossEx), "Gate");
        assert_eq!(catalog_exchange_name(Venue::Kraken), "Kraken");
    }

    #[test]
    fn catalog_warns_once_after_three_consecutive_failures() {
        let mut consecutive_failures = 0;
        assert!(!record_catalog_failure(&mut consecutive_failures));
        assert!(!record_catalog_failure(&mut consecutive_failures));
        assert!(record_catalog_failure(&mut consecutive_failures));
        assert!(!record_catalog_failure(&mut consecutive_failures));

        consecutive_failures = 0;
        assert!(!record_catalog_failure(&mut consecutive_failures));
    }
    use crate::subscription_registry::MarketPipelineControl;
    use arb_domain::{
        Hedging, HedgingExecutionSettings, HedgingRecord, HedgingStatus, StoredHedging,
        Subscription,
    };
    use arb_engine_core::{MarketChangeHub, MarketStore, TickStore};
    use arb_ports::{PairCatalogError, PairCatalogStateError};
    use async_trait::async_trait;
    use rust_decimal::Decimal;
    use tokio::sync::Mutex;

    #[derive(Default)]
    struct FakePipelines(Mutex<HashMap<MarketRoute, HashSet<Subscription>>>);

    #[async_trait]
    impl MarketPipelineControl for FakePipelines {
        fn supports(&self, _route: MarketRoute) -> bool {
            true
        }

        async fn reconcile(
            &self,
            route: MarketRoute,
            desired: HashSet<Subscription>,
        ) -> Result<()> {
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
        let state = adapter_sqlite::SqlitePersistenceAdapter::open(&database).unwrap();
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
                            params: vec![
                                Some(Decimal::ONE),
                                Some(Decimal::ONE),
                                Some(Decimal::ZERO),
                            ],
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
        let catalog = PairCatalogStore::new();
        let changes = Arc::new(MarketChangeHub::new());
        let pipelines = Arc::new(FakePipelines::default());
        let registry = SubscriptionRegistry::new(
            legs.iter().map(|leg| (leg.venue, leg.market_type)),
            pipelines.clone(),
            Arc::new(TickStore::new()),
            changes.clone(),
            Arc::new(MarketStore::new()),
        )
        .unwrap();
        let mut applied = None;
        // Startup with disabled owners and an empty catalog must still admit both public legs.
        reconcile_fast_scope(&catalog, &state, &registry, &mut applied)
            .await
            .unwrap();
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
        reconcile_fast_scope(&catalog, &state, &registry, &mut applied)
            .await
            .unwrap();
        assert_eq!(*pipelines.0.lock().await, subscribed);
        assert_eq!(
            state.list_hedgings().await.unwrap()[0].state.hedging.status,
            HedgingStatus::Disabled
        );
        state.delete_hedging("disabled-b").await.unwrap();
        reconcile_fast_scope(&catalog, &state, &registry, &mut applied)
            .await
            .unwrap();
        assert!(pipelines.0.lock().await.values().all(HashSet::is_empty));
        for leg in &legs {
            let entry = PairCatalogEntry::unclassified(leg.venue, leg.market_type, &leg.instrument);
            assert!(changes.subscribe(entry.pair_id()).await.is_none());
        }
        std::fs::remove_file(database).unwrap();
    }

    struct FakeCatalog;

    #[derive(Default)]
    struct FakeCatalogState {
        entries: Mutex<Vec<PairCatalogEntry>>,
    }

    #[async_trait]
    impl PairCatalogStatePort for FakeCatalogState {
        async fn load_pair_catalog(&self) -> Result<Vec<PairCatalogEntry>, PairCatalogStateError> {
            Ok(self.entries.lock().await.clone())
        }

        async fn upsert_pair_catalog(
            &self,
            entries: Vec<PairCatalogEntry>,
            _refreshed_at_ms: i64,
        ) -> Result<(), PairCatalogStateError> {
            let mut stored = self.entries.lock().await;
            for entry in entries {
                if let Some(existing) = stored
                    .iter_mut()
                    .find(|existing| existing.identity() == entry.identity())
                {
                    *existing = entry;
                } else {
                    stored.push(entry);
                }
            }
            Ok(())
        }
    }

    const FAKE_SCOPES: &[PairCatalogScope] = &[PairCatalogScope {
        id: "swap",
        label: "线性永续",
        endpoint: "https://example.test/catalog",
        market_types: &[MarketType::Swap],
    }];

    #[async_trait]
    impl PairCatalogPort for FakeCatalog {
        fn venue(&self) -> Venue {
            Venue::Okx
        }

        fn scopes(&self) -> &'static [PairCatalogScope] {
            FAKE_SCOPES
        }

        async fn fetch_catalog(
            &self,
            _scope: PairCatalogScope,
        ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
            Ok(vec![PairCatalogEntry::new(
                Venue::Okx,
                MarketType::Swap,
                "BTC-USDT-SWAP",
                "BTC",
                "USDT",
            )])
        }
    }

    #[tokio::test]
    async fn refresh_upserts_returned_rows_without_removing_omitted_cache_entries() {
        let store = PairCatalogStore::new();
        let state = FakeCatalogState::default();
        let retained =
            PairCatalogEntry::new(Venue::Okx, MarketType::Swap, "ETH-USDT-SWAP", "ETH", "USDT");
        store.seed([retained.clone()]).await;
        state.upsert_pair_catalog(vec![retained], 1).await.unwrap();
        assert_eq!(
            refresh_scope_once(&store, &state, &FakeCatalog, FAKE_SCOPES[0])
                .await
                .unwrap(),
            1
        );
        assert_eq!(store.search("btc", None, 10).await.items.len(), 1);
        assert_eq!(store.search("eth", None, 10).await.items.len(), 1);
        assert_eq!(state.load_pair_catalog().await.unwrap().len(), 2);
    }

    #[test]
    fn watched_scope_keeps_persisted_owner_when_catalog_is_empty() {
        let targets = HashSet::from([
            (Venue::Binance, MarketType::Spot, "AAVEUSDC".to_owned()),
            (
                Venue::Binance,
                MarketType::UsdmFutures,
                "AAVEUSDC".to_owned(),
            ),
        ]);

        let (entries, fallback_count) = resolve_watched_entries(&targets, Vec::new());

        assert_eq!(entries.len(), 2);
        assert_eq!(fallback_count, 2);
        assert_eq!(
            entries
                .iter()
                .map(PairCatalogEntry::identity)
                .collect::<HashSet<_>>(),
            HashSet::from([
                "binance:spot:AAVEUSDC".to_owned(),
                "binance:usdm_futures:AAVEUSDC".to_owned(),
            ])
        );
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
}
