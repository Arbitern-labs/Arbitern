//! 提供 OKX 执行功能共用的历史查询校验、分页与成交/资金费率归一化辅助逻辑。
//! 输入是产品包装层的时间窗口查询，输出统一历史事实；实时事件消费、持久化与 Episode 归属不在本模块。

use super::order::OkxPrivateOrderClient;
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LiquidityRole,
    MarketType, TradeFill, Venue,
};
use arb_ports::{AccountDataError, OrderExecutionError};
use rust_decimal::Decimal;
use serde_json::Value;

const PAGE_SIZE: usize = 100;
const FILL_END_HEADROOM_MS: u64 = 60_000;
const RECENT_BILLS_WINDOW_MS: u64 = 6 * 24 * 60 * 60 * 1_000;

pub(crate) fn validate_history(
    request: &ExecutionHistoryQuery,
    accepts: impl FnOnce(MarketType) -> bool,
) -> Result<(String, u64, u64), AccountDataError> {
    if !request.is_valid()
        || request.account.venue != Venue::Okx
        || !accepts(request.market_type)
        || request.cursor.is_some()
    {
        return Err(AccountDataError::InvalidRequest(
            "invalid OKX execution-history query".into(),
        ));
    }
    let instrument = request
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest("OKX history requires one instrument".into())
        })?
        .to_owned();
    let start_ms = inclusive_start_ms(request.window.start_ns)?;
    let end_ms = inclusive_end_ms(request.window.end_ns)?;
    Ok((instrument, start_ms, end_ms))
}

pub(crate) struct FillHistorySpec<'a> {
    pub(crate) instrument_type: &'a str,
    pub(crate) instrument: &'a str,
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) multiplier: Decimal,
    pub(crate) source: &'a str,
}

pub(crate) async fn fills(
    client: &OkxPrivateOrderClient,
    request: &ExecutionHistoryQuery,
    spec: FillHistorySpec<'_>,
) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
    let mut items = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let request_end = spec.end_ms.saturating_add(FILL_END_HEADROOM_MS);
        let mut fields = vec![
            ("instType", spec.instrument_type.to_owned()),
            ("instId", spec.instrument.to_owned()),
            ("begin", spec.start_ms.to_string()),
            ("end", request_end.to_string()),
            ("limit", PAGE_SIZE.to_string()),
        ];
        if let Some(cursor) = after.as_ref() {
            fields.push(("after", cursor.clone()));
        }
        let value = signed_get(client, "/api/v5/trade/fills-history", &fields).await?;
        let rows = data_rows(&value, "OKX fills history")?;
        for row in rows {
            if text(row, "instId")? != spec.instrument {
                continue;
            }
            let timestamp_ns = millis_to_nanos(u64_value(row, "fillTime")?)?;
            if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                continue;
            }
            let quantity = decimal(row, "fillSz")?
                .checked_mul(spec.multiplier)
                .ok_or_else(|| {
                    AccountDataError::Transport("OKX fill quantity conversion overflow".into())
                })?;
            items.push(TradeFill {
                account: request.account.clone(),
                market_type: request.market_type,
                instrument: spec.instrument.into(),
                fill_id: text(row, "tradeId")?.into(),
                venue_order_id: text(row, "ordId")?.into(),
                client_order_id: row
                    .get("clOrdId")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned),
                signed_quantity: if text(row, "side")? == "sell" {
                    -quantity
                } else {
                    quantity
                },
                price: decimal(row, "fillPx")?,
                fee_asset: Some(text(row, "feeCcy")?.into()),
                fee: Some(decimal(row, "fee")?),
                liquidity: LiquidityRole::Unknown,
                cause: cause_from_subtype(row.get("subType").and_then(Value::as_str)),
                timestamp_ns,
                source: spec.source.into(),
            });
        }
        let next = rows
            .last()
            .map(|row| text(row, "billId").map(str::to_owned))
            .transpose()?;
        if rows.len() < PAGE_SIZE || next.is_none() || next == after {
            break;
        }
        after = next;
    }
    items.sort_by_key(|item| item.timestamp_ns);
    Ok(ExecutionHistoryPage {
        items,
        next_cursor: None,
    })
}

