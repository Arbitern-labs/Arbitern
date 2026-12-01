//! Binance USDⓈ-M/Portfolio-Margin UM 风险字段的纯协议解析。
//!
//! 本模块只把 Binance 的持仓风险、ADL 和账户专属杠杆档位 wire 字段转换成统一风险观测；
//! HTTP 请求、缓存生命周期、账户快照覆盖和交易执行不属于本模块。缺失字段表示本帧未提供，
//! 空字段表示该观测明确失效，调用方负责决定何时保留旧观测。

use arb_domain::{
    AccountInstrument, AccountPosition, AccountSnapshotRequest, MarginMode, PositionSide,
    RiskMetric, RiskMetricKind,
};
use rust_decimal::Decimal;
use serde_json::Value;

/// One account-specific Binance maintenance bracket.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LeverageBracket {
    pub(crate) bracket: u64,
    pub(crate) notional_floor: Decimal,
    pub(crate) notional_cap: Decimal,
    pub(crate) maintenance_margin_ratio: Decimal,
    pub(crate) cumulative: Decimal,
}

/// Brackets for one symbol, including Binance's account-specific notional coefficient.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SymbolLeverageBrackets {
    pub(crate) symbol: String,
    pub(crate) notional_coef: Decimal,
    pub(crate) brackets: Vec<LeverageBracket>,
    pub(crate) observed_at_ns: i64,
    pub(crate) source: String,
}

/// Parses `/fapi/v1/leverageBracket` or `/papi/v1/um/leverageBracket`.
pub(crate) fn parse_leverage_brackets(
    value: &Value,
    observed_at_ns: i64,
    source: &str,
) -> Result<Vec<SymbolLeverageBrackets>, String> {
    let rows = value
        .as_array()
        .map(Vec::as_slice)
        .or_else(|| value.is_object().then_some(std::slice::from_ref(value)))
        .ok_or_else(|| "Binance leverageBracket response is not an array/object".to_owned())?;
    let mut parsed = Vec::with_capacity(rows.len());
    for row in rows {
        let symbol = row
            .get("symbol")
            .and_then(Value::as_str)
            .filter(|symbol| !symbol.is_empty())
            .ok_or_else(|| "Binance leverageBracket row omitted symbol".to_owned())?;
        let notional_coef = optional_decimal(row, "notionalCoef")?.unwrap_or(Decimal::ONE);
        if notional_coef <= Decimal::ZERO {
            return Err(format!(
                "Binance leverageBracket {symbol} has invalid notionalCoef"
            ));
        }
        let bracket_rows = row
            .get("brackets")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("Binance leverageBracket {symbol} omitted brackets"))?;
        let mut brackets = Vec::with_capacity(bracket_rows.len());
        for bracket in bracket_rows {
            let bracket_id = required_u64(bracket, "bracket")?;
            let floor = required_decimal(bracket, "notionalFloor")?;
            let cap = required_decimal(bracket, "notionalCap")?;
            let rate = required_decimal(bracket, "maintMarginRatio")?;
            let cumulative = required_decimal(bracket, "cum")?;
            if floor < Decimal::ZERO
                || cap <= floor
                || rate < Decimal::ZERO
                || cumulative < Decimal::ZERO
            {
                return Err(format!(
                    "Binance leverageBracket {symbol} has invalid bracket {bracket_id}"
                ));
            }
            brackets.push(LeverageBracket {
                bracket: bracket_id,
                notional_floor: floor,
                notional_cap: cap,
                maintenance_margin_ratio: rate,
                cumulative,
            });
        }
        if brackets.is_empty() {
            return Err(format!("Binance leverageBracket {symbol} has no brackets"));
        }
        brackets.sort_by_key(|left| left.notional_floor);
        parsed.push(SymbolLeverageBrackets {
            symbol: symbol.to_owned(),
            notional_coef,
            brackets,
            observed_at_ns,
            source: source.into(),
        });
    }
    Ok(parsed)
}

