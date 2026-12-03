//! 封装 OKX 执行产品共用的签名 HTTP 传输及下单、查询、撤单响应归一化。
//! 输入是产品包装层已校验的订单操作，输出统一确认或状态；合约订单必须为 Long/Short 并省略 `reduceOnly`，不支持旧单向合约订单，合约换算、杠杆准备和产品准入由外层负责。
//! 所有产品在发送前校验原生客户端 ID，按官方错误码区分参数拒绝与未知结果；不负责重试或清理账本。

use crate::shared::{auth::rest_timestamp, credentials::OkxCredentials};
use arb_domain::{
    MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState, OrderStatus, OrderType,
    PositionSide, SubmitOrder, TimeInForce, Venue,
};
use arb_ports::OrderExecutionError;
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use reqwest::header::HeaderValue;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;
use sha2::Sha256;
use std::time::Duration;
use time::OffsetDateTime;
use url::form_urlencoded;

type HmacSha256 = Hmac<Sha256>;
const BASE_URL: &str = "https://www.okx.com";
const ORDER_PATH: &str = "/api/v5/trade/order";
const OPEN_ORDERS_PATH: &str = "/api/v5/trade/orders-pending";
const OPEN_ALGO_ORDERS_PATH: &str = "/api/v5/trade/orders-algo-pending";
const CANCEL_ORDER_PATH: &str = "/api/v5/trade/cancel-order";
const OPEN_ORDERS_PAGE_SIZE: usize = 100;
const OPEN_ALGO_ORDER_TYPES: [&str; 4] = ["conditional", "oco", "trigger", "move_order_stop"];

#[derive(Clone)]
pub(crate) struct OkxPrivateOrderClient {
    client: reqwest::Client,
    credentials: OkxCredentials,
}

