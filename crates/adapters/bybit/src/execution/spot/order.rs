//! 在 Bybit 执行域实现 Spot 订单提交、准备、恢复和执行历史端口。
//! 签名 V5 调用接收统一 Spot 订单，并输出确认、状态、成交、费率和资金费事实。
//! 本模块不推送账户事件、不轮询公开行情，也不执行线性 Futures 订单。
use crate::execution::shared::{
    history::{cursor_rows, liquidity_role, millis_to_nanos, validate_history, windows},
    open_orders::list_open_orders,
    order_ws::{
        ORDER_WS_URL, map_rpc_error, order_create_frame, order_worker, parse_order_create_response,
    },
};
use crate::shared::private::{
    BybitCredentials, BybitPrivateRest, BybitPrivateRestError, unix_millis,
};
use adapter_polling::websocket_rpc::WebSocketRpcClient;
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, MarketType,
    OrderAcknowledgement, OrderLocator, OrderSide, OrderState, OrderStatus, OrderType,
    PrepareOrder, SubmitOrder, TimeInForce, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;

const QUERY_ORDER_PATH: &str = "/v5/order/realtime";
const CANCEL_ORDER_PATH: &str = "/v5/order/cancel";
const EXECUTIONS_PATH: &str = "/v5/execution/list";

#[derive(Clone)]
pub struct BybitSpotOrderAdapter {
    rest: BybitPrivateRest,
    order_worker: WebSocketRpcClient,
}

impl BybitSpotOrderAdapter {
    /// Builds a Bybit order client with a bounded request timeout.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] if the HTTP client cannot be built.
    pub fn new(credentials: BybitCredentials) -> Result<Self, OrderExecutionError> {
        Self::with_order_ws_url(credentials, ORDER_WS_URL)
    }

    fn with_order_ws_url(
        credentials: BybitCredentials,
        order_ws_url: impl Into<String>,
    ) -> Result<Self, OrderExecutionError> {
        let worker = order_worker(order_ws_url.into(), &credentials);
        Ok(Self {
            rest: BybitPrivateRest::new(credentials)
                .map_err(BybitPrivateRestError::into_prepare)?,
            order_worker: worker,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    time_in_force: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    market_unit: Option<&'static str>,
    order_link_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    position_idx: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reduce_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_leverage: Option<u8>,
}

#[async_trait]
impl OrderExecutionPort for BybitSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        if order.market_type != MarketType::Spot {
            return Err(unsupported(order.market_type));
        }
        let (req_id, frame) = ws_order_request(
            &order,
            unix_millis().map_err(|error| {
                OrderExecutionError::Authentication(format!(
                    "Bybit order clock unavailable: {error:?}"
                ))
            })?,
        )?;
        let value = self
            .order_worker
            .request(req_id, frame)
            .await
            .map_err(|error| map_rpc_error(error, &order))?;
        let data = parse_order_create_response(&value, &order)?;
        let venue_order_id = data
            .get("orderId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::indeterminate(&order, "success response has no orderId")
            })?
            .to_owned();
        Ok(OrderAcknowledgement {
            venue: Venue::Bybit,
            market_type: order.market_type,
            instrument: order.instrument.clone(),
            venue_order_id,
            client_order_id: order.client_order_id.clone(),
            immediately_filled: Decimal::ZERO,
        })
    }
}

#[async_trait]
impl OrderPreparationPort for BybitSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for BybitSpotOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        list_open_orders(&self.rest, MarketType::Spot, "spot", instruments).await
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

#[async_trait]
impl ExecutionHistoryPort for BybitSpotOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, |market| market == MarketType::Spot)?;
        let mut items = Vec::new();
        for (start, end) in windows(start_ms, end_ms) {
            let fields = [
                ("category", "spot".to_owned()),
                ("symbol", instrument.clone()),
                ("startTime", start.to_string()),
                ("endTime", end.to_string()),
            ];
            for row in cursor_rows(&self.rest, EXECUTIONS_PATH, &fields, 100).await? {
                let exec_type = spot_history_text(&row, "execType")?;
                // External orders can omit the client order ID.
                let order_link = row
                    .get("orderLinkId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !matches!(exec_type, "Trade" | "BlockTrade")
                    && !order_link.starts_with("arbitern-s-")
                {
                    continue;
                }
                let quantity = spot_history_decimal(&row, "execQty")?;
                let timestamp_ns = millis_to_nanos(spot_history_u64(&row, "execTime")?)?;
                if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                    continue;
                }
                items.push(TradeFill {
                    account: request.account.clone(),
                    market_type: MarketType::Spot,
                    instrument: instrument.clone(),
                    fill_id: spot_history_text(&row, "execId")?.into(),
                    venue_order_id: spot_history_text(&row, "orderId")?.into(),
                    client_order_id: (!order_link.is_empty()).then(|| order_link.to_owned()),
                    signed_quantity: if spot_history_text(&row, "side")? == "Sell" {
                        -quantity
                    } else {
                        quantity
                    },
                    price: spot_history_decimal(&row, "execPrice")?,
                    fee_asset: Some(spot_history_text(&row, "feeCurrency")?.into()),
                    fee: Some(-spot_history_decimal(&row, "execFee")?),
                    liquidity: liquidity_role(&row),
                    cause: match exec_type {
                        "BustTrade" => AccountOrderCause::Liquidation,
                        "AdlTrade" => AccountOrderCause::AutoDeleveraging,
                        _ => AccountOrderCause::Regular,
                    },
                    timestamp_ns,
                    source: "bybit_spot_history".into(),
                });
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
        let _ = validate_history(request, |market| market == MarketType::Spot)?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

fn spot_history_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Bybit Spot history omitted string field {field}"))
    })
}