/// Adds all risk observations available in one REST row set to already-normalized positions.
///
/// `account_rows` is `/fapi/v3/account.positions` for normal USDⓈ-M or the array returned by
/// `/papi/v1/um/positionRisk` for PM UM. `position_risk_rows` is the optional normal USDⓈ-M
/// `/fapi/v2/positionRisk` result, or PM UM account detail `/papi/v2/um/account.positions`.
/// Matching is exact on both configured symbol and position side.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enrich_positions(
    positions: &mut [AccountPosition],
    request: &AccountSnapshotRequest,
    account_rows: &[Value],
    position_risk_rows: Option<&[Value]>,
    adl_rows: Option<&[Value]>,
    adl_observed_at_ns: Option<i64>,
    brackets: Option<&[SymbolLeverageBrackets]>,
    observed_at_ns: i64,
    source: &str,
    forced_margin_mode: Option<MarginMode>,
) {
    for position in positions.iter_mut() {
        if position.quantity.is_zero() {
            continue;
        }
        let account_row = matching_position_row(account_rows, position);
        let position_risk_row =
            position_risk_rows.and_then(|rows| matching_position_row(rows, position));
        let adl_row = adl_rows.and_then(|rows| matching_adl_row(rows, position));
        let bracket = brackets.and_then(|rows| {
            rows.iter()
                .find(|row| row.symbol == position.key.instrument)
        });
        let settle_asset = request
            .instruments
            .iter()
            .find(|instrument| {
                instrument.key.market_type == position.key.market_type
                    && instrument.key.instrument == position.key.instrument
            })
            .and_then(|instrument| instrument.settle_asset.as_deref());
        position.risk_metrics = metrics_from_rows(
            position,
            account_row,
            position_risk_row,
            adl_row,
            adl_observed_at_ns,
            bracket,
            settle_asset,
            observed_at_ns,
            source,
            forced_margin_mode,
        );
    }
}

/// Parses native risk fields from a private-stream position row. Binance's documented
/// `ACCOUNT_UPDATE` does not normally include mark/liquidation/ADL fields, so this emits only
/// fields actually present in a frame and never invents a value from quantity or entry price.
pub(crate) fn metrics_from_stream_row(
    position: &AccountPosition,
    instrument: &AccountInstrument,
    row: &Value,
    observed_at_ns: i64,
    source: &str,
    forced_margin_mode: Option<MarginMode>,
) -> Vec<RiskMetric> {
    if position.quantity.is_zero() {
        return Vec::new();
    }
    metrics_from_rows(
        position,
        Some(row),
        None,
        None,
        None,
        None,
        instrument.settle_asset.as_deref(),
        observed_at_ns,
        source,
        forced_margin_mode,
    )
}

/// Parses Binance Portfolio Margin's account-level equity-to-maintenance ratio.
///
/// `uniMMR` from `/papi/v1/account` and `u` from `riskLevelChange` have the same
/// native direction: larger values mean more equity per unit of maintenance. Keep
/// that raw value in the unified metric; the Engine applies the reciprocal when it
/// needs maintenance-to-equity risk direction. A present but malformed field emits
/// an explicit empty metric so a newer authoritative frame can clear stale data.
pub(crate) fn account_equity_to_maintenance_metric(
    value: &Value,
    field: &str,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let Some(raw) = value.get(field) else {
        return Vec::new();
    };
    vec![RiskMetric::new(
        RiskMetricKind::AccountEquityToMaintenance,
        parse_decimal_value(raw),
        observed_at_ns,
        source,
    )]
}

