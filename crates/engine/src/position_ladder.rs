//! 用当前信号、持仓和阶梯额度选择本次开平意图，不锁存历史档位。
//!
//! 输入为当前指标、已校验档位和权威持仓金额，输出本批开平信号、非零保留额对应的减仓预算，
//! 以及供展示的生效平仓档与因原生定量无法执行而跳过的档；
//! 不读取账户或数据库，不持有锁、不提交订单，产品定量、轮次确认和独立补仓由相邻模块负责。

use crate::RatioQuantityRange;
use arb_domain::PositionLadder;
use rust_decimal::Decimal;

/// Permission for one batch, expressed in the strategy's amount unit rather than a latched target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PositionBatchSignal {
    Idle,
    Conflict,
    Open { position_limit: Decimal },
    Close { reduce_notional: Option<Decimal> },
}

#[derive(Debug, Clone, Copy)]
pub struct PositionBatchSignalInput<'a> {
    pub ratio: bool,
    pub open_metric: Decimal,
    pub close_metric: Decimal,
    pub entry: Decimal,
    pub exit: Decimal,
    pub position_limit: Decimal,
    pub held_notional: Decimal,
    pub reserve_notional: Decimal,
    /// Ordinary closes use the more valuable leg at closing BBO; FR/SR keep cost amounts.
    pub close_held_notional: Decimal,
    pub ladder: Option<&'a PositionLadder>,
}

/// Opening ladders use mean cost holdings and one minimum block. FR/SR retain Astro's +3;
/// ordinary ladders omit that extra reserve so a valid minimum block can reopen after a close.
#[must_use]
pub fn position_batch_amounts(
    ratio: bool,
    quantities: (Decimal, Decimal),
    cost_prices: (Decimal, Decimal),
    ranges: (RatioQuantityRange, RatioQuantityRange),
) -> (Decimal, Decimal) {
    let reserve = (ranges.0.minimum * ranges.0.reference_price)
        .max(ranges.1.minimum * ranges.1.reference_price)
        + if ratio {
            Decimal::from(3)
        } else {
            Decimal::ZERO
        };
    (mean_cost_notional(quantities, cost_prices), reserve)
}

fn mean_cost_notional(quantities: (Decimal, Decimal), prices: (Decimal, Decimal)) -> Decimal {
    (quantities.0 * prices.0 + quantities.1 * prices.1) / Decimal::TWO
}

/// Only a positive retained tier needs a hard close ceiling. Full-close and non-ladder batches
/// keep Astro's tail handling, including the zero tier expressed as Some(the entire cost holding).
pub(crate) fn partial_close_notional(
    reduce: Option<Decimal>,
    holdings: (Decimal, Decimal),
    cost_prices: (Decimal, Decimal),
) -> Option<Decimal> {
    reduce.filter(|limit| *limit < mean_cost_notional(holdings, cost_prices))
}

/// Preserve the proposed leg proportion, but never spend a retained tier's cost budget on
/// minimum-block rounding or FR cost correction. Callers floor the result to native lot sizes.
pub(crate) fn cap_close_notional(
    quantities: (Decimal, Decimal),
    cost_prices: (Decimal, Decimal),
    limit: Option<Decimal>,
) -> (Decimal, Decimal) {
    if let Some(limit) = limit {
        let value = mean_cost_notional(quantities, cost_prices);
        if value > limit && value > Decimal::ZERO {
            let rate = limit.max(Decimal::ZERO) / value;
            return (quantities.0 * rate, quantities.1 * rate);
        }
    }
    quantities
}

/// Astro's tier selection: opening follows the current metric; closing first selects
/// the retained amount from current close holdings, then compares that tier's threshold.
/// The caller checks finite tiers with the actual native-rounded batch, keeping sizing rules
/// in their respective strategy functions instead of approximating them with opening reserves.
#[must_use]
pub fn position_batch_signal(
    input: PositionBatchSignalInput<'_>,
    close_executable: impl Fn(Decimal) -> bool,
) -> PositionBatchSignal {
    position_batch_signal_with_close_tier(input, close_executable).0
}

/// The close ladder tier that the signal above actually compares, for read-only display.
/// `unexecutable` lists earlier retained tiers (by close-ladder index) that holdings reached but
/// whose native-rounded batch cannot be placed, e.g. below one leg's minimum quantity unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseLadderSelection {
    pub index: Option<usize>,
    pub threshold: Option<Decimal>,
    pub unexecutable: Vec<usize>,
}

/// Same decision as [`position_batch_signal`], also reporting the close ladder selection when
/// the card has close tiers. No extra sizing: it records what the selection loop already saw.
#[must_use]
pub fn position_batch_signal_with_close_tier(
    input: PositionBatchSignalInput<'_>,
    close_executable: impl Fn(Decimal) -> bool,
) -> (PositionBatchSignal, Option<CloseLadderSelection>) {
    let opens = |threshold| {
        if input.ratio {
            input.open_metric < threshold
        } else {
            input.open_metric > threshold
        }
    };
    let closes = |threshold| {
        if input.ratio {
            input.close_metric > threshold
        } else {
            input.close_metric < threshold
        }
    };
    let mut entry = input.entry;
    let mut limit = input.position_limit;
    let mut allow_open = true;
    let mut exit = Some(input.exit);
    let mut reduce = None;
    let mut close_tier = None;
    if let Some(ladder) = input.ladder {
        for (index, step) in ladder.open.iter().enumerate() {
            if index == 0 || opens(step.threshold) {
                entry = step.threshold;
                limit = step.target_notional;
                allow_open = input.held_notional + input.reserve_notional < limit;
            }
            if !opens(step.threshold) {
                break;
            }
        }
        if !ladder.close.is_empty() {
            exit = None;
            let mut selected = CloseLadderSelection {
                index: None,
                threshold: None,
                unexecutable: Vec::new(),
            };
            for (index, step) in ladder.close.iter().enumerate() {
                let amount = input.close_held_notional - step.target_notional;
                if step.target_notional.is_zero() {
                    exit = Some(step.threshold);
                    selected.index = Some(index);
                    // Preserve FR's original zero-tier budget versus unrestricted tail path.
                    reduce = (!input.ratio || amount >= input.reserve_notional).then_some(amount);
                    break;
                }
                if amount > Decimal::ZERO {
                    if close_executable(amount) {
                        exit = Some(step.threshold);
                        selected.index = Some(index);
                        reduce = Some(amount);
                        break;
                    }
                    selected.unexecutable.push(index);
                }
            }
            selected.threshold = exit;
            close_tier = Some(selected);
        }
    }
    let signal = match (allow_open && opens(entry), exit.is_some_and(closes)) {
        (true, true) => PositionBatchSignal::Conflict,
        (true, false) => PositionBatchSignal::Open {
            position_limit: limit,
        },
        (false, true) => PositionBatchSignal::Close {
            reduce_notional: reduce,
        },
        (false, false) => PositionBatchSignal::Idle,
    };
    (signal, close_tier)
}
