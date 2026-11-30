//! Formula 上下文、固定目标步进及普通价差的当次信号和批次数量决策。
//!
//! 输入是 Hedging 资源、市场/账户数据及公式，输出目标决策、数量步进、批次减量或最小下单金额；
//! Tick 订阅、运行时调度、BBO 新鲜度校验、状态持久化、订单 prepare 和交易所执行不属于本模块。

use crate::{MarketSnapshot, RatioQuantityRange};
use arb_domain::{
    FormulaContext, FormulaSide, FormulaVariable, HedgingNotionalExecutionSettings, HedgingStatus,
    NumericFormula, PositionField, StoredHedging, StrategyDefinition, TickType,
};
use rust_decimal::{Decimal, RoundingStrategy};

const PRICE_DRIFT_NOTIONAL: Decimal = Decimal::TEN;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct StrategistMarketInput {
    pub last_price: Decimal,
    pub lot_size: Decimal,
    pub min_quantity: Decimal,
    pub min_notional: Decimal,
    pub max_quantity: Option<Decimal>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct StrategistSteps {
    pub executable: Decimal,
    pub drift: Decimal,
}

/// Observation of the latest signal/holding, never permission to continue trading on later ticks.
/// A completed batch always requires a fresh signal; only explicit operator/risk close commands
/// retain a zero target independently of the ordinary strategy.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum SpreadThresholdCyclePhase {
    WaitingEntry,
    Accumulating,
    Holding,
    Closing,
}

/// One direction-specific pair BBO used to translate a two-leg quote budget to equal base
/// quantity. `long` and `short` already refer to the executable side for the requested action.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct PairNotionalBbo {
    pub long_price: Decimal,
    pub long_size: Decimal,
    pub short_price: Decimal,
    pub short_size: Decimal,
}

/// Result of sizing a two-leg batch from BBO depth, market minimums and available position budget.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct PairNotionalOrderSize {
    pub selected_notional: Decimal,
    pub quantity: Decimal,
}

/// Converts the configured two-leg maximum position amount to one equal per-leg quantity using
/// the more expensive opening BBO. The result is floored to the common executable lot.
#[must_use]
pub fn amount_position_quantity(
    settings: HedgingNotionalExecutionSettings,
    opening_bbo: PairNotionalBbo,
    common_lot_step: Decimal,
) -> Option<Decimal> {
    if !settings.is_valid() {
        return None;
    }
    notional_target_quantity(settings.max_position_notional, opening_bbo, common_lot_step)
}

/// Quantize a target amount, including a ladder's partial/zero close target below the order minimum.
/// Order minimums remain the execution planner's responsibility, not a limit on desired holdings.
#[must_use]
pub fn notional_target_quantity(
    target_notional: Decimal,
    opening_bbo: PairNotionalBbo,
    common_lot_step: Decimal,
) -> Option<Decimal> {
    if target_notional < Decimal::ZERO
        || !valid_notional_bbo(opening_bbo)
        || common_lot_step <= Decimal::ZERO
    {
        return None;
    }
    let expensive_price = opening_bbo.long_price.max(opening_bbo.short_price);
    let per_leg = target_notional.checked_div(Decimal::TWO)?;
    snap_to_zero(per_leg.checked_div(expensive_price)?, common_lot_step)
}

/// Selects a batch from the thinner executable first level and the exchange-derived minimum.
/// Thin books still allow one minimum batch within the IOC slippage limit. Opening is capped
/// by cash availability and remaining position budget; a sub-minimum remainder is idle.
/// Closing is capped by the planner's actual residual, without an opening balance/position cap.
#[must_use]
pub fn amount_order_size(
    settings: HedgingNotionalExecutionSettings,
    action_bbo: PairNotionalBbo,
    common_lot_step: Decimal,
    minimum_quantity: Decimal,
    opening_balance_limit: Option<Decimal>,
    enforce_position_cap: bool,
    current_matched_quantity: Decimal,
) -> Option<PairNotionalOrderSize> {
    if !settings.is_valid()
        || !valid_notional_bbo(action_bbo)
        || common_lot_step <= Decimal::ZERO
        || opening_balance_limit.is_some_and(|limit| limit < Decimal::ZERO)
        || current_matched_quantity < Decimal::ZERO
    {
        return None;
    }
    let minimum_quantity = snap_up(minimum_quantity, common_lot_step)?;
    let mut quantity = bbo_order_quantity(
        action_bbo.long_size.min(action_bbo.short_size),
        minimum_quantity,
    )?;
    if enforce_position_cap {
        if let Some(balance_limit) = opening_balance_limit {
            quantity = quantity.min(notional_target_quantity(
                balance_limit,
                action_bbo,
                common_lot_step,
            )?);
        }
        let position_quantity = amount_position_quantity(settings, action_bbo, common_lot_step)?;
        quantity = quantity.min(
            position_quantity
                .checked_sub(current_matched_quantity)?
                .max(Decimal::ZERO),
        );
        quantity = snap_to_zero(quantity, common_lot_step)?;
        if quantity < minimum_quantity {
            quantity = Decimal::ZERO;
        }
    }
    Some(PairNotionalOrderSize {
        selected_notional: quantity
            .checked_mul(action_bbo.long_price.max(action_bbo.short_price))?
            .checked_mul(Decimal::TWO)?,
        quantity,
    })
}

/// Shared normal/repair depth sizing: whole exchange-minimum batches, at least one batch.
#[must_use]
pub fn bbo_order_quantity(depth: Decimal, minimum_quantity: Decimal) -> Option<Decimal> {
    if depth <= Decimal::ZERO || minimum_quantity <= Decimal::ZERO {
        return None;
    }
    depth
        .checked_div(minimum_quantity)?
        .floor()
        .checked_mul(minimum_quantity)
        .map(|quantity| quantity.max(minimum_quantity))
}

