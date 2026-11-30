//! Astro v1.9.16 的盘口更新间隔与行情准入规则。
//!
//! 输入为两腿盘口源时间、校正后的当前时间、交易模式及慢行情产品标志，输出本次能否使用盘口。
//! 本模块只保留每腿最近 100 个递增时间样本；时钟校正、行情协议、订单和持久化由相邻层负责。

use arb_domain::TradingMode;
use std::collections::VecDeque;

#[derive(Debug, Default)]
pub struct AstroBooks {
    timestamps: [VecDeque<i64>; 2],
}

impl AstroBooks {
    /// Observe both source timestamps in milliseconds. Repeated or older samples do not change
    /// the frequency estimate (frequency-monitor); each card owns its two independent windows.
    pub fn observe(&mut self, timestamps_ms: [i64; 2]) {
        for (samples, timestamp) in self.timestamps.iter_mut().zip(timestamps_ms) {
            if samples
                .back()
                .is_some_and(|previous| timestamp <= *previous)
            {
                continue;
            }
            if samples.len() == 100 {
                samples.pop_front();
            }
            samples.push_back(timestamp);
        }
    }

    /// `corrected_now_ms` is `Date.now() + AVG_TIME_DIFF` in the reference. The caller must supply
    /// that clock explicitly; receipt timestamps must not silently replace exchange timestamps.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Match JavaScript time arithmetic; no monetary values use floats.
    pub fn accepts(
        &self,
        timestamps_ms: [i64; 2],
        corrected_now_ms: i64,
        mode: TradingMode,
        slow_venue: bool,
    ) -> bool {
        let averages = self.timestamps.each_ref().map(|samples| {
            match (samples.front(), samples.back(), samples.len()) {
                (Some(first), Some(last), count) if count >= 2 => {
                    (i128::from(*last) - i128::from(*first)) as f64 / (count - 1) as f64
                }
                _ => 0.0,
            }
        });
        let (age, skew) = freshness_limits(averages, slow_venue, mode);
        let ages = timestamps_ms
            .map(|timestamp| (i128::from(corrected_now_ms) - i128::from(timestamp)) as f64);
        ages.iter().all(|value| *value >= -2000.0 && *value <= age)
            && (i128::from(timestamps_ms[0]) - i128::from(timestamps_ms[1])).abs() as f64 <= skew
    }
}

fn freshness_limits(averages: [f64; 2], slow_venue: bool, mode: TradingMode) -> (f64, f64) {
    let (age, skew) = if averages.iter().any(|average| *average <= 0.0) {
        if slow_venue {
            (7600.0, 2400.0)
        } else {
            (950.0, 300.0)
        }
    } else {
        let interval = averages[0].max(averages[1]);
        if interval <= 800.0 && slow_venue {
            (2850.0, 900.0)
        } else if interval <= 400.0 {
            (950.0_f64.max(3.8 * interval), 300.0_f64.max(2.2 * interval))
        } else if interval <= 800.0 {
            (1425.0, 450.0)
        } else if interval <= 2000.0 {
            (7600.0, 2400.0)
        } else {
            (19000.0, 6000.0)
        }
    };
    let multiplier = match mode {
        TradingMode::Standard => 1.0,
        TradingMode::Boost => 1.5,
        TradingMode::Slow => 0.6,
    };
    (age * multiplier, skew * multiplier)
}
