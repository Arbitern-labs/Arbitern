//! 提供 Kraken Spot 与 Futures 执行历史查询共用的签名 REST 辅助能力。
//! 产品适配器使用其校验后的时间窗口、分页响应、成交/资金费映射和纳秒转换。
//! 实时下单、账户快照和私有 WebSocket 生命周期不属于本模块。
use super::order::{futures_signature, spot_signature, unix_micros};
use crate::shared::credentials::KrakenCredentials;
use arb_domain::{
    AccountOrderCause, ExecutionHistoryQuery, LiquidityRole, MarketType, TradeFill, Venue,
};
use arb_ports::{AccountDataError, OrderExecutionError};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(crate) const PAGE_SIZE: usize = 500;
const FUTURES_HOST: &str = "https://futures.kraken.com";
const SPOT_HOST: &str = "https://api.kraken.com";

pub(crate) fn validate_history(
    request: &ExecutionHistoryQuery,
    accepts: impl FnOnce(MarketType) -> bool,
) -> Result<(String, u64, u64), AccountDataError> {
    if !request.is_valid()
        || request.account.venue != Venue::Kraken
        || !accepts(request.market_type)
        || request.cursor.is_some()
    {
        return Err(AccountDataError::InvalidRequest(
            "invalid Kraken execution-history query".into(),
        ));
    }
    let instrument = request
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest("Kraken history requires one instrument".into())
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

pub(crate) async fn futures_get(
    client: &reqwest::Client,
    credentials: &KrakenCredentials,
    endpoint_path: &str,
    request_path: &str,
    fields: &[(&str, String)],
) -> Result<Value, AccountDataError> {
    let query = encode(fields);
    let nonce = unix_micros().map_err(map_order_error)?;
    let signature = futures_signature(
        credentials.futures_api_secret_base64(),
        endpoint_path,
        nonce,
        &query,
    )
    .map_err(map_order_error)?;
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    let response = client
        .get(format!("{FUTURES_HOST}{request_path}{suffix}"))
        .header("APIKey", credentials.futures_api_key())
        .header("Authent", signature)
        .header("Nonce", nonce.to_string())
        .send()
        .await
        .map_err(|error| AccountDataError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        AccountDataError::Transport(format!("invalid Kraken Futures JSON: {error}"))
    })?;
    if !(200..300).contains(&status)
        || value.get("result").and_then(Value::as_str) != Some("success")
    {
        return Err(AccountDataError::Rejected {
            status,
            code: "kraken_futures".into(),
            message: value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown Kraken Futures history rejection")
                .into(),
        });
    }
    Ok(value)
}

pub(crate) async fn spot_trades_page(
    client: &reqwest::Client,
    credentials: &KrakenCredentials,
    start_seconds: u64,
    end_seconds: u64,
    offset: usize,
) -> Result<Value, AccountDataError> {
    let path = "/0/private/TradesHistory";
    let nonce = unix_micros().map_err(map_order_error)?;
    let body = encode(&[
        ("nonce", nonce.to_string()),
        ("start", start_seconds.to_string()),
        ("end", end_seconds.to_string()),
        ("ofs", offset.to_string()),
    ]);
    let signature = spot_signature(credentials.spot_api_secret_base64(), path, nonce, &body)
        .map_err(map_order_error)?;
    let response = client
        .post(format!("{SPOT_HOST}{path}"))
        .header("API-Key", credentials.spot_api_key())
        .header("API-Sign", signature)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|error| AccountDataError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        AccountDataError::Transport(format!("invalid Kraken Spot JSON: {error}"))
    })?;
    if let Some(error) = crate::shared::response::spot_response_error(status, &value) {
        return Err(error.into());
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| AccountDataError::Transport("Kraken Spot history omitted result".into()))
}

