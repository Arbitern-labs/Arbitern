//! 控制面 HTTP/WebSocket 协议入口、PWA 投影与资源 Handler。
//!
//! 本模块把 JSON/Query/Path 解码成应用请求，将领域状态映射为稳定 DTO，并统一处理
//! 错误响应、bootstrap 快照、revisioned WebSocket 增量和执行 API 网络探测。账户、监控、
//! Hedging、币名映射、日志与 Episode 操作全部通过服务或 Port 完成；这里不直接访问 `SQLite`
//! 表、不解析交易所协议，也不向浏览器暴露内部 `watch`、Store 锁、凭据或 Adapter 私有载荷。

mod auth;
mod control_api_update;
mod self_update;

use anyhow::{Context, Result};
use arb_domain::{
    ALL_OPERATOR_LOG_LEVELS, AccessTokenView, AccountBalance, AccountOrderUpdate, AccountPosition,
    AccountScope, AccountWalletProfile, AdjustmentCursor, AdjustmentQuery as DomainAdjustmentQuery,
    AdjustmentScope, BooleanFormula, Episode, EpisodeCursor, EpisodeEventCursor, EpisodeEventQuery,
    EpisodeFill, EpisodeFillPage, EpisodeFunding, EpisodeFundingPage, EpisodeQuery, EpisodeStatus,
    ExchangeAlert, ExchangeFillEvent, FormulaContext, FormulaEvaluationError, FormulaParameter,
    FormulaVariable, Hedging, HedgingCursor, HedgingExecutionSettings, HedgingLeg,
    HedgingQuery as DomainHedgingQuery, HedgingRecord, HedgingStatus, HistoricalRateType,
    LedgerFact, LedgerFactKind, MAX_FORMULA_PARAMS, MarketType, MetricDefinition, MetricDimension,
    NumericFormula, OperatorLogCursor, OperatorLogLevel, OperatorLogPage, OperatorLogQuery,
    OperatorLogRecord, PairCatalogEntry, PairDefinition, PairDefinitionKind, PositionSide,
    ReferenceData, SPREAD_HISTORY_RETENTION_NS, SpreadBboSnapshot, SpreadDirection,
    SpreadHistoryLeg, SpreadHistoryOrientation, SpreadHistoryQuery, SpreadHistorySource,
    SpreadKeyPointReason, StrategyDefinition, StrategyQuery as DomainStrategyQuery, StrategySource,
    ThresholdDefinition, TickType, TradeFill, Venue, builtin_metrics, builtin_strategies,
    builtin_thresholds,
};
use arb_engine_core::hedging_runtime::HedgingRuntime;
use arb_engine_core::{
    AccessTokenService, AccessTokenServiceError, AccountExecutionRegistry, AccountMirror,
    AccountRuntimeManager, AccountRuntimeSummary, AccountRuntimeView, ExchangeEventHub,
    FormulaLegInput, FormulaMetricValue, FormulaMetrics, FormulaRuntimeInput, LedgerService,
    MarketChangeHub, MarketKey, MarketStore, OpportunityFormulas, PairCatalogStore,
    PairStrategyState, PairTradeDirection, TickStore, arbitern_evaluation_error,
    build_formula_context,
};
use arb_engine_core::{
    account_discovery::{SupportedAccountRoute, VenueLookup, supported_account_route},
    market_stats::MarketStatsService,
    opportunity_runtime::{
        OpportunityError, OpportunityObserver, OpportunityRuntime, RegisteredBboMarket,
    },
    runtime_support::{now_rfc3339, random_resource_id, timestamp_ns_rfc3339, unix_timestamp_ns},
};
use arb_ports::ControlMarketQuery;
use arb_ports::trading_reset::TradingResetControl;
use arb_ports::venue_module::AccountWalletEquityKind;
use arb_ports::{
    AccountDataError, AccountPipelineFactory, AccountRepositoryPort, ControlStateError,
    ControlStatePort, EpisodeStateError, EpisodeStatePort, OperatorLogStatePort,
    OperatorStateError, PersistedLedgerEvent, SpreadHistoryError, SpreadHistoryPort,
    SubscriptionCoordinator,
    account_repository::{AccountSecrets, AccountVerificationStatus, AccountView, NewAccount},
};
use async_trait::async_trait;
use auth::{AuthFailure, AuthService, AuthenticatedSession, LoginSession};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{
        DefaultBodyLimit, Path, Query, RawQuery, Request, State,
        rejection::JsonRejection,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::future::join_all;
use rust_decimal::Decimal;
use sentry::integrations::tower::{NewSentryLayer, SentryHttpLayer};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env,
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{RwLock, broadcast, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use tower_http::services::{ServeDir, ServeFile};

#[path = "control_api_trading_reset.rs"]
mod trading_reset_api;

#[path = "control_api_account_discovery_api.rs"]
mod account_discovery_api;
use account_discovery_api::map_account_discovery_error;

#[path = "control_api_projection.rs"]
mod control_projection;
use control_projection::{ControlProjection, ProjectionDescriptor};
#[cfg(test)]
use control_projection::{
    OpportunityDirection, OpportunityStatusView, PROJECTION_PUBLISH_INTERVAL,
};

#[path = "control_api_ui_preferences.rs"]
mod ui_preferences_api;
use ui_preferences_api::{UiPreferences, get_ui_preferences, update_ui_preferences};

#[path = "control_api_coin_name_mappings.rs"]
mod coin_name_mappings_api;
use coin_name_mappings_api::{
    create_coin_name_mapping, delete_coin_name_mapping, list_coin_name_mappings,
};

#[path = "control_api_strategy.rs"]
mod strategy_api;
#[cfg(test)]
use strategy_api::*;
#[cfg(not(test))]
use strategy_api::{
    ResourceItems, arbitern_formula_market_id, arbitern_formula_market_route, create_metric,
    create_strategy, create_threshold, delete_metric, delete_strategy, delete_threshold,
    deserialize_arbitern_decimal, deserialize_arbitern_decimal_options,
    deserialize_arbitern_optional_decimal, evaluate_metric, evaluate_strategy, evaluate_threshold,
    list_metrics, list_strategies, list_thresholds, normalized_decimal_json, restore_metric,
    restore_strategy, restore_threshold, update_metric, update_strategy_resource, update_threshold,
};

#[path = "control_api_access_tokens.rs"]
mod access_tokens_api;
#[cfg(test)]
use access_tokens_api::*;
#[cfg(not(test))]
use access_tokens_api::{
    issue_access_token, list_access_tokens, rename_access_token, revoke_access_token,
};

#[path = "control_api_card.rs"]
mod card_api;

#[path = "control_api_hedgings.rs"]
mod hedgings_api;
#[cfg(test)]
use hedgings_api::*;
#[cfg(not(test))]
use hedgings_api::{
    create_hedging, delete_hedging, get_hedging, get_latest_episode, hedging_leg_position,
    hedging_leg_risk, list_adjustments, list_episode_adjustments, list_hedging_adjustments,
    list_hedgings, swap_hedging_legs, update_hedging,
};

#[path = "control_api_markets.rs"]
mod markets_api;
#[cfg(test)]
use markets_api::*;
#[cfg(not(test))]
use markets_api::{
    catalog_stats, create_opportunity, delete_opportunity, list_halted_markets, list_market_routes,
    list_opportunity_metrics, list_registered_markets, query_opportunities, search_catalog,
    search_markets, update_opportunity,
};

#[path = "control_api_opening_preview.rs"]
mod opening_preview_api;
use opening_preview_api::{get_minimum_order_amount, get_minimum_pair_order_amount};

#[path = "control_api_leverage.rs"]
mod leverage_api;
use leverage_api::get_leverage_limits;

#[path = "control_api_minute_candles.rs"]
mod minute_candles_api;
use minute_candles_api::{CoreHistoryState, get_minute_candles};
#[path = "control_api_rate_history.rs"]
mod rate_history_api;
use rate_history_api::get_rate_history;

#[path = "control_api_spread_history.rs"]
mod spread_history_api;
#[cfg(test)]
use spread_history_api::*;
#[cfg(not(test))]
use spread_history_api::{clear_spread_history, get_spread_history};

#[path = "control_api_streams.rs"]
mod streams_api;
#[cfg(test)]
use streams_api::*;
#[cfg(not(test))]
use streams_api::{control_stream, exchange_alert_stream, exchange_fill_stream};

#[path = "control_api_accounts.rs"]
mod accounts_api;
#[cfg(test)]
use accounts_api::*;
#[cfg(not(test))]
use accounts_api::{
    AccountControlView, account_equity, account_state, create_account, create_arbitern_account,
    delete_account, delete_arbitern_account, get_egress_ip, list_account_routes, list_accounts,
    refresh_arbitern_account, replace_arbitern_account_credential, update_account,
    update_arbitern_account,
};

#[path = "control_api_host_metrics.rs"]
mod host_metrics_api;

#[path = "control_api_auth.rs"]
mod auth_api;
mod control_api_plugins;
mod control_api_self_check;
pub mod core_bearer;
mod core_card_commands;
mod core_event_stream;
mod core_market_reads;
mod core_market_stream;
mod core_mcp;

const CORE_API_PREFIX: &str = "/api/core/v1";
pub use auth_api::control_bind_address;
#[cfg(test)]
use auth_api::*;
#[cfg(not(test))]
use auth_api::{
    auth_required, auth_session, confirm_setup, control_ui_directory, disable_totp, login, logout,
    require_auth, setup, setup_status, standalone_auth,
};

#[path = "control_api_episodes.rs"]
mod episodes_api;
#[cfg(test)]
use episodes_api::*;
#[cfg(not(test))]
use episodes_api::{
    ArbiternLegWire, ArbiternPairView, EpisodeItemView, ExchangeAlertStreamView,
    ExchangeFillStreamView, arbitern_episode_view, arbitern_pair_view, get_episode,
    list_episode_fills, list_episode_fundings, list_episodes, list_hedging_fills,
    list_hedging_fundings, list_hedging_orders, raw_fill_item_view,
};

#[path = "control_api_observability.rs"]
mod observability_api;
#[cfg(test)]
use observability_api::*;
#[cfg(not(test))]
use observability_api::{
    HealthView, bootstrap, debug_stores, execution_api_latency, export_logs, health,
    health_readiness, list_account_diagnostics, list_log_levels, list_logs, list_records,
    load_record_views,
};

#[path = "control_api_errors.rs"]
mod errors_api;
#[cfg(test)]
use errors_api::*;
#[cfg(not(test))]
use errors_api::{
    ApiError, map_access_token_service_error, map_control_state_error, map_episode_state_error,
    map_operator_state_error,
};

const CONTROL_PORT: u16 = 8_787;
/// 错误上报开关：默认开启；设为 off/false/0/no/disabled 时前后端都不向 Sentry 上报。
pub const ERROR_REPORTING_ENV: &str = "ARBITERN_ERROR_REPORTING";

/// 读取 [`ERROR_REPORTING_ENV`]：未设置或其他值都视为开启。
#[must_use]
pub fn error_reporting_enabled() -> bool {
    error_reporting_enabled_from(std::env::var(ERROR_REPORTING_ENV).ok().as_deref())
}

fn error_reporting_enabled_from(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "off" | "false" | "0" | "no" | "disabled"
        )
    })
}

