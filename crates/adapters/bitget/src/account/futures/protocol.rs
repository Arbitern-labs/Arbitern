//! Bitget futures risk and position-field decoding shared by the REST snapshot and private WS parsers.
//!
//! The functions accept one already-selected Bitget wire row and return only fields whose
//! protocol meaning is verified. Position mode and signed net quantity normalization is shared by
//! REST and WS; required position quantities reject missing or invalid values, while risk fields
//! retain their explicit unavailable metric semantics. Request scheduling, account snapshots, and
//! WebSocket lifecycle remain outside this module.

pub(crate) use crate::account::shared::protocol::{
    classic_available_margin_metric, uta_account_risk_metrics,
};
use arb_domain::{MarginMode, PositionSide, RiskMetric, RiskMetricKind};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::Value;

/// Parses UTA current-position risk fields.
pub(crate) fn uta_position_risk_metrics(
    row: &Value,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let mut metrics = Vec::with_capacity(3);
    if let Some(metric) = field_metric(
        row,
        if row.get("liqPrice").is_some() {
            "liqPrice"
        } else {
            "liquidationPrice"
        },
        RiskMetricKind::LiquidationPrice,
        observed_at_ns,
        source,
        |value| (value > Decimal::ZERO).then_some(value),
    ) {
        metrics.push(metric);
    }
    if let Some(metric) = field_metric(
        row,
        "markPrice",
        RiskMetricKind::MarkPrice,
        observed_at_ns,
        source,
        Some,
    ) {
        metrics.push(metric);
    }
    if let Some(metric) = field_metric(
        row,
        "mmr",
        RiskMetricKind::MaintenanceMarginRate,
        observed_at_ns,
        source,
        Some,
    ) {
        metrics.push(metric);
    }
    metrics
}

/// Parses Classic current-position and position-channel risk fields.
pub(crate) fn classic_position_risk_metrics(
    row: &Value,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let mut metrics = Vec::with_capacity(3);
    if let Some(metric) = field_metric(
        row,
        "liquidationPrice",
        RiskMetricKind::LiquidationPrice,
        observed_at_ns,
        source,
        |value| (value > Decimal::ZERO).then_some(value),
    ) {
        metrics.push(metric);
    }
    if let Some(metric) = field_metric(
        row,
        "markPrice",
        RiskMetricKind::MarkPrice,
        observed_at_ns,
        source,
        Some,
    ) {
        metrics.push(metric);
    }

    // Only the tier requirement is MMR here. `marginRatio`/`marginRate` describe different
    // risk/occupancy measures and must not replace the missing tier rate.
    if let Some(metric) = field_metric(
        row,
        "keepMarginRate",
        RiskMetricKind::MaintenanceMarginRate,
        observed_at_ns,
        source,
        Some,
    ) {
        metrics.push(metric);
    }
    metrics
}

/// Parses the Classic native account maintenance ratio from a position or account row.
///
/// Classic REST positions expose `marginRatio`, while the private account channel exposes
/// `crossedRiskRate`. Both are native fractional account-risk values; `unionMm` is an absolute
/// amount and is intentionally not promoted to a ratio.
pub(crate) fn classic_account_risk_metrics(
    row: &Value,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let Some(field) = ["crossedRiskRate", "marginRatio"]
        .into_iter()
        .find(|field| row.get(*field).is_some())
    else {
        return Vec::new();
    };
    let Some(mut metric) = field_metric(
        row,
        field,
        RiskMetricKind::AccountMaintenanceRatio,
        observed_at_ns,
        source,
        Some,
    ) else {
        return Vec::new();
    };
    if field == "crossedRiskRate" {
        metric.margin_mode = Some(MarginMode::Cross);
    }
    vec![metric]
}

/// Parses one UTA `/api/v3/position/adlRank` row. Bitget's native scale is a fraction in `[0, 1]`;
/// it is not converted into the domain's liquidation-probability field or integer ADL ranks.
pub(crate) fn adl_metric(row: &Value, observed_at_ns: i64, source: &str) -> Option<RiskMetric> {
    field_metric(
        row,
        "adlRank",
        RiskMetricKind::AdlFraction,
        observed_at_ns,
        source,
        |value| {
            (Decimal::ZERO..=Decimal::ONE)
                .contains(&value)
                .then_some(value)
        },
    )
}