impl OkxPrivateOrderClient {
    /// Builds an OKX order client with a bounded request timeout.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] if the HTTP client cannot be built.
    pub fn new(credentials: OkxCredentials) -> Result<Self, OrderExecutionError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| OrderExecutionError::Authentication(error.to_string()))?;
        Ok(Self {
            client,
            credentials,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OkxOrder<'a> {
    inst_id: &'a str,
    td_mode: &'static str,
    side: &'static str,
    ord_type: &'static str,
    sz: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    px: Option<String>,
    cl_ord_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pos_side: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reduce_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tgt_ccy: Option<&'static str>,
}

impl OkxPrivateOrderClient {
    pub(crate) async fn list_open_orders(
        &self,
        market_type: MarketType,
        _instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        let inst_type = okx_instrument_type(market_type)?;
        self.reject_pending_algo_orders().await?;
        let mut orders = Vec::new();
        let mut after = None::<String>;

        loop {
            let request_path = {
                let mut serializer = form_urlencoded::Serializer::new(String::new());
                serializer.append_pair("instType", inst_type);
                serializer.append_pair("limit", &OPEN_ORDERS_PAGE_SIZE.to_string());
                if let Some(cursor) = after.as_deref() {
                    serializer.append_pair("after", cursor);
                }
                format!("{OPEN_ORDERS_PATH}?{}", serializer.finish())
            };
            let value = self
                .signed_request_without_locator("GET", &request_path, "")
                .await?;
            let (page, page_last_order_id, page_len) = parse_open_orders_page(&value, market_type)?;
            orders.extend(page);

            if page_len < OPEN_ORDERS_PAGE_SIZE {
                break;
            }
            let cursor = page_last_order_id.ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "OKX full open-order page has no pagination order id".into(),
                )
            })?;
            if after.as_deref() == Some(cursor.as_str()) {
                return Err(OrderExecutionError::Protocol(
                    "OKX pending order pagination cursor did not advance".into(),
                ));
            }
            after = Some(cursor);
        }
        Ok(orders)
    }

    /// The ordinary pending-order endpoint does not include untriggered conditional/algo
    /// orders. A reset must stop before cancelling or reducing anything when one exists because
    /// this adapter intentionally has no safe generic action for executing or cancelling them.
    async fn reject_pending_algo_orders(&self) -> Result<(), OrderExecutionError> {
        for ord_type in OPEN_ALGO_ORDER_TYPES {
            let request_path = {
                let mut serializer = form_urlencoded::Serializer::new(String::new());
                serializer.append_pair("ordType", ord_type);
                serializer.append_pair("limit", &OPEN_ORDERS_PAGE_SIZE.to_string());
                format!("{OPEN_ALGO_ORDERS_PATH}?{}", serializer.finish())
            };
            let value = self
                .signed_request_without_locator("GET", &request_path, "")
                .await?;
            let count = parse_pending_algo_orders(&value, ord_type)?;
            if count != 0 {
                return Err(OrderExecutionError::InvalidOrder(format!(
                    "OKX has {count} pending {ord_type} algo order(s); cancel them on OKX before account reset"
                )));
            }
        }
        Ok(())
    }

    pub(crate) async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        let body = order_body(&order)?;
        let timestamp = timestamp()?;
        let signature = sign(
            self.credentials.api_secret(),
            &format!("{timestamp}POST{ORDER_PATH}{body}"),
        )?;
        let response = self
            .client
            .post(format!("{BASE_URL}{ORDER_PATH}"))
            .header("OK-ACCESS-KEY", header(self.credentials.api_key())?)
            .header("OK-ACCESS-SIGN", header(&signature)?)
            .header("OK-ACCESS-TIMESTAMP", header(&timestamp)?)
            .header(
                "OK-ACCESS-PASSPHRASE",
                header(self.credentials.passphrase())?,
            )
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|error| OrderExecutionError::indeterminate(&order, error.to_string()))?;
        normalize(response, order).await
    }

    pub(crate) async fn prepare_request(
        &self,
        method: &str,
        request_path: &str,
        body: &str,
    ) -> Result<Value, OrderExecutionError> {
        let timestamp = timestamp()?;
        let signature = sign(
            self.credentials.api_secret(),
            &format!("{timestamp}{method}{request_path}{body}"),
        )?;
        let builder = match method {
            "GET" => self.client.get(format!("{BASE_URL}{request_path}")),
            "POST" => self
                .client
                .post(format!("{BASE_URL}{request_path}"))
                .header("Content-Type", "application/json")
                .body(body.to_owned()),
            _ => {
                return Err(OrderExecutionError::InvalidOrder(
                    "unsupported OKX prepare HTTP method".into(),
                ));
            }
        };
        let response = builder
            .header("OK-ACCESS-KEY", header(self.credentials.api_key())?)
            .header("OK-ACCESS-SIGN", header(&signature)?)
            .header("OK-ACCESS-TIMESTAMP", header(&timestamp)?)
            .header(
                "OK-ACCESS-PASSPHRASE",
                header(self.credentials.passphrase())?,
            )
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        normalize_prepare_response(response).await
    }

    pub(crate) async fn prepare_public_get(
        &self,
        request_path: &str,
    ) -> Result<Value, OrderExecutionError> {
        let response = self
            .client
            .get(format!("{BASE_URL}{request_path}"))
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        normalize_prepare_response(response).await
    }
}

fn parse_open_orders_page(
    value: &Value,
    market_type: MarketType,
) -> Result<(Vec<OrderLocator>, Option<String>, usize), OrderExecutionError> {
    let rows = value.get("data").and_then(Value::as_array).ok_or_else(|| {
        OrderExecutionError::Protocol("OKX pending orders response omitted data".into())
    })?;
    let mut output = Vec::new();
    let mut page_last_order_id = None;
    for row in rows {
        let instrument = row
            .get("instId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::Protocol("OKX pending order omitted instId".into())
            })?;
        let order_id = row
            .get("ordId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::Protocol("OKX pending order omitted ordId".into())
            })?;
        page_last_order_id = Some(order_id.to_owned());
        let client_order_id = row
            .get("clOrdId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        output.push(
            OrderLocator::existing(
                Venue::Okx,
                market_type,
                instrument,
                order_id,
                client_order_id,
            )
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "OKX pending order could not form a native locator".into(),
                )
            })?,
        );
    }
    Ok((output, page_last_order_id, rows.len()))
}

fn parse_pending_algo_orders(value: &Value, ord_type: &str) -> Result<usize, OrderExecutionError> {
    value
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::len)
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!(
                "OKX {ord_type} algo pending response omitted data"
            ))
        })
}

