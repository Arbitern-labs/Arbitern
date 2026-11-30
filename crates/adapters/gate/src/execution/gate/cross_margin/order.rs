//! 实现 Gate 经典 `CrossMargin` 的现货格式限价单提交、查询与撤单。
//! 输入统一订单或定位器，编码 `account=margin` 的签名 REST 请求并输出统一确认/状态。
//! 本模块不处理衍生品持仓语义、公共行情或账户快照。
//!

#![allow(clippy::missing_errors_doc)]

use crate::execution::shared::open_orders;
use crate::shared::private::{
    GateCredentials, GatePrivateRestError, gate_text, normalize_order_state, order_rejection,
    private_client, side_lower, signed_request, tif, value_as_string,
};
use arb_domain::{
    MarketType, OrderAcknowledgement, OrderLocator, OrderState, PositionSide, SubmitOrder, Venue,
};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderRecoveryPort};
use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

#[derive(Clone)]
pub struct GateCrossMarginOrderAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
}

impl GateCrossMarginOrderAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_order)?,
            credentials,
        })
    }
}

#[derive(Serialize)]
struct SpotOrder<'a> {
    currency_pair: &'a str,
    side: &'static str,
    #[serde(rename = "type")]
    order_type: &'static str,
    amount: String,
    price: String,
    time_in_force: &'static str,
    account: &'static str,
    text: String,
}

#[async_trait]
impl OrderExecutionPort for GateCrossMarginOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        let body = serde_json::to_string(&SpotOrder {
            currency_pair: &order.instrument,
            side: side_lower(order.side),
            order_type: "limit",
            amount: order.quantity.normalize().to_string(),
            price: order.limit_price.normalize().to_string(),
            time_in_force: tif(order.time_in_force),
            account: "margin",
            text: gate_text(&order)?,
        })
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        let path = "/spot/orders";
        let response = signed_request(
            &self.client,
            &self.credentials,
            reqwest::Method::POST,
            path,
            "",
            &body,
            &[("X-Gate-Size-Decimal", "1")],
        )
        .await
        .map_err(|error| error.into_submit(&order))?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| {
            OrderExecutionError::indeterminate(&order, format!("invalid JSON response: {error}"))
        })?;
        if !(200..300).contains(&status) {
            return Err(rejected(status, &value));
        }
        let venue_order_id = value.get("id").and_then(value_as_string).ok_or_else(|| {
            OrderExecutionError::indeterminate(&order, "success response has no order id")
        })?;
        Ok(OrderAcknowledgement {
            venue: Venue::Gate,
            market_type: MarketType::CrossMargin,
            instrument: order.instrument,
            venue_order_id,
            client_order_id: order.client_order_id,
            immediately_filled: rust_decimal::Decimal::ZERO,
        })
    }
}

#[async_trait]
impl OrderRecoveryPort for GateCrossMarginOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        open_orders::spot(
            &self.client,
            &self.credentials,
            Venue::Gate,
            MarketType::CrossMargin,
            "margin",
            instruments,
        )
        .await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        recover(
            &self.client,
            &self.credentials,
            reqwest::Method::GET,
            locator,
        )
        .await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        recover(
            &self.client,
            &self.credentials,
            reqwest::Method::DELETE,
            locator,
        )
        .await
    }
}

async fn recover(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    method: reqwest::Method,
    locator: &OrderLocator,
) -> Result<OrderState, OrderExecutionError> {
    validate_locator(locator)?;
    let order_id = locator
        .venue_order_id
        .clone()
        .unwrap_or_else(|| format!("t-{}", locator.client_order_id));
    let path = format!("/spot/orders/{order_id}");
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("currency_pair", &locator.instrument)
        .append_pair("account", "margin")
        .finish();
    let response = signed_request(
        client,
        credentials,
        method,
        &path,
        &query,
        "",
        &[("X-Gate-Size-Decimal", "1")],
    )
    .await
    .map_err(|error| error.into_recovery(locator))?;
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        OrderExecutionError::indeterminate_locator(
            locator,
            format!("invalid JSON response: {error}"),
        )
    })?;
    if !(200..300).contains(&status) {
        return Err(rejected(status, &value));
    }
    normalize_order_state(locator, &value)
}

fn validate(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Gate || order.market_type != MarketType::CrossMargin {
        return Err(unsupported(order.market_type));
    }
    if order.position_side != PositionSide::OneWay || order.reduce_only {
        return Err(OrderExecutionError::InvalidOrder(
            "Gate cross-margin orders do not use derivative position semantics".into(),
        ));
    }
    Ok(())
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Gate
        || locator.market_type != MarketType::CrossMargin
        || locator.instrument.trim().is_empty()
    {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: Venue::Gate.as_str(),
        market_type: market_type.as_str(),
        detail: "Gate CrossMargin order Adapter only implements Gate cross margin",
    }
}

fn rejected(status: u16, value: &Value) -> OrderExecutionError {
    order_rejection(
        status,
        value
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("gate_error"),
        value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Gate rejection"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_margin_plane_rejects_spot_market_type() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            side: arb_domain::OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: rust_decimal::Decimal::ONE,
            limit_price: rust_decimal::Decimal::ONE,
            time_in_force: arb_domain::TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("margin-test").unwrap(),
        };
        assert!(validate(&order).is_err());
    }
}
