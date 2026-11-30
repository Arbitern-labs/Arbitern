//! 解析 Bybit 钱包账户级风险字段为无状态统一风险指标。
//! 输入已解码的 V5 wallet 行，输出只包含实际出现字段的 `RiskMetric`；缺失字段不产生指标，
//! 由上层账户镜像按 TTL 保留旧观察。这里不执行 HTTP、缓存或账户快照编排。
use arb_domain::{RiskMetric, RiskMetricKind};
use rust_decimal::Decimal;
use serde_json::Value;

/// Parses account-level values shared by Bybit wallet REST and private WS payloads.
pub(crate) fn account_risk_metrics(
    row: Option<&Value>,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let Some(row) = row else {
        return Vec::new();
    };
    let mut metrics = Vec::new();
    if let Some(metric) = metric(
        row,
        "accountMMRate",
        RiskMetricKind::AccountMaintenanceRatio,
        observed_at_ns,
        source,
    ) {
        metrics.push(metric);
    }
    if let Some(metric) = metric(
        row,
        "totalMaintenanceMargin",
        RiskMetricKind::MaintenanceMarginAmount,
        observed_at_ns,
        source,
    ) {
        metrics.push(with_currency(metric, "USD"));
    }
    // Account-wide amounts do not apply to isolated margin and may be empty there.
    if let Some(value) = row.get("totalAvailableBalance").and_then(decimal_value) {
        metrics.push(RiskMetric::available_margin(
            Some(value),
            "USD",
            observed_at_ns,
            source,
        ));
    }
    metrics
}

fn metric(
    row: &Value,
    field: &str,
    kind: RiskMetricKind,
    observed_at_ns: i64,
    source: &str,
) -> Option<RiskMetric> {
    let value = row.get(field)?;
    Some(RiskMetric::new(
        kind,
        decimal_value(value),
        observed_at_ns,
        source,
    ))
}

fn decimal_value(value: &Value) -> Option<Decimal> {
    if value.is_null() {
        return None;
    }
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| value.as_number().map(ToString::to_string))
        .and_then(|value| value.parse().ok())
}

fn with_currency(mut metric: RiskMetric, currency: &str) -> RiskMetric {
    metric.currency = Some(currency.into());
    metric
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wallet_risk_metrics_parse_fraction_and_usd_amount() {
        let metrics = account_risk_metrics(
            Some(&json!({
                "accountMMRate": "0.125",
                "totalMaintenanceMargin": "42.50",
                "totalAvailableBalance": "17.25"
            })),
            123,
            "fixture",
        );
        assert_eq!(metrics.len(), 3);
        assert_eq!(metrics[0].kind, RiskMetricKind::AccountMaintenanceRatio);
        assert_eq!(metrics[0].value, Some(Decimal::new(125, 3)));
        assert_eq!(metrics[0].source, "fixture");
        assert_eq!(metrics[1].kind, RiskMetricKind::MaintenanceMarginAmount);
        assert_eq!(metrics[1].currency.as_deref(), Some("USD"));
        assert_eq!(metrics[1].value, Some(Decimal::new(4250, 2)));
        assert_eq!(metrics[2].kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metrics[2].currency.as_deref(), Some("USD"));
        assert_eq!(metrics[2].value, Some(Decimal::new(1725, 2)));
    }

    #[test]
    fn absent_and_empty_wallet_fields_are_distinct() {
        assert!(account_risk_metrics(Some(&json!({})), 123, "fixture").is_empty());
        let metrics = account_risk_metrics(
            Some(&json!({
                "accountMMRate": "",
                "totalMaintenanceMargin": null
            })),
            123,
            "fixture",
        );
        assert_eq!(metrics.len(), 2);
        assert!(metrics.iter().all(|metric| metric.value.is_none()));
    }

    #[test]
    fn unsupported_empty_available_balance_does_not_create_a_margin_gate() {
        let metrics = account_risk_metrics(
            Some(&json!({ "totalAvailableBalance": "" })),
            123,
            "fixture",
        );
        assert!(metrics.is_empty());
    }
}