fn order_body(order: &SubmitOrder) -> Result<String, OrderExecutionError> {
    let market = order.order_type == OrderType::Market;
    let payload = OkxOrder {
        inst_id: &order.instrument,
        td_mode: match order.market_type {
            MarketType::Spot => "cash",
            MarketType::CrossMargin | MarketType::Swap | MarketType::Futures => "cross",
            _ => return Err(unsupported(order.market_type)),
        },
        side: match order.side {
            OrderSide::Buy => "buy",
            OrderSide::Sell => "sell",
        },
        ord_type: if market {
            "market"
        } else {
            match order.time_in_force {
                TimeInForce::Gtc => "limit",
                TimeInForce::Ioc => "ioc",
                TimeInForce::Fok => "fok",
                TimeInForce::PostOnly => "post_only",
            }
        },
        sz: order.quantity.normalize().to_string(),
        px: (!market).then(|| order.limit_price.normalize().to_string()),
        cl_ord_id: order.client_order_id.as_str(),
        pos_side: match order.position_side {
            PositionSide::OneWay => None,
            PositionSide::Long => Some("long"),
            PositionSide::Short => Some("short"),
        },
        reduce_only: (order.market_type == MarketType::CrossMargin).then_some(false),
        // Cash market buys use base-currency quantity.  `tdMode: cash` above
        // deliberately leaves borrowing disabled; derivatives keep their
        // contract sizing and position side below unchanged.
        tgt_ccy: (market && order.market_type == MarketType::Spot && order.side == OrderSide::Buy)
            .then_some("base_ccy"),
    };
    serde_json::to_string(&payload)
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))
}

async fn normalize_prepare_response(
    response: reqwest::Response,
) -> Result<Value, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| OrderExecutionError::Protocol(format!("invalid OKX JSON: {error}")))?;
    if let Some(error) = response_error(status, &value) {
        return Err(error);
    }
    Ok(value)
}

impl OkxPrivateOrderClient {
    pub(crate) async fn query_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let query = {
            let mut serializer = form_urlencoded::Serializer::new(String::new());
            serializer.append_pair("instId", &locator.instrument);
            if let Some(order_id) = locator.venue_order_id.as_deref() {
                serializer.append_pair("ordId", order_id);
            } else {
                serializer.append_pair("clOrdId", locator.client_order_id.as_str());
            }
            serializer.finish()
        };
        let request_path = format!("{ORDER_PATH}?{query}");
        let value = self
            .signed_request("GET", &request_path, "", locator)
            .await?;
        normalize_order_state(locator, &value)
    }

    pub(crate) async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let mut payload = serde_json::json!({"instId": locator.instrument});
        if let Some(order_id) = locator.venue_order_id.as_deref() {
            payload["ordId"] = Value::String(order_id.to_owned());
        } else {
            payload["clOrdId"] = Value::String(locator.client_order_id.to_string());
        }
        let body = payload.to_string();
        self.signed_request("POST", CANCEL_ORDER_PATH, &body, locator)
            .await?;
        self.query_order(locator).await
    }
}

impl OkxPrivateOrderClient {
    async fn signed_request(
        &self,
        method: &str,
        request_path: &str,
        body: &str,
        locator: &OrderLocator,
    ) -> Result<Value, OrderExecutionError> {
        self.signed_request_with_locator(method, request_path, body, Some(locator))
            .await
    }

    async fn signed_request_without_locator(
        &self,
        method: &str,
        request_path: &str,
        body: &str,
    ) -> Result<Value, OrderExecutionError> {
        self.signed_request_with_locator(method, request_path, body, None)
            .await
    }

