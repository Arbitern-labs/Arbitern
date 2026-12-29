//! 卡片执行器的纯决策：执行阶段、信号站稳计时和限价底线。
//!
//! 输入是内存事实和当前盘口价格，输出阶段、是否放行以及两腿最差可成交价。
//! 不读取账户、行情存储或时钟，不持锁、不下单；数量由批次规划模块计算。

use arb_domain::{HedgingStatus, OrderSide, TradingMode};
use rust_decimal::Decimal;

const MS: i64 = 1_000_000;
/// The worker re-evaluates at least every 333ms. A longer hole means nobody saw the spread hold.
const MAX_OBSERVATION_GAP_NS: i64 = 1_000 * MS;
const BPS: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);
/// No order may slip further than this per leg. Forced reductions use all of it; signal orders
/// stay inside their price line as well.
const MAX_SLIP: Decimal = Decimal::from_parts(5, 0, 0, false, 3);

/// What the executor may do with one card right now. Derived from facts on every evaluation.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum CardPhase {
    /// The spread decides whether the target moves up, down, or not at all.
    Active,
    /// Stop loss (also on a card stopped by a refusal) or account risk: the target is zero until both legs are flat.
    Reducing,
    /// An order failed and left uneven legs: only the larger leg may shrink, then the card stops.
    Abnormal,
    Stopped,
}

#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)] // Independent facts read from the card, not phases.
pub struct CardPhaseFacts {
    pub status: HedgingStatus,
    pub before_start: bool,
    pub force_reduce: bool,
    pub stop_loss: bool,
    pub stopped: bool,
    /// An exchange liquidation is owned by the compensation queue.
    pub single_leg: bool,
}

impl CardPhase {
    #[must_use]
    pub fn resolve(facts: CardPhaseFacts) -> Self {
        if facts.force_reduce {
            return Self::Reducing;
        }
        if facts.status == HedgingStatus::Disabled {
            return Self::Stopped;
        }
        if facts.stopped {
            return if facts.single_leg {
                Self::Stopped
            } else if facts.stop_loss {
                // A refused order must not switch off the stop loss of the matched position.
                Self::Reducing
            } else {
                Self::Abnormal
            };
        }
        if facts.status != HedgingStatus::Running || facts.before_start {
            return Self::Stopped;
        }
        if facts.stop_loss {
            Self::Reducing
        } else {
            Self::Active
        }
    }
}

/// Continuous qualification of one signal direction. Any disappearance restarts the wait.
#[derive(Debug, Default)]
pub struct SteadySignal {
    held: Option<HeldSignal>,
}

#[derive(Debug, Clone, Copy)]
struct HeldSignal {
    opening: bool,
    since_ns: i64,
    last_ns: i64,
}

impl SteadySignal {
    pub fn clear(&mut self) {
        self.held = None;
    }

    pub fn ready(&mut self, opening: bool, delay_ns: i64, now_ns: i64) -> bool {
        let since_ns = self
            .held
            .filter(|held| {
                held.opening == opening
                    && (0..=MAX_OBSERVATION_GAP_NS).contains(&now_ns.saturating_sub(held.last_ns))
            })
            .map_or(now_ns, |held| held.since_ns);
        self.held = Some(HeldSignal {
            opening,
            since_ns,
            last_ns: now_ns,
        });
        now_ns.saturating_sub(since_ns) >= delay_ns
    }

    /// When a signal that keeps holding would pass, so the worker need not wait for a new price.
    #[must_use]
    pub fn due_ns(&self, delay_ns: i64) -> Option<i64> {
        self.held.map(|held| held.since_ns.saturating_add(delay_ns))
    }
}

/// Steady time of each card mode. FS and FR use the shorter slow delay.
#[must_use]
pub const fn steady_delay_ns(mode: TradingMode, sf_ff_or_ss: bool) -> i64 {
    match mode {
        TradingMode::Boost => 0,
        TradingMode::Standard => 111 * MS,
        TradingMode::Slow if sf_ff_or_ss => 288 * MS,
        TradingMode::Slow => 222 * MS,
    }
}

