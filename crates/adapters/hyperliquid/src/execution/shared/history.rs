//! 查询并归一化 Hyperliquid 历史成交与资金费率，供 Episode 结算和账本回填使用。
//! 输入是账户绑定的时间窗口查询，输出统一历史事实；实时私有流、持久化与 Episode 归属由其他层负责。

use crate::shared::credentials::HyperliquidCredentials;
use arb_domain::{
    AccountOrderCause, ExecutionHistoryQuery, LiquidityRole, MarketType, TradeFill, Venue,
};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::{Value, json};

pub(crate) const FILL_CAP: usize = 2_000;
pub(crate) const FUNDING_CAP: usize = 500;

pub(crate) fn validate_history(
    request: &ExecutionHistoryQuery,
    accepts: impl FnOnce(MarketType) -> bool,
) -> Result<(String, u64, u64), AccountDataError> {
    if !request.is_valid()
        || request.account.venue != Venue::Hyperliquid
        || !accepts(request.market_type)
        || request.cursor.is_some()
    {
        return Err(AccountDataError::InvalidRequest(
            "invalid Hyperliquid execution-history query".into(),
        ));
    }
    let instrument = request
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest("Hyperliquid history requires one instrument".into())
        })?
        .to_owned();
    let start_ms = u64::try_from(
        request
            .window
            .start_ns
            .saturating_add(999_999)
            .div_euclid(1_000_000),
    )
    .map_err(|_| AccountDataError::InvalidRequest("history start is out of range".into()))?;
    let end_ms = u64::try_from(
        request
            .window
            .end_ns
            .saturating_sub(1)
            .div_euclid(1_000_000),
    )
    .map_err(|_| AccountDataError::InvalidRequest("history end is out of range".into()))?;
    Ok((instrument, start_ms, end_ms))
}

pub(crate) async fn saturated_rows(
    client: &reqwest::Client,
    credentials: &HyperliquidCredentials,
    user: &str,
    history_type: &str,
    start_ms: u64,
    end_ms: u64,
    cap: usize,
) -> Result<Vec<Value>, AccountDataError> {
    if start_ms > end_ms {
        return Ok(Vec::new());
    }
    let mut pending = vec![(start_ms, end_ms)];
    let mut output = Vec::new();
    while let Some((start, end)) = pending.pop() {
        let rows = info_rows(
            client,
            credentials,
            json!({
                "type": history_type,
                "user": user,
                "startTime": start,
                "endTime": end,
            }),
        )
        .await?;
        if rows.len() < cap {
            output.extend(rows);
            continue;
        }
        if start >= end {
            return Err(AccountDataError::Transport(format!(
                "Hyperliquid {history_type} returned a saturated {cap}-row single-millisecond interval [{start}, {end}]"
            )));
        }
        let midpoint = start + (end - start) / 2;
        pending.push((midpoint + 1, end));
        pending.push((start, midpoint));
    }
    Ok(output)
}

pub(crate) fn fill(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
    source: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = decimal(row, "sz")?;
    let timestamp_ns = millis_to_nanos(u64_value(row, "time")?)?;
    let cause = match row.get("liquidation").filter(|value| !value.is_null()) {
        None => AccountOrderCause::Regular,
        Some(value) if value.get("method").and_then(Value::as_str) == Some("backstop") => {
            AccountOrderCause::AutoDeleveraging
        }
        Some(_) => AccountOrderCause::Liquidation,
    };
    Ok(TradeFill {
        account: request.account.clone(),
        market_type: request.market_type,
        instrument: instrument.into(),
        fill_id: id(row, "tid")?,
        venue_order_id: id(row, "oid")?,
        client_order_id: None,
        signed_quantity: if text(row, "side")? == "A" {
            -quantity
        } else {
            quantity
        },
        price: decimal(row, "px")?,
        fee_asset: Some(text(row, "feeToken")?.into()),
        fee: Some(-decimal(row, "fee")?),
        liquidity: LiquidityRole::Unknown,
        cause,
        timestamp_ns,
        source: source.into(),
    })
}

pub(crate) fn text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Hyperliquid history omitted string field {field}"))
    })
}

pub(crate) fn decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!(
            "Hyperliquid history has invalid decimal field {field}"
        ))
    })
}

pub(crate) fn u64_value(row: &Value, field: &str) -> Result<u64, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!(
                "Hyperliquid history has invalid integer field {field}"
            ))
        })
}

pub(crate) fn id(row: &Value, field: &str) -> Result<String, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_u64().map(|value| value.to_string()))
                .or_else(|| value.as_i64().map(|value| value.to_string()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Hyperliquid history has invalid id field {field}"))
        })
}

pub(crate) fn millis_to_nanos(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("Hyperliquid timestamp is out of range".into()))
}

async fn info_rows(
    client: &reqwest::Client,
    credentials: &HyperliquidCredentials,
    payload: Value,
) -> Result<Vec<Value>, AccountDataError> {
    let url = if credentials.is_mainnet() {
        "https://api.hyperliquid.xyz/info"
    } else {
        "https://api.hyperliquid-testnet.xyz/info"
    };
    let response = client
        .post(url)
        .json(&payload)
        .send()
        .await
        .map_err(|error| AccountDataError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        AccountDataError::Transport(format!("invalid Hyperliquid JSON: {error}"))
    })?;
    if !(200..300).contains(&status) || value.is_string() {
        return Err(AccountDataError::Rejected {
            status,
            code: "hyperliquid_info".into(),
            message: value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned),
        });
    }
    value.as_array().cloned().ok_or_else(|| {
        AccountDataError::Transport("Hyperliquid history response is not an array".into())
    })
}