pub(crate) async fn fundings(
    client: &OkxPrivateOrderClient,
    request: &ExecutionHistoryQuery,
    instrument: &str,
    start_ms: u64,
    end_ms: u64,
) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
    let now_ms = current_time_ms();
    let path = if now_ms.saturating_sub(start_ms) <= RECENT_BILLS_WINDOW_MS {
        "/api/v5/account/bills"
    } else {
        "/api/v5/account/bills-archive"
    };
    let mut items = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut fields = vec![
            ("instType", "SWAP".to_owned()),
            ("type", "8".to_owned()),
            ("begin", start_ms.to_string()),
            ("end", end_ms.to_string()),
            ("limit", PAGE_SIZE.to_string()),
        ];
        if let Some(cursor) = after.as_ref() {
            fields.push(("after", cursor.clone()));
        }
        let value = signed_get(client, path, &fields).await?;
        let rows = data_rows(&value, "OKX funding bills")?;
        for row in rows {
            if text(row, "type")? != "8"
                || !matches!(text(row, "subType")?, "173" | "174")
                || text(row, "instId")? != instrument
            {
                continue;
            }
            let timestamp_ns = millis_to_nanos(u64_value(row, "ts")?)?;
            if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                continue;
            }
            items.push(FundingPayment {
                account: request.account.clone(),
                market_type: request.market_type,
                instrument: instrument.into(),
                payment_id: text(row, "billId")?.into(),
                asset: text(row, "ccy")?.into(),
                amount: decimal(row, "balChg")?,
                timestamp_ns,
                source: "okx_swap_history".into(),
            });
        }
        let next = rows
            .last()
            .map(|row| text(row, "billId").map(str::to_owned))
            .transpose()?;
        if rows.len() < PAGE_SIZE || next.is_none() || next == after {
            break;
        }
        after = next;
    }
    items.sort_by_key(|item| item.timestamp_ns);
    Ok(ExecutionHistoryPage {
        items,
        next_cursor: None,
    })
}

async fn signed_get(
    client: &OkxPrivateOrderClient,
    path: &str,
    fields: &[(impl AsRef<str>, String)],
) -> Result<Value, AccountDataError> {
    let request_path = {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in fields {
            serializer.append_pair(key.as_ref(), value);
        }
        format!("{path}?{}", serializer.finish())
    };
    client
        .prepare_request("GET", &request_path, "")
        .await
        .map_err(map_order_error)
}

fn data_rows<'a>(value: &'a Value, context: &str) -> Result<&'a [Value], AccountDataError> {
    value
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| AccountDataError::Transport(format!("{context} omitted data")))
}

fn text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AccountDataError::Transport(format!("OKX history omitted {field}")))
}

fn decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!("OKX history has invalid decimal field {field}"))
    })
}

fn u64_value(row: &Value, field: &str) -> Result<u64, AccountDataError> {
    text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!("OKX history has invalid integer field {field}"))
    })
}

fn cause_from_subtype(subtype: Option<&str>) -> AccountOrderCause {
    match subtype {
        Some("100" | "101" | "102" | "103" | "104" | "105" | "106" | "107" | "110" | "111") => {
            AccountOrderCause::Liquidation
        }
        Some("125" | "126" | "127" | "128") => AccountOrderCause::AutoDeleveraging,
        _ => AccountOrderCause::Regular,
    }
}

fn inclusive_start_ms(start_ns: i64) -> Result<u64, AccountDataError> {
    u64::try_from(start_ns.saturating_add(999_999).div_euclid(1_000_000))
        .map_err(|_| AccountDataError::InvalidRequest("history start is out of range".into()))
}

fn inclusive_end_ms(end_ns: i64) -> Result<u64, AccountDataError> {
    u64::try_from(end_ns.saturating_sub(1).div_euclid(1_000_000))
        .map_err(|_| AccountDataError::InvalidRequest("history end is out of range".into()))
}

fn millis_to_nanos(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("OKX timestamp is out of range".into()))
}

fn current_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(u64::MAX)
}

fn map_order_error(error: OrderExecutionError) -> AccountDataError {
    match error {
        OrderExecutionError::Authentication(message) => AccountDataError::Authentication(message),
        OrderExecutionError::Rejected {
            status,
            code,
            message,
            ..
        } => AccountDataError::Rejected {
            status,
            code,
            message,
        },
        other => AccountDataError::Transport(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_arbitern_okx_subtype_groups() {
        assert_eq!(
            cause_from_subtype(Some("100")),
            AccountOrderCause::Liquidation
        );
        assert_eq!(
            cause_from_subtype(Some("128")),
            AccountOrderCause::AutoDeleveraging
        );
        assert_eq!(cause_from_subtype(Some("1")), AccountOrderCause::Regular);
        assert_eq!(cause_from_subtype(None), AccountOrderCause::Regular);
    }
}
