//! 交易所无关的状态存储、业务服务、策略计算与执行收敛 Engine 公共入口。
//!
//! 本 crate 接收 Domain 值和 Ports 抽象，输出可由应用装配的内存 Store、监督器及确定性业务服务；
//! 外部协议、具体持久化、HTTP 路由、组件装配和进程启动/停机生命周期不属于本 crate。

mod access_token;
mod account_cleanup;
pub mod account_discovery;
mod account_execution_registry;
mod account_mirror;
mod account_risk;
mod account_runtime;
mod account_supervisor;
pub mod anomaly_tracker;
mod card;
mod card_books;
mod card_forced_close;
mod card_funding;
mod card_funding_runtime;
mod card_price_alert;
mod card_rebalance;
mod card_state;
pub mod core_events;
mod episode;
mod episode_runtime;
mod exchange_event;
mod execution_helpers;
mod futures_ratio;
pub mod hedging_runtime;
mod hedging_strategy;
mod instrument_status_runtime;
mod latency_metrics;
mod ledger;
mod market_change;
mod market_frame_consumer;
mod market_ingestor;
pub mod market_stats;
mod market_store;
mod operator_log_emitter;
mod opportunity;
pub mod opportunity_runtime;
mod order_confirmation;
mod pair_catalog;
mod pair_catalog_runtime;
mod pair_execution;
mod pair_strategy;
mod position_convergence;
mod position_ladder;
pub mod recovery;
mod repair_runtime;
mod runtime_settings;
pub mod runtime_support;
pub mod self_check;
mod spread_history;
mod spread_history_runtime;
mod spread_math;
mod stable_fx;
mod stable_fx_runtime;
mod strategy_positions;
mod subscription_registry;
#[cfg(test)]
mod test_support;
mod threshold_notification;
mod tick_store;
mod trade_trace;
mod trading_mode;