    async fn signed_request_with_locator(
        &self,
        method: &str,
        request_path: &str,
        body: &str,
        locator: Option<&OrderLocator>,
    ) -> Result<Value, OrderExecutionError> {
        let timestamp = timestamp()?;
        let signature = sign(
            self.credentials.api_secret(),
            &format!("{timestamp}{method}{request_path}{body}"),
        )?;
        let builder = match method {
            "GET" => self.client.get(format!("{BASE_URL}{request_path}")),
            "POST" => self
                .client
                .post(format!("{BASE_URL}{request_path}"))
                .header("Content-Type", "application/json")
                .body(body.to_owned()),
            _ => {
                return Err(OrderExecutionError::InvalidOrder(
                    "unsupported OKX recovery HTTP method".into(),
                ));
            }
        };
        let response = builder
            .header("OK-ACCESS-KEY", header(self.credentials.api_key())?)
            .header("OK-ACCESS-SIGN", header(&signature)?)
            .header("OK-ACCESS-TIMESTAMP", header(&timestamp)?)
            .header(
                "OK-ACCESS-PASSPHRASE",
                header(self.credentials.passphrase())?,
            )
            .send()
            .await
            .map_err(|error| match locator {
                Some(locator) => {
                    OrderExecutionError::indeterminate_locator(locator, error.to_string())
                }
                None => OrderExecutionError::Transport(error.to_string()),
            })?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| match locator {
            Some(locator) => OrderExecutionError::indeterminate_locator(
                locator,
                format!("invalid JSON response: {error}"),
            ),
            None => OrderExecutionError::Protocol(format!("invalid JSON response: {error}")),
        })?;
        if let Some(error) = response_error(status, &value) {
            return Err(match (locator, error) {
                (Some(locator), OrderExecutionError::Protocol(detail)) => {
                    OrderExecutionError::indeterminate_locator(locator, detail)
                }
                (_, error) => error,
            });
        }
        Ok(value)
    }
}

fn okx_instrument_type(market_type: MarketType) -> Result<&'static str, OrderExecutionError> {
    match market_type {
        MarketType::Spot => Ok("SPOT"),
        MarketType::CrossMargin => Ok("MARGIN"),
        MarketType::Swap => Ok("SWAP"),
        _ => Err(unsupported(market_type)),
    }
}

async fn normalize(
    response: reqwest::Response,
    order: SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        OrderExecutionError::indeterminate(&order, format!("invalid JSON response: {error}"))
    })?;
    normalize_order_ack_value(status, &value, &order)
}

fn normalize_order_ack_value(
    status: u16,
    value: &Value,
    order: &SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    if let Some(error) = response_error(status, value) {
        return Err(match error {
            OrderExecutionError::Protocol(detail) => {
                OrderExecutionError::indeterminate(order, detail)
            }
            error => error,
        });
    }
    let row = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "success response has no data row")
        })?;
    if row.get("sCode").and_then(Value::as_str) != Some("0") {
        return Err(OrderExecutionError::indeterminate(
            order,
            "success row has invalid sCode",
        ));
    }
    let venue_order_id = row
        .get("ordId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| OrderExecutionError::indeterminate(order, "success row has no ordId"))?
        .to_owned();
    Ok(OrderAcknowledgement {
        venue: Venue::Okx,
        market_type: order.market_type,
        instrument: order.instrument.clone(),
        venue_order_id,
        client_order_id: order.client_order_id.clone(),
        // OKX's place-order acknowledgement carries identity/status only; fills arrive via
        // private updates or the authoritative order query.
        immediately_filled: Decimal::ZERO,
    })
}

fn validate(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    validate_client_id(order.client_order_id.as_str())?;
    if order.venue != Venue::Okx {
        return Err(OrderExecutionError::InvalidOrder(
            "OKX adapter received an order for another venue".into(),
        ));
    }
    if matches!(
        order.market_type,
        MarketType::UsdmFutures | MarketType::CoinmFutures
    ) {
        return Err(unsupported(order.market_type));
    }
    if matches!(
        order.market_type,
        MarketType::Spot | MarketType::CrossMargin
    ) && (order.position_side != PositionSide::OneWay || order.reduce_only)
    {
        return Err(OrderExecutionError::InvalidOrder(
            "OKX spot and cross-margin orders do not use derivative position semantics".into(),
        ));
    }
    if matches!(order.market_type, MarketType::Swap | MarketType::Futures) {
        OrderExecutionError::require_hedge_order(order)?;
    }
    if order.order_type == OrderType::Market && order.market_type == MarketType::CrossMargin {
        return Err(OrderExecutionError::InvalidOrder(
            "OKX cross-margin market orders are not assembled by this adapter".into(),
        ));
    }
    Ok(())
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Okx || locator.instrument.trim().is_empty() {
        return Err(OrderExecutionError::InvalidOrder(
            "OKX order locator has another venue or an empty instrument".into(),
        ));
    }
    if matches!(
        locator.market_type,
        MarketType::UsdmFutures | MarketType::CoinmFutures
    ) {
        return Err(unsupported(locator.market_type));
    }
    // Native IDs remain usable for externally created orders with no client ID.
    if locator.venue_order_id.is_none() {
        validate_client_id(locator.client_order_id.as_str())?;
    }
    Ok(())
}

