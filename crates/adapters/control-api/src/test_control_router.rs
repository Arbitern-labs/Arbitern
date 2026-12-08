//! 完整控制路由的離線夾具，接收呼叫方提供的行情、認證、控制狀態及事件分發。
//! 未被路由測試使用的外部 Port 會立即報錯，夾具不啓動交易所或交易 Worker。

use super::{
    AccessTokenService, AccountDataError, AccountPipelineFactory, AccountRepositoryPort,
    AccountView, AccountWalletProfile, Arc, AuthService, CancellationToken, ControlApiState,
    ControlMarketQuery, ControlProjection, ControlStatePort, Decimal, EpisodeStateError,
    EpisodeStatePort, ExchangeEventHub, HedgingRuntime, LedgerService, MarketChangeHub,
    MarketStatsService, MarketStore, MarketType, NewAccount, OperatorLogStatePort,
    OperatorStateError, OpportunityRuntime, PairCatalogStore, PersistedLedgerEvent,
    RegisteredBboMarket, RegisteredMarketSource, Result, Router, SpreadHistoryError,
    SpreadHistoryPort, SubscriptionCoordinator, TickStore, TradingResetControl, UiPreferences,
    async_trait, build_router, core_market_stream,
};
use arb_domain::{
    AccountInstrument, AccountScope, Episode, EpisodeEventQuery, EpisodeFill, EpisodeFillPage,
    EpisodeFunding, EpisodeFundingPage, EpisodePage, EpisodeQuery, EpisodeStatus,
    HistoricalRatePoint, InstrumentMetadata, KlinePoint, LedgerEvent, NewOperatorLogRecord,
    OperatorLogPage, OperatorLogQuery, SpreadHistory, SpreadHistoryOwner, SpreadHistoryQuery,
    SpreadHistorySample, Subscription,
};
use arb_engine_core::{
    AccountRuntimeSystem, EpisodeProjector, OperatorLogEmitter, RuntimeHedgingStore, StableFxStore,
};
use arb_ports::{
    AccountRuntimePorts, AppendOutcome, FillAuditTrail, LedgerReplayQuery, OrderAuditTrail,
    OwnedOrderRecord, PersistenceError, PersistencePort, RateHistoryKind, RestartRecovery,
    account_repository::{RuntimeAccount, StoredRuntimeAccount},
    trading_reset::ResetStatus,
    venue_module::ExecutionPorts,
};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{MutexGuard, mpsc};

struct UnusedPorts(Arc<RouterFixtureReset>);

/// Independent active and incomplete reset states for offline route tests.
#[derive(Default)]
pub struct RouterFixtureReset {
    pub active: AtomicBool,
    pub incomplete: AtomicBool,
    pub mutations: tokio::sync::Mutex<()>,
    pub mutation_requested: tokio::sync::Notify,
}

#[async_trait]
impl AccountRepositoryPort for UnusedPorts {
    async fn list(&self) -> Vec<AccountView> {
        Vec::new()
    }

    async fn account_count(&self) -> usize {
        0
    }

    async fn runtime_accounts(&self) -> Result<Vec<StoredRuntimeAccount>> {
        Ok(Vec::new())
    }

    async fn add_verified_with_available(
        &self,
        _: NewAccount,
        _: Vec<MarketType>,
        _: String,
        _: AccountWalletProfile,
        _: bool,
    ) -> Result<AccountView> {
        unreachable!()
    }

    async fn add_unverified(&self, _: NewAccount) -> Result<AccountView> {
        unreachable!()
    }

    async fn update_verified(
        &self,
        _: &str,
        _: String,
        _: Vec<MarketType>,
        _: bool,
    ) -> Result<AccountView> {
        unreachable!()
    }

    async fn refresh_discovery(
        &self,
        _: &str,
        _: &str,
        _: Vec<MarketType>,
        _: AccountWalletProfile,
        _: String,
        _: bool,
    ) -> Result<AccountView> {
        unreachable!()
    }

    async fn remove(&self, _: &str) -> Result<AccountView> {
        unreachable!()
    }

    async fn runtime_account(&self, _: &str) -> Result<NewAccount> {
        unreachable!()
    }

    async fn replace_discovered_identity(
        &self,
        _: &str,
        _: NewAccount,
        _: Vec<MarketType>,
        _: String,
        _: AccountWalletProfile,
        _: bool,
    ) -> Result<Option<AccountView>> {
        unreachable!()
    }
}

#[async_trait]
impl AccountPipelineFactory for UnusedPorts {
    async fn market_metadata_ready(&self, _: &RuntimeAccount) -> bool {
        unreachable!()
    }

