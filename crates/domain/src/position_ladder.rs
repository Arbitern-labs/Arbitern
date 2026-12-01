//! 价差与比值策略的分档持仓额度配置及校验。
//!
//! 输入为控制面保存的开仓/清仓档位，阈值使用策略原生单位，金额沿用该策略的仓位预算；
//! 输出已校验的有序档位。行情触发、数量换算、运行阶段与下单不属于本模块。

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub const MAX_POSITION_LADDER_STEPS: usize = 500;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PositionLadderStep {
    /// Basis points for a spread strategy, or the raw A/B ratio for a ratio strategy.
    #[serde(with = "rust_decimal::serde::str")]
    pub threshold: Decimal,
    /// Cumulative opening cap in the strategy's budget unit (per leg for ordinary spreads).
    /// Closing tiers retain this amount from the mean cost notional of both legs.
    #[serde(with = "rust_decimal::serde::str")]
    pub target_notional: Decimal,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PositionLadder {
    #[serde(default)]
    pub open: Vec<PositionLadderStep>,
    #[serde(default)]
    pub close: Vec<PositionLadderStep>,
}

impl PositionLadder {
    /// Validates strict per-side tier ordering while retaining the configured position budget ceiling.
    #[must_use]
    pub fn is_valid(&self, futures_ratio: bool, maximum: Decimal) -> bool {
        if maximum <= Decimal::ZERO || (self.open.is_empty() && self.close.is_empty()) {
            return false;
        }
        [&self.open, &self.close].into_iter().all(|steps| {
            steps.len() <= MAX_POSITION_LADDER_STEPS
                && steps.iter().all(|step| {
                    (!futures_ratio || step.threshold > Decimal::ZERO)
                        && step.target_notional >= Decimal::ZERO
                        && step.target_notional <= maximum
                })
        }) && self.open.windows(2).all(|steps| {
            steps[1].target_notional > steps[0].target_notional
                && if futures_ratio {
                    steps[1].threshold < steps[0].threshold
                } else {
                    steps[1].threshold > steps[0].threshold
                }
        }) && self.close.windows(2).all(|steps| {
            steps[1].target_notional < steps[0].target_notional
                && if futures_ratio {
                    steps[1].threshold > steps[0].threshold
                } else {
                    steps[1].threshold < steps[0].threshold
                }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladders_preserve_decimal_units_and_validate_both_directions() {
        let mut ladder: PositionLadder = serde_json::from_str(
            r#"{"open":[{"threshold":"100","target_notional":"1000"},{"threshold":"200","target_notional":"2000"}],"close":[{"threshold":"100","target_notional":"1000"},{"threshold":"0","target_notional":"0"}]}"#,
        )
        .unwrap();
        let maximum = Decimal::from(2_000);
        assert!(ladder.is_valid(false, maximum));
        assert!(!ladder.is_valid(true, maximum));
        assert!(!ladder.is_valid(false, Decimal::from(1_000)));
        ladder.open[1].target_notional = ladder.open[0].target_notional;
        assert!(!ladder.is_valid(false, maximum));
        ladder.open[1].target_notional = maximum;
        for step in ladder.open.iter_mut().chain(&mut ladder.close) {
            step.threshold = Decimal::from(300) - step.threshold;
        }
        assert!(ladder.is_valid(true, maximum));
        assert!(!ladder.is_valid(false, maximum));
        assert_eq!(
            serde_json::from_str::<PositionLadder>(&serde_json::to_string(&ladder).unwrap())
                .unwrap(),
            ladder
        );
        ladder.close[1].target_notional = -Decimal::ONE;
        assert!(!ladder.is_valid(true, maximum));
        assert!(
            !PositionLadder {
                open: vec![],
                close: vec![]
            }
            .is_valid(false, maximum)
        );
    }
}
