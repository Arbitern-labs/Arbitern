//! 控制面 HTTP/WebSocket 协议入口、PWA 投影与资源 Handler。
//!
//! 本模块把 JSON/Query/Path 解码成应用请求，将领域状态映射为稳定 DTO，并统一处理
//! 错误响应、bootstrap 快照、revisioned WebSocket 增量和执行 API 网络探测。账户、监控、
//! Hedging、币名映射、通知、日志与 Episode 操作全部通过服务或 Port 完成；这里不直接访问 `SQLite`
//! 表、不解析交易所协议，也不向浏览器暴露内部 `watch`、Store 锁、凭据或 Adapter 私有载荷。

use crate::{
    account_runtime::{
        AccountExecutionRegistry, AccountRuntimeManager, AccountRuntimeSummary, AccountRuntimeView,
    },
    account_store::{
        AccountSecrets, AccountStore, AccountVerificationStatus, AccountView, AccountWalletProfile,
        NewAccount,
    },
    account_verifier::{
        AccountVerifier, AccountWalletEquityKind, SUPPORTED_ACCOUNT_ROUTES, supported_account_route,
    },
    auth::{AuthFailure, AuthService, AuthenticatedSession, LoginSession},
    config::{FixedPairStrategyDescriptor, RegisteredBboMarket, StrategyMarketDescriptor},
    diagnostic_journal::RunningDiagnosticJournal,
    dynamic_config::MarketConfigSnapshot,
    hedging_runtime::HedgingRuntime,
    log_runtime::OperatorLogEmitter,
    market_pipeline_runtime::MarketPipelineManager,
    runtime_support::{now_rfc3339, random_resource_id, timestamp_ns_rfc3339, unix_timestamp_ns},
    spread_history_runtime::SpreadHistoryRuntime,
    stable_fx_runtime::{RunningStableFx, start_stable_fx_refresh},
    subscription_registry::SubscriptionRegistry,
};
use anyhow::{Context, Result};
use arb_domain::{
    ALL_OPERATOR_LOG_LEVELS, AccessTokenView, AccountBalance, AccountOrderUpdate, AccountPosition,
    AccountScope, AdjustmentCursor, AdjustmentQuery as DomainAdjustmentQuery, AdjustmentScope,
    BooleanFormula, Episode, EpisodeCursor, EpisodeEventCursor, EpisodeEventQuery, EpisodeFill,
    EpisodeFillPage, EpisodeFunding, EpisodeFundingPage, EpisodeQuery, EpisodeStatus,
    ExchangeAlert, ExchangeFillEvent, FormulaContext, FormulaEvaluationError, FormulaParameter,
    FormulaVariable, Hedging, HedgingCursor, HedgingExecutionSettings, HedgingLeg,
    HedgingNotionalExecutionSettings, HedgingQuery as DomainHedgingQuery, HedgingRecord,
    HedgingStatus, HedgingUpdate, HistoricalRateType, LedgerFact, LedgerFactKind,
    MAX_FORMULA_PARAMS, MarketType, MetricDefinition, MetricDimension, Notification,
    NotificationConfig, NotificationUpdate, NotificationView, NumericFormula, OperatorLogCursor,
    OperatorLogLevel, OperatorLogPage, OperatorLogQuery, OperatorLogRecord, PairCatalogEntry,
    PairDefinition, PairDefinitionKind, PairDefinitionLeg, PositionSide, ReferenceData,
    SPREAD_HISTORY_RETENTION_NS, SPREAD_THRESHOLD_POSITION_STRATEGY_ID, SpreadBboSnapshot,
    SpreadDirection, SpreadHistoryLeg, SpreadHistoryOrientation, SpreadHistoryQuery,
    SpreadHistorySource, SpreadKeyPointReason, StoredHedging, StrategyDefinition,
    StrategyQuery as DomainStrategyQuery, StrategySource, ThresholdDefinition, TickType, TradeFill,
    Venue, builtin_metrics, builtin_strategies, builtin_thresholds,
};
use arb_engine_core::{
    AccessTokenService, AccessTokenServiceError, AccountMirror, ExchangeEventHub, FormulaLegInput,
    FormulaMetricValue, FormulaMetrics, FormulaRuntimeInput, LedgerService, MarketChangeHub,
    MarketKey, MarketStore, NotificationService, NotificationServiceError, OpportunityFormulas,
    PairCatalogStore, PairStrategySpec, PairStrategyState, PairStrategyWorker, PairTradeDirection,
    RuntimeHedgingStore, StableFxStore, TickStore, arbitern_evaluation_error,
    build_formula_context,
};
use arb_ports::{
    AccountDataError, ControlStateError, ControlStatePort, EpisodeStateError, EpisodeStatePort,
    NotificationDeliveryError, NotificationStatePort, OperatorLogStatePort, OperatorStateError,
    PersistedLedgerEvent, PersistencePort, SpreadHistoryError, SpreadHistoryPort,
};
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
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env,
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Mutex, RwLock, broadcast, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use tower_http::services::{ServeDir, ServeFile};