#[derive(Debug, Clone, Copy)]
pub struct SpreadBatchInput {
    pub transfer: Option<arb_domain::AstroTransferMode>,
    pub bbo: PairNotionalBbo,
    pub long_quantity: Decimal,
    pub short_quantity: Decimal,
    pub scale: Decimal,
    pub long_market: StrategistMarketInput,
    pub short_market: StrategistMarketInput,
    pub position_limit: Decimal,
    /// Both entry costs' mean when available; otherwise SF/SS A midpoint or FF/FS B midpoint.
    pub position_reference_price: Decimal,
    pub range: RatioQuantityRange,
    pub opening: bool,
    pub reduce_notional: Option<Decimal>,
    pub cold: bool,
    pub long_kind: arb_domain::PairMarketKind,
    pub short_kind: arb_domain::PairMarketKind,
}

/// Ordinary modes share one block on the common quantity step: SF/SS use A's midpoint,
/// FF/FS use B's midpoint (normalized to A quantity units).
/// Both market minimums participate before that same block is consumed by orders and ladders.
#[must_use]
pub fn spread_quantity_range(
    previous: Option<RatioQuantityRange>,
    long: StrategistMarketInput,
    short: StrategistMarketInput,
    scale: Decimal,
    long_kind: arb_domain::PairMarketKind,
    min_notional: Decimal,
    max_notional: Decimal,
) -> Option<RatioQuantityRange> {
    let step = common_lot_step(long.lot_size, short.lot_size, scale)?;
    let minimum = minimum_order_quantity(long)?.max(minimum_order_quantity(short)? / scale);
    let reference_price = if long_kind == arb_domain::PairMarketKind::Spot {
        long.last_price
    } else {
        short.last_price * scale
    };
    RatioQuantityRange::refresh(
        previous,
        reference_price,
        StrategistMarketInput {
            lot_size: step,
            min_quantity: minimum,
            min_notional: Decimal::ZERO,
            max_quantity: match (long.max_quantity, short.max_quantity) {
                (Some(a), Some(b)) => Some(a.min(b / scale)),
                (a, b) => a.or_else(|| b.map(|b| b / scale)),
            },
            ..long
        },
        min_notional,
        max_notional,
    )
}

/// Astro checker reserves 0.618 quote units before converting a per-leg limit to quantity.
#[must_use]
pub fn astro_opening_capacity(limit: Decimal, reference: Decimal, held: Decimal) -> Decimal {
    if reference <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    ((limit - Decimal::new(618, 3)) / reference - held).max(Decimal::ZERO)
}

/// Remaining ordinary opening capacity in common (A-normalized) quantity under the per-leg limit.
#[must_use]
pub fn spread_opening_capacity(input: &SpreadBatchInput) -> Option<Decimal> {
    if input.position_reference_price <= Decimal::ZERO || input.scale <= Decimal::ZERO {
        return None;
    }
    let held = match input.transfer {
        Some(arb_domain::AstroTransferMode::ShortAToB) => input.short_quantity / input.scale,
        Some(arb_domain::AstroTransferMode::LongBToA) => input.long_quantity,
        None if input.long_kind == arb_domain::PairMarketKind::Contract
            && input.short_kind == arb_domain::PairMarketKind::Spot =>
        {
            input.long_quantity
        }
        None => input.long_quantity.max(input.short_quantity / input.scale),
    };
    Some(astro_opening_capacity(
        input.position_limit,
        input.position_reference_price,
        held,
    ))
}

/// More valuable closing leg and its price per common (A-normalized) quantity.
/// Ladder amount only sizes this batch; it is not an instruction to equalize both leg values.
#[must_use]
pub fn spread_close_amounts(
    bbo: PairNotionalBbo,
    quantities: (Decimal, Decimal),
    scale: Decimal,
) -> (Decimal, Decimal) {
    let long_value = quantities.0 * bbo.long_price;
    let short_value = quantities.1 * bbo.short_price;
    if long_value >= short_value {
        (long_value, bbo.long_price)
    } else {
        (short_value, bbo.short_price * scale)
    }
}

