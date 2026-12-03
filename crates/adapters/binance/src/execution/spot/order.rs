//! Binance Spot 订单执行、准备、恢复与历史 Adapter 实现。
//!
//! 本模块接收统一 Spot 订单和历史查询，使用独占的签名交易 WebSocket 提交订单并把响应归一化
//! 为订单/成交领域类型；查询、撤单与历史仍走 REST，不管理公共行情或账户事件流。

use crate::execution::shared::history::{
    TimeSlicedHistoryRequest, fetch_time_sliced_rows, millis_to_nanos, validate_query, value_text,
};
use crate::execution::shared::open_orders::{parse_open_orders, signed_open_orders};
use crate::shared::private::{
    BinanceCredentials, build_client, header, normalize_order_state, sign, signed_order_query,
    unix_millis, validate_locator, validate_order, value_as_string, wire_client_order_id,
};
use adapter_polling::websocket_rpc::{
    Config as RpcConfig, Error as RpcError, Heartbeat, WebSocketRpcClient,
};
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LiquidityRole,
    MarketType, OrderAcknowledgement, OrderLocator, OrderState, PrepareOrder, SubmitOrder,
    TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const ORDER_WS_URL: &str = "wss://ws-api.binance.com:443/ws-api/v3";

#[derive(Clone)]
pub struct BinanceSpotOrderAdapter {
    client: reqwest::Client,
    credentials: BinanceCredentials,
    recv_window_ms: u64,
    order_worker: WebSocketRpcClient,
}

impl BinanceSpotOrderAdapter {
    /// Builds a Binance Spot order client with a bounded request timeout.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] if the HTTP client cannot be built.
    pub fn new(credentials: BinanceCredentials) -> Result<Self, OrderExecutionError> {
        Self::with_order_ws_url(credentials, ORDER_WS_URL)
    }

    fn with_order_ws_url(
        credentials: BinanceCredentials,
        order_ws_url: impl Into<String>,
    ) -> Result<Self, OrderExecutionError> {
        let client = build_client().map_err(OrderExecutionError::Authentication)?;
        Ok(Self {
            client,
            credentials,
            recv_window_ms: 5_000,
            order_worker: WebSocketRpcClient::new(
                order_ws_url.into(),
                RpcConfig {
                    connect_timeout: std::time::Duration::from_secs(5),
                    acknowledgement_timeout: std::time::Duration::from_secs(10),
                    heartbeat_interval: std::time::Duration::from_secs(30),
                    heartbeat: Heartbeat::WebSocketPing,
                },
            ),
        })
    }
}

fn ws_order_request(
    order: &SubmitOrder,
    timestamp: u64,
    recv_window_ms: u64,
    credentials: &BinanceCredentials,
) -> Result<(String, String), OrderExecutionError> {
    let id = order.client_order_id.to_string();
    let mut params = BTreeMap::from([
        ("apiKey".to_owned(), credentials.api_key().to_owned()),
        (
            "newClientOrderId".to_owned(),
            wire_client_order_id(order.market_type, &id),
        ),
        (
            "quantity".to_owned(),
            order.quantity.normalize().to_string(),
        ),
        ("recvWindow".to_owned(), recv_window_ms.to_string()),
        (
            "side".to_owned(),
            match order.side {
                arb_domain::OrderSide::Buy => "BUY".to_owned(),
                arb_domain::OrderSide::Sell => "SELL".to_owned(),
            },
        ),
        ("symbol".to_owned(), order.instrument.clone()),
        ("timestamp".to_owned(), timestamp.to_string()),
        (
            "type".to_owned(),
            if order.order_type == arb_domain::OrderType::Market {
                "MARKET".to_owned()
            } else if order.time_in_force == arb_domain::TimeInForce::PostOnly {
                "LIMIT_MAKER".to_owned()
            } else {
                "LIMIT".to_owned()
            },
        ),
    ]);
    if order.order_type != arb_domain::OrderType::Market {
        if order.time_in_force != arb_domain::TimeInForce::PostOnly {
            params.insert(
                "timeInForce".into(),
                match order.time_in_force {
                    arb_domain::TimeInForce::Gtc => "GTC",
                    arb_domain::TimeInForce::Ioc => "IOC",
                    arb_domain::TimeInForce::Fok => "FOK",
                    arb_domain::TimeInForce::PostOnly => unreachable!(),
                }
                .into(),
            );
        }
        params.insert("price".into(), order.limit_price.normalize().to_string());
    }
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in &params {
        serializer.append_pair(key, value);
    }
    let payload = serializer.finish();
    let signature =
        sign(credentials.api_secret(), &payload).map_err(OrderExecutionError::Authentication)?;
    params.insert("signature".into(), signature);
    let frame = json!({
        "id": id,
        "method": "order.place",
        "params": params,
    })
    .to_string();
    Ok((id, frame))
}