#[path = "control_api_trading_reset.rs"]
mod trading_reset_api;

#[path = "control_api_opportunity_runtime.rs"]
mod opportunity_runtime;
use opportunity_runtime::OpportunityRuntime;

#[path = "control_api_account_discovery.rs"]
mod account_discovery;
pub(crate) use account_discovery::rediscover_persisted_account;
use account_discovery::{
    AccountDiscovery, discover_account_routes, map_account_discovery_error,
    validate_supported_account_routes,
};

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

#[path = "control_api_notifications.rs"]
mod notifications_api;
#[cfg(test)]
use notifications_api::*;
#[cfg(not(test))]
use notifications_api::{
    create_notification, delete_notification, issue_access_token, list_access_tokens,
    list_notifications, rename_access_token, revoke_access_token, test_notification,
    update_notification,
};

#[path = "control_api_astro.rs"]
mod astro_api;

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
    CreateOpportunityLeg, CreateOpportunityRequest, OpportunityDefinitionView,
    RegisteredMarketView, catalog_stats, create_opportunity, delete_opportunity,
    list_halted_markets, list_market_routes, list_opportunity_metrics, list_registered_markets,
    query_opportunities, search_catalog, search_markets, update_opportunity,
};

#[path = "control_api_opening_preview.rs"]
mod opening_preview_api;
use opening_preview_api::{get_minimum_order_amount, get_minimum_pair_order_amount};

#[path = "control_api_leverage.rs"]
mod leverage_api;
use leverage_api::get_leverage_limits;

#[path = "control_api_opportunity_source.rs"]
mod opportunity_source_api;
use opportunity_source_api::get_opportunity_feed;

#[path = "control_api_minute_candles.rs"]
mod minute_candles_api;
use minute_candles_api::get_minute_candles;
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
pub(crate) use accounts_api::rediscovered_account_markets;
#[cfg(test)]
use accounts_api::*;
#[cfg(not(test))]
use accounts_api::{
    AccountControlView, account_equity, account_state, create_account, create_arbitern_account,
    delete_account, delete_arbitern_account, get_egress_ip, list_account_routes, list_accounts,
    refresh_arbitern_account, replace_arbitern_account_credential, update_account,
    update_arbitern_account,
};

#[path = "control_api_auth.rs"]
mod auth_api;
pub(crate) use auth_api::control_bind_address;
#[cfg(test)]
use auth_api::*;
#[cfg(not(test))]
use auth_api::{
    auth_required, auth_session, confirm_setup, control_ui_directory, disable_totp, login, logout,
    require_auth, setup, setup_status,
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
    map_notification_delivery_error, map_notification_service_error, map_operator_state_error,
};

const CONTROL_PORT: u16 = 8_787;
const CONTROL_HOST_ENV: &str = "ARBITERN_CONTROL_HOST";
const AUTH_REQUIRED_ENV: &str = "ARBITERN_AUTH_REQUIRED";
const CONTROL_UI_DIR_ENV: &str = "ARBITERN_CONTROL_UI_DIR";
const CONTROL_EVENT_CAPACITY: usize = 256;
const ACCOUNT_VERIFY_TIMEOUT: Duration = Duration::from_secs(15);
// arbitern account.add 只给每个钱包净值探测 5 秒；失败/超时不阻断账户创建，而是返回 null。
const ACCOUNT_CREATE_WALLET_EQUITY_TIMEOUT: Duration = Duration::from_secs(5);
// 只对 Adapter 明确标成瞬时网络故障的请求重试；交易所拒绝、签名错误和输入错误
// 不重试，避免把权限问题放大成重复请求。数组中的等待时间计入同一请求总超时。
const ACCOUNT_NETWORK_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(250), Duration::from_millis(750)];
const CONTROL_RECORD_LIMIT: u32 = 200;

