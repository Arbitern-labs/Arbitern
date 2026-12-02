//! `arb-engine` 的应用装配根与进程级组件所有权。
//!
//! 程序启动严格按以下顺序执行：
//!
//! 1. 安装日志系统，读取并完整验证 `markets.json` 与可选 `strategy.json`；此时不访问交易所。
//! 2. 创建共享 Store、账户库，按交易所账户身份从 `SQLite` 恢复目录、订单归属及未决原单；仍不启动网络任务。
//! 3. 把启动配置提交给订阅 Registry，只启动有 owner 的行情 Adapter，再启动独立币对目录刷新。
//! 4. 启动账户 Supervisor、Episode、可选固定监控、动态配置和 watched scope 等 Engine 运行时。
//! 5. 装配通知和访问令牌服务（含可选部署身份），启动品种巡检和监控投影，随后恢复交易 Worker、历史与诊断，最後綁定控制 API 與插件 Core loopback，才啓動已獲批准的插件子進程。
//! 6. 进入长期运行，等待预热/状态更新、`Ctrl-C` 或显式清理完成；退出时按依赖反向取消并 join，日志最后停。
//! 7. 仅显式全账户清理成功时，在全部写入者退出后清库并 exec 当前程序；普通停机不清库。
//!
//! 本模块只构造依赖、传递 Port 和持有生命周期句柄，不实现策略数学、交易所协议或动态配置
//! 算法；这些职责分别属于 Engine、Adapter 和 `dynamic_config`/`runtime_status`。