fn normalize_ws_order_ack(
    value: &Value,
    order: &SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let venue_order_id = value
        .get("orderId")
        .and_then(value_as_string)
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "success response has no orderId")
        })?;
    let immediately_filled = value
        .get("executedQty")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "success response has invalid executedQty")
        })?;
    Ok(OrderAcknowledgement {
        venue: Venue::Binance,
        market_type: order.market_type,
        instrument: order.instrument.clone(),
        venue_order_id,
        client_order_id: order.client_order_id.clone(),
        immediately_filled,
    })
}

fn parse_ws_order_response(
    value: &Value,
    order: &SubmitOrder,
) -> Result<Value, OrderExecutionError> {
    let status = value
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|status| u16::try_from(status).ok())
        .ok_or_else(|| OrderExecutionError::indeterminate(order, "response has invalid status"))?;
    if !(200..300).contains(&status) {
        let error = value
            .get("error")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                OrderExecutionError::indeterminate(order, "rejection response has no error object")
            })?;
        let code = error.get("code").and_then(Value::as_i64).ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "rejection has invalid code")
        })?;
        let message = error
            .get("msg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::indeterminate(order, "rejection has invalid message")
            })?;
        return Err(crate::shared::private::order_rejection(
            status,
            code.to_string(),
            message,
        ));
    }
    value.get("result").cloned().ok_or_else(|| {
        OrderExecutionError::indeterminate(order, "Binance Spot websocket response has no result")
    })
}

#[async_trait]
impl OrderExecutionPort for BinanceSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate_order(&order, |market| market == MarketType::Spot)?;
        let timestamp = unix_millis().map_err(OrderExecutionError::Authentication)?;
        let (id, frame) =
            ws_order_request(&order, timestamp, self.recv_window_ms, &self.credentials)?;
        let value = self
            .order_worker
            .request(id, frame)
            .await
            .map_err(|error| match error {
                RpcError::Transport(detail) => OrderExecutionError::Transport(detail),
                RpcError::Sent(detail) => OrderExecutionError::indeterminate(&order, detail),
            })?;
        let value = parse_ws_order_response(&value, &order)?;
        normalize_ws_order_ack(&value, &order)
    }
}

#[async_trait]
impl OrderPreparationPort for BinanceSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for BinanceSpotOrderAdapter {
    async fn list_open_orders(
        &self,
        _instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.open_order_locators(None).await
    }

    async fn list_instrument_open_orders(
        &self,
        _instruments: &[String],
        instrument: &str,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.open_order_locators(Some(instrument)).await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        self.recover_order(reqwest::Method::GET, locator).await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        self.recover_order(reqwest::Method::DELETE, locator).await
    }
}