fn spot_history_decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    spot_history_text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!(
            "Bybit Spot history has invalid decimal field {field}"
        ))
    })
}

fn spot_history_u64(row: &Value, field: &str) -> Result<u64, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!(
                "Bybit Spot history has invalid integer field {field}"
            ))
        })
}

impl BybitSpotOrderAdapter {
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
    if order.market_type != MarketType::Spot {
        return Err(unsupported(order.market_type));
    }
    Ok(())
}

fn order_body(order: &SubmitOrder) -> Result<String, OrderExecutionError> {
    let market = order.order_type == OrderType::Market;
    serde_json::to_string(&BybitOrder {
        category: "spot",
        symbol: &order.instrument,
        side: match order.side {
            OrderSide::Buy => "Buy",
            OrderSide::Sell => "Sell",
        },
        order_type: if market { "Market" } else { "Limit" },
        // Spot market quantities are explicitly base units.  In particular, do not
        // enable Bybit's margin borrowing flag for ordinary Spot market orders.
        qty: order.quantity.normalize().to_string(),
        price: (!market).then(|| order.limit_price.normalize().to_string()),
        time_in_force: (!market).then_some(match order.time_in_force {
            TimeInForce::Gtc => "GTC",
            TimeInForce::Ioc => "IOC",
            TimeInForce::Fok => "FOK",
            TimeInForce::PostOnly => "PostOnly",
        }),
        market_unit: market.then_some("baseCoin"),
        order_link_id: order.client_order_id.as_str(),
        // `positionIdx`, `reduceOnly` and `isLeverage` are derivative/margin
        // fields.  The engine's position side describes the hedging leg, but
        // Bybit Spot must receive a plain spot order without those fields.
        position_idx: None,
        reduce_only: None,
        is_leverage: None,
    })
    .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))
}

