//! 保存 Gate 私有 API 凭据、合约规则，并集中实现签名、认证传输和订单状态归一化。
//! 账户、诊断、历史与执行 Adapter 传入原生请求及可选的数量换算上下文，获得统一认证响应后继续解析各产品字段。
//! 也集中判断「合约账户尚未激活」这一 Gate 拒绝语义，供发现、权益与快照共用。
//! 本模块不决定产品路由、交易所响应 schema、账户快照、订单策略或私有 WebSocket 生命周期。

use arb_domain::data_anomaly::DataParseError;
use arb_domain::{OrderLocator, OrderState, OrderStatus, SubmitOrder, Venue};
use arb_ports::{AccountDataError, OrderExecutionError};
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::{fmt, time::Duration};

pub(crate) const BASE_URL: &str = "https://api.gateio.ws/api/v4";

type HmacSha512 = Hmac<Sha512>;

/// Gate 对从未划入资金的 USDT 合约账户返回 `USER_NOT_FOUND`：Key 有合约权限、账户尚未激活。
/// 发现、权益与账户快照把它当作余额与持仓为零的已开通产品，其他拒绝照常上报。
pub(crate) fn futures_account_inactive(error: &AccountDataError) -> bool {
    matches!(error, AccountDataError::Rejected { code, .. } if code == "USER_NOT_FOUND")
}

#[derive(Clone)]
pub struct GateCredentials {
    api_key: String,
    api_secret: String,
}

impl GateCredentials {
    #[must_use]
    pub fn new(api_key: impl Into<String>, api_secret: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            api_secret: api_secret.into(),
        }
    }

    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    pub(crate) fn api_secret(&self) -> &str {
        &self.api_secret
    }
}

