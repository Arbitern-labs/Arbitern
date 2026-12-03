//! 提供 Bitget 私有 REST 的凭据、签名、认证头、超时传输和统一响应信封。
//! 账户、诊断、历史与执行模块传入 Classic/Unified 原生 path、query 和 body，再解析各自产品字段。
//! 本模块不决定账户模式、产品路由、订单语义、重试策略或私有 WebSocket 生命周期；只按官方
//! [UTA REST 错误码](https://www.bitget.com/docs/uta/error-code/restapi)把 40017/40034/25100/25200
//! （参数）、40001/40002/40003/40006/40009（认证）和官方明确的余额/保证金拒绝码在成功或确定性
//! HTTP 请求状态中归一为确定错误；其余错误保留原始拒绝状态，避免把限流、超时和服务错误误判。

use crate::shared::broker::{BITGET_CHANNEL_API_CODE, BITGET_CHANNEL_HEADER};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{OrderLocator, SubmitOrder};
use arb_ports::{AccountDataError, OrderExecutionError};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::Value;
use sha2::Sha256;
use std::{fmt, time::Duration};

type HmacSha256 = Hmac<Sha256>;

const BASE_URL: &str = "https://api.bitget.com";

#[derive(Clone)]
pub struct BitgetCredentials {
    api_key: String,
    api_secret: String,
    passphrase: String,
}

impl BitgetCredentials {
    #[must_use]
    pub fn new(
        api_key: impl Into<String>,
        api_secret: impl Into<String>,
        passphrase: impl Into<String>,
    ) -> Self {
        Self {
            api_key: api_key.into(),
            api_secret: api_secret.into(),
            passphrase: passphrase.into(),
        }
    }

    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    pub(crate) fn api_secret(&self) -> &str {
        &self.api_secret
    }

    pub(crate) fn passphrase(&self) -> &str {
        &self.passphrase
    }
}

impl fmt::Debug for BitgetCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BitgetCredentials")
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .field("passphrase", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone)]
pub(crate) struct BitgetPrivateRest {
    client: reqwest::Client,
    credentials: BitgetCredentials,
}

impl BitgetPrivateRest {
    pub(crate) fn new(credentials: BitgetCredentials) -> Result<Self, BitgetPrivateRestError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| BitgetPrivateRestError::Authentication(error.to_string()))?,
            credentials,
        })
    }

    pub(crate) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub(crate) fn credentials(&self) -> &BitgetCredentials {
        &self.credentials
    }

    pub(crate) async fn signed_request(
        &self,
        method: Method,
        path: &str,
        query: &str,
        body: &str,
        extra_headers: &[(&'static str, &'static str)],
    ) -> Result<BitgetPrivateResponse, BitgetPrivateRestError> {
        let timestamp = unix_millis()?;
        let request_path = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        };
        let signature = sign_payload(
            self.credentials.api_secret(),
            &format!("{timestamp}{}{request_path}{body}", method.as_str()),
        )?;
        let response = self
            .request_builder(
                method,
                &request_path,
                body,
                timestamp,
                &signature,
                extra_headers,
            )
            .send()
            .await
            .map_err(|error| BitgetPrivateRestError::Transport(error.to_string()))?;
        BitgetPrivateResponse::from_response(response).await
    }

    fn request_builder(
        &self,
        method: Method,
        request_path: &str,
        body: &str,
        timestamp: u64,
        signature: &str,
        extra_headers: &[(&'static str, &'static str)],
    ) -> reqwest::RequestBuilder {
        let mut request = self
            .client
            .request(method, format!("{BASE_URL}{request_path}"))
            .header("ACCESS-KEY", self.credentials.api_key())
            .header("ACCESS-SIGN", signature)
            .header("ACCESS-PASSPHRASE", self.credentials.passphrase())
            .header("ACCESS-TIMESTAMP", timestamp.to_string())
            .header(BITGET_CHANNEL_HEADER, BITGET_CHANNEL_API_CODE);
        if !body.is_empty() {
            request = request
                .header("Content-Type", "application/json")
                .body(body.to_owned());
        }
        for (name, value) in extra_headers {
            request = request.header(*name, *value);
        }
        request
    }
}

pub(crate) struct BitgetPrivateResponse {
    status: u16,
    value: Value,
}

impl BitgetPrivateResponse {
    pub(crate) async fn from_response(
        response: reqwest::Response,
    ) -> Result<Self, BitgetPrivateRestError> {
        let status = response.status().as_u16();
        let text = response
            .text()
            .await
            .map_err(|error| BitgetPrivateRestError::Transport(error.to_string()))?;
        let value = serde_json::from_str(&text)
            .map_err(|error| BitgetPrivateRestError::InvalidJson(error.to_string()))?;
        Ok(Self { status, value })
    }

