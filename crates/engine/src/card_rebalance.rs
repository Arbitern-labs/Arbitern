//! Explicit card rebalance sizing for one selected leg.
//!
//! The planner receives the effective prices selected by the caller (for SR/FR these are the
//! average open prices, falling back to the current monitor price) and returns only the leg and
//! native quantity for one reduce or fill action. Ordinary quantities and prices are normalized
//! by the configured B/A scale before selecting a leg. Order side, reduce-only flags, account checks, pending
//! confirmation and stopped-state clearing remain runtime concerns; one request selects one leg.

use arb_domain::{CardRebalanceMode, EpisodeLeg, PairMarketKind};
use rust_decimal::Decimal;

const UNCAPPED_NOTIONAL: Decimal = Decimal::from_parts(1_000_000_000, 0, 0, false, 0);
const DEFAULT_MAX_NOTIONAL: Decimal = Decimal::from_parts(100, 0, 0, false, 0);

/// The six card strategy families. The explicit family is required because SF/SR and FF/FR
/// share the same two coarse [`PairMarketKind`] values.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum CardRebalancePair {
    Sf,
    Ff,
    Fs,
    Ss,
    Sr,
    Fr,
}

/// Inputs needed for one explicit card rebalance decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardRebalanceInput {
    pub pair: CardRebalancePair,
    pub mode: CardRebalanceMode,
    pub a_kind: PairMarketKind,
    pub b_kind: PairMarketKind,
    pub custom_ratio: bool,
    pub value_ratio: Decimal,
    /// Native B quantity per A quantity; ratio families size each leg independently.
    pub scale: Decimal,
    pub quantities: [Decimal; 2],
    pub prices: [Decimal; 2],
    pub order_prices: [Decimal; 2],
    pub max_notional: Option<Decimal>,
    pub minimum: [Decimal; 2],
    pub step: [Decimal; 2],
    /// Automatic evening moves the whole difference in one order, because a capped order could
    /// leave a remainder too small to trade. It ignores a difference below one minimum block.
    pub exact: bool,
}

/// Return the selected leg and quantity for one explicit card rebalance action.
///
/// `prices` are the effective A/B prices supplied by the runtime. For ordinary modes they are
/// the directional prices used by the source branch. For SR/FR they must be the valuation prices
/// used by the source branch; the exchange adapter may use a separate execution quote afterwards.
#[must_use]
pub fn plan_card_rebalance(input: CardRebalanceInput) -> Option<(EpisodeLeg, Decimal)> {
    if !valid_input(input) || !matches_expected_kinds(input) {
        return None;
    }

    match input.pair {
        CardRebalancePair::Sf
        | CardRebalancePair::Ff
        | CardRebalancePair::Fs
        | CardRebalancePair::Ss => plan_ordinary(input),
        CardRebalancePair::Sr => plan_sr(input),
        CardRebalancePair::Fr => plan_fr(input),
    }
}

fn valid_input(input: CardRebalanceInput) -> bool {
    input.scale > Decimal::ZERO
        && input
            .quantities
            .iter()
            .all(|quantity| *quantity >= Decimal::ZERO)
        && input
            .prices
            .iter()
            .chain(input.order_prices.iter())
            .all(|price| *price > Decimal::ZERO)
        && input
            .minimum
            .iter()
            .all(|minimum| *minimum >= Decimal::ZERO)
        && input.step.iter().all(|step| *step > Decimal::ZERO)
        && (!input.custom_ratio || input.value_ratio > Decimal::ZERO)
}

fn matches_expected_kinds(input: CardRebalanceInput) -> bool {
    let (a, b) = (input.a_kind, input.b_kind);
    match input.pair {
        CardRebalancePair::Sf | CardRebalancePair::Sr => {
            a == PairMarketKind::Spot && b == PairMarketKind::Contract
        }
        CardRebalancePair::Ff | CardRebalancePair::Fr => {
            a == PairMarketKind::Contract && b == PairMarketKind::Contract
        }
        CardRebalancePair::Fs => a == PairMarketKind::Contract && b == PairMarketKind::Spot,
        CardRebalancePair::Ss => a == PairMarketKind::Spot && b == PairMarketKind::Spot,
    }
}

fn max_notional(input: CardRebalanceInput) -> Decimal {
    if input.exact {
        return UNCAPPED_NOTIONAL;
    }
    input
        .max_notional
        .filter(|value| !value.is_zero())
        .unwrap_or(DEFAULT_MAX_NOTIONAL)
}

fn plan_ordinary(input: CardRebalanceInput) -> Option<(EpisodeLeg, Decimal)> {
    let diff = input.quantities[0].checked_sub(input.quantities[1].checked_div(input.scale)?)?;
    if diff.is_zero() {
        return None;
    }

    let positive = diff > Decimal::ZERO;
    let reduce = input.mode == CardRebalanceMode::Reduce;
    let index = usize::from(positive != reduce);
    let scale = if index == 1 {
        input.scale
    } else {
        Decimal::ONE
    };
    let quantity = diff
        .abs()
        .checked_mul(scale)?
        .min(max_notional(input).checked_div(input.order_prices[index])?);
    (quantity > Decimal::ZERO).then_some((leg(index), quantity))
}