/// Astro ordinary SF/FF/FS/SS sizing. Capacity is a per-leg quantity ceiling from the reference
/// price; a failed planned block falls back to the minimum block, never an arbitrary remainder.
/// Ordinary finite ladder reductions convert the more valuable leg's current quote amount
/// into a common quantity, ceil one native common step, then obey batch/holding limits.
#[must_use]
#[allow(clippy::too_many_lines)] // Keep opening, finite reduction and legacy tail decisions together.
pub fn spread_order_batch(input: &SpreadBatchInput) -> Option<(Decimal, Decimal)> {
    if input.scale <= Decimal::ZERO
        || !valid_notional_bbo(input.bbo)
        || input.long_quantity < Decimal::ZERO
        || input.short_quantity < Decimal::ZERO
        || input.range.minimum <= Decimal::ZERO
        || input.range.maximum < input.range.minimum
    {
        return None;
    }
    if !input.opening && input.transfer.is_some() {
        return None;
    }
    let minimum = input.range.minimum;
    let mut q = input
        .range
        .depth_quantity(input.bbo.long_size.min(input.bbo.short_size / input.scale))?;
    if input.opening {
        if input.cold {
            q = minimum;
        }
        let available = spread_opening_capacity(input)?;
        let fits = |quantity| {
            quantity <= available
                && match input.transfer {
                    Some(arb_domain::AstroTransferMode::ShortAToB) => {
                        quantity <= input.long_quantity
                    }
                    Some(arb_domain::AstroTransferMode::LongBToA) => {
                        quantity * input.scale <= input.short_quantity
                    }
                    None => true,
                }
        };
        if !fits(q) {
            q = minimum;
        }
        return fits(q).then_some((q, q * input.scale));
    }
    let a = input.long_quantity;
    let b = input.short_quantity / input.scale;
    let (held_value, price) =
        spread_close_amounts(input.bbo, (a, input.short_quantity), input.scale);
    if let Some(reduce) = input.reduce_notional.filter(|amount| *amount < held_value) {
        if reduce <= Decimal::ZERO {
            return None;
        }
        let step = common_lot_step(
            input.long_market.lot_size,
            input.short_market.lot_size,
            input.scale,
        )?;
        let needed = snap_up(reduce / price, step)?;
        let quantity = snap_to_zero(needed.min(q).min(a).min(b), step)?;
        return (quantity > Decimal::ZERO).then_some((quantity, quantity * input.scale));
    }
    if input.reduce_notional.is_some() {
        // Zero tiers keep their original cost-based batch ceiling before tail handling.
        // The legacy +3 only distinguishes that old ceiling from an unrestricted full close;
        // it is not an opening/closing permission gate for the new finite tiers.
        let cost = (input.long_market.last_price + input.short_market.last_price * input.scale)
            / Decimal::TWO;
        let (held_cost, legacy_reserve) = crate::position_batch_amounts(
            true,
            (a, input.short_quantity),
            (input.long_market.last_price, input.short_market.last_price),
            (input.range, input.range),
        );
        if cost <= Decimal::ZERO {
            return None;
        }
        if held_cost >= legacy_reserve {
            q = q.min((held_cost / cost).max(minimum));
        }
    }
    if a.is_zero() && b.is_zero() {
        return None;
    }
    // FF and FS require A exposure; SF/SS may finish a remaining B leg.
    if a.is_zero() && input.long_kind != arb_domain::PairMarketKind::Spot {
        return None;
    }
    let mut qa = q.min(a);
    let mut qb = q.min(b);
    if input.long_kind != arb_domain::PairMarketKind::Spot
        && input.short_kind != arb_domain::PairMarketKind::Spot
    {
        qa = qa.min(qb);
        qb = qa;
    } else if a >= q && b >= q {
        // SF/FS/SS expansion applies only to the sufficient-position branch. If either holding
        // is smaller than q, each side is clipped to its own holding without expanding its peer.
        // SF/FS tail expansion belongs to this close plan; the generic executor never invents it.
        let remaining_a = a - qa;
        let remaining_b = b - qb;
        if remaining_a < Decimal::new(144, 2) * minimum {
            qa = a;
            if remaining_b < Decimal::new(33, 1) * minimum {
                qb = b;
            }
        }
        if remaining_b < minimum {
            qb = b;
        }
    }
    let qa = snap_to_zero(qa, input.long_market.lot_size)?;
    let qb = snap_to_zero(qb * input.scale, input.short_market.lot_size)?;
    (qa > Decimal::ZERO || qb > Decimal::ZERO).then_some((qa, qb))
}

fn valid_notional_bbo(bbo: PairNotionalBbo) -> bool {
    bbo.long_price > Decimal::ZERO
        && bbo.long_size > Decimal::ZERO
        && bbo.short_price > Decimal::ZERO
        && bbo.short_size > Decimal::ZERO
}

#[derive(Debug, Clone, Copy)]
pub struct FormulaLegInput<'a> {
    pub market: Option<&'a MarketSnapshot>,
    /// `None` means the account/pair state is unavailable; a connected account with no position
    /// must provide `Some(0)`, matching `arbitern`'s exchange position lookup.
    pub position_quantity: Option<Decimal>,
    pub liquidation_price: Option<Decimal>,
    pub account_liquidation_probability: Option<Decimal>,
}

#[derive(Debug, Clone, Copy)]
pub struct FormulaRuntimeInput<'a> {
    pub now_ns: i64,
    /// `arbitern` expressions use JavaScript timestamps in milliseconds.
    pub now_ms: Decimal,
    pub scale: Decimal,
    /// 把 B 腿价格换算到 A 腿计价币的汇率；只作用于价格，不改变数量。
    pub price_fx: Decimal,
    pub params: &'a [Option<Decimal>],
    pub long: FormulaLegInput<'a>,
    pub short: FormulaLegInput<'a>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum AdjustmentCause {
    Strategy,
    Price,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum StrategistDecision {
    Preserve {
        reason: String,
        /// `arbitern` publishes only null and negative strategy outputs to `exchange.alert`; the other
        /// preserve paths remain silent worker decisions.
        publish_alert: bool,
    },
    NoChange,
    Update {
        cause: AdjustmentCause,
        notional: Decimal,
        quantity: Decimal,
        expression: String,
    },
}

/// Hydrates only the slots referenced by a prepared formula, including `arbitern`'s short-leg scaling.
#[must_use]
pub fn build_formula_context(
    variables: &[FormulaVariable],
    input: FormulaRuntimeInput<'_>,
) -> FormulaContext {
    let mut context = FormulaContext::new();
    for variable in variables {
        match *variable {
            FormulaVariable::TimeNow => context.insert(*variable, Some(input.now_ms)),
            FormulaVariable::Param(index) => {
                if let Some(Some(value)) = input.params.get(index) {
                    context.insert(*variable, Some(*value));
                }
            }
            FormulaVariable::Ticker { side, tick } => {
                let leg = formula_leg(input, side);
                if leg.market.is_none() {
                    continue;
                }
                let mut value = latest_ticker(leg.market, tick).flatten();
                if side == FormulaSide::Short {
                    value = scale_short_ticker(value, tick, input.scale, input.price_fx);
                }
                context.insert(*variable, value);
            }
            FormulaVariable::Position { side, field } => {
                let leg = formula_leg(input, side);
                if leg.position_quantity.is_none() {
                    continue;
                }
                let value = match field {
                    PositionField::Quantity => leg.position_quantity.and_then(|quantity| {
                        if side == FormulaSide::Short {
                            quantity.checked_div(input.scale)
                        } else {
                            Some(quantity)
                        }
                    }),
                    PositionField::Notional => leg.position_quantity.and_then(|quantity| {
                        latest_ticker(leg.market, TickType::LastPrice)
                            .flatten()
                            .and_then(|price| quantity.checked_mul(price))
                    }),
                    PositionField::LiquidationRisk => liquidation_risk(
                        latest_ticker(leg.market, TickType::MarkPrice).flatten(),
                        leg.liquidation_price,
                        leg.account_liquidation_probability,
                    ),
                };
                context.insert(*variable, value);
            }
        }
    }
    context
}

