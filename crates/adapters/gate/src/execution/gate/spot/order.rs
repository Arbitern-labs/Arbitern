//! 实现 Gate Spot 的市价/限价单提交、准备、订单恢复和 `/spot/my_trades` 成交历史查询。
//! 输入统一订单、定位器或历史窗口，生成签名 REST 请求并输出统一订单确认、状态和成交记录。
//! 本模块不管理实时行情、账户快照或私有 WebSocket 会话。
//!

#![allow(clippy::missing_errors_doc)]

use crate::execution::shared::history::{
    PAGE_SIZE, SPOT_WINDOW_MS, arbitern_spot_text, cause, client_order_id, decimal, id, liquidity,
    millis_to_nanos, optional_text, signed_get as history_get, text, u64_value, validate_history,
    whole_seconds, windows,
};
use crate::execution::shared::open_orders;
use crate::shared::private::{
    GateCredentials, GatePrivateRestError, gate_text, normalize_order_state, order_rejection,
    private_client, side_lower, signed_request, tif, value_as_string,
};
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, MarketType, OrderAcknowledgement,
    OrderLocator, OrderState, PositionSide, PrepareOrder, SubmitOrder, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

const MY_TRADES_PATH: &str = "/spot/my_trades";

#[derive(Clone)]
pub struct GateSpotOrderAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
}

impl GateSpotOrderAdapter {
    /// Builds a Gate Spot order client.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    price: Option<String>,
    time_in_force: &'static str,
    account: &'static str,
    text: String,
}

fn spot_order_body(order: &SubmitOrder) -> Result<String, OrderExecutionError> {
    let market = order.order_type == arb_domain::OrderType::Market;
    let amount = if market && order.side == arb_domain::OrderSide::Buy {
        order
            .quote_quantity
            .unwrap_or(order.quantity * order.limit_price)
    } else {
        order.quantity
    };
    serde_json::to_string(&SpotOrder {
        currency_pair: &order.instrument,
        side: side_lower(order.side),
        order_type: if market { "market" } else { "limit" },
        amount: amount.normalize().to_string(),
        price: (!market).then(|| order.limit_price.normalize().to_string()),
        time_in_force: if market {
            "ioc"
        } else {
            tif(order.time_in_force)
        },
        account: "spot",
        text: gate_text(order)?,
    })
    .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))
}

#[async_trait]
impl OrderExecutionPort for GateSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        let body = spot_order_body(&order)?;
        submit(&self.client, &self.credentials, body, order).await
    }
}

#[async_trait]
impl OrderPreparationPort for GateSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for GateSpotOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        open_orders::spot(
            &self.client,
            &self.credentials,
            Venue::Gate,
            MarketType::Spot,
            "spot",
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

#[async_trait]
impl ExecutionHistoryPort for GateSpotOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, Venue::Gate, |market| market == MarketType::Spot)?;
        let mut items = Vec::new();
        for (window_start, window_end) in windows(start_ms, end_ms, SPOT_WINDOW_MS) {
            let (from, to) = whole_seconds(window_start, window_end);
            let mut page = 1_u64;
            loop {
                let fields = [
                    ("currency_pair", instrument.clone()),
                    ("from", from.to_string()),
                    ("to", to.to_string()),
                    ("limit", PAGE_SIZE.to_string()),
                    ("page", page.to_string()),
                ];
                let value =
                    history_get(&self.client, &self.credentials, MY_TRADES_PATH, &fields).await?;
                let rows = value.as_array().ok_or_else(|| {
                    AccountDataError::Transport("Gate Spot my_trades is not an array".into())
                })?;
                for row in rows {
                    // External trades can omit the client annotation.
                    let order_text = optional_text(row, "text").unwrap_or_default();
                    if text(row, "currency_pair")? != instrument || !arbitern_spot_text(order_text)
                    {
                        continue;
                    }
                    let timestamp_ns = millis_to_nanos(u64_value(row, "create_time_ms")?)?;
                    if timestamp_ns < request.window.start_ns
                        || timestamp_ns >= request.window.end_ns
                    {
                        continue;
                    }
                    let ordinary_fee = decimal(row, "fee")?;
                    let point_fee = decimal(row, "point_fee")?;
                    let gt_fee = decimal(row, "gt_fee")?;
                    let (fee, fee_asset) = if !ordinary_fee.is_zero() {
                        (ordinary_fee, text(row, "fee_currency")?.to_owned())
                    } else if !point_fee.is_zero() {
                        (point_fee, "POINT".into())
                    } else if !gt_fee.is_zero() {
                        (gt_fee, "GT".into())
                    } else {
                        (ordinary_fee, text(row, "fee_currency")?.to_owned())
                    };
                    let quantity = decimal(row, "amount")?;
                    items.push(TradeFill {
                        account: request.account.clone(),
                        market_type: request.market_type,
                        instrument: instrument.clone(),
                        fill_id: id(row, "id")?,
                        venue_order_id: id(row, "order_id")?,
                        client_order_id: client_order_id(row),
                        signed_quantity: if text(row, "side")? == "sell" {
                            -quantity
                        } else {
                            quantity
                        },
                        price: decimal(row, "price")?,
                        fee_asset: Some(fee_asset),
                        fee: Some(-fee),
                        liquidity: liquidity(row),
                        cause: cause(order_text),
                        timestamp_ns,
                        source: "gate_spot_history".into(),
                    });
                }
                if rows.len() < usize::from(PAGE_SIZE) {
                    break;
                }
                page = page.saturating_add(1);
            }
        }
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let _ = validate_history(request, Venue::Gate, |market| market == MarketType::Spot)?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

