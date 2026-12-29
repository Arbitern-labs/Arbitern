//! 为 Kraken Spot 与 Futures 执行产品提供共用的签名 REST 订单传输与归一化能力。
//! 产品适配器传入统一订单，获得确认、状态、成交、签名和准备结果。
//! 账户快照、私有事件流和公开行情轮询不属于本模块。
use crate::shared::credentials::KrakenCredentials;
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState, OrderStatus, OrderType,
    PositionSide, SubmitOrder, TimeInForce, Venue,
};
use arb_ports::OrderExecutionError;
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};
use std::time::Duration;
use url::form_urlencoded;

type HmacSha512 = Hmac<Sha512>;

#[derive(Clone)]
pub(crate) struct KrakenPrivateOrderClient {
    client: reqwest::Client,
    credentials: KrakenCredentials,
}

impl KrakenPrivateOrderClient {
    /// Builds a Kraken Spot/Futures order client with a bounded request timeout.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] if the HTTP client cannot be built.
    pub fn new(credentials: KrakenCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| OrderExecutionError::Authentication(error.to_string()))?,
            credentials,
        })
    }

    pub(crate) const fn http_client(&self) -> &reqwest::Client {
        &self.client
    }

    pub(crate) const fn credentials(&self) -> &KrakenCredentials {
        &self.credentials
    }

    pub(crate) async fn futures_leverage_preferences(&self) -> Result<Value, OrderExecutionError> {
        let endpoint_path = "/api/v3/leveragepreferences";
        let request_path = "/derivatives/api/v3/leveragepreferences";
        let nonce = unix_micros()?;
        let signature = futures_signature(
            &self.credentials.futures_api_secret_base64,
            endpoint_path,
            nonce,
            "",
        )?;
        let response = self
            .client
            .get(format!("https://futures.kraken.com{request_path}"))
            .header("APIKey", &self.credentials.futures_api_key)
            .header("Authent", signature)
            .header("Nonce", nonce.to_string())
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        parse_futures_prepare_response(response).await
    }
}

impl KrakenPrivateOrderClient {
    pub(crate) async fn list_open_orders(
        &self,
        market_type: MarketType,
        _instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        let value = match market_type {
            MarketType::Spot => {
                self.spot_private_without_locator("/0/private/OpenOrders", Vec::new())
                    .await?
            }
            MarketType::Swap | MarketType::Futures => {
                self.futures_private_without_locator(
                    reqwest::Method::GET,
                    "/api/v3/openorders",
                    "/derivatives/api/v3/openorders",
                    "",
                )
                .await?
            }
            _ => return Err(unsupported(market_type)),
        };
        match market_type {
            MarketType::Spot => parse_spot_open_orders(&value, market_type),
            MarketType::Swap | MarketType::Futures => {
                parse_futures_open_orders(&value, market_type)
            }
            _ => unreachable!(),
        }
    }

    pub(crate) async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        match order.market_type {
            MarketType::Spot => self.submit_spot(order).await,
            MarketType::Swap | MarketType::Futures => self.submit_futures(order).await,
            _ => Err(unsupported(order.market_type)),
        }
    }
}

impl KrakenPrivateOrderClient {
    pub(crate) async fn query_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        match locator.market_type {
            MarketType::Spot => self.query_spot(locator).await,
            MarketType::Swap | MarketType::Futures => self.query_futures(locator).await,
            _ => Err(unsupported(locator.market_type)),
        }
    }

    pub(crate) async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        match locator.market_type {
            MarketType::Spot => self.cancel_spot(locator).await,
            MarketType::Swap | MarketType::Futures => self.cancel_futures(locator).await,
            _ => Err(unsupported(locator.market_type)),
        }
    }
}

