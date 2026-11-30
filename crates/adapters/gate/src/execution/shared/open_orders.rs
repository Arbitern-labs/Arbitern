//! Gate 私有 REST 当前未完成订单的全量枚举和条件单安全检查辅助。
//! 输入已有签名客户端与产品身份，先读取独立 price-order 端点阻断仍可能触发的条件单，再输出带原生订单 ID 的统一定位器并穷尽普通订单分页。
//! 本模块不撤单、不执行条件单、不查询成交状态，也不把缺失或非法的原生订单身份静默丢弃。

use crate::shared::private::{GateCredentials, GatePrivateRestError, signed_request};
use arb_domain::{MarketType, OrderLocator, Venue};
use arb_ports::OrderExecutionError;
use reqwest::Method;
use serde_json::Value;
use std::collections::HashMap;

const FUTURES_ORDER_PAGE_LIMIT: usize = 100;
const FUTURES_PRICE_ORDER_PAGE_LIMIT: usize = 100;
const SPOT_PAGE_LIMIT: usize = 100;

pub(crate) async fn spot(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    venue: Venue,
    market_type: MarketType,
    account: &'static str,
    _instruments: &[String],
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    ensure_no_spot_price_orders(client, credentials, account).await?;
    let mut page = 1_usize;
    let mut orders = Vec::new();
    let mut totals = HashMap::<String, usize>::new();
    let mut counts = HashMap::<String, usize>::new();
    loop {
        let query = format!("page={page}&limit={SPOT_PAGE_LIMIT}&account={account}");
        let value = get(client, credentials, "/spot/open_orders", &query).await?;
        let groups = value.as_array().ok_or_else(|| {
            OrderExecutionError::Protocol("Gate spot open-orders response is not an array".into())
        })?;
        if groups.is_empty() {
            if totals
                .iter()
                .any(|(pair, total)| counts.get(pair).copied().unwrap_or_default() < *total)
            {
                return Err(OrderExecutionError::Protocol(
                    "Gate spot open-orders pagination ended before every pair was complete".into(),
                ));
            }
            break;
        }
        for group in groups {
            let pair = required_text(group, "currency_pair")?.to_owned();
            let total = required_usize(group, "total")?;
            let rows = group
                .get("orders")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Gate spot open-orders group omitted orders array".into(),
                    )
                })?;
            let expected = totals.entry(pair.clone()).or_insert(total);
            if *expected != total {
                *expected = (*expected).max(total);
            }
            let count = counts.entry(pair.clone()).or_default();
            for row in rows {
                let order_id = required_id(row, "id")?;
                let client_id = gate_client_id(row);
                orders.push(existing(venue, market_type, &pair, order_id, client_id)?);
            }
            *count += rows.len();
            if *count < *expected && rows.is_empty() {
                return Err(OrderExecutionError::Protocol(format!(
                    "Gate spot open-orders pair {pair} returned an empty incomplete page"
                )));
            }
        }
        let page_had_full_group = groups.iter().any(|group| {
            group
                .get("orders")
                .and_then(Value::as_array)
                .is_some_and(|rows| rows.len() == SPOT_PAGE_LIMIT)
        });
        let all_groups_complete = totals
            .iter()
            .all(|(pair, total)| counts.get(pair).copied().unwrap_or_default() >= *total);
        if all_groups_complete && !page_had_full_group {
            break;
        }
        if !page_had_full_group && !all_groups_complete {
            return Err(OrderExecutionError::Protocol(
                "Gate spot open-orders page ended before every pair was complete".into(),
            ));
        }
        page = page.checked_add(1).ok_or_else(|| {
            OrderExecutionError::Protocol("Gate spot open-orders page overflow".into())
        })?;
    }
    Ok(orders)
}