/// The account supervisor already fetches this response on its normal reconciliation cycle.
/// Preserve missing native capacity as unavailable; a product wallet balance is not PM margin.
pub(crate) fn available_margin(
    value: Option<&Value>,
    portfolio: bool,
    observed_at_ns: i64,
) -> Vec<RiskMetric> {
    if portfolio {
        // PM documents this field as empty for some accounts. An unsupported amount must not
        // manufacture a permanent opening block; native refusals still stop the affected card.
        value
            .and_then(|row| row.get("totalAvailableBalance"))
            .and_then(parse_decimal_value)
            .map(|amount| {
                RiskMetric::available_margin(
                    Some(amount),
                    "USD",
                    observed_at_ns,
                    "Binance Portfolio Margin /papi/v1/account totalAvailableBalance",
                )
            })
            .into_iter()
            .collect()
    } else {
        value
            .and_then(|row| row.get("assets"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|row| {
                Some(RiskMetric::available_margin(
                    row.get("availableBalance").and_then(parse_decimal_value),
                    row.get("asset")?.as_str()?,
                    observed_at_ns,
                    "Binance USD-M /fapi/v3/account availableBalance",
                ))
            })
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn metrics_from_rows(
    position: &AccountPosition,
    account_row: Option<&Value>,
    position_risk_row: Option<&Value>,
    adl_row: Option<&Value>,
    adl_observed_at_ns: Option<i64>,
    bracket: Option<&SymbolLeverageBrackets>,
    settle_asset: Option<&str>,
    observed_at_ns: i64,
    source: &str,
    forced_margin_mode: Option<MarginMode>,
) -> Vec<RiskMetric> {
    let margin_mode = forced_margin_mode.or_else(|| {
        string_field(position_risk_row, "marginType")
            .or_else(|| string_field(account_row, "marginType"))
            .and_then(|value| match value.as_str() {
                "cross" | "crossed" => Some(MarginMode::Cross),
                "isolated" => Some(MarginMode::Isolated),
                "portfolio" | "portfolio_margin" => Some(MarginMode::Portfolio),
                _ => None,
            })
    });
    let mut metrics = Vec::new();
    let native_source = source.to_owned();
    push_metric(
        &mut metrics,
        RiskMetricKind::LiquidationPrice,
        field_decimal(position_risk_row, account_row, "liquidationPrice"),
        None,
        margin_mode,
        observed_at_ns,
        &native_source,
    );
    push_metric(
        &mut metrics,
        RiskMetricKind::MarkPrice,
        field_decimal(position_risk_row, account_row, "markPrice"),
        None,
        margin_mode,
        observed_at_ns,
        &native_source,
    );

    if let Some(currency) = settle_asset.filter(|currency| !currency.is_empty()) {
        push_metric(
            &mut metrics,
            RiskMetricKind::MaintenanceMarginAmount,
            field_decimal(position_risk_row, account_row, "maintMargin"),
            Some(currency.to_owned()),
            margin_mode,
            observed_at_ns,
            &native_source,
        );
    }

    if let (Some(bracket_set), Some(notional)) = (
        bracket,
        field_decimal(position_risk_row, account_row, "notional")
            .and_then(|value| value.map(|value| value.abs()))
            .filter(|value| *value > Decimal::ZERO),
    ) && let Some(selected) = matching_bracket(bracket_set, notional)
    {
        let mut metric = RiskMetric::new(
            RiskMetricKind::MaintenanceMarginRate,
            Some(selected.maintenance_margin_ratio),
            observed_at_ns,
            &bracket_set.source,
        );
        metric.margin_mode = margin_mode;
        metric.reference_observed_at_ns = Some(bracket_set.observed_at_ns);
        metrics.push(metric);
    }

    if let Some(adl_value) = adl_value(adl_row, position.key.side) {
        let adl_observed_at_ns = adl_observed_at_ns.unwrap_or(observed_at_ns);
        push_metric(
            &mut metrics,
            RiskMetricKind::AdlRank0To4,
            Some(adl_value),
            None,
            margin_mode,
            adl_observed_at_ns,
            &format!(
                "{source}; {}",
                if source.contains("/papi/") {
                    "/papi/v1/um/adlQuantile"
                } else {
                    "/fapi/v1/adlQuantile"
                }
            ),
        );
    }
    metrics
}

fn matching_bracket(
    bracket_set: &SymbolLeverageBrackets,
    notional: Decimal,
) -> Option<&LeverageBracket> {
    // Binance's `notionalCoef` scales the user-specific bracket boundaries. Do not infer a tier
    // from position value when the exchange has not supplied a notional field.
    let coefficient = bracket_set.notional_coef;
    bracket_set.brackets.iter().find(|bracket| {
        let Some(floor) = bracket.notional_floor.checked_mul(coefficient) else {
            return false;
        };
        let Some(cap) = bracket.notional_cap.checked_mul(coefficient) else {
            return false;
        };
        notional >= floor && notional < cap
    })
}

fn matching_position_row<'a>(rows: &'a [Value], position: &AccountPosition) -> Option<&'a Value> {
    let side = wire_position_side(position.key.side);
    rows.iter().find(|row| {
        row.get("symbol").and_then(Value::as_str) == Some(position.key.instrument.as_str())
            && row.get("positionSide").and_then(Value::as_str) == Some(side)
    })
}

fn matching_adl_row<'a>(rows: &'a [Value], position: &AccountPosition) -> Option<&'a Value> {
    rows.iter().find(|row| {
        row.get("symbol").and_then(Value::as_str) == Some(position.key.instrument.as_str())
    })
}