pub(crate) async fn spot_quote_asset(
    client: &reqwest::Client,
    instrument: &str,
) -> Result<String, AccountDataError> {
    let response = client
        .get(format!("{SPOT_HOST}/0/public/AssetPairs"))
        .query(&[("pair", instrument)])
        .send()
        .await
        .map_err(|error| AccountDataError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        AccountDataError::Transport(format!("invalid Kraken AssetPairs JSON: {error}"))
    })?;
    if !(200..300).contains(&status) {
        return Err(AccountDataError::Rejected {
            status,
            code: "kraken_asset_pairs".into(),
            message: "Kraken AssetPairs lookup failed".into(),
        });
    }
    value
        .get("result")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(_, row)| row)
        .find(|row| row.get("altname").and_then(Value::as_str) == Some(instrument))
        .and_then(|row| row.get("wsname").and_then(Value::as_str))
        .and_then(|name| name.split_once('/').map(|(_, quote)| quote.to_owned()))
        .ok_or_else(|| {
            AccountDataError::Transport(format!(
                "Kraken AssetPairs omitted normalized quote for {instrument}"
            ))
        })
}

pub(crate) fn futures_fill(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let order = row.get("order").ok_or_else(|| {
        AccountDataError::Transport("Kraken Futures execution omitted order".into())
    })?;
    let quantity = decimal(row, "quantity")?;
    let execution_type = text(row, "executionType")?;
    Ok(TradeFill {
        account: request.account.clone(),
        market_type: request.market_type,
        instrument: instrument.into(),
        fill_id: id(row, "uid")?,
        venue_order_id: id(order, "uid")?,
        client_order_id: None,
        signed_quantity: if text(order, "direction")? == "Sell" {
            -quantity
        } else {
            quantity
        },
        price: decimal(row, "price")?,
        fee_asset: Some("USD".into()),
        fee: Some(-decimal(
            row.get("orderData").ok_or_else(|| {
                AccountDataError::Transport("Kraken Futures execution omitted orderData".into())
            })?,
            "fee",
        )?),
        liquidity: match execution_type {
            "maker" => LiquidityRole::Maker,
            "taker" | "takerAfterEdit" => LiquidityRole::Taker,
            _ => LiquidityRole::Unknown,
        },
        cause: match execution_type {
            "liquidation" => AccountOrderCause::Liquidation,
            "assignor" | "assignee" | "unwindBankrupt" | "unwindCounterparty" => {
                AccountOrderCause::AutoDeleveraging
            }
            _ => AccountOrderCause::Regular,
        },
        timestamp_ns: millis_to_nanos(u64_value(row, "timestamp")?)?,
        source: "kraken_futures_history".into(),
    })
}

pub(crate) fn decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_i64().map(|value| value.to_string()))
                .or_else(|| value.as_u64().map(|value| value.to_string()))
                .or_else(|| value.as_f64().map(|value| value.to_string()))
        })
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Kraken history has invalid decimal field {field}"))
        })
}

pub(crate) fn text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Kraken history omitted string field {field}"))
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
            AccountDataError::Transport(format!("Kraken history has invalid id field {field}"))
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
            AccountDataError::Transport(format!("Kraken history has invalid integer field {field}"))
        })
}

pub(crate) fn seconds_to_nanos(row: &Value, field: &str) -> Result<i64, AccountDataError> {
    let millis = (decimal(row, field)? * Decimal::from(1_000_u64))
        .round()
        .to_u64()
        .ok_or_else(|| AccountDataError::Transport("Kraken time is out of range".into()))?;
    millis_to_nanos(millis)
}

pub(crate) fn rfc3339_to_nanos(value: &str) -> Result<i64, AccountDataError> {
    let nanos = OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|_| AccountDataError::Transport("invalid Kraken RFC3339 timestamp".into()))?
        .unix_timestamp_nanos();
    i64::try_from(nanos)
        .map_err(|_| AccountDataError::Transport("Kraken timestamp is out of range".into()))
}

pub(crate) fn millis_to_nanos(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("Kraken timestamp is out of range".into()))
}

fn encode(fields: &[(&str, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in fields {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

fn map_order_error(error: OrderExecutionError) -> AccountDataError {
    match error {
        OrderExecutionError::Authentication(message) => AccountDataError::Authentication(message),
        other => AccountDataError::Transport(other.to_string()),
    }
}