/// Factors that turn the current best prices into the worst acceptable prices.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct PriceBand {
    pub long: Decimal,
    pub short: Decimal,
}

impl PriceBand {
    pub const FORCED: Self = Self {
        long: MAX_SLIP,
        short: MAX_SLIP,
    };

    /// Worst price for one leg, on tick and never better than the quote it must cross.
    #[must_use]
    pub fn limit(factor: Decimal, side: OrderSide, best: Decimal, tick: Decimal) -> Decimal {
        match side {
            OrderSide::Buy => ((best * (Decimal::ONE + factor) / tick).floor() * tick).max(best),
            OrderSide::Sell => ((best * (Decimal::ONE - factor) / tick).ceil() * tick).min(best),
        }
    }
}

/// A signal threshold as an A/B price ratio. B is already converted to A's unit and currency.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct PriceLine(Decimal);

impl PriceLine {
    /// Ordinary cards compare `(B - A) / mid` in basis points.
    #[must_use]
    pub fn from_spread_bps(bps: Decimal) -> Option<Self> {
        let half = bps.checked_div(BPS)?.checked_div(Decimal::TWO)?;
        let ratio = (Decimal::ONE - half).checked_div(Decimal::ONE + half)?;
        (ratio > Decimal::ZERO).then_some(Self(ratio))
    }

    /// FR/SR cards compare A/B directly.
    #[must_use]
    pub fn from_ratio(ratio: Decimal) -> Option<Self> {
        (ratio > Decimal::ZERO).then_some(Self(ratio))
    }

    /// Both legs may slip equally until buying A and selling B lands exactly on the line.
    #[must_use]
    pub fn open_band(self, a_ask: Decimal, b_bid: Decimal) -> Option<PriceBand> {
        Self::band(self.0.checked_mul(b_bid)?, a_ask)
    }

    /// Both legs may slip equally until selling A and buying B lands exactly on the line.
    #[must_use]
    pub fn close_band(self, a_bid: Decimal, b_ask: Decimal) -> Option<PriceBand> {
        Self::band(a_bid, self.0.checked_mul(b_ask)?)
    }

