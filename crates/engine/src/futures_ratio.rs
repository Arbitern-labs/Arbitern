//! 期汇的价格信号、默认成本差/自定义价值比定量和动作内尾仓规划。
//!
//! 输入为配置、BBO、权威持仓均价与交易规则，输出本批两腿独立数量。数量块按参考均价刷新，
//! 缓存数量块必须继续满足当前交易所最低量；
//! 开仓按默认成本差或自定义价值比定量，自定义最小块选定后复查逐腿容量；平仓的非零阶梯保留额禁止尾仓扩大。
//! 订单确认、锁、账户 I/O 和持久化不属于此处。

use arb_domain::{FuturesRatioConfig, HedgingNotionalExecutionSettings};
use rust_decimal::Decimal;

use crate::{
    PairNotionalBbo, StrategistMarketInput, minimum_order_quantity,
    position_ladder::{cap_close_notional, partial_close_notional},
    spread_math::symmetric_spread_bps,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FuturesRatioQuotes {
    pub open_ratio: Decimal,
    pub close_ratio: Decimal,
    pub open_spread_bps: Option<Decimal>,
    pub close_spread_bps: Option<Decimal>,
}

/// Per-side quantity range refresh: strategy blocks are distinct from the exchange quantity step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RatioQuantityRange {
    pub reference_price: Decimal,
    pub minimum: Decimal,
    pub maximum: Decimal,
    step: Decimal,
    min_notional: Decimal,
    max_notional: Decimal,
    max_quantity: Option<Decimal>,
}

impl RatioQuantityRange {
    /// Existing entry average wins over the current midpoint. Refresh above a 10% change or
    /// when configuration/lot changes or the cached minimum no longer meets current exchange
    /// filters; exact Decimal arithmetic avoids floating-point epsilon tolerances.
    #[must_use]
    pub fn refresh(
        previous: Option<Self>,
        reference_price: Decimal,
        market: StrategistMarketInput,
        min_notional: Decimal,
        max_notional: Decimal,
    ) -> Option<Self> {
        if reference_price <= Decimal::ZERO
            || market.lot_size <= Decimal::ZERO
            || min_notional <= Decimal::ZERO
            || max_notional < min_notional
        {
            return None;
        }
        let market_minimum = minimum_order_quantity(StrategistMarketInput {
            max_quantity: None,
            last_price: reference_price,
            ..market
        })?;
        if let Some(previous) = previous
            && previous.step == market.lot_size
            && previous.min_notional == min_notional
            && previous.max_notional == max_notional
            && previous.max_quantity == market.max_quantity
            && previous.minimum >= market_minimum
            && (previous.reference_price - reference_price).abs()
                <= previous.reference_price.min(reference_price) / Decimal::TEN
        {
            return Some(previous);
        }
        // The bytecode increments whole steps while notional <= minNotional (strictly above).
        let minimum = ((min_notional / reference_price / market.lot_size).floor() + Decimal::ONE)
            * market.lot_size;
        let minimum = minimum.max(market_minimum);
        let maximum = (max_notional / reference_price / minimum)
            .floor()
            .max(Decimal::ONE)
            * minimum;
        let maximum = market.max_quantity.map_or(maximum, |cap| {
            maximum.min((cap / market.lot_size).floor() * market.lot_size)
        });
        if maximum <= Decimal::ZERO {
            return None;
        }
        let minimum = minimum.min(maximum);
        Some(Self {
            reference_price,
            minimum,
            maximum,
            step: market.lot_size,
            min_notional,
            max_notional,
            max_quantity: market.max_quantity,
        })
    }

    #[must_use]
    pub fn depth_quantity(self, depth: Decimal) -> Option<Decimal> {
        crate::bbo_order_quantity(depth, self.minimum).map(|q| q.min(self.maximum))
    }