pub(crate) async fn futures(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    venue: Venue,
    market_type: MarketType,
    _instruments: &[String],
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    ensure_no_futures_price_orders(client, credentials).await?;
    let mut offset = 0_usize;
    let mut orders = Vec::new();
    loop {
        let query = futures_order_query(offset);
        let value = get(client, credentials, "/futures/usdt/orders", &query).await?;
        let rows = value.as_array().ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Gate futures open-orders response is not an array".into(),
            )
        })?;
        for row in rows {
            let instrument = required_text(row, "contract")?;
            let order_id = required_id(row, "id")?;
            orders.push(existing(
                venue,
                market_type,
                instrument,
                order_id,
                gate_client_id(row),
            )?);
        }
        if rows.len() < FUTURES_ORDER_PAGE_LIMIT {
            break;
        }
        offset = offset.checked_add(rows.len()).ok_or_else(|| {
            OrderExecutionError::Protocol("Gate futures open-orders offset overflow".into())
        })?;
    }
    Ok(orders)
}

/// Gate exposes price-triggered orders through a separate endpoint from ordinary open orders.
/// Reset must refuse to proceed when one of those rows exists because this module intentionally
/// has no conditional-order cancellation or execution path.
async fn ensure_no_spot_price_orders(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    account: &str,
) -> Result<(), OrderExecutionError> {
    let account = match account {
        "margin" => "margin",
        _ => "normal",
    };
    let mut offset = 0_usize;
    loop {
        let query =
            format!("status=open&limit={SPOT_PAGE_LIMIT}&offset={offset}&account={account}");
        let value = get(client, credentials, "/spot/price_orders", &query).await?;
        let rows = value.as_array().ok_or_else(|| {
            OrderExecutionError::Protocol("Gate spot price-orders response is not an array".into())
        })?;
        if !rows.is_empty() {
            return Err(OrderExecutionError::Protocol(
                "Gate reset blocked: open spot conditional orders remain".into(),
            ));
        }
        if rows.len() < SPOT_PAGE_LIMIT {
            return Ok(());
        }
        offset = offset.checked_add(rows.len()).ok_or_else(|| {
            OrderExecutionError::Protocol("Gate spot price-orders offset overflow".into())
        })?;
    }
}

async fn ensure_no_futures_price_orders(
    client: &reqwest::Client,
    credentials: &GateCredentials,
) -> Result<(), OrderExecutionError> {
    let mut offset = 0_usize;
    loop {
        let query = futures_price_order_query(offset);
        let value = get(client, credentials, "/futures/usdt/price_orders", &query).await?;
        let rows = value.as_array().ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Gate futures price-orders response is not an array".into(),
            )
        })?;
        if !rows.is_empty() {
            return Err(OrderExecutionError::Protocol(
                "Gate reset blocked: open futures conditional orders remain".into(),
            ));
        }
        if rows.len() < FUTURES_PRICE_ORDER_PAGE_LIMIT {
            return Ok(());
        }
        offset = offset.checked_add(rows.len()).ok_or_else(|| {
            OrderExecutionError::Protocol("Gate futures price-orders offset overflow".into())
        })?;
    }
}

fn futures_order_query(offset: usize) -> String {
    format!("status=open&limit={FUTURES_ORDER_PAGE_LIMIT}&offset={offset}")
}

fn futures_price_order_query(offset: usize) -> String {
    format!("status=open&limit={FUTURES_PRICE_ORDER_PAGE_LIMIT}&offset={offset}")
}

pub(crate) async fn cross_ex(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    market_type: MarketType,
    _instruments: &[String],
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    let value = get(client, credentials, "/crossex/open_orders", "").await?;
    let rows = value.as_array().ok_or_else(|| {
        OrderExecutionError::Protocol("Gate CrossEx open-orders response is not an array".into())
    })?;
    let expected_business = match market_type {
        MarketType::Spot | MarketType::CrossMargin => "SPOT",
        MarketType::Futures | MarketType::Swap | MarketType::UsdmFutures => "FUTURE",
        _ => {
            return Err(OrderExecutionError::UnsupportedMarket {
                venue: Venue::GateCrossEx.as_str(),
                market_type: market_type.as_str(),
                detail: "Gate CrossEx open-orders only supports spot, margin and futures products",
            });
        }
    };
    let mut orders = Vec::new();
    for row in rows {
        if required_text(row, "business_type")? != expected_business {
            continue;
        }
        let instrument = required_text(row, "symbol")?;
        let order_id = required_id(row, "order_id")?;
        let client_id = row
            .get("client_order_id")
            .or_else(|| row.get("text"))
            .and_then(value_as_string)
            .and_then(|value| strip_gate_prefix(&value).map(str::to_owned));
        orders.push(existing(
            Venue::GateCrossEx,
            market_type,
            instrument,
            order_id,
            client_id.as_deref(),
        )?);
    }
    Ok(orders)
}

