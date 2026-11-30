//! Aster 跨功能私有 REST 的无状态认证、请求、时间和订单历史工具。
//!
//! 本模块接收 EVM 私钥和请求参数，生成 nonce、EIP-712 签名并执行 Futures/Spot 请求，同时提供
//! 历史窗口与时间换算辅助；不持有市场订阅或账户运行时状态，也不组装统一业务快照。
//! 参考：https://asterdex.github.io/aster-api-website/futures-v3/error-codes/
//! Aster Futures 官方错误页将 -2018 定义为余额不足、-2019 定义为保证金不足；仅订单错误
//! 转换在确定性客户端响应中将它们归一为资金拒单，超时、服务错误和未知码保持原语义。

use arb_ports::{AccountDataError, OrderExecutionError};
use k256::ecdsa::SigningKey;
use reqwest::Method;
use serde_json::Value;
use sha3::{Digest, Keccak256};
use std::{
    fmt,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use url::form_urlencoded;

pub(crate) const FUTURES_BASE: &str = "https://fapi.asterdex.com";
pub(crate) const SPOT_BASE: &str = "https://sapi.asterdex.com";
static LAST_NONCE: AtomicU64 = AtomicU64::new(0);

/// `arbitern` Aster `apiPrivateKey` 的 Rust 表示；不保存派生签名以外的可变状态。
#[derive(Clone)]
pub struct AsterCredentials {
    private_key: String,
    address: String,
}

impl AsterCredentials {
    /// 解析 32 字节 secp256k1 私钥并派生 `arbitern` 用作账户 ID 的 Ethereum 地址。
    ///
    /// # Errors
    ///
    /// 私钥不是有效的 32 字节 secp256k1 标量时返回认证错误。
    pub fn new(private_key: impl Into<String>) -> Result<Self, AccountDataError> {
        let private_key = private_key.into();
        let signing_key = signing_key(&private_key)?;
        let point = signing_key.verifying_key().to_encoded_point(false);
        let digest = Keccak256::digest(&point.as_bytes()[1..]);
        Ok(Self {
            private_key,
            address: format!("0x{}", hex::encode(&digest[12..])),
        })
    }

    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    pub(crate) fn signed_query(&self, params: &[(&str, &str)]) -> Result<String, AccountDataError> {
        let mut query = form_urlencoded::Serializer::new(String::new());
        for (key, value) in params {
            query.append_pair(key, value);
        }
        query.append_pair("signer", &self.address);
        query.append_pair("nonce", &next_nonce()?.to_string());
        let unsigned = query.finish();
        let signature = sign_typed_message(&self.private_key, &unsigned)?;
        let mut signed = form_urlencoded::Serializer::new(unsigned);
        signed.append_pair("signature", &signature);
        Ok(signed.finish())
    }
}

impl fmt::Debug for AsterCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsterCredentials")
            .field("private_key", &"[REDACTED]")
            .field("address", &self.address)
            .finish()
    }
}

pub(crate) fn client() -> Result<reqwest::Client, AccountDataError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| AccountDataError::Authentication(error.to_string()))
}

pub(crate) async fn signed_request(
    client: &reqwest::Client,
    credentials: &AsterCredentials,
    method: Method,
    base: &str,
    path: &str,
    params: &[(&str, &str)],
) -> Result<Value, AccountDataError> {
    let query = credentials.signed_query(params)?;
    let response = client
        .request(method, format!("{base}{path}?{query}"))
        .send()
        .await
        .map_err(|error| AccountDataError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .map_err(|error| AccountDataError::Transport(error.to_string()))?;
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        AccountDataError::Transport(format!("invalid Aster JSON response: {error}"))
    })?;
    if !(200..300).contains(&status) || value.get("code").is_some() {
        return Err(AccountDataError::Rejected {
            status,
            code: value
                .get("code")
                .map_or_else(|| "aster_error".into(), value_string),
            message: value
                .get("msg")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Aster account rejection")
                .into(),
        });
    }
    Ok(value)
}