const fn formula_leg(input: FormulaRuntimeInput<'_>, side: FormulaSide) -> FormulaLegInput<'_> {
    match side {
        FormulaSide::Long => input.long,
        FormulaSide::Short => input.short,
    }
}

// The outer option means the tick is absent; the inner option preserves arbitern's null ticker.
#[allow(clippy::option_option)]
fn latest_ticker(market: Option<&MarketSnapshot>, tick: TickType) -> Option<Option<Decimal>> {
    let value = market?.latest(tick)?.value.value();
    if matches!(tick, TickType::AskPrice | TickType::BidPrice) && value.is_zero() {
        Some(None)
    } else {
        Some(Some(value))
    }
}

fn scale_short_ticker(
    value: Option<Decimal>,
    tick: TickType,
    scale: Decimal,
    price_fx: Decimal,
) -> Option<Decimal> {
    value.and_then(|value| {
        if matches!(
            tick,
            TickType::LastPrice
                | TickType::AskPrice
                | TickType::BidPrice
                | TickType::MarkPrice
                | TickType::IndexPrice
        ) {
            value.checked_mul(scale)?.checked_mul(price_fx)
        } else if matches!(tick, TickType::BaseVolume | TickType::BaseOpenInterest) {
            value.checked_div(scale)
        } else {
            Some(value)
        }
    })
}

fn liquidation_risk(
    mark_price: Option<Decimal>,
    liquidation_price: Option<Decimal>,
    fallback: Option<Decimal>,
) -> Option<Decimal> {
    let (Some(mark_price), Some(liquidation_price)) = (mark_price, liquidation_price) else {
        return fallback;
    };
    if mark_price.is_zero() || liquidation_price.is_zero() {
        return fallback;
    }
    let difference = mark_price.checked_sub(liquidation_price)?.abs();
    let relative = difference.checked_div(mark_price)?;
    Decimal::ONE
        .checked_sub(relative)
        .map(|risk| risk.clamp(Decimal::ZERO, Decimal::ONE))
}

/// Applies the `arbitern` 0.0.80 strategist decision to one already hydrated running Hedging.
///
/// This is deliberately a pure engine function. The caller owns tick-driven wake-up, TTL checks,
/// metadata/account snapshot assembly, and applying the returned decision to runtime state.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn decide_hedging_target(
    hedging: &StoredHedging,
    strategy: &StrategyDefinition,
    context: &FormulaContext,
    long: StrategistMarketInput,
    short: StrategistMarketInput,
) -> StrategistDecision {
    if hedging.hedging.status != HedgingStatus::Running {
        return StrategistDecision::Preserve {
            reason: "hedging is not running".into(),
            publish_alert: false,
        };
    }
    if hedging.hedging.strategy != strategy.id {
        return StrategistDecision::Preserve {
            reason: "hedging strategy no longer matches the prepared strategy".into(),
            publish_alert: false,
        };
    }
    let formula = match NumericFormula::parse(&strategy.expression) {
        Ok(formula) => formula,
        Err(error) => {
            return StrategistDecision::Preserve {
                reason: error.to_string(),
                publish_alert: false,
            };
        }
    };
    decide_prepared_hedging_target(hedging, &strategy.id, &formula, context, long, short)
}

/// Evaluates one formula that was parsed before the Tick hot path started.
///
/// The caller keeps the prepared formula paired with the same strategy identity used by the
/// Hedging snapshot. This avoids reparsing user input on every market update while preserving the
/// exact decision semantics of [`decide_hedging_target`].
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn decide_prepared_hedging_target(
    hedging: &StoredHedging,
    strategy_id: &str,
    formula: &NumericFormula,
    context: &FormulaContext,
    long: StrategistMarketInput,
    short: StrategistMarketInput,
) -> StrategistDecision {
    if hedging.hedging.status != HedgingStatus::Running {
        return StrategistDecision::Preserve {
            reason: "hedging is not running".into(),
            publish_alert: false,
        };
    }
    if hedging.hedging.strategy != strategy_id {
        return StrategistDecision::Preserve {
            reason: "hedging strategy no longer matches the prepared strategy".into(),
            publish_alert: false,
        };
    }
    let notional = match formula.evaluate(context) {
        Ok(Some(notional)) if notional >= Decimal::ZERO => notional,
        Ok(Some(notional)) => {
            return StrategistDecision::Preserve {
                reason: format!("策略输出为负（{notional}），保持现状——目标名义没有负值"),
                publish_alert: true,
            };
        }
        Ok(None) => {
            return StrategistDecision::Preserve {
                reason: "策略输出为 null（无此概念传播到顶），保持现状——检查表达式的 ?? 兜底"
                    .into(),
                publish_alert: true,
            };
        }
        Err(error) => {
            return StrategistDecision::Preserve {
                reason: error.to_string(),
                publish_alert: false,
            };
        }
    };

    if notional.is_zero() {
        if hedging.hedging.quantity.is_zero() {
            return StrategistDecision::NoChange;
        }
        return update_decision(
            AdjustmentCause::Strategy,
            Decimal::ZERO,
            Decimal::ZERO,
            formula,
            context,
        );
    }

    let Some(scaled_short_price) = short.last_price.checked_mul(hedging.hedging.scale) else {
        return StrategistDecision::Preserve {
            reason: "last-price sum is unavailable or non-positive".into(),
            publish_alert: false,
        };
    };
    let Some(price_sum) = long
        .last_price
        .checked_add(scaled_short_price)
        .filter(|price_sum| *price_sum > Decimal::ZERO)
    else {
        return StrategistDecision::Preserve {
            reason: "last-price sum is unavailable or non-positive".into(),
            publish_alert: false,
        };
    };
    let Some(lot_step) = common_lot_step(long.lot_size, short.lot_size, hedging.hedging.scale)
    else {
        return StrategistDecision::Preserve {
            reason: "lot sizes or scale cannot form a common quantity step".into(),
            publish_alert: false,
        };
    };
    let Some(steps) = strategist_steps(
        long,
        short,
        hedging.hedging.scale,
        hedging.hedging.quantity,
        lot_step,
    ) else {
        return StrategistDecision::Preserve {
            reason: "market execution metadata is invalid".into(),
            publish_alert: false,
        };
    };
    let Some(raw_quantity) = notional.checked_div(price_sum) else {
        return StrategistDecision::Preserve {
            reason: "target quantity cannot be represented".into(),
            publish_alert: false,
        };
    };
    let Some(quantity) = snap_to_zero(raw_quantity, lot_step) else {
        return StrategistDecision::Preserve {
            reason: "target quantity cannot be represented".into(),
            publish_alert: false,
        };
    };
    let cause = if hedging
        .written_notional
        .is_none_or(|written| written != notional)
    {
        AdjustmentCause::Strategy
    } else {
        AdjustmentCause::Price
    };
    let step = match cause {
        AdjustmentCause::Strategy => steps.executable,
        AdjustmentCause::Price => steps.drift,
    };
    let Some(delta) = quantity
        .checked_sub(hedging.hedging.quantity)
        .map(|value| value.abs())
    else {
        return StrategistDecision::Preserve {
            reason: "target delta cannot be represented".into(),
            publish_alert: false,
        };
    };
    if delta <= step {
        return StrategistDecision::NoChange;
    }

    update_decision(cause, notional, quantity, formula, context)
}