/// 浏览器在初始化 Sentry 前读取该开关；登录前也公开，确保登录页错误同样遵循设置。
async fn error_reporting_status() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "enabled": error_reporting_enabled() }))
}
const CONTROL_HOST_ENV: &str = "ARBITERN_CONTROL_HOST";
const AUTH_REQUIRED_ENV: &str = "ARBITERN_AUTH_REQUIRED";
const CONTROL_UI_DIR_ENV: &str = "ARBITERN_CONTROL_UI_DIR";
const CONTROL_EVENT_CAPACITY: usize = 256;
// arbitern account.add 只给每个钱包净值探测 5 秒；失败/超时不阻断账户创建，而是返回 null。
const ACCOUNT_CREATE_WALLET_EQUITY_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_RECORD_LIMIT: u32 = 200;

/// 提供给控制面展示的稳定策略描述，不暴露加载器内部结构。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct FixedPairStrategyDescriptor {
    pub opportunity_id: String,
    pub first: StrategyMarketDescriptor,
    pub second: StrategyMarketDescriptor,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct StrategyMarketDescriptor {
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
}

/// Current registered BBO markets from the active application configuration.
#[async_trait]
pub trait RegisteredMarketSource: Send + Sync {
    async fn registered_bbo_markets(&self) -> Vec<RegisteredBboMarket>;
}