pub(crate) fn history_window(
    query: &arb_domain::ExecutionHistoryQuery,
    market_type: arb_domain::MarketType,
) -> Result<(String, u64, u64), AccountDataError> {
    if !query.is_valid()
        || query.account.venue != arb_domain::Venue::Aster
        || query.market_type != market_type
        || query.cursor.is_some()
    {
        return Err(AccountDataError::InvalidRequest(
            "invalid Aster execution-history query".into(),
        ));
    }
    let instrument = query
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest("Aster history requires one instrument".into())
        })?
        .to_owned();
    let start_ms = u64::try_from(
        query
            .window
            .start_ns
            .saturating_add(999_999)
            .div_euclid(1_000_000),
    )
    .map_err(|_| AccountDataError::InvalidRequest("history start is out of range".into()))?;
    let end_ms = u64::try_from(query.window.end_ns.saturating_sub(1).div_euclid(1_000_000))
        .map_err(|_| AccountDataError::InvalidRequest("history end is out of range".into()))?;
    Ok((instrument, start_ms, end_ms))
}

pub(crate) struct AsterHistoryRequest<'a> {
    pub(crate) base: &'a str,
    pub(crate) path: &'a str,
    pub(crate) instrument: &'a str,
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) extra: &'a [(&'a str, &'a str)],
}

pub(crate) async fn signed_history_rows(
    client: &reqwest::Client,
    credentials: &AsterCredentials,
    request: AsterHistoryRequest<'_>,
) -> Result<Vec<Value>, AccountDataError> {
    const LIMIT: usize = 1_000;
    const WINDOW_MS: u64 = 604_800_000;
    if request.start_ms > request.end_ms {
        return Ok(Vec::new());
    }
    let mut output = Vec::new();
    let mut outer_start = request.start_ms;
    while outer_start <= request.end_ms {
        let outer_end = outer_start
            .saturating_add(WINDOW_MS - 1)
            .min(request.end_ms);
        let mut pending = vec![(outer_start, outer_end)];
        while let Some((start, end)) = pending.pop() {
            let mut owned = vec![
                ("symbol".to_owned(), request.instrument.to_owned()),
                ("startTime".to_owned(), start.to_string()),
                ("endTime".to_owned(), end.to_string()),
                ("limit".to_owned(), LIMIT.to_string()),
            ];
            owned.extend(
                request
                    .extra
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
            );
            let refs = owned
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect::<Vec<_>>();
            let value = signed_request(
                client,
                credentials,
                Method::GET,
                request.base,
                request.path,
                &refs,
            )
            .await?;
            let rows = value.as_array().ok_or_else(|| {
                AccountDataError::Transport(format!(
                    "Aster history endpoint {} returned a non-array response",
                    request.path
                ))
            })?;
            if rows.len() < LIMIT {
                output.extend(rows.iter().cloned());
            } else if start >= end {
                return Err(AccountDataError::Transport(format!(
                    "Aster history endpoint {} returned a saturated 1000-row page for [{start}, {end}]",
                    request.path
                )));
            } else {
                let middle = start + (end - start) / 2;
                pending.push((middle + 1, end));
                pending.push((start, middle));
            }
        }
        if outer_end == u64::MAX {
            break;
        }
        outer_start = outer_end + 1;
    }
    Ok(output)
}

pub(crate) fn millis_to_nanos(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("Aster timestamp is out of range".into()))
}

pub(crate) fn order_client() -> Result<reqwest::Client, OrderExecutionError> {
    client().map_err(account_to_order_error)
}

pub(crate) async fn signed_order_request(
    client: &reqwest::Client,
    credentials: &AsterCredentials,
    method: Method,
    base: &str,
    path: &str,
    params: &[(&str, &str)],
) -> Result<Value, OrderExecutionError> {
    signed_request(client, credentials, method, base, path, params)
        .await
        .map_err(account_to_order_error)
}

pub(crate) fn account_to_order_error(error: AccountDataError) -> OrderExecutionError {
    match error {
        AccountDataError::InvalidRequest(message) => OrderExecutionError::InvalidOrder(message),
        AccountDataError::Authentication(message) => OrderExecutionError::Authentication(message),
        AccountDataError::Rejected {
            status,
            code,
            message,
        } => order_rejection(status, code, message),
        AccountDataError::Transport(message) => OrderExecutionError::Transport(message),
        AccountDataError::FactConsumerUnavailable => {
            OrderExecutionError::Protocol("Aster account fact consumer is unavailable".into())
        }
        AccountDataError::UnexpectedStreamEnd => {
            OrderExecutionError::Protocol("Aster account stream ended unexpectedly".into())
        }
    }
}

fn order_rejection(status: u16, code: String, message: String) -> OrderExecutionError {
    if (200..=499).contains(&status)
        && !matches!(status, 408 | 429)
        && matches!(code.as_str(), "-2018" | "-2019")
    {
        return OrderExecutionError::insufficient_funds(code, message);
    }
    OrderExecutionError::Rejected {
        status,
        code,
        message,
    }
}