    async fn build_runtime(
        &self,
        _: &RuntimeAccount,
    ) -> Result<AccountRuntimePorts, AccountDataError> {
        unreachable!()
    }

    async fn runtime_instruments(
        &self,
        _: &RuntimeAccount,
    ) -> Result<Vec<AccountInstrument>, AccountDataError> {
        unreachable!()
    }

    async fn build_trading_execution(
        &self,
        _: &RuntimeAccount,
        _: &[String],
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        unreachable!()
    }
}

#[async_trait]
impl ControlMarketQuery for UnusedPorts {
    async fn fetch_instrument_metadata(
        &self,
        _: &Subscription,
    ) -> anyhow::Result<InstrumentMetadata> {
        unreachable!()
    }

    async fn fetch_rest_snapshot(&self, _: &Subscription) -> Result<(InstrumentMetadata, Decimal)> {
        unreachable!()
    }

    async fn fetch_minute_candles(
        &self,
        _: &Subscription,
        _: i64,
        _: i64,
    ) -> Result<Vec<KlinePoint>> {
        unreachable!()
    }

    async fn fetch_rate_history(
        &self,
        _: &Subscription,
        _: RateHistoryKind,
        _: i64,
        _: i64,
    ) -> Result<Vec<HistoricalRatePoint>> {
        unreachable!()
    }
}

#[async_trait]
impl RegisteredMarketSource for UnusedPorts {
    async fn registered_bbo_markets(&self) -> Vec<RegisteredBboMarket> {
        Vec::new()
    }
}

#[async_trait]
impl TradingResetControl for UnusedPorts {
    async fn status(&self) -> ResetStatus {
        unreachable!()
    }

    async fn start(self: Arc<Self>) -> Result<ResetStatus> {
        unreachable!()
    }

    async fn factory_reset(&self) -> Result<Option<ResetStatus>> {
        unreachable!()
    }

    async fn lock_mutations(&self) -> MutexGuard<'_, ()> {
        self.0.mutation_requested.notify_one();
        self.0.mutations.lock().await
    }

    async fn active(&self) -> bool {
        self.0.active.load(Ordering::Relaxed)
    }

    async fn incomplete(&self) -> bool {
        self.0.incomplete.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl PersistencePort for UnusedPorts {
    async fn append(&self, _: LedgerEvent) -> Result<AppendOutcome, PersistenceError> {
        unreachable!()
    }

    async fn append_batch(
        &self,
        _: Vec<LedgerEvent>,
    ) -> Result<Vec<AppendOutcome>, PersistenceError> {
        unreachable!()
    }

    async fn replay(
        &self,
        _: &LedgerReplayQuery,
    ) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
        unreachable!()
    }

    async fn recent(&self, _: u32) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
        unreachable!()
    }

    async fn audit_order(
        &self,
        _: &AccountScope,
        _: &str,
    ) -> Result<OrderAuditTrail, PersistenceError> {
        unreachable!()
    }

    async fn audit_fill(
        &self,
        _: &AccountScope,
        _: &str,
    ) -> Result<FillAuditTrail, PersistenceError> {
        unreachable!()
    }

    async fn recover_account(&self, _: &AccountScope) -> Result<RestartRecovery, PersistenceError> {
        unreachable!()
    }

    async fn hedging_orders(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<OwnedOrderRecord>, PersistenceError> {
        unreachable!()
    }
}

#[async_trait]
impl EpisodeStatePort for UnusedPorts {
    async fn record_episode_fill(
        &self,
        _: Episode,
        _: EpisodeFill,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        unreachable!()
    }

    async fn record_episode_funding(
        &self,
        _: EpisodeFunding,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        unreachable!()
    }

    async fn begin_episode_settling(
        &self,
        _: &str,
        _: i64,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        unreachable!()
    }

    async fn append_settling_history(
        &self,
        _: &str,
        _: Vec<EpisodeFill>,
        _: Vec<EpisodeFunding>,
    ) -> Result<(), EpisodeStateError> {
        unreachable!()
    }

    async fn close_episode(
        &self,
        _: &str,
        _: Decimal,
        _: Decimal,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        unreachable!()
    }

    async fn finalize_episode(
        &self,
        _: Episode,
        _: Vec<EpisodeFill>,
        _: Vec<EpisodeFunding>,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        unreachable!()
    }

    async fn delete_empty_episode(&self, _: &str) -> Result<bool, EpisodeStateError> {
        unreachable!()
    }

    async fn get_episode(&self, _: &str) -> Result<Option<Episode>, EpisodeStateError> {
        unreachable!()
    }