impl KrakenPrivateOrderClient {
    async fn query_spot(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        let (identity, identity_value) = spot_order_identifier(locator);
        let value = self
            .spot_private(
                "/0/private/QueryOrders",
                vec![(identity, identity_value.to_owned())],
                locator,
            )
            .await?;
        let result = value
            .get("result")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                OrderExecutionError::indeterminate_locator(
                    locator,
                    "Kraken QueryOrders omitted the result object",
                )
            })?;
        let (venue_order_id, row) = select_spot_order(locator, result)?;
        normalize_spot_order(locator, &venue_order_id, row)
    }

    async fn cancel_spot(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        let mut fields = vec![("pair", locator.instrument.clone())];
        let (identity, identity_value) = spot_order_identifier(locator);
        fields.push((identity, identity_value.to_owned()));
        let value = self
            .spot_private("/0/private/CancelOrder", fields, locator)
            .await?;
        let cancelled = value.pointer("/result/count").and_then(Value::as_u64);
        if cancelled == Some(0) {
            return Err(OrderExecutionError::rejected(
                200,
                "not_cancelled",
                "Kraken did not cancel an order for the supplied identifier",
            ));
        }
        if locator.venue_order_id.is_some() {
            self.query_spot(locator).await
        } else {
            Ok(cancelled_state(locator))
        }
    }

    async fn query_futures(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        let query = if let Some(venue_order_id) = locator.venue_order_id.as_deref() {
            encode(&[("orderIds", venue_order_id.to_owned())])
        } else {
            encode(&[("cliOrdIds", locator.client_order_id.to_string())])
        };
        let value = self
            .futures_private(
                reqwest::Method::POST,
                "/api/v3/orders/status",
                "/derivatives/api/v3/orders/status",
                &query,
                locator,
            )
            .await?;
        let orders = value
            .get("orders")
            .and_then(Value::as_array)
            .ok_or_else(|| order_data_error(&value, "orders"))?;
        let entry = orders.first().ok_or_else(|| {
            OrderExecutionError::indeterminate_locator(
                locator,
                "Kraken Futures order status did not return the requested order",
            )
        })?;
        let row = entry.get("order").unwrap_or(entry);
        normalize_futures_order(locator, row, Some(futures_recovery_status(entry, row)?))
    }

    async fn cancel_futures(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        let query = if let Some(venue_order_id) = locator.venue_order_id.as_deref() {
            encode(&[("order_id", venue_order_id.to_owned())])
        } else {
            encode(&[("cliOrdId", locator.client_order_id.to_string())])
        };
        let value = self
            .futures_private(
                reqwest::Method::POST,
                "/api/v3/cancelorder",
                "/derivatives/api/v3/cancelorder",
                &query,
                locator,
            )
            .await?;
        let row = value
            .pointer("/cancelStatus/orderEvents/0/order")
            .ok_or_else(|| {
                OrderExecutionError::indeterminate_locator(
                    locator,
                    "Kraken Futures cancellation has no authoritative order event",
                )
            })?;
        normalize_futures_order(locator, row, Some(OrderStatus::Cancelled))
    }

    async fn spot_private(
        &self,
        path: &str,
        fields: Vec<(&str, String)>,
        locator: &OrderLocator,
    ) -> Result<Value, OrderExecutionError> {
        self.spot_private_with_locator(path, fields, Some(locator))
            .await
    }

    async fn spot_private_without_locator(
        &self,
        path: &str,
        fields: Vec<(&str, String)>,
    ) -> Result<Value, OrderExecutionError> {
        self.spot_private_with_locator(path, fields, None).await
    }

    async fn spot_private_with_locator(
        &self,
        path: &str,
        mut fields: Vec<(&str, String)>,
        locator: Option<&OrderLocator>,
    ) -> Result<Value, OrderExecutionError> {
        let nonce = unix_micros()?;
        fields.insert(0, ("nonce", nonce.to_string()));
        let body = encode(&fields);
        let signature =
            spot_signature(&self.credentials.spot_api_secret_base64, path, nonce, &body)?;
        let response = self
            .client
            .post(format!("https://api.kraken.com{path}"))
            .header("API-Key", &self.credentials.spot_api_key)
            .header("API-Sign", signature)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|error| match locator {
                Some(locator) => {
                    OrderExecutionError::indeterminate_locator(locator, error.to_string())
                }
                None => OrderExecutionError::Transport(error.to_string()),
            })?;
        parse_spot_response(response, locator).await
    }

    async fn futures_private(
        &self,
        method: reqwest::Method,
        endpoint_path: &str,
        request_path: &str,
        query: &str,
        locator: &OrderLocator,
    ) -> Result<Value, OrderExecutionError> {
        self.futures_private_with_locator(method, endpoint_path, request_path, query, Some(locator))
            .await
    }

    async fn futures_private_without_locator(
        &self,
        method: reqwest::Method,
        endpoint_path: &str,
        request_path: &str,
        query: &str,
    ) -> Result<Value, OrderExecutionError> {
        self.futures_private_with_locator(method, endpoint_path, request_path, query, None)
            .await
    }

    async fn futures_private_with_locator(
        &self,
        method: reqwest::Method,
        endpoint_path: &str,
        request_path: &str,
        query: &str,
        locator: Option<&OrderLocator>,
    ) -> Result<Value, OrderExecutionError> {
        let nonce = unix_micros()?;
        let signature = futures_signature(
            &self.credentials.futures_api_secret_base64,
            endpoint_path,
            nonce,
            query,
        )?;
        let suffix = if query.is_empty() {
            String::new()
        } else {
            format!("?{query}")
        };
        let response = self
            .client
            .request(
                method,
                format!("https://futures.kraken.com{request_path}{suffix}"),
            )
            .header("APIKey", &self.credentials.futures_api_key)
            .header("Authent", signature)
            .header("Nonce", nonce.to_string())
            .send()
            .await
            .map_err(|error| match locator {
                Some(locator) => {
                    OrderExecutionError::indeterminate_locator(locator, error.to_string())
                }
                None => OrderExecutionError::Transport(error.to_string()),
            })?;
        parse_futures_response(response, locator).await
    }

    async fn submit_spot(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        if matches!(
            order.time_in_force,
            TimeInForce::Fok | TimeInForce::PostOnly
        ) {
            return Err(OrderExecutionError::InvalidOrder(
                "Kraken spot supports GTC and IOC in this adapter".into(),
            ));
        }
        if order.client_order_id.as_str().len() > 18 {
            return Err(OrderExecutionError::InvalidOrder(
                "Kraken spot cl_ord_id must be at most 18 characters".into(),
            ));
        }
        let path = "/0/private/AddOrder";
        let nonce = unix_micros()?;
        let body = encode(&spot_order_fields(&order, nonce));
        let signature =
            spot_signature(&self.credentials.spot_api_secret_base64, path, nonce, &body)?;
        let response = self
            .client
            .post(format!("https://api.kraken.com{path}"))
            .header("API-Key", &self.credentials.spot_api_key)
            .header("API-Sign", signature)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|error| OrderExecutionError::indeterminate(&order, error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| {
            OrderExecutionError::indeterminate(&order, format!("invalid JSON response: {error}"))
        })?;
        normalize_spot_submission(status, &value, order)
    }

    async fn submit_futures(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        let endpoint_path = "/api/v3/sendorder";
        let request_path = "/derivatives/api/v3/sendorder";
        let nonce = unix_micros()?;
        let fields = futures_order_fields(&order)?;
        let body = encode(&fields);
        let signature = futures_signature(
            &self.credentials.futures_api_secret_base64,
            endpoint_path,
            nonce,
            &body,
        )?;
        let response = self
            .client
            .post(format!("https://futures.kraken.com{request_path}"))
            .header("APIKey", &self.credentials.futures_api_key)
            .header("Authent", signature)
            .header("Nonce", nonce.to_string())
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|error| OrderExecutionError::indeterminate(&order, error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| {
            OrderExecutionError::indeterminate(&order, format!("invalid JSON response: {error}"))
        })?;
        normalize_futures_submission(status, &value, order)
    }
}