fn update_decision(
    cause: AdjustmentCause,
    notional: Decimal,
    quantity: Decimal,
    formula: &NumericFormula,
    context: &FormulaContext,
) -> StrategistDecision {
    match formula.substituted_expression(context) {
        Ok(expression) => StrategistDecision::Update {
            cause,
            notional,
            quantity,
            expression,
        },
        Err(error) => StrategistDecision::Preserve {
            reason: error.to_string(),
            publish_alert: false,
        },
    }
}

/// Returns the smallest long-leg quantity that is a whole lot on both legs after applying scale.
#[must_use]
pub fn common_lot_step(
    long_lot_size: Decimal,
    short_lot_size: Decimal,
    scale: Decimal,
) -> Option<Decimal> {
    if long_lot_size <= Decimal::ZERO || short_lot_size <= Decimal::ZERO || scale <= Decimal::ZERO {
        return None;
    }
    let long = long_lot_size.normalize();
    let short = short_lot_size.normalize();
    let scale = scale.normalize();
    let long_digits = long.mantissa().unsigned_abs();
    let short_digits = short.mantissa().unsigned_abs();
    let scale_digits = scale.mantissa().unsigned_abs();
    let numerator = long_digits
        .checked_mul(scale_digits)?
        .checked_mul(pow10(short.scale())?)?;
    let denominator = short_digits.checked_mul(pow10(long.scale().checked_add(scale.scale())?)?)?;
    let multiplier = denominator.checked_div(greatest_common_divisor(numerator, denominator))?;
    let multiplier = Decimal::from(multiplier);
    long.checked_mul(multiplier).map(|value| value.normalize())
}

/// Minimum single-market order notional after satisfying its quantity and notional filters.
#[must_use]
pub fn minimum_order_notional(market: StrategistMarketInput) -> Option<Decimal> {
    minimum_order_quantity(market)?.checked_mul(market.last_price)
}

/// Smallest step-aligned quantity satisfying one market's quantity and notional filters.
#[must_use]
pub fn minimum_order_quantity(market: StrategistMarketInput) -> Option<Decimal> {
    if market.last_price <= Decimal::ZERO
        || market.lot_size <= Decimal::ZERO
        || market.min_quantity < Decimal::ZERO
        || market.min_notional < Decimal::ZERO
    {
        return None;
    }
    let quantity = market
        .min_notional
        .checked_div(market.last_price)?
        .max(market.min_quantity)
        .max(market.lot_size);
    snap_up(quantity, market.lot_size)
}

/// Minimum ordinary per-leg position limit from the same block/reference used by execution.
#[must_use]
pub fn minimum_pair_order_notional(
    long: StrategistMarketInput,
    short: StrategistMarketInput,
    scale: Decimal,
    long_kind: arb_domain::PairMarketKind,
) -> Option<Decimal> {
    let step = common_lot_step(long.lot_size, short.lot_size, scale)?;
    let quantity = strategist_steps(long, short, scale, Decimal::ZERO, step)?.executable;
    let reference = if long_kind == arb_domain::PairMarketKind::Spot {
        long.last_price
    } else {
        short.last_price * scale
    };
    quantity
        .checked_mul(reference)?
        .checked_add(Decimal::new(618, 3))
}