use crate::{
    account_bootstrap,
    account_store::AccountStore,
    account_verifier::AccountVerifier,
    architecture_contract::PIPELINES,
    clock_runtime::{RunningClockCalibration, start_clock_calibration},
    config::{FixedPairStrategyConfig, FixedPairStrategyDescriptor, MarketDataConfig},
    diagnostic_journal::RunningDiagnosticJournal,
    dynamic_config::{MarketConfigSnapshot, RunningDynamicConfig, start_market_config_reloader},
    log_runtime,
    market_pipeline_runtime::MarketPipelineManager,
    runtime_status::{RunningPairStrategy, start_pair_strategy, wait_for_shutdown},
    trading_reset::{FileTradingResetState, ProcessRestart, TradingReset},
    trading_reset_cleanup::TradingResetCleanup,
};
use adapter_gate::CrossExRouteTable;
use adapter_notification::NotificationHttpAdapter;
use adapter_sqlite::{SqlitePersistenceAdapter, SqliteSpreadHistoryAdapter};
use anyhow::{Context, Result};
use arb_control_api::{
    ControlApiDependencies, OpportunityFeedSource, RunningControlApi, control_bind_address,
    restore_control_monitoring, start_control_api,
};
use arb_engine_core::hedging_runtime::HedgingRuntime;
use arb_engine_core::{
    AccessTokenService, AccountMirror, AccountRuntimeManager, AccountRuntimeSystem,
    CardFundingRuntime, EpisodeProjector, EpisodeReconciler, EpisodeRuntime, EpisodeSettler,
    ExchangeEventHub, InstrumentStatusRuntime, LedgerService, MarketChangeHub, MarketIngestor,
    MarketStore, NotificationService, PairCatalogStore, RoundStop, RunningDerivedMarketRouting,
    RunningPairCatalog, RunningStableFx, RunningWatchedScope, RuntimeHedgingStore,
    SpreadHistoryRuntime, StableFxStore, SubscriptionRegistry, TickStore,
    start_derived_market_routing, start_pair_catalog_refresh, start_stable_fx_refresh,
    start_watched_scope_reconciliation,
};
use arb_ports::{
    AccountRepositoryPort, account_repository::AccountView, trading_reset::ResetRestart,
};
use arb_ports::{AdapterStatus, MarketPipelineControl, PairCatalogStatePort};
use std::{
    env,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;
use url::Url;

const PUBLIC_URL_ENV: &str = "ARBITERN_PUBLIC_URL";

pub(crate) struct Application {
    trading_reset: Arc<TradingReset>,
    restart: Arc<ProcessRestart>,
    persistence: Arc<SqlitePersistenceAdapter>,
    spread_history: Arc<SqliteSpreadHistoryAdapter>,
    // 运行观察与全局取消：`run_until_shutdown` 通过它们等待状态并广播停机。
    status_rx: mpsc::Receiver<AdapterStatus>,
    shutdown: CancellationToken,
    log_shutdown: CancellationToken,

    // 进程级共享状态：用于预热判断、运行状态输出和停机后的最终统计。
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,

    // 长期运行任务的所有权句柄；字段顺序不代表停机顺序，停机顺序在方法中显式定义。
    pipelines: Arc<MarketPipelineManager>,
    dynamic_config: RunningDynamicConfig,
    catalog_runtime: RunningPairCatalog,
    cross_ex_routing: RunningDerivedMarketRouting,
    watched_scope_runtime: RunningWatchedScope,
    pair_strategy: Option<RunningPairStrategy>,
    control: RunningControlServices,
    account_runtime: AccountRuntimeSystem,
    episode_runtime: EpisodeRuntime,
    log_task: JoinHandle<()>,
    clock_calibration: RunningClockCalibration,
    funding_runtime: CardFundingRuntime,
}

struct RunningControlServices {
    api: RunningControlApi,
    plugins: crate::plugin_runtime::PluginRuntime,
    reset_cleanup: Arc<TradingResetCleanup>,
    hedging: Arc<HedgingRuntime>,
    spread_history: SpreadHistoryRuntime,
    stable_fx: RunningStableFx,
    diagnostic_journal: RunningDiagnosticJournal,
    instrument_status: InstrumentStatusRuntime,
    event_dispatcher: arb_engine_core::core_events::EventDispatcher,
}

struct LoadedConfiguration {
    // 启动期验证后的不可歧义配置；动态重载只接管 markets，不重新加载固定策略。
    market_path: PathBuf,
    strategy_path: PathBuf,
    markets: MarketDataConfig,
    strategy: Option<FixedPairStrategyConfig>,
    strategy_descriptor: Option<FixedPairStrategyDescriptor>,
}

struct BootstrapState {
    trading_reset: Arc<TradingReset>,
    restart: Arc<ProcessRestart>,
    // 所有后续阶段共同使用、但不直接表示某个长期业务任务的基础依赖。
    status_tx: mpsc::Sender<AdapterStatus>,
    status_rx: mpsc::Receiver<AdapterStatus>,
    shutdown: CancellationToken,
    fixed_strategy_shutdown: CancellationToken,
    log_shutdown: CancellationToken,
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,
    market_changes: Arc<MarketChangeHub>,
    market_ingestor: Arc<MarketIngestor>,
    pair_catalog: Arc<PairCatalogStore>,
    cached_pair_count: usize,
    cross_ex_routes: Arc<CrossExRouteTable>,
    account_store: Arc<AccountStore>,
    account_verifier: Arc<AccountVerifier>,
    persistence: Arc<SqlitePersistenceAdapter>,
    spread_history: Arc<SqliteSpreadHistoryAdapter>,
    episode_projector: Arc<EpisodeProjector>,
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    exchange_events: Arc<ExchangeEventHub>,
    operator_log_emitter: log_runtime::OperatorLogEmitter,
    log_task: JoinHandle<()>,
}

struct MarketServices {
    // 配置行情、目录刷新与 CrossEx 路由完成启动后返回的生命周期集合。
    pipelines: Arc<MarketPipelineManager>,
    subscriptions: Arc<SubscriptionRegistry>,
    catalog_runtime: RunningPairCatalog,
    cross_ex_routing: RunningDerivedMarketRouting,
    active_routes: usize,
}

struct RuntimeServices {
    // 账户、Episode、策略以及明确币对 watched owner 已启动后的 Engine 运行时集合。
    account_runtime: AccountRuntimeSystem,
    account_runtimes: Arc<AccountRuntimeManager>,
    account_mirror: Arc<AccountMirror>,
    episode_runtime: EpisodeRuntime,
    watched_scope_runtime: RunningWatchedScope,
    pair_strategy: Option<RunningPairStrategy>,
    dynamic_config: RunningDynamicConfig,
    market_config_snapshot: Arc<MarketConfigSnapshot>,
}

impl Application {
    pub(crate) async fn bootstrap() -> Result<Self> {
        // 先安装日志，确保后续任何初始化失败都能输出一致诊断。
        let (operator_log_emitter, log_receiver, dropped_logs) = initialize_tracing();

        // 1. 初始化配置：完整验证失败即退出，不留下任何外部网络任务。
        println!("启动阶段 1/5：正在读取并验证本地配置");
        let config = load_configuration()?;
        println!(
            "启动阶段 1/5 完成：行情市场={} 个，固定监控={}",
            config.markets.market_count(),
            if config.strategy.is_some() {
                "已配置"
            } else {
                "未配置"
            },
        );

        // 2. 初始化共享状态：建立 Store、持久化和 Port，但仍不访问交易所。
        println!("启动阶段 2/5：正在初始化共享 Store 与本地持久化");
        let state = initialize_state(
            &config.markets,
            operator_log_emitter,
            log_receiver,
            dropped_logs,
        )
        .await?;
        // 时钟校准与行情管线并行启动；它只更新进程内偏移，不阻塞配置和 Store 装配。
        let clock_calibration =
            start_clock_calibration(Arc::clone(&state.runtime_hedgings), state.shutdown.clone());
        println!(
            "启动阶段 2/5 完成：共享状态已就绪，已恢复 SQLite 币对缓存={} 个",
            state.cached_pair_count,
        );

        // 3. 启动市场：由已验证配置决定实际 Adapter，未拥有的受支持路由不会常驻。
        println!("启动阶段 3/5：正在按 owner 装配行情管线");
        let markets = start_market_services(&state, &config.markets).await?;
        println!(
            "启动阶段 3/5 完成：实时行情管线={} 条",
            markets.active_routes
        );

        // 4. 启动 Engine：账户、Episode、可选固定监控、动态配置及 watched 协调开始运行。
        println!("启动阶段 4/5：正在恢复账户、策略与监控运行状态");
        let mut runtime = start_domain_services(&state, &markets, &config).await?;
        println!("启动阶段 4/5 完成：Engine 运行时已就绪");

        // 5. 启动控制面：此时依赖的 Store、账户和策略状态都已经存在。
        println!("启动阶段 5/5：正在启动通知与本地控制台");
        let control = start_control_services(&state, &markets, &mut runtime, &config).await?;
        println!("启动阶段 5/5 完成：所有运行时组件已启动");

        // 卡片和账户恢复完成后启动资金费估算；它只拥有后台公开查询与独立利润投影。
        let funding_runtime = CardFundingRuntime::start(
            state.persistence.clone(),
            Arc::clone(&state.runtime_hedgings.positions),
            Arc::clone(&state.market_store),
            markets.pipelines.clone(),
            state.shutdown.clone(),
        );

        // 所有启动阶段成功后才向操作者输出最终入口；此前任一步失败都会向 main 返回错误。
        report_startup(
            &config,
            markets.active_routes,
            runtime.pair_strategy.as_ref(),
            &control.api,
        );

        // 初始化局部变量到这里完成使命；Application 只保留长期运行和停机真正需要的所有权。
        let BootstrapState {
            status_rx,
            shutdown,
            log_shutdown,
            tick_store,
            market_store,
            log_task,
            ..
        } = state;

        Ok(Self {
            trading_reset: state.trading_reset,
            restart: state.restart,
            persistence: state.persistence,
            spread_history: state.spread_history,
            status_rx,
            shutdown,
            log_shutdown,
            tick_store,
            market_store,
            pipelines: markets.pipelines,
            dynamic_config: runtime.dynamic_config,
            catalog_runtime: markets.catalog_runtime,
            cross_ex_routing: markets.cross_ex_routing,
            watched_scope_runtime: runtime.watched_scope_runtime,
            pair_strategy: runtime.pair_strategy,
            control,
            account_runtime: runtime.account_runtime,
            episode_runtime: runtime.episode_runtime,
            log_task,
            clock_calibration,
            funding_runtime,
        })
    }

    pub(crate) async fn run_until_shutdown(mut self) -> Result<()> {
        // 6. 长期运行：观察 Adapter、Store 预热和可选固定监控状态，直到收到 Ctrl-C。
        let mut strategy_state = self
            .pair_strategy
            .as_ref()
            .map(|strategy| strategy.state.clone());
        tokio::select! {
            () = self.shutdown.cancelled() => {},
            result = wait_for_shutdown(
            &mut self.status_rx,
            &self.tick_store,
            &self.market_store,
            &self.pipelines,
            &mut strategy_state,
        ) => result?,
        }

        // 先广播全局取消，阻止后台循环继续创建工作。
        self.shutdown.cancel();

        // 校准只拥有公共时钟请求；先 join 以免退出后仍有一次性网络任务存活。
        self.clock_calibration.join().await;
        self.funding_runtime.join().await;
        // 状态巡检只读 Store 并发送通知，先于行情与控制面停止。
        self.control.instrument_status.join().await;

        // 等待所有行情 owner 停止写入。控制 API 同时 join 行情流并释放连接租约。
        self.dynamic_config.join().await;
        self.catalog_runtime.join().await;
        self.cross_ex_routing.join().await;
        self.watched_scope_runtime.join().await;
        let control_api_result = self.control.api.join().await;
        self.control.plugins.join().await?;
        self.pipelines.shutdown_all().await?;
        control_api_result?;
        if let Some(pair_strategy) = self.pair_strategy {
            pair_strategy.join().await?;
        }
        self.control.reset_cleanup.join().await?;
        self.control.hedging.join().await;
        self.control.event_dispatcher.join().await;
        self.control.spread_history.join().await;
        self.control.stable_fx.join().await;
        self.control.diagnostic_journal.join().await;

        // 账户和 Episode 消费者最后排空业务事实，避免正常退出丢失已入队记录。
        self.account_runtime.join().await?;
        self.episode_runtime.join().await?;

        // 日志消费者最后停止，因此能够记录前面所有组件的停机过程。
        self.log_shutdown.cancel();
        self.log_task.await.context("运行日志任务异常退出")?;
        println!(
            "程序已停止：共享 TickStore={} 个最新行情值，MarketStore={} 个市场快照",
            self.tick_store.len().await,
            self.market_store.len().await,
        );
        if let Some(restart) = self.restart.requested() {
            // 所有寫入者退出後才清庫；初始化的回執由新進程在打開本地狀態前消費。
            if restart == ResetRestart::Trading
                && let Err(error) = async {
                    self.persistence.reset_trading_state().await?;
                    arb_ports::SpreadHistoryPort::clear(self.spread_history.as_ref()).await?;
                    self.trading_reset
                        .progress("completed", "清理完成，策略已停用，运行状态已重置。")
                        .await?;
                    anyhow::Ok(())
                }
                .await
            {
                self.trading_reset
                    .progress("failed", format!("持久状态重置失败：{error}"))
                    .await?;
                return Err(error);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                return Err(std::process::Command::new(std::env::current_exe()?)
                    .args(std::env::args_os().skip(1))
                    .exec()
                    .into());
            }
        }
        Ok(())
    }
}

/// 阶段一：完整读取启动配置；失败时还没有外部网络任务。
fn load_configuration() -> Result<LoadedConfiguration> {
    let (market_path, strategy_path) = config_paths();
    let markets = MarketDataConfig::load(&market_path)?;
    let strategy = FixedPairStrategyConfig::load(&strategy_path, &markets)?;
    let strategy_descriptor = strategy.as_ref().map(FixedPairStrategyConfig::descriptor);
    Ok(LoadedConfiguration {
        market_path,
        strategy_path,
        markets,
        strategy,
        strategy_descriptor,
    })
}

/// 阶段二：创建共享状态并读取本地持久配置，不启动外部网络任务。
#[allow(clippy::too_many_lines)] // Initialize stores and replay order ownership before any consumers start.
async fn initialize_state(
    markets: &MarketDataConfig,
    operator_log_emitter: log_runtime::OperatorLogEmitter,
    log_receiver: mpsc::Receiver<Vec<arb_domain::NewOperatorLogRecord>>,
    dropped_logs: Arc<std::sync::atomic::AtomicU64>,
) -> Result<BootstrapState> {
    // 状态通道和取消树先创建，后续每个长期任务都从同一个进程生命周期派生。
    let (status_tx, status_rx) = mpsc::channel(128);
    let shutdown = CancellationToken::new();

    // TickStore 保存实时最新值；MarketStore 保存元数据/参考数据；Hub 默认只通知版本，
    // 仅为明确价差历史 owner 按需建立有界逐帧流。
    let tick_store = Arc::new(TickStore::new());
    let market_store = Arc::new(MarketStore::new());
    let market_changes = Arc::new(MarketChangeHub::new());
    let market_ingestor = Arc::new(MarketIngestor::new(
        Arc::clone(&tick_store),
        Arc::clone(&market_changes),
    ));

    // 已确认的初始化在打开任何本地状态前执行，保证上次进程无论如何退出都会清空。
    let control_directory = crate::account_store::control_data_directory()?;
    if let Some(skipped) = crate::trading_reset::apply_pending_factory_reset(&control_directory)? {
        println!("初始化：已清空控制数据目录（保留密钥），按首次部署启动");
        for item in skipped {
            println!("初始化：无权限删除，已跳过 {item}");
        }
    }

    // 账户库和 SQLite 都在本地打开；此处不会验证凭据，也不会请求交易所私有 API。
    let account_store = Arc::new(AccountStore::load()?);
    let account_verifier = Arc::new(AccountVerifier::new(Arc::clone(&market_store)));
    let persistence = Arc::new(SqlitePersistenceAdapter::open(account_store.ledger_path())?);
    let spread_history = Arc::new(SqliteSpreadHistoryAdapter::open(
        account_store.spread_history_path(),
    )?);

    let restart = Arc::new(ProcessRestart::new(shutdown.clone()));
    let trading_reset = Arc::new(TradingReset::load(
        Arc::new(FileTradingResetState::new(
            account_store.control_directory(),
        )),
        restart.clone(),
    )?);
    if trading_reset.incomplete().await {
        crate::trading_reset::disable_strategies(persistence.as_ref()).await?;
    }

    // SQLite 快照先恢复完整名称和分组；配置种子只补齐从未成功发现的明确 instrument，不能
    // 用未分类条目覆盖缓存，使控制台无需等待远程首刷即可搜索上次成功目录。
    let pair_catalog = Arc::new(PairCatalogStore::new());
    let cached_pairs = persistence.load_pair_catalog().await?;
    let cached_pair_count = cached_pairs.len();
    pair_catalog.seed(cached_pairs).await;
    pair_catalog
        .seed_if_missing(markets.pair_catalog_seed())
        .await;

    // 日志任务从此开始持久化，并独立使用子取消令牌保证它能在所有业务任务之后退出。
    let log_shutdown = CancellationToken::new();
    let log_task = log_runtime::start_log_runtime(
        persistence.clone(),
        log_receiver,
        dropped_logs,
        log_shutdown.clone(),
    );

    // Projector 和事件 Hub 只是共享服务对象；实际消费循环在后续 Engine 阶段启动。
    let runtime_hedgings = Arc::new(RuntimeHedgingStore::new());
    // Restore explicit order attribution before account streams or strategy workers can start.
    // Legacy account positions never seed card shares.
    let ledger = LedgerService::new(persistence.clone());
    let allocated_funding = restore_order_ownership(
        account_store.list().await,
        &ledger,
        &runtime_hedgings.positions,
    )
    .await?;
    let episode_projector = Arc::new(EpisodeProjector::new(
        persistence.clone(),
        persistence.clone(),
        Arc::clone(&pair_catalog),
        Arc::clone(&tick_store),
        Arc::clone(&runtime_hedgings),
    ));
    for fill in runtime_hedgings.positions.attributed_fills().await {
        episode_projector
            .observe(
                &arb_domain::AccountFact::Fill(fill),
                crate::runtime_support::unix_timestamp_ns()?,
            )
            .await?;
    }
    for allocation in runtime_hedgings.positions.forced_allocations().await {
        episode_projector
            .observe_forced_allocation(&allocation, crate::runtime_support::unix_timestamp_ns()?)
            .await?;
    }
    // Reconcile saved bill shares after the complete ownership replay, before live writers start.
    // A durable revision whose projection failed is idempotently projected again here.
    for funding in allocated_funding {
        runtime_hedgings
            .positions
            .allocate_funding(
                &ledger,
                &funding,
                crate::runtime_support::unix_timestamp_ns()?,
            )
            .await?;
        episode_projector
            .observe(
                &arb_domain::AccountFact::Funding(funding),
                crate::runtime_support::unix_timestamp_ns()?,
            )
            .await?;
    }
    Ok(BootstrapState {
        trading_reset,
        restart,
        status_tx,
        status_rx,
        fixed_strategy_shutdown: shutdown.child_token(),
        shutdown,
        log_shutdown,
        tick_store,
        market_store,
        market_changes,
        market_ingestor,
        pair_catalog,
        cached_pair_count,
        cross_ex_routes: Arc::new(CrossExRouteTable::new()),
        account_store,
        account_verifier,
        persistence,
        spread_history,
        episode_projector,
        runtime_hedgings,
        exchange_events: Arc::new(ExchangeEventHub::new()),
        operator_log_emitter,
        log_task,
    })
}

/// 阶段三：安装 Store 准入集合，只启动当前配置实际拥有的行情路由。
async fn start_market_services(
    state: &BootstrapState,
    config: &MarketDataConfig,
) -> Result<MarketServices> {
    // Manager 保存 22 条受支持路由的 Adapter 工厂，但不会自行决定哪些路由应当运行。
    let pipelines = Arc::new(MarketPipelineManager::new(
        state.status_tx.clone(),
        state.shutdown.clone(),
        Arc::clone(&state.market_ingestor),
        Arc::clone(&state.market_store),
        Arc::clone(&state.cross_ex_routes),
    ));

    // Registry 合并 configured/watched owner，并负责 Store 准入与管线命令的原子顺序。
    let pipeline_control: Arc<dyn MarketPipelineControl> = pipelines.clone();
    let subscriptions = Arc::new(SubscriptionRegistry::new(
        PIPELINES.iter().map(|spec| (spec.venue, spec.market_type)),
        pipeline_control,
        Arc::clone(&state.tick_store),
        Arc::clone(&state.market_changes),
        Arc::clone(&state.market_store),
    )?);

    // 首次 configured 快照只启动配置实际包含的路由；默认空配置不会创建行情任务。
    let configured_routes = subscriptions
        .replace_configured(config.subscriptions_by_route())
        .await?;
    let active_routes = pipelines.active_count().await;
    debug_assert_eq!(active_routes, configured_routes);

    // 行情路由建立后再启动远程产品目录；目录失败保留 SQLite/内存旧快照，不撤销实时管线。
    let pair_catalog_state: Arc<dyn PairCatalogStatePort> = state.persistence.clone();
    let catalog_runtime = start_pair_catalog_refresh(
        &state.pair_catalog,
        &pair_catalog_state,
        crate::venue_registry::pair_catalog_adapters(),
        &state.shutdown,
    );
    let cross_ex_routing = start_derived_market_routing(
        Arc::clone(&state.pair_catalog),
        state.cross_ex_routes.clone(),
        state.shutdown.clone(),
    );
    Ok(MarketServices {
        pipelines,
        subscriptions,
        catalog_runtime,
        cross_ex_routing,
        active_routes,
    })
}

/// 阶段四：行情路由存在后，启动账户、Engine 与动态 watched owner。
async fn start_domain_services(
    state: &BootstrapState,
    markets: &MarketServices,
    config: &LoadedConfiguration,
) -> Result<RuntimeServices> {
    // 账户系统持有共享 Mirror，并为每个启用账户产品启动独立 Supervisor。
    let account_runtime = AccountRuntimeSystem::start(
        state.account_verifier.clone(),
        state.persistence.clone(),
        Arc::clone(&state.episode_projector),
        Arc::clone(&state.exchange_events),
        state.shutdown.clone(),
    );
    let account_runtimes = account_runtime.manager();
    let account_mirror = account_runtime.mirror();
    account_mirror.restore_owned_order_intents().await;

    // 审计结算独立观察账户事实；它不向策略 Worker 提供开仓许可，历史重建稍后装配。
    let settler = Arc::new(EpisodeSettler::new(
        state.persistence.clone(),
        Arc::clone(&account_mirror),
        Arc::clone(&state.market_store),
        Arc::clone(&state.tick_store),
    ));
    let round_stop = Arc::new(RoundStop::new(
        state.persistence.clone(),
        state.persistence.clone(),
        Arc::clone(&state.runtime_hedgings),
    ));
    let episode_runtime = EpisodeRuntime::start(settler, round_stop, state.shutdown.clone());

    // 本地账户必须重新发现权威身份后才能恢复产品运行时，不能继承上次进程的 Ready 状态。
    account_bootstrap::restore_persisted_accounts(state.account_store.as_ref(), &account_runtimes)
        .await?;

    // 固定双腿监控是可选启动配置；`strategy.json = null` 时不创建 Worker 或行情 owner。
    let pair_strategy = match &config.strategy {
        Some(strategy) => Some(
            start_pair_strategy(
                strategy.spec(),
                Arc::clone(&state.tick_store),
                Arc::clone(&state.market_changes),
                &state.fixed_strategy_shutdown,
            )
            .await?,
        ),
        None => None,
    };

    // 动态 owner 只让明确监控或已保存 Hedging（含停用）的币对按需启动行情。
    let watched_scope_runtime = start_watched_scope_reconciliation(
        Arc::clone(&state.pair_catalog),
        state.persistence.clone(),
        markets.subscriptions.clone(),
        state.shutdown.clone(),
    );

    // markets.json 从这里开始每秒重载；非法候选保留当前 last-known-good 快照。
    let market_config_snapshot = Arc::new(MarketConfigSnapshot::new(&config.markets));
    let dynamic_config = start_market_config_reloader(
        config.market_path.clone(),
        config.markets.clone(),
        config.strategy_descriptor.clone(),
        Arc::clone(&markets.subscriptions),
        Arc::clone(&state.pair_catalog),
        Arc::clone(&market_config_snapshot),
        state.shutdown.clone(),
    );
    Ok(RuntimeServices {
        account_runtime,
        account_runtimes,
        account_mirror,
        episode_runtime,
        watched_scope_runtime,
        pair_strategy,
        dynamic_config,
        market_config_snapshot,
    })
}

/// 阶段五：最后启动依赖前述状态的控制面、通知和 Episode 历史协调。
#[allow(clippy::too_many_lines)] // Keep restore, worker startup and HTTP binding in lifecycle order.
async fn start_control_services(
    state: &BootstrapState,
    markets: &MarketServices,
    runtime: &mut RuntimeServices,
    config: &LoadedConfiguration,
) -> Result<RunningControlServices> {
    // 通知服务属于控制面依赖，只有前述业务状态已就绪后才创建。
    let configured_public_url = configured_public_url()?;
    let notification_public_url = configured_public_url.clone().unwrap_or_else(|| {
        fallback_public_url(control_bind_address().expect("validated control address"))
    });
    let notification_delivery =
        Arc::new(NotificationHttpAdapter::new(Some(notification_public_url))?);
    let notification_service = Arc::new(NotificationService::new(
        state.persistence.clone(),
        notification_delivery,
    ));
    let access_tokens = Arc::new(crate::deployment_identities::load(
        AccessTokenService::new(state.persistence.clone()),
        std::env::var_os("ARBITERN_DEPLOYMENT_BEARER_FILE")
            .as_deref()
            .map(Path::new),
        std::env::var_os("ARBITERN_DEPLOYMENT_IDENTITIES_FILE")
            .as_deref()
            .map(Path::new),
    )?);
    // 在品種巡檢和策略恢復之前裝配事件隊列。全局取消通知分發器，控制面先停止流會話。
    let (event_dispatcher, event_publisher, event_stream) =
        arb_engine_core::core_events::EventDispatcher::start(state.shutdown.child_token())?;
    state
        .runtime_hedgings
        .install_event_publisher(event_publisher.clone());
    // 订阅品种停止交易/恢复交易的巡检与提醒复用同一通知服务。
    let instrument_status = InstrumentStatusRuntime::start(
        Arc::clone(&state.market_store),
        Arc::clone(&state.runtime_hedgings),
        Arc::clone(&notification_service),
        event_publisher,
        state.shutdown.clone(),
    );

    // Reconciler 需要账户产品执行/history Registry，因此必须晚于账户运行时创建。
    let account_execution = runtime.account_runtimes.execution_registry();
    runtime.episode_runtime.start_reconciler(
        Arc::new(
            EpisodeReconciler::new(
                state.persistence.clone(),
                state.persistence.clone(),
                account_execution.clone(),
                LedgerService::new(state.persistence.clone()),
                Arc::clone(&state.pair_catalog),
                Arc::clone(&state.tick_store),
            )
            .with_projector(Arc::clone(&state.episode_projector)),
        ),
        state.shutdown.clone(),
    )?;

    let dependencies = ControlApiDependencies {
        accounts: state.account_store.clone(),
        control_directory: state.account_store.control_directory().to_path_buf(),
        venue_module: crate::venue_registry::venue_module,
        account_factory: state.account_verifier.clone(),
        account_runtimes: Arc::clone(&runtime.account_runtimes),
        tick_store: Arc::clone(&state.tick_store),
        market_changes: Arc::clone(&state.market_changes),
        registered_markets: runtime.market_config_snapshot.clone(),
        opportunity_source: OpportunityFeedSource::new(
            std::env::var("ARBITERN_OPPORTUNITIES_SOURCE_URL").unwrap_or_default(),
        ),
        pair_catalog: Arc::clone(&state.pair_catalog),
        // 选品统计复用同一组目录 Adapter 工厂，按需读取，不随目录刷新周期拉取。
        market_stats: Arc::new(arb_engine_core::market_stats::MarketStatsService::new(
            crate::venue_registry::pair_catalog_adapters(),
        )),
        market_queries: markets.pipelines.clone(),
        subscriptions: markets.subscriptions.clone(),
        market_store: Arc::clone(&state.market_store),
        account_mirror: Arc::clone(&runtime.account_mirror),
        account_execution,
        ledger: LedgerService::new(state.persistence.clone()),
        control_state: state.persistence.clone(),
        episode_state: state.persistence.clone(),
        notification_state: state.persistence.clone(),
        operator_logs: state.persistence.clone(),
        spread_history: state.spread_history.clone(),
        notification_service,
        access_tokens,
        event_stream,
        exchange_events: Arc::clone(&state.exchange_events),
    };
    // 监控恢复先于交易 Worker；未完成 reset 只暂停交易，不恢复 Hedge/Repair。
    let monitoring = restore_control_monitoring(
        config.strategy_descriptor.clone(),
        runtime
            .pair_strategy
            .as_ref()
            .map(|strategy| strategy.state.clone()),
        state.fixed_strategy_shutdown.clone(),
        &dependencies,
        &state.shutdown,
    )
    .await?;
    let hl_reverse = env::var("ARB_HL_CLOSE_ALLOW_REVERSE_POSITION")
        .unwrap_or_else(|_| "false".into())
        .parse::<bool>()
        .context("ARB_HL_CLOSE_ALLOW_REVERSE_POSITION must be true or false")?;
    state
        .runtime_hedgings
        .hl_close_allow_reverse_position
        .store(hl_reverse, std::sync::atomic::Ordering::Relaxed);
    let fx = Arc::new(StableFxStore::new());
    let stable_fx = start_stable_fx_refresh(
        Arc::clone(&state.pair_catalog),
        Arc::clone(&state.tick_store),
        Arc::clone(&fx),
        state.shutdown.clone(),
    );
    let hedging = Arc::new(HedgingRuntime::new(
        Arc::clone(&dependencies.control_state),
        Arc::clone(&state.tick_store),
        Arc::clone(&state.market_store),
        Arc::clone(&state.market_changes),
        Arc::clone(&dependencies.subscriptions),
        Arc::clone(&runtime.account_mirror),
        Arc::clone(&dependencies.account_execution),
        Arc::clone(&dependencies.notification_service),
        Arc::clone(&state.exchange_events),
        Arc::clone(&state.runtime_hedgings),
        fx,
        state.operator_log_emitter.clone(),
        state.shutdown.clone(),
    ));
    if state.trading_reset.incomplete().await {
        hedging.pause_for_reset().await;
    } else {
        hedging.restore().await?;
    }
    let spread_history = SpreadHistoryRuntime::start(
        Arc::clone(&dependencies.control_state),
        Arc::clone(&dependencies.spread_history),
        Arc::clone(&state.tick_store),
        Arc::clone(&state.market_changes),
        state.shutdown.clone(),
    );
    let diagnostic_journal =
        RunningDiagnosticJournal::start(Arc::clone(&hedging), state.shutdown.clone());
    let reset_cleanup = Arc::new(TradingResetCleanup {
        trading_reset: Arc::clone(&state.trading_reset),
        hedging_runtime: Arc::clone(&hedging),
        control_state: Arc::clone(&dependencies.control_state),
        accounts: Arc::clone(&dependencies.accounts),
        account_runtimes: Arc::clone(&runtime.account_runtimes),
        pair_catalog: Arc::clone(&state.pair_catalog),
        market_pipelines: Arc::clone(&markets.pipelines),
        subscriptions: Arc::clone(&dependencies.subscriptions),
        tick_store: Arc::clone(&state.tick_store),
        ledger: dependencies.ledger.clone(),
        shutdown: state.shutdown.clone(),
        task: tokio::sync::Mutex::default(),
    });
    // Prepare the plugin state and bind its private socket, then start both HTTP listeners.
    // Persisted enabled children start only after the Core v1 router owns the socket.
    let (plugins, plugin_api) = crate::plugin_runtime::PluginRuntime::prepare(
        &dependencies.control_directory,
        state.persistence.clone(),
        dependencies.access_tokens.clone(),
        state.shutdown.clone(),
    )
    .await?;
    let api = start_control_api(
        dependencies,
        monitoring,
        Arc::clone(&hedging),
        reset_cleanup.clone(),
        state.shutdown.clone(),
        Some(plugin_api),
    )
    .await?;
    plugins.activate().await;
    Ok(RunningControlServices {
        api,
        plugins,
        reset_cleanup,
        hedging,
        spread_history,
        stable_fx,
        diagnostic_journal,
        instrument_status,
        event_dispatcher,
    })
}

/// Startup-only replay uses the same exchange identity as adapters, including Gate `CrossEx`.
/// Local configuration row IDs are hashes and cannot identify immutable trading facts.
async fn restore_order_ownership(
    accounts: Vec<AccountView>,
    ledger: &LedgerService,
    positions: &arb_engine_core::StrategyPositions,
) -> Result<Vec<arb_domain::FundingPayment>> {
    let mut allocated_funding = Vec::new();
    let mut ownership_replay = Vec::new();
    for account in accounts {
        // 未验证账户尚无交易所身份，不可能存在账本事实；空 account_id 的 replay 会被持久化层拒绝。
        if account.exchange_account_id.trim().is_empty() {
            continue;
        }
        for venue in std::iter::once(account.venue).chain(
            (account.venue == arb_domain::Venue::Gate).then_some(arb_domain::Venue::GateCrossEx),
        ) {
            let mut cursor = None;
            loop {
                let events = ledger
                    .replay(&arb_ports::LedgerReplayQuery {
                        account: arb_domain::AccountScope {
                            venue,
                            account_id: account.exchange_account_id.clone(),
                        },
                        window: arb_domain::HistoryWindow {
                            start_ns: 0,
                            end_ns: i64::MAX,
                        },
                        kinds: vec![
                            arb_domain::LedgerFactKind::OrderIntent,
                            arb_domain::LedgerFactKind::ExchangeAcknowledgement,
                            arb_domain::LedgerFactKind::OrderState,
                            arb_domain::LedgerFactKind::Fill,
                            arb_domain::LedgerFactKind::PositionSnapshot,
                            arb_domain::LedgerFactKind::StrategyPositionReset,
                            arb_domain::LedgerFactKind::FundingAllocation,
                            arb_domain::LedgerFactKind::ForcedFillAllocation,
                        ],
                        after_sequence: cursor,
                        limit: 10_000,
                    })
                    .await?;
                if events.is_empty() {
                    break;
                }
                cursor = events.last().map(|event| event.sequence);
                ownership_replay.extend(events);
            }
        }
    }
    // Preserve the global fact order across accounts: opening-derived positionRate depends on
    // both legs at that event, not on which account happened to be replayed first.
    ownership_replay.sort_by_key(|event| event.sequence);
    for event in ownership_replay {
        positions.replay(&event.event).await;
        if let arb_domain::LedgerFact::FundingAllocation(allocation) = event.event.fact {
            allocated_funding.push(allocation.payment);
        }
    }
    Ok(allocated_funding)
}

fn report_startup(
    config: &LoadedConfiguration,
    active_routes: usize,
    pair_strategy: Option<&RunningPairStrategy>,
    control_api: &RunningControlApi,
) {
    // 这里只输出已经成功完成的阶段，避免把“计划启动”误报成“启动成功”。
    println!(
        "已从 {} 加载 {} 个行情市场，启动 {} 条配置路由",
        config.market_path.display(),
        config.markets.market_count(),
        active_routes,
    );
    if let Some(pair_strategy) = pair_strategy {
        println!(
            "已从 {} 启动固定监控 {}",
            config.strategy_path.display(),
            pair_strategy.spec.opportunity_id
        );
    } else {
        println!("固定监控未配置，不会创建固定策略 Worker");
    }
    if active_routes == 0 {
        println!("当前没有行情订阅，实时行情管线为 0；系统正在等待配置");
    }
    let access_url = fallback_public_url(control_api.address);
    println!("PWA 地址（浏览器打开）：{access_url}");
    println!("控制台固定通过 loopback 本机直接访问");
}

fn initialize_tracing() -> (
    log_runtime::OperatorLogEmitter,
    tokio::sync::mpsc::Receiver<Vec<arb_domain::NewOperatorLogRecord>>,
    Arc<std::sync::atomic::AtomicU64>,
) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (log_layer, operator_log_emitter, log_receiver, dropped_logs) =
        log_runtime::OperatorLogCaptureLayer::new();
    let fmt_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let persistence_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(fmt_filter))
        .with(log_layer.with_filter(persistence_filter))
        .init();
    (operator_log_emitter, log_receiver, dropped_logs)
}

