//! 交易所无关的核心领域模型与稳定公共入口。
//!
//! 本 crate 汇总账户、行情、目录、控制资源、公式、订单和账本值对象，并从 Venue、市场类型与原生
//! instrument 生成稳定市场身份；异步 I/O、外部协议、状态存储、策略编排和应用生命周期不属于此处。
//!
//! 工作区内其余 crate 都直接或间接依赖本 crate：这里的任何改动都会让它们全部重新编译，
//! 只在确属交易所无关的共享模型时才放进来。

mod card_controls;
mod card_funding;
mod card_risk;
pub use card_controls::{
    CardCheckpoint, CardOptions, CardProfit, CardProfitKind, CardProfitSummary, CardRebalanceMode,
    CardScheduledAdjustment, CardTransferMode,
};
pub use card_funding::{CardFundingCard, CardFundingLeg, CardFundingSnapshot};
pub use card_risk::CardGlobalSettings;

mod account;
mod account_discovery;
mod account_risk;
mod capabilities;
mod catalog;
mod coin_name_mapping;
mod control;
mod episode;
mod exchange_event;
mod formula;
mod futures_ratio;
mod ledger;
mod market;
mod operator;
mod order;
mod position_ladder;
mod reference;
mod spread_history;
mod stable_quote;
mod subscription;
mod venue;

pub use futures_ratio::{
    FUTURES_RATIO_STRATEGY_ID, FuturesRatioConfig, SPOT_RATIO_STRATEGY_ID, futures_ratio_strategy,
    is_position_cycle_strategy, is_ratio_strategy, ratio_strategy_accepts_markets,
    spot_ratio_strategy,
};
pub use ledger::{
    BalanceAdjustmentFact, BorrowRepayAction, BorrowRepayFact, ExchangeAcknowledgementFact,
    FeeFact, ForcedFillAllocationFact, ForcedFillShare, FundingAllocationFact, FundingShare,
    InterestFact, LedgerEvent, LedgerFact, LedgerFactKind, OrderIntentFact, OrderOwnership,
    OrderRequestFact, OrderStateFact, StrategyPositionResetFact,
};
pub use market::{
    MARKET_FRAME_ALIGNMENT, MARKET_FRAME_SCHEMA_VERSION, MARKET_FRAME_SIZE,
    MARKET_FRAME_VALUE_CAPACITY, MarketChannel, MarketFrame, MarketFrameError, PairId,
    TICK_TYPE_COUNT, TickType, TickValue,
};
pub use operator::{
    ACCESS_TOKEN_PREFIX, ALL_OPERATOR_LOG_LEVELS, AccessTokenGrant, AccessTokenRecord,
    AccessTokenScope, AccessTokenView, BARK_SOUNDS, BarkLevel, HEDGING_DIAGNOSTIC_LOG_EVENT,
    NewOperatorLogRecord, Notification, NotificationChannel, NotificationConfig,
    NotificationUpdate, NotificationView, OperatorLogCursor, OperatorLogLevel, OperatorLogPage,
    OperatorLogQuery, OperatorLogRecord,
};
pub use order::{
    ClientOrderId, ClientOrderIdError, ExecutionQuote, LeverageLimits, OrderAcknowledgement,
    OrderLocator, OrderSide, OrderState, OrderStatus, OrderType, PositionSide, PrepareOrder,
    SubmitOrder, SubmitOrderError, TimeInForce,
};
pub use position_ladder::{MAX_POSITION_LADDER_STEPS, PositionLadder, PositionLadderStep};
pub use reference::{
    FundingRateQuote, HistoricalRatePoint, HistoricalRateSeries, HistoricalRateType,
    InstrumentKind, InstrumentMetadata, InstrumentTradingStatus, KlinePoint, KlineSeries,
    MaintenanceMarginTier, MaintenanceMarginTiers, RateSemantics, ReferenceData, RiskLimitSource,
};
pub use spread_history::{
    SPREAD_HISTORY_BASE_PERIOD_NS, SPREAD_HISTORY_RETENTION_NS, SpreadBboSnapshot, SpreadDirection,
    SpreadHistory, SpreadHistoryBucket, SpreadHistoryKeyPoint, SpreadHistoryLeg,
    SpreadHistoryOrientation, SpreadHistoryOwner, SpreadHistoryPricePoint, SpreadHistoryQuery,
    SpreadHistorySample, SpreadHistorySource, SpreadKeyPointReason,
};
pub use stable_quote::{
    FX_BASE_QUOTE, STABLE_QUOTE_UNIT, STABLE_QUOTES, is_parity_stable_quote, is_stable_quote,
    position_amount_quote_unit,
};
pub use subscription::{MarketType, Subscription};
pub use venue::Venue;