#[derive(Clone)]
/// Handler 共享的只读/服务句柄集合；所有可变业务状态仍由各自的 Engine 服务串行化。
struct ControlApiState {
    reset_cleanup: Arc<dyn TradingResetControl>,
    auth: Arc<AuthService>,
    auth_required: bool,
    projection: Arc<ControlProjection>,
    accounts: Arc<dyn AccountRepositoryPort>,
    venue_module: VenueLookup,
    account_routes: Arc<[SupportedAccountRoute]>,
    account_factory: Arc<dyn AccountPipelineFactory>,
    account_runtimes: Arc<AccountRuntimeManager>,
    account_mirror: Arc<AccountMirror>,
    account_execution: Arc<AccountExecutionRegistry>,
    opportunities: Arc<OpportunityRuntime>,
    pair_catalog: Arc<PairCatalogStore>,
    market_stats: Arc<MarketStatsService>,
    registered_markets: Arc<dyn RegisteredMarketSource>,
    history: Arc<arb_history_service::HistoryService>,
    market_queries: Arc<dyn ControlMarketQuery>,
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,
    ledger: LedgerService,
    control_state: Arc<dyn ControlStatePort>,
    episode_state: Arc<dyn EpisodeStatePort>,
    operator_logs: Arc<dyn OperatorLogStatePort>,
    access_tokens: Arc<AccessTokenService>,
    event_stream: Option<arb_engine_core::core_events::EventStream>,
    self_check: Option<Arc<dyn arb_ports::self_check::SelfCheckPort>>,
    hedging_runtime: Arc<HedgingRuntime>,
    exchange_events: Arc<ExchangeEventHub>,
    spread_history: Arc<dyn SpreadHistoryPort>,
    host_metrics: Arc<host_metrics_api::HostMetrics>,
    ui_preferences: Arc<UiPreferences>,
    mcp_settings: Arc<core_mcp::McpSettings>,
}

/// 控制面启动后的生命周期句柄；共享取消后依次等待投影、HTTP 服务与监控投影。
pub struct RunningControlApi {
    pub address: SocketAddr,
    server_task: JoinHandle<Result<()>>,
    plugin_server_task: Option<JoinHandle<Result<()>>>,
    update_task: Option<JoinHandle<()>>,
    projection_task: Option<JoinHandle<()>>,
    opportunity_runtime: Arc<OpportunityRuntime>,
}

