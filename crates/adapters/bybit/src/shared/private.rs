//! 提供 Bybit 私有 V5 REST 的凭据、签名、认证头、超时传输和统一响应信封。
//! 账户、诊断、执行与历史模块传入原生 path/query/body，并在各自边界继续解析产品字段。
//! 本模块不决定产品路由、订单语义、仓位换算、重试策略或私有 WebSocket 生命周期；只按官方
//! [V5 错误码](https://bybit-exchange.github.io/docs/v5/error)把 10001（参数）、10003（API
//! key）、10004（签名）、10005（权限）和 10029（无效交易对）在成功或确定性 HTTP 请求状态中
//! 归一为确定的参数/认证错误，并把官方明确的余额/保证金拒绝码归一为资金拒单；其余错误保留
//! 原始拒绝状态，避免把限流、超时和服务错误误判为参数或资金错误。

use arb_domain::data_anomaly::DataParseError;
use arb_domain::{OrderLocator, SubmitOrder};
use arb_ports::{AccountDataError, OrderExecutionError};
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use sha2::Sha256;
use std::{fmt, time::Duration};

type HmacSha256 = Hmac<Sha256>;

const BASE_URL: &str = "https://api.bybit.com";
pub(crate) const DEFAULT_RECV_WINDOW_MS: u64 = 5_000;

#[derive(Clone)]
pub struct BybitCredentials {
    api_key: String,
    api_secret: String,
}

impl BybitCredentials {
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

impl fmt::Debug for BybitCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BybitCredentials")
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone)]
pub(crate) struct BybitPrivateRest {
    client: reqwest::Client,
    credentials: BybitCredentials,
    recv_window_ms: u64,
}

impl BybitPrivateRest {
    pub(crate) fn new(credentials: BybitCredentials) -> Result<Self, BybitPrivateRestError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| BybitPrivateRestError::Authentication(error.to_string()))?,
            credentials,
            recv_window_ms: DEFAULT_RECV_WINDOW_MS,
        })
    }

    pub(crate) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub(crate) fn credentials(&self) -> &BybitCredentials {
        &self.credentials
    }

    pub(crate) async fn signed_get(
        &self,
        path: &str,
        query: &str,
    ) -> Result<BybitPrivateResponse, BybitPrivateRestError> {
        let timestamp = unix_millis()?;
        let signature = self.signature(timestamp, query)?;
        let suffix = if query.is_empty() {
            String::new()
        } else {
            format!("?{query}")
        };
        let response = self
            .client
            .get(format!("{BASE_URL}{path}{suffix}"))
            .headers(self.auth_headers(timestamp, &signature)?)
            .send()
            .await
            .map_err(|error| BybitPrivateRestError::Transport(error.to_string()))?;
        BybitPrivateResponse::from_response(response).await
    }

    pub(crate) async fn signed_post(
        &self,
        path: &str,
        body: &str,
    ) -> Result<BybitPrivateResponse, BybitPrivateRestError> {
        let timestamp = unix_millis()?;
        let signature = self.signature(timestamp, body)?;
        let response = self
            .client
            .post(format!("{BASE_URL}{path}"))
            .headers(self.auth_headers(timestamp, &signature)?)
            .header("Content-Type", "application/json")
            .body(body.to_owned())
            .send()
            .await
            .map_err(|error| BybitPrivateRestError::Transport(error.to_string()))?;
        BybitPrivateResponse::from_response(response).await
    }

    fn signature(
        &self,
        timestamp: u64,
        query_or_body: &str,
    ) -> Result<String, BybitPrivateRestError> {
        let payload = format!(
            "{timestamp}{}{window}{query_or_body}",
            self.credentials.api_key(),
            window = self.recv_window_ms
        );
        sign_payload(self.credentials.api_secret(), &payload)
    }

    fn auth_headers(
        &self,
        timestamp: u64,
        signature: &str,
    ) -> Result<HeaderMap, BybitPrivateRestError> {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("X-BAPI-API-KEY", self.credentials.api_key().to_owned()),
            ("X-BAPI-SIGN", signature.to_owned()),
            ("X-BAPI-SIGN-TYPE", "2".to_owned()),
            ("X-BAPI-TIMESTAMP", timestamp.to_string()),
            ("X-BAPI-RECV-WINDOW", self.recv_window_ms.to_string()),
        ] {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                    BybitPrivateRestError::Authentication("invalid Bybit header".into())
                })?,
                HeaderValue::from_str(&value).map_err(|_| {
                    BybitPrivateRestError::Authentication(
                        "invalid Bybit authentication header".into(),
                    )
                })?,
            );
        }
        Ok(headers)
    }
}