/// Selects the ADL row for one exact position identity. Symbol, margin coin, and hold side are
/// required; UTA's one-way position is matched by its signed net direction and never guessed.
pub(crate) fn adl_metric_for_position(
    rows: &[Value],
    symbol: &str,
    margin_coin: Option<&str>,
    side: PositionSide,
    signed_quantity: Decimal,
    observed_at_ns: i64,
    source: &str,
) -> Option<RiskMetric> {
    rows.iter()
        .find(|row| {
            row.get("symbol")
                .and_then(Value::as_str)
                .is_some_and(|value| value.eq_ignore_ascii_case(symbol))
                && row
                    .get("marginCoin")
                    .and_then(Value::as_str)
                    .zip(margin_coin)
                    .is_some_and(|(value, expected)| value.eq_ignore_ascii_case(expected))
                && adl_side_matches(row, side, signed_quantity)
        })
        .and_then(|row| adl_metric(row, observed_at_ns, source))
}

fn adl_side_matches(row: &Value, side: PositionSide, signed_quantity: Decimal) -> bool {
    let Some(hold_side) = row.get("holdSide").and_then(Value::as_str) else {
        return false;
    };
    match hold_side {
        "long" => {
            side == PositionSide::Long
                || (side == PositionSide::OneWay && signed_quantity >= Decimal::ZERO)
        }
        "short" => {
            side == PositionSide::Short
                || (side == PositionSide::OneWay && signed_quantity < Decimal::ZERO)
        }
        _ => false,
    }
}

fn field_metric(
    row: &Value,
    field: &str,
    kind: RiskMetricKind,
    observed_at_ns: i64,
    source: &str,
    normalize: impl FnOnce(Decimal) -> Option<Decimal>,
) -> Option<RiskMetric> {
    let raw = row.get(field)?;
    let value = parse_decimal(raw).and_then(normalize);
    let mut metric = RiskMetric::new(kind, value, observed_at_ns, source);
    metric.margin_mode = margin_mode(row);
    Some(metric)
}

fn margin_mode(row: &Value) -> Option<MarginMode> {
    match row.get("marginMode").and_then(Value::as_str) {
        Some("crossed") => Some(MarginMode::Cross),
        Some("isolated") => Some(MarginMode::Isolated),
        _ => None,
    }
}

fn parse_decimal(value: &Value) -> Option<Decimal> {
    match value {
        Value::String(raw) if !raw.is_empty() => raw.parse().ok(),
        Value::Number(raw) => raw.to_string().parse().ok(),
        _ => None,
    }
}

pub(crate) fn required_position_quantity(
    row: &Value,
    field: &str,
) -> Result<Decimal, AccountDataError> {
    row.get(field).and_then(parse_decimal).ok_or_else(|| {
        AccountDataError::Transport(format!("invalid Bitget position field {field}"))
    })
}

fn explicit_position_side(value: &Value) -> Option<&str> {
    value
        .get("holdSide")
        .or_else(|| value.get("posSide"))
        .and_then(Value::as_str)
}

pub(crate) fn classic_position_side(value: &Value) -> PositionSide {
    if value.get("posMode").and_then(Value::as_str) == Some("one_way_mode") {
        return PositionSide::OneWay;
    }
    match explicit_position_side(value) {
        Some("long") => PositionSide::Long,
        Some("short") => PositionSide::Short,
        _ => PositionSide::OneWay,
    }
}

pub(crate) fn classic_signed_quantity(quantity: Decimal, value: &Value) -> Decimal {
    let magnitude = quantity.abs();
    if value.get("posMode").and_then(Value::as_str) != Some("one_way_mode") {
        return magnitude;
    }
    match explicit_position_side(value) {
        Some("short") => -magnitude,
        Some("net") => quantity,
        _ => magnitude,
    }
}

pub(crate) fn classic_has_explicit_one_way_mode(value: &Value) -> bool {
    value.get("posMode").and_then(Value::as_str) == Some("one_way_mode")
}

pub(crate) fn uta_position_side(value: &Value) -> PositionSide {
    if value.get("holdMode").and_then(Value::as_str) == Some("one_way_mode") {
        return PositionSide::OneWay;
    }
    match explicit_position_side(value) {
        Some("long") => PositionSide::Long,
        Some("short") => PositionSide::Short,
        _ => PositionSide::OneWay,
    }
}

pub(crate) fn signed_uta_quantity(quantity: Decimal, value: &Value) -> Decimal {
    let magnitude = quantity.abs();
    match explicit_position_side(value) {
        Some("short") => -magnitude,
        Some("net") => quantity,
        _ => magnitude,
    }
}