    fn floor(self, quantity: Decimal) -> Decimal {
        (quantity.max(Decimal::ZERO) / self.step).floor() * self.step
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FuturesRatioBatchInput {
    pub bbo: PairNotionalBbo,
    pub long_quantity: Decimal,
    pub short_quantity: Decimal,
    pub long_cost_price: Decimal,
    pub short_cost_price: Decimal,
    pub long_range: RatioQuantityRange,
    pub short_range: RatioQuantityRange,
    pub position_limit: Decimal,
    pub reduce_notional: Option<Decimal>,
    pub position_rate: Option<Decimal>,
    pub value_ratio: Decimal,
    pub cold: bool,
}

impl FuturesRatioBatchInput {
    /// Only the default, sufficient-position close branch uses the cached starting ratio.
    /// The early small-position branch must not initialize it.
    #[must_use]
    pub fn closing_rate(self) -> Option<Decimal> {
        if !self.valid()
            || self.value_ratio != Decimal::ONE
            || self.long_quantity < self.long_range.depth_quantity(self.bbo.long_size)?
            || self.short_quantity < self.short_range.depth_quantity(self.bbo.short_size)?
        {
            return None;
        }
        self.position_rate
            .filter(|r| *r > Decimal::ZERO)
            .or_else(|| self.long_quantity.checked_div(self.short_quantity))
    }

    fn valid(self) -> bool {
        FuturesRatioConfig::is_supported_position_value_ratio(self.value_ratio)
            && self.bbo.long_price > Decimal::ZERO
            && self.bbo.short_price > Decimal::ZERO
            && self.long_quantity >= Decimal::ZERO
            && self.short_quantity >= Decimal::ZERO
            && self.long_cost_price > Decimal::ZERO
            && self.short_cost_price > Decimal::ZERO
    }

    fn cost_delta(self) -> Decimal {
        self.long_quantity * self.long_cost_price - self.short_quantity * self.short_cost_price
    }

    fn rounded(self, long: Decimal, short: Decimal) -> Option<(Decimal, Decimal)> {
        let long = self.long_range.floor(long);
        let short = self.short_range.floor(short);
        (long > Decimal::ZERO && short > Decimal::ZERO).then_some((long, short))
    }

    fn close_limit(self) -> Option<Decimal> {
        partial_close_notional(
            self.reduce_notional,
            (self.long_quantity, self.short_quantity),
            (self.long_cost_price, self.short_cost_price),
        )
    }

    fn rounded_close(self, long: Decimal, short: Decimal) -> Option<(Decimal, Decimal)> {
        let (long, short) = cap_close_notional(
            (long, short),
            (self.long_cost_price, self.short_cost_price),
            self.close_limit(),
        );
        self.rounded(long, short)
    }
}

/// FR opening, with per-leg capacity checked before the shared strict prepare.
/// Remaining capacity is only an opening ceiling, never a command to reduce existing holdings.
#[must_use]
pub fn futures_ratio_open_batch(input: FuturesRatioBatchInput) -> Option<(Decimal, Decimal)> {
    if !input.valid() || input.position_limit <= Decimal::new(618, 3) {
        return None;
    }
    if input.value_ratio != Decimal::ONE {
        return ratio_open_batch(&input);
    }
    let a = input.bbo.long_price;
    let b = input.bbo.short_price;
    let available_a = crate::card_opening_capacity(
        input.position_limit,
        input.long_cost_price,
        input.long_quantity,
    );
    let available_b = crate::card_opening_capacity(
        input.position_limit,
        input.short_cost_price,
        input.short_quantity,
    );
    let checked = |range: RatioQuantityRange, depth, available| {
        let q = if input.cold {
            range.minimum
        } else {
            range.depth_quantity(depth)?
        };
        let q = if q > available { range.minimum } else { q };
        (q <= available).then_some(q)
    };
    let qa = checked(input.long_range, input.bbo.long_size, available_a)?;
    let qb = checked(input.short_range, input.bbo.short_size, available_b)?;
    let delta = input.cost_delta();
    let value = (qa * a)
        .min(qb * b)
        .max(input.long_range.minimum * a)
        .max(input.short_range.minimum * b)
        + Decimal::new(618, 3);
    input.rounded(
        (value - delta.min(Decimal::ZERO)) / a,
        (value + delta.max(Decimal::ZERO)) / b,
    )
}

/// FR closing. Any enlarged tail is part of this explicit close batch, before prepare;
/// the generic leg planner still cannot increase these quantities or cross the batch endpoint.
/// Positive ladder retention takes precedence over tail expansion and cost correction.
#[must_use]
pub fn futures_ratio_close_batch(input: FuturesRatioBatchInput) -> Option<(Decimal, Decimal)> {
    if !input.valid() || input.long_quantity.is_zero() || input.short_quantity.is_zero() {
        return None;
    }
    if input.value_ratio != Decimal::ONE {
        return ratio_close_batch(&input);
    }
    let (a, b) = (input.long_quantity, input.short_quantity);
    let (pa, pb) = (input.bbo.long_price, input.bbo.short_price);
    let mut qa = input.long_range.depth_quantity(input.bbo.long_size)?;
    let mut qb = input.short_range.depth_quantity(input.bbo.short_size)?;
    if a < qa || b < qb {
        if input.close_limit().is_some() {
            return input.rounded_close(qa.min(a), qb.min(b));
        }
        if a < qa {
            qa = a;
            qb = if (b - qb).abs() < input.short_range.maximum {
                b
            } else {
                b.min(qb)
            };
        } else {
            qa = if (a - qa).abs() < input.long_range.maximum {
                a
            } else {
                a.min(qa)
            };
            qb = b;
        }
        return input.rounded(qa, qb);
    }
    let mut delta = input.cost_delta();
    let minimum = (input.long_range.minimum * pa).max(input.short_range.minimum * pb);
    let mut value = (qa * pa).min(qb * pb).max(minimum);
    if let Some(reduce) = input.reduce_notional {
        value = value.min(reduce.max(minimum));
    }
    if value > a * pa {
        value = a * pa;
        delta = Decimal::ZERO;
    }
    if value > b * pb {
        value = b * pb;
        delta = Decimal::ZERO;
    }
    qa = value / pa;
    qb = value / pb;
    let ratio = input.closing_rate()?;
    if !delta.is_zero() {
        if ratio > Decimal::ONE {
            qa = qb * ratio + delta / pa;
            if qa < input.long_range.minimum {
                qa = input.long_range.minimum;
                qb = (value - delta) / pb;
            }
        } else {
            qb = qa / ratio - delta / pb;
            if qb < input.short_range.minimum {
                qb = input.short_range.minimum;
                qa = (value + delta) / pa;
            }
        }
    }
    let rem_a = a - qa;
    let rem_b = b - qb;
    if input.close_limit().is_none() && rem_a < Decimal::TWO * input.long_range.minimum {
        qa = a;
        if rem_b * pb < Decimal::from(150) || rem_b < input.short_range.maximum {
            qb = b;
        }
    }
    if input.close_limit().is_none() && rem_b < Decimal::TWO * input.short_range.minimum {
        qb = b;
        if rem_a * pa < Decimal::from(150) || rem_a < input.long_range.maximum {
            qa = a;
        }
    }
    input.rounded_close(qa.min(a), qb.min(b))
}

/// Computes target leg values and ratio open quantities, expressed in the larger leg's value
/// units. A planned zero leg may be replaced by one minimum block when that single leg strictly
/// improves the current value-ratio error.
fn ratio_open_batch(input: &FuturesRatioBatchInput) -> Option<(Decimal, Decimal)> {
    let sa = input.value_ratio.min(Decimal::ONE);
    let sb = (Decimal::ONE / input.value_ratio).min(Decimal::ONE);
    let pa = input.bbo.long_price;
    let pb = input.bbo.short_price;
    let va = input.long_quantity * input.long_cost_price;
    let vb = input.short_quantity * input.short_cost_price;
    let qa = if input.cold {
        input.long_range.minimum
    } else {
        input.long_range.depth_quantity(input.bbo.long_size)?
    };
    let qb = if input.cold {
        input.short_range.minimum
    } else {
        input.short_range.depth_quantity(input.bbo.short_size)?
    };
    let minimum = (input.long_range.minimum * pa / sa).max(input.short_range.minimum * pb / sb);
    let increment = minimum.max((qa * pa / sa).min(qb * pb / sb));
    let next = (va / sa).max(vb / sb) + increment;
    let next = next.min((input.position_limit - Decimal::new(618, 3)).max(Decimal::ZERO));
    let qa = to_step_quantity(input.long_range, (next * sa - va).max(Decimal::ZERO) / pa);
    let qb = to_step_quantity(input.short_range, (next * sb - vb).max(Decimal::ZERO) / pb);
    let (qa, qb) = select_ratio_open_quantities(
        input.value_ratio,
        va,
        vb,
        qa,
        qb,
        input.long_range,
        input.short_range,
        pa,
        pb,
    )?;
    // refreshSideQty applies the ratio after reserving 0.618 from the larger-leg limit.
    // A minimum block may improve the ratio while exceeding that leg's remaining capacity.
    (qa <= crate::card_opening_capacity(
        input.position_limit,
        input.long_cost_price / sa,
        input.long_quantity,
    ) && qb
        <= crate::card_opening_capacity(
            input.position_limit,
            input.short_cost_price / sb,
            input.short_quantity,
        ))
    .then_some((qa, qb))
}

fn to_step_quantity(range: RatioQuantityRange, amount: Decimal) -> Decimal {
    let quantity = range.floor(amount);
    if quantity >= range.minimum {
        quantity
    } else {
        Decimal::ZERO
    }
}

#[allow(clippy::too_many_arguments)]
fn select_ratio_open_quantities(
    ratio: Decimal,
    a_value: Decimal,
    b_value: Decimal,
    a_quantity: Decimal,
    b_quantity: Decimal,
    a_range: RatioQuantityRange,
    b_range: RatioQuantityRange,
    a_price: Decimal,
    b_price: Decimal,
) -> Option<(Decimal, Decimal)> {
    if a_quantity > Decimal::ZERO && b_quantity > Decimal::ZERO {
        return Some((a_quantity, b_quantity));
    }

    let current_error = (a_value - ratio * b_value).abs();
    let mut best: Option<(Decimal, Decimal, Decimal)> = None;
    let mut consider = |a_order_quantity: Decimal, b_order_quantity: Decimal| {
        if !single_open_order_improves_ratio(
            ratio,
            a_value,
            b_value,
            a_order_quantity * a_price,
            b_order_quantity * b_price,
        ) {
            return;
        }
        let error = (a_value + a_order_quantity * a_price
            - ratio * (b_value + b_order_quantity * b_price))
            .abs();
        if best.is_none_or(|(_, _, best_error)| error < best_error) {
            best = Some((a_order_quantity, b_order_quantity, error));
        }
    };

    if a_quantity > Decimal::ZERO {
        consider(a_quantity, Decimal::ZERO);
    }
    if b_quantity > Decimal::ZERO {
        consider(Decimal::ZERO, b_quantity);
    }
    if a_quantity <= Decimal::ZERO {
        consider(a_range.minimum, Decimal::ZERO);
    }
    if b_quantity <= Decimal::ZERO {
        consider(Decimal::ZERO, b_range.minimum);
    }

    best.filter(|(_, _, error)| *error < current_error)
        .map(|(a_quantity, b_quantity, _)| (a_quantity, b_quantity))
}

fn single_open_order_improves_ratio(
    ratio: Decimal,
    a_value: Decimal,
    b_value: Decimal,
    a_order_value: Decimal,
    b_order_value: Decimal,
) -> bool {
    let current_error = (a_value - ratio * b_value).abs();
    let next_error = (a_value + a_order_value - ratio * (b_value + b_order_value)).abs();
    next_error < current_error
}

/// Custom ratios close the current two holdings by the same fraction, independent of cost
/// imbalance. A positive retained tier stays binding; full close may merge both small tails.
fn ratio_close_batch(input: &FuturesRatioBatchInput) -> Option<(Decimal, Decimal)> {
    let (a, b) = (input.long_quantity, input.short_quantity);
    let mut rate = (input.long_range.depth_quantity(input.bbo.long_size)? / a)
        .min(input.short_range.depth_quantity(input.bbo.short_size)? / b)
        .min(Decimal::ONE);
    if let Some(limit) = input.reduce_notional {
        rate = rate.min(limit / (a * input.bbo.long_price).max(b * input.bbo.short_price));
    } else {
        let minimum = (input.long_range.minimum / a).max(input.short_range.minimum / b);
        if minimum <= Decimal::ONE {
            rate = rate.max(minimum);
        }
    }
    if rate <= Decimal::ZERO {
        return None;
    }
    if rate >= Decimal::ONE {
        return input.rounded_close(a, b);
    }
    let (qa, qb) = input.rounded_close(a * rate, b * rate)?;
    // A finite retained tier may approve less than an opening block. Native closing minima
    // (including reduce-only notional exemptions) are enforced by the shared leg planner.
    if input.close_limit().is_none()
        && (qa < input.long_range.minimum || qb < input.short_range.minimum)
    {
        return None;
    }
    if input.close_limit().is_none()
        && a - qa < Decimal::TWO * input.long_range.minimum
        && b - qb < Decimal::TWO * input.short_range.minimum
    {
        return input.rounded(a, b);
    }
    Some((qa, qb))
}

/// Buy A at ask / sell B at bid to enter; sell A at bid / buy B at ask to exit.
#[must_use]
pub fn futures_ratio_quotes(
    long_bid: Decimal,
    long_ask: Decimal,
    short_bid: Decimal,
    short_ask: Decimal,
    regression: Option<Decimal>,
) -> Option<FuturesRatioQuotes> {
    if long_bid <= Decimal::ZERO
        || short_bid <= Decimal::ZERO
        || long_ask < long_bid
        || short_ask < short_bid
    {
        return None;
    }
    let open_ratio = long_ask.checked_div(short_bid)?;
    let close_ratio = long_bid.checked_div(short_ask)?;
    Some(FuturesRatioQuotes {
        open_ratio,
        close_ratio,
        open_spread_bps: regression.and_then(|base| symmetric_spread_bps(base, open_ratio)),
        close_spread_bps: regression.and_then(|base| symmetric_spread_bps(base, close_ratio)),
    })
}

/// Adapt a larger-leg budget to the existing two-halves amount calculator. Both synthetic prices
/// equal the more valuable leg per long quantity; depth remains in normalized long units.
#[must_use]
pub fn futures_ratio_amount_input(
    settings: HedgingNotionalExecutionSettings,
    bbo: PairNotionalBbo,
    scale: Decimal,
) -> Option<(HedgingNotionalExecutionSettings, PairNotionalBbo)> {
    if scale <= Decimal::ZERO {
        return None;
    }
    let price = bbo.long_price.max(bbo.short_price.checked_mul(scale)?);
    Some((
        HedgingNotionalExecutionSettings {
            max_position_notional: settings.max_position_notional.checked_mul(Decimal::TWO)?,
        },
        PairNotionalBbo {
            long_price: price,
            short_price: price,
            long_size: bbo.long_size,
            short_size: bbo.short_size.checked_div(scale)?,
        },
    ))
}

/// Minimum larger-leg amount with independent market lots. An arbitrary price-derived scale
/// cannot use the exact common lot lattice: it can otherwise require an enormous order.
#[must_use]
pub fn minimum_futures_ratio_order_notional(
    long: StrategistMarketInput,
    short: StrategistMarketInput,
    value_ratio: Decimal,
) -> Option<Decimal> {
    if value_ratio <= Decimal::ZERO {
        return None;
    }
    let scale = long
        .last_price
        .checked_div(short.last_price)?
        .checked_div(value_ratio)?;
    minimum_futures_ratio_order_quantity(long, short, scale)?
        .checked_mul(long.last_price.max(short.last_price.checked_mul(scale)?))
}

/// Minimum long-unit batch for an explicit ratio in legacy target sizing and the REST preview.
#[must_use]
pub fn minimum_futures_ratio_order_quantity(
    long: StrategistMarketInput,
    short: StrategistMarketInput,
    scale: Decimal,
) -> Option<Decimal> {
    if scale <= Decimal::ZERO {
        return None;
    }
    let long_min = minimum_order_quantity(long)?;
    let short_min = minimum_order_quantity(short)?;
    let ceil =
        |quantity: Decimal, step: Decimal| quantity.checked_div(step)?.ceil().checked_mul(step);
    let required = long_min.max(short_min.checked_div(scale)?);
    let quantity = if long.lot_size.checked_mul(scale)? >= short.lot_size {
        ceil(required, long.lot_size)?
    } else {
        // The amount calculator first floors long units; budget enough long lots to retain the
        // coarser short lot after both execution roundings.
        let short_quantity = ceil(required.checked_mul(scale)?, short.lot_size)?;
        ceil(short_quantity.checked_div(scale)?, long.lot_size)?
    };
    Some(quantity)
}

/// Round the coarser normalized leg first, then the finer leg. Both residuals stay below their
/// own lot, so ordinary lot rounding does not manufacture an executable single-leg repair.
#[must_use]
pub fn futures_ratio_order_quantities(
    maximum_long: Decimal,
    scale: Decimal,
    long_step: Decimal,
    short_step: Decimal,
) -> Option<(Decimal, Decimal)> {
    if maximum_long < Decimal::ZERO
        || scale <= Decimal::ZERO
        || long_step <= Decimal::ZERO
        || short_step <= Decimal::ZERO
    {
        return None;
    }
    let floor =
        |quantity: Decimal, step: Decimal| quantity.checked_div(step)?.floor().checked_mul(step);
    if long_step.checked_mul(scale)? >= short_step {
        let long = floor(maximum_long, long_step)?;
        Some((long, floor(long.checked_mul(scale)?, short_step)?))
    } else {
        let short = floor(maximum_long.checked_mul(scale)?, short_step)?;
        Some((floor(short.checked_div(scale)?, long_step)?, short))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount_position_quantity;
    use arb_domain::FuturesRatioConfig;

    #[test]
    fn ratio_signal_and_two_to_one_value_budget_use_distinct_units() {
        let config = FuturesRatioConfig {
            entry_ratio: Decimal::from(40),
            exit_ratio: Decimal::from(42),
            position_value_ratio: Decimal::TWO,
            regression_ratio: Some(Decimal::from(42)),
        };
        let opening = PairNotionalBbo {
            long_price: Decimal::from(4000),
            short_price: Decimal::from(100),
            long_size: Decimal::ONE,
            short_size: Decimal::from(50),
        };
        let scale = opening.long_price / opening.short_price / config.position_value_ratio;
        assert_eq!(scale, Decimal::from(20));
        let (settings, bbo) = futures_ratio_amount_input(
            HedgingNotionalExecutionSettings {
                max_position_notional: Decimal::from(500),
            },
            opening,
            scale,
        )
        .unwrap();
        let quantity = amount_position_quantity(settings, bbo, Decimal::new(1, 3)).unwrap();
        assert_eq!(quantity * opening.long_price, Decimal::from(500));
        assert_eq!(quantity * scale * opening.short_price, Decimal::from(250));
        let quotes = futures_ratio_quotes(
            Decimal::from(4200),
            Decimal::from(4200),
            Decimal::from(100),
            Decimal::from(100),
            config.regression_ratio,
        )
        .unwrap();
        assert_eq!(quotes.open_spread_bps, Some(Decimal::ZERO));
    }

    #[test]
    fn price_ratio_with_repeating_decimals_rounds_the_coarser_leg_first() {
        let scale = Decimal::from(4000) / Decimal::from(90) / Decimal::TWO;
        let (long, short) = futures_ratio_order_quantities(
            Decimal::new(25, 3),
            scale,
            Decimal::new(1, 3),
            Decimal::new(1, 1),
        )
        .unwrap();
        assert_eq!(long, Decimal::new(22, 3));
        assert_eq!(short, Decimal::new(5, 1));
        assert!((long - short / scale).abs() < Decimal::new(1, 3));
        assert!((short - long * scale).abs() < Decimal::new(1, 1));
    }

    #[test]
    fn displayed_minimum_survives_both_lot_roundings_for_either_larger_leg() {
        let a = StrategistMarketInput {
            max_quantity: None,
            last_price: Decimal::from(4000),
            lot_size: Decimal::new(1, 3),
            min_quantity: Decimal::new(1, 3),
            min_notional: Decimal::from(5),
        };
        let b = StrategistMarketInput {
            max_quantity: None,
            last_price: Decimal::from(90),
            lot_size: Decimal::new(1, 1),
            min_quantity: Decimal::new(1, 1),
            min_notional: Decimal::from(5),
        };
        for (long, short) in [(a, b), (b, a)] {
            for value_ratio in [Decimal::TWO, Decimal::new(5, 1)] {
                let scale = long.last_price / short.last_price / value_ratio;
                let amount =
                    minimum_futures_ratio_order_notional(long, short, value_ratio).unwrap();
                let price = long.last_price.max(short.last_price * scale);
                let budget_quantity = (amount / price / long.lot_size).floor() * long.lot_size;
                let (long_q, short_q) = futures_ratio_order_quantities(
                    budget_quantity,
                    scale,
                    long.lot_size,
                    short.lot_size,
                )
                .unwrap();
                assert!(long_q * long.last_price >= crate::minimum_order_notional(long).unwrap());
                assert!(
                    short_q * short.last_price >= crate::minimum_order_notional(short).unwrap()
                );
                let (less_long, less_short) = futures_ratio_order_quantities(
                    budget_quantity - long.lot_size,
                    scale,
                    long.lot_size,
                    short.lot_size,
                )
                .unwrap();
                assert!(
                    less_long * long.last_price < crate::minimum_order_notional(long).unwrap()
                        || less_short * short.last_price
                            < crate::minimum_order_notional(short).unwrap()
                );
            }
        }
    }
}