fn wire_position_side(side: PositionSide) -> &'static str {
    match side {
        PositionSide::Long => "LONG",
        PositionSide::Short => "SHORT",
        PositionSide::OneWay => "BOTH",
    }
}

#[allow(clippy::option_option)]
fn adl_value(row: Option<&Value>, side: PositionSide) -> Option<Option<Decimal>> {
    let row = row?;
    let quantile = row.get("adlQuantile").unwrap_or(row);
    let key = wire_position_side(side);
    if !quantile.is_object() || quantile.get(key).is_none() {
        return None;
    }
    Some(parse_decimal_value(
        quantile.get(key).unwrap_or(&Value::Null),
    ))
}

#[allow(clippy::option_option)]
fn push_metric(
    metrics: &mut Vec<RiskMetric>,
    kind: RiskMetricKind,
    value: Option<Option<Decimal>>,
    currency: Option<String>,
    margin_mode: Option<MarginMode>,
    observed_at_ns: i64,
    source: &str,
) {
    let Some(value) = value else {
        return;
    };
    let mut metric = RiskMetric::new(kind, value, observed_at_ns, source);
    metric.currency = currency;
    metric.margin_mode = margin_mode;
    metrics.push(metric);
}

#[allow(clippy::option_option)]
fn field_decimal(
    preferred: Option<&Value>,
    fallback: Option<&Value>,
    field: &str,
) -> Option<Option<Decimal>> {
    preferred
        .and_then(|row| row.get(field))
        .or_else(|| fallback.and_then(|row| row.get(field)))
        .map(parse_decimal_value)
}

fn string_field(row: Option<&Value>, field: &str) -> Option<String> {
    row.and_then(|row| row.get(field)).and_then(|value| {
        value
            .as_str()
            .map(ToOwned::to_owned)
            .or_else(|| value.as_u64().map(|value| value.to_string()))
    })
}

fn parse_decimal_value(value: &Value) -> Option<Decimal> {
    match value {
        Value::String(value) if !value.is_empty() => value.parse().ok(),
        Value::Number(value) => value.to_string().parse().ok(),
        _ => None,
    }
}

fn optional_decimal(row: &Value, field: &str) -> Result<Option<Decimal>, String> {
    match row.get(field) {
        None => Ok(None),
        Some(value) => parse_decimal_value(value)
            .map(Some)
            .ok_or_else(|| format!("Binance leverageBracket has invalid {field}")),
    }
}