    pub(crate) fn into_value(
        self,
        default_rejection: &'static str,
    ) -> Result<Value, BitgetPrivateRestError> {
        let code = response_code(&self.value).map_err(BitgetPrivateRestError::DataParse)?;
        if (200..300).contains(&self.status) && code == "00000" {
            return Ok(self.value);
        }
        Err(BitgetPrivateRestError::Rejected {
            status: self.status,
            code: code.into(),
            message: self
                .value
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or(default_rejection)
                .into(),
        })
    }
}

pub(crate) fn response_code(row: &Value) -> Result<&str, DataParseError> {
    row.get("code")
        .ok_or_else(|| DataParseError::missing("code"))?
        .as_str()
        .filter(|code| !code.is_empty())
        .ok_or_else(|| DataParseError::unparseable("code"))
}

pub(crate) fn optional_decimal(
    row: &Value,
    fields: &[&'static str],
) -> Result<Option<Decimal>, DataParseError> {
    for &field in fields {
        if let Some(value) = row.get(field) {
            return value
                .as_str()
                .and_then(|text| text.parse().ok())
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

pub(crate) fn order_quantity(
    row: &Value,
    fields: &[&'static str],
) -> Result<Decimal, DataParseError> {
    let quantity = required_decimal(row, fields)?;
    if quantity < Decimal::ZERO {
        return Err(DataParseError::implausible(fields[0]));
    }
    Ok(quantity)
}

#[derive(Debug)]
pub(crate) enum BitgetPrivateRestError {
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

impl BitgetPrivateRestError {
    pub(crate) fn into_account(self) -> AccountDataError {
        match self {
            Self::DataParse(error) => error.into(),
            Self::Authentication(detail) => AccountDataError::Authentication(detail),
            Self::Transport(detail) => AccountDataError::Transport(detail),
            Self::InvalidJson(detail) => {
                AccountDataError::Transport(format!("invalid Bitget JSON: {detail}"))
            }
            Self::Rejected {
                status,
                code,
                message,
            } => account_rejection(status, code, message),
        }
    }

    pub(crate) fn into_order(self) -> OrderExecutionError {
        match self {
            Self::DataParse(error) => OrderExecutionError::DataParse(error),
            Self::Authentication(detail) => OrderExecutionError::Authentication(detail),
            Self::Transport(detail) => OrderExecutionError::Transport(detail),
            Self::InvalidJson(detail) => {
                OrderExecutionError::Protocol(format!("invalid Bitget JSON: {detail}"))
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
        "40754" | "40755" | "40798" | "40800" | "40826" => Some(RejectionClass::InsufficientFunds),
        "40017" | "40034" | "25100" | "25200" => Some(RejectionClass::Request),
        "40001" | "40002" | "40003" | "40006" | "40009" => Some(RejectionClass::Authentication),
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

fn order_rejection(status: u16, code: String, message: String) -> OrderExecutionError {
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
    format!("Bitget HTTP {status}, code {code}: {message}")
}

fn sign_payload(secret: &str, payload: &str) -> Result<String, BitgetPrivateRestError> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| BitgetPrivateRestError::Authentication("invalid HMAC secret".into()))?;
    mac.update(payload.as_bytes());
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}

fn unix_millis() -> Result<u64, BitgetPrivateRestError> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| {
            BitgetPrivateRestError::Authentication("system clock before Unix epoch".into())
        })?
        .as_millis();
    u64::try_from(millis)
        .map_err(|_| BitgetPrivateRestError::Authentication("system clock is out of range".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_adapter_testkit::{assert_header_present, assert_header_value, install_tls_provider};
    use arb_domain::{MarketType, Venue};

    fn test_order(client_order_id: &str) -> SubmitOrder {
        let mut order = arb_adapter_testkit::submit_order_with_client_order_id(
            Venue::Bitget,
            MarketType::Spot,
            client_order_id,
        );
        order.limit_price = Decimal::ONE;
        order
    }

    fn test_locator(order: &SubmitOrder) -> OrderLocator {
        OrderLocator {
            venue: Venue::Bitget,
            market_type: MarketType::Spot,
            instrument: order.instrument.clone(),
            venue_order_id: None,
            client_order_id: order.client_order_id.clone(),
        }
    }

    #[test]
    fn invalid_placement_envelope_preserves_the_original_locator() {
        let order = test_order("malformed-ack");
        for (value, expected) in [
            (serde_json::json!({}), DataParseError::missing("code")),
            (
                serde_json::json!({"code": 0}),
                DataParseError::unparseable("code"),
            ),
        ] {
            let error = BitgetPrivateResponse { status: 200, value }
                .into_value("rejected")
                .unwrap_err();
            assert!(matches!(error, BitgetPrivateRestError::DataParse(error) if error == expected));
            assert!(matches!(error.into_submit(&order),
                OrderExecutionError::Indeterminate { client_order_id, .. } if client_order_id == order.client_order_id.as_str()));
        }
    }

    #[test]
    fn signs_bitget_payload_as_base64() {
        assert_eq!(
            sign_payload("secret", "1POST/api/v2/mix/order/place-order{}").unwrap(),
            "Dxy03Dh28nbhf0mE7N+68jOHjkjzTMR7Lx9kb75GdKQ="
        );
    }

    #[test]
    fn private_requests_include_the_channel_header() {
        install_tls_provider();
        let rest = BitgetPrivateRest::new(BitgetCredentials::new("key", "secret", "pass")).unwrap();
        let request = rest
            .request_builder(Method::GET, "/api/v2/account", "", 1, "signature", &[])
            .build()
            .unwrap();
        assert_header_present(request.headers(), BITGET_CHANNEL_HEADER);
        assert_header_value(request.headers(), BITGET_CHANNEL_HEADER, "n7lmw");
    }

    #[test]
    fn classifies_success_and_rejection_envelopes() {
        let accepted = BitgetPrivateResponse {
            status: 200,
            value: serde_json::json!({"code":"00000","data":{"orderId":"42"}}),
        };
        assert_eq!(
            accepted
                .into_value("unknown Bitget rejection")
                .unwrap()
                .pointer("/data/orderId")
                .and_then(Value::as_str),
            Some("42")
        );

        let rejected = BitgetPrivateResponse {
            status: 400,
            value: serde_json::json!({"code":"40001","msg":"bad request"}),
        };
        assert!(matches!(
            rejected.into_value("unknown Bitget rejection"),
            Err(BitgetPrivateRestError::Rejected { status: 400, code, message })
                if code == "40001" && message == "bad request"
        ));
    }

    #[test]
    fn maps_documented_terminal_codes_without_reclassifying_transient_or_unknown_codes() {
        for (status, code, expected) in [
            (200, "40017", "request"),
            (200, "40034", "request"),
            (200, "25100", "request"),
            (200, "25200", "request"),
            (200, "40001", "authentication"),
            (200, "40002", "authentication"),
            (200, "40003", "authentication"),
            (200, "40006", "authentication"),
            (200, "40009", "authentication"),
            (400, "40017", "request"),
            (401, "40006", "authentication"),
        ] {
            let error = BitgetPrivateRestError::Rejected {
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
                _ => panic!("unexpected Bitget error class for {code}"),
            }
        }

        for (status, code) in [
            (200, "25000"),
            (200, "25001"),
            (200, "25002"),
            (200, "25003"),
            (200, "25004"),
            (200, "40008"),
            (200, "unknown"),
            (500, "40017"),
        ] {
            let error = BitgetPrivateRestError::Rejected {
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

        let order = test_order("bitget-shared-test");
        let locator = test_locator(&order);
        for code in ["40754", "40755", "40798", "40800", "40826"] {
            assert!(matches!(
                BitgetPrivateRestError::Rejected {
                    status: 200,
                    code: code.into(),
                    message: "insufficient balance".into(),
                }
                .into_submit(&order),
                OrderExecutionError::InsufficientFunds { code: ref actual, message: ref detail }
                    if actual == code && detail == "insufficient balance"
            ));
        }
        assert!(matches!(
            BitgetPrivateRestError::Rejected {
                status: 200,
                code: "40017".into(),
                message: "bad parameter".into(),
            }
            .into_submit(&order),
            OrderExecutionError::InvalidOrder(message) if message.contains("40017")
        ));
        assert!(matches!(
            BitgetPrivateRestError::Rejected {
                status: 200,
                code: "40006".into(),
                message: "bad key".into(),
            }
            .into_order(),
            OrderExecutionError::Authentication(message) if message.contains("40006")
        ));
        assert!(matches!(
            BitgetPrivateRestError::Rejected {
                status: 200,
                code: "40034".into(),
                message: "bad parameter".into(),
            }
            .into_recovery(&locator),
            OrderExecutionError::InvalidOrder(message) if message.contains("40034")
        ));
    }

    #[test]
    fn submit_and_recovery_transport_remain_indeterminate() {
        let order = test_order("shared-private-test");
        let locator = test_locator(&order);

        assert!(matches!(
            BitgetPrivateRestError::Transport("lost response".into()).into_submit(&order),
            OrderExecutionError::Indeterminate { .. }
        ));
        assert!(matches!(
            BitgetPrivateRestError::InvalidJson("truncated".into()).into_recovery(&locator),
            OrderExecutionError::Indeterminate { .. }
        ));
    }
}