pub(crate) struct BybitPrivateResponse {
    status: u16,
    value: Value,
}

impl BybitPrivateResponse {
    async fn from_response(response: reqwest::Response) -> Result<Self, BybitPrivateRestError> {
        let status = response.status().as_u16();
        let value = response
            .json()
            .await
            .map_err(|error| BybitPrivateRestError::InvalidJson(error.to_string()))?;
        Ok(Self { status, value })
    }

    pub(crate) fn into_value(
        self,
        accepted_codes: &[i64],
        default_rejection: &'static str,
    ) -> Result<Value, BybitPrivateRestError> {
        let code = self
            .value
            .get("retCode")
            .ok_or(BybitPrivateRestError::DataParse(DataParseError::missing(
                "retCode",
            )))?
            .as_i64()
            .ok_or(BybitPrivateRestError::DataParse(
                DataParseError::unparseable("retCode"),
            ))?;
        if (200..300).contains(&self.status) && (code == 0 || accepted_codes.contains(&code)) {
            return Ok(self.value);
        }
        Err(BybitPrivateRestError::Rejected {
            status: self.status,
            code: code.to_string(),
            message: self
                .value
                .get("retMsg")
                .and_then(Value::as_str)
                .unwrap_or(default_rejection)
                .into(),
        })
    }
}

#[derive(Debug)]
pub(crate) enum BybitPrivateRestError {
    Authentication(String),
    Transport(String),
    InvalidJson(String),
    DataParse(DataParseError),
    Rejected {
        status: u16,
        code: String,
        message: String,
    },
}

impl BybitPrivateRestError {
    pub(crate) fn into_account(self) -> AccountDataError {
        match self {
            Self::DataParse(error) => error.into(),
            Self::Authentication(detail) => AccountDataError::Authentication(detail),
            Self::Transport(detail) => AccountDataError::Transport(detail),
            Self::InvalidJson(detail) => {
                AccountDataError::Transport(format!("invalid Bybit JSON: {detail}"))
            }
            Self::Rejected {
                status,
                code,
                message,
            } => account_rejection(status, code, message),
        }
    }

    pub(crate) fn into_prepare(self) -> OrderExecutionError {
        match self {
            Self::DataParse(error) => OrderExecutionError::DataParse(error),
            Self::Authentication(detail) => OrderExecutionError::Authentication(detail),
            Self::Transport(detail) => OrderExecutionError::Transport(detail),
            Self::InvalidJson(detail) => {
                OrderExecutionError::Protocol(format!("invalid Bybit JSON response: {detail}"))
            }
            Self::Rejected {
                status,
                code,
                message,
            } => order_rejection(status, code, message),
        }
    }

    pub(crate) fn into_submit(self, order: &SubmitOrder) -> OrderExecutionError {
        match self {
            Self::DataParse(error) => OrderExecutionError::indeterminate(order, error.to_string()),
            Self::Authentication(detail) => OrderExecutionError::Authentication(detail),
            Self::Transport(detail) => OrderExecutionError::indeterminate(order, detail),
            Self::InvalidJson(detail) => OrderExecutionError::indeterminate(
                order,
                format!("invalid JSON response: {detail}"),
            ),
            Self::Rejected {
                status,
                code,
                message,
            } => order_rejection(status, code, message),
        }
    }