#[derive(Clone)]
/// Handler 共享的只读/服务句柄集合；所有可变业务状态仍由各自的 Engine 服务串行化。
struct ControlApiState {
    trading_reset: Arc<crate::trading_reset::TradingReset>,
    subscriptions: Arc<SubscriptionRegistry>,
    auth: Arc<AuthService>,
    auth_required: bool,
    projection: Arc<ControlProjection>,
    accounts: Arc<AccountStore>,
    verifier: Arc<AccountVerifier>,
    account_runtimes: Arc<AccountRuntimeManager>,
    account_mirror: Arc<AccountMirror>,
    account_execution: Arc<AccountExecutionRegistry>,
    opportunities: Arc<OpportunityRuntime>,
    pair_catalog: Arc<PairCatalogStore>,
    market_stats: Arc<crate::market_stats::MarketStatsService>,
    minute_candles: Arc<crate::minute_candle_cache::MinuteCandleCache>,
    five_minute_candles: Arc<crate::minute_candle_cache::MinuteCandleCache>,
    market_pipelines: Arc<MarketPipelineManager>,
    tick_store: Arc<TickStore>,
    market_store: Arc<MarketStore>,
    ledger: LedgerService,
    control_state: Arc<dyn ControlStatePort>,
    episode_state: Arc<dyn EpisodeStatePort>,
    notification_state: Arc<dyn NotificationStatePort>,
    operator_logs: Arc<dyn OperatorLogStatePort>,
    notification_service: Arc<NotificationService>,
    access_tokens: Arc<AccessTokenService>,
    hedging_runtime: Arc<HedgingRuntime>,
    exchange_events: Arc<ExchangeEventHub>,
    spread_history: Arc<dyn SpreadHistoryPort>,
    ui_preferences: Arc<UiPreferences>,
}

/// 控制面启动后的生命周期句柄。`join` 按投影、HTTP 服务、运行时的依赖顺序等待，
/// 让优雅退出先停止入口，再回收动态 Worker。
pub(crate) struct RunningControlApi {
    pub(crate) address: SocketAddr,
    server_task: JoinHandle<Result<()>>,
    projection_task: Option<JoinHandle<()>>,
    opportunity_runtime: Arc<OpportunityRuntime>,
    hedging_runtime: Arc<HedgingRuntime>,
    spread_history_runtime: SpreadHistoryRuntime,
    stable_fx: RunningStableFx,
    diagnostic_journal: RunningDiagnosticJournal,
}

/// 应用入口注入的边界依赖。该结构只做装配，不持有额外的控制面业务缓存。
pub(crate) struct ControlApiDependencies {
    pub(crate) trading_reset: Arc<crate::trading_reset::TradingReset>,
    pub(crate) accounts: Arc<AccountStore>,
    pub(crate) verifier: Arc<AccountVerifier>,
    pub(crate) account_runtimes: Arc<AccountRuntimeManager>,
    pub(crate) tick_store: Arc<TickStore>,
    pub(crate) market_changes: Arc<MarketChangeHub>,
    pub(crate) market_config: Arc<MarketConfigSnapshot>,
    pub(crate) pair_catalog: Arc<PairCatalogStore>,
    pub(crate) market_stats: Arc<crate::market_stats::MarketStatsService>,
    pub(crate) market_pipelines: Arc<MarketPipelineManager>,
    pub(crate) subscriptions: Arc<SubscriptionRegistry>,
    pub(crate) market_store: Arc<MarketStore>,
    pub(crate) account_mirror: Arc<AccountMirror>,
    pub(crate) account_execution: Arc<AccountExecutionRegistry>,
    pub(crate) persistence: Arc<dyn PersistencePort>,
    pub(crate) control_state: Arc<dyn ControlStatePort>,
    pub(crate) episode_state: Arc<dyn EpisodeStatePort>,
    pub(crate) notification_state: Arc<dyn NotificationStatePort>,
    pub(crate) operator_logs: Arc<dyn OperatorLogStatePort>,
    pub(crate) spread_history: Arc<dyn SpreadHistoryPort>,
    pub(crate) notification_service: Arc<NotificationService>,
    pub(crate) access_tokens: Arc<AccessTokenService>,
    pub(crate) exchange_events: Arc<ExchangeEventHub>,
    pub(crate) runtime_hedgings: Arc<RuntimeHedgingStore>,
    pub(crate) operator_log_emitter: OperatorLogEmitter,
}