async fn submit(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    body: String,
    order: SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let path = "/spot/orders";
    let response = signed_request(
        client,
        credentials,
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
    let venue_order_id = value
        .get("id")
        .and_then(value_as_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(&order, "success response has no order id")
        })?;
    Ok(OrderAcknowledgement {
        venue: Venue::Gate,
        market_type: MarketType::Spot,
        instrument: order.instrument,
        venue_order_id,
        client_order_id: order.client_order_id,
        immediately_filled: rust_decimal::Decimal::ZERO,
    })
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
        .append_pair("account", "spot")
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
    if order.venue != Venue::Gate || order.market_type != MarketType::Spot {
        return Err(unsupported(order.market_type));
    }
    if order.position_side != PositionSide::OneWay || order.reduce_only {
        return Err(OrderExecutionError::InvalidOrder(
            "Gate spot orders do not use derivative position semantics".into(),
        ));
    }
    Ok(())
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Gate
        || locator.market_type != MarketType::Spot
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
        detail: "Gate Spot order Adapter only implements Gate spot",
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
    use arb_domain::{ClientOrderId, OrderSide};

    #[test]
    fn market_spot_quantity_units_and_no_borrow_fields() {
        let mut order = SubmitOrder {
            order_type: arb_domain::OrderType::Market,
            quote_quantity: Some(rust_decimal::Decimal::new(10016, 2)),
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            side: arb_domain::OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: 1.into(),
            limit_price: 100.into(),
            time_in_force: arb_domain::TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("market-test").unwrap(),
        };
        let body: Value = serde_json::from_str(&spot_order_body(&order).unwrap()).unwrap();
        assert_eq!(body["amount"], "100.16");
        assert_eq!(body["type"], "market");
        assert_eq!(body["time_in_force"], "ioc");
        assert_eq!(body["account"], "spot");
        for field in ["price", "auto_borrow", "auto_repay"] {
            assert!(body.get(field).is_none());
        }
        order.side = arb_domain::OrderSide::Sell;
        order.quote_quantity = None;
        let body: Value = serde_json::from_str(&spot_order_body(&order).unwrap()).unwrap();
        assert_eq!(body["amount"], "1");
    }

    #[test]
    fn rejects_non_spot_orders_before_network() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Gate,
            market_type: MarketType::Futures,
            instrument: "BTC_USDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: 1.into(),
            limit_price: 100.into(),
            time_in_force: arb_domain::TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("spot-test").unwrap(),
        };
        assert!(validate(&order).is_err());
    }
}