fn plan_sr(input: CardRebalanceInput) -> Option<(EpisodeLeg, Decimal)> {
    let a_value = input.quantities[0].checked_mul(input.prices[0])?;
    let b_value = input.quantities[1].checked_mul(input.prices[1])?;
    let difference = a_value.checked_sub(b_value)?;
    if difference.is_zero() {
        return None;
    }

    // V8 TestGreaterThan rA compares rA to the accumulator (B), hence A>B reduces A.
    let excess_index = usize::from(difference < Decimal::ZERO);
    let index = match input.mode {
        CardRebalanceMode::Reduce => excess_index,
        CardRebalanceMode::Fill => 1 - excess_index,
    };
    let mut quantity = difference
        .abs()
        .min(max_notional(input))
        .checked_div(input.order_prices[index])?;
    if input.mode == CardRebalanceMode::Reduce {
        quantity = quantity.min(input.quantities[index]);
    }
    quantity = to_step_quantity(quantity, input.step[index], input.minimum[index]);
    if quantity <= Decimal::ZERO && !input.exact {
        quantity = input.minimum[index];
    }
    (quantity > Decimal::ZERO).then_some((leg(index), quantity))
}

fn plan_fr(input: CardRebalanceInput) -> Option<(EpisodeLeg, Decimal)> {
    let ratio = if input.custom_ratio {
        input.value_ratio
    } else {
        Decimal::ONE
    };
    let a_value = input.quantities[0].checked_mul(input.prices[0])?;
    let b_value = input.quantities[1].checked_mul(input.prices[1])?;
    // V8 `Ldar bValue; Sub aValue` is A-B, just as the custom helper uses A-ratio*B.
    let error = a_value.checked_sub(ratio.checked_mul(b_value)?)?;
    if error.is_zero() {
        return None;
    }

    let cap = if input.custom_ratio {
        max_notional(input).checked_mul(ratio.min(Decimal::ONE))?
    } else {
        max_notional(input)
    };
    let trade_value = error.abs().min(cap);
    let reduce_index = usize::from(error <= Decimal::ZERO);
    let index = match input.mode {
        CardRebalanceMode::Reduce => reduce_index,
        CardRebalanceMode::Fill => 1 - reduce_index,
    };
    let denominator = if index == 1 {
        input.order_prices[1].checked_mul(ratio)?
    } else {
        input.order_prices[0]
    };
    let mut quantity = trade_value.checked_div(denominator)?;
    if input.mode == CardRebalanceMode::Reduce {
        quantity = quantity.min(input.quantities[index]);
    }
    quantity = to_step_quantity(quantity, input.step[index], input.minimum[index]);
    if quantity <= Decimal::ZERO && !input.exact {
        quantity = input.minimum[index];
    }
    (quantity > Decimal::ZERO).then_some((leg(index), quantity))
}

fn to_step_quantity(quantity: Decimal, step: Decimal, minimum: Decimal) -> Decimal {
    if quantity <= Decimal::ZERO || step <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let rounded = (quantity / step).floor() * step;
    if rounded < minimum {
        Decimal::ZERO
    } else {
        rounded
    }
}