fn validate_client_id(id: &str) -> Result<(), OrderExecutionError> {
    // https://www.okx.com/docs-v5/en/#order-book-trading-trade-post-place-order
    if !(1..=32).contains(&id.len()) || !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(OrderExecutionError::InvalidOrder(
            "OKX clOrdId 必须为 1–32 位 ASCII 字母或数字，不能包含连字符或下划线".into(),
        ));
    }
    Ok(())
}

fn response_error(status: u16, value: &Value) -> Option<OrderExecutionError> {
    let Some(code) = value
        .get("code")
        .and_then(Value::as_str)
        .filter(|code| code.parse::<u32>().is_ok())
    else {
        return Some(OrderExecutionError::Protocol(
            "OKX response omitted a valid code".into(),
        ));
    };
    let row = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first());
    // Code 1 is only an aggregate failure. The first row identifies the actual error.
    let row_error = row.and_then(|row| {
        let code = row.get("sCode")?.as_str()?;
        (code != "0" && code.parse::<u32>().is_ok()).then(|| (code, row.get("sMsg")))
    });
    let (code, message) = match (code, row_error) {
        ("0" | "1", Some(error)) => error,
        ("0", None) if (200..300).contains(&status) => return None,
        ("0" | "1", None) => {
            return Some(OrderExecutionError::Protocol(
                "OKX response omitted an order error code".into(),
            ));
        }
        (code, _) => (code, value.get("msg")),
    };
    let message = message
        .and_then(Value::as_str)
        .unwrap_or("unknown OKX rejection");
    // https://www.okx.com/docs-v5/en/#order-book-trading-trade-post-place-order
    // Documented parameter and balance rejections are deterministic. In particular, 50004
    // (outcome unknown) and unclassified errors MUST retain the existing original-order path.
    Some(if code == "51008" && matches!(status, 200..=299 | 400) {
        OrderExecutionError::insufficient_funds(code, message)
    } else if code == "51000" && matches!(status, 200..=299 | 400) {
        OrderExecutionError::InvalidOrder(format!("OKX {code}: {message}"))
    } else {
        OrderExecutionError::rejected(status, code, message)
    })
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: "okx",
        market_type: market_type.as_str(),
        detail: "OKX execution accepts spot, cross-margin, swap and futures market types",
    }
}

fn sign(secret: &str, prehash: &str) -> Result<String, OrderExecutionError> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| OrderExecutionError::Authentication("invalid HMAC secret".into()))?;
    mac.update(prehash.as_bytes());
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}

fn timestamp() -> Result<String, OrderExecutionError> {
    rest_timestamp(OffsetDateTime::now_utc())
        .map_err(|error| OrderExecutionError::Authentication(error.to_string()))
}

fn header(value: &str) -> Result<HeaderValue, OrderExecutionError> {
    HeaderValue::from_str(value)
        .map_err(|_| OrderExecutionError::Authentication("invalid authentication header".into()))
}

fn normalize_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let row = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .ok_or_else(|| OrderExecutionError::InvalidOrder("OKX query returned no order".into()))?;
    let status = match row
        .get("state")
        .and_then(Value::as_str)
        .filter(|state| !state.is_empty())
    {
        Some("live") => OrderStatus::Open,
        Some("partially_filled") => OrderStatus::PartiallyFilled,
        Some("filled") => OrderStatus::Filled,
        Some("canceled" | "mmp_canceled") => OrderStatus::Cancelled,
        Some(other) => {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "unknown OKX order state {other}"
            )));
        }
        None => {
            return Err(OrderExecutionError::Protocol(
                "OKX order response omitted state".into(),
            ));
        }
    };
    let venue_order_id = row
        .get("ordId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| OrderExecutionError::Protocol("OKX order response omitted ordId".into()))?;
    let requested_quantity = required_order_decimal(row, "sz")?;
    let filled_quantity = required_order_decimal(row, "accFillSz")?;
    let average_fill_price = optional_order_decimal(row, "avgPx")?;
    let source_version = row
        .get("uTime")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| OrderExecutionError::Protocol("OKX order response omitted uTime".into()))?
        .parse()
        .map_err(|_| {
            OrderExecutionError::Protocol("OKX order response has invalid uTime".into())
        })?;
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: Some(venue_order_id),
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price,
        source_version: Some(source_version),
        observed_at_ns: unix_nanos(),
    })
}