impl RunningControlApi {
    pub(crate) async fn join(self) -> Result<()> {
        if let Some(projection_task) = self.projection_task {
            projection_task.await.context("固定监控投影任务异常退出")?;
        }
        self.server_task
            .await
            .context("control API task panicked")??;
        self.opportunity_runtime.join().await;
        self.hedging_runtime.join().await;
        self.spread_history_runtime.join().await;
        self.stable_fx.join().await;
        self.diagnostic_journal.join().await;
        Ok(())
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) async fn start_control_api(
    descriptor: Option<FixedPairStrategyDescriptor>,
    strategy_state: Option<watch::Receiver<PairStrategyState>>,
    fixed_strategy_shutdown: CancellationToken,
    dependencies: ControlApiDependencies,
    shutdown: CancellationToken,
) -> Result<RunningControlApi> {
    // 先恢复控制状态和长期运行时，再绑定 HTTP 端口；关闭沿共享取消信号传播，join 回收任务。
    // 下单延迟只读执行路由的内存样本，无采样任务，也不在启动或查询时请求交易所。
    let ControlApiDependencies {
        trading_reset,
        accounts,
        verifier,
        account_runtimes,
        tick_store,
        market_changes,
        market_config,
        pair_catalog,
        market_stats,
        market_pipelines,
        subscriptions,
        market_store,
        account_mirror,
        account_execution,
        persistence,
        control_state,
        episode_state,
        notification_state,
        operator_logs,
        spread_history,
        notification_service,
        access_tokens,
        exchange_events,
        runtime_hedgings,
        operator_log_emitter,
    } = dependencies;
    let initial_opportunity_id = descriptor
        .as_ref()
        .map(|descriptor| descriptor.opportunity_id.clone());
    let projection = Arc::new(ControlProjection::new(accounts.len().await));
    projection
        .set_operator_resource_counts(
            notification_service
                .list()
                .await
                .map_err(|error| anyhow::anyhow!(error.to_string()))?
                .len(),
            access_tokens
                .list()
                .await
                .map_err(|error| anyhow::anyhow!(error.to_string()))?
                .len(),
        )
        .await;
    let opportunity_runtime = Arc::new(OpportunityRuntime::new(
        Arc::clone(&projection),
        Arc::clone(&tick_store),
        Arc::clone(&market_changes),
        market_config,
        Arc::clone(&pair_catalog),
        Arc::clone(&subscriptions),
        initial_opportunity_id,
        fixed_strategy_shutdown.clone(),
        Arc::clone(&control_state),
        shutdown.clone(),
    ));
    opportunity_runtime
        .restore()
        .await
        .map_err(|error| anyhow::anyhow!(error.message))?;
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
    let hl_reverse = env::var("ARB_HL_CLOSE_ALLOW_REVERSE_POSITION")
        .unwrap_or_else(|_| "false".into())
        .parse::<bool>()
        .context("ARB_HL_CLOSE_ALLOW_REVERSE_POSITION must be true or false")?;
    runtime_hedgings
        .hl_close_allow_reverse_position
        .store(hl_reverse, Ordering::Relaxed);
    // 稳定币汇率只读目录与 TickStore，每秒刷新内存快照；Tick 热路径只读取该快照。
    let fx = Arc::new(StableFxStore::new());
    let stable_fx = start_stable_fx_refresh(
        Arc::clone(&pair_catalog),
        Arc::clone(&tick_store),
        Arc::clone(&fx),
        shutdown.clone(),
    );
    let hedging_runtime = Arc::new(HedgingRuntime::new(
        Arc::clone(&control_state),
        Arc::clone(&tick_store),
        Arc::clone(&market_store),
        Arc::clone(&market_changes),
        Arc::clone(&subscriptions),
        Arc::clone(&account_mirror),
        Arc::clone(&account_execution),
        Arc::clone(&notification_service),
        Arc::clone(&exchange_events),
        runtime_hedgings,
        Arc::clone(&fx),
        operator_log_emitter,
        shutdown.clone(),
    ));
    if trading_reset.incomplete().await {
        hedging_runtime.pause_for_reset().await;
    } else {
        hedging_runtime.restore().await?;
    }
    let spread_history_runtime = SpreadHistoryRuntime::start(
        Arc::clone(&control_state),
        Arc::clone(&spread_history),
        Arc::clone(&tick_store),
        Arc::clone(&market_changes),
        shutdown.clone(),
    );
    // 卡片执行诊断只读内存采样并写日志，随全局取消退出；在 HTTP 服务停止后 join。
    let diagnostic_journal =
        RunningDiagnosticJournal::start(Arc::clone(&hedging_runtime), shutdown.clone());
    let auth = Arc::new(AuthService::load(accounts.control_directory())?);
    let auth_required = auth_required();
    let ui_preferences = Arc::new(UiPreferences::load(
        accounts.control_directory(),
        accounts.len().await > 0,
    )?);
    let state = ControlApiState {
        trading_reset,
        subscriptions,
        auth,
        auth_required,
        projection,
        accounts,
        verifier,
        account_runtimes,
        account_mirror,
        account_execution,
        opportunities: Arc::clone(&opportunity_runtime),
        pair_catalog,
        market_stats,
        minute_candles: Arc::default(),
        five_minute_candles: Arc::new(
            crate::minute_candle_cache::MinuteCandleCache::with_max_chunks(
                crate::minute_candle_cache::FIVE_MINUTE_MAX_CHUNKS,
            ),
        ),
        market_pipelines,
        tick_store,
        market_store,
        ledger: LedgerService::new(persistence),
        control_state,
        episode_state,
        notification_state,
        operator_logs,
        notification_service,
        access_tokens,
        hedging_runtime: Arc::clone(&hedging_runtime),
        exchange_events,
        spread_history,
        ui_preferences,
    };
    // 部署启动即探测公网出口 IP，供添加账户页提示用户填写交易所 API Key 白名单。
    accounts_api::spawn_egress_ip_probe(shutdown.clone());
    let router = build_router(state, control_ui_directory());
    let address = control_bind_address()?;
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("failed to bind control API on {address}"))?;
    let address = listener
        .local_addr()
        .context("failed to read bound control API address")?;
    let server_task = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
        .context("control API server failed")
    });
    Ok(RunningControlApi {
        address,
        server_task,
        projection_task,
        opportunity_runtime,
        hedging_runtime,
        spread_history_runtime,
        stable_fx,
        diagnostic_journal,
    })
}

