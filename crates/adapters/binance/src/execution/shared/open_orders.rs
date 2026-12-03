//! Binance execution response helpers for enumerating live orders.
//!
//! Product adapters supply the already authenticated response and market identity; this module
//! validates the common array and order identity fields. It performs no requests and does not
//! decide cancellation or account lifecycle behavior.

use crate::shared::private::{
    BinanceCredentials, header, local_client_order_id, sign, unix_millis,
};
use arb_domain::{MarketType, OrderLocator, Venue};
use arb_ports::OrderExecutionError;
use reqwest::Method;
use serde_json::Value;

pub(crate) async fn signed_open_orders(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    base: &str,
    path: &str,
    recv_window_ms: u64,
) -> Result<Value, OrderExecutionError> {
    let timestamp = unix_millis().map_err(OrderExecutionError::Authentication)?;
    let payload = format!("recvWindow={recv_window_ms}&timestamp={timestamp}");
    let signature =
        sign(credentials.api_secret(), &payload).map_err(OrderExecutionError::Authentication)?;
    let response = client
        .request(
            Method::GET,
            format!("{base}{path}?{payload}&signature={signature}"),
        )
        .header(
            "X-MBX-APIKEY",
            header(credentials.api_key()).map_err(OrderExecutionError::Authentication)?,
        )
        .send()
        .await
        .map_err(|error| OrderExecutionError::Transport(error.without_url().to_string()))?;
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| OrderExecutionError::Protocol(format!("invalid Binance JSON: {error}")))?;
    if !(200..300).contains(&status) || value.get("code").is_some() {
        let code = value.get("code").and_then(Value::as_i64).ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Binance open-orders rejection omitted a valid code".into(),
            )
        })?;
        let message = value
            .get("msg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Binance open-orders rejection omitted a valid message".into(),
                )
            })?;
        return Err(crate::shared::private::order_rejection(
            status,
            code.to_string(),
            message,
        ));
    }
    Ok(value)
}

pub(crate) fn parse_open_orders(
    value: &Value,
    market_type: MarketType,
    scope: Option<&str>,
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    let rows = value.as_array().ok_or_else(|| {
        OrderExecutionError::Protocol("Binance open-orders response is not an array".into())
    })?;
    rows.iter()
        .filter_map(|row| parse_open_order(row, market_type, scope).transpose())
        .collect()
}

/// `scope` is the single instrument a card liquidation verifies; `None` means the whole account
/// product. An unsupported conditional order outside the scope is skipped, never returned as a
/// normal locator.
fn parse_open_order(
    row: &Value,
    market_type: MarketType,
    scope: Option<&str>,
) -> Result<Option<OrderLocator>, OrderExecutionError> {
    let symbol = row
        .get("symbol")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Binance open-orders row omitted symbol".into())
        })?;
    if let Some(order_type) = conditional_type(row) {
        if scope.is_some_and(|scope| scope != symbol) {
            return Ok(None);
        }
        return Err(OrderExecutionError::Protocol(format!(
            "Binance open-orders contains unsupported conditional order type {order_type}; reset is blocked"
        )));
    }
    let order_id = row
        .get("orderId")
        .and_then(value_as_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Binance open-orders row omitted orderId".into())
        })?;
    let client_id = row
        .get("clientOrderId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(local_client_order_id);
    OrderLocator::existing(Venue::Binance, market_type, symbol, order_id, client_id)
        .ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Binance open-orders row has invalid order identity".into(),
            )
        })
        .map(Some)
}

/// Rejects order types that this adapter cannot query, cancel, or otherwise reconcile safely.
///
/// Binance returns conditional orders in the ordinary open-order response for some products and
/// exposes newer algo orders through a separate endpoint. Reset must stop before presenting such
/// an order as a normal locator because the normal query/cancel contract cannot address it.
/// With a card `scope`, only algo orders on that instrument (or without a symbol) block.
pub(crate) fn reject_open_algo_orders(
    value: &Value,
    scope: Option<&str>,
) -> Result<(), OrderExecutionError> {
    let rows = value.as_array().ok_or_else(|| {
        OrderExecutionError::Protocol("Binance open-algo-orders response is not an array".into())
    })?;
    let blocking = rows
        .iter()
        .filter(|row| {
            scope.is_none_or(|scope| {
                row.get("symbol")
                    .and_then(Value::as_str)
                    .is_none_or(|symbol| symbol == scope)
            })
        })
        .count();
    if blocking == 0 {
        return Ok(());
    }
    Err(OrderExecutionError::Protocol(format!(
        "Binance returned {blocking} unsupported open algo order(s); reset is blocked"
    )))
}

fn conditional_type(row: &Value) -> Option<&str> {
    ["type", "origType", "orderType"]
        .into_iter()
        .filter_map(|field| row.get(field).and_then(Value::as_str))
        .find(|order_type| is_conditional_type(order_type))
}

fn is_conditional_type(order_type: &str) -> bool {
    matches!(
        order_type,
        "STOP"
            | "STOP_MARKET"
            | "TAKE_PROFIT"
            | "TAKE_PROFIT_MARKET"
            | "TRAILING_STOP_MARKET"
            | "STOP_LOSS"
            | "STOP_LOSS_LIMIT"
            | "TAKE_PROFIT_LIMIT"
    )
}

fn value_as_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_a_normal_limit_order() {
        let value = json!([{
            "symbol": "BTCUSDT",
            "orderId": 7,
            "clientOrderId": "client-7",
            "type": "LIMIT",
            "origType": "LIMIT"
        }]);
        assert!(parse_open_orders(&value, MarketType::UsdmFutures, None).is_ok());
    }

    #[test]
    fn rejects_conditional_order_from_ordinary_response() {
        let value = json!([{
            "symbol": "BTCUSDT",
            "orderId": 7,
            "type": "LIMIT",
            "origType": "TRAILING_STOP_MARKET"
        }]);
        let error = parse_open_orders(&value, MarketType::UsdmFutures, None).unwrap_err();
        assert!(error.to_string().contains("conditional order type"));
        assert!(parse_open_orders(&value, MarketType::UsdmFutures, Some("BTCUSDT")).is_err());
        let other = parse_open_orders(&value, MarketType::UsdmFutures, Some("ETHUSDT"));
        assert!(other.unwrap().is_empty());
    }

    #[test]
    fn rejects_non_empty_algo_response_and_accepts_empty_response() {
        assert!(reject_open_algo_orders(&json!([]), None).is_ok());
        let rows = json!([{
            "algoId": 11,
            "symbol": "BTCUSDT",
            "orderType": "TAKE_PROFIT"
        }]);
        let error = reject_open_algo_orders(&rows, None).unwrap_err();
        assert!(error.to_string().contains("open algo order"));
        // Single-card liquidation: only an algo order on the card's own instrument blocks.
        assert!(reject_open_algo_orders(&rows, Some("BTCUSDT")).is_err());
        assert!(reject_open_algo_orders(&rows, Some("ETHUSDT")).is_ok());
        assert!(reject_open_algo_orders(&json!([{"algoId": 12}]), Some("ETHUSDT")).is_err());
    }
}
