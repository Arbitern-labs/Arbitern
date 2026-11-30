//! Bitget Futures/Spot 共用的 UTA 账户风险金额与无状态标量解析。
//!
//! 输入账户/仓位原生 JSON，输出带单位与来源的风险信封；不拥有连接、缓存或产品生命周期。
//! UTA `mgnRatio` is the native account maintenance ratio (a decimal fraction whose larger
//! values indicate higher risk); it is distinct from the position maintenance rate.

use arb_domain::{MarginMode, RiskMetric, RiskMetricKind};
use rust_decimal::Decimal;
use serde_json::Value;

/// Parses UTA aggregate account risk fields from `/api/v3/account/assets` or its WS account row.
pub(crate) fn uta_account_risk_metrics(
    row: &Value,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let mut metrics = Vec::with_capacity(3);
    if let Some(metric) = metric(
        row,
        "mgnRatio",
        RiskMetricKind::AccountMaintenanceRatio,
        observed_at_ns,
        source,
    ) {
        metrics.push(metric);
    }
    if let Some(metric) = metric(
        row,
        "mmr",
        RiskMetricKind::MaintenanceMarginAmount,
        observed_at_ns,
        source,
    ) {
        let mut metric = metric;
        metric.currency = Some("USD".into());
        metrics.push(metric);
    }
    // Bitget defines effEquity as effective margin and imr as total initial margin in USD.
    // Their difference is the remaining account-wide capacity; neither equity alone nor a coin
    // wallet's `available` amount is equivalent for UTA.
    if let (Some(eff_equity), Some(initial_margin)) = (row.get("effEquity"), row.get("imr")) {
        let available = decimal_value(eff_equity)
            .zip(decimal_value(initial_margin))
            .map(|(eff_equity, initial_margin)| (eff_equity - initial_margin).max(Decimal::ZERO));
        metrics.push(RiskMetric::available_margin(
            available,
            "USD",
            observed_at_ns,
            source,
        ));
    }
    // `positionMgnRatio` is a separate account-level hold-position ratio. Its exact domain
    // direction is not established here, so it must not be copied to positions or conflated with
    // the account maintenance ratio.
    metrics
}

/// Parses the Classic account endpoint/channel's available margin in its native margin coin.
pub(crate) fn classic_available_margin_metric(
    row: &Value,
    observed_at_ns: i64,
    source: &str,
) -> Option<RiskMetric> {
    let currency = row.get("marginCoin")?.as_str()?;
    let value = row.get("available")?;
    Some(RiskMetric::available_margin(
        decimal_value(value),
        currency,
        observed_at_ns,
        source,
    ))
}

fn metric(
    row: &Value,
    field: &str,
    kind: RiskMetricKind,
    observed_at_ns: i64,
    source: &str,
) -> Option<RiskMetric> {
    let value = row.get(field)?;
    let value = match value {
        Value::String(raw) if !raw.is_empty() => raw.parse::<Decimal>().ok(),
        Value::Number(raw) => raw.to_string().parse::<Decimal>().ok(),
        _ => None,
    };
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

fn decimal_value(value: &Value) -> Option<Decimal> {
    match value {
        Value::String(raw) if !raw.trim().is_empty() => raw.trim().parse().ok(),
        Value::Number(raw) => raw.to_string().parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_uta_account_ratio_as_native_fraction_and_amount() {
        let metrics = uta_account_risk_metrics(
            &serde_json::json!({"mmr": "3.5", "mgnRatio": "0.125"}),
            1,
            "Bitget UTA private WS account",
        );
        assert_eq!(metrics.len(), 2);
        assert_eq!(metrics[0].kind, RiskMetricKind::AccountMaintenanceRatio);
        assert_eq!(metrics[0].value, Some(Decimal::new(125, 3)));
        assert_eq!(metrics[0].currency, None);
        assert_eq!(metrics[1].kind, RiskMetricKind::MaintenanceMarginAmount);
        assert_eq!(metrics[1].value, Some(Decimal::new(35, 1)));
        assert_eq!(metrics[1].currency.as_deref(), Some("USD"));
    }

    #[test]
    fn preserves_explicit_empty_uta_account_ratio_as_unavailable() {
        let metrics = uta_account_risk_metrics(
            &serde_json::json!({"mgnRatio": "", "positionMgnRatio": "0.2"}),
            1,
            "Bitget UTA REST account assets",
        );
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].kind, RiskMetricKind::AccountMaintenanceRatio);
        assert_eq!(metrics[0].value, None);
    }

    #[test]
    fn computes_uta_available_margin_from_effective_equity_less_initial_margin() {
        let metrics = uta_account_risk_metrics(
            &serde_json::json!({"effEquity": "4847952.35", "imr": "17795.97"}),
            1,
            "Bitget UTA private WS account",
        );
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metrics[0].currency.as_deref(), Some("USD"));
        assert_eq!(metrics[0].value, Some(Decimal::new(483_015_638, 2)));
    }

    #[test]
    fn uta_available_margin_requires_both_source_fields_and_clamps_at_zero() {
        assert!(
            uta_account_risk_metrics(&serde_json::json!({"effEquity": "10"}), 1, "fixture",)
                .is_empty()
        );
        let metrics = uta_account_risk_metrics(
            &serde_json::json!({"effEquity": "10", "imr": "12"}),
            1,
            "fixture",
        );
        assert_eq!(metrics[0].value, Some(Decimal::ZERO));
    }

    #[test]
    fn classic_available_margin_keeps_its_native_margin_coin() {
        let metric = classic_available_margin_metric(
            &serde_json::json!({"marginCoin": "BTC", "available": "0.125"}),
            1,
            "Bitget Classic REST account",
        )
        .unwrap();
        assert_eq!(metric.kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metric.currency.as_deref(), Some("BTC"));
        assert_eq!(metric.value, Some(Decimal::new(125, 3)));
    }
}