impl fmt::Debug for GateCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GateCredentials")
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct GateContractSpec {
    pub instrument: String,
    /// Base-asset quantity represented by one integer Gate contract.
    pub quanto_multiplier: Decimal,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct GateCrossExContractSpec {
    pub instrument: String,
    pub min_quantity: Option<Decimal>,
    pub min_notional: Option<Decimal>,
}

fn sign_payload(
    secret: &str,
    method: &str,
    path: &str,
    query: &str,
    body: &str,
    timestamp: u64,
) -> Result<String, String> {
    let body_hash = hex::encode(Sha512::digest(body.as_bytes()));
    let payload = format!("{method}\n/api/v4{path}\n{query}\n{body_hash}\n{timestamp}");
    let mut mac = HmacSha512::new_from_slice(secret.as_bytes())
        .map_err(|_| "invalid HMAC secret".to_owned())?;
    mac.update(payload.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

#[derive(Debug)]
pub(crate) enum GatePrivateRestError {
    Authentication(String),
    Transport(String),
}

impl GatePrivateRestError {
    pub(crate) fn into_account(self) -> AccountDataError {
        match self {
            Self::Authentication(detail) => AccountDataError::Authentication(detail),
            Self::Transport(detail) => AccountDataError::Transport(detail),
        }
    }

    pub(crate) fn into_order(self) -> OrderExecutionError {
        match self {
            Self::Authentication(detail) => OrderExecutionError::Authentication(detail),
            Self::Transport(detail) => OrderExecutionError::Transport(detail),
        }
    }

    pub(crate) fn into_submit(self, order: &SubmitOrder) -> OrderExecutionError {
        match self {
            Self::Authentication(detail) => OrderExecutionError::Authentication(detail),
            Self::Transport(detail) => OrderExecutionError::indeterminate(order, detail),
        }
    }

    pub(crate) fn into_recovery(self, locator: &OrderLocator) -> OrderExecutionError {
        match self {
            Self::Authentication(detail) => OrderExecutionError::Authentication(detail),
            Self::Transport(detail) => OrderExecutionError::indeterminate_locator(locator, detail),
        }
    }
}

/// Classifies only documented Gate order rejection labels.
///
/// Responses outside the client-error range, including rate limits and server errors, remain
/// generic rejections so submit uncertainty is not converted into a balance conclusion.
// Official labels: https://www.gate.com/docs/developers/apiv4/en/
// CrossEx labels: https://www.gate.com/docs/developers/crossex/
pub(crate) fn order_rejection(status: u16, code: &str, message: &str) -> OrderExecutionError {
    if (200..=499).contains(&status)
        && !matches!(status, 408 | 429)
        && matches!(
            code,
            "BALANCE_NOT_ENOUGH"
                | "INSUFFICIENT_AVAILABLE"
                | "TRADE_INSUFFICIENT_AVAILABLE_ERROR"
                | "TRADE_INSUFFICIENT_AVAILABLE_MARGIN_ERROR"
        )
    {
        return OrderExecutionError::insufficient_funds(code, message);
    }
    // Gate API v4 documents `ORDER_NOT_FOUND` for spot/margin and futures orders.
    if (400..=499).contains(&status) && !matches!(status, 408 | 429) && code == "ORDER_NOT_FOUND" {
        return OrderExecutionError::order_not_found(code, message);
    }
    OrderExecutionError::rejected(status, code, message)
}

pub(crate) fn private_client() -> Result<reqwest::Client, GatePrivateRestError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| GatePrivateRestError::Authentication(error.to_string()))
}

pub(crate) async fn signed_request(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    method: reqwest::Method,
    path: &str,
    query: &str,
    body: &str,
    extra_headers: &[(&'static str, &'static str)],
) -> Result<reqwest::Response, GatePrivateRestError> {
    let timestamp = unix_seconds()?;
    let signature = sign_payload(
        credentials.api_secret(),
        method.as_str(),
        path,
        query,
        body,
        timestamp,
    )
    .map_err(GatePrivateRestError::Authentication)?;
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    let mut request = client
        .request(method, format!("{BASE_URL}{path}{suffix}"))
        .header("KEY", credentials.api_key())
        .header("Timestamp", timestamp.to_string())
        .header("SIGN", signature);
    if !body.is_empty() {
        request = request
            .header("Content-Type", "application/json")
            .body(body.to_owned());
    }
    for (name, value) in extra_headers {
        request = request.header(*name, *value);
    }
    request
        .send()
        .await
        .map_err(|error| GatePrivateRestError::Transport(error.to_string()))
}

fn unix_seconds() -> Result<u64, GatePrivateRestError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| GatePrivateRestError::Authentication("system clock before Unix epoch".into()))
}

pub(crate) fn gate_text_for_client_id(
    client_order_id: &arb_domain::ClientOrderId,
) -> Result<String, OrderExecutionError> {
    if client_order_id.as_str().len() > 26 {
        return Err(OrderExecutionError::InvalidOrder(
            "Gate client order id must be at most 26 characters after the required t- prefix"
                .into(),
        ));
    }
    Ok(format!("t-{client_order_id}"))
}

pub(crate) fn gate_text(order: &arb_domain::SubmitOrder) -> Result<String, OrderExecutionError> {
    gate_text_for_client_id(&order.client_order_id)
}

pub(crate) const fn side_lower(side: arb_domain::OrderSide) -> &'static str {
    match side {
        arb_domain::OrderSide::Buy => "buy",
        arb_domain::OrderSide::Sell => "sell",
    }
}

pub(crate) const fn tif(value: arb_domain::TimeInForce) -> &'static str {
    match value {
        arb_domain::TimeInForce::Gtc => "gtc",
        arb_domain::TimeInForce::Ioc => "ioc",
        arb_domain::TimeInForce::Fok => "fok",
        arb_domain::TimeInForce::PostOnly => "poc",
    }
}

pub(crate) fn value_as_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
}