fn normalize_spot_submission(
    status: u16,
    value: &Value,
    order: SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let errors = value
        .get("error")
        .and_then(Value::as_array)
        .filter(|items| {
            items
                .iter()
                .all(|item| item.as_str().is_some_and(|message| !message.is_empty()))
        })
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(&order, "invalid Kraken spot error envelope")
        })?;
    if let Some(error) = crate::shared::response::spot_response_error(status, value) {
        return Err(error);
    }
    debug_assert!(errors.is_empty());
    let venue_order_id = value
        .pointer("/result/txid/0")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(&order, "success response has no txid")
        })?;
    Ok(ack(order, venue_order_id.to_owned()))
}

fn normalize_futures_submission(
    status: u16,
    value: &Value,
    order: SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let send_status = value
        .pointer("/sendStatus/status")
        .or_else(|| value.pointer("/result/sendStatus/status"))
        .and_then(Value::as_str)
        .filter(|status| !status.is_empty());
    let venue_order_id = value
        .pointer("/sendStatus/order_id")
        .or_else(|| value.pointer("/result/sendStatus/order_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let error = value
        .get("error")
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty());
    if let Some(message) = error.filter(|_| value["result"] == "error") {
        return Err(futures_submit_rejection(status, "", message));
    }
    let send_status = send_status.ok_or_else(|| {
        OrderExecutionError::indeterminate(&order, "invalid Kraken futures sendStatus.status")
    })?;
    match send_status {
        // Kraken does not document whether this answer proves a zero fill, so query the order.
        "iocWouldNotExecute" => {
            return Err(OrderExecutionError::indeterminate(&order, send_status));
        }
        "placed" | "filled" | "partiallyFilled" if (200..300).contains(&status) => {}
        // These statuses describe an order the venue declined before execution.
        "insufficientAvailableFunds"
        | "marketSuspended"
        | "marketInactive"
        | "invalidOrderType"
        | "invalidSide"
        | "invalidSize"
        | "invalidPrice"
        | "tooManySmallOrders"
        | "wouldCauseLiquidation"
        | "clientOrderIdTooBig"
        | "clientOrderIdTooLong"
        | "clientOrderIdInvalid"
        | "maxPositionViolation"
        | "outsidePriceCollar"
        | "wouldIncreasePriceDislocation"
        | "postWouldExecute"
        | "selfFill"
        | "wouldNotReducePosition"
        | "marketIsPostOnly"
        | "marketIsCancelOnly"
        | "tooManyOrders"
        | "makerProtectionOrderLimitExceeded"
        | "fixedLeverageTooHigh"
        | "wouldProcessAfterSpecifiedTime"
        | "invalidDomainConfiguration" => {
            return Err(futures_submit_rejection(
                status,
                send_status,
                error.unwrap_or("Kraken futures did not acknowledge the order"),
            ));
        }
        _ => {
            return Err(OrderExecutionError::indeterminate(
                &order,
                "unexpected Kraken futures submission status",
            ));
        }
    }
    let venue_order_id = venue_order_id.ok_or_else(|| {
        OrderExecutionError::indeterminate(
            &order,
            "Kraken futures success response has no order_id",
        )
    })?;
    let immediately_filled = futures_execution_fill(value)
        .map_err(|error| OrderExecutionError::indeterminate(&order, error.to_string()))?;
    if immediately_filled > order.quantity
        || (matches!(send_status, "filled" | "partiallyFilled") && immediately_filled.is_zero())
    {
        return Err(OrderExecutionError::indeterminate(
            &order,
            "inconsistent Kraken futures execution quantity",
        ));
    }
    Ok(ack_with_fill(
        order,
        venue_order_id.to_owned(),
        immediately_filled,
    ))
}

fn futures_submit_rejection(status: u16, send_status: &str, message: &str) -> OrderExecutionError {
    if (200..300).contains(&status) && send_status == "insufficientAvailableFunds" {
        return OrderExecutionError::insufficient_funds(send_status, message);
    }
    OrderExecutionError::rejected(
        status,
        if send_status.is_empty() {
            "kraken_futures"
        } else {
            send_status
        },
        message,
    )
}

async fn parse_futures_prepare_response(
    response: reqwest::Response,
) -> Result<Value, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        OrderExecutionError::Protocol(format!("invalid Kraken Futures JSON response: {error}"))
    })?;
    if !(200..300).contains(&status)
        || value.get("result").and_then(Value::as_str) != Some("success")
    {
        return Err(OrderExecutionError::rejected(
            status,
            "kraken_futures",
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown Kraken Futures rejection"),
        ));
    }
    Ok(value)
}

fn futures_execution_fill(value: &Value) -> Result<Decimal, OrderExecutionError> {
    let events = value
        .pointer("/sendStatus/orderEvents")
        .or_else(|| value.pointer("/result/sendStatus/orderEvents"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Kraken Futures sendorder response omitted orderEvents".into(),
            )
        })?;
    events.iter().try_fold(Decimal::ZERO, |filled, event| {
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .filter(|kind| !kind.is_empty())
            .ok_or_else(|| order_data_error(event, "type"))?;
        if kind != "EXECUTION" {
            return Ok(filled);
        }
        let amount = required_quantity(event, "amount")
            .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
        filled.checked_add(amount).ok_or_else(|| {
            OrderExecutionError::Protocol("Kraken Futures execution quantity overflow".into())
        })
    })
}