/// 应用入口注入的边界依赖。该结构只做装配，不持有额外的控制面业务缓存。
pub struct ControlApiDependencies {
    pub accounts: Arc<dyn AccountRepositoryPort>,
    pub control_directory: PathBuf,
    pub venue_module: VenueLookup,
    pub account_routes: Arc<[SupportedAccountRoute]>,
    pub account_factory: Arc<dyn AccountPipelineFactory>,
    pub account_runtimes: Arc<AccountRuntimeManager>,
    pub tick_store: Arc<TickStore>,
    pub market_changes: Arc<MarketChangeHub>,
    pub registered_markets: Arc<dyn RegisteredMarketSource>,
    pub pair_catalog: Arc<PairCatalogStore>,
    pub market_stats: Arc<MarketStatsService>,
    pub market_queries: Arc<dyn ControlMarketQuery>,
    pub subscriptions: Arc<dyn SubscriptionCoordinator>,
    pub market_store: Arc<MarketStore>,
    pub account_mirror: Arc<AccountMirror>,
    pub account_execution: Arc<AccountExecutionRegistry>,
    pub ledger: LedgerService,
    pub control_state: Arc<dyn ControlStatePort>,
    pub episode_state: Arc<dyn EpisodeStatePort>,
    pub operator_logs: Arc<dyn OperatorLogStatePort>,
    pub spread_history: Arc<dyn SpreadHistoryPort>,
    /// 部署机器资源采样的历史存储（每分钟一条，保留 7 天）。
    pub host_metrics: Arc<dyn arb_ports::host_metrics::HostMetricsStatePort>,
    pub access_tokens: Arc<AccessTokenService>,
    pub event_stream: arb_engine_core::core_events::EventStream,
    pub self_check: Option<Arc<dyn arb_ports::self_check::SelfCheckPort>>,
    pub exchange_events: Arc<ExchangeEventHub>,
}

impl RunningControlApi {
    /// Waits for the fixed projection, HTTP server and market streams, then dynamic monitor tasks.
    ///
    /// # Errors
    /// Returns an error if the fixed projection panics or the HTTP server fails.
    pub async fn join(self) -> Result<()> {
        let projection = if let Some(projection_task) = self.projection_task {
            projection_task.await.context("固定监控投影任务异常退出")
        } else {
            Ok(())
        };
        let server = self.server_task.await.context("control API task panicked");
        let plugin_server = if let Some(task) = self.plugin_server_task {
            task.await.context("plugin Core API task panicked")?
        } else {
            Ok(())
        };
        self.opportunity_runtime.join().await;
        if let Some(task) = self.update_task {
            task.await.context("update poller task panicked")?;
        }
        plugin_server?;
        projection?;
        server?
    }
}

pub struct ControlApiMonitoring {
    update: Option<Arc<self_update::SelfUpdate>>,
    projection: Arc<ControlProjection>,
    opportunity_runtime: Arc<OpportunityRuntime>,
    projection_task: Option<JoinHandle<()>>,
}

/// Restore update receipts and monitoring before Apps start the hedging workers.
///
/// # Errors
/// Returns an error if update recovery, initial resource counts or monitoring restoration fails.
pub async fn restore_control_monitoring(
    descriptor: Option<FixedPairStrategyDescriptor>,
    strategy_state: Option<watch::Receiver<PairStrategyState>>,
    fixed_strategy_shutdown: CancellationToken,
    dependencies: &ControlApiDependencies,
    shutdown: &CancellationToken,
) -> Result<ControlApiMonitoring> {
    let update = self_update::SelfUpdate::from_env(&dependencies.control_directory).map(Arc::new);
    if let Some(update) = &update {
        update
            .resume(dependencies.control_state.as_ref(), None)
            .await?;
    }
    let initial_opportunity_id = descriptor
        .as_ref()
        .map(|descriptor| descriptor.opportunity_id.clone());
    let projection = Arc::new(ControlProjection::new(
        dependencies.accounts.account_count().await,
    ));
    projection
        .set_operator_token_count(
            dependencies
                .access_tokens
                .list()
                .await
                .map_err(|error| anyhow::anyhow!(error.to_string()))?
                .len(),
        )
        .await;
    let opportunity_runtime = Arc::new(OpportunityRuntime::new(
        projection.clone(),
        Arc::clone(&dependencies.tick_store),
        Arc::clone(&dependencies.market_changes),
        Arc::clone(&dependencies.pair_catalog),
        Arc::clone(&dependencies.subscriptions),
        initial_opportunity_id,
        fixed_strategy_shutdown.clone(),
        Arc::clone(&dependencies.control_state),
        shutdown.clone(),
    ));
    opportunity_runtime
        .restore()
        .await
        .map_err(|error| anyhow::anyhow!(ApiError::from(error).message))?;
    let projection_task = descriptor
        .zip(strategy_state)
        .map(|(descriptor, strategy_state)| {
            tokio::spawn({
                let projection = Arc::clone(&projection);
                async move {
                    projection
                        .run(
                            ProjectionDescriptor::monitor(descriptor),
                            strategy_state,
                            fixed_strategy_shutdown,
                        )
                        .await;
                }
            })
        });
    Ok(ControlApiMonitoring {
        update,
        projection,
        opportunity_runtime,
        projection_task,
    })
}

/// Dedicated loopback transport and its separate operator control routes.
pub struct PluginApi {
    pub listener: TcpListener,
    pub control: Arc<dyn arb_ports::plugins::PluginControlPort>,
}

