//! 提供 Gate 私有成交/订单历史查询共用的校验、时间窗口、签名请求和响应映射工具。
//! 各产品订单 Adapter 传入统一历史查询与 Gate JSON，得到分页 `TradeFill`/错误及下一窗口信息。
//! 本模块不提交或撤销订单，也不维护当前账户余额、持仓或实时事件流。

use crate::shared::private::{GateCredentials, GatePrivateRestError, signed_request};
use arb_domain::{
    AccountOrderCause, AccountScope, ExecutionHistoryQuery, LiquidityRole, MarketType, TradeFill,
    Venue,
};
use arb_ports::{AccountDataError, OrderExecutionError};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde_json::Value;

pub(crate) const PAGE_SIZE: u16 = 1_000;
pub(crate) const SPOT_WINDOW_MS: u64 = 2_592_000_000;
pub(crate) const CROSS_EX_HISTORY_TRADES_PATH: &str = "/crossex/history_trades";
pub(crate) const CROSS_EX_HISTORY_ORDERS_PATH: &str = "/crossex/history_orders";
pub(crate) const CROSS_EX_POSITIONS_PATH: &str = "/crossex/positions";
pub(crate) const CROSS_EX_HISTORY_POSITIONS_PATH: &str = "/crossex/history_positions";
pub(crate) const CROSS_EX_ACCOUNT_BOOK_PATH: &str = "/crossex/account_book";

pub(crate) fn validate_history(
    request: &ExecutionHistoryQuery,
    venue: Venue,
    accepts: impl FnOnce(MarketType) -> bool,
) -> Result<(String, u64, u64), AccountDataError> {
    if !request.is_valid()
        || request.account.venue != venue
        || !accepts(request.market_type)
        || request.cursor.is_some()
    {
        return Err(AccountDataError::InvalidRequest(
            "invalid Gate execution-history query".into(),
        ));
    }
    let instrument = request
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest("Gate history requires one instrument".into())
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

pub(crate) fn windows(start: u64, end: u64, size_ms: u64) -> Vec<(u64, u64)> {
    if start > end {
        return Vec::new();
    }
    let mut output = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        let window_end = cursor.saturating_add(size_ms - 1).min(end);
        output.push((cursor, window_end));
        if window_end == u64::MAX {
            break;
        }
        cursor = window_end + 1;
    }
    output
}

pub(crate) const fn whole_seconds(start_ms: u64, end_ms: u64) -> (u64, u64) {
    (start_ms / 1_000, end_ms.saturating_add(999) / 1_000)
}

pub(crate) async fn signed_get(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    path: &str,
    fields: &[(&str, String)],
) -> Result<Value, AccountDataError> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().map(|(key, value)| (*key, value.as_str())))
        .finish();
    let response = signed_request(
        client,
        credentials,
        reqwest::Method::GET,
        path,
        &query,
        "",
        &[("X-Gate-Size-Decimal", "1")],
    )
    .await
    .map_err(GatePrivateRestError::into_account)?;
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| AccountDataError::Transport(format!("invalid Gate JSON: {error}")))?;
    if !(200..300).contains(&status) {
        return Err(AccountDataError::Rejected {
            status,
            code: value
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("gate_error")
                .into(),
            message: value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown Gate history rejection")
                .into(),
        });
    }
    Ok(value)
}

pub(crate) fn map_order_error(error: OrderExecutionError) -> AccountDataError {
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

pub(crate) fn millis_to_nanos(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("Gate timestamp is out of range".into()))
}

pub(crate) fn seconds_to_nanos(value: &Value) -> Result<i64, AccountDataError> {
    let seconds = decimal_value(value, "timestamp")?;
    let millis = (seconds * Decimal::from(1_000_u64))
        .round()
        .to_u64()
        .ok_or_else(|| AccountDataError::Transport("Gate timestamp is out of range".into()))?;
    millis_to_nanos(millis)
}

pub(crate) fn text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Gate history omitted string field {field}"))
    })
}

pub(crate) fn optional_text<'a>(row: &'a Value, field: &str) -> Option<&'a str> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

pub(crate) fn decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    row.get(field)
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Gate history omitted decimal field {field}"))
        })
        .and_then(|value| decimal_value(value, field))
}

pub(crate) fn u64_value(row: &Value, field: &str) -> Result<u64, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Gate history has invalid integer field {field}"))
        })
}

pub(crate) fn id(row: &Value, field: &str) -> Result<String, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_i64().map(|value| value.to_string()))
                .or_else(|| value.as_u64().map(|value| value.to_string()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Gate history has invalid id field {field}"))
        })
}

pub(crate) fn client_order_id(row: &Value) -> Option<String> {
    optional_text(row, "text").map(|value| value.trim_start_matches("t-").to_owned())
}

pub(crate) fn liquidity(row: &Value) -> LiquidityRole {
    match optional_text(row, "role") {
        Some("maker") => LiquidityRole::Maker,
        Some("taker") => LiquidityRole::Taker,
        _ => LiquidityRole::Unknown,
    }
}

pub(crate) fn cause(text: &str) -> AccountOrderCause {
    const LIQUIDATIONS: [&str; 7] = [
        "liquidation",
        "liquidate",
        "pm_liquidate",
        "comb_margin_liquidate",
        "scm_liquidate",
        "insurance",
        "clear",
    ];
    if LIQUIDATIONS.contains(&text) || text.starts_with("liq-") || text.starts_with("hedge-liq-") {
        AccountOrderCause::Liquidation
    } else if text == "auto_deleveraging" {
        AccountOrderCause::AutoDeleveraging
    } else {
        AccountOrderCause::Regular
    }
}