    fn band(room: Decimal, cost: Decimal) -> Option<PriceBand> {
        let factor = room
            .checked_sub(cost)?
            .checked_div(room.checked_add(cost)?)?;
        (factor >= Decimal::ZERO).then(|| {
            let factor = factor.min(MAX_SLIP);
            PriceBand {
                long: factor,
                short: factor,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symmetric_spread_bps;

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    fn running() -> CardPhaseFacts {
        CardPhaseFacts {
            status: HedgingStatus::Running,
            before_start: false,
            force_reduce: false,
            stop_loss: false,
            stopped: false,
            single_leg: false,
        }
    }

    #[test]
    fn phase_follows_risk_then_operator_then_stop_loss_then_failure() {
        let phase = |change: fn(&mut CardPhaseFacts)| {
            let mut facts = running();
            change(&mut facts);
            CardPhase::resolve(facts)
        };
        assert_eq!(phase(|_| {}), CardPhase::Active);
        assert_eq!(phase(|f| f.before_start = true), CardPhase::Stopped);
        assert_eq!(phase(|f| f.stop_loss = true), CardPhase::Reducing);
        assert_eq!(phase(|f| f.stopped = true), CardPhase::Abnormal);
        assert_eq!(
            phase(|f| (f.stopped, f.stop_loss) = (true, true)),
            CardPhase::Reducing
        );
        assert_eq!(
            phase(|f| (f.stopped, f.single_leg) = (true, true)),
            CardPhase::Stopped
        );
        assert_eq!(
            phase(|f| (f.stopped, f.force_reduce) = (true, true)),
            CardPhase::Reducing
        );
        assert_eq!(
            phase(|f| (f.status, f.stopped) = (HedgingStatus::Disabled, true)),
            CardPhase::Stopped
        );
    }

    #[test]
    fn steady_signal_needs_uninterrupted_qualification() {
        let delay = 111 * MS;
        let mut signal = SteadySignal::default();
        assert!(!signal.ready(true, delay, 0));
        assert_eq!(signal.due_ns(delay), Some(delay));
        assert!(!signal.ready(true, delay, 110 * MS));
        assert!(signal.ready(true, delay, 111 * MS));

        // The user's example: 55, then 30, then 52 restarts the wait.
        signal.clear();
        assert!(!signal.ready(true, delay, 0));
        signal.clear();
        assert!(!signal.ready(true, delay, 120 * MS));
        assert!(signal.ready(true, delay, 231 * MS));

        // An opposite signal or an unobserved gap is not continuity.
        assert!(!signal.ready(false, delay, 232 * MS));
        assert!(!signal.ready(false, delay, 1_233 * MS));
        assert!(SteadySignal::default().ready(true, 0, 5));
    }

    #[test]
    fn modes_keep_their_published_steady_times() {
        for (mode, sf_ff_or_ss, ms) in [
            (TradingMode::Boost, true, 0),
            (TradingMode::Standard, true, 111),
            (TradingMode::Slow, true, 288),
            (TradingMode::Slow, false, 222),
        ] {
            assert_eq!(steady_delay_ns(mode, sf_ff_or_ss), ms * MS);
        }
    }

    #[test]
    fn worst_opening_fill_still_meets_the_entry_spread() {
        let (ask, bid, tick) = (d("100"), d("101"), d("0.01"));
        let line = PriceLine::from_spread_bps(d("50")).unwrap();
        let band = line.open_band(ask, bid).unwrap();
        let buy = PriceBand::limit(band.long, OrderSide::Buy, ask, tick);
        let sell = PriceBand::limit(band.short, OrderSide::Sell, bid, tick);
        assert!(buy > ask && sell < bid);
        assert!(symmetric_spread_bps(sell, buy).unwrap() >= d("50"));
        // One more tick on each side would break the line.
        assert!(symmetric_spread_bps(sell - tick, buy + tick).unwrap() < d("50"));
        assert!(line.open_band(d("102"), d("102")).is_none());
        // A line far below the market does not turn the limit into a market order.
        let loose = PriceLine::from_spread_bps(d("-9000")).unwrap();
        assert_eq!(loose.open_band(ask, bid), Some(PriceBand::FORCED));
    }

    #[test]
    fn worst_closing_fill_still_meets_the_exit_spread() {
        let (bid, ask, tick) = (d("100"), d("100.1"), d("0.01"));
        let line = PriceLine::from_spread_bps(d("30")).unwrap();
        let band = line.close_band(bid, ask).unwrap();
        let sell = PriceBand::limit(band.long, OrderSide::Sell, bid, tick);
        let buy = PriceBand::limit(band.short, OrderSide::Buy, ask, tick);
        assert!(symmetric_spread_bps(buy, sell).unwrap() <= d("30"));
        assert!(line.close_band(bid, d("101")).is_none());
    }

    #[test]
    fn ratio_line_bounds_both_directions() {
        let line = PriceLine::from_ratio(d("0.98")).unwrap();
        let band = line.open_band(d("97.5"), d("100")).unwrap();
        let worst =
            d("97.5") * (Decimal::ONE + band.long) / (d("100") * (Decimal::ONE - band.short));
        assert!((worst - d("0.98")).abs() < d("0.000000001"));
        assert!(line.open_band(d("99"), d("100")).is_none());
        assert!(PriceLine::from_ratio(Decimal::ZERO).is_none());
    }

    #[test]
    fn a_limit_never_misses_the_quote_it_was_planned_on() {
        let tick = d("1");
        let limit = |factor, side| PriceBand::limit(d(factor), side, d("100"), tick);
        assert_eq!(limit("0.005", OrderSide::Buy), d("100"));
        assert_eq!(limit("0.005", OrderSide::Sell), d("100"));
        assert_eq!(limit("0.025", OrderSide::Buy), d("102"));
        assert_eq!(limit("0.025", OrderSide::Sell), d("98"));
    }
}