#[allow(clippy::too_many_lines)]
fn build_router(state: ControlApiState, ui_directory: PathBuf) -> Router {
    // `/api/v1/*` 是控制面 API；静态 PWA 走同一个同源 Router。认证开启时仅把需要
    // 操作状态的 v1 路由挂在 Cookie/Bearer 中间件下，健康检查和认证引导路由保持公开。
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
            "/api/v1/notifications",
            get(list_notifications).post(create_notification),
        )
        .route(
            "/api/v1/notifications/test",
            axum::routing::post(test_notification),
        )
        .route(
            "/api/v1/notifications/{id}",
            axum::routing::put(update_notification).delete(delete_notification),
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
        .route("/api/v1/opportunity-feed", get(get_opportunity_feed))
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
            "/api/v1/astro/settings",
            get(astro_api::settings).put(astro_api::save_settings),
        )
        .route(
            "/api/v1/hedgings/{id}/rebalance",
            axum::routing::post(astro_api::rebalance),
        )
        .route(
            "/api/v1/hedgings/{id}/close",
            axum::routing::post(astro_api::close_hedging),
        )
        .route(
            "/api/v1/hedgings/{id}/open",
            axum::routing::post(astro_api::open_hedging),
        )
        .route(
            "/api/v1/hedgings/{id}/reset-position",
            axum::routing::post(astro_api::reset_position),
        )
        .route(
            "/api/v1/hedgings/{id}/force-calc",
            axum::routing::post(astro_api::force_calc),
        )
        .route(
            "/api/v1/hedgings/{id}/profit-summary",
            get(astro_api::profit_summary),
        )
        .route(
            "/api/v1/hedgings/{id}/profits",
            get(astro_api::profits).post(astro_api::add_profit),
        )
        .route(
            "/api/v1/hedgings/{id}/profits/{profit_id}",
            axum::routing::delete(astro_api::delete_profit),
        )
        .route("/api/v1/health", get(health));
    api.layer(middleware::from_fn_with_state(
        state.clone(),
        trading_reset_api::mutation_guard,
    ))
    .layer(DefaultBodyLimit::max(32 * 1_024))
    .layer(middleware::from_fn_with_state(state.clone(), require_auth))
    // ServeDir 的 not_found_service 会返回 index 内容但保留 404 状态；显式注册调试页，
    // 保证直接输入地址、刷新和 PWA 安装后的导航都得到可缓存的 200 响应。
    .route_service("/debug/adapters", ServeFile::new(index.clone()))
    .route_service("/debug/adapters/", ServeFile::new(index.clone()))
    .fallback_service(ServeDir::new(ui_directory).not_found_service(ServeFile::new(index)))
    .with_state(state)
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
