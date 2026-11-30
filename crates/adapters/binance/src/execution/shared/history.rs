//! Binance 执行功能共用的历史请求分页与时间窗口工具。
//!
//! 本模块校验统一历史查询、切分 Binance 时间窗口并执行签名 GET，返回原始 JSON 行供产品订单
//! 模块映射；它不决定市场特有字段语义，也不负责实时账户事件或订单状态生命周期。

use crate::shared::private::{BinanceCredentials, header, sign, unix_millis};
use arb_domain::{ExecutionHistoryQuery, Venue};
use arb_ports::AccountDataError;
use reqwest::Method;
use serde_json::Value;
use url::form_urlencoded;

const ARBITERN_HISTORY_LIMIT: usize = 1_000;

pub(crate) fn validate_query(
    query: &ExecutionHistoryQuery,
    accepts_market: impl FnOnce(arb_domain::MarketType) -> bool,
) -> Result<(String, u64, u64), AccountDataError> {
    if !query.is_valid() {
        return Err(AccountDataError::InvalidRequest(
            "invalid Binance execution-history query".into(),
        ));
    }
    if query.account.venue != Venue::Binance || !accepts_market(query.market_type) {
        return Err(AccountDataError::InvalidRequest(
            "Binance execution-history query targets another account product".into(),
        ));
    }
    if query.cursor.is_some() {
        return Err(AccountDataError::InvalidRequest(
            "Binance execution history exhausts its time window internally and has no cursor"
                .into(),
        ));
    }
    let instrument = query
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest(
                "Binance execution history requires one instrument".into(),
            )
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

pub(crate) struct TimeSlicedHistoryRequest<'a> {
    pub(crate) base: &'a str,
    pub(crate) path: &'a str,
    pub(crate) recv_window_ms: u64,
    pub(crate) instrument: &'a str,
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) outer_window_ms: u64,
    pub(crate) extra: &'a [(&'a str, &'a str)],
}

pub(crate) async fn fetch_time_sliced_rows(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    request: TimeSlicedHistoryRequest<'_>,
) -> Result<Vec<Value>, AccountDataError> {
    if request.start_ms > request.end_ms {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    let mut outer_start = request.start_ms;
    while outer_start <= request.end_ms {
        let outer_end = outer_start
            .saturating_add(request.outer_window_ms.saturating_sub(1))
            .min(request.end_ms);
        let mut pending = vec![(outer_start, outer_end)];
        while let Some((start, end)) = pending.pop() {
            let mut parameters = vec![
                ("symbol", request.instrument.to_owned()),
                ("startTime", start.to_string()),
                ("endTime", end.to_string()),
                ("limit", ARBITERN_HISTORY_LIMIT.to_string()),
            ];
            parameters.extend(
                request
                    .extra
                    .iter()
                    .map(|(key, value)| (*key, (*value).to_owned())),
            );
            let value = signed_query_get(
                client,
                credentials,
                request.base,
                request.path,
                request.recv_window_ms,
                &parameters,
            )
            .await?;
            let page = value.as_array().ok_or_else(|| {
                AccountDataError::Transport(format!(
                    "Binance history endpoint {} returned a non-array response",
                    request.path
                ))
            })?;
            if page.len() < ARBITERN_HISTORY_LIMIT {
                rows.extend(page.iter().cloned());
            } else if start >= end {
                return Err(AccountDataError::Transport(format!(
                    "Binance history endpoint {} returned a saturated 1000-row page for [{start}, {end}]",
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
    Ok(rows)
}

async fn signed_query_get(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    base: &str,
    path: &str,
    recv_window_ms: u64,
    parameters: &[(&str, String)],
) -> Result<Value, AccountDataError> {
    let timestamp = unix_millis().map_err(AccountDataError::Authentication)?;
    let payload = encode_parameters(parameters, recv_window_ms, timestamp);
    let signature =
        sign(credentials.api_secret(), &payload).map_err(AccountDataError::Authentication)?;
    let response = client
        .request(
            Method::GET,
            format!("{base}{path}?{payload}&signature={signature}"),
        )
        .header(
            "X-MBX-APIKEY",
            header(credentials.api_key()).map_err(AccountDataError::Authentication)?,
        )
        .send()
        .await
        .map_err(|error| AccountDataError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| AccountDataError::Transport(format!("invalid Binance JSON: {error}")))?;
    if !(200..300).contains(&status) || value.get("code").is_some() {
        return Err(AccountDataError::Rejected {
            status,
            code: value.get("code").map_or_else(String::new, value_text),
            message: value
                .get("msg")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Binance history rejection")
                .into(),
        });
    }
    Ok(value)
}

fn encode_parameters(parameters: &[(&str, String)], recv_window_ms: u64, timestamp: u64) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in parameters {
        serializer.append_pair(key, value);
    }
    serializer.append_pair("recvWindow", &recv_window_ms.to_string());
    serializer.append_pair("timestamp", &timestamp.to_string());
    serializer.finish()
}

pub(crate) fn value_text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), ToOwned::to_owned)
}

pub(crate) fn millis_to_nanos(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("Binance timestamp is out of range".into()))
}