/// 把 Gate USDT 合约成交行归一为基础币数量的 `TradeFill`。
///
/// REST `my_trades` 与私有 WS `futures.usertrades` 使用相同的原生字段（`size` 为张数）；两条
/// 来源必须共用这一换算和手续费口径，账本按同一成交 ID 去重时才不会把两版视为冲突。
pub(crate) fn futures_trade_fill(
    row: &Value,
    account: AccountScope,
    market_type: MarketType,
    instrument: String,
    multiplier: Decimal,
    timestamp_ns: i64,
    source: &str,
) -> Result<TradeFill, AccountDataError> {
    let ordinary_fee = decimal(row, "fee")?;
    // Trades that do not use points may omit the point fee.
    let point_fee = row
        .get("point_fee")
        .filter(|value| !value.is_null())
        .map(|_| decimal(row, "point_fee"))
        .transpose()?
        .unwrap_or_default();
    let (fee, fee_asset) = if ordinary_fee.is_zero() {
        (point_fee, "POINT")
    } else {
        (ordinary_fee, "USDT")
    };
    Ok(TradeFill {
        account,
        market_type,
        instrument,
        fill_id: id(row, "id")?,
        venue_order_id: id(row, "order_id")?,
        client_order_id: client_order_id(row),
        signed_quantity: decimal(row, "size")? * multiplier,
        price: decimal(row, "price")?,
        fee_asset: Some(fee_asset.into()),
        fee: Some(-fee),
        liquidity: liquidity(row),
        // External trade history can omit the order annotation.
        cause: cause(optional_text(row, "text").unwrap_or_default()),
        timestamp_ns,
        source: source.into(),
    })
}

pub(crate) fn arbitern_spot_text(text: &str) -> bool {
    matches!(
        cause(text),
        AccountOrderCause::Liquidation | AccountOrderCause::AutoDeleveraging
    ) || matches!(
        text,
        "web" | "api" | "apiv4" | "app" | "ios" | "android" | "-" | ""
    ) || text.starts_with("t-")
}

pub(crate) async fn cross_ex_fills(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    request: &ExecutionHistoryQuery,
    instrument: &str,
    start_ms: u64,
    end_ms: u64,
    source: &str,
) -> Result<Vec<TradeFill>, AccountDataError> {
    let trades = cross_ex_pages(
        client,
        credentials,
        CROSS_EX_HISTORY_TRADES_PATH,
        &[
            ("symbol", instrument.to_owned()),
            ("from", start_ms.to_string()),
            ("to", end_ms.to_string()),
        ],
    )
    .await?;
    let orders = cross_ex_pages(
        client,
        credentials,
        CROSS_EX_HISTORY_ORDERS_PATH,
        &[
            ("symbol", instrument.to_owned()),
            ("from", start_ms.to_string()),
            ("to", end_ms.to_string()),
            ("attributes", "LIQ,ADL,REDUCE,SETTLEMENT".to_owned()),
        ],
    )
    .await?;
    let causes = orders
        .iter()
        .filter_map(|row| {
            id(row, "order_id").ok().map(|order_id| {
                let cause = match optional_text(row, "closed_type") {
                    Some("LIQ") => AccountOrderCause::Liquidation,
                    Some("ADL") => AccountOrderCause::AutoDeleveraging,
                    _ => AccountOrderCause::Regular,
                };
                (order_id, cause)
            })
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut items = Vec::new();
    for row in trades {
        if text(&row, "symbol")? != instrument {
            continue;
        }
        let timestamp_ns = millis_to_nanos(u64_value(&row, "create_time")?)?;
        if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
            continue;
        }
        let order_id = id(&row, "order_id")?;
        let quantity = decimal(&row, "qty")?;
        items.push(TradeFill {
            account: request.account.clone(),
            market_type: request.market_type,
            instrument: instrument.into(),
            fill_id: id(&row, "transaction_id")?,
            venue_order_id: order_id.clone(),
            client_order_id: client_order_id(&row),
            signed_quantity: if text(&row, "side")? == "SELL" {
                -quantity
            } else {
                quantity
            },
            price: decimal(&row, "price")?,
            fee_asset: Some(text(&row, "fee_coin")?.into()),
            fee: Some(-decimal(&row, "fee")?),
            liquidity: match optional_text(&row, "match_role") {
                Some("maker") => LiquidityRole::Maker,
                Some("taker") => LiquidityRole::Taker,
                _ => LiquidityRole::Unknown,
            },
            cause: causes
                .get(&order_id)
                .copied()
                .unwrap_or(AccountOrderCause::Regular),
            timestamp_ns,
            source: source.into(),
        });
    }
    items.sort_by_key(|item| item.timestamp_ns);
    Ok(items)
}

pub(crate) async fn cross_ex_pages(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    path: &str,
    base_fields: &[(&str, String)],
) -> Result<Vec<Value>, AccountDataError> {
    let mut page = 1_u64;
    let mut output = Vec::new();
    loop {
        let mut fields = base_fields.to_vec();
        fields.push(("page", page.to_string()));
        fields.push(("limit", PAGE_SIZE.to_string()));
        let value = signed_get(client, credentials, path, &fields).await?;
        let rows = value
            .as_array()
            .or_else(|| value.get("data").and_then(Value::as_array))
            .ok_or_else(|| {
                AccountDataError::Transport(format!("Gate CrossEx history {path} is not an array"))
            })?;
        output.extend(rows.iter().cloned());
        if rows.len() < usize::from(PAGE_SIZE) {
            return Ok(output);
        }
        page = page.saturating_add(1);
    }
}

fn decimal_value(value: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    let raw = value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_i64().map(|value| value.to_string()))
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_f64().map(|value| value.to_string()))
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Gate history has invalid decimal field {field}"))
        })?;
    raw.parse().map_err(|_| {
        AccountDataError::Transport(format!("Gate history has invalid decimal field {field}"))
    })
}