fn config_paths() -> (PathBuf, PathBuf) {
    let mut arguments = env::args_os().skip(1);
    let market_config_path = arguments
        .next()
        .map_or_else(|| PathBuf::from("configs/markets.json"), PathBuf::from);
    let strategy_config_path = arguments
        .next()
        .map_or_else(|| PathBuf::from("configs/strategy.json"), PathBuf::from);
    (market_config_path, strategy_config_path)
}

fn configured_public_url() -> Result<Option<String>> {
    let Some(value) = env::var_os(PUBLIC_URL_ENV) else {
        return Ok(None);
    };
    let value = value
        .into_string()
        .map_err(|_| anyhow::anyhow!("{PUBLIC_URL_ENV} must contain valid UTF-8"))?;
    let mut url = Url::parse(&value).with_context(|| format!("{PUBLIC_URL_ENV} is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(anyhow::anyhow!(
            "{PUBLIC_URL_ENV} must be an absolute http(s) URL"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(anyhow::anyhow!(
            "{PUBLIC_URL_ENV} must not contain credentials"
        ));
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(Some(url.as_str().trim_end_matches('/').to_owned()))
}

fn fallback_public_url(address: SocketAddr) -> String {
    let host = match address.ip() {
        IpAddr::V4(ip) if ip == Ipv4Addr::UNSPECIFIED => {
            local_ipv4().map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V4)
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            IpAddr::V4(local_ipv4().unwrap_or(Ipv4Addr::LOCALHOST))
        }
        ip => ip,
    };
    let host = match host {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    format!("http://{host}:{}", address.port())
}

fn local_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountScope, EpisodeLeg, HedgingLeg, LedgerEvent, LedgerFact, MarketType,
        StrategyPositionResetFact, Venue,
    };
    use arb_ports::PersistencePort;

    #[tokio::test]
    async fn startup_restores_exchange_owned_positions_in_native_and_crossex_scopes() {
        use arb_domain::AccountWalletProfile;
        use arb_ports::account_repository::AccountVerificationStatus;
        let directory = std::env::temp_dir().join(format!(
            "arbitern-replay-{}-{}",
            std::process::id(),
            crate::runtime_support::unix_timestamp_ns().unwrap()
        ));
        std::fs::create_dir(&directory).unwrap();
        let persistence =
            Arc::new(SqlitePersistenceAdapter::open(directory.join("ledger.sqlite3")).unwrap());
        let mut accounts = Vec::new();
        for venue in [Venue::Binance, Venue::Gate, Venue::GateCrossEx] {
            let account = AccountScope {
                venue,
                account_id: "exchange-42".into(),
            };
            persistence
                .append(LedgerEvent {
                    event_id: format!("replay-{}", venue.as_str()),
                    occurred_at_ns: 1,
                    recorded_at_ns: 1,
                    source: "fixture".into(),
                    fact: LedgerFact::StrategyPositionReset(StrategyPositionResetFact {
                        retire_orders: false,
                        account,
                        market_type: MarketType::Futures,
                        instrument: "BTCUSDT".into(),
                        hedging: "replay-card".into(),
                        leg: EpisodeLeg::Long,
                        quantity: rust_decimal::Decimal::ONE,
                        price: Some(rust_decimal::Decimal::from(100)),
                    }),
                })
                .await
                .unwrap();
            if venue != Venue::GateCrossEx {
                accounts.push(AccountView {
                    id: "local-hash-different-from-exchange-id".into(),
                    venue,
                    enabled_markets: vec![MarketType::Futures],
                    available_markets: vec![MarketType::Futures],
                    disabled: false,
                    exchange_account_id: "exchange-42".into(),
                    alias: "fixture".into(),
                    key_hint: String::new(),
                    verification_status: AccountVerificationStatus::Verified,
                    verified_at: String::new(),
                    funds_permission_enabled: false,
                    wallet_profile: AccountWalletProfile::Standard,
                });
            }
        }
        // 保存时验证失败的账户没有交易所身份，启动回放必须跳过而不是中止。
        accounts.push(AccountView {
            id: "local-unverified".into(),
            venue: Venue::Gate,
            enabled_markets: vec![MarketType::Futures],
            available_markets: Vec::new(),
            disabled: false,
            exchange_account_id: String::new(),
            alias: "unverified".into(),
            key_hint: String::new(),
            verification_status: AccountVerificationStatus::Unverified,
            verified_at: String::new(),
            funds_permission_enabled: false,
            wallet_profile: AccountWalletProfile::Standard,
        });
        let positions = arb_engine_core::StrategyPositions::default();
        restore_order_ownership(
            accounts,
            &LedgerService::new(persistence.clone()),
            &positions,
        )
        .await
        .unwrap();
        for venue in [Venue::Binance, Venue::Gate, Venue::GateCrossEx] {
            let leg = HedgingLeg {
                venue,
                market_type: MarketType::Futures,
                instrument: "BTCUSDT".into(),
                account_id: "exchange-42".into(),
            };
            assert_eq!(
                positions
                    .position("replay-card", &leg, EpisodeLeg::Long)
                    .await
                    .quantity,
                rust_decimal::Decimal::ONE
            );
        }
        drop(persistence);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
