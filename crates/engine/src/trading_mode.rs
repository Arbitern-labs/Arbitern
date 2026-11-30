//! Astro 三种执行模式的机会等待规则。
//!
//! 每个 Worker 独占机会时间缓存，输入模式、策略分类与本地当前时间，输出机会是否放行；
//! 行情有效期由 `TickStore` 按接收时间检查；本模块不读取交易所源时间，不启动定时器、
//! 不保存目标、不触碰订单、日志或持久化，独立补仓不使用本模块。

use arb_domain::TradingMode;

const MS: i64 = 1_000_000;

#[derive(Debug, Default)]
pub struct TradingModeState {
    point_at_ns: Option<i64>,
}

impl TradingModeState {
    /// This is an opportunity cache, not a per-order cooldown or continuous-signal debounce.
    /// Call only when the current Tick has an actionable target. Passing backdates the cache,
    /// so subsequent qualifying Ticks pass immediately until the cache expires during inactivity.
    pub fn signal_ready(&mut self, mode: TradingMode, sf_ff_or_ss: bool, now_ns: i64) -> bool {
        if mode == TradingMode::Boost {
            return true;
        }
        let delay = match mode {
            TradingMode::Standard => 111 * MS,
            TradingMode::Slow if sf_ff_or_ss => 288 * MS,
            TradingMode::Slow => 222 * MS,
            TradingMode::Boost => unreachable!(),
        };
        let expiry = if mode == TradingMode::Slow && sf_ff_or_ss {
            20_000 * MS
        } else {
            60_000 * MS
        };
        let Some(previous) = self.point_at_ns else {
            self.point_at_ns = Some(now_ns);
            return false;
        };
        let elapsed = now_ns.saturating_sub(previous);
        if elapsed > expiry || elapsed < 0 {
            self.point_at_ns = Some(now_ns);
            return false;
        }
        if elapsed < delay {
            return false;
        }
        self.point_at_ns = Some(now_ns.saturating_sub(delay));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opportunity_wait_backdates_on_pass_and_expires_only_after_inactivity() {
        for (mode, sf_ff, delay, expiry) in [
            (TradingMode::Standard, true, 111, 60_000),
            (TradingMode::Slow, true, 288, 20_000),
            (TradingMode::Slow, false, 222, 60_000),
        ] {
            let mut state = TradingModeState::default();
            let start = 100_000 * MS;
            assert!(!state.signal_ready(mode, sf_ff, start));
            assert!(!state.signal_ready(mode, sf_ff, start + delay * MS - 1));
            assert!(state.signal_ready(mode, sf_ff, start + delay * MS));
            assert!(state.signal_ready(mode, sf_ff, start + delay * MS + 1));
            assert!(!state.signal_ready(mode, sf_ff, start + (expiry + delay + 1) * MS));
            assert!(state.signal_ready(mode, sf_ff, start + (expiry + 2 * delay + 1) * MS));
            assert!(!TradingModeState::default().signal_ready(mode, sf_ff, start));
        }
        assert!(TradingModeState::default().signal_ready(TradingMode::Boost, true, 0));
    }
}
