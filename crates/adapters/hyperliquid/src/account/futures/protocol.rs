//! 归一化永续 clearinghouse 风险字段和资金费身份；REST 和私有 WS 共用，保留 DEX、保证金模式及原始时间。
//! 输入账户/仓位响应或资金费的原始 coin/time，输出只读风险信封或稳定身份；不负责请求、缓存、交易规则匹配或执行。

use arb_domain::{MarginMode, RiskMetric, RiskMetricKind};
use rust_decimal::Decimal;
use serde_json::Value;

/// Uses the native coin namespace and timestamp shared by REST history and private WS funding.
pub(crate) fn funding_payment_id(instrument: &str, time_ms: u64) -> String {
    format!("{instrument}-{time_ms}")
}

pub(crate) fn observation_time(state: &Value, received: i64) -> i64 {
    state
        .get("time")
        .and_then(Value::as_i64)
        .and_then(|time| time.checked_mul(1_000_000))
        .filter(|time| *time > 0)
        .unwrap_or(received)
}

pub(crate) fn position_metrics(row: &Value, quote: &str, time: i64) -> Vec<RiskMetric> {
    let mode = match row.pointer("/leverage/type").and_then(Value::as_str) {
        Some("cross") => Some(MarginMode::Cross),
        Some("isolated") => Some(MarginMode::Isolated),
        _ => None,
    };
    [
        ("liquidationPx", RiskMetricKind::LiquidationPrice),
        ("positionValue", RiskMetricKind::PositionNotional),
    ]
    .into_iter()
    .filter_map(|(field, kind)| {
        // Explicit null clears a prior liquidation price; absence does not refresh it.
        let value = row.get(field)?;
        let mut metric = RiskMetric::new(
            kind,
            decimal(value),
            time,
            &format!("Hyperliquid clearinghouseState.position.{field}"),
        );
        metric.margin_mode = mode;
        metric.currency = Some(quote.into());
        Some(metric)
    })
    .collect()
}

/// The weakest independent cross pool, not a sum across DEXs and not a position MMR.
/// Unified/portfolio balances use spot collateral rules, so the classic ratio is explicitly unavailable.
pub(crate) fn account_metrics(
    spot: &Value,
    states: &[(String, Value)],
    received: i64,
) -> Vec<RiskMetric> {
    let mut metric = RiskMetric::new(
        RiskMetricKind::AccountMaintenanceRatio,
        None,
        received,
        "Hyperliquid: cross pool ratio unavailable (unified/portfolio or missing positive equity)",
    );
    if spot.get("tokenToAvailableAfterMaintenance").is_some() {
        return vec![metric];
    }
    // A pool with maintenance but no positive equity must not disappear behind a safer pool.
    if states.iter().any(|(_, state)| {
        let maintenance = state.get("crossMaintenanceMarginUsed").and_then(decimal);
        let equity = state
            .pointer("/crossMarginSummary/accountValue")
            .and_then(decimal);
        maintenance.is_none_or(|m| m < Decimal::ZERO)
            || maintenance
                .is_some_and(|m| m > Decimal::ZERO && equity.is_none_or(|e| e <= Decimal::ZERO))
    }) {
        return vec![metric];
    }
    let worst = states
        .iter()
        .filter_map(|(dex, state)| {
            let maintenance = decimal(state.get("crossMaintenanceMarginUsed")?)?;
            let equity = decimal(state.pointer("/crossMarginSummary/accountValue")?)?;
            if maintenance < Decimal::ZERO || equity <= Decimal::ZERO {
                return None;
            }
            Some((
                maintenance.checked_div(equity)?,
                dex,
                observation_time(state, received),
            ))
        })
        .max_by_key(|(ratio, _, _)| *ratio);
    if let Some((ratio, dex, _)) = worst {
        let time = states
            .iter()
            .map(|(_, state)| observation_time(state, received))
            .min()
            .unwrap_or(received);
        metric = RiskMetric::new(
            RiskMetricKind::AccountMaintenanceRatio,
            Some(ratio),
            time,
            &format!(
                "Hyperliquid worst cross pool [{}]: crossMaintenanceMarginUsed / crossMarginSummary.accountValue",
                if dex.is_empty() { "default" } else { dex }
            ),
        );
        metric.margin_mode = Some(MarginMode::Cross);
    }
    vec![metric]
}