/// Gate Spot market-buy orders submit amount/left in quote units. Only these
/// explicit cumulative fields are base-unit fills; left must never be
/// subtracted from a quote budget and exposed as a base quantity.
pub(crate) fn gate_spot_market_buy(value: &Value) -> bool {
    value
        .get("side")
        .and_then(Value::as_str)
        .is_some_and(|side| side.eq_ignore_ascii_case("buy"))
        && value
            .get("type")
            .or_else(|| value.get("order_type"))
            .or_else(|| value.get("orderType"))
            .and_then(Value::as_str)
            .is_some_and(|order_type| order_type.eq_ignore_ascii_case("market"))
}

pub(crate) fn gate_spot_base_fill(value: &Value) -> Result<Option<Decimal>, DataParseError> {
    optional_decimal(value, &["filled_amount", "filled_size", "executed_qty"])
}

pub(crate) fn optional_decimal(
    row: &Value,
    fields: &[&'static str],
) -> Result<Option<Decimal>, DataParseError> {
    for &field in fields {
        if let Some(value) = row.get(field) {
            return match value {
                Value::String(text) => text.parse().ok(),
                Value::Number(number) => number.to_string().parse().ok(),
                _ => None,
            }
            .map(Some)
            .ok_or_else(|| DataParseError::unparseable(field));
        }
    }
    Ok(None)
}

pub(crate) fn required_decimal(
    row: &Value,
    fields: &[&'static str],
) -> Result<Decimal, DataParseError> {
    optional_decimal(row, fields)?.ok_or_else(|| DataParseError::missing(fields[0]))
}

pub(crate) fn filled_from_remaining(
    requested: Decimal,
    remaining: Decimal,
) -> Result<Decimal, DataParseError> {
    let filled = requested.abs() - remaining.abs();
    if filled < Decimal::ZERO {
        return Err(DataParseError::implausible("left"));
    }
    Ok(filled)
}

pub(crate) fn normalize_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    normalize_order_state_with_multiplier(locator, value, Decimal::ONE)
}

pub(crate) fn normalize_order_state_with_multiplier(
    locator: &OrderLocator,
    value: &Value,
    quantity_multiplier: Decimal,
) -> Result<OrderState, OrderExecutionError> {
    let quote_market_buy = locator.venue == Venue::Gate
        && locator.market_type == arb_domain::MarketType::Spot
        && gate_spot_market_buy(value);
    let explicit_filled = gate_spot_base_fill(value).map_err(OrderExecutionError::DataParse)?;
    let (requested_quantity, filled_quantity) = if quote_market_buy {
        let filled = explicit_filled.ok_or_else(|| {
            OrderExecutionError::DataParse(DataParseError::missing("filled_amount"))
        })? * quantity_multiplier;
        (filled, filled)
    } else {
        let requested = required_decimal(value, &["amount", "size", "qty"])
            .map_err(OrderExecutionError::DataParse)?;
        let filled = if let Some(filled) = explicit_filled {
            filled
        } else {
            let left = required_decimal(value, &["left", "remaining", "remaining_qty"])
                .map_err(OrderExecutionError::DataParse)?;
            filled_from_remaining(requested, left).map_err(OrderExecutionError::DataParse)?
        };
        (
            requested * quantity_multiplier,
            filled * quantity_multiplier,
        )
    };
    if filled_quantity < Decimal::ZERO {
        return Err(OrderExecutionError::DataParse(DataParseError::implausible(
            "filled_amount",
        )));
    }
    let finish_as = value.get("finish_as").and_then(Value::as_str);
    let status_value = value
        .get("status")
        .or_else(|| value.get("state"))
        .and_then(Value::as_str);
    let status = match status_value {
        Some("open" | "put") => {
            if filled_quantity.is_zero() {
                OrderStatus::Open
            } else {
                OrderStatus::PartiallyFilled
            }
        }
        Some("closed" | "finished") => match finish_as {
            Some("filled") => OrderStatus::Filled,
            Some("cancelled" | "cancelled_by_user" | "ioc" | "stp") => OrderStatus::Cancelled,
            Some("expired") => OrderStatus::Expired,
            Some("rejected") => OrderStatus::Rejected,
            _ if !quote_market_buy
                && !requested_quantity.is_zero()
                && filled_quantity.abs() >= requested_quantity.abs() =>
            {
                OrderStatus::Filled
            }
            _ => OrderStatus::Cancelled,
        },
        Some("cancelled" | "canceled" | "CANCELLED" | "CANCELED") => OrderStatus::Cancelled,
        Some("NEW" | "OPEN") => OrderStatus::Open,
        Some("PARTIALLY_FILLED") => OrderStatus::PartiallyFilled,
        Some("FILLED") => OrderStatus::Filled,
        Some("FAIL" | "REJECT") => OrderStatus::Rejected,
        Some(other) => {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "unknown Gate order status {other}"
            )));
        }
        None => OrderStatus::Pending,
    };
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: value
            .get("id")
            .or_else(|| value.get("order_id"))
            .and_then(value_as_string),
        status,
        requested_quantity: requested_quantity.abs(),
        filled_quantity: filled_quantity.abs(),
        average_fill_price: decimal(
            value,
            &[
                "avg_deal_price",
                "fill_price",
                "avg_price",
                "executed_avg_price",
            ],
        )
        .filter(|price| !price.is_zero()),
        source_version: value
            .get("update_time_ms")
            .or_else(|| value.get("update_time"))
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
            }),
        observed_at_ns: unix_nanos(),
    })
}