#[must_use]
pub fn strategist_steps(
    long: StrategistMarketInput,
    short: StrategistMarketInput,
    scale: Decimal,
    current_quantity: Decimal,
    lot_step: Decimal,
) -> Option<StrategistSteps> {
    if long.last_price <= Decimal::ZERO
        || short.last_price <= Decimal::ZERO
        || long.min_quantity < Decimal::ZERO
        || short.min_quantity < Decimal::ZERO
        || long.min_notional < Decimal::ZERO
        || short.min_notional < Decimal::ZERO
        || scale <= Decimal::ZERO
        || current_quantity < Decimal::ZERO
        || lot_step <= Decimal::ZERO
    {
        return None;
    }
    let short_price = short.last_price.checked_mul(scale)?;
    let price_sum = long.last_price.checked_add(short_price)?;
    if short_price <= Decimal::ZERO || price_sum <= Decimal::ZERO {
        return None;
    }
    let minimum = long
        .min_notional
        .checked_div(long.last_price)?
        .max(short.min_notional.checked_div(short_price)?)
        .max(long.min_quantity)
        .max(short.min_quantity.checked_div(scale)?)
        .max(lot_step);
    let executable = snap_up(minimum, lot_step)?;
    let drift = executable
        .max(PRICE_DRIFT_NOTIONAL.checked_div(price_sum)?)
        .max(Decimal::new(1, 2).checked_mul(current_quantity)?);
    Some(StrategistSteps { executable, drift })
}

fn snap_to_zero(value: Decimal, step: Decimal) -> Option<Decimal> {
    if step <= Decimal::ZERO {
        return None;
    }
    value
        .checked_div(step)?
        .round_dp_with_strategy(0, RoundingStrategy::ToZero)
        .checked_mul(step)
        .map(|value| value.normalize())
}

fn snap_up(value: Decimal, step: Decimal) -> Option<Decimal> {
    if step <= Decimal::ZERO {
        return None;
    }
    value
        .checked_div(step)?
        .round_dp_with_strategy(0, RoundingStrategy::AwayFromZero)
        .checked_mul(step)
        .map(|value| value.normalize())
}

const fn greatest_common_divisor(mut left: u128, mut right: u128) -> u128 {
    while right != 0 {
        let remainder = left % right;
        left = right;
        right = remainder;
    }
    left
}

