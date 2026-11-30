//! 双腿 BBO 到可执行双方向价差样本的确定性转换与阈值越线检测。
//!
//! 输入是通过 `TickStore` 两秒 TTL 门禁的原子双腿 BBO、缩放比例和可选阈值，输出精确 bps
//! 样本及本次越线方向；行情订阅、5 分钟聚合、持久化和 HTTP 查询不属于本模块。

use crate::{FreshPairBboSnapshot, spread_math::symmetric_spread_bps};
use arb_domain::{SpreadBboSnapshot, SpreadDirection, SpreadHistorySample};
use rust_decimal::Decimal;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct SpreadKeyPointDetector {
    threshold_bps: Option<Decimal>,
    sell_first_above: bool,
    buy_first_above: bool,
}

impl SpreadKeyPointDetector {
    #[must_use]
    pub const fn new(threshold_bps: Option<Decimal>) -> Self {
        Self {
            threshold_bps,
            sell_first_above: false,
            buy_first_above: false,
        }
    }

    #[must_use]
    pub fn detect(&mut self, sample: &SpreadHistorySample) -> Vec<SpreadDirection> {
        let Some(threshold) = self.threshold_bps else {
            return Vec::new();
        };
        let mut crossings = Vec::with_capacity(2);
        for (direction, above) in [
            (
                SpreadDirection::SellFirstBuySecond,
                &mut self.sell_first_above,
            ),
            (
                SpreadDirection::BuyFirstSellSecond,
                &mut self.buy_first_above,
            ),
        ] {
            let next = sample.spread(direction) >= threshold;
            if next && !*above {
                crossings.push(direction);
            }
            *above = next;
        }
        crossings
    }
}

/// Builds one history sample from a fresh, validated pair snapshot.
///
/// # Panics
///
/// Panics when either BBO contains a non-positive price or `scale` does not produce positive
/// scaled prices. Callers must preserve the `TickStore` and hedging-scale validation invariants.
#[must_use]
pub fn build_spread_history_sample(
    combination_key: String,
    quotes: FreshPairBboSnapshot,
    scale: Decimal,
    observed_at_ns: i64,
) -> SpreadHistorySample {
    let scaled_second_bid = quotes.second.bid_price * scale;
    let scaled_second_ask = quotes.second.ask_price * scale;
    let sell_first_buy_second_bps = symmetric_spread_bps(quotes.first.bid_price, scaled_second_ask)
        .expect("fresh BBO prices must be positive");
    let buy_first_sell_second_bps = symmetric_spread_bps(scaled_second_bid, quotes.first.ask_price)
        .expect("fresh BBO prices must be positive");
    SpreadHistorySample {
        combination_key,
        observed_at_ns,
        first: bbo_snapshot(quotes.first),
        second: bbo_snapshot(quotes.second),
        sell_first_buy_second_bps,
        buy_first_sell_second_bps,
        key_directions: Vec::new(),
    }
}

fn bbo_snapshot(snapshot: crate::FreshBboSnapshot) -> SpreadBboSnapshot {
    SpreadBboSnapshot {
        bid_price: snapshot.bid_price,
        bid_size: snapshot.bid_size,
        ask_price: snapshot.ask_price,
        ask_size: snapshot.ask_size,
        source_at_ns: snapshot.source_at_ns,
        received_at_ns: snapshot.received_at_ns,
        source_sequence: snapshot.source_sequence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::PairId;

    fn bbo(pair_id: u64, bid: i64, ask: i64) -> crate::FreshBboSnapshot {
        crate::FreshBboSnapshot {
            pair_id: PairId(pair_id),
            frame_version: 1,
            source_sequence: Some(1),
            bid_price: Decimal::from(bid),
            bid_size: Decimal::ONE,
            ask_price: Decimal::from(ask),
            ask_size: Decimal::ONE,
            source_at_ns: 90,
            received_at_ns: 100,
            valid_until_ns: 200,
        }
    }

    #[test]
    fn calculates_both_executable_directions_without_switching_series() {
        let sample = build_spread_history_sample(
            "pair".into(),
            FreshPairBboSnapshot {
                first: bbo(1, 101, 102),
                second: bbo(2, 99, 100),
            },
            Decimal::ONE,
            100,
        );
        assert_eq!(
            sample.sell_first_buy_second_bps.round_dp(10),
            Decimal::new(995_024_875_622, 10)
        );
        assert_eq!(
            sample.buy_first_sell_second_bps.round_dp(10),
            Decimal::new(-2_985_074_626_866, 10)
        );
    }

    #[test]
    fn emits_only_threshold_crossings_until_the_direction_falls_back() {
        let mut detector = SpreadKeyPointDetector::new(Some(Decimal::from(40)));
        let mut sample = build_spread_history_sample(
            "pair".into(),
            FreshPairBboSnapshot {
                first: bbo(1, 101, 102),
                second: bbo(2, 99, 100),
            },
            Decimal::ONE,
            100,
        );
        assert_eq!(
            detector.detect(&sample),
            vec![SpreadDirection::SellFirstBuySecond]
        );
        assert!(detector.detect(&sample).is_empty());
        sample.sell_first_buy_second_bps = Decimal::ZERO;
        assert!(detector.detect(&sample).is_empty());
        sample.sell_first_buy_second_bps = Decimal::from(40);
        assert_eq!(
            detector.detect(&sample),
            vec![SpreadDirection::SellFirstBuySecond]
        );
    }
}