/// Binds the control API and starts serving until the shared shutdown signal.
///
/// # Errors
/// Returns an error if control settings cannot be loaded or the address cannot be bound.
#[allow(clippy::too_many_lines)] // Keep state assembly and HTTP listener ownership in lifecycle order.
pub async fn start_control_api(
    dependencies: ControlApiDependencies,
    monitoring: ControlApiMonitoring,
    hedging_runtime: Arc<HedgingRuntime>,
    reset_cleanup: Arc<dyn TradingResetControl>,
    shutdown: CancellationToken,
    plugins: Option<PluginApi>,
) -> Result<RunningControlApi> {
    // Apps 已完成后台恢复。这里加载 HTTP 设置并绑定端口。共享取消停止接收请求，
    // 取消升级后的行情流，并在服务退出后等待各会话释放租约。
    let ControlApiMonitoring {
        update,
        projection,
        opportunity_runtime,
        projection_task,
    } = monitoring;
    let ControlApiDependencies {
        accounts,
        control_directory,
        venue_module,
        account_routes,
        account_factory,
        account_runtimes,
        tick_store,
        pair_catalog,
        market_stats,
        registered_markets,
        market_queries,
        market_store,
        account_mirror,
        account_execution,
        ledger,
        control_state,
        episode_state,
        operator_logs,
        spread_history,
        host_metrics,
        access_tokens,
        event_stream,
        self_check,
        exchange_events,
        subscriptions,
        ..
    } = dependencies;
    let auth = Arc::new(AuthService::load_for_mode(
        &control_directory,
        standalone_auth()?,
    )?);
    let auth_required = auth_required();
    let ui_preferences = Arc::new(UiPreferences::load(
        &control_directory,
        accounts.account_count().await > 0,
    )?);
    // 部署机器资源：磁盘取控制目录所在的盘；后台每分钟采样一次存入持久层。
    let host_metrics = Arc::new(host_metrics_api::HostMetrics::new(
        host_metrics,
        control_directory.clone(),
    ));
    Arc::clone(&host_metrics).spawn_sampler(shutdown.clone());
    let mcp_settings = Arc::new(core_mcp::McpSettings::load(&control_directory)?);
    let state = ControlApiState {
        reset_cleanup,
        auth,
        auth_required,
        projection,
        accounts,
        venue_module,
        account_routes,
        account_factory,
        account_runtimes,
        account_mirror,
        account_execution,
        opportunities: Arc::clone(&opportunity_runtime),
        pair_catalog,
        market_stats,
        registered_markets,
        history: Arc::default(),
        market_queries,
        tick_store,
        market_store,
        ledger,
        control_state,
        episode_state,
        operator_logs,
        access_tokens,
        event_stream: Some(event_stream),
        self_check,
        hedging_runtime,
        exchange_events,
        spread_history,
        host_metrics: Arc::clone(&host_metrics),
        ui_preferences,
        mcp_settings,
    };
    // 部署启动即探测公网出口 IP，供添加账户页提示用户填写交易所 API Key 白名单。
    accounts_api::spawn_egress_ip_probe(shutdown.clone());
    let streams = core_market_stream::StreamRuntime::new(subscriptions, shutdown.child_token());
    let plugin_core = if let Some(plugin_api) = &plugins {
        anyhow::ensure!(
            plugin_api.listener.local_addr()?.ip().is_loopback(),
            "plugin Core listener must use loopback"
        );
        Some(build_plugin_core_router(&state, streams.clone()))
    } else {
        None
    };
    let router = build_router(
        state.clone(),
        control_ui_directory(),
        streams.clone(),
        plugins
            .as_ref()
            .map(|plugin_api| plugin_api.control.clone()),
    );
    let router = if let Some(update) = &update {
        router.layer(Extension(update.clone()))
    } else {
        router
    };
    let address = control_bind_address()?;
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("failed to bind control API on {address}"))?;
    let address = listener
        .local_addr()
        .context("failed to read bound control API address")?;
    let plugin_server_task = plugins.zip(plugin_core).map(|(plugin_api, core)| {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            axum::serve(plugin_api.listener, core)
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
                .context("plugin Core API server failed")
        })
    });
    let update_task = update.map(|update| update.start(state, shutdown.child_token()));
    let server_task = tokio::spawn(serve_control_api(listener, router, streams, shutdown));
    Ok(RunningControlApi {
        address,
        server_task,
        plugin_server_task,
        update_task,
        projection_task,
        opportunity_runtime,
    })
}

async fn serve_control_api(
    listener: TcpListener,
    router: Router,
    streams: core_market_stream::StreamRuntime,
    shutdown: CancellationToken,
) -> Result<()> {
    let result = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.cancelled_owned())
    .await
    .context("control API server failed");
    streams.join().await;
    result
}