fn decimal(value: &Value) -> Option<Decimal> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_number().map(ToString::to_string))?
        .parse()
        .ok()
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
                venue: Venue::Hyperliquid,
                account_id: "main".into(),
            },
            instruments: ["BTC", "ETH"]
                .into_iter()
                .map(|instrument| AccountInstrument {
                    key: AccountInstrumentKey {
                        market_type: MarketType::Futures,
                        instrument: instrument.into(),
                    },
                    base_asset: instrument.into(),
                    quote_asset: "USDC".into(),
                    settle_asset: Some("USDC".into()),
                })
                .collect(),
        }
    }

    #[test]
    fn funding_payment_id_keeps_coin_namespaces_distinct_at_one_timestamp() {
        assert_eq!(
            funding_payment_id("BTC", 1_700_000_000_000),
            "BTC-1700000000000"
        );
        assert_eq!(
            funding_payment_id("xyz:BTC", 1_700_000_000_000),
            "xyz:BTC-1700000000000"
        );
        assert_ne!(
            funding_payment_id("BTC", 1_700_000_000_000),
            funding_payment_id("ETH", 1_700_000_000_000)
        );
    }

    #[test]
    fn funding_history_id_matches_private_ws_for_each_coin_and_requires_time() {
        let time = 1_700_000_000_000_u64;
        let events = crate::account::shared::account_stream::parse(
            &json!({
                "channel":"userFundings",
                "data":{"fundings":[
                    {"delta":{"type":"funding","coin":"BTC","usdc":"0.125"},"time":time},
                    {"delta":{"type":"funding","coin":"ETH","usdc":"-0.25"},"time":time}
                ]}
            }),
            &funding_request(),
            MarketType::Futures,
        )
        .unwrap();
        let ids: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                AccountEvent::Funding(payment) => Some(payment.payment_id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                funding_payment_id("BTC", time),
                funding_payment_id("ETH", time)
            ]
        );
        assert!(matches!(
            crate::account::shared::account_stream::parse(
                &json!({
                    "channel":"userFundings",
                    "data":{"fundings":[{"delta":{"type":"funding","coin":"BTC","usdc":"0.125"}}]}
                }),
                &funding_request(),
                MarketType::Futures,
            ),
            Err(arb_ports::AccountDataError::Transport(message))
                if message == "Hyperliquid funding omitted valid time"
        ));
    }

    #[test]
    fn fields_keep_native_units_and_worst_pool_is_not_a_probability() {
        let row = json!({"liquidationPx":"80","positionValue":"200","leverage":{"type":"isolated","value":2}});
        let metrics = position_metrics(&row, "USDH", 123);
        assert_eq!(metrics[0].value, Some(Decimal::from(80)));
        assert_eq!(metrics[1].value, Some(Decimal::from(200)));
        assert_eq!(metrics[1].currency.as_deref(), Some("USDH"));
        assert_eq!(metrics[0].margin_mode, Some(MarginMode::Isolated));
        assert!(
            metrics
                .iter()
                .all(|m| m.kind != RiskMetricKind::MaintenanceMarginRate)
        );
        assert_eq!(
            position_metrics(&json!({"liquidationPx":null}), "USDC", 124)[0].value,
            None
        );
        assert!(position_metrics(&json!({}), "USDC", 125).is_empty());
        let pools = vec![
            (
                String::new(),
                json!({"crossMaintenanceMarginUsed":"1","crossMarginSummary":{"accountValue":"10"},"time":1}),
            ),
            (
                "xyz".into(),
                json!({"crossMaintenanceMarginUsed":"20","crossMarginSummary":{"accountValue":"10"},"time":2}),
            ),
        ];
        let metric = &account_metrics(&json!({}), &pools, 3_000_000)[0];
        assert_eq!(metric.value, Some(Decimal::TWO));
        assert!(metric.source.contains("[xyz]"));
        assert_eq!(metric.observed_at_ns, 1_000_000);
        assert_eq!(
            account_metrics(
                &json!({"tokenToAvailableAfterMaintenance":[]}),
                &pools,
                3_000_000
            )[0]
            .value,
            None
        );
        let mut insolvent = pools;
        insolvent[1].1["crossMarginSummary"]["accountValue"] = json!("0");
        assert_eq!(
            account_metrics(&json!({}), &insolvent, 3_000_000)[0].value,
            None
        );
    }
}
