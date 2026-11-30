//! 提供 Bybit 执行历史分页和时间戳转换所需的共享签名 REST 辅助能力。
//! 产品订单适配器传入已校验查询，获得归一化分页行或精确时间值。
//! 实时订单提交、恢复状态转换和账户 WebSocket 事件不属于本模块。
use crate::shared::private::{BybitPrivateRest, BybitPrivateRestError};
use arb_domain::{ExecutionHistoryQuery, LiquidityRole, MarketType, Venue};
use arb_ports::AccountDataError;
use serde_json::Value;

const WINDOW_MS: u64 = 604_800_000;

pub(crate) fn validate_history(
    request: &ExecutionHistoryQuery,
    accepts: impl FnOnce(MarketType) -> bool,
) -> Result<(String, u64, u64), AccountDataError> {
    if !request.is_valid()
        || request.account.venue != Venue::Bybit
        || !accepts(request.market_type)
        || request.cursor.is_some()
    {
        return Err(AccountDataError::InvalidRequest(
            "invalid Bybit execution-history query".into(),
        ));
    }
    let instrument = request
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest("Bybit history requires one instrument".into())
        })?
        .to_owned();
    let start = u64::try_from(
        request
            .window
            .start_ns
            .saturating_add(999_999)
            .div_euclid(1_000_000),
    )
    .map_err(|_| AccountDataError::InvalidRequest("history start is out of range".into()))?;
    let end = u64::try_from(
        request
            .window
            .end_ns
            .saturating_sub(1)
            .div_euclid(1_000_000),
    )
    .map_err(|_| AccountDataError::InvalidRequest("history end is out of range".into()))?;
    Ok((instrument, start, end))
}

pub(crate) fn windows(start: u64, end: u64) -> Vec<(u64, u64)> {
    if start > end {
        return Vec::new();
    }
    let mut output = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        let window_end = cursor.saturating_add(WINDOW_MS - 1).min(end);
        output.push((cursor, window_end));
        if window_end == u64::MAX {
            break;
        }
        cursor = window_end + 1;
    }
    output
}

pub(crate) fn liquidity_role(row: &Value) -> LiquidityRole {
    match row.get("isMaker").and_then(Value::as_bool) {
        Some(true) => LiquidityRole::Maker,
        Some(false) => LiquidityRole::Taker,
        None => LiquidityRole::Unknown,
    }
}

pub(crate) async fn cursor_rows(
    rest: &BybitPrivateRest,
    path: &str,
    base_fields: &[(&str, String)],
    limit: u16,
) -> Result<Vec<Value>, AccountDataError> {
    let mut output = Vec::new();
    let mut cursor = None::<String>;
    loop {
        let mut fields = base_fields.to_vec();
        fields.push(("limit", limit.to_string()));
        if let Some(value) = &cursor {
            fields.push(("cursor", value.clone()));
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter().map(|(key, value)| (*key, value.as_str())))
            .finish();
        let value = rest
            .signed_get(path, &query)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit history rejection"))
            .map_err(BybitPrivateRestError::into_account)?;
        let rows = value
            .pointer("/result/list")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AccountDataError::Transport(format!("Bybit history {path} omitted result.list"))
            })?;
        output.extend(rows.iter().cloned());
        let next = value
            .pointer("/result/nextPageCursor")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        if rows.is_empty() || next.is_none() || next == cursor {
            return Ok(output);
        }
        cursor = next;
    }
}

pub(crate) fn millis_to_nanos(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("Bybit timestamp is out of range".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn history_liquidity_matches_private_execution_semantics() {
        assert_eq!(
            liquidity_role(&json!({"isMaker": true})),
            LiquidityRole::Maker
        );
        assert_eq!(
            liquidity_role(&json!({"isMaker": false})),
            LiquidityRole::Taker
        );
        assert_eq!(liquidity_role(&json!({})), LiquidityRole::Unknown);
    }
}