fn required_order_decimal(value: &Value, field: &str) -> Result<Decimal, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("OKX order response has invalid {field}"))
        })
}

fn optional_order_decimal(
    value: &Value,
    field: &str,
) -> Result<Option<Decimal>, OrderExecutionError> {
    let Some(raw) = value.get(field) else {
        return Ok(None);
    };
    let Some(raw) = raw.as_str() else {
        return Err(OrderExecutionError::Protocol(format!(
            "OKX order response has invalid {field}"
        )));
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let parsed: Decimal = raw.parse().map_err(|_| {
        OrderExecutionError::Protocol(format!("OKX order response has invalid {field}"))
    })?;
    Ok((!parsed.is_zero()).then_some(parsed))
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

    fn order(
        market_type: MarketType,
        side: OrderSide,
        position_side: PositionSide,
        reduce_only: bool,
    ) -> SubmitOrder {
        let mut order = arb_adapter_testkit::submit_order_with_client_order_id(
            Venue::Okx,
            market_type,
            "okxOrderTest",
        );
        order.instrument = "BTC-USDT-SWAP".into();
        order.side = side;
        order.position_side = position_side;
        order.reduce_only = reduce_only;
        order
    }

    #[test]
    fn enforces_documented_client_id_on_all_products_and_preserves_native_recovery() {
        for market in [
            MarketType::Spot,
            MarketType::CrossMargin,
            MarketType::Swap,
            MarketType::Futures,
        ] {
            let side = if matches!(market, MarketType::Spot | MarketType::CrossMargin) {
                PositionSide::OneWay
            } else {
                PositionSide::Long
            };
            let mut order = order(market, OrderSide::Buy, side, false);
            for id in ["reset_1", "reset-1"] {
                order.client_order_id = arb_domain::ClientOrderId::new(id).unwrap();
                assert!(matches!(
                    validate(&order),
                    Err(OrderExecutionError::InvalidOrder(_))
                ));
                let mut locator = OrderLocator {
                    venue: Venue::Okx,
                    market_type: market,
                    instrument: order.instrument.clone(),
                    venue_order_id: None,
                    client_order_id: order.client_order_id.clone(),
                };
                assert!(matches!(
                    validate_locator(&locator),
                    Err(OrderExecutionError::InvalidOrder(_))
                ));
                locator.venue_order_id = Some("123".into());
                validate_locator(&locator).unwrap();
            }
            order.client_order_id =
                arb_domain::ClientOrderId::new("q0123456789abcdef0123456").unwrap();
            validate(&order).unwrap();
        }
        assert!(validate_client_id(&"a".repeat(32)).is_ok());
        assert!(validate_client_id(&"a".repeat(33)).is_err());
        assert!(validate_client_id("").is_err());
    }

    #[test]
    fn preserves_documented_parameter_error_inside_failure_envelope_and_unknown_outcomes() {
        for status in [200, 400] {
            for body in [
                serde_json::json!({"code":"51000", "msg":"Parameter clOrdId error", "data":[]}),
                serde_json::json!({"code":"1", "msg":"All operations failed", "data":[{"sCode":"51000", "sMsg":"Parameter clOrdId error"}]}),
                serde_json::json!({"code":"0", "data":[{"sCode":"51000", "sMsg":"Parameter clOrdId error"}]}),
            ] {
                let error = response_error(status, &body).unwrap();
                assert!(matches!(error, OrderExecutionError::InvalidOrder(_)));
                assert!(error.to_string().contains("51000: Parameter clOrdId error"));
            }
        }
        for code in ["50004", "50011", "51603"] {
            assert!(matches!(
                response_error(
                    200,
                    &serde_json::json!({"code":code,"msg":"not parameter rejection"})
                ),
                Some(OrderExecutionError::Rejected { .. })
            ));
        }
        assert!(matches!(
            response_error(200, &serde_json::json!({"code":"unknown"})),
            Some(OrderExecutionError::Protocol(_))
        ));
        assert!(matches!(
            response_error(
                200,
                &serde_json::json!({
                    "code":"51008",
                    "msg":"Order failed. Insufficient USDT balance in account"
                })
            ),
            Some(OrderExecutionError::InsufficientFunds { code, message })
                if code == "51008" && message.contains("Insufficient USDT balance")
        ));
        assert!(matches!(
            response_error(
                500,
                &serde_json::json!({
                    "code":"51008",
                    "msg":"Order failed. Insufficient USDT balance in account"
                })
            ),
            Some(OrderExecutionError::Rejected { code, .. }) if code == "51008"
        ));
        assert!(
            response_error(
                200,
                &serde_json::json!({"code":"0", "data":[{"sCode":"0"}]})
            )
            .is_none()
        );
    }

    #[test]
    fn malformed_order_ack_envelopes_are_indeterminate() {
        let order = order(MarketType::Swap, OrderSide::Buy, PositionSide::Long, false);
        for body in [
            serde_json::json!({}),
            serde_json::json!({"code": 0}),
            serde_json::json!({"code":"0", "data":[{}]}),
            serde_json::json!({"code":"0", "data":[{"sCode": null}]}),
        ] {
            assert!(matches!(
                normalize_order_ack_value(200, &body, &order),
                Err(OrderExecutionError::Indeterminate { .. })
            ));
        }
    }

    #[test]
    fn signs_okx_prehash_as_base64_hmac_sha256() {
        assert_eq!(
            sign(
                "secret",
                "2020-01-01T00:00:00.000ZPOST/api/v5/trade/order{}"
            )
            .unwrap(),
            "29dEAvNiG2YoGuUEGlYqCYGffIXDms7cYC+7A5UwyQM="
        );
    }

    #[test]
    fn encodes_both_hedge_directions_and_omits_reduce_only() {
        for (side, position_side, reduce_only, expected_side, expected_position) in [
            (OrderSide::Buy, PositionSide::Long, false, "buy", "long"),
            (OrderSide::Sell, PositionSide::Long, true, "sell", "long"),
            (OrderSide::Sell, PositionSide::Short, false, "sell", "short"),
            (OrderSide::Buy, PositionSide::Short, true, "buy", "short"),
        ] {
            let order = order(MarketType::Swap, side, position_side, reduce_only);
            validate(&order).unwrap();
            let value: Value = serde_json::from_str(&order_body(&order).unwrap()).unwrap();
            assert_eq!(value["side"], expected_side);
            assert_eq!(value["posSide"], expected_position);
            assert!(value.get("reduceOnly").is_none());
        }
    }

    #[test]
    fn encodes_market_swap_without_price_and_preserves_contract_position_side() {
        let mut order = order(MarketType::Swap, OrderSide::Buy, PositionSide::Long, false);
        order.order_type = OrderType::Market;
        order.quantity = Decimal::from(3);
        validate(&order).unwrap();
        let value: Value = serde_json::from_str(&order_body(&order).unwrap()).unwrap();
        assert_eq!(value["ordType"], "market");
        assert_eq!(value["sz"], "3");
        assert_eq!(value["posSide"], "long");
        assert!(value.get("px").is_none());
        assert!(value.get("tgtCcy").is_none());
    }

    #[test]
    fn encodes_spot_market_buy_in_base_currency_without_borrowing() {
        let mut order = order(
            MarketType::Spot,
            OrderSide::Buy,
            PositionSide::OneWay,
            false,
        );
        order.instrument = "BTC-USDT".into();
        order.order_type = OrderType::Market;
        order.quantity = Decimal::new(25, 4);
        validate(&order).unwrap();
        let value: Value = serde_json::from_str(&order_body(&order).unwrap()).unwrap();
        assert_eq!(value["ordType"], "market");
        assert_eq!(value["tdMode"], "cash");
        assert_eq!(value["sz"], "0.0025");
        assert_eq!(value["tgtCcy"], "base_ccy");
        assert!(value.get("tag").is_none());
        assert!(value.get("px").is_none());
        assert!(value.get("posSide").is_none());
        assert!(value.get("reduceOnly").is_none());
    }

    #[test]
    fn keeps_cross_margin_market_orders_out_of_shared_limit_encoder() {
        let mut order = order(
            MarketType::CrossMargin,
            OrderSide::Buy,
            PositionSide::OneWay,
            false,
        );
        order.order_type = OrderType::Market;
        assert!(validate(&order).is_err());
    }

    #[test]
    fn rejects_legacy_one_way_contract_orders_but_accepts_cash_orders() {
        for market in [MarketType::Swap, MarketType::Futures] {
            let legacy = order(market, OrderSide::Buy, PositionSide::OneWay, false);
            assert!(validate(&legacy).is_err());
        }
        for market in [MarketType::Spot, MarketType::CrossMargin] {
            let cash = order(market, OrderSide::Buy, PositionSide::OneWay, false);
            validate(&cash).unwrap();
        }
    }

    #[test]
    fn rejects_inconsistent_hedge_close_intent() {
        let invalid = order(MarketType::Swap, OrderSide::Buy, PositionSide::Long, true);
        assert!(validate(&invalid).is_err());
    }

    #[test]
    fn spot_and_cross_margin_reject_derivative_position_semantics() {
        for market_type in [MarketType::Spot, MarketType::CrossMargin] {
            let invalid = order(market_type, OrderSide::Buy, PositionSide::Long, false);
            assert!(validate(&invalid).is_err());
        }
    }

    #[test]
    fn normalizes_cancelled_order_state() {
        let locator = OrderLocator {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            venue_order_id: Some("10".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-10").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({"data": [{
                "ordId": "10", "state": "canceled", "sz": "2",
                "accFillSz": "0.5", "avgPx": "100", "uTime": "20"
            }]}),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Cancelled);
        assert_eq!(state.filled_quantity, Decimal::new(5, 1));
    }

    #[test]
    fn malformed_recovered_order_fields_are_not_defaulted() {
        let locator = OrderLocator {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            venue_order_id: Some("10".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-10").unwrap(),
        };
        for row in [
            serde_json::json!({"ordId":"10", "sz":"2", "accFillSz":"0.5", "uTime":"20"}),
            serde_json::json!({"state":"filled", "sz":"2", "accFillSz":"0.5", "uTime":"20"}),
            serde_json::json!({"ordId":"10", "state":"filled", "accFillSz":"0.5", "uTime":"20"}),
            serde_json::json!({"ordId":"10", "state":"filled", "sz":"2", "uTime":"20"}),
            serde_json::json!({"ordId":"10", "state":"filled", "sz":"2", "accFillSz":"0.5"}),
        ] {
            assert!(matches!(
                normalize_order_state(&locator, &serde_json::json!({"data": [row]})),
                Err(OrderExecutionError::Protocol(_))
            ));
        }
    }

    #[test]
    fn parses_pending_orders_and_keeps_last_native_id_for_pagination() {
        let (orders, cursor, count) = parse_open_orders_page(
            &serde_json::json!({
                "data": [
                    {"instId":"BTC-USDT", "ordId":"100", "clOrdId":"client-1"},
                    {"instId":"ETH-USDT", "ordId":"99", "clOrdId":""}
                ]
            }),
            MarketType::Spot,
        )
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(cursor.as_deref(), Some("99"));
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].venue_order_id.as_deref(), Some("100"));
        assert_eq!(orders[0].client_order_id.as_str(), "client-1");
        assert_eq!(orders[1].instrument, "ETH-USDT");
        assert_eq!(orders[1].venue_order_id.as_deref(), Some("99"));
    }

    #[test]
    fn detects_pending_algo_orders_without_executing_them() {
        assert_eq!(
            parse_pending_algo_orders(&serde_json::json!({"data": []}), "conditional").unwrap(),
            0
        );
        assert_eq!(
            parse_pending_algo_orders(
                &serde_json::json!({
                    "data": [{"algoId":"algo-1", "instId":"BTC-USDT-SWAP"}]
                }),
                "trigger"
            )
            .unwrap(),
            1
        );
        assert!(matches!(
            parse_pending_algo_orders(&serde_json::json!({}), "oco"),
            Err(OrderExecutionError::Protocol(_))
        ));
    }
}