    pub(crate) fn into_recovery(self, locator: &OrderLocator) -> OrderExecutionError {
        match self {
            Self::DataParse(error) => OrderExecutionError::DataParse(error),
            Self::Authentication(detail) => OrderExecutionError::Authentication(detail),
            Self::Transport(detail) => OrderExecutionError::indeterminate_locator(locator, detail),
            Self::InvalidJson(detail) => OrderExecutionError::indeterminate_locator(
                locator,
                format!("invalid JSON response: {detail}"),
            ),
            Self::Rejected {
                status,
                code,
                message,
            } => order_rejection(status, code, message),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RejectionClass {
    Request,
    Authentication,
    InsufficientFunds,
}

fn classify_rejection(status: u16, code: &str) -> Option<RejectionClass> {
    if !(200..=499).contains(&status) || matches!(status, 408 | 429) {
        return None;
    }
    match code {
        "110007" | "110012" | "110014" | "110044" | "110045" | "110051" | "110052" | "110053" => {
            Some(RejectionClass::InsufficientFunds)
        }
        "10001" | "10029" => Some(RejectionClass::Request),
        "10003" | "10004" | "10005" => Some(RejectionClass::Authentication),
        _ => None,
    }
}

fn account_rejection(status: u16, code: String, message: String) -> AccountDataError {
    match classify_rejection(status, &code) {
        Some(RejectionClass::Request) => {
            AccountDataError::InvalidRequest(rejection_detail(status, &code, &message))
        }
        Some(RejectionClass::Authentication) => {
            AccountDataError::Authentication(rejection_detail(status, &code, &message))
        }
        Some(RejectionClass::InsufficientFunds) | None => AccountDataError::Rejected {
            status,
            code,
            message,
        },
    }
}

pub(crate) fn order_rejection(status: u16, code: String, message: String) -> OrderExecutionError {
    match classify_rejection(status, &code) {
        Some(RejectionClass::InsufficientFunds) => {
            OrderExecutionError::insufficient_funds(code, message)
        }
        Some(RejectionClass::Request) => {
            OrderExecutionError::InvalidOrder(rejection_detail(status, &code, &message))
        }
        Some(RejectionClass::Authentication) => {
            OrderExecutionError::Authentication(rejection_detail(status, &code, &message))
        }
        None => OrderExecutionError::rejected(status, code, message),
    }
}

fn rejection_detail(status: u16, code: &str, message: &str) -> String {
    format!("Bybit HTTP {status}, code {code}: {message}")
}

pub(crate) fn sign_payload(secret: &str, payload: &str) -> Result<String, BybitPrivateRestError> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| BybitPrivateRestError::Authentication("invalid HMAC secret".into()))?;
    mac.update(payload.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

pub(crate) fn unix_millis() -> Result<u64, BybitPrivateRestError> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| {
            BybitPrivateRestError::Authentication("system clock before Unix epoch".into())
        })?
        .as_millis();
    u64::try_from(millis)
        .map_err(|_| BybitPrivateRestError::Authentication("system clock is out of range".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{MarketType, Venue};
    use rust_decimal::Decimal;
    use serde_json::json;

    fn test_order(client_order_id: &str) -> SubmitOrder {
        let mut order = arb_adapter_testkit::submit_order_with_client_order_id(
            Venue::Bybit,
            MarketType::Spot,
            client_order_id,
        );
        order.limit_price = Decimal::ONE;
        order
    }

    fn test_locator(order: &SubmitOrder) -> OrderLocator {
        OrderLocator {
            venue: Venue::Bybit,
            market_type: MarketType::Spot,
            instrument: order.instrument.clone(),
            venue_order_id: None,
            client_order_id: order.client_order_id.clone(),
        }
    }

    #[test]
    fn signs_the_bybit_v5_payload_once_for_all_private_rest_callers() {
        assert_eq!(
            sign_payload("secret", "1key5000{}").unwrap(),
            "2da15d2f263b44a9a750069ea8eb57b544d03e79e477ede1e9c3f10b5ed1d959"
        );
    }

    #[test]
    fn response_envelope_accepts_explicit_prepare_codes_and_preserves_rejections() {
        let accepted = BybitPrivateResponse {
            status: 200,
            value: json!({"retCode": 110_043, "retMsg": "not modified"}),
        }
        .into_value(&[110_043], "unknown")
        .unwrap();
        assert_eq!(accepted["retCode"], 110_043);

        let error = BybitPrivateResponse {
            status: 429,
            value: json!({"retCode": 10006, "retMsg": "rate limit"}),
        }
        .into_value(&[], "unknown")
        .unwrap_err();
        assert!(matches!(
            error,
            BybitPrivateRestError::Rejected {
                status: 429,
                ref code,
                ref message,
            } if code == "10006" && message == "rate limit"
        ));
    }

    #[test]
    fn maps_documented_terminal_codes_without_reclassifying_transient_or_unknown_codes() {
        for (status, code, expected) in [
            (200, "10001", "request"),
            (200, "10029", "request"),
            (200, "10003", "authentication"),
            (200, "10004", "authentication"),
            (200, "10005", "authentication"),
            (400, "10001", "request"),
            (401, "10003", "authentication"),
        ] {
            let error = BybitPrivateRestError::Rejected {
                status,
                code: code.into(),
                message: "documented error".into(),
            }
            .into_account();
            match (expected, error) {
                ("request", AccountDataError::InvalidRequest(message))
                | ("authentication", AccountDataError::Authentication(message)) => {
                    assert!(message.contains(code));
                }
                _ => panic!("unexpected Bybit error class for {code}"),
            }
        }

        for (status, code) in [
            (200, "10006"),
            (200, "10016"),
            (200, "unknown"),
            (500, "10001"),
        ] {
            let error = BybitPrivateRestError::Rejected {
                status,
                code: code.into(),
                message: "preserve".into(),
            }
            .into_account();
            assert!(
                matches!(&error, AccountDataError::Rejected { status: actual, .. } if *actual == status)
            );
            assert!(error.is_retryable_read());
        }

        let order = test_order("bybit-shared-test");
        let locator = test_locator(&order);
        assert!(matches!(
            BybitPrivateRestError::Rejected {
                status: 200,
                code: "10001".into(),
                message: "bad parameter".into(),
            }
            .into_submit(&order),
            OrderExecutionError::InvalidOrder(message) if message.contains("10001")
        ));
        for code in [
            "110007", "110012", "110014", "110044", "110045", "110051", "110052", "110053",
        ] {
            assert!(matches!(
                BybitPrivateRestError::Rejected {
                    status: 200,
                    code: code.into(),
                    message: "insufficient balance".into(),
                }
                .into_submit(&order),
                OrderExecutionError::InsufficientFunds { code: ref actual, ref message }
                    if actual == code && message == "insufficient balance"
            ));
        }
        assert!(matches!(
            BybitPrivateRestError::Rejected {
                status: 200,
                code: "10003".into(),
                message: "bad key".into(),
            }
            .into_prepare(),
            OrderExecutionError::Authentication(message) if message.contains("10003")
        ));
        assert!(matches!(
            BybitPrivateRestError::Rejected {
                status: 200,
                code: "10001".into(),
                message: "bad parameter".into(),
            }
            .into_recovery(&locator),
            OrderExecutionError::InvalidOrder(message) if message.contains("10001")
        ));
    }

    #[test]
    fn submit_transport_and_json_failures_remain_indeterminate() {
        let order = test_order("shared-rest-test");
        for error in [
            BybitPrivateRestError::Transport("timeout".into()),
            BybitPrivateRestError::InvalidJson("eof".into()),
        ] {
            assert!(matches!(
                error.into_submit(&order),
                OrderExecutionError::Indeterminate { ref client_order_id, .. }
                    if client_order_id == "shared-rest-test"
            ));
        }
    }
}

pub(crate) fn required_decimal(
    row: &Value,
    field: &'static str,
) -> Result<rust_decimal::Decimal, DataParseError> {
    let value = row
        .get(field)
        .ok_or_else(|| DataParseError::missing(field))?;
    value
        .as_str()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| DataParseError::unparseable(field))
}

pub(crate) fn order_quantity(
    row: &Value,
    field: &'static str,
) -> Result<rust_decimal::Decimal, OrderExecutionError> {
    let quantity = required_decimal(row, field).map_err(OrderExecutionError::DataParse)?;
    if quantity.is_sign_negative() {
        return Err(OrderExecutionError::DataParse(DataParseError::implausible(
            field,
        )));
    }
    Ok(quantity)
}

#[cfg(test)]
mod required_field_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn order_quantity_distinguishes_missing_malformed_and_explicit_zero() {
        assert!(matches!(
            order_quantity(&json!({}), "cumExecQty"),
            Err(OrderExecutionError::DataParse(error))
                if error == DataParseError::missing("cumExecQty")
        ));
        assert!(matches!(
            order_quantity(&json!({"cumExecQty": "unknown"}), "cumExecQty"),
            Err(OrderExecutionError::DataParse(error))
                if error == DataParseError::unparseable("cumExecQty")
        ));
        assert!(
            order_quantity(&json!({"cumExecQty": "0"}), "cumExecQty")
                .unwrap()
                .is_zero()
        );
    }
}
