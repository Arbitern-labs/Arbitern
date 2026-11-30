//! Aster execution response helpers for enumerating live orders.
//!
//! Product adapters supply the authenticated response and market identity; this module validates
//! the common Binance-compatible array and order identity fields without owning requests.

use arb_domain::{MarketType, OrderLocator, Venue};
use arb_ports::OrderExecutionError;
use serde_json::Value;

pub(crate) fn parse_open_orders(
    value: &Value,
    market_type: MarketType,
    scope: Option<&str>,
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    let rows = value.as_array().ok_or_else(|| {
        OrderExecutionError::Protocol("Aster open-orders response is not an array".into())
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
            OrderExecutionError::Protocol("Aster open-orders row omitted symbol".into())
        })?;
    if let Some(order_type) = conditional_type(row) {
        if scope.is_some_and(|scope| scope != symbol) {
            return Ok(None);
        }
        return Err(OrderExecutionError::Protocol(format!(
            "Aster open-orders contains unsupported conditional order type {order_type}; reset is blocked"
        )));
    }
    let order_id = row
        .get("orderId")
        .and_then(value_as_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Aster open-orders row omitted orderId".into())
        })?;
    OrderLocator::existing(
        Venue::Aster,
        market_type,
        symbol,
        order_id,
        row.get("origClientOrderId")
            .or_else(|| row.get("clientOrderId"))
            .and_then(Value::as_str),
    )
    .ok_or_else(|| {
        OrderExecutionError::Protocol("Aster open-orders row has invalid order identity".into())
    })
    .map(Some)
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
            "origClientOrderId": "client-7",
            "type": "LIMIT",
            "origType": "LIMIT"
        }]);
        assert!(parse_open_orders(&value, MarketType::Futures, None).is_ok());
    }

    #[test]
    fn rejects_conditional_order_from_ordinary_response() {
        let value = json!([{
            "symbol": "BTCUSDT",
            "orderId": 7,
            "type": "LIMIT",
            "orderType": "STOP_MARKET"
        }]);
        let error = parse_open_orders(&value, MarketType::Futures, None).unwrap_err();
        assert!(error.to_string().contains("conditional order type"));
        assert!(parse_open_orders(&value, MarketType::Futures, Some("BTCUSDT")).is_err());
        let other = parse_open_orders(&value, MarketType::Futures, Some("ETHUSDT"));
        assert!(other.unwrap().is_empty());
    }
}