#[allow(clippy::too_many_lines)]
fn build_router(
    state: ControlApiState,
    ui_directory: PathBuf,
    streams: core_market_stream::StreamRuntime,
    plugins: Option<Arc<dyn arb_ports::plugins::PluginControlPort>>,
) -> Router {
    // `/api/v1/*` 是控制面 API；静态 PWA 走同一个同源 Router。认证开启时仅把需要
    // 操作状态的 v1 路由挂在 Cookie 中间件下，健康检查和认证引导路由保持公开。
    let index = ui_directory.join("index.html");
    let api = Router::new()
        .route(
            "/api/v1/trading-reset",
            get(trading_reset_api::status).post(trading_reset_api::start),
        )
        .route(
            "/api/v1/factory-reset",
            axum::routing::post(trading_reset_api::factory_reset),
        )
        .route("/api/v1/setup/status", get(setup_status))
        .route(
            "/api/v1/ui-preferences",
            get(get_ui_preferences).put(update_ui_preferences),
        )
        .route("/api/v1/setup", axum::routing::post(setup))
        .route("/api/v1/setup/confirm", axum::routing::post(confirm_setup))
        .route("/api/v1/auth/login", axum::routing::post(login))
        .route("/api/v1/auth/logout", axum::routing::post(logout))
        .route("/api/v1/auth/session", get(auth_session))
        .route("/api/v1/auth/totp", axum::routing::delete(disable_totp))
        .route("/api/v1/bootstrap", get(bootstrap))
        .route("/api/v1/debug/stores", get(debug_stores))
        .route("/api/v1/account-routes", get(list_account_routes))
        .route("/api/v1/egress-ip", get(get_egress_ip))
        .route("/api/v1/host-metrics", get(host_metrics_api::host_metrics))
        .route(
            "/api/v1/host-metrics/history",
            get(host_metrics_api::host_metrics_history),
        )
        .route(
            "/api/v1/accounts",
            get(list_accounts).post(create_arbitern_account),
        )
        .route(
            "/api/v1/accounts/equity",
            axum::routing::post(account_equity),
        )
        .route(
            "/api/v1/accounts/{id}",
            axum::routing::put(update_arbitern_account).delete(delete_arbitern_account),
        )
        .route(
            "/api/v1/accounts/{id}/refresh",
            axum::routing::post(refresh_arbitern_account),
        )
        .route(
            "/api/v1/accounts/{id}/credential",
            axum::routing::post(replace_arbitern_account_credential),
        )
        .route(
            "/api/v1/account-diagnostics",
            get(list_account_diagnostics).post(create_account),
        )
        .route(
            "/api/v1/account-diagnostics/{id}",
            axum::routing::put(update_account).delete(delete_account),
        )
        .route("/api/v1/account-diagnostics/{id}/state", get(account_state))
        .route("/api/v1/records", get(list_records))
        .route("/api/v1/log-levels", get(list_log_levels))
        .route("/api/v1/logs", get(list_logs))
        .route("/api/v1/logs/export", get(export_logs))
        .route("/api/v1/episodes", get(list_episodes))
        .route("/api/v1/episodes/{id}", get(get_episode))
        .route("/api/v1/episodes/{id}/fills", get(list_episode_fills))
        .route("/api/v1/episodes/{id}/fundings", get(list_episode_fundings))
        .route("/api/v1/market-routes", get(list_market_routes))
        .route("/api/v1/markets", get(search_markets))
        .route("/api/v1/markets/leverage-limits", get(get_leverage_limits))
        .route("/api/v1/markets/halted", get(list_halted_markets))
        .route("/api/v1/catalog", get(search_catalog))
        .route("/api/v1/catalog/stats", get(catalog_stats))
        .route(
            "/api/v1/coin-name-mappings",
            get(list_coin_name_mappings).post(create_coin_name_mapping),
        )
        .route(
            "/api/v1/coin-name-mappings/{id}",
            axum::routing::delete(delete_coin_name_mapping),
        )
        .route(
            "/api/v1/strategies",
            get(list_strategies).post(create_strategy),
        )
        .route(
            "/api/v1/strategies/evaluate",
            axum::routing::post(evaluate_strategy),
        )
        .route(
            "/api/v1/strategies/{id}",
            axum::routing::put(update_strategy_resource).delete(delete_strategy),
        )
        .route(
            "/api/v1/strategies/{id}/restore",
            axum::routing::post(restore_strategy),
        )
        .route("/api/v1/metrics", get(list_metrics).post(create_metric))
        .route(
            "/api/v1/metrics/evaluate",
            axum::routing::post(evaluate_metric),
        )
        .route(
            "/api/v1/metrics/{id}",
            axum::routing::put(update_metric).delete(delete_metric),
        )
        .route(
            "/api/v1/metrics/{id}/restore",
            axum::routing::post(restore_metric),
        )
        .route(
            "/api/v1/thresholds",
            get(list_thresholds).post(create_threshold),
        )
        .route(
            "/api/v1/thresholds/evaluate",
            axum::routing::post(evaluate_threshold),
        )
        .route(
            "/api/v1/thresholds/{id}",
            axum::routing::put(update_threshold).delete(delete_threshold),
        )
        .route(
            "/api/v1/thresholds/{id}/restore",
            axum::routing::post(restore_threshold),
        )
        .route(
            "/api/v1/tokens",
            get(list_access_tokens).post(issue_access_token),
        )
        .route(
            "/api/v1/tokens/{id}",
            axum::routing::put(rename_access_token).delete(revoke_access_token),
        )
        .route("/api/v1/hedgings", get(list_hedgings).post(create_hedging))
        .route(
            "/api/v1/markets/minimum-order-amount",
            get(get_minimum_order_amount),
        )
        .route(
            "/api/v1/markets/minimum-pair-order-amount",
            get(get_minimum_pair_order_amount),
        )
        .route(
            "/api/v1/markets/pair-quotes",
            get(core_market_reads::pair_quotes),
        )
        .route("/api/v1/markets/minute-candles", get(get_minute_candles))
        .route("/api/v1/markets/rate-history", get(get_rate_history))
        .route(
            "/api/v1/hedgings/{id}",
            get(get_hedging).put(update_hedging).delete(delete_hedging),
        )
        .route(
            "/api/v1/hedgings/{id}/swap-legs",
            axum::routing::post(swap_hedging_legs),
        )
        .route(
            "/api/v1/hedgings/{id}/episodes/latest",
            get(get_latest_episode),
        )
        .route("/api/v1/hedgings/{id}/fills", get(list_hedging_fills))
        .route("/api/v1/hedgings/{id}/orders", get(list_hedging_orders))
        .route("/api/v1/hedgings/{id}/fundings", get(list_hedging_fundings))
        .route(
            "/api/v1/hedgings/{id}/adjustments",
            get(list_hedging_adjustments),
        )
        .route(
            "/api/v1/episodes/{id}/adjustments",
            get(list_episode_adjustments),
        )
        .route("/api/v1/adjustments", get(list_adjustments))
        .route(
            "/api/v1/opportunities",
            get(list_registered_markets).post(create_opportunity),
        )
        .route(
            "/api/v1/opportunities/{id}",
            axum::routing::put(update_opportunity).delete(delete_opportunity),
        )
        .route(
            "/api/v1/spread-history",
            get(get_spread_history).delete(clear_spread_history),
        )
        .route("/api/v1/opportunity-metrics", get(list_opportunity_metrics))
        .route(
            "/api/v1/opportunity-query",
            axum::routing::post(query_opportunities),
        )
        .route("/api/v1/exchange/fills", get(exchange_fill_stream))
        .route("/api/v1/exchange/alerts", get(exchange_alert_stream))
        .route("/api/v1/execution-api-latency", get(execution_api_latency))
        .route("/api/v1/stream", get(control_stream))
        .route(
            "/api/v1/card/settings",
            get(card_api::settings).put(card_api::save_settings),
        )
        .route(
            "/api/v1/hedgings/{id}/rebalance",
            axum::routing::post(card_api::rebalance),
        )
        .route(
            "/api/v1/hedgings/{id}/close",
            axum::routing::post(card_api::close_hedging),
        )
        .route(
            "/api/v1/hedgings/{id}/open",
            axum::routing::post(card_api::open_hedging),
        )
        .route(
            "/api/v1/hedgings/{id}/reset-position",
            axum::routing::post(card_api::reset_position),
        )
        .route(
            "/api/v1/hedgings/{id}/force-calc",
            axum::routing::post(card_api::force_calc),
        )
        .route(
            "/api/v1/hedgings/{id}/profit-summary",
            get(card_api::profit_summary),
        )
        .route(
            "/api/v1/hedgings/{id}/profits",
            get(card_api::profits).post(card_api::add_profit),
        )
        .route(
            "/api/v1/hedgings/{id}/profits/{profit_id}",
            axum::routing::delete(card_api::delete_profit),
        )
        .route(
            "/api/v1/update",
            get(control_api_update::status).put(control_api_update::save_settings),
        )
        .route(
            "/api/v1/update/confirm",
            axum::routing::post(control_api_update::confirm),
        )
        .route("/api/v1/self-check", get(control_api_self_check::view))
        .route(
            "/api/v1/self-check/run",
            axum::routing::post(control_api_self_check::run),
        )
        .route(
            "/api/v1/self-check/settings",
            axum::routing::put(control_api_self_check::settings),
        )
        .route("/api/v1/health", get(health))
        .route("/api/v1/error-reporting", get(error_reporting_status));
    let core = build_core_router(&state, streams);
    // MCP 只挂在公开 Core v1 入口；工具转发到同一组 Core v1 路由，不进入插件 loopback。
    let core = core.clone().merge(core_mcp::router(
        core,
        state.mcp_settings.clone(),
        state.access_tokens.clone(),
    ));
    let mcp_settings = core_mcp::settings_router(state.mcp_settings.clone());
    let auth = auth_api::ControlAuthState::from(&state);
    let mut api = api
        .layer(middleware::from_fn_with_state(
            state.clone(),
            trading_reset_api::mutation_guard,
        ))
        .layer(DefaultBodyLimit::max(32 * 1_024))
        .with_state(state)
        .merge(mcp_settings);
    if let Some(host) = &plugins {
        // Panel RPC may call back into Core card commands. Apply operator auth here
        // without holding the trading mutation lock across the child pipe.
        api = api.merge(control_api_plugins::protected(host.clone()));
    }
    let mut api = api.layer(middleware::from_fn_with_state(auth, require_auth));
    if let Some(host) = plugins {
        api = api.merge(control_api_plugins::assets(host));
    }
    with_console_pages(api, &index)
        .fallback_service(ServeDir::new(ui_directory).not_found_service(ServeFile::new(index)))
        .nest(CORE_API_PREFIX, core)
        // Sentry：每个请求一个事务；直接加在 Router 上时须先加 HTTP 层、后加 Hub 层（外层）。
        .layer(SentryHttpLayer::new().enable_transaction())
        .layer(NewSentryLayer::<Request<Body>>::new_from_top())
}

