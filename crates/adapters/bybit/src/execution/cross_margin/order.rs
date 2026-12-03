//! 在 Bybit 执行域实现 Cross Margin Spot 类订单的提交与恢复。
//! 签名 REST 调用接收统一 Cross Margin 订单，并返回确认与归一化订单状态。
//! Futures 杠杆/历史行为、账户流和公开行情轮询不属于本模块。
use crate::execution::shared::open_orders::list_open_orders;
use crate::shared::private::{BybitCredentials, BybitPrivateRest, BybitPrivateRestError};
use arb_domain::{
    MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState, OrderStatus,
    PositionSide, SubmitOrder, TimeInForce, Venue,
};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderRecoveryPort};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;

const ORDER_PATH: &str = "/v5/order/create";
const QUERY_ORDER_PATH: &str = "/v5/order/realtime";
const CANCEL_ORDER_PATH: &str = "/v5/order/cancel";

#[derive(Clone)]
pub struct BybitCrossMarginOrderAdapter {
    rest: BybitPrivateRest,
}

impl BybitCrossMarginOrderAdapter {
    /// Builds a Bybit order client with a bounded request timeout.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] if the HTTP client cannot be built.
    pub fn new(credentials: BybitCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            rest: BybitPrivateRest::new(credentials)
                .map_err(BybitPrivateRestError::into_prepare)?,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BybitOrder<'a> {
    category: &'static str,
    symbol: &'a str,
    side: &'static str,
    order_type: &'static str,
    qty: String,
    price: String,
    time_in_force: &'static str,
    order_link_id: &'a str,
    position_idx: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    reduce_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_leverage: Option<u8>,
}

#[async_trait]
impl OrderExecutionPort for BybitCrossMarginOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        if order.market_type != MarketType::CrossMargin {
            return Err(unsupported(order.market_type));
        }
        let category = "spot";
        let body = serde_json::to_string(&BybitOrder {
            category,
            symbol: &order.instrument,
            side: match order.side {
                OrderSide::Buy => "Buy",
                OrderSide::Sell => "Sell",
            },
            order_type: "Limit",
            qty: order.quantity.normalize().to_string(),
            price: order.limit_price.normalize().to_string(),
            time_in_force: match order.time_in_force {
                TimeInForce::Gtc => "GTC",
                TimeInForce::Ioc => "IOC",
                TimeInForce::Fok => "FOK",
                TimeInForce::PostOnly => "PostOnly",
            },
            order_link_id: order.client_order_id.as_str(),
            position_idx: match order.position_side {
                PositionSide::OneWay => 0,
                PositionSide::Long => 1,
                PositionSide::Short => 2,
            },
            reduce_only: None,
            is_leverage: Some(1),
        })
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        let value = self
            .rest
            .signed_post(ORDER_PATH, &body)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit rejection"))
            .map_err(|error| error.into_submit(&order))?;
        let venue_order_id = value
            .pointer("/result/orderId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::indeterminate(&order, "success response has no orderId")
            })?
            .to_owned();
        Ok(OrderAcknowledgement {
            venue: Venue::Bybit,
            market_type: order.market_type,
            instrument: order.instrument,
            venue_order_id,
            client_order_id: order.client_order_id,
            immediately_filled: Decimal::ZERO,
        })
    }
}

#[async_trait]
impl OrderRecoveryPort for BybitCrossMarginOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        list_open_orders(&self.rest, MarketType::CrossMargin, "spot", instruments).await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let mut fields = vec![
            ("category", "spot".to_owned()),
            ("symbol", locator.instrument.clone()),
        ];
        if let Some(order_id) = locator.venue_order_id.as_deref() {
            fields.push(("orderId", order_id.to_owned()));
        } else {
            fields.push(("orderLinkId", locator.client_order_id.as_str().to_owned()));
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        let value = self.signed_get(QUERY_ORDER_PATH, &query, locator).await?;
        normalize_order_state(locator, &value)
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let mut body = serde_json::json!({
            "category": "spot",
            "symbol": locator.instrument,
        });
        if let Some(order_id) = locator.venue_order_id.as_deref() {
            body["orderId"] = Value::String(order_id.to_owned());
        } else {
            body["orderLinkId"] = Value::String(locator.client_order_id.to_string());
        }
        self.signed_post(CANCEL_ORDER_PATH, &body.to_string(), locator)
            .await?;
        self.query_order(locator).await
    }
}