pub use access_token::{
    ACCESS_TOKEN_LAST_USED_THROTTLE_NS, AccessTokenService, AccessTokenServiceError,
    IssuedAccessToken, hash_token,
};
pub use account_cleanup::{
    AccountCleanup, AccountCleanupError, AccountCleanupReport, CleanupDust, cleanup_cash_asset,
    cleanup_cash_positions, cleanup_read,
};
pub use account_execution_registry::{
    AccountExecutionPorts, AccountExecutionRegistry, OpeningBalancePolicy, OrderLatencySample,
    OrderLatencyStatus,
};
pub use account_mirror::{
    AccountMirror, AccountUpdate, PendingOrder, PositionIntentToken, ReconcileCheckpoint,
};
pub use account_risk::{
    ACCOUNT_RISK_TTL_NS, MAINTENANCE_TIERS_TTL_NS, card_maintenance_ratio, card_risk_action,
    liquidation_distance, maintenance_margin_rate, risk_metric_is_fresh,
};
pub use account_runtime::{
    AccountMarketRuntimeView, AccountRuntimeManager, AccountRuntimePhase, AccountRuntimeSummary,
    AccountRuntimeSystem, AccountRuntimeView, account_runtime_error,
};
pub use account_supervisor::{AccountRuntimeStatus, AccountSupervisor, AccountSupervisorError};
pub use card::{CardAbPending, CardPendingAction, CardState, card_pretrade_rebalance};
pub use card_books::CardBooks;
pub use card_forced_close::{CardForcedClose, CardForcedCloses};
pub use card_funding::{card_funding_profit, card_funding_snapshot};
pub use card_funding_runtime::CardFundingRuntime;
pub use card_price_alert::{
    CardPriceAlertEvent, CardPriceAlertInput, CardPriceAlertState, card_price_change_percent,
    evaluate_card_price_alerts,
};
pub use card_rebalance::{CardRebalanceInput, CardRebalancePair, plan_card_rebalance};
pub use card_state::{RuntimeHedgingStore, SharedRuntimeHedgingRecord};
pub use episode::{
    EPISODE_FINALIZE_DELAY_NS, EPISODE_FINALIZE_RETRY_NS, EPISODE_FUNDING_LOOKBACK_NS,
    EPISODE_ZERO_CONFIRM_NS, EpisodeObservation, EpisodeProjector, EpisodeProjectorError,
    EpisodeReconcileError, EpisodeReconciler, EpisodeReconciliationAction, EpisodeSettlementAction,
    EpisodeSettler,
};
pub use episode_runtime::{EpisodeRuntime, RoundStop};
pub use exchange_event::{EXCHANGE_ALERT_COOLDOWN_MS, ExchangeEventHub};
pub use execution_helpers::execution_client_order_id;
pub(crate) use execution_helpers::{
    execution_result_label, hedging_account_scope, hedging_pair, hedging_pair_id,
    pair_leg_lock_key, record_execution_errors,
};
pub use futures_ratio::{
    FuturesRatioBatchInput, FuturesRatioQuotes, RatioQuantityRange, futures_ratio_amount_input,
    futures_ratio_close_batch, futures_ratio_open_batch, futures_ratio_order_quantities,
    futures_ratio_quotes, minimum_futures_ratio_order_notional,
    minimum_futures_ratio_order_quantity,
};
pub use hedging_strategy::{
    AdjustmentCause, FormulaLegInput, FormulaRuntimeInput, PairNotionalBbo, PairNotionalOrderSize,
    SpreadBatchInput, SpreadThresholdCyclePhase, StrategistDecision, StrategistMarketInput,
    StrategistSteps, amount_order_size, amount_position_quantity, bbo_order_quantity,
    build_formula_context, card_opening_capacity, common_lot_step, decide_hedging_target,
    decide_prepared_hedging_target, minimum_order_notional, minimum_order_quantity,
    minimum_pair_order_notional, notional_target_quantity, spread_close_amounts,
    spread_opening_capacity, spread_order_batch, spread_quantity_range, strategist_steps,
};
pub use instrument_status_runtime::InstrumentStatusRuntime;
pub use latency_metrics::{LatencyDistribution, LatencySnapshot, latency_snapshot};
pub use ledger::{BackfillReport, LedgerService, LedgerServiceError};
pub use market_change::{CommittedMarketFrame, MarketChangeHub, MarketUpdate};
pub use market_frame_consumer::{consume_ticks, consume_validated_ticks};
pub use market_ingestor::MarketIngestor;
pub use market_store::{HISTORICAL_RATE_SERIES_LIMIT, KLINE_SERIES_LIMIT, MarketKey, MarketStore};
pub use operator_log_emitter::{LOG_BATCH_SIZE, OperatorLogEmitter};
pub use opportunity::{
    FormulaMetricValue, FormulaMetrics, OpportunityFormulaValues, OpportunityFormulas,
    arbitern_evaluation_error,
};
pub use order_confirmation::{
    ArbiternNoopOrderPreparation, CARD_ORDER_CHECK_DELAY, card_order_check_delay,
};
pub use pair_catalog::{PairCatalogPage, PairCatalogStore};
pub use pair_catalog_runtime::{
    RunningDerivedMarketRouting, RunningPairCatalog, RunningWatchedScope,
    start_derived_market_routing, start_pair_catalog_refresh, start_watched_scope_reconciliation,
};
pub use pair_execution::{
    PairBalance, PairLegLockKey, PairLockRegistry, PairLockToken, PairRepairMode, PairRepairTarget,
    assess_pair_balance,
};
pub use pair_strategy::{
    DEFAULT_SLIPPAGE_TICKS, PairStrategyEvaluation, PairStrategySpec, PairStrategySpecError,
    PairStrategyState, PairStrategyThresholds, PairStrategyWorker, PairStrategyWorkerError,
    PairTarget, PairTradeDirection,
};
pub use position_convergence::{
    ExecutionLeg, ExecutionQuote, HedgingLegRole, LegExecutionResult, LegNoopReason,
    LegPlanDecision, LegPlanningInput, PairConvergenceDecision, PairExecutionReport,
    PairRepairLegPlanningInput, PairRepairPlanningInput, PlanBlockReason, PlannedLeg,
    PositionConvergenceExecutor, fresh_opening_margin, hedge_leg_targets, opening_margin_metric,
    plan_leg, plan_pair_repair,
};
pub use position_ladder::{
    CloseLadderSelection, PositionBatchSignal, PositionBatchSignalInput, position_batch_amounts,
    position_batch_signal, position_batch_signal_with_close_tier,
};
pub use runtime_settings::RuntimeSettings;
pub use runtime_support::{WorkerBackoff, unix_timestamp_ms, unix_timestamp_ns, wait_or_cancel};
pub use spread_history::{SpreadKeyPointDetector, build_spread_history_sample};
pub use spread_history_runtime::SpreadHistoryRuntime;
pub use spread_math::symmetric_spread_bps;
pub use stable_fx::{
    FX_CACHE_TTL_NS, FX_MAX_SOURCE_DEVIATION, FX_MIN_SOURCES, FX_PARITY_TOLERANCE,
    FX_SOURCE_TTL_NS, FxSource, QuoteFx, StableFxStore,
};
pub use stable_fx_runtime::{
    RunningStableFx, fx_watch_entries, hedging_quote_fx, start_stable_fx_refresh,
};
pub use strategy_positions::StrategyPositions;
pub use subscription_registry::SubscriptionRegistry;
pub use threshold_notification::threshold_notification_messages;
pub use tick_store::{
    DEFAULT_MARKET_FRESHNESS_NS, FreshBboSnapshot, FreshPairBboSnapshot, LatestTickValue,
    MarketSnapshot, PairBboSnapshotError, TickKey, TickStore,
};
pub use trading_mode::TradingModeState;