/// Builds the human-readable market key used by reference data and diagnostics.
#[must_use]
pub fn market_pair(venue: Venue, market_type: MarketType, instrument: &str) -> String {
    format!("{}:{}:{instrument}", venue.as_str(), market_type.as_str())
}

/// Parses the full market key, retaining any colons inside the native instrument.
#[must_use]
pub fn parse_market_pair(key: &str) -> Option<(Venue, MarketType, &str)> {
    use serde::{Deserialize, de::value::StrDeserializer};

    let (venue, rest) = key.split_once(':')?;
    let (market, instrument) = rest.split_once(':')?;
    if instrument.trim().is_empty() || instrument.chars().any(char::is_control) {
        return None;
    }
    Some((
        Venue::deserialize(StrDeserializer::<serde::de::value::Error>::new(venue)).ok()?,
        MarketType::deserialize(StrDeserializer::<serde::de::value::Error>::new(market)).ok()?,
        instrument,
    ))
}

/// Builds the allocation-free numeric key carried by realtime market frames.
#[must_use]
pub fn market_pair_id(venue: Venue, market_type: MarketType, instrument: &str) -> PairId {
    PairId::from_parts(venue.as_str(), market_type.as_str(), instrument)
}
pub use account::{
    AccountBalance, AccountCapability, AccountEvent, AccountFact, AccountInstrument,
    AccountInstrumentKey, AccountOrderCause, AccountOrderKey, AccountOrderUpdate, AccountPosition,
    AccountRisk, AccountScope, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, HistoryWindow, LiquidityRole,
    MarginAssetState, MarginMode, PositionKey, PositionMode, TradeFill, account_risks,
    clamp_probability, reciprocal_probability,
};
pub use account_discovery::{AccountDiscovery, AccountWalletProfile};
pub use account_risk::{RiskMetric, RiskMetricKind};
pub use capabilities::{
    CashBuyMultiplier, MarketCapabilities, ProductExecutionPolicy, RateBucket, RateLimitPolicy,
    VenueExecutionPolicy, arbitern_market_capabilities,
    arbitern_market_capabilities_for_instrument, arbitern_market_capabilities_for_kind,
    product_execution_policy, venue_execution_policy,
};
pub use catalog::{MarketStats, PairCatalogEntry, PairGroup, PairMarketKind, PairUnderlying};
pub use coin_name_mapping::CoinNameMapping;
pub use control::{
    Adjustment, AdjustmentCursor, AdjustmentPage, AdjustmentQuery, AdjustmentScope,
    BUILTIN_METRIC_IDS, BUILTIN_THRESHOLD_IDS, DEFAULT_EXECUTION_SLIPPAGE_TICKS,
    FIXED_POSITION_STRATEGY_ID, ForcedHedgingReduction, FormulaDimension, FormulaParameter,
    Hedging, HedgingCursor, HedgingExecutionSettings, HedgingLeg, HedgingNotionalExecutionSettings,
    HedgingPage, HedgingQuery, HedgingRecord, HedgingStatus, HedgingTargetUpdate, HedgingUpdate,
    MANUAL_STRATEGY_ID, MetricDefinition, MetricDimension, PairDefinition, PairDefinitionKind,
    PairDefinitionLeg, PairTargetDirection, PersistedPairTarget, SPREAD_GRID_STRATEGY_ID,
    SPREAD_THRESHOLD_POSITION_STRATEGY_ID, StoredHedging, StrategyDefinition, StrategyListItem,
    StrategyPage, StrategyQuery, StrategySource, ThresholdDefinition, TradingMode, builtin_metrics,
    builtin_strategies, builtin_thresholds, fixed_position_strategy, is_builtin_metric,
    is_builtin_threshold, manual_strategy, preserves_builtin_strategy_structure,
    spread_grid_strategy, spread_threshold_position_strategy,
};
pub use episode::{
    Episode, EpisodeCursor, EpisodeEventCursor, EpisodeEventQuery, EpisodeFill, EpisodeFillPage,
    EpisodeFunding, EpisodeFundingPage, EpisodeLeg, EpisodePage, EpisodeQuery, EpisodeStatus,
};
pub use exchange_event::{ExchangeAlert, ExchangeAlertStage, ExchangeFillEvent};
pub use formula::{
    BooleanFormula, FormulaContext, FormulaEvaluationError, FormulaParseError, FormulaSide,
    FormulaVariable, MAX_FORMULA_PARAMS, NumericFormula, PositionField,
};
