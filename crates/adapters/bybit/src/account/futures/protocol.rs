//! 解析 Bybit 线性 Futures 的仓位风险字段和资金费身份字段。
//! 输入 V5 position/list、private position JSON 或资金费历史行，输出统一风险指标或稳定身份；
//! 本模块保持纯函数，不访问网络、不维护 TTL 缓存，订单执行和事件投递不属于本模块。
use arb_domain::{RiskMetric, RiskMetricKind};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::Value;

/// Uses Bybit's native funding execution identity shared by transaction-log and private execution.
pub(crate) fn funding_payment_id(row: &Value) -> Result<&str, AccountDataError> {
    row.get("tradeId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            AccountDataError::Transport("Bybit funding history omitted non-empty tradeId".into())
        })
}

/// Parses position-local risk observations shared by REST snapshots and private WS events.
pub(crate) fn position_risk_metrics(
    row: &Value,
    currency: Option<&str>,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let mut metrics = Vec::new();
    push_metric(
        &mut metrics,
        row,
        "liqPrice",
        RiskMetricKind::LiquidationPrice,
        observed_at_ns,
        source,
    );
    push_metric(
        &mut metrics,
        row,
        "markPrice",
        RiskMetricKind::MarkPrice,
        observed_at_ns,
        source,
    );
    if let Some(currency) = currency
        && let Some(metric) = metric(
            row,
            "positionMM",
            RiskMetricKind::MaintenanceMarginAmount,
            observed_at_ns,
            source,
        )
    {
        metrics.push(with_currency(metric, currency));
    }
    if let Some(metric) = adl_metric(row, observed_at_ns, source) {
        metrics.push(metric);
    }
    if let Some(risk_id) = row.get("riskId") {
        metrics.push(RiskMetric::new(
            RiskMetricKind::MaintenanceMarginTierId,
            integer_decimal(risk_id).filter(|value| *value > Decimal::ZERO),
            observed_at_ns,
            source,
        ));
    }
    metrics
}

fn push_metric(
    metrics: &mut Vec<RiskMetric>,
    row: &Value,
    field: &str,
    kind: RiskMetricKind,
    observed_at_ns: i64,
    source: &str,
) {
    if let Some(metric) = metric(row, field, kind, observed_at_ns, source) {
        metrics.push(metric);
    }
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

fn adl_metric(row: &Value, observed_at_ns: i64, source: &str) -> Option<RiskMetric> {
    let value = row.get("adlRankIndicator")?;
    let parsed = decimal_value(value);
    let value = parsed.filter(|value| {
        value.fract().is_zero() && *value >= Decimal::ONE && *value <= Decimal::from(5_u8)
    });
    Some(RiskMetric::new(
        RiskMetricKind::AdlRank1To5,
        value,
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

fn integer_decimal(value: &Value) -> Option<Decimal> {
    let decimal = decimal_value(value)?;
    decimal.fract().is_zero().then_some(decimal)
}

fn with_currency(mut metric: RiskMetric, currency: &str) -> RiskMetric {
    metric.currency = Some(currency.into());
    metric
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountEvent, AccountInstrument, AccountInstrumentKey, AccountScope, MarketType, Venue,
    };
    use serde_json::json;

    fn funding_request() -> arb_domain::AccountSnapshotRequest {
        arb_domain::AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bybit,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        }
    }

    #[test]
    fn funding_payment_id_requires_a_nonempty_native_trade_id() {
        assert_eq!(
            funding_payment_id(&json!({"tradeId":"exec-14-00"})).unwrap(),
            "exec-14-00"
        );
        for row in [
            json!({}),
            json!({"tradeId": null}),
            json!({"tradeId": ""}),
            json!({"tradeId": "   "}),
        ] {
            assert!(matches!(
                funding_payment_id(&row),
                Err(AccountDataError::Transport(message))
                    if message == "Bybit funding history omitted non-empty tradeId"
            ));
        }
    }

    #[test]
    fn funding_history_trade_id_matches_private_execution_exec_id() {
        let history = json!({"tradeId":"exec-14-00"});
        let events = crate::account::shared::account_stream::parse(
            &json!({
                "topic":"execution",
                "creationTime":1_700_000_000_000_u64,
                "data":[{
                    "category":"linear",
                    "symbol":"BTCUSDT",
                    "execType":"Funding",
                    "execId":"exec-14-00",
                    "execFee":"0.125",
                    "feeCurrency":"USDT",
                    "execTime":"1700000000000"
                }]
            }),
            &funding_request(),
            MarketType::UsdmFutures,
        )
        .unwrap();
        let Some(AccountEvent::Funding(payment)) = events.into_iter().next() else {
            panic!("expected Bybit funding event");
        };
        assert_eq!(payment.payment_id, funding_payment_id(&history).unwrap());
    }

    #[test]
    fn position_fixture_keeps_native_adl_scale_and_amount_currency() {
        let metrics = position_risk_metrics(
            &json!({
                "liqPrice": "25000.10",
                "markPrice": "26000.20",
                "positionMM": "13.5",
                "adlRankIndicator": 4,
                "riskId": 3,
                "tradeMode": 0
            }),
            Some("USDT"),
            123,
            "fixture",
        );
        assert_eq!(metrics.len(), 5);
        assert_eq!(metrics[0].kind, RiskMetricKind::LiquidationPrice);
        assert_eq!(metrics[0].source, "fixture");
        assert_eq!(metrics[1].kind, RiskMetricKind::MarkPrice);
        assert_eq!(metrics[2].kind, RiskMetricKind::MaintenanceMarginAmount);
        assert_eq!(metrics[2].currency.as_deref(), Some("USDT"));
        assert_eq!(metrics[3].kind, RiskMetricKind::AdlRank1To5);
        assert_eq!(metrics[3].value, Some(Decimal::from(4_u8)));
        assert_eq!(metrics[4].kind, RiskMetricKind::MaintenanceMarginTierId);
        assert_eq!(metrics[4].value, Some(Decimal::from(3_u8)));
        assert!(metrics.iter().all(|metric| metric.margin_mode.is_none()));
    }

    #[test]
    fn empty_fields_clear_but_absent_fields_preserve() {
        let empty = position_risk_metrics(
            &json!({"liqPrice":"", "markPrice":null, "positionMM":"", "adlRankIndicator":"", "riskId":0}),
            Some("USDC"),
            123,
            "fixture",
        );
        assert_eq!(empty.len(), 5);
        assert!(empty.iter().all(|metric| metric.value.is_none()));
        assert!(position_risk_metrics(&json!({}), Some("USDC"), 123, "fixture").is_empty());
    }
}