    async fn latest_episode(&self, _: &str) -> Result<Option<Episode>, EpisodeStateError> {
        unreachable!()
    }

    async fn count_episodes(&self, _: &str) -> Result<u64, EpisodeStateError> {
        unreachable!()
    }

    async fn list_episodes(
        &self,
        _: Option<&str>,
        _: &[EpisodeStatus],
        _: u32,
    ) -> Result<Vec<Episode>, EpisodeStateError> {
        unreachable!()
    }

    async fn list_episode_fills(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<EpisodeFill>, EpisodeStateError> {
        unreachable!()
    }

    async fn list_episode_fundings(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<EpisodeFunding>, EpisodeStateError> {
        unreachable!()
    }

    async fn query_episodes(&self, _: EpisodeQuery) -> Result<EpisodePage, EpisodeStateError> {
        unreachable!()
    }

    async fn query_episode_fills(
        &self,
        _: &str,
        _: EpisodeEventQuery,
    ) -> Result<EpisodeFillPage, EpisodeStateError> {
        unreachable!()
    }

    async fn query_episode_fundings(
        &self,
        _: &str,
        _: EpisodeEventQuery,
    ) -> Result<EpisodeFundingPage, EpisodeStateError> {
        unreachable!()
    }

    async fn query_hedging_fills(
        &self,
        _: &str,
        _: EpisodeEventQuery,
    ) -> Result<EpisodeFillPage, EpisodeStateError> {
        unreachable!()
    }

    async fn query_hedging_fundings(
        &self,
        _: &str,
        _: EpisodeEventQuery,
    ) -> Result<EpisodeFundingPage, EpisodeStateError> {
        unreachable!()
    }
}

#[async_trait]
impl OperatorLogStatePort for UnusedPorts {
    async fn append_logs(&self, _: Vec<NewOperatorLogRecord>) -> Result<(), OperatorStateError> {
        unreachable!()
    }

    async fn list_logs(&self, _: OperatorLogQuery) -> Result<OperatorLogPage, OperatorStateError> {
        unreachable!()
    }

    async fn delete_logs_before(&self, _: i64, _: &[&str]) -> Result<(), OperatorStateError> {
        unreachable!()
    }
}

#[async_trait]
impl SpreadHistoryPort for UnusedPorts {
    async fn register_owners(&self, _: Vec<SpreadHistoryOwner>) -> Result<(), SpreadHistoryError> {
        unreachable!()
    }

    async fn record_samples(&self, _: Vec<SpreadHistorySample>) -> Result<(), SpreadHistoryError> {
        unreachable!()
    }

    async fn query(&self, _: SpreadHistoryQuery) -> Result<SpreadHistory, SpreadHistoryError> {
        unreachable!()
    }

    async fn prune_before(&self, _: i64) -> Result<u64, SpreadHistoryError> {
        unreachable!()
    }

    async fn clear(&self) -> Result<u64, SpreadHistoryError> {
        unreachable!()
    }
}

/// 控制路由測試共用的狀態端口、事件來源與取消生命週期。
pub struct RouterFixtureControl {
    pub reset: Arc<RouterFixtureReset>,
    pub access_tokens: Arc<AccessTokenService>,
    pub control_state: Arc<dyn ControlStatePort>,
    pub event_stream: Option<arb_engine_core::core_events::EventStream>,
    pub shutdown: CancellationToken,
}

/// Builds the production router with offline ports and caller-owned cancellation.
///
/// # Panics
/// Panics if fixture authentication or UI preferences cannot be loaded.
#[cfg(feature = "test-support")]
pub fn build_offline(
    directory: &std::path::Path,
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    control: RouterFixtureControl,
) -> (Router, AccountRuntimeSystem) {
    build(
        directory,
        Arc::new(AuthService::load(directory).expect("fixture auth loads")),
        Arc::new(PairCatalogStore::new()),
        tick_store,
        market_store,
        subscriptions,
        control,
    )
}

pub(super) fn build(
    directory: &std::path::Path,
    auth: Arc<AuthService>,
    pair_catalog: Arc<PairCatalogStore>,
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    control: RouterFixtureControl,
) -> (Router, AccountRuntimeSystem) {
    let shutdown = control.shutdown.clone();
    let (state, accounts) = build_state(
        directory,
        auth,
        pair_catalog,
        tick_store,
        market_store,
        subscriptions.clone(),
        control,
    );
    let streams = core_market_stream::StreamRuntime::new(subscriptions, shutdown);
    (
        build_router(state, directory.to_path_buf(), streams, None),
        accounts,
    )
}

/// Builds both production plugin listeners with offline business ports.
///
/// # Panics
/// Panics if the offline authentication or preferences cannot be loaded.
#[cfg(feature = "test-support")]
pub fn build_offline_plugins(
    directory: &std::path::Path,
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    control: RouterFixtureControl,
    plugins: Arc<dyn arb_ports::plugins::PluginControlPort>,
) -> (Router, Router, AccountRuntimeSystem) {
    let shutdown = control.shutdown.clone();
    let (state, accounts) = build_state(
        directory,
        Arc::new(AuthService::load(directory).expect("fixture auth loads")),
        Arc::new(PairCatalogStore::new()),
        tick_store,
        market_store,
        subscriptions.clone(),
        control,
    );
    let streams = core_market_stream::StreamRuntime::new(subscriptions, shutdown);
    let private = super::build_plugin_core_router(&state, streams.clone());
    let operator = build_router(state, directory.to_path_buf(), streams, Some(plugins));
    (operator, private, accounts)
}

fn build_state(
    directory: &std::path::Path,
    auth: Arc<AuthService>,
    pair_catalog: Arc<PairCatalogStore>,
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    control: RouterFixtureControl,
) -> (ControlApiState, AccountRuntimeSystem) {
    let RouterFixtureControl {
        reset,
        access_tokens,
        control_state,
        event_stream,
        shutdown,
    } = control;
    let ports = Arc::new(UnusedPorts(reset));
    let market_changes = Arc::new(MarketChangeHub::new());
    let runtime_hedgings = Arc::new(RuntimeHedgingStore::new());
    let exchange_events = Arc::new(ExchangeEventHub::new());
    let ledger = LedgerService::new(ports.clone());
    let accounts = AccountRuntimeSystem::start(
        ports.clone(),
        ports.clone(),
        Arc::new(EpisodeProjector::new(
            control_state.clone(),
            ports.clone(),
            pair_catalog.clone(),
            tick_store.clone(),
            runtime_hedgings.clone(),
        )),
        exchange_events.clone(),
        shutdown.clone(),
    );
    let account_runtimes = accounts.manager();
    let account_mirror = accounts.mirror();
    let account_execution = account_runtimes.execution_registry();
    let projection = Arc::new(ControlProjection::new(0));
    let opportunities = Arc::new(OpportunityRuntime::new(
        projection.clone(),
        tick_store.clone(),
        market_changes.clone(),
        pair_catalog.clone(),
        subscriptions.clone(),
        None,
        shutdown.child_token(),
        control_state.clone(),
        shutdown.clone(),
    ));
    let (logs, _) = mpsc::channel(1);
    let hedging_runtime = Arc::new(HedgingRuntime::new(
        control_state.clone(),
        tick_store.clone(),
        market_store.clone(),
        market_changes,
        subscriptions,
        account_mirror.clone(),
        account_execution.clone(),
        exchange_events.clone(),
        runtime_hedgings,
        Arc::default(),
        Arc::new(StableFxStore::new()),
        OperatorLogEmitter::new(logs, Arc::default()),
        shutdown.clone(),
    ));
    let state = ControlApiState {
        event_stream,
        self_check: None,
        reset_cleanup: ports.clone(),
        auth,
        auth_required: true,
        projection,
        accounts: ports.clone(),
        venue_module: |_| None,
        account_routes: Arc::default(),
        account_factory: ports.clone(),
        account_runtimes,
        account_mirror,
        account_execution,
        opportunities,
        pair_catalog,
        market_stats: Arc::new(MarketStatsService::new(Vec::new())),
        registered_markets: ports.clone(),
        history: Arc::default(),
        market_queries: ports.clone(),
        tick_store,
        market_store,
        ledger,
        control_state,
        episode_state: ports.clone(),
        operator_logs: ports.clone(),
        access_tokens,
        hedging_runtime,
        exchange_events,
        spread_history: ports,
        host_metrics: Arc::new(crate::host_metrics_api::HostMetrics::new(
            Arc::new(crate::host_metrics_api::MemoryHostMetrics::default()),
            directory.to_path_buf(),
        )),
        ui_preferences: Arc::new(UiPreferences::load(directory, false).unwrap()),
        mcp_settings: Arc::new(crate::core_mcp::McpSettings::load(directory).unwrap()),
    };
    (state, accounts)
}

/// Computes the persisted fingerprint for an interrupted command fixture.
///
/// # Panics
/// Panics if the command cannot be serialized.
#[cfg(feature = "test-support")]
#[must_use]
pub fn command_fingerprint(
    id: &str,
    action: arb_ports::card_commands::CardCommand,
    etag: &str,
) -> String {
    super::core_card_commands::command_fingerprint(id, action, etag)
        .expect("fixture command serializes")
}

/// Mounts the production Core history handlers with deterministic public ports.
#[cfg(test)]
pub fn history_router(
    pair_catalog: Arc<PairCatalogStore>,
    market_queries: Arc<dyn ControlMarketQuery>,
    tokens: Arc<AccessTokenService>,
) -> Router {
    use axum::routing::get;
    let state = super::CoreHistoryState {
        pair_catalog,
        market_queries,
        history: Arc::default(),
    };
    Router::new()
        .route(
            "/api/v1/markets/minute-candles",
            get(super::get_minute_candles),
        )
        .route("/api/v1/markets/rate-history", get(super::get_rate_history))
        .with_state(state.clone())
        .nest(
            "/api/core/v1",
            super::minute_candles_api::core_history_router(state, tokens),
        )
}

#[cfg(test)]
#[tokio::test]
async fn failed_console_swap_restores_the_previous_worker_and_settings() {
    use arb_domain::{
        Hedging, HedgingExecutionSettings, HedgingLeg, HedgingRecord, HedgingStatus, StoredHedging,
        Venue,
    };
    use rust_decimal::Decimal;

    struct OfflineSubscriptions;

    #[async_trait]
    impl SubscriptionCoordinator for OfflineSubscriptions {
        async fn ensure_bbo_many(&self, _: &[arb_domain::PairCatalogEntry]) -> Result<()> {
            Ok(())
        }

        async fn reconcile_watched_catalog(
            &self,
            _: &[arb_domain::PairCatalogEntry],
        ) -> Result<()> {
            unreachable!()
        }

        async fn replace_bbo_lease(
            &self,
            _: u64,
            _: &[arb_domain::PairCatalogEntry],
        ) -> Result<()> {
            unreachable!()
        }
    }

    let directory = std::env::temp_dir().join(super::random_resource_id().unwrap());
    let shutdown = CancellationToken::new();
    let _shutdown_guard = shutdown.clone().drop_guard();
    let control = crate::test_support::control_state();
    let leg = |instrument: &str| HedgingLeg {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: instrument.into(),
        account_id: "account".into(),
    };
    let record = HedgingRecord {
        state: StoredHedging {
            hedging: Hedging {
                id: "swap".into(),
                long: leg("BTC-USDT-SWAP"),
                short: leg("ETH-USDT-SWAP"),
                scale: Decimal::ONE,
                quantity: Decimal::ZERO,
                status: HedgingStatus::Disabled,
                strategy: arb_domain::SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                params: vec![Some(Decimal::TEN), Some(Decimal::TWO), Some(Decimal::ONE)],
                position_ladder: None,
                created_at_ns: 1,
            },
            display_name: "swap".into(),
            keyword: "swap".into(),
            written_notional: None,
        },
        execution: HedgingExecutionSettings::default(),
    };
    control.insert_hedging(record.clone()).await.unwrap();
    let (state, accounts) = build_state(
        &directory,
        Arc::new(AuthService::load(&directory).unwrap()),
        Arc::new(PairCatalogStore::new()),
        Arc::new(TickStore::new()),
        Arc::new(MarketStore::new()),
        Arc::new(OfflineSubscriptions),
        RouterFixtureControl {
            reset: Arc::default(),
            access_tokens: crate::test_support::access_token_service(),
            control_state: control.clone(),
            event_stream: None,
            shutdown: shutdown.clone(),
        },
    );
    let runtime = state.hedging_runtime.clone();
    runtime.sync("swap", "fixture").await.unwrap();
    assert_eq!(runtime.runtime_state("swap").await["worker_running"], true);
    let error = super::hedgings_api::swap_hedging_legs(
        axum::extract::State(state),
        axum::extract::Path("swap".into()),
        None,
    )
    .await
    .unwrap_err();
    // No account facts are available. The swap must restore the old worker after the flatness check.
    assert_eq!(error.code, "hedging_swap_requires_flat_pair");
    assert_eq!(runtime.runtime_state("swap").await["worker_running"], true);
    let current = runtime.current_record("swap").await.unwrap();
    let saved = control.load_hedging("swap").await.unwrap().unwrap();
    assert_eq!(current.state.hedging.long, record.state.hedging.long);
    assert_eq!(saved.state.hedging.short, record.state.hedging.short);
    shutdown.cancel();
    runtime.stop("swap").await;
    accounts.join().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}
