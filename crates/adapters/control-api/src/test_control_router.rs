//! 完整控制路由的離線夾具，使用臨時持久層與呼叫方提供的行情和認證。
//! 未被路由測試使用的外部 Port 會立即報錯，夾具不啓動交易所或交易 Worker。

use super::*;
use adapter_sqlite::{SqlitePersistenceAdapter, SqliteSpreadHistoryAdapter};
use arb_domain::{
    AccountInstrument, HistoricalRatePoint, InstrumentMetadata, KlinePoint, Subscription,
};
use arb_engine_core::{
    AccountRuntimeSystem, EpisodeProjector, OperatorLogEmitter, RuntimeHedgingStore, StableFxStore,
};
use arb_ports::{
    AccountRuntimePorts, NotificationDeliveryPort, RateHistoryKind,
    account_repository::{RuntimeAccount, StoredRuntimeAccount},
    trading_reset::ResetStatus,
    venue_module::ExecutionPorts,
};
use tokio::sync::{MutexGuard, mpsc};

struct UnusedPorts;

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
impl NotificationDeliveryPort for UnusedPorts {
    async fn deliver(
        &self,
        _: &NotificationConfig,
        _: &[String],
    ) -> Result<(), NotificationDeliveryError> {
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
        unreachable!()
    }

    async fn active(&self) -> bool {
        unreachable!()
    }

    async fn incomplete(&self) -> bool {
        unreachable!()
    }
}

pub(super) fn build(
    directory: &std::path::Path,
    auth: Arc<AuthService>,
    pair_catalog: Arc<PairCatalogStore>,
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    access_tokens: Arc<AccessTokenService>,
) -> (Router, AccountRuntimeSystem) {
    let persistence =
        Arc::new(SqlitePersistenceAdapter::open(directory.join("ledger.sqlite")).unwrap());
    let spread_history =
        Arc::new(SqliteSpreadHistoryAdapter::open(directory.join("spreads.sqlite")).unwrap());
    let ports = Arc::new(UnusedPorts);
    let shutdown = CancellationToken::new();
    let market_changes = Arc::new(MarketChangeHub::new());
    let runtime_hedgings = Arc::new(RuntimeHedgingStore::new());
    let exchange_events = Arc::new(ExchangeEventHub::new());
    let ledger = LedgerService::new(persistence.clone());
    let notification_service =
        Arc::new(NotificationService::new(persistence.clone(), ports.clone()));
    let accounts = AccountRuntimeSystem::start(
        ports.clone(),
        persistence.clone(),
        Arc::new(EpisodeProjector::new(
            persistence.clone(),
            persistence.clone(),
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
        persistence.clone(),
        shutdown.clone(),
    ));
    let (logs, _) = mpsc::channel(1);
    let hedging_runtime = Arc::new(HedgingRuntime::new(
        persistence.clone(),
        tick_store.clone(),
        market_store.clone(),
        market_changes,
        subscriptions.clone(),
        account_mirror.clone(),
        account_execution.clone(),
        notification_service.clone(),
        exchange_events.clone(),
        runtime_hedgings,
        Arc::new(StableFxStore::new()),
        OperatorLogEmitter::new(logs, Arc::default()),
        shutdown.clone(),
    ));
    let state = ControlApiState {
        reset_cleanup: ports.clone(),
        auth,
        auth_required: true,
        projection,
        accounts: ports.clone(),
        venue_module: |_| None,
        account_factory: ports.clone(),
        account_runtimes,
        account_mirror,
        account_execution,
        opportunities,
        pair_catalog,
        market_stats: Arc::new(MarketStatsService::new(Vec::new())),
        registered_markets: ports.clone(),
        opportunity_source: OpportunityFeedSource::new(""),
        minute_candles: Arc::default(),
        five_minute_candles: Arc::default(),
        market_queries: ports,
        tick_store,
        market_store,
        ledger,
        control_state: persistence.clone(),
        episode_state: persistence.clone(),
        notification_state: persistence.clone(),
        operator_logs: persistence,
        notification_service,
        access_tokens,
        hedging_runtime,
        exchange_events,
        spread_history,
        ui_preferences: Arc::new(UiPreferences::load(directory, false).unwrap()),
    };
    let streams = core_market_stream::StreamRuntime::new(subscriptions, shutdown);
    (
        build_router(state, directory.to_path_buf(), streams),
        accounts,
    )
}