fn decimal(value: &Value, fields: &[&str]) -> Option<Decimal> {
    fields.iter().find_map(|field| {
        value.get(*field).and_then(|value| {
            value
                .as_str()
                .and_then(|value| value.parse().ok())
                .or_else(|| value.as_i64().map(Decimal::from))
        })
    })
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
    use arb_domain::{
        ClientOrderId, MarketType, OrderLocator, OrderSide, OrderStatus, PositionSide, TimeInForce,
        Venue,
    };

    #[test]
    fn gate_signature_includes_api_v4_and_body_hash() {
        assert_eq!(
            sign_for_test("secret", "POST", "/spot/orders", "", "{}", 1),
            "47521c4ee215a291ce94303a37b0fd5f0956f68c46b1e715f9aac3fc1258e3e378e24d72db112109d921f0313af37efa1973ea669f7d92963adc5f7ea7368c14"
        );
    }

    #[test]
    fn normalizes_gate_ioc_partial_fill_as_cancelled_terminal_state() {
        let locator = OrderLocator {
            venue: Venue::Gate,
            market_type: MarketType::Futures,
            instrument: "BTC_USDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({
                "id": 42, "status": "finished", "finish_as": "ioc",
                "size": 2, "left": 1, "fill_price": "100", "update_time": 12
            }),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Cancelled);
        assert_eq!(state.filled_quantity, Decimal::ONE);
    }

    #[test]
    fn normalizes_gate_futures_partial_fill_in_base_units() {
        let locator = OrderLocator {
            venue: Venue::Gate,
            market_type: MarketType::Futures,
            instrument: "BTC_USDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state_with_multiplier(
            &locator,
            &serde_json::json!({"id": 42, "status": "open", "size": "10000", "left": "7500"}),
            Decimal::new(1, 4),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::PartiallyFilled);
        assert_eq!(state.requested_quantity, Decimal::ONE);
        assert_eq!(state.filled_quantity, Decimal::new(25, 2));
    }

    #[test]
    fn normalizes_gate_futures_finished_fill_in_base_units() {
        let locator = OrderLocator {
            venue: Venue::Gate,
            market_type: MarketType::Futures,
            instrument: "BTC_USDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state_with_multiplier(
            &locator,
            &serde_json::json!({
                "id": 42,
                "status": "finished",
                "finish_as": "filled",
                "size": "10000",
                "left": "0"
            }),
            Decimal::new(1, 4),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Filled);
        assert_eq!(state.requested_quantity, Decimal::ONE);
        assert_eq!(state.filled_quantity, Decimal::ONE);
    }

    #[test]
    fn normalizes_gate_spot_market_buy_from_explicit_base_fill() {
        let locator = OrderLocator {
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({
                "id": 42,
                "type": "market",
                "side": "buy",
                "status": "closed",
                "finish_as": "filled",
                "amount": "70",
                "left": "0.143511",
                "filled_amount": "0.00299",
                "avg_deal_price": "23410"
            }),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Filled);
        assert_eq!(state.requested_quantity, Decimal::new(299, 5));
        assert_eq!(state.filled_quantity, Decimal::new(299, 5));
    }

    #[test]
    fn rejects_gate_spot_market_buy_without_explicit_base_fill() {
        let locator = OrderLocator {
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: ClientOrderId::new("arb-42").unwrap(),
        };
        let error = normalize_order_state(
            &locator,
            &serde_json::json!({
                "id": 42, "type": "market", "side": "buy",
                "status": "closed", "finish_as": "ioc",
                "amount": "70", "left": "0"
            }),
        )
        .unwrap_err();
        assert!(
            matches!(error, OrderExecutionError::DataParse(error) if error == DataParseError::missing("filled_amount"))
        );
    }

    #[test]
    fn shared_transport_preserves_submit_and_recovery_uncertainty() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("gate-shared-rest").unwrap(),
        };
        assert!(matches!(
            GatePrivateRestError::Transport("timeout".into()).into_submit(&order),
            OrderExecutionError::Indeterminate { ref client_order_id, .. }
                if client_order_id == "gate-shared-rest"
        ));

        let locator = OrderLocator {
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            venue_order_id: None,
            client_order_id: order.client_order_id,
        };
        assert!(matches!(
            GatePrivateRestError::Transport("timeout".into()).into_recovery(&locator),
            OrderExecutionError::Indeterminate { ref client_order_id, .. }
                if client_order_id == "gate-shared-rest"
        ));
    }

    #[test]
    fn classifies_only_documented_balance_labels_and_preserves_server_errors() {
        for code in [
            "BALANCE_NOT_ENOUGH",
            "INSUFFICIENT_AVAILABLE",
            "TRADE_INSUFFICIENT_AVAILABLE_ERROR",
            "TRADE_INSUFFICIENT_AVAILABLE_MARGIN_ERROR",
        ] {
            assert!(matches!(
                order_rejection(400, code, "balance is not enough"),
                OrderExecutionError::InsufficientFunds { code: actual, .. }
                    if actual == code
            ));
        }
        assert!(matches!(
            order_rejection(500, "BALANCE_NOT_ENOUGH", "server error"),
            OrderExecutionError::Rejected { code, .. } if code == "BALANCE_NOT_ENOUGH"
        ));
        assert!(matches!(
            order_rejection(400, "UNKNOWN", "unknown"),
            OrderExecutionError::Rejected { code, .. } if code == "UNKNOWN"
        ));
        assert!(matches!(
            order_rejection(404, "ORDER_NOT_FOUND", "Order not found"),
            OrderExecutionError::OrderNotFound { code, .. } if code == "ORDER_NOT_FOUND"
        ));
        for status in [429, 500] {
            assert!(matches!(
                order_rejection(status, "ORDER_NOT_FOUND", "Order not found"),
                OrderExecutionError::Rejected { .. }
            ));
        }
    }

    #[test]
    fn gate_client_id_uses_the_same_t_prefix_for_submit_and_recovery() {
        let client_order_id = ClientOrderId::new("arb-42").unwrap();
        assert_eq!(
            gate_text_for_client_id(&client_order_id).unwrap(),
            "t-arb-42"
        );
    }

    fn sign_for_test(
        secret: &str,
        method: &str,
        path: &str,
        query: &str,
        body: &str,
        timestamp: u64,
    ) -> String {
        sign_payload(secret, method, path, query, body, timestamp).unwrap()
    }
}