impl BybitCrossMarginOrderAdapter {
    async fn signed_get(
        &self,
        path: &str,
        query: &str,
        locator: &OrderLocator,
    ) -> Result<Value, OrderExecutionError> {
        self.rest
            .signed_get(path, query)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit recovery rejection"))
            .map_err(|error| error.into_recovery(locator))
    }

    async fn signed_post(
        &self,
        path: &str,
        body: &str,
        locator: &OrderLocator,
    ) -> Result<Value, OrderExecutionError> {
        self.rest
            .signed_post(path, body)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit recovery rejection"))
            .map_err(|error| error.into_recovery(locator))
    }
}

fn validate(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Bybit {
        return Err(OrderExecutionError::InvalidOrder(
            "Bybit adapter received an order for another venue".into(),
        ));
    }
    if order.market_type != MarketType::CrossMargin {
        return Err(unsupported(order.market_type));
    }
    if order.position_side != PositionSide::OneWay || order.reduce_only {
        return Err(OrderExecutionError::InvalidOrder(
            "Bybit spot and margin orders do not use derivative position semantics".into(),
        ));
    }
    Ok(())
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Bybit || locator.instrument.trim().is_empty() {
        return Err(OrderExecutionError::InvalidOrder(
            "Bybit order locator has another venue or an empty instrument".into(),
        ));
    }
    if locator.market_type != MarketType::CrossMargin {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: "bybit",
        market_type: market_type.as_str(),
        detail: "this Adapter only accepts the CrossMargin market type",
    }
}

fn normalize_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let row = value
        .pointer("/result/list")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .ok_or_else(|| OrderExecutionError::InvalidOrder("Bybit query returned no order".into()))?;
    let status = match row.get("orderStatus").and_then(Value::as_str) {
        Some("New" | "Untriggered" | "Triggered") => OrderStatus::Open,
        Some("PartiallyFilled") => OrderStatus::PartiallyFilled,
        Some("Filled") => OrderStatus::Filled,
        Some("Cancelled" | "Deactivated" | "PartiallyFilledCanceled") => OrderStatus::Cancelled,
        Some("Rejected") => OrderStatus::Rejected,
        Some(other) => {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "unknown Bybit order status {other}"
            )));
        }
        None => OrderStatus::Pending,
    };
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: row
            .get("orderId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        status,
        requested_quantity: crate::shared::private::order_quantity(row, "qty")?,
        filled_quantity: crate::shared::private::order_quantity(row, "cumExecQty")?,
        average_fill_price: decimal(row, "avgPrice").filter(|price| !price.is_zero()),
        source_version: row
            .get("updatedTime")
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok()),
        observed_at_ns: unix_nanos(),
    })
}

fn decimal(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
}

fn unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_order(market_type: MarketType) -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Bybit,
            market_type,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("spot-isolation").unwrap(),
        }
    }

    #[test]
    fn rejects_futures_orders_before_network_io() {
        assert!(matches!(
            validate(&sample_order(MarketType::Futures)),
            Err(OrderExecutionError::UnsupportedMarket { .. })
        ));
    }

    #[test]
    fn normalizes_filled_order_state() {
        let locator = OrderLocator {
            venue: Venue::Bybit,
            market_type: MarketType::CrossMargin,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({"result": {"list": [{
                "orderId": "42", "orderStatus": "Filled", "qty": "2",
                "cumExecQty": "2", "avgPrice": "100", "updatedTime": "12"
            }]}}),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Filled);
        assert_eq!(state.average_fill_price, Some(Decimal::new(100, 0)));
    }
}