async fn parse_spot_response(
    response: reqwest::Response,
    locator: Option<&OrderLocator>,
) -> Result<Value, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| match locator {
        Some(locator) => OrderExecutionError::indeterminate_locator(
            locator,
            format!("invalid Kraken Spot JSON response: {error}"),
        ),
        None => {
            OrderExecutionError::Protocol(format!("invalid Kraken Spot JSON response: {error}"))
        }
    })?;
    if let Some(error) = crate::shared::response::spot_response_error(status, &value) {
        return Err(error);
    }
    Ok(value)
}

async fn parse_futures_response(
    response: reqwest::Response,
    locator: Option<&OrderLocator>,
) -> Result<Value, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| match locator {
        Some(locator) => OrderExecutionError::indeterminate_locator(
            locator,
            format!("invalid Kraken Futures JSON response: {error}"),
        ),
        None => {
            OrderExecutionError::Protocol(format!("invalid Kraken Futures JSON response: {error}"))
        }
    })?;
    if !(200..300).contains(&status)
        || value.get("result").and_then(Value::as_str) != Some("success")
    {
        return Err(OrderExecutionError::rejected(
            status,
            "kraken_futures",
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown Kraken Futures rejection"),
        ));
    }
    Ok(value)
}

fn parse_spot_open_orders(
    value: &Value,
    market_type: MarketType,
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    let rows = value
        .pointer("/result/open")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Kraken Spot OpenOrders omitted result.open".into())
        })?;
    let mut output = Vec::new();
    for (order_id, row) in rows {
        if order_id.is_empty() {
            return Err(OrderExecutionError::Protocol(
                "Kraken Spot OpenOrders contained an empty txid".into(),
            ));
        }
        let instrument = row
            .pointer("/descr/pair")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Kraken Spot OpenOrders omitted descr.pair".into())
            })?;
        let client_order_id = row
            .get("cl_ord_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        output.push(
            OrderLocator::existing(
                Venue::Kraken,
                market_type,
                instrument,
                order_id,
                client_order_id,
            )
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Kraken Spot OpenOrders could not form a native locator".into(),
                )
            })?,
        );
    }
    Ok(output)
}

fn parse_futures_open_orders(
    value: &Value,
    market_type: MarketType,
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    let rows = value
        .get("openOrders")
        .and_then(Value::as_array)
        .ok_or_else(|| OrderExecutionError::Protocol("Kraken Futures omitted openOrders".into()))?;
    let mut output = Vec::new();
    for row in rows {
        let order_id = row
            .get("order_id")
            .or_else(|| row.get("orderId"))
            .and_then(value_as_string)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Kraken Futures open order omitted order_id".into())
            })?;
        let instrument = row
            .get("symbol")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Kraken Futures open order omitted symbol".into())
            })?;
        let client_order_id = row
            .get("cliOrdId")
            .or_else(|| row.get("cli_ord_id"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        output.push(
            OrderLocator::existing(
                Venue::Kraken,
                market_type,
                instrument,
                order_id,
                client_order_id,
            )
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Kraken Futures open order could not form a native locator".into(),
                )
            })?,
        );
    }
    Ok(output)
}

fn normalize_spot_order(
    locator: &OrderLocator,
    venue_order_id: &str,
    row: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let requested_quantity = required_quantity(row, "vol")?;
    let filled_quantity = required_quantity(row, "vol_exec")?;
    check_fill_quantity(requested_quantity, filled_quantity, "vol_exec")?;
    let average_fill_price = decimal(row, "price").filter(|price| !price.is_zero());
    let status = match row.get("status").and_then(Value::as_str) {
        Some("pending") => OrderStatus::Pending,
        Some("open") if filled_quantity.is_zero() => OrderStatus::Open,
        Some("open") => OrderStatus::PartiallyFilled,
        Some("closed") => OrderStatus::Filled,
        Some("canceled") => OrderStatus::Cancelled,
        Some("expired") => OrderStatus::Expired,
        _ => return Err(order_data_error(row, "status")),
    };
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: Some(venue_order_id.to_owned()),
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price,
        source_version: None,
        observed_at_ns: unix_nanos(),
    })
}

fn normalize_futures_order(
    locator: &OrderLocator,
    row: &Value,
    forced_status: Option<OrderStatus>,
) -> Result<OrderState, OrderExecutionError> {
    let requested_quantity = required_quantity(row, quantity_alias(row, "quantity", "size"))?;
    let fill_field = quantity_alias(row, "filled", "filledSize");
    let filled_quantity = required_quantity(row, fill_field)?;
    check_fill_quantity(requested_quantity, filled_quantity, fill_field)?;
    let status = match forced_status
        .unwrap_or(futures_state_from_fill(requested_quantity, filled_quantity))
    {
        OrderStatus::Open if filled_quantity > Decimal::ZERO => {
            futures_state_from_fill(requested_quantity, filled_quantity)
        }
        status => status,
    };
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: row
            .get("orderId")
            .or_else(|| row.get("order_id"))
            .and_then(value_as_string)
            .or_else(|| locator.venue_order_id.clone()),
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price: decimal_any_optional(row, &["avgPrice", "averagePrice"]),
        source_version: None,
        observed_at_ns: unix_nanos(),
    })
}

fn futures_recovery_status(entry: &Value, row: &Value) -> Result<OrderStatus, OrderExecutionError> {
    let source = if entry.get("status").is_some() {
        entry
    } else {
        row
    };
    Ok(match source.get("status").and_then(Value::as_str) {
        Some("CANCELLED" | "CANCELED" | "cancelled" | "canceled") => OrderStatus::Cancelled,
        Some("REJECTED" | "TRIGGER_ACTIVATION_FAILURE" | "rejected") => OrderStatus::Rejected,
        Some("EXPIRED" | "expired") => OrderStatus::Expired,
        Some("FULLY_EXECUTED" | "FILLED" | "filled") => OrderStatus::Filled,
        Some("partially_filled" | "partiallyFilled") => OrderStatus::PartiallyFilled,
        Some("ENTERED_BOOK" | "TRIGGER_PLACED" | "untouched" | "open" | "placed") => {
            OrderStatus::Open
        }
        _ => return Err(order_data_error(source, "status")),
    })
}