const fn leg(index: usize) -> EpisodeLeg {
    if index == 0 {
        EpisodeLeg::Long
    } else {
        EpisodeLeg::Short
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(pair: CardRebalancePair, mode: CardRebalanceMode) -> CardRebalanceInput {
        let (a_kind, b_kind) = match pair {
            CardRebalancePair::Sf | CardRebalancePair::Sr => {
                (PairMarketKind::Spot, PairMarketKind::Contract)
            }
            CardRebalancePair::Ff | CardRebalancePair::Fr => {
                (PairMarketKind::Contract, PairMarketKind::Contract)
            }
            CardRebalancePair::Fs => (PairMarketKind::Contract, PairMarketKind::Spot),
            CardRebalancePair::Ss => (PairMarketKind::Spot, PairMarketKind::Spot),
        };
        CardRebalanceInput {
            pair,
            mode,
            a_kind,
            b_kind,
            custom_ratio: false,
            value_ratio: Decimal::ONE,
            scale: Decimal::ONE,
            quantities: [Decimal::new(8, 0), Decimal::new(3, 0)],
            prices: [Decimal::new(10, 0), Decimal::new(10, 0)],
            order_prices: [Decimal::new(10, 0), Decimal::new(10, 0)],
            max_notional: Some(Decimal::new(100, 0)),
            minimum: [Decimal::new(1, 0), Decimal::new(1, 0)],
            step: [Decimal::ONE, Decimal::ONE],
            exact: false,
        }
    }

    #[test]
    fn ordinary_scale_selects_and_sizes_native_fill_and_reduce_legs() {
        let mut value = input(CardRebalancePair::Ff, CardRebalanceMode::Fill);
        value.scale = Decimal::from(1000);
        value.quantities = [Decimal::TWO, Decimal::from(1000)];
        value.order_prices = [Decimal::from(1000), Decimal::ONE];
        value.max_notional = Some(Decimal::from(1000));
        assert_eq!(
            plan_card_rebalance(value),
            Some((EpisodeLeg::Short, Decimal::from(1000)))
        );
        value.mode = CardRebalanceMode::Reduce;
        assert_eq!(
            plan_card_rebalance(value),
            Some((EpisodeLeg::Long, Decimal::ONE))
        );
    }

    #[test]
    fn ordinary_directions_cover_all_four_market_pairs() {
        for pair in [
            CardRebalancePair::Sf,
            CardRebalancePair::Ff,
            CardRebalancePair::Fs,
            CardRebalancePair::Ss,
        ] {
            assert_eq!(
                plan_card_rebalance(input(pair, CardRebalanceMode::Reduce)),
                Some((EpisodeLeg::Long, Decimal::new(5, 0)))
            );
            assert_eq!(
                plan_card_rebalance(input(pair, CardRebalanceMode::Fill)),
                Some((EpisodeLeg::Short, Decimal::new(5, 0)))
            );
            let mut reverse = input(pair, CardRebalanceMode::Reduce);
            reverse.quantities = [Decimal::new(3, 0), Decimal::new(8, 0)];
            assert_eq!(
                plan_card_rebalance(reverse),
                Some((EpisodeLeg::Short, Decimal::new(5, 0)))
            );
        }
    }

    #[test]
    fn sr_uses_value_direction_and_position_cap() {
        let mut reduce = input(CardRebalancePair::Sr, CardRebalanceMode::Reduce);
        reduce.quantities = [Decimal::new(2, 0), Decimal::new(20, 0)];
        reduce.prices = [Decimal::new(10, 0), Decimal::new(10, 0)];
        assert_eq!(
            plan_card_rebalance(reduce),
            Some((EpisodeLeg::Short, Decimal::new(10, 0)))
        );
        reduce.mode = CardRebalanceMode::Fill;
        assert_eq!(
            plan_card_rebalance(reduce),
            Some((EpisodeLeg::Long, Decimal::new(10, 0)))
        );
    }

    #[test]
    fn fr_custom_ratio_scales_cap_and_b_leg_denominator() {
        let mut fill = input(CardRebalancePair::Fr, CardRebalanceMode::Fill);
        fill.custom_ratio = true;
        fill.value_ratio = Decimal::new(2, 0);
        fill.quantities = [Decimal::new(30, 0), Decimal::new(10, 0)];
        fill.prices = [Decimal::new(10, 0), Decimal::new(10, 0)];
        fill.max_notional = Some(Decimal::new(100, 0));
        fill.step = [Decimal::new(3, 0), Decimal::new(3, 0)];
        fill.minimum = [Decimal::new(3, 0), Decimal::new(3, 0)];
        // A=300, 2*B=200; fill B is 100/(2*10)=5, floored to 3.
        assert_eq!(
            plan_card_rebalance(fill),
            Some((EpisodeLeg::Short, Decimal::new(3, 0)))
        );
    }

    #[test]
    fn default_ratio_rebalance_uses_cost_error_but_directional_order_price_and_fallback() {
        for pair in [CardRebalancePair::Fr, CardRebalancePair::Sr] {
            let mut reduce = input(pair, CardRebalanceMode::Reduce);
            reduce.quantities = [Decimal::from(10), Decimal::ONE];
            reduce.order_prices = [Decimal::from(20), Decimal::from(5)];
            assert_eq!(
                plan_card_rebalance(reduce),
                Some((EpisodeLeg::Long, Decimal::from(4)))
            );
            reduce.step[0] = Decimal::from(6);
            reduce.minimum[0] = Decimal::TWO;
            assert_eq!(
                plan_card_rebalance(reduce),
                Some((EpisodeLeg::Long, Decimal::TWO))
            );
        }
    }

    #[test]
    fn exact_evening_moves_the_whole_difference_and_skips_dust() {
        let mut value = input(CardRebalancePair::Ff, CardRebalanceMode::Fill);
        value.scale = Decimal::ONE;
        value.quantities = [Decimal::from(5), Decimal::from(2)];
        value.order_prices = [Decimal::from(100); 2];
        value.max_notional = Some(Decimal::from(50));
        assert_eq!(
            plan_card_rebalance(value),
            Some((EpisodeLeg::Short, Decimal::new(5, 1)))
        );
        value.exact = true;
        assert_eq!(
            plan_card_rebalance(value),
            Some((EpisodeLeg::Short, Decimal::from(3)))
        );

        let mut value = input(CardRebalancePair::Fr, CardRebalanceMode::Reduce);
        value.prices = [Decimal::from(100); 2];
        value.order_prices = value.prices;
        value.quantities = [Decimal::new(21, 1), Decimal::TWO];
        value.minimum = [Decimal::ONE; 2];
        assert!(plan_card_rebalance(value).is_some());
        value.exact = true;
        assert_eq!(plan_card_rebalance(value), None);
    }
}