pub(crate) fn unix_nanos() -> Result<i64, AccountDataError> {
    let value = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AccountDataError::Transport("system clock before Unix epoch".into()))?
        .as_nanos();
    i64::try_from(value)
        .map_err(|_| AccountDataError::Transport("system clock is out of range".into()))
}

fn next_nonce() -> Result<u64, AccountDataError> {
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AccountDataError::Authentication("system clock before Unix epoch".into()))?
        .as_micros();
    let micros = u64::try_from(micros)
        .map_err(|_| AccountDataError::Authentication("system clock is out of range".into()))?;
    let mut previous = LAST_NONCE.load(Ordering::Relaxed);
    loop {
        let next = micros.max(previous.saturating_add(1));
        match LAST_NONCE.compare_exchange_weak(previous, next, Ordering::SeqCst, Ordering::Relaxed)
        {
            Ok(_) => return Ok(next),
            Err(current) => previous = current,
        }
    }
}

fn sign_typed_message(private_key: &str, message: &str) -> Result<String, AccountDataError> {
    let key = signing_key(private_key)?;
    let digest = aster_eip712_digest(message);
    let (signature, recovery_id) = key
        .sign_prehash_recoverable(&digest)
        .map_err(|_| AccountDataError::Authentication("Aster EIP-712 signing failed".into()))?;
    let mut bytes = signature.to_bytes().to_vec();
    bytes.push(recovery_id.to_byte() + 27);
    Ok(format!("0x{}", hex::encode(bytes)))
}

fn aster_eip712_digest(message: &str) -> [u8; 32] {
    let domain_type = keccak(
        b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
    );
    let name = keccak(b"AsterSignTransaction");
    let version = keccak(b"1");
    let mut chain_id = [0_u8; 32];
    chain_id[24..].copy_from_slice(&1666_u64.to_be_bytes());
    let zero_address = [0_u8; 32];
    let domain = keccak_concat(&[&domain_type, &name, &version, &chain_id, &zero_address]);
    let message_type = keccak(b"Message(string msg)");
    let message_hash = keccak(message.as_bytes());
    let payload = keccak_concat(&[&message_type, &message_hash]);
    keccak_concat(&[b"\x19\x01", &domain, &payload])
}

fn signing_key(value: &str) -> Result<SigningKey, AccountDataError> {
    let value = value.strip_prefix("0x").unwrap_or(value);
    let bytes = hex::decode(value)
        .map_err(|_| AccountDataError::Authentication("Aster private key is not hex".into()))?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
        AccountDataError::Authentication("Aster private key must contain 32 bytes".into())
    })?;
    SigningKey::from_bytes((&bytes).into())
        .map_err(|_| AccountDataError::Authentication("invalid Aster secp256k1 key".into()))
}

fn keccak(value: &[u8]) -> [u8; 32] {
    Keccak256::digest(value).into()
}

fn keccak_concat(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

fn value_string(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_the_ethereum_address_for_private_key_one() {
        let credentials = AsterCredentials::new(format!("0x{:064x}", 1)).unwrap();
        assert_eq!(
            credentials.address(),
            "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        );
    }

    #[test]
    fn typed_signature_is_sixty_five_bytes_and_uses_ethereum_v() {
        let signature = sign_typed_message(&format!("0x{:064x}", 1), "signer=0x1&nonce=1").unwrap();
        let bytes = hex::decode(signature.trim_start_matches("0x")).unwrap();
        assert_eq!(bytes.len(), 65);
        assert!(matches!(bytes[64], 27 | 28));
    }

    #[test]
    fn classifies_documented_balance_and_margin_errors_only_for_definitive_responses() {
        for code in ["-2018", "-2019"] {
            assert!(matches!(
                account_to_order_error(AccountDataError::Rejected {
                    status: 400,
                    code: code.into(),
                    message: "insufficient".into(),
                }),
                OrderExecutionError::InsufficientFunds { code: actual, .. }
                    if actual == code
            ));
        }
        assert!(matches!(
            account_to_order_error(AccountDataError::Rejected {
                status: 503,
                code: "-2019".into(),
                message: "server response".into(),
            }),
            OrderExecutionError::Rejected { code, .. } if code == "-2019"
        ));
        assert!(matches!(
            account_to_order_error(AccountDataError::Rejected {
                status: 400,
                code: "-2010".into(),
                message: "new order rejected".into(),
            }),
            OrderExecutionError::Rejected { code, .. } if code == "-2010"
        ));
    }
}