fn futures_state_from_fill(requested: Decimal, filled: Decimal) -> OrderStatus {
    if filled.is_zero() {
        OrderStatus::Open
    } else if filled == requested {
        OrderStatus::Filled
    } else {
        OrderStatus::PartiallyFilled
    }
}

fn cancelled_state(locator: &OrderLocator) -> OrderState {
    OrderState {
        locator: locator.clone(),
        venue_order_id: locator.venue_order_id.clone(),
        status: OrderStatus::Cancelled,
        requested_quantity: Decimal::ZERO,
        filled_quantity: Decimal::ZERO,
        average_fill_price: None,
        source_version: None,
        observed_at_ns: unix_nanos(),
    }
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Kraken || locator.instrument.trim().is_empty() {
        return Err(OrderExecutionError::InvalidOrder(
            "Kraken order locator has another venue or an empty instrument".into(),
        ));
    }
    if !matches!(
        locator.market_type,
        MarketType::Spot | MarketType::Swap | MarketType::Futures
    ) {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn decimal(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(value.to_string()))
        })?
        .parse()
        .ok()
}

fn quantity_alias(row: &Value, primary: &'static str, alias: &'static str) -> &'static str {
    if row.get(primary).is_none() && row.get(alias).is_some() {
        alias
    } else {
        primary
    }
}

fn order_data_error(row: &Value, field: &'static str) -> OrderExecutionError {
    OrderExecutionError::DataParse(if row.get(field).is_some() {
        DataParseError::unparseable(field)
    } else {
        DataParseError::missing(field)
    })
}

fn required_quantity(row: &Value, field: &'static str) -> Result<Decimal, OrderExecutionError> {
    let value = decimal(row, field).ok_or_else(|| order_data_error(row, field))?;
    if value < Decimal::ZERO {
        return Err(OrderExecutionError::DataParse(DataParseError::implausible(
            field,
        )));
    }
    Ok(value)
}

fn check_fill_quantity(
    requested: Decimal,
    filled: Decimal,
    field: &'static str,
) -> Result<(), OrderExecutionError> {
    if filled > requested {
        return Err(OrderExecutionError::DataParse(DataParseError::implausible(
            field,
        )));
    }
    Ok(())
}

fn decimal_any_optional(value: &Value, fields: &[&str]) -> Option<Decimal> {
    fields.iter().find_map(|field| decimal(value, field))
}

fn value_as_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
}

fn unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}

fn validate(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Kraken {
        return Err(OrderExecutionError::InvalidOrder(
            "Kraken adapter received an order for another venue".into(),
        ));
    }
    if order.quote_quantity.is_some() {
        return Err(OrderExecutionError::InvalidOrder(
            "Kraken orders use base quantity and do not accept quote_quantity".into(),
        ));
    }
    if order.position_side != PositionSide::OneWay {
        return Err(OrderExecutionError::InvalidOrder(
            "Kraken execution currently supports one-way position mode only".into(),
        ));
    }
    if order.market_type == MarketType::Spot && order.reduce_only {
        return Err(OrderExecutionError::InvalidOrder(
            "Kraken Spot does not accept reduce-only semantics".into(),
        ));
    }
    Ok(())
}

fn spot_order_fields(order: &SubmitOrder, nonce: u64) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("nonce", nonce.to_string()),
        ("pair", order.instrument.clone()),
        ("type", side(order.side).to_owned()),
        (
            "ordertype",
            match order.order_type {
                OrderType::Limit => "limit",
                OrderType::Market => "market",
            }
            .to_owned(),
        ),
        ("volume", order.quantity.normalize().to_string()),
    ];
    if order.order_type == OrderType::Limit {
        fields.push(("price", order.limit_price.normalize().to_string()));
        fields.push(("timeinforce", tif(order.time_in_force).to_owned()));
    }
    fields.push(("cl_ord_id", order.client_order_id.to_string()));
    fields
}

fn futures_order_fields(
    order: &SubmitOrder,
) -> Result<Vec<(&'static str, String)>, OrderExecutionError> {
    let mut fields = vec![
        (
            "orderType",
            match order.order_type {
                OrderType::Limit => futures_order_type(order.time_in_force)?,
                OrderType::Market => "mkt",
            }
            .to_owned(),
        ),
        ("symbol", order.instrument.clone()),
        ("side", side(order.side).to_owned()),
        ("size", order.quantity.normalize().to_string()),
        ("cliOrdId", order.client_order_id.to_string()),
    ];
    if order.order_type == OrderType::Limit {
        fields.push(("limitPrice", order.limit_price.normalize().to_string()));
    }
    if order.reduce_only {
        fields.push(("reduceOnly", "true".to_owned()));
    }
    Ok(fields)
}

fn ack(order: SubmitOrder, venue_order_id: String) -> OrderAcknowledgement {
    ack_with_fill(order, venue_order_id, Decimal::ZERO)
}

fn ack_with_fill(
    order: SubmitOrder,
    venue_order_id: String,
    immediately_filled: Decimal,
) -> OrderAcknowledgement {
    OrderAcknowledgement {
        venue: Venue::Kraken,
        market_type: order.market_type,
        instrument: order.instrument,
        venue_order_id,
        client_order_id: order.client_order_id,
        immediately_filled,
    }
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: "kraken",
        market_type: market_type.as_str(),
        detail: "Kraken spot and perpetual/futures planes are implemented",
    }
}

