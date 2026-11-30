//! Bybit execution helper for complete open-order enumeration.
//!
//! The helper owns only V5 cursor traversal and common order identity parsing. Product adapters
//! provide the account-local REST client and market category; it does not submit or cancel orders.

use crate::shared::LINEAR_SETTLE_COINS;
use crate::shared::private::{BybitPrivateRest, BybitPrivateRestError};
use arb_domain::{MarketType, OrderLocator, Venue};
use arb_ports::OrderExecutionError;
use serde_json::Value;
use std::collections::HashSet;

const QUERY_ORDER_PATH: &str = "/v5/order/realtime";

pub(crate) async fn list_open_orders(
    rest: &BybitPrivateRest,
    market_type: MarketType,
    category: &'static str,
    instruments: &[String],
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    let settle_coins = if category == "spot" {
        vec![None]
    } else {
        // Bybit requires one of symbol/baseCoin/settleCoin for linear requests. Query every
        // supported linear settlement domain instead of turning the strategy catalog into a
        // symbol filter and silently missing externally-created orders. The catalog is still
        // accepted for the shared port contract and future products with another settle coin.
        let _ = instruments;
        LINEAR_SETTLE_COINS.iter().copied().map(Some).collect()
    };
    let mut orders = Vec::new();
    let mut seen = HashSet::new();
    for settle_coin in settle_coins {
        let mut cursor: Option<String> = None;
        loop {
            let query = open_orders_query(category, settle_coin, cursor.as_deref());
            let value = rest
                .signed_get(QUERY_ORDER_PATH, &query)
                .await
                .and_then(|response| {
                    response.into_value(&[], "unknown Bybit open-orders rejection")
                })
                .map_err(BybitPrivateRestError::into_prepare)?;
            let rows = value
                .pointer("/result/list")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Bybit open-orders response omitted result.list".into(),
                    )
                })?;
            for row in rows {
                let symbol = row
                    .get("symbol")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| {
                        OrderExecutionError::Protocol("Bybit open-orders row omitted symbol".into())
                    })?;
                let order_id = row
                    .get("orderId")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| {
                        OrderExecutionError::Protocol(
                            "Bybit open-orders row omitted orderId".into(),
                        )
                    })?;
                let identity = (symbol.to_owned(), order_id.to_owned());
                if !seen.insert(identity) {
                    continue;
                }
                orders.push(
                    OrderLocator::existing(
                        Venue::Bybit,
                        market_type,
                        symbol,
                        order_id,
                        row.get("orderLinkId").and_then(Value::as_str),
                    )
                    .ok_or_else(|| {
                        OrderExecutionError::Protocol(
                            "Bybit open-orders row has invalid order identity".into(),
                        )
                    })?,
                );
            }
            let next = value
                .pointer("/result/nextPageCursor")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if next.is_none() {
                break;
            }
            if next == cursor {
                return Err(OrderExecutionError::Protocol(
                    "Bybit open-orders pagination cursor stalled".into(),
                ));
            }
            cursor = next;
        }
    }
    Ok(orders)
}

fn open_orders_query(category: &str, settle_coin: Option<&str>, cursor: Option<&str>) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("category", category);
    if let Some(settle_coin) = settle_coin {
        serializer.append_pair("settleCoin", settle_coin);
    }
    serializer.append_pair("limit", "50");
    if let Some(cursor) = cursor {
        serializer.append_pair("cursor", cursor);
    }
    serializer.finish()
}

#[cfg(test)]
mod tests {
    use super::open_orders_query;

    #[test]
    fn spot_query_is_account_wide_and_includes_all_order_kinds_by_default() {
        let query = open_orders_query("spot", None, None);
        assert_eq!(query, "category=spot&limit=50");
        assert!(!query.contains("symbol="));
        assert!(!query.contains("orderFilter="));
    }

    #[test]
    fn linear_query_is_settlement_scoped_and_cursor_paginated() {
        let query = open_orders_query("linear", Some("USDC"), Some("next-page"));
        assert_eq!(
            query,
            "category=linear&settleCoin=USDC&limit=50&cursor=next-page"
        );
        assert!(!query.contains("symbol="));
        assert!(!query.contains("orderFilter="));
    }
}