fn required_decimal(row: &Value, field: &str) -> Result<Decimal, String> {
    optional_decimal(row, field)?.ok_or_else(|| format!("Binance leverageBracket omitted {field}"))
}

fn required_u64(row: &Value, field: &str) -> Result<u64, String> {
    let value = required_decimal(row, field)?;
    if value.fract().is_zero() && value >= Decimal::ZERO {
        value
            .to_string()
            .parse()
            .map_err(|_| format!("Binance leverageBracket has invalid {field}"))
    } else {
        Err(format!("Binance leverageBracket has invalid {field}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountInstrumentKey, AccountScope, MarketType, OrderSide, PositionKey, Venue,
    };

    #[test]
    fn native_available_margin_preserves_currency_and_unknown_pm_values() {
        let classic = serde_json::json!({"assets": [
            {"asset": "USDT", "availableBalance": "12.5", "walletBalance": "100"},
            {"asset": "USDC", "availableBalance": "-1"}
        ]});
        let metrics = available_margin(Some(&classic), false, 7);
        assert_eq!(metrics[0].value, Some(Decimal::new(125, 1)));
        assert_eq!(metrics[0].currency.as_deref(), Some("USDT"));
        assert_eq!(metrics[1].value, Some(Decimal::ZERO));
        assert_eq!(metrics[1].currency.as_deref(), Some("USDC"));
        let pm = serde_json::json!({"totalAvailableBalance": "8", "accountEquity": "100"});
        assert_eq!(
            available_margin(Some(&pm), true, 7)[0].value,
            Some(Decimal::from(8))
        );
        let unknown = serde_json::json!({"totalAvailableBalance": "", "accountEquity": "100"});
        assert!(available_margin(Some(&unknown), true, 7).is_empty());
        assert!(available_margin(None, true, 7).is_empty());
    }

    fn request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "test".into(),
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

    fn position(side: PositionSide) -> AccountPosition {
        AccountPosition {
            key: PositionKey {
                account: request().account,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                side,
            },
            net_side: (side == PositionSide::OneWay).then_some(OrderSide::Buy),
            quantity: Decimal::ONE,
            entry_price: Some(Decimal::new(40_000, 0)),
            liquidation_price: None,
            leverage: None,
            risk_metrics: Vec::new(),
            source_version: None,
            observed_at_ns: 1,
            source: "test".into(),
        }
    }

    #[test]
    fn parses_native_prices_amount_and_exact_side_adl() {
        let request = request();
        let mut positions = vec![position(PositionSide::Long), position(PositionSide::Short)];
        let rows = vec![
            serde_json::json!({
                "symbol":"BTCUSDT", "positionSide":"LONG", "notional":"40000",
                "markPrice":"41000", "liquidationPrice":"30000", "maintMargin":"160",
                "marginType":"isolated"
            }),
            serde_json::json!({
                "symbol":"BTCUSDT", "positionSide":"SHORT", "notional":"40000",
                "markPrice":"40900", "liquidationPrice":"50000", "maintMargin":"170",
                "marginType":"cross"
            }),
        ];
        let adl = vec![serde_json::json!({
            "symbol":"BTCUSDT", "adlQuantile":{"LONG":"2", "SHORT":"4", "BOTH":"0", "HEDGE":"1"}
        })];
        enrich_positions(
            &mut positions,
            &request,
            &rows,
            None,
            Some(&adl),
            Some(88),
            None,
            99,
            "test REST",
            None,
        );
        assert_eq!(positions[0].risk_metrics.len(), 4);
        assert!(positions[0].risk_metrics.iter().any(|metric| {
            metric.kind == RiskMetricKind::LiquidationPrice
                && metric.value == Some(Decimal::new(30_000, 0))
                && metric.margin_mode == Some(MarginMode::Isolated)
        }));
        assert!(positions[0].risk_metrics.iter().any(|metric| {
            metric.kind == RiskMetricKind::AdlRank0To4
                && metric.value == Some(Decimal::from(2))
                && metric.observed_at_ns == 88
                && metric.source.contains("/fapi/v1/adlQuantile")
        }));
        assert!(positions[1].risk_metrics.iter().any(|metric| {
            metric.kind == RiskMetricKind::AdlRank0To4
                && metric.value == Some(Decimal::from(4))
                && metric.margin_mode == Some(MarginMode::Cross)
        }));
        assert!(
            !positions[0]
                .risk_metrics
                .iter()
                .any(|metric| { metric.kind == RiskMetricKind::AdlRank1To5 })
        );
    }

    #[test]
    fn account_specific_coefficient_selects_bracket_and_keeps_reference_time() {
        let value = serde_json::json!([{
            "symbol":"BTCUSDT", "notionalCoef":"2",
            "brackets":[
                {"bracket":1,"notionalFloor":"0","notionalCap":"50000","maintMarginRatio":"0.004","cum":"0"},
                {"bracket":2,"notionalFloor":"50000","notionalCap":"250000","maintMarginRatio":"0.005","cum":"50"}
            ]
        }]);
        let brackets = parse_leverage_brackets(&value, 77, "/fapi/v1/leverageBracket").unwrap();
        let request = request();
        let mut positions = vec![position(PositionSide::Long)];
        let rows = vec![serde_json::json!({
            "symbol":"BTCUSDT", "positionSide":"LONG", "notional":"125000"
        })];
        enrich_positions(
            &mut positions,
            &request,
            &rows,
            None,
            None,
            None,
            Some(&brackets),
            99,
            "test REST",
            None,
        );
        let metric = positions[0]
            .risk_metrics
            .iter()
            .find(|metric| metric.kind == RiskMetricKind::MaintenanceMarginRate)
            .unwrap();
        assert_eq!(metric.value, Some(Decimal::new(5, 3)));
        assert_eq!(metric.reference_observed_at_ns, Some(77));
        assert!(metric.source.contains("/fapi/v1/leverageBracket"));
    }

    #[test]
    fn absent_and_empty_fields_are_distinct_and_zero_positions_are_ignored() {
        let request = request();
        let mut positions = vec![position(PositionSide::Long)];
        let empty = vec![serde_json::json!({
            "symbol":"BTCUSDT", "positionSide":"LONG", "markPrice":"",
            "liquidationPrice":"", "maintMargin":""
        })];
        enrich_positions(
            &mut positions,
            &request,
            &empty,
            None,
            None,
            None,
            None,
            4,
            "test",
            None,
        );
        assert_eq!(positions[0].risk_metrics.len(), 3);
        assert!(positions[0].risk_metrics.iter().all(|metric| {
            matches!(
                metric.kind,
                RiskMetricKind::LiquidationPrice
                    | RiskMetricKind::MarkPrice
                    | RiskMetricKind::MaintenanceMarginAmount
            ) && metric.value.is_none()
        }));

        let mut zero = position(PositionSide::Long);
        zero.quantity = Decimal::ZERO;
        enrich_positions(
            std::slice::from_mut(&mut zero),
            &request,
            &empty,
            None,
            None,
            None,
            None,
            4,
            "test",
            None,
        );
        assert!(zero.risk_metrics.is_empty());
    }

    #[test]
    fn stream_row_uses_instrument_settle_currency() {
        let request = request();
        let instrument = &request.instruments[0];
        let metrics = metrics_from_stream_row(
            &position(PositionSide::OneWay),
            instrument,
            &serde_json::json!({"markPrice":"40001", "maintMargin":"2.5"}),
            8,
            "stream",
            Some(MarginMode::Cross),
        );
        let amount = metrics
            .iter()
            .find(|metric| metric.kind == RiskMetricKind::MaintenanceMarginAmount)
            .unwrap();
        assert_eq!(amount.currency.as_deref(), Some("USDT"));
        assert_eq!(amount.value, Some(Decimal::new(25, 1)));
        let mut unknown_currency = instrument.clone();
        unknown_currency.settle_asset = None;
        assert!(
            metrics_from_stream_row(
                &position(PositionSide::OneWay),
                &unknown_currency,
                &serde_json::json!({"maintMargin":"2.5"}),
                8,
                "stream",
                None,
            )
            .is_empty()
        );
    }

    #[test]
    fn portfolio_margin_account_ratio_keeps_native_equity_direction() {
        let metrics = account_equity_to_maintenance_metric(
            &serde_json::json!({"uniMMR": "4.8"}),
            "uniMMR",
            12,
            "REST",
        );
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].kind, RiskMetricKind::AccountEquityToMaintenance);
        assert_eq!(metrics[0].value, Some(Decimal::new(48, 1)));

        let metrics =
            account_equity_to_maintenance_metric(&serde_json::json!({"u": 4.8}), "u", 13, "WS");
        assert_eq!(metrics[0].value, Some(Decimal::new(48, 1)));
        assert!(
            account_equity_to_maintenance_metric(&serde_json::json!({}), "uniMMR", 14, "REST",)
                .is_empty()
        );
        assert_eq!(
            account_equity_to_maintenance_metric(
                &serde_json::json!({"uniMMR": "invalid"}),
                "uniMMR",
                15,
                "REST",
            )[0]
            .value,
            None
        );
    }

    #[test]
    fn pm_account_detail_enriches_exact_side_without_replacing_position_facts() {
        let mut position = position(PositionSide::Long);
        let original_quantity = position.quantity;
        let rows = [serde_json::json!({
            "symbol":"BTCUSDT", "positionSide":"LONG",
            "markPrice":"40000", "liquidationPrice":"30000"
        })];
        let detail = serde_json::json!({"positions":[
            {"symbol":"BTCUSDT", "positionSide":"SHORT", "maintMargin":"999"},
            {"symbol":"BTCUSDT", "positionSide":"LONG", "maintMargin":"2.5",
             "notional":"1000", "positionAmt":"9"}
        ]});
        let brackets = parse_leverage_brackets(
            &serde_json::json!([{
                "symbol":"BTCUSDT", "brackets":[{
                    "bracket":1,"notionalFloor":"0","notionalCap":"50000",
                    "maintMarginRatio":"0.004","cum":"0"
                }]
            }]),
            7,
            "/papi/v1/um/leverageBracket",
        )
        .unwrap();
        let adl = [serde_json::json!({"symbol":"BTCUSDT", "adlQuantile":{"HEDGE":1}})];
        enrich_positions(
            std::slice::from_mut(&mut position),
            &request(),
            &rows,
            detail["positions"].as_array().map(Vec::as_slice),
            Some(&adl),
            Some(8),
            Some(&brackets),
            9,
            "/papi/v1/um/positionRisk + /papi/v2/um/account",
            Some(MarginMode::Portfolio),
        );
        assert_eq!(position.quantity, original_quantity);
        for (kind, value) in [
            (RiskMetricKind::LiquidationPrice, Decimal::from(30000)),
            (RiskMetricKind::MarkPrice, Decimal::from(40000)),
            (RiskMetricKind::MaintenanceMarginAmount, Decimal::new(25, 1)),
            (RiskMetricKind::MaintenanceMarginRate, Decimal::new(4, 3)),
        ] {
            let metric = position
                .risk_metrics
                .iter()
                .find(|metric| metric.kind == kind)
                .unwrap();
            assert_eq!(metric.value, Some(value));
            assert_eq!(metric.margin_mode, Some(MarginMode::Portfolio));
        }
        assert!(
            !position
                .risk_metrics
                .iter()
                .any(|metric| metric.kind == RiskMetricKind::AdlRank0To4)
        );
    }
}