const fn side(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "buy",
        OrderSide::Sell => "sell",
    }
}

const fn tif(value: TimeInForce) -> &'static str {
    match value {
        TimeInForce::Gtc => "GTC",
        TimeInForce::Ioc => "IOC",
        TimeInForce::Fok | TimeInForce::PostOnly => unreachable!(),
    }
}

fn futures_order_type(value: TimeInForce) -> Result<&'static str, OrderExecutionError> {
    match value {
        TimeInForce::Gtc => Ok("lmt"),
        TimeInForce::Ioc => Ok("ioc"),
        TimeInForce::PostOnly => Ok("post"),
        TimeInForce::Fok => Err(OrderExecutionError::InvalidOrder(
            "Kraken futures does not expose FOK through sendorder".into(),
        )),
    }
}

fn encode(fields: &[(&str, String)]) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in fields {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

fn spot_order_identifier(locator: &OrderLocator) -> (&'static str, &str) {
    locator.venue_order_id.as_deref().map_or(
        ("cl_ord_id", locator.client_order_id.as_str()),
        |order_id| ("txid", order_id),
    )
}

fn select_spot_order<'a>(
    locator: &OrderLocator,
    result: &'a serde_json::Map<String, Value>,
) -> Result<(String, &'a Value), OrderExecutionError> {
    if let Some(order_id) = locator.venue_order_id.as_deref() {
        return result
            .get(order_id)
            .map(|row| (order_id.to_owned(), row))
            .ok_or_else(|| {
                OrderExecutionError::indeterminate_locator(
                    locator,
                    "Kraken QueryOrders did not return the requested txid",
                )
            });
    }
    result
        .iter()
        .find(|(_, row)| {
            row.get("cl_ord_id").and_then(Value::as_str) == Some(locator.client_order_id.as_str())
        })
        .map(|(order_id, row)| (order_id.clone(), row))
        .ok_or_else(|| {
            OrderExecutionError::indeterminate_locator(
                locator,
                "Kraken QueryOrders did not return the requested cl_ord_id",
            )
        })
}

pub(crate) fn spot_signature(
    secret_base64: &str,
    path: &str,
    nonce: u64,
    payload: &str,
) -> Result<String, OrderExecutionError> {
    let secret = STANDARD
        .decode(secret_base64)
        .map_err(|_| OrderExecutionError::Authentication("invalid Kraken spot secret".into()))?;
    let mut sha = Sha256::new();
    sha.update(nonce.to_string().as_bytes());
    sha.update(payload.as_bytes());
    let mut mac = HmacSha512::new_from_slice(&secret)
        .map_err(|_| OrderExecutionError::Authentication("invalid Kraken spot secret".into()))?;
    mac.update(path.as_bytes());
    mac.update(&sha.finalize());
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}

pub(crate) fn futures_signature(
    secret_base64: &str,
    endpoint_path: &str,
    nonce: u64,
    payload: &str,
) -> Result<String, OrderExecutionError> {
    let secret = STANDARD
        .decode(secret_base64)
        .map_err(|_| OrderExecutionError::Authentication("invalid Kraken futures secret".into()))?;
    let digest = Sha256::digest(format!("{payload}{nonce}{endpoint_path}").as_bytes());
    let mut mac = HmacSha512::new_from_slice(&secret)
        .map_err(|_| OrderExecutionError::Authentication("invalid Kraken futures secret".into()))?;
    mac.update(&digest);
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}