fn pow10(exponent: u32) -> Option<u128> {
    10_u128.checked_pow(exponent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_order_notional_uses_one_market_price_and_rules() {
        let market = StrategistMarketInput {
            max_quantity: None,
            last_price: Decimal::new(195_243, 2),
            lot_size: Decimal::new(1, 2),
            min_quantity: Decimal::new(1, 2),
            min_notional: Decimal::from(5),
        };
        assert_eq!(
            minimum_order_notional(market),
            Some(Decimal::new(195_243, 4))
        );
        assert_eq!(
            minimum_order_notional(StrategistMarketInput {
                min_notional: Decimal::from(20),
                ..market
            }),
            Some(Decimal::new(390_486, 4))
        );
        assert_eq!(
            minimum_order_notional(StrategistMarketInput {
                min_quantity: Decimal::new(25, 3),
                ..market
            }),
            Some(Decimal::new(585_729, 4))
        );
        assert!(
            minimum_order_notional(StrategistMarketInput {
                max_quantity: None,
                last_price: Decimal::ZERO,
                ..market
            })
            .is_none()
        );
        assert!(
            minimum_order_notional(StrategistMarketInput {
                lot_size: Decimal::ZERO,
                ..market
            })
            .is_none()
        );
    }

    #[test]
    fn pair_minimum_uses_execution_reference_and_per_leg_capacity() {
        let long = StrategistMarketInput {
            max_quantity: None,
            last_price: Decimal::new(44, 4),
            lot_size: Decimal::TEN,
            min_quantity: Decimal::TEN,
            min_notional: Decimal::from(5),
        };
        let short = StrategistMarketInput {
            max_quantity: None,
            last_price: Decimal::new(4408, 6),
            ..long
        };
        for (kind, reference) in [
            (arb_domain::PairMarketKind::Contract, short.last_price),
            (arb_domain::PairMarketKind::Spot, long.last_price),
        ] {
            let minimum = minimum_pair_order_notional(long, short, Decimal::ONE, kind).unwrap();
            assert_eq!(
                astro_opening_capacity(minimum, reference, Decimal::ZERO),
                Decimal::from(1140)
            );
            assert!(minimum < Decimal::from(6));
        }
    }

    #[test]
    fn market_minimum_blocks_too_small_position_budget_after_lot_rounding() {
        let bbo = PairNotionalBbo {
            long_price: Decimal::new(44, 4),
            short_price: Decimal::new(4408, 6),
            long_size: Decimal::from(100_000),
            short_size: Decimal::from(100_000),
        };
        let minimum = Decimal::from(1140);
        for (budget, expected_quantity) in [
            (Decimal::from(6), Decimal::ZERO),
            (Decimal::new(1_005_024, 5), minimum),
        ] {
            let settings = HedgingNotionalExecutionSettings {
                max_position_notional: budget,
            };
            let size = amount_order_size(
                settings,
                bbo,
                Decimal::TEN,
                minimum,
                None,
                true,
                Decimal::ZERO,
            )
            .unwrap();
            assert_eq!(size.quantity, expected_quantity);
            assert!(size.selected_notional <= budget);
            assert!(size.quantity * bbo.long_price <= budget / Decimal::TWO);
            assert!(size.quantity * bbo.short_price <= budget / Decimal::TWO);
            assert_eq!(
                amount_order_size(
                    settings,
                    bbo,
                    Decimal::TEN,
                    minimum,
                    None,
                    true,
                    minimum - Decimal::TEN
                )
                .unwrap()
                .quantity,
                Decimal::ZERO
            );
        }
    }
    use arb_domain::{
        FormulaVariable, Hedging, HedgingLeg, MANUAL_STRATEGY_ID, MarketFrame, MarketType, PairId,
        StoredHedging, Venue, manual_strategy,
    };
    use std::collections::HashSet;

    fn stored(quantity: Decimal, written_notional: Option<Decimal>) -> StoredHedging {
        StoredHedging {
            hedging: Hedging {
                id: "btc".into(),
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
                quantity,
                status: HedgingStatus::Running,
                strategy: MANUAL_STRATEGY_ID.into(),
                params: vec![Some(Decimal::from(20_u32))],
                position_ladder: None,
                created_at_ns: 1,
            },
            display_name: "BTC 对冲".into(),
            keyword: "btc".into(),
            written_notional,
        }
    }

    fn market(price: i64) -> StrategistMarketInput {
        StrategistMarketInput {
            max_quantity: None,
            last_price: Decimal::from(price),
            lot_size: Decimal::new(1, 3),
            min_quantity: Decimal::ZERO,
            min_notional: Decimal::from(5_u32),
        }
    }

    fn manual_context(notional: Decimal) -> FormulaContext {
        FormulaContext::new().with(FormulaVariable::Param(0), Some(notional))
    }

    #[tokio::test]
    async fn context_applies_arbitern_scaling_and_keeps_latest_values() {
        let pair_id = PairId(7);
        let store = crate::TickStore::new();
        store.reset(HashSet::from([pair_id])).await;
        store
            .apply(
                MarketFrame::new(
                    pair_id,
                    None,
                    100,
                    0,
                    [
                        (TickType::LastPrice, Decimal::from(100_u32)),
                        (TickType::MarkPrice, Decimal::from(100_u32)),
                        (TickType::BaseVolume, Decimal::from(20_u32)),
                        (TickType::QuoteVolume, Decimal::from(2_000_u32)),
                    ],
                )
                .unwrap(),
            )
            .await;
        store
            .apply(
                MarketFrame::new(
                    pair_id,
                    None,
                    100,
                    0,
                    [
                        (TickType::FundingRateNext, Decimal::new(1, 4)),
                        (TickType::PremiumIndex, Decimal::new(2, 4)),
                    ],
                )
                .unwrap(),
            )
            .await;
        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        let formula = NumericFormula::parse(
            "short.last_price + short.base_volume + short.quote_volume + short.quantity + short.notional + short.liq_risk + time.now + #0",
        )
        .unwrap();
        let input = FormulaRuntimeInput {
            now_ns: 100,
            now_ms: Decimal::ONE,
            scale: Decimal::from(2_u32),
            price_fx: Decimal::ONE,
            params: &[Some(Decimal::from(3_u32))],
            long: FormulaLegInput {
                market: None,
                position_quantity: None,
                liquidation_price: None,
                account_liquidation_probability: None,
            },
            short: FormulaLegInput {
                market: Some(&snapshot),
                position_quantity: Some(Decimal::from(-2_i32)),
                liquidation_price: Some(Decimal::from(80_u32)),
                account_liquidation_probability: None,
            },
        };
        let context = build_formula_context(&formula.variables(), input);
        assert_eq!(
            formula.evaluate(&context),
            Ok(Some(Decimal::new(20_138, 1)))
        );

        let stale = build_formula_context(
            &formula.variables(),
            FormulaRuntimeInput {
                now_ns: 100 + 90_000_000_001,
                ..input
            },
        );
        assert_eq!(formula.evaluate(&stale), formula.evaluate(&context));

        let rates = NumericFormula::parse("short.funding_rate_next + short.premium_index").unwrap();
        for (age, expected) in [
            (30_000_000_000, Some(Decimal::new(3, 4))),
            (90_000_000_000, Some(Decimal::new(3, 4))),
            (90_000_000_001, Some(Decimal::new(3, 4))),
            (3_600_000_000_000, Some(Decimal::new(3, 4))),
        ] {
            let context = build_formula_context(
                &rates.variables(),
                FormulaRuntimeInput {
                    now_ns: 100 + age,
                    ..input
                },
            );
            assert_eq!(rates.evaluate(&context), Ok(expected));
        }
    }

    #[tokio::test]
    async fn unavailable_ticker_and_liquidation_concepts_remain_null_for_fallbacks() {
        let pair_id = PairId(8);
        let store = crate::TickStore::new();
        store.reset(HashSet::from([pair_id])).await;
        store
            .apply(
                MarketFrame::new(
                    pair_id,
                    None,
                    100,
                    0,
                    [(TickType::LastPrice, Decimal::from(100_u32))],
                )
                .unwrap(),
            )
            .await;
        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        let formula =
            NumericFormula::parse("(long.mark_price ?? long.last_price) + (long.liq_risk ?? 0)")
                .unwrap();
        let context = build_formula_context(
            &formula.variables(),
            FormulaRuntimeInput {
                now_ns: 100,
                now_ms: Decimal::ZERO,
                scale: Decimal::ONE,
                price_fx: Decimal::ONE,
                params: &[],
                long: FormulaLegInput {
                    market: Some(&snapshot),
                    position_quantity: Some(Decimal::ZERO),
                    liquidation_price: None,
                    account_liquidation_probability: None,
                },
                short: FormulaLegInput {
                    market: None,
                    position_quantity: None,
                    liquidation_price: None,
                    account_liquidation_probability: None,
                },
            },
        );
        assert_eq!(formula.evaluate(&context), Ok(Some(Decimal::from(100_u32))));
    }

    #[test]
    fn computes_the_exact_common_lot_in_long_leg_units() {
        assert_eq!(
            common_lot_step(Decimal::new(1, 3), Decimal::new(1, 2), Decimal::new(1, 1)),
            Some(Decimal::new(1, 1))
        );
        assert_eq!(
            common_lot_step(
                Decimal::new(1, 3),
                Decimal::new(1, 2),
                Decimal::from(10_u32)
            ),
            Some(Decimal::new(1, 3))
        );
    }

    #[test]
    fn derives_executable_and_price_drift_steps() {
        assert_eq!(
            strategist_steps(
                market(100),
                market(100),
                Decimal::ONE,
                Decimal::from(20_u32),
                Decimal::new(1, 3)
            ),
            Some(StrategistSteps {
                executable: Decimal::new(5, 2),
                drift: Decimal::new(2, 1),
            })
        );
    }

    fn amount_settings() -> HedgingNotionalExecutionSettings {
        HedgingNotionalExecutionSettings {
            max_position_notional: Decimal::from(2_000_u32),
        }
    }

    #[test]
    fn amount_sizing_uses_market_minimum_and_thinner_depth_without_a_batch_ceiling() {
        for (depth, expected) in [
            (1, 5),
            (5, 5),
            (14, 10),
            (24, 20),
            (25, 25),
            (30, 30),
            (300, 300),
        ] {
            let sized = amount_order_size(
                amount_settings(),
                PairNotionalBbo {
                    long_price: Decimal::TEN,
                    short_price: Decimal::from(9),
                    long_size: Decimal::from(1000),
                    short_size: Decimal::from(depth),
                },
                Decimal::ONE,
                Decimal::from(5),
                None,
                false,
                Decimal::ZERO,
            )
            .unwrap();
            assert_eq!(sized.quantity, Decimal::from(expected));
            assert_eq!(sized.selected_notional, Decimal::from(expected * 20));
        }
        assert_eq!(bbo_order_quantity(Decimal::ZERO, Decimal::ONE), None);
        assert_eq!(bbo_order_quantity(Decimal::ONE, Decimal::ZERO), None);
    }

    #[test]
    fn amount_sizing_keeps_cash_and_remaining_position_caps_only_for_opening() {
        let bbo = PairNotionalBbo {
            long_price: Decimal::TEN,
            short_price: Decimal::from(9),
            long_size: Decimal::from(100),
            short_size: Decimal::from(100),
        };
        for (cash, current, opening, expected) in [
            (None, 0, true, 100),
            (Some(300), 0, true, 15),
            (Some(99), 0, true, 0),
            (None, 90, true, 10),
            (None, 96, true, 0),
            (Some(0), 96, false, 100),
        ] {
            let sized = amount_order_size(
                amount_settings(),
                bbo,
                Decimal::ONE,
                Decimal::from(5),
                cash.map(Decimal::from),
                opening,
                Decimal::from(current),
            )
            .unwrap();
            assert_eq!(sized.quantity, Decimal::from(expected));
            assert_eq!(sized.selected_notional, Decimal::from(expected * 20));
        }
    }

    #[test]
    fn maximum_position_amount_uses_the_more_expensive_opening_price() {
        assert_eq!(
            amount_position_quantity(
                amount_settings(),
                PairNotionalBbo {
                    long_price: Decimal::from(10_u32),
                    long_size: Decimal::ONE,
                    short_price: Decimal::from(8_u32),
                    short_size: Decimal::ONE,
                },
                Decimal::from(3_u32),
            ),
            Some(Decimal::from(99_u32))
        );
    }

    #[test]
    fn strategy_change_uses_strict_executable_step_and_truncates_to_lot() {
        let strategy = manual_strategy();
        assert_eq!(
            decide_hedging_target(
                &stored(Decimal::ZERO, None),
                &strategy,
                &manual_context(Decimal::from(10_u32)),
                market(100),
                market(100),
            ),
            StrategistDecision::NoChange
        );
        assert_eq!(
            decide_hedging_target(
                &stored(Decimal::ZERO, None),
                &strategy,
                &manual_context(Decimal::new(203, 1)),
                market(100),
                market(100),
            ),
            StrategistDecision::Update {
                cause: AdjustmentCause::Strategy,
                notional: Decimal::new(203, 1),
                quantity: Decimal::new(101, 3),
                expression: "20.3".into(),
            }
        );
    }

    #[test]
    fn prepared_formula_preserves_the_existing_strategy_decision() {
        let strategy = manual_strategy();
        let formula = NumericFormula::parse(&strategy.expression).unwrap();
        let hedging = stored(Decimal::ZERO, None);
        let context = manual_context(Decimal::new(203, 1));
        assert_eq!(
            decide_prepared_hedging_target(
                &hedging,
                &strategy.id,
                &formula,
                &context,
                market(100),
                market(100),
            ),
            decide_hedging_target(&hedging, &strategy, &context, market(100), market(100),)
        );
    }

    #[test]
    fn unchanged_notional_uses_the_larger_price_drift_step() {
        let strategy = manual_strategy();
        let hedging = stored(Decimal::from(20_u32), Some(Decimal::from(100_u32)));
        assert_eq!(
            decide_hedging_target(
                &hedging,
                &strategy,
                &manual_context(Decimal::from(100_u32)),
                market(2),
                market(2),
            ),
            StrategistDecision::Update {
                cause: AdjustmentCause::Price,
                notional: Decimal::from(100_u32),
                quantity: Decimal::from(25_u32),
                expression: "100".into(),
            }
        );
    }

    #[test]
    fn zero_is_immediate_while_null_and_negative_preserve_the_current_target() {
        let strategy = manual_strategy();
        assert_eq!(
            decide_hedging_target(
                &stored(Decimal::ONE, Some(Decimal::from(20_u32))),
                &strategy,
                &manual_context(Decimal::ZERO),
                market(100),
                market(100),
            ),
            StrategistDecision::Update {
                cause: AdjustmentCause::Strategy,
                notional: Decimal::ZERO,
                quantity: Decimal::ZERO,
                expression: "0".into(),
            }
        );

        let mut null_strategy = strategy.clone();
        null_strategy.expression = "null".into();
        null_strategy.params.clear();
        let null_decision = decide_hedging_target(
            &stored(Decimal::ONE, None),
            &null_strategy,
            &FormulaContext::new(),
            market(100),
            market(100),
        );
        assert!(matches!(
            null_decision,
            StrategistDecision::Preserve {
                publish_alert: true,
                ..
            }
        ));
        let mut negative = null_strategy;
        negative.expression = "-1".into();
        let negative_decision = decide_hedging_target(
            &stored(Decimal::ONE, None),
            &negative,
            &FormulaContext::new(),
            market(100),
            market(100),
        );
        assert!(matches!(
            negative_decision,
            StrategistDecision::Preserve {
                publish_alert: true,
                ..
            }
        ));
    }
}