/// 控制台页面地址（工作台、利润、设置、插件页、调试页）返回 `index.html` 且状态为 200。
///
/// `ServeDir` 的 `not_found_service` 会返回 index 内容但保留 404 状态；这些前端路由显式注册，
/// 保证直接输入地址、刷新和 PWA 安装后的导航都得到可缓存的 200 响应。其余未知路径仍是 404。
/// 路径与 `web/control-ui/src/workbench/route.ts` 一致。
fn with_console_pages(router: Router, index: &std::path::Path) -> Router {
    const PAGES: [&str; 11] = [
        "/watch",
        "/watch/{id}",
        "/profit",
        "/settings",
        "/settings/{section}",
        "/settings/{section}/{id}",
        "/plugins/{id}",
        "/debug/adapters",
        "/debug/adapters/",
        "/profit/",
        "/settings/",
    ];
    PAGES.into_iter().fold(router, |router, path| {
        router.route_service(path, ServeFile::new(index))
    })
}

fn build_plugin_core_router(
    state: &ControlApiState,
    streams: core_market_stream::StreamRuntime,
) -> Router {
    let mut state = state.clone();
    state.access_tokens = Arc::new(state.access_tokens.for_plugin_instances());
    Router::new().nest(CORE_API_PREFIX, build_core_router(&state, streams))
}