pub(crate) fn unix_micros() -> Result<u64, OrderExecutionError> {
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| OrderExecutionError::Authentication("system clock before Unix epoch".into()))?
        .as_micros();
    u64::try_from(micros)
        .map_err(|_| OrderExecutionError::Authentication("system clock is out of range".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_submissions_preserve_original_locator() {
        let order = SubmitOrder {
            venue: Venue::Kraken,
            market_type: MarketType::Spot,
            order_type: arb_domain::OrderType::Market,
            quote_quantity: None,
            instrument: "TEST".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("original").unwrap(),
        };
        for value in [
            serde_json::json!({"result":{"txid":["O-1"]}}),
            serde_json::json!({"error":[false],"result":{"txid":["O-1"]}}),
        ] {
            assert!(matches!(
                normalize_spot_submission(200, &value, order.clone()),
                Err(OrderExecutionError::Indeterminate { client_order_id, .. }) if client_order_id == "original"
            ));
        }
        let order = SubmitOrder {
            market_type: MarketType::Futures,
            ..order
        };
        for value in [
            serde_json::json!({"sendStatus":{"order_id":"O-1","orderEvents":[]}}),
            serde_json::json!({"sendStatus":{"status":"placed","order_id":"O-1","orderEvents":[{"type":"EXECUTION"}]}}),
        ] {
            assert!(matches!(
                normalize_futures_submission(200, &value, order.clone()),
                Err(OrderExecutionError::Indeterminate { client_order_id, .. }) if client_order_id == "original"
            ));
        }
    }

    #[test]
    fn native_futures_recovery_and_ioc_terminal_statuses_are_recognized() {
        let entry =
            serde_json::json!({"status":"FULLY_EXECUTED","order":{"quantity":2,"filled":2}});
        let row = &entry["order"];
        assert_eq!(
            futures_recovery_status(&entry, row).unwrap(),
            OrderStatus::Filled
        );
        let order = SubmitOrder {
            venue: Venue::Kraken,
            market_type: MarketType::Futures,
            instrument: "PF_XBTUSD".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            order_type: arb_domain::OrderType::Market,
            quote_quantity: None,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("original").unwrap(),
        };
        let rejected =
            serde_json::json!({"sendStatus":{"status":"iocWouldNotExecute","order_id":"O-1"}});
        assert!(
            matches!(normalize_futures_submission(200, &rejected, order.clone()),
            Err(OrderExecutionError::Indeterminate { detail, .. }) if detail == "iocWouldNotExecute")
        );
        let filled = serde_json::json!({"sendStatus":{"status":"filled","order_id":"O-2",
            "orderEvents":[{"type":"EXECUTION","amount":1}]}});
        assert_eq!(
            normalize_futures_submission(200, &filled, order)
                .unwrap()
                .immediately_filled,
            Decimal::ONE
        );
    }

    #[test]
    fn recovery_requires_executed_quantity_for_both_products() {
        let locator = OrderLocator {
            venue: Venue::Kraken,
            market_type: MarketType::Spot,
            instrument: "XBTUSD".into(),
            venue_order_id: Some("O-1".into()),
            client_order_id: arb_domain::ClientOrderId::new("original").unwrap(),
        };
        let spot = serde_json::json!({"status":"closed","vol":"2"});
        assert!(matches!(
            normalize_spot_order(&locator, "O-1", &spot),
            Err(OrderExecutionError::DataParse(error)) if error == DataParseError::missing("vol_exec")
        ));
        let futures = serde_json::json!({"size":2,"filled":"bad","filledSize":1});
        assert!(matches!(
            normalize_futures_order(&locator, &futures, None),
            Err(OrderExecutionError::DataParse(error)) if error == DataParseError::unparseable("filled")
        ));
    }

    use crate::{KrakenCredentials, KrakenSpotOrderAdapter};
    use arb_domain::{ClientOrderId, OrderSide, SubmitOrder};
    use arb_ports::OrderExecutionPort;

    #[test]
    fn spot_signature_matches_documented_algorithm() {
        assert_eq!(
            spot_signature("c2VjcmV0", "/0/private/AddOrder", 1, "nonce=1").unwrap(),
            "p1MkCjSbNNnJMsDFRZSGg0npK9zy8KpPxOhPKnLyccSYkF9SGgJNqnI9JdYl1+kT/k3PPC7WMBzPgF7BS6ZkYA=="
        );
    }

    #[tokio::test]
    async fn spot_client_id_free_text_length_is_checked_before_http() {
        // The public market adapter installs the workspace rustls provider; no market request is
        // started here. The invalid secret makes this test fail with Authentication if the Spot
        // length guard is ever removed, before any real endpoint could be contacted.
        let (status_tx, _status_rx) = tokio::sync::mpsc::channel(1);
        let _market_data = crate::market_data::spot::new(status_tx);
        let adapter = KrakenSpotOrderAdapter::new(KrakenCredentials::new(
            "fake-spot-key",
            "!",
            "fake-futures-key",
            "!",
        ))
        .unwrap();
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Kraken,
            market_type: MarketType::Spot,
            instrument: "XBTUSD".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            // Historical runtime IDs exceeded the documented 18-character free-text limit.
            client_order_id: ClientOrderId::new("q0123456789abcdef012345").unwrap(),
        };
        let result = adapter.submit_order(order.clone()).await;
        assert!(matches!(
            result,
            Err(OrderExecutionError::InvalidOrder(message))
                if message.contains("at most 18 characters")
        ));
        let valid = SubmitOrder {
            client_order_id: ClientOrderId::new("ABCDEFGHIJKLMNOP23").unwrap(),
            ..order
        };
        // Valid length reaches the deliberately invalid signing key without making an HTTP call.
        assert!(matches!(
            adapter.submit_order(valid).await,
            Err(OrderExecutionError::Authentication(_))
        ));
    }

    #[test]
    fn futures_signature_matches_independent_hmac_vector() {
        assert_eq!(
            futures_signature("c2VjcmV0", "/api/v3/sendorder", 1, "orderType=ioc").unwrap(),
            "kcYm0WmO5mk6kVRI7+D6I0jkOd6P0wm/fUUmCuwaLmg6IXeJBSSHD7WsoOgEzvhEe+d+ONNiPB75zDVcEm0DzQ=="
        );
    }

    #[test]
    fn native_market_wire_uses_market_types_and_base_quantity() {
        let spot = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: None,
            venue: Venue::Kraken,
            market_type: MarketType::Spot,
            instrument: "XBTUSD".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::new(25, 4),
            limit_price: Decimal::from(100),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("kraken-market").unwrap(),
        };
        let spot_wire = encode(&spot_order_fields(&spot, 7));
        assert!(spot_wire.contains("ordertype=market"));
        assert!(spot_wire.contains("volume=0.0025"));
        assert!(!spot_wire.contains("price="));
        assert!(!spot_wire.contains("timeinforce="));

        let futures_wire = encode(
            &futures_order_fields(&SubmitOrder {
                market_type: MarketType::Futures,
                ..spot
            })
            .unwrap(),
        );
        assert!(futures_wire.contains("orderType=mkt"));
        assert!(futures_wire.contains("size=0.0025"));
        assert!(!futures_wire.contains("limitPrice="));
    }

    #[test]
    fn normalizes_closed_spot_order() {
        let locator = OrderLocator {
            venue: Venue::Kraken,
            market_type: MarketType::Spot,
            instrument: "XBTUSD".into(),
            venue_order_id: Some("O-1".into()),
            client_order_id: ClientOrderId::new("arb-1").unwrap(),
        };
        let state = normalize_spot_order(
            &locator,
            "O-1",
            &serde_json::json!({
                "status": "closed",
                "vol": "2.0",
                "vol_exec": "2.0",
                "price": "100.5"
            }),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Filled);
        assert_eq!(state.filled_quantity, Decimal::new(2, 0));
        assert_eq!(state.average_fill_price, Some(Decimal::new(1005, 1)));
    }

    #[test]
    fn spot_query_and_cancel_identifier_prefers_txid_and_falls_back_to_cl_ord_id() {
        let mut locator = OrderLocator {
            venue: Venue::Kraken,
            market_type: MarketType::Spot,
            instrument: "XBTUSD".into(),
            venue_order_id: Some("O-1".into()),
            client_order_id: ClientOrderId::new("kraken-spot-client").unwrap(),
        };
        assert_eq!(spot_order_identifier(&locator), ("txid", "O-1"));
        locator.venue_order_id = None;
        assert_eq!(
            spot_order_identifier(&locator),
            ("cl_ord_id", "kraken-spot-client")
        );
        assert_eq!(
            encode(&[
                ("nonce", "1".into()),
                (
                    spot_order_identifier(&locator).0,
                    spot_order_identifier(&locator).1.into()
                )
            ]),
            "nonce=1&cl_ord_id=kraken-spot-client"
        );
    }

    #[test]
    fn selects_the_matching_client_order_and_recovers_the_map_key() {
        let mut locator = OrderLocator {
            venue: Venue::Kraken,
            market_type: MarketType::Spot,
            instrument: "XBTUSD".into(),
            venue_order_id: None,
            client_order_id: ClientOrderId::new("kraken-target").unwrap(),
        };
        let value = serde_json::json!({
            "O-other": {"cl_ord_id": "kraken-other", "status": "open"},
            "O-target": {"cl_ord_id": "kraken-target", "status": "closed"}
        });
        let result = value.as_object().unwrap();
        let (venue_order_id, row) = select_spot_order(&locator, result).unwrap();
        assert_eq!(venue_order_id, "O-target");
        assert_eq!(row.get("status").and_then(Value::as_str), Some("closed"));

        locator.client_order_id = ClientOrderId::new("kraken-missing").unwrap();
        assert!(matches!(
            select_spot_order(&locator, result),
            Err(OrderExecutionError::Indeterminate { .. })
        ));
    }

    #[test]
    fn normalizes_cancelled_futures_event() {
        let locator = OrderLocator {
            venue: Venue::Kraken,
            market_type: MarketType::Swap,
            instrument: "PI_XBTUSD".into(),
            venue_order_id: Some("O-2".into()),
            client_order_id: ClientOrderId::new("arb-2").unwrap(),
        };
        let state = normalize_futures_order(
            &locator,
            &serde_json::json!({
                "orderId": "O-2",
                "quantity": 5,
                "filled": 2,
                "limitPrice": 100
            }),
            Some(OrderStatus::Cancelled),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Cancelled);
        assert_eq!(state.requested_quantity, Decimal::new(5, 0));
        assert_eq!(state.filled_quantity, Decimal::new(2, 0));
    }

    #[test]
    fn sums_only_kraken_execution_events() {
        let filled = futures_execution_fill(&serde_json::json!({
            "sendStatus": {
                "orderEvents": [
                    {"type":"EXECUTION", "amount":"0.25"},
                    {"type":"ORDER_PLACED"},
                    {"type":"EXECUTION", "amount":0.5}
                ]
            }
        }))
        .unwrap();
        assert_eq!(filled, Decimal::new(75, 2));
    }

    #[test]
    fn rejects_execution_events_without_amount() {
        assert!(matches!(
            futures_execution_fill(&serde_json::json!({
                "sendStatus": {"orderEvents": [{"type":"EXECUTION"}]}
            })),
            Err(OrderExecutionError::Protocol(_))
        ));
    }

    #[test]
    fn classifies_documented_futures_balance_rejection_only() {
        assert!(matches!(
            futures_submit_rejection(200, "insufficientAvailableFunds", "insufficient funds"),
            OrderExecutionError::InsufficientFunds { code, message }
                if code == "insufficientAvailableFunds" && message == "insufficient funds"
        ));
        assert!(matches!(
            futures_submit_rejection(500, "insufficientAvailableFunds", "server error"),
            OrderExecutionError::Rejected { code, .. }
                if code == "insufficientAvailableFunds"
        ));
        assert!(matches!(
            futures_submit_rejection(200, "unknown", "unknown"),
            OrderExecutionError::Rejected { code, .. } if code == "unknown"
        ));
    }

    #[test]
    fn parses_all_spot_open_orders_including_unknown_catalog_pairs() {
        let orders = parse_spot_open_orders(
            &serde_json::json!({
                "result": {
                    "open": {
                        "O-target": {
                            "descr": {"pair": "XBTUSD"},
                            "cl_ord_id": "arb-spot"
                        },
                        "O-other": {"descr": {"pair": "ETHUSD"}}
                    }
                }
            }),
            MarketType::Spot,
        )
        .unwrap();
        assert_eq!(orders.len(), 2);
        let target = orders
            .iter()
            .find(|order| order.instrument == "XBTUSD")
            .unwrap();
        assert_eq!(target.venue_order_id.as_deref(), Some("O-target"));
        assert_eq!(target.client_order_id.as_str(), "arb-spot");
        assert!(orders.iter().any(|order| order.instrument == "ETHUSD"));
    }

    #[test]
    fn parses_all_futures_open_orders_including_unknown_catalog_symbols() {
        let orders = parse_futures_open_orders(
            &serde_json::json!({
                "openOrders": [
                    {"orderId": "O-future", "symbol": "PI_XBTUSD", "cliOrdId": "arb-futures"},
                    {"order_id": "O-other", "symbol": "PI_ETHUSD"}
                ]
            }),
            MarketType::Futures,
        )
        .unwrap();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].instrument, "PI_XBTUSD");
        assert_eq!(orders[0].venue_order_id.as_deref(), Some("O-future"));
        assert_eq!(orders[0].client_order_id.as_str(), "arb-futures");
        assert!(orders.iter().any(|order| order.instrument == "PI_ETHUSD"));
    }
}
