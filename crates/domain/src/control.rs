//! 控制面使用的 Strategy、Metric、Threshold、Hedging、Adjustment 与兼容资源模型。
//!
//! 输入输出是 API、配置和持久化边界共享的可序列化领域值，并包含 `arbitern` 内建资源定义；公式
//! 运行时求值、行情读取、目标执行、控制 API 路由和数据库读写不属于本模块。

use crate::{
    BooleanFormula, FormulaVariable, MAX_FORMULA_PARAMS, MarketType, NumericFormula, Venue,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod arbitern_decimal_option {
    use rust_decimal::Decimal;
    use serde::{Deserialize, Deserializer, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum DecimalWire {
        String(String),
        Signed(i64),
        Unsigned(u64),
        Float(f64),
    }

    impl DecimalWire {
        fn parse<E: serde::de::Error>(self) -> Result<Decimal, E> {
            let value = match self {
                Self::String(value) => value,
                Self::Signed(value) => value.to_string(),
                Self::Unsigned(value) => value.to_string(),
                Self::Float(value) if value.is_finite() => value.to_string(),
                Self::Float(_) => return Err(E::custom("decimal must be finite")),
            };
            if value.trim() != value || value.is_empty() {
                return Err(E::custom("decimal is invalid"));
            }
            value
                .parse::<Decimal>()
                .or_else(|_| Decimal::from_scientific(&value))
                .map_err(|_| E::custom("decimal is invalid"))
        }
    }

    // Serde's `serialize_with` ABI requires `&T`; here `T` is `Option<Decimal>`.
    #[allow(clippy::ref_option)]
    pub fn serialize<S>(value: &Option<Decimal>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(value) => serializer.serialize_some(&value.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Decimal>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<DecimalWire>::deserialize(deserializer)?
            .map(DecimalWire::parse::<D::Error>)
            .transpose()
    }
}

pub const MANUAL_STRATEGY_ID: &str = "none";
pub const SPREAD_GRID_STRATEGY_ID: &str = "spread-grid";
pub const SPREAD_THRESHOLD_POSITION_STRATEGY_ID: &str = "spread-threshold-position";
pub const FIXED_POSITION_STRATEGY_ID: &str = "target-position";
pub const DEFAULT_EXECUTION_SLIPPAGE_TICKS: u32 = 5;

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TradingMode {
    #[default]
    Standard,
    Boost,
    Slow,
}

pub const BUILTIN_METRIC_IDS: [&str; 16] = [
    "open_spread",
    "close_spread",
    "last_spread",
    "mark_spread",
    "index_spread",
    "premium_spread",
    "funding_spread",
    "funding_spread_apr",
    "long_quantity",
    "short_quantity",
    "hedging_notional",
    "net_deviation",
    "long_liq_risk",
    "short_liq_risk",
    "long_book_spread",
    "short_book_spread",
];
pub const BUILTIN_THRESHOLD_IDS: [&str; 8] = [
    "net_deviation_warn",
    "long_liq_warn",
    "short_liq_warn",
    "min_quote_open_interest",
    "min_quote_volume",
    "same_settle_time",
    "same_settle_interval",
    "max_book_spread",
];

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FormulaDimension {
    Bps,
    Percent,
    Usd,
    Decimal,
    Duration,
    Timestamp,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct FormulaParameter {
    pub label: String,
    pub dimension: FormulaDimension,
    #[serde(default, with = "arbitern_decimal_option")]
    pub min: Option<Decimal>,
    #[serde(default, with = "arbitern_decimal_option")]
    pub max: Option<Decimal>,
    #[serde(default, with = "arbitern_decimal_option")]
    pub step: Option<Decimal>,
    #[serde(default, with = "arbitern_decimal_option")]
    pub default: Option<Decimal>,
}

impl FormulaParameter {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        if self.min.zip(self.max).is_some_and(|(min, max)| min > max)
            || self.step.is_some_and(|step| step <= Decimal::ZERO)
        {
            return false;
        }
        self.default.is_none_or(|default| self.accepts(default))
    }

    #[must_use]
    pub fn accepts(&self, value: Decimal) -> bool {
        self.min.is_none_or(|min| value >= min) && self.max.is_none_or(|max| value <= max)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct MetricDimension {
    pub dimension: FormulaDimension,
    #[serde(default, with = "arbitern_decimal_option")]
    pub min: Option<Decimal>,
    #[serde(default, with = "arbitern_decimal_option")]
    pub max: Option<Decimal>,
    #[serde(default, with = "arbitern_decimal_option")]
    pub step: Option<Decimal>,
}

impl MetricDimension {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.min.zip(self.max).is_none_or(|(min, max)| min <= max)
            && self.step.is_none_or(|step| step > Decimal::ZERO)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct StrategyDefinition {
    pub id: String,
    pub name: String,
    pub note: String,
    pub expression: String,
    pub params: Vec<FormulaParameter>,
}

impl StrategyDefinition {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_identity(&self.id)
            && self.params.len() <= MAX_FORMULA_PARAMS
            && self.params.iter().all(FormulaParameter::is_valid)
            && NumericFormula::parse(&self.expression).is_ok_and(|formula| {
                parameter_surface_matches(formula.variables(), self.params.len())
            })
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategySource {
    Any,
    Builtin,
    Custom,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct StrategyQuery {
    pub source: StrategySource,
    pub cursor: Option<String>,
    pub limit: usize,
}

impl StrategyQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.cursor.as_deref().is_none_or(valid_identity)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct StrategyListItem {
    pub strategy: StrategyDefinition,
    pub attached: usize,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct StrategyPage {
    pub items: Vec<StrategyListItem>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct MetricDefinition {
    pub id: String,
    pub name: String,
    pub short: String,
    pub note: String,
    pub expression: String,
    pub dimension: MetricDimension,
}

impl MetricDefinition {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_identity(&self.id)
            && self.dimension.is_valid()
            && NumericFormula::parse(&self.expression).is_ok_and(|formula| {
                formula
                    .variables()
                    .iter()
                    .all(|variable| !matches!(variable, FormulaVariable::Param(_)))
            })
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct ThresholdDefinition {
    pub id: String,
    pub name: String,
    pub note: String,
    pub expression: String,
    #[serde(default)]
    pub param: Option<FormulaParameter>,
    #[serde(default, with = "arbitern_decimal_option")]
    pub notify: Option<Decimal>,
}

impl ThresholdDefinition {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let param_count = usize::from(self.param.is_some());
        valid_identity(&self.id)
            && self.param.as_ref().is_none_or(FormulaParameter::is_valid)
            && self.notify.is_none_or(|notify| {
                self.param
                    .as_ref()
                    .is_some_and(|param| param.accepts(notify))
            })
            && BooleanFormula::parse(&self.expression)
                .is_ok_and(|formula| parameter_surface_matches(formula.variables(), param_count))
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Hash, Deserialize, Serialize)]
pub struct HedgingLeg {
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
    pub account_id: String,
}

impl HedgingLeg {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_native_identity(&self.instrument) && valid_identity(&self.account_id)
    }

    #[must_use]
    pub fn storage_key(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.venue.as_str(),
            self.market_type.as_str(),
            self.instrument,
            self.account_id
        )
    }
}

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HedgingStatus {
    Disabled,
    ReduceOnly,
    Running,
}

impl HedgingStatus {
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::ReduceOnly | Self::Running)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::ReduceOnly => "reduce-only",
            Self::Running => "running",
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct Hedging {
    pub id: String,
    pub long: HedgingLeg,
    pub short: HedgingLeg,
    #[serde(with = "rust_decimal::serde::str")]
    pub scale: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
    pub status: HedgingStatus,
    pub strategy: String,
    #[serde(with = "decimal_option_vec")]
    pub params: Vec<Option<Decimal>>,
    /// Optional per-side signal thresholds and position budgets for built-in position cycles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_ladder: Option<crate::PositionLadder>,
    pub created_at_ns: i64,
}

impl Hedging {
    /// Explicit card liquidation, owned by the background reducer rather than signal workers.
    #[must_use]
    pub fn is_manual_close(&self) -> bool {
        self.status == HedgingStatus::ReduceOnly && self.quantity.is_zero()
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_identity(&self.id)
            && self.long.is_valid()
            && self.short.is_valid()
            && !(self.long.venue == self.short.venue
                && self.long.market_type == self.short.market_type
                && self.long.instrument == self.short.instrument
                && self.long.account_id == self.short.account_id)
            && self.scale > Decimal::ZERO
            && self.quantity >= Decimal::ZERO
            && valid_identity(&self.strategy)
            && self.params.len() <= MAX_FORMULA_PARAMS
            && valid_position_ladder(self.position_ladder.as_ref(), &self.strategy, &self.params)
            && self.created_at_ns >= 0
    }

    #[must_use]
    pub fn target_quantities(&self) -> (Decimal, Decimal) {
        (self.quantity, self.quantity * self.scale)
    }
}

/// Internal durable state used by the strategist. `display_name` is an operator label added by
/// this project; `arbitern` does not expose it, `keyword`, or written `notional` in its Hedging DTO.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct StoredHedging {
    #[serde(flatten)]
    pub hedging: Hedging,
    /// Mutable operator-facing label. Runtime, Episode, Adjustment, and ledger references keep
    /// using the immutable `hedging.id` when this label changes.
    pub display_name: String,
    pub keyword: String,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub written_notional: Option<Decimal>,
}

impl StoredHedging {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.hedging.is_valid()
            && valid_identity(&self.display_name)
            && !self.keyword.is_empty()
            && !self.keyword.contains(char::is_whitespace)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct HedgingRecord {
    pub state: StoredHedging,
    pub execution: HedgingExecutionSettings,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct HedgingCursor {
    pub created_at_ns: i64,
    pub id: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct HedgingQuery {
    pub search: String,
    pub strategy: Option<String>,
    pub statuses: Vec<HedgingStatus>,
    pub cursor: Option<HedgingCursor>,
    pub limit: usize,
}

impl HedgingQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.strategy.as_deref().is_none_or(valid_identity)
            && self
                .statuses
                .iter()
                .enumerate()
                .all(|(index, status)| !self.statuses[..index].contains(status))
            && self
                .cursor
                .as_ref()
                .is_none_or(|cursor| cursor.created_at_ns >= 0 && valid_identity(&cursor.id))
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct HedgingPage {
    pub items: Vec<HedgingRecord>,
    pub cursor: Option<HedgingCursor>,
}

impl HedgingRecord {
    /// Consume Astro's one-shot adjustment only strictly after its timestamp. Zero fields are noops.
    pub fn apply_astro_adjustment(&mut self, now_ms: i64) -> bool {
        let Some(adjustment) = self.execution.card_options.adjustment.as_mut() else {
            return false;
        };
        if adjustment.done || now_ms <= adjustment.at_ms {
            return false;
        }
        for (index, value) in [(1, adjustment.entry), (2, adjustment.exit)] {
            if let Some(value) = value.filter(|value| !value.is_zero())
                && let Some(parameter) = self.state.hedging.params.get_mut(index)
            {
                *parameter = Some(value);
            }
        }
        if let Some(value) = adjustment
            .min_order_notional
            .filter(|value| !value.is_zero())
        {
            self.execution.min_order_notional = value;
        }
        if let Some(value) = adjustment
            .max_order_notional
            .filter(|value| !value.is_zero())
        {
            self.execution.max_order_notional = value;
        }
        adjustment.done = true;
        true
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.state.is_valid()
            && self
                .execution
                .is_valid_for_strategy(&self.state.hedging.strategy)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct HedgingUpdate {
    pub id: String,
    pub display_name: String,
    pub long: HedgingLeg,
    pub short: HedgingLeg,
    #[serde(with = "rust_decimal::serde::str")]
    pub scale: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
    pub status: HedgingStatus,
    pub strategy: String,
    #[serde(with = "decimal_option_vec")]
    pub params: Vec<Option<Decimal>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_ladder: Option<crate::PositionLadder>,
    pub execution: HedgingExecutionSettings,
}

impl HedgingUpdate {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_identity(&self.id)
            && valid_identity(&self.display_name)
            && self.long.is_valid()
            && self.short.is_valid()
            && self.long != self.short
            && self.scale > Decimal::ZERO
            && self.quantity >= Decimal::ZERO
            && valid_identity(&self.strategy)
            && self.params.len() <= MAX_FORMULA_PARAMS
            && valid_position_ladder(self.position_ladder.as_ref(), &self.strategy, &self.params)
            && self.execution.is_valid_for_strategy(&self.strategy)
    }
}

fn valid_position_ladder(
    ladder: Option<&crate::PositionLadder>,
    strategy: &str,
    params: &[Option<Decimal>],
) -> bool {
    ladder.is_none_or(|ladder| {
        crate::is_position_cycle_strategy(strategy)
            && params
                .first()
                .copied()
                .flatten()
                .is_some_and(|maximum| ladder.is_valid(crate::is_ratio_strategy(strategy), maximum))
    })
}

/// Two-leg quote-currency budgets used by the amount-driven spread cycle.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
pub struct HedgingNotionalExecutionSettings {
    /// Maximum quote amount allowed for the accumulated pair position, across both legs.
    #[serde(with = "rust_decimal::serde::str")]
    pub max_position_notional: Decimal,
}

impl HedgingNotionalExecutionSettings {
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.max_position_notional > Decimal::ZERO
    }
}

/// Per-Hedging execution limits consumed by the position convergence planner.
// 每个布尔都是独立持久化的卡片开关（禁开、禁清、满仓禁开、单回合），不是一个状态机的拆分。
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
pub struct HedgingExecutionSettings {
    #[serde(default)]
    pub card_options: crate::AstroCardOptions,
    /// Prevent opening new exposure while keeping close/recovery behavior available.
    #[serde(default)]
    pub disable_open: bool,
    /// Prevent closing exposure from strategy signals.
    #[serde(default)]
    pub disable_close: bool,
    /// Optional stop-loss threshold in the strategy's native ratio/spread units.
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub stop_loss: Option<Decimal>,
    /// Disable opening only after the configured position is fully reached.
    #[serde(default)]
    pub full_to_disable_open: bool,
    /// 单回合：一次建仓并全部平仓（Episode 持平确认进入结算）后自动停用卡片。默认关闭；
    /// 已废弃的 `single_round` 旧字段不读取，避免旧数据意外恢复成单回合。
    #[serde(default)]
    pub stop_after_round: bool,
    /// First leg preference for SF/SS strategies (Long is A, Short is B).
    #[serde(default)]
    pub ab_first: Option<crate::EpisodeLeg>,
    /// Execution behavior selected for this Hedging; legacy execution JSON defaults to standard.
    #[serde(default)]
    pub mode: TradingMode,
    /// Amount-driven settings for the spread cycle. Persisted records without these settings are
    /// retained as non-executable until the operator supplies the pair position budget.
    #[serde(default)]
    pub notional: Option<HedgingNotionalExecutionSettings>,
    /// Minimum per-leg quote-currency reference amount used to derive strategy quantity blocks.
    #[serde(
        default = "default_min_order_notional",
        with = "rust_decimal::serde::str"
    )]
    pub min_order_notional: Decimal,
    /// Maximum per-leg reference block; FR cost correction or an explicit close tail may exceed it.
    #[serde(
        default = "default_max_order_notional",
        with = "rust_decimal::serde::str"
    )]
    pub max_order_notional: Decimal,
    /// Explicit per-leg leverage; omitted legacy values use Astro's 1x default.
    #[serde(default = "default_leverage", with = "rust_decimal::serde::str_option")]
    pub long_leverage: Option<Decimal>,
    #[serde(default = "default_leverage", with = "rust_decimal::serde::str_option")]
    pub short_leverage: Option<Decimal>,
    /// Maintenance-margin percentage at which opening is forbidden; zero disables it.
    #[serde(default = "default_zero_decimal", with = "rust_decimal::serde::str")]
    pub mmr_forbid_open: Decimal,
    /// Maintenance-margin percentage at which forced reduction is allowed; zero disables it.
    #[serde(default = "default_zero_decimal", with = "rust_decimal::serde::str")]
    pub mmr_force_reduce: Decimal,
    /// Liquidation-risk percentage at which opening is forbidden; zero disables it.
    #[serde(default = "default_zero_decimal", with = "rust_decimal::serde::str")]
    pub liq_forbid_open: Decimal,
    /// Liquidation-risk percentage at which forced reduction is allowed; zero disables it.
    #[serde(default = "default_zero_decimal", with = "rust_decimal::serde::str")]
    pub liq_force_reduce: Decimal,
    pub long_slippage_ticks: u32,
    pub short_slippage_ticks: u32,
}

impl HedgingExecutionSettings {
    #[must_use]
    pub fn is_valid_for_strategy(&self, strategy: &str) -> bool {
        self.is_valid()
            && self.stop_loss.is_none_or(|value| {
                if crate::is_ratio_strategy(strategy) {
                    value > Decimal::ZERO
                } else {
                    (-Decimal::from(1000)..=Decimal::from(1000)).contains(&value)
                }
            })
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.card_options.is_valid()
            && self.min_order_notional > Decimal::ZERO
            && self.min_order_notional <= self.max_order_notional
            && self
                .notional
                .is_none_or(HedgingNotionalExecutionSettings::is_valid)
            && [
                self.mmr_forbid_open,
                self.mmr_force_reduce,
                self.liq_forbid_open,
                self.liq_force_reduce,
            ]
            .into_iter()
            .all(|value| (Decimal::ZERO..=Decimal::from(100_u32)).contains(&value))
            && self.long_leverage.is_none_or(crate::order::valid_leverage)
            && self.short_leverage.is_none_or(crate::order::valid_leverage)
    }
}

#[allow(clippy::unnecessary_wraps)] // Serde default must match the nullable leverage field.
fn default_leverage() -> Option<Decimal> {
    Some(Decimal::ONE)
}

fn default_zero_decimal() -> Decimal {
    Decimal::ZERO
}

fn default_min_order_notional() -> Decimal {
    Decimal::from(12_u32)
}

fn default_max_order_notional() -> Decimal {
    Decimal::from(100_u32)
}

impl Default for HedgingExecutionSettings {
    fn default() -> Self {
        Self {
            card_options: crate::AstroCardOptions::default(),
            disable_open: false,
            disable_close: false,
            stop_loss: None,
            full_to_disable_open: false,
            stop_after_round: false,
            ab_first: None,
            mode: TradingMode::Standard,
            notional: None,
            min_order_notional: default_min_order_notional(),
            max_order_notional: default_max_order_notional(),
            long_leverage: default_leverage(),
            short_leverage: default_leverage(),
            mmr_forbid_open: Decimal::ZERO,
            mmr_force_reduce: Decimal::ZERO,
            liq_forbid_open: Decimal::ZERO,
            liq_force_reduce: Decimal::ZERO,
            long_slippage_ticks: DEFAULT_EXECUTION_SLIPPAGE_TICKS,
            short_slippage_ticks: DEFAULT_EXECUTION_SLIPPAGE_TICKS,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct Adjustment {
    pub id: String,
    pub hedging: String,
    #[serde(default)]
    pub strategy: Option<String>,
    pub expression: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub notional: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
    pub timestamp_ns: i64,
}

impl Adjustment {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_identity(&self.id)
            && valid_identity(&self.hedging)
            && self.strategy.as_ref().is_none_or(|id| valid_identity(id))
            && !self.expression.trim().is_empty()
            && self.notional >= Decimal::ZERO
            && self.quantity >= Decimal::ZERO
            && self.timestamp_ns >= 0
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AdjustmentCursor {
    pub timestamp_ns: i64,
    pub id: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "id")]
pub enum AdjustmentScope {
    Hedging(String),
    Episode(String),
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AdjustmentQuery {
    pub scope: AdjustmentScope,
    pub cursor: Option<AdjustmentCursor>,
    pub limit: usize,
}

impl AdjustmentQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let scope_id = match &self.scope {
            AdjustmentScope::Hedging(id) | AdjustmentScope::Episode(id) => id,
        };
        valid_identity(scope_id)
            && self
                .cursor
                .as_ref()
                .is_none_or(|cursor| cursor.timestamp_ns >= 0 && valid_identity(&cursor.id))
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AdjustmentPage {
    pub items: Vec<Adjustment>,
    pub cursor: Option<AdjustmentCursor>,
}

/// Atomic strategist write: update one still-running Hedging and append the matching audit row.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct HedgingTargetUpdate {
    pub hedging: String,
    pub expected_strategy: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub written_notional: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
    pub adjustment: Adjustment,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct ForcedHedgingReduction {
    pub event_id: String,
    pub hedging: String,
    /// 进程内策略在该成交被消费时的目标；成交投影以它为基准，不能依赖旧数据库目标。
    #[serde(default, with = "rust_decimal::serde::str")]
    pub target_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
    pub timestamp_ns: i64,
}

impl ForcedHedgingReduction {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_identity(&self.event_id)
            && valid_identity(&self.hedging)
            && self.target_quantity >= Decimal::ZERO
            && self.quantity > Decimal::ZERO
            && self.timestamp_ns >= 0
    }
}

impl HedgingTargetUpdate {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_identity(&self.hedging)
            && valid_identity(&self.expected_strategy)
            && self.written_notional >= Decimal::ZERO
            && self.quantity >= Decimal::ZERO
            && self.adjustment.is_valid()
            && self.adjustment.hedging == self.hedging
            && self.adjustment.quantity == self.quantity
            && self.adjustment.notional == self.written_notional
    }
}

#[must_use]
pub fn builtin_strategies() -> Vec<StrategyDefinition> {
    vec![
        manual_strategy(),
        spread_grid_strategy(),
        spread_threshold_position_strategy(),
        fixed_position_strategy(),
        crate::futures_ratio_strategy(),
        crate::spot_ratio_strategy(),
    ]
}

/// Built-in strategy formulas are executable product contracts. Their names, notes, expressions
/// and parameter shape stay fixed; operators may only tune each parameter's numeric bounds and
/// default value, matching the arbitern resource editor.
#[must_use]
pub fn preserves_builtin_strategy_structure(strategy: &StrategyDefinition) -> bool {
    let Some(builtin) = builtin_strategies()
        .into_iter()
        .find(|builtin| builtin.id == strategy.id)
    else {
        return true;
    };
    strategy.name == builtin.name
        && strategy.note == builtin.note
        && strategy.expression == builtin.expression
        && strategy.params.len() == builtin.params.len()
        && strategy
            .params
            .iter()
            .zip(&builtin.params)
            .all(|(parameter, expected)| {
                parameter.label == expected.label && parameter.dimension == expected.dimension
            })
}

/// Internal strategy used by the five-field create flow. Its target quantity is stored directly on
/// the Hedging, so the runtime deliberately skips formula-based notional recalculation for this ID.
#[must_use]
pub fn fixed_position_strategy() -> StrategyDefinition {
    StrategyDefinition {
        id: FIXED_POSITION_STRATEGY_ID.into(),
        name: "固定目标仓位".into(),
        note: "目标仓位直接保存在策略实例中，不随价格换算。".into(),
        expression: "0".into(),
        params: Vec::new(),
    }
}

#[must_use]
pub fn manual_strategy() -> StrategyDefinition {
    StrategyDefinition {
        id: MANUAL_STRATEGY_ID.into(),
        name: "手动调仓".into(),
        note: "#0 即目标仓位价值（两腿合计的 quote 金额）：输入即输出。".into(),
        expression: "#0".into(),
        params: vec![FormulaParameter {
            label: "目标仓位".into(),
            dimension: FormulaDimension::Usd,
            min: Some(Decimal::ZERO),
            max: None,
            step: Some(Decimal::from(20_u32)),
            default: Some(Decimal::ZERO),
        }],
    }
}

#[must_use]
pub fn spread_grid_strategy() -> StrategyDefinition {
    let open_spread = "2 * (short.bid_price - long.ask_price) / (long.ask_price + short.bid_price)";
    let close_spread =
        "2 * (short.ask_price - long.bid_price) / (long.bid_price + short.ask_price)";
    let open_target =
        format!("min(max(snap((((({open_spread}) - #0) / #2 + 1) * #1) - #1 / 2, #1), 0), #3)");
    let close_target =
        format!("min(max(snap((((({close_spread}) - #0) / #2 + 2) * #1) - #1 / 2, #1), 0), #3)");
    StrategyDefinition {
        id: SPREAD_GRID_STRATEGY_ID.into(),
        name: "价差网格".into(),
        note: "开仓价差上穿网格增仓，平仓价差退回下一条线减仓；滞回固定一格。".into(),
        expression: format!(
            "min(max(long.notional - short.notional, {open_target}), {close_target})"
        ),
        params: vec![
            FormulaParameter {
                label: "起始价差".into(),
                dimension: FormulaDimension::Percent,
                min: None,
                max: None,
                step: Some(Decimal::new(1, 3)),
                default: Some(Decimal::new(1, 2)),
            },
            FormulaParameter {
                label: "每格名义".into(),
                dimension: FormulaDimension::Usd,
                min: Some(Decimal::ZERO),
                max: None,
                step: Some(Decimal::from(10_u32)),
                default: Some(Decimal::from(20_u32)),
            },
            FormulaParameter {
                label: "价差步长".into(),
                dimension: FormulaDimension::Percent,
                min: Some(Decimal::new(1, 4)),
                max: None,
                step: Some(Decimal::new(1, 3)),
                default: Some(Decimal::new(5, 3)),
            },
            FormulaParameter {
                label: "最大名义".into(),
                dimension: FormulaDimension::Usd,
                min: Some(Decimal::ZERO),
                max: None,
                step: Some(Decimal::from(50_u32)),
                default: Some(Decimal::from(100_u32)),
            },
        ],
    }
}

/// Current-signal batch strategy with independent entry and exit thresholds.
///
/// `#0` is the configured two-leg quote amount; `#1` and `#2` are signed entry and exit spreads.
/// This formula displays current opening allowance only. Production sizes a batch from BBO
/// and evaluates explicit close signals separately; no historical phase latches a target.
#[must_use]
pub fn spread_threshold_position_strategy() -> StrategyDefinition {
    let open_spread_bps =
        "10000 * 2 * (short.bid_price - long.ask_price) / (long.ask_price + short.bid_price)";
    let close_spread_bps =
        "10000 * 2 * (short.ask_price - long.bid_price) / (long.bid_price + short.ask_price)";
    let target_notional = "#0";
    StrategyDefinition {
        id: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
        name: "价差阈值循环仓位".into(),
        note: "A 多/B 空；价差统一使用 bps，每次当前开平条件成立只执行一批，信号消失后停止新批次。"
            .into(),
        expression: format!(
            "({open_spread_bps}) > #1 && ({close_spread_bps}) >= #2 ? {target_notional} : 0"
        ),
        params: vec![
            FormulaParameter {
                label: "最大仓位金额（两腿合计）".into(),
                dimension: FormulaDimension::Usd,
                min: Some(Decimal::ZERO),
                max: None,
                step: None,
                default: Some(Decimal::ZERO),
            },
            FormulaParameter {
                label: "开仓价差（bps）".into(),
                dimension: FormulaDimension::Bps,
                min: None,
                max: None,
                step: Some(Decimal::ONE),
                default: Some(Decimal::ONE_HUNDRED),
            },
            FormulaParameter {
                label: "平仓价差（bps）".into(),
                dimension: FormulaDimension::Bps,
                min: None,
                max: None,
                step: Some(Decimal::ONE),
                default: Some(Decimal::from(80_u32)),
            },
        ],
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn builtin_metrics() -> Vec<MetricDefinition> {
    let percent = || MetricDimension {
        dimension: FormulaDimension::Percent,
        min: None,
        max: None,
        step: None,
    };
    let non_negative_percent = || MetricDimension {
        dimension: FormulaDimension::Percent,
        min: Some(Decimal::ZERO),
        max: None,
        step: None,
    };
    let risk = || MetricDimension {
        dimension: FormulaDimension::Percent,
        min: Some(Decimal::ZERO),
        max: Some(Decimal::ONE),
        step: None,
    };
    vec![
        metric(
            "open_spread",
            "开仓价差",
            "开仓",
            "多腿吃卖一、空腿吃买一的均值归一价差。",
            "2 * (short.bid_price - long.ask_price) / (long.ask_price + short.bid_price)",
            percent(),
        ),
        metric(
            "close_spread",
            "平仓价差",
            "平仓",
            "多腿吃买一、空腿吃卖一的均值归一价差。",
            "2 * (short.ask_price - long.bid_price) / (long.bid_price + short.ask_price)",
            percent(),
        ),
        metric(
            "last_spread",
            "最新价差",
            "最新",
            "两腿最新成交价的均值归一价差。",
            "2 * (short.last_price - long.last_price) / (long.last_price + short.last_price)",
            percent(),
        ),
        metric(
            "mark_spread",
            "标记价差",
            "标记",
            "优先使用标记价、缺失时回落最新价的均值归一价差。",
            "2 * ((short.mark_price ?? short.last_price) - (long.mark_price ?? long.last_price)) / ((long.mark_price ?? long.last_price) + (short.mark_price ?? short.last_price))",
            percent(),
        ),
        metric(
            "index_spread",
            "指数价差",
            "指数",
            "优先使用指数价、缺失时回落最新价的均值归一价差。",
            "2 * ((short.index_price ?? short.last_price) - (long.index_price ?? long.last_price)) / ((long.index_price ?? long.last_price) + (short.index_price ?? short.last_price))",
            percent(),
        ),
        metric(
            "premium_spread",
            "溢价差",
            "溢价",
            "空腿溢价指数减多腿溢价指数；无此概念的腿按 0 计。",
            "(short.premium_index ?? 0) - (long.premium_index ?? 0)",
            percent(),
        ),
        metric(
            "funding_spread",
            "资金费差",
            "费差",
            "空腿下一资金费率减多腿下一资金费率。",
            "(short.funding_rate_next ?? 0) - (long.funding_rate_next ?? 0)",
            percent(),
        ),
        metric(
            "funding_spread_apr",
            "资金年费",
            "年费",
            "两腿分别按自身结算周期年化后的净资金费率。",
            "(short.funding_rate_next * (31536000000 / short.settle_interval) ?? 0) - (long.funding_rate_next * (31536000000 / long.settle_interval) ?? 0)",
            percent(),
        ),
        metric(
            "long_quantity",
            "多腿数量",
            "多仓",
            "多腿当前持仓数量。",
            "long.quantity",
            MetricDimension {
                dimension: FormulaDimension::Decimal,
                min: None,
                max: None,
                step: None,
            },
        ),
        metric(
            "short_quantity",
            "空腿数量",
            "空仓",
            "按 scale 折算到多腿单位后的空腿当前持仓数量。",
            "short.quantity",
            MetricDimension {
                dimension: FormulaDimension::Decimal,
                min: None,
                max: None,
                step: None,
            },
        ),
        metric(
            "hedging_notional",
            "仓位价值",
            "仓位",
            "多腿名义减空腿名义所得的两腿合计 quote 金额。",
            "long.notional - short.notional",
            MetricDimension {
                dimension: FormulaDimension::Usd,
                min: Some(Decimal::ZERO),
                max: None,
                step: None,
            },
        ),
        metric(
            "net_deviation",
            "中性偏离",
            "偏离",
            "净持仓相对两腿绝对规模的均值归一偏离。",
            "2 * (long.quantity + short.quantity) / (abs(long.quantity) + abs(short.quantity))",
            percent(),
        ),
        metric(
            "long_liq_risk",
            "多腿爆仓接近度",
            "多爆",
            "多腿标记价到爆仓价的归一化接近度。",
            "long.liq_risk",
            risk(),
        ),
        metric(
            "short_liq_risk",
            "空腿爆仓接近度",
            "空爆",
            "空腿标记价到爆仓价的归一化接近度。",
            "short.liq_risk",
            risk(),
        ),
        metric(
            "long_book_spread",
            "多腿点差",
            "多点",
            "多腿卖一与买一之差按中价归一。",
            "2 * (long.ask_price - long.bid_price) / (long.bid_price + long.ask_price)",
            non_negative_percent(),
        ),
        metric(
            "short_book_spread",
            "空腿点差",
            "空点",
            "空腿卖一与买一之差按中价归一。",
            "2 * (short.ask_price - short.bid_price) / (short.bid_price + short.ask_price)",
            non_negative_percent(),
        ),
    ]
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn builtin_thresholds() -> Vec<ThresholdDefinition> {
    let percent_param = |label: &str, max: Option<Decimal>, default: Decimal| FormulaParameter {
        label: label.into(),
        dimension: FormulaDimension::Percent,
        min: Some(Decimal::ZERO),
        max,
        step: Some(Decimal::new(1, 4)),
        default: Some(default),
    };
    let liquidity_param = |label: &str, default: Decimal| FormulaParameter {
        label: label.into(),
        dimension: FormulaDimension::Usd,
        min: Some(Decimal::ZERO),
        max: Some(Decimal::from(1_000_000_000_000_u64)),
        step: Some(Decimal::from(10_000_u32)),
        default: Some(default),
    };
    vec![
        threshold(
            "net_deviation_warn",
            "中性偏离告警",
            "中性偏离绝对值达到 #0 即告警。",
            "abs(2 * (long.quantity + short.quantity) / (abs(long.quantity) + abs(short.quantity))) >= #0",
            Some(percent_param(
                "偏离阈值",
                Some(Decimal::from(2_u32)),
                Decimal::new(1, 3),
            )),
            Some(Decimal::new(1, 3)),
        ),
        threshold(
            "long_liq_warn",
            "多腿爆仓告警",
            "多腿爆仓接近度达到 #0 即告警。",
            "long.liq_risk >= #0",
            Some(FormulaParameter {
                step: Some(Decimal::new(1, 2)),
                ..percent_param("爆仓率阈值", Some(Decimal::ONE), Decimal::new(9, 1))
            }),
            Some(Decimal::new(9, 1)),
        ),
        threshold(
            "short_liq_warn",
            "空腿爆仓告警",
            "空腿爆仓接近度达到 #0 即告警。",
            "short.liq_risk >= #0",
            Some(FormulaParameter {
                step: Some(Decimal::new(1, 2)),
                ..percent_param("爆仓率阈值", Some(Decimal::ONE), Decimal::new(9, 1))
            }),
            Some(Decimal::new(9, 1)),
        ),
        threshold(
            "min_quote_open_interest",
            "持仓额门槛",
            "两腿未平仓额都不低于 #0 才保留机会；无此概念的腿按 0 计。",
            "(long.quote_open_interest ?? 0) >= #0 && (short.quote_open_interest ?? 0) >= #0",
            Some(liquidity_param("最低持仓额", Decimal::ZERO)),
            None,
        ),
        threshold(
            "min_quote_volume",
            "成交额门槛",
            "两腿 24h 成交额都不低于 #0 才保留机会；无此概念的腿按 0 计。",
            "(long.quote_volume ?? 0) >= #0 && (short.quote_volume ?? 0) >= #0",
            Some(liquidity_param("最低成交额", Decimal::from(1_000_000_u32))),
            None,
        ),
        threshold(
            "same_settle_time",
            "结算时刻一致",
            "两腿下次结算时刻不冲突才保留机会；任一腿无结算安排即放行。",
            "long.settle_time_next == null || short.settle_time_next == null || long.settle_time_next == short.settle_time_next",
            None,
            None,
        ),
        threshold(
            "same_settle_interval",
            "结算周期一致",
            "两腿结算周期不冲突才保留机会；任一腿无结算安排即放行。",
            "long.settle_interval == null || short.settle_interval == null || long.settle_interval == short.settle_interval",
            None,
            None,
        ),
        threshold(
            "max_book_spread",
            "点差门槛",
            "两腿盘口点差都不高于 #0 才保留机会。",
            "2 * (long.ask_price - long.bid_price) / (long.bid_price + long.ask_price) <= #0 && 2 * (short.ask_price - short.bid_price) / (short.bid_price + short.ask_price) <= #0",
            Some(percent_param(
                "最大点差",
                Some(Decimal::from(2_u32)),
                Decimal::new(5, 3),
            )),
            None,
        ),
    ]
}

#[must_use]
pub fn is_builtin_metric(id: &str) -> bool {
    BUILTIN_METRIC_IDS.contains(&id)
}

#[must_use]
pub fn is_builtin_threshold(id: &str) -> bool {
    BUILTIN_THRESHOLD_IDS.contains(&id)
}

fn metric(
    id: &str,
    name: &str,
    short: &str,
    note: &str,
    expression: &str,
    dimension: MetricDimension,
) -> MetricDefinition {
    MetricDefinition {
        id: id.into(),
        name: name.into(),
        short: short.into(),
        note: note.into(),
        expression: expression.into(),
        dimension,
    }
}

fn threshold(
    id: &str,
    name: &str,
    note: &str,
    expression: &str,
    param: Option<FormulaParameter>,
    notify: Option<Decimal>,
) -> ThresholdDefinition {
    ThresholdDefinition {
        id: id.into(),
        name: name.into(),
        note: note.into(),
        expression: expression.into(),
        param,
        notify,
    }
}

fn parameter_surface_matches(variables: Vec<FormulaVariable>, declared: usize) -> bool {
    let referenced = variables
        .into_iter()
        .filter_map(|variable| match variable {
            FormulaVariable::Param(index) => Some(index),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    referenced == (0..declared).collect()
}

fn valid_identity(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= 128
        && !value.chars().any(char::is_control)
}

fn valid_native_identity(value: &str) -> bool {
    valid_identity(value) && !value.chars().any(char::is_whitespace)
}

mod decimal_option_vec {
    use rust_decimal::Decimal;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::str::FromStr;

    pub fn serialize<S>(values: &[Option<Decimal>], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        values
            .iter()
            .map(|value| value.map(|value| value.to_string()))
            .collect::<Vec<_>>()
            .serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<Option<Decimal>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Vec::<Option<String>>::deserialize(deserializer)?
            .into_iter()
            .map(|value| {
                value
                    .map(|value| Decimal::from_str(&value).map_err(serde::de::Error::custom))
                    .transpose()
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairDefinitionKind {
    Opportunity,
    Strategy,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairTargetDirection {
    LongFirstShortSecond,
    ShortFirstLongSecond,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct PersistedPairTarget {
    pub definition_id: String,
    pub revision: u64,
    pub direction: Option<PairTargetDirection>,
    #[serde(with = "rust_decimal::serde::str")]
    pub first_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub second_quantity: Decimal,
    pub updated_at_ns: i64,
}

impl PersistedPairTarget {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.definition_id.trim().is_empty()
            && self.definition_id.trim() == self.definition_id
            && self.updated_at_ns >= 0
            && match self.direction {
                Some(
                    PairTargetDirection::LongFirstShortSecond
                    | PairTargetDirection::ShortFirstLongSecond,
                ) => self.first_quantity > Decimal::ZERO && self.second_quantity > Decimal::ZERO,
                None => self.first_quantity.is_zero() && self.second_quantity.is_zero(),
            }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct PairDefinitionLeg {
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
    pub slippage_ticks: Option<u32>,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct PairDefinition {
    pub id: String,
    pub kind: PairDefinitionKind,
    pub first: PairDefinitionLeg,
    pub second: PairDefinitionLeg,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub target_position: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub entry_threshold_bps: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub exit_threshold_bps: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub key_spread_threshold_bps: Option<Decimal>,
    /// 只看行情的不同标的组合加入自选时的两腿比值，作为比值显示的回归基准；只用于展示，不参与交易。
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub regression_ratio: Option<Decimal>,
    pub created_at_ns: i64,
}

impl PairDefinition {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        if self.id.trim().is_empty()
            || self.id.trim() != self.id
            || self.id.chars().count() > 64
            || self.created_at_ns < 0
            || !leg_is_valid(&self.first)
            || !leg_is_valid(&self.second)
            || same_leg(&self.first, &self.second)
        {
            return false;
        }
        match self.kind {
            PairDefinitionKind::Opportunity => {
                self.target_position.is_none()
                    && self.entry_threshold_bps.is_none()
                    && self.exit_threshold_bps.is_none()
                    && self
                        .key_spread_threshold_bps
                        .is_none_or(|threshold| threshold >= Decimal::ZERO)
                    && self
                        .regression_ratio
                        .is_none_or(|ratio| ratio > Decimal::ZERO)
                    && self.first.slippage_ticks.is_none()
                    && self.second.slippage_ticks.is_none()
            }
            PairDefinitionKind::Strategy => {
                self.target_position
                    .is_some_and(|target| !target.is_sign_negative())
                    && self.entry_threshold_bps.is_some()
                    && self.exit_threshold_bps.is_some()
                    && self.entry_threshold_bps > self.exit_threshold_bps
                    && self.key_spread_threshold_bps.is_none()
                    && self.regression_ratio.is_none()
                    && self.first.slippage_ticks.is_some()
                    && self.second.slippage_ticks.is_some()
            }
        }
    }
}

fn leg_is_valid(leg: &PairDefinitionLeg) -> bool {
    !leg.instrument.trim().is_empty() && leg.instrument.trim() == leg.instrument
}

fn same_leg(first: &PairDefinitionLeg, second: &PairDefinitionLeg) -> bool {
    first.venue == second.venue
        && first.market_type == second.market_type
        && first.instrument == second.instrument
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FormulaContext, FormulaSide, FormulaVariable, PositionField, TickType};

    fn leg(venue: Venue, instrument: &str) -> PairDefinitionLeg {
        PairDefinitionLeg {
            venue,
            market_type: MarketType::Swap,
            instrument: instrument.into(),
            slippage_ticks: Some(5),
        }
    }

    #[test]
    fn validates_strategy_threshold_hysteresis() {
        let mut definition = PairDefinition {
            id: "btc-basis".into(),
            kind: PairDefinitionKind::Strategy,
            first: leg(Venue::Okx, "BTC-USDT-SWAP"),
            second: leg(Venue::Binance, "BTCUSDT"),
            target_position: Some(Decimal::ONE),
            entry_threshold_bps: Some(Decimal::new(10, 0)),
            exit_threshold_bps: Some(Decimal::ZERO),
            key_spread_threshold_bps: None,
            regression_ratio: None,
            created_at_ns: 1,
        };
        assert!(definition.is_valid());
        definition.exit_threshold_bps = definition.entry_threshold_bps;
        assert!(!definition.is_valid());
    }

    #[test]
    fn arbitern_resource_decimal_fields_accept_numbers_and_numeric_strings() {
        let parameter: FormulaParameter = serde_json::from_value(serde_json::json!({
            "label": "目标",
            "dimension": "decimal",
            "min": 0,
            "max": "10.5",
            "step": 0.25,
            "default": "1e0"
        }))
        .unwrap();
        assert_eq!(parameter.min, Some(Decimal::ZERO));
        assert_eq!(parameter.max, Some(Decimal::new(105, 1)));
        assert_eq!(parameter.step, Some(Decimal::new(25, 2)));
        assert_eq!(parameter.default, Some(Decimal::ONE));
        assert!(parameter.is_valid());

        let dimension: MetricDimension = serde_json::from_value(serde_json::json!({
            "dimension": "percent",
            "min": -1,
            "max": 1,
            "step": "0.01"
        }))
        .unwrap();
        assert_eq!(dimension.step, Some(Decimal::new(1, 2)));
        assert!(dimension.is_valid());

        let invalid: MetricDimension = serde_json::from_value(serde_json::json!({
            "dimension": "percent",
            "step": 0
        }))
        .unwrap();
        assert!(!invalid.is_valid());
    }

    #[test]
    fn opportunity_rejects_execution_configuration() {
        let definition = PairDefinition {
            id: "monitor-1".into(),
            kind: PairDefinitionKind::Opportunity,
            first: PairDefinitionLeg {
                slippage_ticks: None,
                ..leg(Venue::Okx, "BTC-USDT-SWAP")
            },
            second: PairDefinitionLeg {
                slippage_ticks: None,
                ..leg(Venue::Binance, "BTCUSDT")
            },
            target_position: Some(Decimal::ONE),
            entry_threshold_bps: None,
            exit_threshold_bps: None,
            key_spread_threshold_bps: None,
            regression_ratio: None,
            created_at_ns: 1,
        };
        assert!(!definition.is_valid());
    }

    #[test]
    fn opportunity_regression_ratio_must_be_positive_and_is_optional_in_payload() {
        let mut definition = PairDefinition {
            id: "monitor-1".into(),
            kind: PairDefinitionKind::Opportunity,
            first: PairDefinitionLeg {
                slippage_ticks: None,
                ..leg(Venue::Binance, "SKHYUSDT")
            },
            second: PairDefinitionLeg {
                slippage_ticks: None,
                ..leg(Venue::Binance, "WDCUSDT")
            },
            target_position: None,
            entry_threshold_bps: None,
            exit_threshold_bps: None,
            key_spread_threshold_bps: None,
            regression_ratio: Some(Decimal::new(4706, 4)),
            created_at_ns: 1,
        };
        assert!(definition.is_valid());
        definition.regression_ratio = Some(Decimal::ZERO);
        assert!(!definition.is_valid());
        // 旧版本保存的定义没有这个字段，读取后为 None。
        let mut legacy = serde_json::to_value(&definition).unwrap();
        legacy.as_object_mut().unwrap().remove("regression_ratio");
        let restored: PairDefinition = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.regression_ratio, None);
    }

    #[test]
    fn arbitern_builtin_strategies_have_exact_parameter_surfaces() {
        let strategies = builtin_strategies();
        assert_eq!(strategies.len(), 6);
        assert!(strategies.iter().all(StrategyDefinition::is_valid));
        assert_eq!(strategies[0].id, MANUAL_STRATEGY_ID);
        assert_eq!(strategies[0].expression, "#0");
        assert_eq!(strategies[1].id, SPREAD_GRID_STRATEGY_ID);
        assert_eq!(strategies[1].params[1].default, Some(Decimal::from(20)));
        assert_eq!(strategies[1].params[3].default, Some(Decimal::from(100)));
        assert_eq!(strategies[2].id, SPREAD_THRESHOLD_POSITION_STRATEGY_ID);
        assert_eq!(strategies[2].params.len(), 3);
        assert_eq!(strategies[2].params[1].default, Some(Decimal::ONE_HUNDRED));
        assert_eq!(strategies[2].params[2].default, Some(Decimal::from(80_u32)));
        assert_eq!(strategies[3].id, FIXED_POSITION_STRATEGY_ID);
        assert!(strategies[3].params.is_empty());
        assert_eq!(strategies[4].id, crate::FUTURES_RATIO_STRATEGY_ID);
        assert_eq!(strategies[5].id, crate::SPOT_RATIO_STRATEGY_ID);
        assert_eq!(strategies[5].params[3].default, Some(Decimal::ONE));

        let query = StrategyQuery {
            source: StrategySource::Builtin,
            cursor: Some(MANUAL_STRATEGY_ID.into()),
            limit: 0,
        };
        assert!(query.is_valid());
    }

    #[test]
    fn spread_threshold_position_uses_executable_entry_and_exit_prices() {
        let strategy = spread_threshold_position_strategy();
        assert_eq!(strategy.params[1].min, None);
        assert_eq!(strategy.params[2].min, None);
        let formula = NumericFormula::parse(&strategy.expression).unwrap();
        let mut context = FormulaContext::new();
        for (index, value) in [Decimal::from(2_u32), Decimal::from(50_u32), Decimal::ZERO]
            .into_iter()
            .enumerate()
        {
            context.insert(FormulaVariable::Param(index), Some(value));
        }
        for (side, field, value) in [
            (FormulaSide::Long, TickType::AskPrice, Decimal::from(100)),
            (FormulaSide::Long, TickType::BidPrice, Decimal::from(100)),
            (FormulaSide::Long, TickType::LastPrice, Decimal::from(100)),
            (FormulaSide::Short, TickType::AskPrice, Decimal::from(101)),
            (FormulaSide::Short, TickType::BidPrice, Decimal::from(101)),
            (FormulaSide::Short, TickType::LastPrice, Decimal::from(101)),
        ] {
            context.insert(FormulaVariable::Ticker { side, tick: field }, Some(value));
        }
        let long_quantity = FormulaVariable::Position {
            side: FormulaSide::Long,
            field: PositionField::Quantity,
        };
        let short_quantity = FormulaVariable::Position {
            side: FormulaSide::Short,
            field: PositionField::Quantity,
        };

        context.insert(long_quantity, Some(Decimal::ZERO));
        context.insert(short_quantity, Some(Decimal::ZERO));
        assert_eq!(formula.evaluate(&context), Ok(Some(Decimal::from(2))));

        context.insert(long_quantity, Some(Decimal::from(2_u32)));
        context.insert(short_quantity, Some(Decimal::from(2_u32)));
        assert_eq!(formula.evaluate(&context), Ok(Some(Decimal::from(2))));

        context.insert(
            FormulaVariable::Ticker {
                side: FormulaSide::Short,
                tick: TickType::AskPrice,
            },
            Some(Decimal::from(99_u32)),
        );
        assert_eq!(formula.evaluate(&context), Ok(Some(Decimal::ZERO)));
    }

    #[test]
    fn builtin_strategy_updates_preserve_executable_structure() {
        let mut builtin = spread_threshold_position_strategy();
        builtin.params[0].default = Some(Decimal::ONE);
        builtin.params[1].min = Some(Decimal::ZERO);
        assert!(preserves_builtin_strategy_structure(&builtin));

        builtin.expression = "0".into();
        assert!(!preserves_builtin_strategy_structure(&builtin));

        let mut custom = manual_strategy();
        custom.id = "custom".into();
        custom.expression = "#0 * 2".into();
        assert!(preserves_builtin_strategy_structure(&custom));
    }

    #[test]
    fn arbitern_builtin_metric_and_threshold_registries_are_complete_and_valid() {
        let metrics = builtin_metrics();
        assert_eq!(metrics.len(), BUILTIN_METRIC_IDS.len());
        assert_eq!(
            metrics
                .iter()
                .map(|metric| metric.id.as_str())
                .collect::<Vec<_>>(),
            BUILTIN_METRIC_IDS
        );
        assert!(metrics.iter().all(MetricDefinition::is_valid));

        let thresholds = builtin_thresholds();
        assert_eq!(thresholds.len(), BUILTIN_THRESHOLD_IDS.len());
        assert_eq!(
            thresholds
                .iter()
                .map(|threshold| threshold.id.as_str())
                .collect::<Vec<_>>(),
            BUILTIN_THRESHOLD_IDS
        );
        assert!(thresholds.iter().all(ThresholdDefinition::is_valid));
        assert_eq!(thresholds[0].notify, Some(Decimal::new(1, 3)));
        assert_eq!(thresholds[1].notify, Some(Decimal::new(9, 1)));
        assert_eq!(thresholds[2].notify, Some(Decimal::new(9, 1)));
        assert!(
            thresholds[3..]
                .iter()
                .all(|threshold| threshold.notify.is_none())
        );
    }

    #[test]
    fn spread_grid_seed_reproduces_the_arbitern_grid_target() {
        let strategy = spread_grid_strategy();
        let formula = NumericFormula::parse(&strategy.expression).unwrap();
        let mut context = FormulaContext::new();
        for (index, value) in [
            Decimal::new(1, 2),
            Decimal::from(20),
            Decimal::new(5, 3),
            Decimal::from(100),
        ]
        .into_iter()
        .enumerate()
        {
            context.insert(FormulaVariable::Param(index), Some(value));
        }
        for (side, field, value) in [
            (FormulaSide::Long, TickType::AskPrice, Decimal::from(100)),
            (FormulaSide::Long, TickType::BidPrice, Decimal::from(99)),
            (FormulaSide::Short, TickType::AskPrice, Decimal::from(103)),
            (FormulaSide::Short, TickType::BidPrice, Decimal::from(102)),
        ] {
            context.insert(FormulaVariable::Ticker { side, tick: field }, Some(value));
        }
        context.insert(
            FormulaVariable::Position {
                side: FormulaSide::Long,
                field: PositionField::Notional,
            },
            Some(Decimal::ZERO),
        );
        context.insert(
            FormulaVariable::Position {
                side: FormulaSide::Short,
                field: PositionField::Notional,
            },
            Some(Decimal::ZERO),
        );

        assert_eq!(formula.evaluate(&context), Ok(Some(Decimal::from(40))));
    }

    #[test]
    fn strategy_and_threshold_require_exact_parameter_references() {
        let mut strategy = manual_strategy();
        strategy.params.push(strategy.params[0].clone());
        assert!(!strategy.is_valid());

        let threshold = ThresholdDefinition {
            id: "positive".into(),
            name: "正数".into(),
            note: "参数为正时命中".into(),
            expression: "#0 > 0".into(),
            param: Some(FormulaParameter {
                label: "阈值".into(),
                dimension: FormulaDimension::Decimal,
                min: None,
                max: None,
                step: Some(Decimal::ONE),
                default: Some(Decimal::ONE),
            }),
            notify: Some(Decimal::ONE),
        };
        assert!(threshold.is_valid());
    }

    #[test]
    fn arbitern_string_fields_are_not_overvalidated_but_position_quantity_is_non_negative() {
        let mut strategy = manual_strategy();
        strategy.name.clear();
        strategy.note.clear();
        strategy.params[0].label.clear();
        assert!(strategy.is_valid());

        let mut hedging = Hedging {
            id: "signed-target".into(),
            long: HedgingLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                account_id: "okx-main".into(),
            },
            short: HedgingLeg {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                account_id: "binance-main".into(),
            },
            scale: Decimal::ONE,
            quantity: -Decimal::ONE,
            status: HedgingStatus::Running,
            strategy: MANUAL_STRATEGY_ID.into(),
            params: vec![Some(Decimal::ZERO)],
            position_ladder: None,
            created_at_ns: 1,
        };
        assert!(!hedging.is_valid());

        hedging.quantity = Decimal::ONE;
        assert!(hedging.is_valid());
        assert_eq!(hedging.target_quantities(), (Decimal::ONE, Decimal::ONE));

        hedging.scale = Decimal::ZERO;
        assert!(!hedging.is_valid());
    }

    #[test]
    fn hedging_keeps_leg_identity_scale_and_execution_policy_separate() {
        let hedging = Hedging {
            id: "hedging-btc".into(),
            long: HedgingLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                account_id: "okx-main".into(),
            },
            short: HedgingLeg {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                account_id: "binance-main".into(),
            },
            scale: Decimal::new(5, 1),
            quantity: Decimal::from(2),
            status: HedgingStatus::Running,
            strategy: MANUAL_STRATEGY_ID.into(),
            params: vec![Some(Decimal::from(100))],
            position_ladder: None,
            created_at_ns: 1,
        };

        assert!(hedging.is_valid());
        assert_eq!(
            hedging.target_quantities(),
            (Decimal::from(2), Decimal::ONE)
        );
        assert_eq!(
            HedgingExecutionSettings::default(),
            HedgingExecutionSettings {
                card_options: crate::AstroCardOptions::default(),
                disable_open: false,
                disable_close: false,
                stop_loss: None,
                full_to_disable_open: false,
                stop_after_round: false,
                ab_first: None,
                mode: TradingMode::Standard,
                notional: None,
                min_order_notional: Decimal::from(12_u32),
                max_order_notional: Decimal::from(100_u32),
                long_leverage: Some(Decimal::ONE),
                short_leverage: Some(Decimal::ONE),
                mmr_forbid_open: Decimal::ZERO,
                mmr_force_reduce: Decimal::ZERO,
                liq_forbid_open: Decimal::ZERO,
                liq_force_reduce: Decimal::ZERO,
                long_slippage_ticks: 5,
                short_slippage_ticks: 5,
            }
        );
        let amount = HedgingNotionalExecutionSettings {
            max_position_notional: Decimal::from(1_000_u32),
        };
        assert!(amount.is_valid());
        assert!(
            HedgingNotionalExecutionSettings {
                max_position_notional: Decimal::ONE,
            }
            .is_valid()
        );
        assert!(
            !HedgingNotionalExecutionSettings {
                max_position_notional: Decimal::ZERO,
            }
            .is_valid()
        );
        assert!(
            HedgingExecutionSettings {
                notional: Some(amount),
                ..HedgingExecutionSettings::default()
            }
            .is_valid()
        );
        assert!(
            !HedgingExecutionSettings {
                min_order_notional: Decimal::ZERO,
                ..HedgingExecutionSettings::default()
            }
            .is_valid()
        );
        assert!(
            !HedgingExecutionSettings {
                min_order_notional: Decimal::from(101_u32),
                ..HedgingExecutionSettings::default()
            }
            .is_valid()
        );
    }

    #[test]
    fn legacy_leverage_defaults_to_one_and_new_preferences_round_trip() {
        let mut settings: HedgingExecutionSettings = serde_json::from_str(
            r#"{"single_round":false,"notional":null,"long_slippage_ticks":5,"short_slippage_ticks":5}"#,
        )
        .unwrap();
        assert!(!settings.disable_open);
        assert!(!settings.disable_close);
        assert_eq!(settings.stop_loss, None);
        assert!(!settings.full_to_disable_open);
        assert_eq!(settings.ab_first, None);
        assert_eq!(settings.long_leverage, Some(Decimal::ONE));
        assert_eq!(settings.short_leverage, Some(Decimal::ONE));
        settings.long_leverage = Some(Decimal::ONE);
        settings.short_leverage = Some(Decimal::new(125, 2));
        assert!(settings.is_valid());
        let restored: HedgingExecutionSettings =
            serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        assert_eq!(restored, settings);
        settings.long_leverage = Some(Decimal::ZERO);
        assert!(!settings.is_valid());
    }

    #[test]
    fn trading_mode_uses_kebab_case_and_legacy_execution_defaults_to_standard() {
        for (mode, wire) in [
            (TradingMode::Standard, "standard"),
            (TradingMode::Boost, "boost"),
            (TradingMode::Slow, "slow"),
        ] {
            assert_eq!(serde_json::to_value(mode).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<TradingMode>(serde_json::json!(wire)).unwrap(),
                mode
            );
        }
        let legacy: HedgingExecutionSettings = serde_json::from_value(serde_json::json!({
            "notional": null,
            "long_slippage_ticks": 5,
            "short_slippage_ticks": 5
        }))
        .unwrap();
        assert_eq!(legacy.mode, TradingMode::Standard);
        assert_eq!(legacy.mmr_forbid_open, Decimal::ZERO);
        assert!(serde_json::from_value::<TradingMode>(serde_json::json!("turbo")).is_err());
    }

    #[test]
    fn execution_controls_round_trip_and_bound_risk_percentages() {
        let settings = HedgingExecutionSettings {
            disable_open: true,
            disable_close: true,
            stop_loss: Some(Decimal::new(125, 2)),
            full_to_disable_open: true,
            ab_first: Some(crate::EpisodeLeg::Short),
            mmr_forbid_open: Decimal::from(25_u32),
            mmr_force_reduce: Decimal::from(40_u32),
            liq_forbid_open: Decimal::from(60_u32),
            liq_force_reduce: Decimal::from(80_u32),
            ..HedgingExecutionSettings::default()
        };
        assert!(settings.is_valid());
        let restored: HedgingExecutionSettings = serde_json::from_value(
            serde_json::to_value(settings).expect("execution settings serialize"),
        )
        .expect("execution settings deserialize");
        assert_eq!(restored, settings);
        assert!(
            !HedgingExecutionSettings {
                mmr_forbid_open: Decimal::from(101_u32),
                ..settings
            }
            .is_valid()
        );
        assert!(
            !HedgingExecutionSettings {
                stop_loss: Some(Decimal::ZERO),
                ..settings
            }
            .is_valid_for_strategy(crate::FUTURES_RATIO_STRATEGY_ID)
        );
    }

    #[test]
    fn legacy_execution_defaults_order_notionals_and_persists_them() {
        let execution: HedgingExecutionSettings = serde_json::from_value(serde_json::json!({
            "mode": "standard",
            "notional": {
                "min_order_notional": "10",
                "max_order_notional": "20",
                "max_position_notional": "100"
            },
            "long_slippage_ticks": 5,
            "short_slippage_ticks": 5
        }))
        .unwrap();

        assert_eq!(
            execution.notional,
            Some(HedgingNotionalExecutionSettings {
                max_position_notional: Decimal::from(100_u32),
            })
        );
        let persisted = serde_json::to_value(execution).unwrap();
        assert_eq!(persisted["notional"]["max_position_notional"], "100");
        assert_eq!(persisted["min_order_notional"], "12");
        assert_eq!(persisted["max_order_notional"], "100");
    }

    #[test]
    fn hedging_query_requires_a_complete_cursor_and_unique_statuses() {
        let mut query = HedgingQuery {
            search: "btc".into(),
            strategy: Some(MANUAL_STRATEGY_ID.into()),
            statuses: vec![HedgingStatus::Running, HedgingStatus::Disabled],
            cursor: Some(HedgingCursor {
                created_at_ns: 10,
                id: "hedging-1".into(),
            }),
            limit: 20,
        };
        assert!(query.is_valid());
        query.statuses.push(HedgingStatus::Running);
        assert!(!query.is_valid());
        query.statuses.pop();
        query.cursor.as_mut().unwrap().id.clear();
        assert!(!query.is_valid());
    }

    #[test]
    fn hedging_status_has_stable_log_value() {
        assert_eq!(HedgingStatus::Disabled.as_str(), "disabled");
        assert_eq!(HedgingStatus::ReduceOnly.as_str(), "reduce-only");
        assert_eq!(HedgingStatus::Running.as_str(), "running");
    }
}
