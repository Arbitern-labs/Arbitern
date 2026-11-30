//! 交易所无关的状态存储、业务服务、策略计算与执行收敛 Engine 公共入口。
//!
//! 本 crate 接收 Domain 值和 Ports 抽象，输出可由应用装配的内存 Store、监督器及确定性业务服务；
//! 外部协议、具体持久化、HTTP 路由、组件装配和进程启动/停机生命周期不属于本 crate。

mod access_token;
mod account_cleanup;
mod account_mirror;
mod account_risk;
mod account_supervisor;
mod astro_books;
mod astro_card;
mod astro_forced_close;
mod astro_funding;
mod astro_price_alert;
mod astro_rebalance;
mod episode;
mod exchange_event;
mod futures_ratio;
mod hedging_strategy;
mod ledger;
mod market_change;
mod market_ingestor;
mod market_store;
mod notification;
mod opportunity;
mod order_confirmation;
mod pair_catalog;
mod pair_execution;
mod pair_strategy;
mod position_convergence;
mod position_ladder;
mod runtime_hedging;
mod spread_history;
mod spread_math;
mod stable_fx;
mod strategy_positions;
mod threshold_notification;
mod tick_store;
mod trading_mode;

pub use access_token::{
    ACCESS_TOKEN_LAST_USED_THROTTLE_NS, AccessTokenService, AccessTokenServiceError,
    IssuedAccessToken, hash_token,
};
pub use account_cleanup::{
    AccountCleanup, AccountCleanupError, AccountCleanupReport, CleanupDust, cleanup_cash_asset,
    cleanup_cash_positions, cleanup_read,
};
pub use account_mirror::{
    AccountMirror, AccountUpdate, PendingOrder, PositionIntentToken, ReconcileCheckpoint,
};
pub use account_risk::{
    ACCOUNT_RISK_TTL_NS, MAINTENANCE_TIERS_TTL_NS, astro_maintenance_ratio, astro_risk_action,
    liquidation_distance, maintenance_margin_rate, risk_metric_is_fresh,
};
pub use account_supervisor::{AccountRuntimeStatus, AccountSupervisor, AccountSupervisorError};
pub use astro_books::AstroBooks;
pub use astro_card::{
    AstroAbPending, AstroCardState, AstroPendingAction, astro_pretrade_rebalance,
};
pub use astro_forced_close::{AstroForcedClose, AstroForcedCloses};
pub use astro_funding::{astro_funding_profit, astro_funding_snapshot};
pub use astro_price_alert::{
    AstroPriceAlertEvent, AstroPriceAlertInput, AstroPriceAlertState, astro_price_change_percent,
    evaluate_astro_price_alerts,
};
pub use astro_rebalance::{AstroRebalanceInput, AstroRebalancePair, plan_astro_rebalance};
pub use episode::{
    EPISODE_FINALIZE_DELAY_NS, EPISODE_FINALIZE_RETRY_NS, EPISODE_FUNDING_LOOKBACK_NS,
    EPISODE_ZERO_CONFIRM_NS, EpisodeObservation, EpisodeProjector, EpisodeProjectorError,
    EpisodeReconcileError, EpisodeReconciler, EpisodeReconciliationAction, EpisodeSettlementAction,
    EpisodeSettler,
};
pub use exchange_event::{EXCHANGE_ALERT_COOLDOWN_MS, ExchangeEventHub};
pub use futures_ratio::{
    FuturesRatioBatchInput, FuturesRatioQuotes, RatioQuantityRange, futures_ratio_amount_input,
    futures_ratio_close_batch, futures_ratio_open_batch, futures_ratio_order_quantities,
    futures_ratio_quotes, minimum_futures_ratio_order_notional,
    minimum_futures_ratio_order_quantity,
};
pub use hedging_strategy::{
    AdjustmentCause, FormulaLegInput, FormulaRuntimeInput, PairNotionalBbo, PairNotionalOrderSize,
    SpreadBatchInput, SpreadThresholdCyclePhase, StrategistDecision, StrategistMarketInput,
    StrategistSteps, amount_order_size, amount_position_quantity, astro_opening_capacity,
    bbo_order_quantity, build_formula_context, common_lot_step, decide_hedging_target,
    decide_prepared_hedging_target, minimum_order_notional, minimum_order_quantity,
    minimum_pair_order_notional, notional_target_quantity, spread_close_amounts,
    spread_opening_capacity, spread_order_batch, spread_quantity_range, strategist_steps,
};
pub use ledger::{BackfillReport, LedgerService, LedgerServiceError};
pub use market_change::{CommittedMarketFrame, MarketChangeHub, MarketUpdate};
pub use market_ingestor::MarketIngestor;
pub use market_store::{HISTORICAL_RATE_SERIES_LIMIT, KLINE_SERIES_LIMIT, MarketKey, MarketStore};
pub use notification::{NotificationSendReport, NotificationService, NotificationServiceError};
pub use opportunity::{
    FormulaMetricValue, FormulaMetrics, OpportunityFormulaValues, OpportunityFormulas,
    arbitern_evaluation_error,
};
pub use order_confirmation::{
    ASTRO_ORDER_CHECK_DELAY, ArbiternNoopOrderPreparation, astro_order_check_delay,
};
pub use pair_catalog::{PairCatalogPage, PairCatalogStore};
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
pub use runtime_hedging::{RuntimeHedgingStore, SharedRuntimeHedgingRecord};
pub use spread_history::{SpreadKeyPointDetector, build_spread_history_sample};
pub use spread_math::symmetric_spread_bps;
pub use stable_fx::{
    FX_CACHE_TTL_NS, FX_MAX_SOURCE_DEVIATION, FX_MIN_SOURCES, FX_PARITY_TOLERANCE,
    FX_SOURCE_TTL_NS, FxSource, QuoteFx, StableFxStore,
};
pub use strategy_positions::StrategyPositions;
pub use threshold_notification::threshold_notification_messages;
pub use tick_store::{
    DEFAULT_MARKET_FRESHNESS_NS, FreshBboSnapshot, FreshPairBboSnapshot, LatestTickValue,
    MarketSnapshot, PairBboSnapshotError, TickKey, TickStore,
};
pub use trading_mode::TradingModeState;