pub(crate) fn stock(
    value: &Value,
    instruments: &[String],
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    let rows = value.get("list").and_then(Value::as_array).ok_or_else(|| {
        OrderExecutionError::Protocol("Gate Stock open-orders response omitted list".into())
    })?;
    let mut orders = Vec::new();
    for row in rows {
        let instrument = required_text(row, "symbol")?;
        let order_id = required_id(row, "order_id")?;
        orders.push(existing(
            Venue::Gate,
            MarketType::Stock,
            instrument,
            order_id,
            row.get("client_order_id")
                .and_then(value_as_string)
                .as_deref(),
        )?);
    }
    let _ = instruments;
    Ok(orders)
}

async fn get(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    path: &str,
    query: &str,
) -> Result<Value, OrderExecutionError> {
    let response = signed_request(client, credentials, Method::GET, path, query, "", &[])
        .await
        .map_err(GatePrivateRestError::into_order)?;
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| OrderExecutionError::Protocol(format!("invalid Gate JSON: {error}")))?;
    if !(200..300).contains(&status) {
        return Err(OrderExecutionError::rejected(
            status,
            value
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("gate_error"),
            format!(
                "{path}: {}",
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown Gate rejection")
            ),
        ));
    }
    Ok(value)
}

fn existing(
    venue: Venue,
    market_type: MarketType,
    instrument: &str,
    order_id: String,
    client_id: Option<&str>,
) -> Result<OrderLocator, OrderExecutionError> {
    OrderLocator::existing(venue, market_type, instrument, order_id, client_id).ok_or_else(|| {
        OrderExecutionError::Protocol("Gate open-orders row has an invalid order identity".into())
    })
}

fn required_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, OrderExecutionError> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Gate open-orders omitted {field}")))
}

fn required_usize(row: &Value, field: &str) -> Result<usize, OrderExecutionError> {
    row.get(field)
        .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Gate open-orders has invalid {field}"))
        })
}

fn required_id(row: &Value, field: &str) -> Result<String, OrderExecutionError> {
    row.get(field)
        .and_then(value_as_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Gate open-orders omitted {field}")))
}

fn value_as_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
}

fn gate_client_id(row: &Value) -> Option<&str> {
    row.get("text")
        .and_then(Value::as_str)
        .and_then(strip_gate_prefix)
}

fn strip_gate_prefix(value: &str) -> Option<&str> {
    let value = value.strip_prefix("t-").unwrap_or(value);
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stock_parser_requires_native_id_and_keeps_external_client_placeholder() {
        let orders = stock(
            &json!({"list": [{"symbol": "AAPL", "order_id": "42"}]}),
            &[],
        )
        .unwrap();
        assert_eq!(orders[0].venue_order_id.as_deref(), Some("42"));
        assert_eq!(orders[0].client_order_id.as_str(), "operator-existing");
    }

    #[test]
    fn stock_parser_rejects_missing_native_id() {
        assert!(stock(&json!({"list": [{"symbol": "AAPL"}]}), &[]).is_err());
    }

    #[test]
    fn gate_client_id_strips_native_text_prefix() {
        assert_eq!(
            gate_client_id(&json!({"text": "t-client_1"})),
            Some("client_1")
        );
        assert_eq!(gate_client_id(&json!({"text": "web"})), Some("web"));
    }

    #[test]
    fn futures_open_order_requests_use_supported_page_limits() {
        assert_eq!(
            futures_price_order_query(0),
            "status=open&limit=100&offset=0"
        );
        assert_eq!(futures_order_query(0), "status=open&limit=100&offset=0");
        assert_eq!(futures_order_query(100), "status=open&limit=100&offset=100");
    }
}