fn ws_order_request(
    order: &SubmitOrder,
    timestamp: u64,
) -> Result<(String, String), OrderExecutionError> {
    let req_id = order.client_order_id.to_string();
    let args: Value = serde_json::from_str(&order_body(order)?)
        .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
    let frame = order_create_frame(&req_id, timestamp, &args);
    Ok((req_id, frame))
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Bybit || locator.instrument.trim().is_empty() {
        return Err(OrderExecutionError::InvalidOrder(
            "Bybit order locator has another venue or an empty instrument".into(),
        ));
    }
    if locator.market_type != MarketType::Spot {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: "bybit",
        market_type: market_type.as_str(),
        detail: "this Adapter only accepts the Spot market type",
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
    use crate::shared::private::sign_payload;
    use arb_domain::PositionSide;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use std::sync::Once;
    use tokio::io::{AsyncRead, AsyncWrite};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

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

    fn install_rustls_provider() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
    }

    async fn next_text<S>(socket: &mut WebSocketStream<S>) -> Value
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(payload) => socket
                    .send(Message::Pong(payload))
                    .await
                    .expect("fake Bybit server should answer pings"),
                Message::Binary(bytes) => return serde_json::from_slice(&bytes).unwrap(),
                Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(frame) => panic!("unexpected close: {frame:?}"),
            }
        }
    }

    async fn accept_auth<S>(socket: &mut WebSocketStream<S>) -> Value
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let auth = next_text(socket).await;
        assert_eq!(auth["op"], "auth");
        let expires = auth["args"][1].as_u64().unwrap();
        let signature = auth["args"][2].as_str().unwrap();
        assert_eq!(auth["args"][0], "key");
        assert_eq!(
            signature,
            sign_payload("secret", &format!("GET/realtime{expires}")).unwrap()
        );
        let req_id = auth["reqId"].as_str().unwrap();
        socket
            .send(Message::Text(
                json!({"reqId": req_id, "retCode": 0, "retMsg": "OK", "op": "auth"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        auth
    }

    #[test]
    fn rejects_futures_orders_before_network_io() {
        assert!(matches!(
            validate(&sample_order(MarketType::Futures)),
            Err(OrderExecutionError::UnsupportedMarket { .. })
        ));
    }

    #[test]
    fn spot_payload_omits_derivative_position_fields() {
        let payload = serde_json::to_value(BybitOrder {
            category: "spot",
            symbol: "DOGEUSDT",
            side: "Buy",
            order_type: "Limit",
            qty: "61".into(),
            price: Some("0.08220".into()),
            time_in_force: Some("IOC"),
            market_unit: None,
            order_link_id: "spot-position-leg",
            position_idx: None,
            reduce_only: None,
            is_leverage: None,
        })
        .unwrap();
        assert_eq!(
            payload.get("category").and_then(Value::as_str),
            Some("spot")
        );
        assert!(payload.get("positionIdx").is_none());
        assert!(payload.get("reduceOnly").is_none());
        assert!(payload.get("isLeverage").is_none());
    }

    #[test]
    fn market_payload_uses_base_units_and_omits_limit_fields() {
        let order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: None,
            venue: Venue::Bybit,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: arb_domain::PositionSide::OneWay,
            quantity: Decimal::new(25, 4),
            limit_price: Decimal::from(100),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("spot-market").unwrap(),
        };
        let payload: Value = serde_json::from_str(&order_body(&order).unwrap()).unwrap();
        assert_eq!(payload["orderType"], "Market");
        assert_eq!(payload["qty"], "0.0025");
        assert_eq!(payload["marketUnit"], "baseCoin");
        assert!(payload.get("price").is_none());
        assert!(payload.get("timeInForce").is_none());
        assert!(payload.get("isLeverage").is_none());
    }

    #[test]
    fn builds_native_spot_order_create_frame() {
        let order = sample_order(MarketType::Spot);
        let (req_id, frame) = ws_order_request(&order, 1_700_000_000_000).unwrap();
        let value: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(value["reqId"], req_id);
        assert_eq!(value["op"], "order.create");
        assert_eq!(value["header"]["X-BAPI-TIMESTAMP"], "1700000000000");
        assert!(value["header"].get("Referer").is_none());
        assert_eq!(value["args"][0]["category"], "spot");
        assert_eq!(value["args"][0]["orderLinkId"], req_id);
        assert!(value["args"][0].get("positionIdx").is_none());
        assert!(value["args"][0].get("reduceOnly").is_none());
        assert!(value["args"][0].get("isLeverage").is_none());
    }

    #[tokio::test]
    async fn places_on_authenticated_ws_and_returns_matching_ack() {
        install_rustls_provider();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            accept_auth(&mut socket).await;
            let request = next_text(&mut socket).await;
            assert_eq!(request["op"], "order.create");
            assert_eq!(request["args"][0]["category"], "spot");
            let req_id = request["reqId"].as_str().unwrap();
            socket
                .send(Message::Text(
                    json!({
                        "reqId": req_id,
                        "retCode": 0,
                        "retMsg": "OK",
                        "op": "order.create",
                        "data": {"orderId": "42", "orderLinkId": req_id}
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
        });
        let adapter = BybitSpotOrderAdapter::with_order_ws_url(
            BybitCredentials::new("key", "secret"),
            format!("ws://{address}"),
        )
        .unwrap();
        let acknowledgement = adapter
            .submit_order(sample_order(MarketType::Spot))
            .await
            .unwrap();
        assert_eq!(acknowledgement.venue_order_id, "42");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn sent_order_disconnect_is_indeterminate_and_not_replayed() {
        install_rustls_provider();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            accept_auth(&mut socket).await;
            let _ = next_text(&mut socket).await;
            drop(socket);
        });
        let adapter = BybitSpotOrderAdapter::with_order_ws_url(
            BybitCredentials::new("key", "secret"),
            format!("ws://{address}"),
        )
        .unwrap();
        let error = adapter
            .submit_order(sample_order(MarketType::Spot))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            OrderExecutionError::Indeterminate { client_order_id, .. }
                if client_order_id == "spot-isolation"
        ));
        server.await.unwrap();
    }

    #[test]
    fn normalizes_filled_order_state() {
        let locator = OrderLocator {
            venue: Venue::Bybit,
            market_type: MarketType::Spot,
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