pub(crate) fn uta_has_explicit_one_way_mode(value: &Value) -> bool {
    value.get("holdMode").and_then(Value::as_str) == Some("one_way_mode")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_classic_and_uta_modes_without_guessing_missing_mode() {
        let classic_long = serde_json::json!({
            "posMode": "one_way_mode", "holdSide": "long", "total": "2"
        });
        assert_eq!(classic_position_side(&classic_long), PositionSide::OneWay);
        assert_eq!(
            classic_signed_quantity(
                required_position_quantity(&classic_long, "total").unwrap(),
                &classic_long,
            ),
            Decimal::from(2)
        );

        let classic_short = serde_json::json!({
            "posMode": "one_way_mode", "holdSide": "short", "total": "-2"
        });
        assert_eq!(classic_position_side(&classic_short), PositionSide::OneWay);
        assert_eq!(
            classic_signed_quantity(
                required_position_quantity(&classic_short, "total").unwrap(),
                &classic_short,
            ),
            Decimal::from(-2)
        );

        for (hold_side, expected) in [("long", PositionSide::Long), ("short", PositionSide::Short)]
        {
            let classic_hedge = serde_json::json!({
                "posMode": "hedge_mode", "holdSide": hold_side, "total": "2"
            });
            assert_eq!(classic_position_side(&classic_hedge), expected);
            assert_eq!(
                classic_signed_quantity(
                    required_position_quantity(&classic_hedge, "total").unwrap(),
                    &classic_hedge,
                ),
                Decimal::from(2)
            );
        }

        let classic_missing = serde_json::json!({"holdSide": "short", "total": "2"});
        assert_eq!(classic_position_side(&classic_missing), PositionSide::Short);
        assert_eq!(
            classic_signed_quantity(
                required_position_quantity(&classic_missing, "total").unwrap(),
                &classic_missing,
            ),
            Decimal::from(2)
        );

        let uta_one_way = serde_json::json!({
            "holdMode": "one_way_mode", "posSide": "short", "total": "-2"
        });
        assert_eq!(uta_position_side(&uta_one_way), PositionSide::OneWay);
        assert_eq!(
            signed_uta_quantity(
                required_position_quantity(&uta_one_way, "total").unwrap(),
                &uta_one_way,
            ),
            Decimal::from(-2)
        );
        let uta_hedge = serde_json::json!({
            "holdMode": "hedge_mode", "posSide": "short", "total": "2"
        });
        assert_eq!(uta_position_side(&uta_hedge), PositionSide::Short);
        assert_eq!(
            signed_uta_quantity(
                required_position_quantity(&uta_hedge, "total").unwrap(),
                &uta_hedge,
            ),
            Decimal::from(-2)
        );
        let uta_missing = serde_json::json!({"posSide": "short", "total": "2"});
        assert_eq!(uta_position_side(&uta_missing), PositionSide::Short);
        assert!(!uta_has_explicit_one_way_mode(&uta_missing));
    }

    #[test]
    fn required_position_quantity_rejects_missing_or_invalid_but_keeps_zero_and_signed_values() {
        assert!(required_position_quantity(&serde_json::json!({}), "total").is_err());
        assert!(required_position_quantity(&serde_json::json!({"total": "bad"}), "total").is_err());
        assert_eq!(
            required_position_quantity(&serde_json::json!({"total": "0"}), "total").unwrap(),
            Decimal::ZERO
        );
        assert_eq!(
            required_position_quantity(&serde_json::json!({"total": "-2.5"}), "total").unwrap(),
            Decimal::new(-25, 1)
        );
    }

    #[test]
    fn separates_uta_position_mmr_rate_from_account_mmr_amount() {
        let position = uta_position_risk_metrics(
            &serde_json::json!({
                "mmr": "0.015",
                "liquidationPrice": "0",
                "markPrice": "100",
                "marginMode": "crossed"
            }),
            7,
            "test",
        );
        assert!(position.iter().any(|metric| {
            metric.kind == RiskMetricKind::MaintenanceMarginRate
                && metric.value == Some(Decimal::new(15, 3))
                && metric.currency.is_none()
                && metric.margin_mode == Some(MarginMode::Cross)
        }));
        assert!(position.iter().any(|metric| {
            metric.kind == RiskMetricKind::LiquidationPrice && metric.value.is_none()
        }));

        let account = uta_account_risk_metrics(
            &serde_json::json!({"mmr": "408.08", "mgnRatio": "0.25"}),
            7,
            "test",
        );
        assert!(account.iter().any(|metric| {
            metric.kind == RiskMetricKind::MaintenanceMarginAmount
                && metric.value == Some(Decimal::new(40808, 2))
                && metric.currency.as_deref() == Some("USD")
        }));
        assert!(account.iter().any(|metric| metric.kind
            == RiskMetricKind::AccountMaintenanceRatio
            && metric.value == Some(Decimal::new(25, 2))
            && metric.currency.is_none()));
        assert_eq!(account.len(), 2);
    }

    #[test]
    fn maps_classic_rest_margin_ratio_to_account_ratio_without_union_amount() {
        let metrics = classic_account_risk_metrics(
            &serde_json::json!({
                "marginCoin": "USDT",
                "marginMode": "crossed",
                "marginRatio": "0.125",
                "unionMm": "408.08"
            }),
            7,
            "Bitget Classic REST position",
        );
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].kind, RiskMetricKind::AccountMaintenanceRatio);
        assert_eq!(metrics[0].value, Some(Decimal::new(125, 3)));
        assert_eq!(metrics[0].currency, None);
        assert_eq!(metrics[0].margin_mode, Some(MarginMode::Cross));
    }

    #[test]
    fn maps_classic_account_channel_crossed_risk_rate_to_account_ratio() {
        let metrics = classic_account_risk_metrics(
            &serde_json::json!({
                "marginCoin": "USDT",
                "crossedRiskRate": "0.25",
                "unionMm": "408.08"
            }),
            7,
            "Bitget Classic private WS account",
        );
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].kind, RiskMetricKind::AccountMaintenanceRatio);
        assert_eq!(metrics[0].value, Some(Decimal::new(25, 2)));
        assert_eq!(metrics[0].currency, None);
        assert_eq!(metrics[0].margin_mode, Some(MarginMode::Cross));
    }

    #[test]
    fn empty_and_unavailable_fields_emit_explicit_clears() {
        let ws =
            uta_position_risk_metrics(&serde_json::json!({"liqPrice": "", "mmr": "0.01"}), 9, "WS");
        assert_eq!(ws[0].kind, RiskMetricKind::LiquidationPrice);
        assert_eq!(
            ws[0].value, None,
            "UTA WS empty liqPrice must clear a previous REST price"
        );
        let metrics = classic_position_risk_metrics(
            &serde_json::json!({
                "keepMarginRate": "",
                "liquidationPrice": "-1",
                "markPrice": null
            }),
            9,
            "test",
        );
        assert_eq!(metrics.len(), 3);
        assert!(metrics.iter().all(|metric| metric.value.is_none()));
        assert!(
            classic_position_risk_metrics(
                &serde_json::json!({"marginRatio": "0.1", "marginRate": "0.2"}),
                9,
                "test",
            )
            .is_empty(),
            "occupancy ratios must not substitute for keepMarginRate"
        );
    }

    #[test]
    fn adl_preserves_native_fraction_scale_and_rejects_unknown_range() {
        let metric = adl_metric(&serde_json::json!({"adlRank": "0.4872"}), 11, "test")
            .expect("recognized ADL field");
        assert_eq!(metric.kind, RiskMetricKind::AdlFraction);
        assert_eq!(metric.value, Some(Decimal::new(4872, 4)));
        assert!(
            adl_metric(&serde_json::json!({"adlRank": "4"}), 11, "test")
                .expect("recognized ADL field")
                .value
                .is_none()
        );

        let rows = vec![
            serde_json::json!({"symbol":"BTCUSDT", "marginCoin":"USDT", "holdSide":"short", "adlRank":"0.2"}),
            serde_json::json!({"symbol":"BTCUSDT", "marginCoin":"USDT", "holdSide":"long", "adlRank":"0.8"}),
        ];
        let matched = adl_metric_for_position(
            &rows,
            "BTCUSDT",
            Some("USDT"),
            PositionSide::Long,
            Decimal::ONE,
            11,
            "test",
        )
        .expect("matching side");
        assert_eq!(matched.value, Some(Decimal::new(8, 1)));
        assert!(
            adl_metric_for_position(
                &rows,
                "ETHUSDT",
                Some("USDT"),
                PositionSide::Long,
                Decimal::ONE,
                11,
                "test",
            )
            .is_none()
        );
    }
}
