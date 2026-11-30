//! 账户与持仓风险的统一观测信封；Adapter 输入原生指标，Mirror 按指标合并增量。
//! 明确保留单位、原始刻度、时间与来源；不负责协议、采集、缓存或交易风控决策。

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Native semantics, never convert an ADL rank or account margin ratio to a probability.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskMetricKind {
    LiquidationPrice,
    MarkPrice,
    /// Derived signed distance to liquidation, divided by mark price; not a probability.
    LiquidationDistance,
    /// Fraction: 0.01 means 1%. Not maintenance margin divided by position notional.
    MaintenanceMarginRate,
    /// Native active maintenance tier identifier; matched against public instrument rules.
    MaintenanceMarginTierId,
    /// Exchange-reported absolute mark notional, used only with matching public notional tiers.
    PositionNotional,
    /// Absolute amount; `currency` is required.
    MaintenanceMarginAmount,
    /// Native available opening margin in `currency`, refreshed by the account background owner.
    /// This is spending capacity, not wallet equity or a maintenance requirement.
    AvailableMargin,
    /// Account maintenance ratio, fraction; larger means higher risk. Source identifies native
    /// collateral adjustments or an explicit cross-pool aggregation, not necessarily total equity.
    AccountMaintenanceRatio,
    /// Account scope, fraction; smaller means closer to maintenance requirements.
    AccountEquityToMaintenance,
    AdlRank0To4,
    AdlRank1To5,
    /// Native queue indicator in [0, 1], not a liquidation probability.
    AdlFraction,
}

/// Absence from a frame means "not supplied"; `value: None` explicitly invalidates a metric.
/// The surrounding AccountRisk/PositionKey supplies the account/product/position identity.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RiskMetric {
    pub kind: RiskMetricKind,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub value: Option<Decimal>,
    pub currency: Option<String>,
    #[serde(default)]
    pub margin_mode: Option<crate::MarginMode>,
    pub observed_at_ns: i64,
    /// For a derived tier rate, independent freshness of the cached public rule.
    #[serde(default)]
    pub reference_observed_at_ns: Option<i64>,
    pub source: String,
}

impl RiskMetric {
    #[must_use]
    pub fn available_margin(
        value: Option<Decimal>,
        currency: &str,
        observed_at_ns: i64,
        source: &str,
    ) -> Self {
        let mut metric = Self::new(
            RiskMetricKind::AvailableMargin,
            value.map(|value| value.max(Decimal::ZERO)),
            observed_at_ns,
            source,
        );
        metric.currency = Some(currency.into());
        metric
    }

    #[must_use]
    pub fn new(
        kind: RiskMetricKind,
        value: Option<Decimal>,
        observed_at_ns: i64,
        source: &str,
    ) -> Self {
        let value = value.filter(|value| match kind {
            RiskMetricKind::LiquidationDistance => true,
            RiskMetricKind::LiquidationPrice | RiskMetricKind::MarkPrice => *value > Decimal::ZERO,
            RiskMetricKind::AdlRank0To4 => {
                value.fract().is_zero() && *value >= Decimal::ZERO && *value <= Decimal::from(4)
            }
            RiskMetricKind::AdlRank1To5 => {
                value.fract().is_zero() && *value >= Decimal::ONE && *value <= Decimal::from(5)
            }
            RiskMetricKind::AdlFraction => *value >= Decimal::ZERO && *value <= Decimal::ONE,
            RiskMetricKind::MaintenanceMarginTierId => {
                *value > Decimal::ZERO && value.fract().is_zero()
            }
            _ => *value >= Decimal::ZERO,
        });
        Self {
            kind,
            value,
            currency: None,
            margin_mode: None,
            observed_at_ns,
            reference_observed_at_ns: None,
            source: source.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_units_are_not_clamped_or_conflated() {
        assert_eq!(
            serde_json::to_string(&RiskMetricKind::AdlRank1To5).unwrap(),
            "\"adl_rank1_to5\""
        );
        assert_eq!(
            serde_json::to_string(&RiskMetricKind::AdlRank0To4).unwrap(),
            "\"adl_rank0_to4\""
        );
        for (kind, input, expected) in [
            (
                RiskMetricKind::AccountEquityToMaintenance,
                Decimal::from(4),
                Some(Decimal::from(4)),
            ),
            (
                RiskMetricKind::MaintenanceMarginRate,
                Decimal::new(15, 3),
                Some(Decimal::new(15, 3)),
            ),
            (RiskMetricKind::AdlRank1To5, Decimal::from(6), None),
            (RiskMetricKind::AdlRank1To5, Decimal::new(25, 1), None),
            (RiskMetricKind::AdlFraction, Decimal::from(2), None),
            (RiskMetricKind::LiquidationPrice, Decimal::ZERO, None),
        ] {
            assert_eq!(
                RiskMetric::new(kind, Some(input), 1, "test").value,
                expected
            );
        }
    }
}