#[async_trait]
impl ExecutionHistoryPort for BinanceSpotOrderAdapter {
    async fn fetch_fills(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_query(query, |market| market == MarketType::Spot)?;
        let mut fills = fetch_time_sliced_rows(
            &self.client,
            &self.credentials,
            TimeSlicedHistoryRequest {
                base: "https://api.binance.com",
                path: "/api/v3/myTrades",
                recv_window_ms: self.recv_window_ms,
                instrument: &instrument,
                start_ms,
                end_ms,
                outer_window_ms: 86_400_000,
                extra: &[],
            },
        )
        .await?
        .into_iter()
        .map(|row| parse_spot_fill(&row, query, &instrument))
        .collect::<Result<Vec<_>, _>>()?;
        fills.sort_by_key(|left| left.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items: fills,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let _ = validate_query(query, |market| market == MarketType::Spot)?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

fn parse_spot_fill(
    row: &Value,
    query: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = spot_history_decimal(row, "qty")?;
    let commission = spot_history_decimal(row, "commission")?;
    Ok(TradeFill {
        account: query.account.clone(),
        market_type: MarketType::Spot,
        instrument: instrument.into(),
        fill_id: spot_history_id(row, "id")?,
        venue_order_id: spot_history_id(row, "orderId")?,
        client_order_id: None,
        signed_quantity: if row.get("isBuyer").and_then(Value::as_bool) == Some(false) {
            -quantity
        } else {
            quantity
        },
        price: spot_history_decimal(row, "price")?,
        fee_asset: Some(spot_history_text(row, "commissionAsset")?.into()),
        fee: Some(-commission),
        liquidity: if row.get("isMaker").and_then(Value::as_bool) == Some(true) {
            LiquidityRole::Maker
        } else {
            LiquidityRole::Taker
        },
        cause: AccountOrderCause::Regular,
        timestamp_ns: millis_to_nanos(spot_history_u64(row, "time")?)?,
        source: "binance_spot_history".into(),
    })
}

fn spot_history_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Binance Spot history omitted string field {field}"))
    })
}

fn spot_history_id(row: &Value, field: &str) -> Result<String, AccountDataError> {
    row.get(field).map(value_text).ok_or_else(|| {
        AccountDataError::Transport(format!("Binance Spot history omitted id field {field}"))
    })
}

fn spot_history_decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    spot_history_text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!(
            "Binance Spot history has invalid decimal field {field}"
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
                "Binance Spot history has invalid integer field {field}"
            ))
        })
}

impl BinanceSpotOrderAdapter {
    async fn recover_order(
        &self,
        method: reqwest::Method,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator, |market| market == MarketType::Spot)?;
        let timestamp = unix_millis().map_err(OrderExecutionError::Authentication)?;
        let query = signed_order_query(locator, timestamp, self.recv_window_ms, &self.credentials)?;
        let response = self
            .client
            .request(
                method,
                format!("https://api.binance.com/api/v3/order?{query}"),
            )
            .header(
                "X-MBX-APIKEY",
                header(self.credentials.api_key()).map_err(OrderExecutionError::Authentication)?,
            )
            .send()
            .await
            .map_err(|error| {
                OrderExecutionError::indeterminate_locator(locator, error.to_string())
            })?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| {
            OrderExecutionError::indeterminate_locator(
                locator,
                format!("invalid JSON response: {error}"),
            )
        })?;
        if !(200..300).contains(&status) || value.get("code").is_some() {
            let code = value.get("code").and_then(Value::as_i64).ok_or_else(|| {
                OrderExecutionError::indeterminate_locator(
                    locator,
                    "recovery response has invalid code",
                )
            })?;
            let message = value
                .get("msg")
                .and_then(Value::as_str)
                .filter(|message| !message.is_empty())
                .ok_or_else(|| {
                    OrderExecutionError::indeterminate_locator(
                        locator,
                        "recovery response has invalid message",
                    )
                })?;
            return Err(crate::shared::private::order_rejection(
                status,
                code.to_string(),
                message,
            ));
        }
        normalize_order_state(locator, &value)
    }
}

impl BinanceSpotOrderAdapter {
    /// `scope` is `None` for whole-product enumeration and the card leg instrument for
    /// single-card liquidation, where unsupported orders elsewhere must not block.
    async fn open_order_locators(
        &self,
        scope: Option<&str>,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        let value = signed_open_orders(
            &self.client,
            &self.credentials,
            "https://api.binance.com",
            "/api/v3/openOrders",
            self.recv_window_ms,
        )
        .await?;
        parse_open_orders(&value, MarketType::Spot, scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::private::order_payload;
    use arb_domain::{ClientOrderId, OrderSide, OrderStatus, PositionSide, TimeInForce};
    use futures_util::{SinkExt, StreamExt};
    use std::sync::Once;
    use std::time::Duration;
    use tokio::io::{AsyncRead, AsyncWrite};
    use tokio::net::TcpListener;
    use tokio::time;
    use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

    fn market_order(id: &str) -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Market,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::from(2_u32),
            limit_price: Decimal::from(100_u32),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: ClientOrderId::new(id).unwrap(),
        }
    }