fn build_core_router(
    state: &ControlApiState,
    streams: core_market_stream::StreamRuntime,
) -> Router {
    let reads = core_market_reads::CoreReadState::from(state);
    let mut core = core_market_reads::router(reads.clone())
        .merge(core_market_stream::router(reads, streams.clone()))
        .merge(minute_candles_api::core_history_router(
            axum::extract::FromRef::from_ref(state),
            state.access_tokens.clone(),
        ));
    if let Some(events) = &state.event_stream {
        core = core.merge(core_event_stream::router(
            events.clone(),
            state.access_tokens.clone(),
            streams,
        ));
    }
    core.merge(core_card_commands::router(state.clone()))
        .merge(control_api_self_check::core_router(state))
}

fn arbitern_milliseconds_to_nanoseconds(value: i64, field: &str) -> Result<i64, ApiError> {
    value.checked_mul(1_000_000).ok_or_else(|| {
        ApiError::bad_request(
            "invalid_cursor",
            format!("{field} 超出可表示的毫秒时间范围。"),
        )
    })
}

fn arbitern_nanoseconds_to_milliseconds(value: i64) -> i64 {
    value / 1_000_000
}

fn encode_arbitern_cursor<T: Serialize>(value: &T) -> Result<String, ApiError> {
    let json = serde_json::to_vec(value).map_err(|error| ApiError::internal(error.into()))?;
    Ok(URL_SAFE_NO_PAD.encode(json))
}

fn decode_arbitern_cursor<T: serde::de::DeserializeOwned>(
    value: Option<String>,
    kind: &str,
) -> Result<Option<T>, ApiError> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let bytes = URL_SAFE_NO_PAD.decode(&value).map_err(|_| {
        ApiError::bad_request("invalid_cursor", format!("{kind} cursor 编码无效。"))
    })?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| ApiError::bad_request("invalid_cursor", format!("{kind} cursor 内容无效。")))
}

fn raw_query_pairs(raw: Option<&str>) -> Vec<(String, String)> {
    raw.map(|raw| {
        url::form_urlencoded::parse(raw.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    })
    .unwrap_or_default()
}

fn take_single_query_value(
    pairs: &[(String, String)],
    name: &str,
) -> Result<Option<String>, ApiError> {
    let mut values = pairs
        .iter()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.clone());
    let first = values.next();
    if values.next().is_some() {
        return Err(ApiError::bad_request(
            "invalid_query",
            format!("{name} 只能提供一次。"),
        ));
    }
    Ok(first)
}

fn take_array_query_values(
    pairs: &[(String, String)],
    name: &str,
) -> Result<Vec<String>, ApiError> {
    let raw = pairs
        .iter()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .collect::<Vec<_>>();
    if raw.len() == 1 && raw[0].starts_with('[') {
        return serde_json::from_str::<Vec<String>>(&raw[0]).map_err(|_| {
            ApiError::bad_request("invalid_query", format!("{name} 必须是字符串数组。"))
        });
    }
    Ok(raw)
}

fn reject_unknown_query_fields(
    pairs: &[(String, String)],
    allowed: &[&str],
) -> Result<(), ApiError> {
    if let Some((field, _)) = pairs
        .iter()
        .find(|(field, _)| !allowed.contains(&field.as_str()))
    {
        return Err(ApiError::bad_request(
            "invalid_query",
            format!("未知查询字段：{field}"),
        ));
    }
    Ok(())
}

fn parse_query_limit(value: Option<String>, default: usize) -> Result<usize, ApiError> {
    value
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| ApiError::bad_request("invalid_query", "limit 必须是非负整数。"))
        })
        .transpose()
        .map(|value| value.unwrap_or(default))
}

fn normalized_decimal(value: Decimal) -> String {
    value.normalize().to_string()
}

fn control_json<T>(
    payload: Result<Json<T>, JsonRejection>,
    resource: &str,
) -> Result<Json<T>, ApiError> {
    payload.map_err(|_| {
        ApiError::bad_request(
            "invalid_json",
            format!("{resource}请求格式无效，请检查字段和值。"),
        )
    })
}

#[cfg(test)]
#[path = "control_api_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "test_support.rs"]
mod test_support;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_control_router;