    fn install_rustls_provider() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            rustls::crypto::ring::default_provider()
                .install_default()
                .expect("test should install one rustls provider");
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
                    .expect("fake Binance server should answer pings"),
                Message::Binary(bytes) => return serde_json::from_slice(&bytes).unwrap(),
                Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(frame) => panic!("unexpected close: {frame:?}"),
            }
        }
    }

    fn success(id: &str, order_id: u64) -> Message {
        Message::Text(
            json!({
                "id": id,
                "status": 200,
                "result": {
                    "symbol": "BTCUSDT",
                    "orderId": order_id,
                    "clientOrderId": id,
                    "executedQty": "2"
                }
            })
            .to_string()
            .into(),
        )
    }

    #[test]
    fn signs_the_exact_encoded_payload() {
        assert_eq!(
            sign("secret", "symbol=BTCUSDT&timestamp=1").unwrap(),
            "ef9d3d77a34d9a13a21a4c2d7f3e8cb091888a74ca62b5b62f430e78eded95ba"
        );
    }

    #[test]
    fn spot_post_only_uses_limit_maker_without_time_in_force() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::new(100, 0),
            time_in_force: TimeInForce::PostOnly,
            reduce_only: false,
            client_order_id: ClientOrderId::new("arb-1").unwrap(),
        };
        let encoded = order_payload(&order, 1, 5_000);
        assert!(encoded.contains("type=LIMIT_MAKER"));
        assert!(!encoded.contains("timeInForce"));
    }

    #[test]
    fn spot_long_order_ignores_domain_position_side() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "DOGEUSDC".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            quantity: Decimal::from(61_u32),
            limit_price: Decimal::new(8273, 5),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("arb-spot-long").unwrap(),
        };

        assert!(validate_order(&order, |market| market == MarketType::Spot).is_ok());
        let encoded = order_payload(&order, 1, 5_000);
        assert!(!encoded.contains("positionSide"));
        assert!(!encoded.contains("reduceOnly"));
    }

    #[test]
    fn spot_market_omits_price_and_time_in_force() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Market,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            quantity: Decimal::from(2_u32),
            limit_price: Decimal::from(100_u32),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("arb-market").unwrap(),
        };
        let encoded = order_payload(&order, 1, 5_000);
        assert!(encoded.contains("type=MARKET"));
        assert!(encoded.contains("quantity=2"));
        assert!(!encoded.contains("price="));
        assert!(!encoded.contains("timeInForce="));
    }

    #[test]
    fn spot_order_rejects_a_futures_market() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::new(100, 0),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("arb-1").unwrap(),
        };
        assert!(matches!(
            validate_order(&order, |market| market == MarketType::Spot),
            Err(OrderExecutionError::UnsupportedMarket { .. })
        ));
    }

    #[test]
    fn normalizes_recovered_partial_order() {
        let locator = OrderLocator {
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({
                "orderId": 42,
                "status": "PARTIALLY_FILLED",
                "origQty": "2",
                "executedQty": "0.5",
                "cummulativeQuoteQty": "50",
                "updateTime": 10
            }),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::PartiallyFilled);
        assert_eq!(state.average_fill_price, Some(Decimal::new(100, 0)));
    }

    #[test]
    fn malformed_websocket_envelopes_are_indeterminate() {
        let order = market_order("ws-malformed");
        for response in [
            serde_json::json!({"result": {"orderId": 42, "executedQty": "0"}}),
            serde_json::json!({"status": 500}),
            serde_json::json!({"status": 400, "error": {"code": -2010}}),
        ] {
            assert!(matches!(
                parse_ws_order_response(&response, &order),
                Err(OrderExecutionError::Indeterminate { .. })
            ));
        }
    }

    #[test]
    fn malformed_ack_quantity_is_indeterminate() {
        let order = market_order("ws-bad-fill");
        for executed_qty in [serde_json::Value::Null, serde_json::json!("not-a-number")] {
            let response = serde_json::json!({
                "orderId": 42,
                "executedQty": executed_qty,
            });
            assert!(matches!(
                normalize_ws_order_ack(&response, &order),
                Err(OrderExecutionError::Indeterminate { .. })
            ));
        }
    }

    #[test]
    fn builds_native_order_place_params_and_signature() {
        let order = market_order("ws-order");
        let (id, frame) =
            ws_order_request(&order, 1, 5_000, &BinanceCredentials::new("key", "secret")).unwrap();
        let value: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(value["id"], id);
        assert_eq!(value["method"], "order.place");
        assert_eq!(value["params"]["symbol"], "BTCUSDT");
        assert_eq!(value["params"]["side"], "BUY");
        assert_eq!(value["params"]["type"], "MARKET");
        assert_eq!(value["params"]["quantity"], "2");
        assert_eq!(value["params"]["newClientOrderId"], "x-DFVUP2BAws-order");
        assert!(value["params"]["price"].is_null());
        let mut signed = BTreeMap::new();
        for (key, value) in value["params"].as_object().unwrap() {
            if key != "signature" {
                signed.insert(key.clone(), value.as_str().unwrap().to_owned());
            }
        }
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in signed {
            serializer.append_pair(&key, &value);
        }
        assert_eq!(
            value["params"]["signature"],
            sign("secret", &serializer.finish()).unwrap()
        );
    }

    #[tokio::test]
    async fn places_on_ws_and_returns_matching_ack() {
        install_rustls_provider();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let request = next_text(&mut socket).await;
            assert_eq!(request["method"], "order.place");
            let id = request["id"].as_str().unwrap();
            assert_eq!(
                request["params"]["newClientOrderId"],
                format!("x-DFVUP2BA{id}")
            );
            socket.send(success(id, 42)).await.unwrap();
        });
        let adapter = BinanceSpotOrderAdapter::with_order_ws_url(
            BinanceCredentials::new("key", "secret"),
            format!("ws://{address}"),
        )
        .unwrap();
        let acknowledgement = adapter.submit_order(market_order("ws-ack")).await.unwrap();
        assert_eq!(acknowledgement.venue_order_id, "42");
        assert_eq!(acknowledgement.immediately_filled, Decimal::from(2_u32));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn reconnects_after_close_without_replaying_the_previous_order() {
        install_rustls_provider();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut first = accept_async(stream).await.unwrap();
            let first_request = next_text(&mut first).await;
            let first_id = first_request["id"].as_str().unwrap().to_owned();
            first.send(success(&first_id, 1)).await.unwrap();
            first.close(None).await.unwrap();
            drop(first);

            let (stream, _) = listener.accept().await.unwrap();
            let mut second = accept_async(stream).await.unwrap();
            let second_request = next_text(&mut second).await;
            let second_id = second_request["id"].as_str().unwrap();
            assert_ne!(first_id, second_id);
            second.send(success(second_id, 2)).await.unwrap();
        });
        let adapter = BinanceSpotOrderAdapter::with_order_ws_url(
            BinanceCredentials::new("key", "secret"),
            format!("ws://{address}"),
        )
        .unwrap();
        adapter
            .submit_order(market_order("ws-first"))
            .await
            .unwrap();
        time::sleep(Duration::from_millis(20)).await;
        let acknowledgement = adapter
            .submit_order(market_order("ws-second"))
            .await
            .unwrap();
        assert_eq!(acknowledgement.venue_order_id, "2");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn sent_order_disconnect_is_indeterminate_and_is_not_replayed() {
        install_rustls_provider();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let _ = next_text(&mut socket).await;
            socket.close(None).await.unwrap();
        });
        let adapter = BinanceSpotOrderAdapter::with_order_ws_url(
            BinanceCredentials::new("key", "secret"),
            format!("ws://{address}"),
        )
        .unwrap();
        let error = adapter
            .submit_order(market_order("ws-unknown"))
            .await
            .unwrap_err();
        assert!(
            matches!(error, OrderExecutionError::Indeterminate { client_order_id, .. } if client_order_id == "ws-unknown")
        );
        server.await.unwrap();
    }
}
