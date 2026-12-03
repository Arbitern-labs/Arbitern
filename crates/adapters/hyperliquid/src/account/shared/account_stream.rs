//! 运行单次 Hyperliquid 私有 WebSocket 会话，将成交、订单、资金费率和账户状态推送到 `AccountEventSink`。
//! 生命周期受取消令牌控制，连接失败交由上层 Supervisor 重试；重连时跳过成交/资金费历史快照，
//! 由 REST 历史对账补齐事实；清算账户的 `szi` 符号作为 `OneWay` 方向保留。初始账户快照与订单提交不属于本模块。
//! 永续使用单个 allDexsClearinghouseState 订阅覆盖 HIP-3，按原始 coin 命名空间匹配受管仓位。

use super::account::{HyperliquidPrivateAccountClient, arbitern_account_liquidation_probability};
use super::account::{required_decimal as decimal, text};
use crate::account::futures::protocol::{funding_payment_id, observation_time, position_metrics};
use adapter_polling::websocket::{IDLE_TIMEOUT, send as send_ws};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    AccountBalance, AccountEvent, AccountOrderCause, AccountOrderKey, AccountOrderUpdate,
    AccountPosition, AccountRisk, AccountSnapshotRequest, BalanceKey, FundingPayment,
    LiquidityRole, MarketType, OrderSide, OrderStatus, PositionKey, PositionSide, TradeFill, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink};
use futures_util::StreamExt;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) async fn run(
    client: &HyperliquidPrivateAccountClient,
    market_type: MarketType,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    // 1. Validate this product's scope before the cancellable, bounded connection attempt.
    validate(&request, market_type)?;
    let connect = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(client.websocket_url()));
    let (mut socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => result
            .map_err(|_| AccountDataError::Transport("Hyperliquid private WS connect timed out".into()))?
            .map_err(transport)?,
    };

    // Cancel the entire auth/read/apply phase, including waits inside select branches.
    let result = shutdown.run_until_cancelled(async {
        // 2. One product-owned socket and one account-state subscription, independent of coin count.
        for subscription in [
            json!({"type":"userFills","user":client.user()}),
            json!({"type":"orderUpdates","user":client.user()}),
            json!({"type":"userFundings","user":client.user()}),
            match market_type {
                MarketType::Spot => json!({"type":"spotState","user":client.user()}),
                _ => json!({"type":"allDexsClearinghouseState","user":client.user()}),
            },
        ] {
            send_ws(&mut socket, Message::Text(
                    json!({"method":"subscribe","subscription":subscription})
                        .to_string()
                        .into(),
                ))
                .await
                .map_err(transport)?;
        }
        // 3. This session owns heartbeat/reads; cancellation closes it and returns to Supervisor's join.
        let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let idle = tokio::time::sleep(IDLE_TIMEOUT);
        tokio::pin!(idle);
        loop {
            tokio::select! {
                () = &mut idle => return Err(AccountDataError::Transport("Hyperliquid private WS idle timed out".into())),

                _ = heartbeat.tick() => send_ws(&mut socket, Message::Text(json!({"method":"ping"}).to_string().into())).await.map_err(transport)?,
                message = socket.next() => {
                    idle.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                    match message {
                    Some(Ok(Message::Text(text))) => {
                        let value: Value = serde_json::from_str(&text)
                            .map_err(|error| AccountDataError::Transport(format!("invalid Hyperliquid private JSON: {error}")))?;
                        if value.get("channel").and_then(Value::as_str) == Some("error") {
                            return Err(AccountDataError::Transport("Hyperliquid private WS rejected subscription".into()));
                        }
                        for event in parse(&value, &request, market_type)? {
                            sink.apply_account_event(event).await?;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => send_ws(&mut socket, Message::Pong(payload)).await.map_err(transport)?,
                    Some(Ok(Message::Close(_))) | None => return Err(AccountDataError::UnexpectedStreamEnd),
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(transport(error)),
                    }
            }
            }
        }
    }).await.unwrap_or(Ok(()));
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}

pub(crate) fn parse(
    value: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let Some(channel) = value.get("channel").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    let data = value.get("data").unwrap_or(&Value::Null);
    let mut events = Vec::new();
    match channel {
        "userFills" => {
            if data.get("isSnapshot").and_then(Value::as_bool) == Some(true) {
                return Ok(events);
            }
            let rows = data
                .get("fills")
                .and_then(Value::as_array)
                .or_else(|| data.as_array())
                .ok_or_else(|| {
                    AccountDataError::Transport("Hyperliquid userFills has no fills array".into())
                })?;
            for row in rows {
                parse_fill(row, request, market_type, &mut events)?;
            }
        }
        "orderUpdates" => {
            let rows = data.as_array().ok_or_else(|| {
                AccountDataError::Transport("Hyperliquid orderUpdates has no data array".into())
            })?;
            for row in rows {
                if let Some(order) = parse_order(row, request, market_type)? {
                    events.push(AccountEvent::Order(order));
                }
            }
        }
        "userFundings" => {
            if data.get("isSnapshot").and_then(Value::as_bool) == Some(true) {
                return Ok(events);
            }
            let rows = data
                .get("fundings")
                .and_then(Value::as_array)
                .or_else(|| data.as_array())
                .ok_or_else(|| {
                    AccountDataError::Transport("Hyperliquid userFundings has no array".into())
                })?;
            for row in rows {
                if let Some(funding) = parse_funding(row, request, market_type)? {
                    events.push(AccountEvent::Funding(funding));
                }
            }
        }
        "clearinghouseState" => {
            if data.get("clearinghouseState").is_some() {
                parse_web_data(data, request, market_type, &mut events)?;
            } else {
                let wrapped = json!({"clearinghouseState": data});
                parse_web_data(&wrapped, request, market_type, &mut events)?;
            }
        }
        "spotState" => parse_spot_state(data, request, &mut events)?,
        // Keep parsing the legacy fixture shape while no longer subscribing to it.
        "allDexsClearinghouseState" | "webData2" => {
            parse_web_data(data, request, market_type, &mut events)?;
        }
        _ => {}
    }
    Ok(events)
}

fn parse_fill(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let symbol = text(row, "coin")?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(());
    }
    let side = order_side(text(row, "side")?)?;
    let quantity = decimal(row, "sz")?;
    if quantity <= Decimal::ZERO {
        return Err(DataParseError::implausible("sz").into());
    }
    let price = decimal(row, "px")?;
    if price <= Decimal::ZERO {
        return Err(DataParseError::implausible("px").into());
    }
    let liquidation = row.get("liquidation");
    // Regular fills have no liquidation method.
    let method = liquidation
        .and_then(|value| value.get("method"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let cause = if method.contains("adl") {
        AccountOrderCause::AutoDeleveraging
    } else if liquidation.is_some() {
        AccountOrderCause::Liquidation
    } else {
        AccountOrderCause::Regular
    };
    let order_id = required_id(row, "oid")?;
    let time = required_time(row, "time")?;
    let timestamp_ns = millis_to_nanos(time);
    events.push(AccountEvent::Fill(TradeFill {
        account: request.account.clone(),
        market_type,
        instrument: symbol.into(),
        fill_id: required_id(row, "tid")?,
        venue_order_id: order_id.clone(),
        client_order_id: optional_text(row, "cloid").map(str::to_owned),
        signed_quantity: if side == OrderSide::Buy {
            quantity
        } else {
            -quantity
        },
        price,
        fee_asset: Some(text(row, "feeToken")?.to_owned()),
        fee: Some(-decimal(row, "fee")?),
        liquidity: if optional_text(row, "dir")
            .is_some_and(|value| value.to_ascii_lowercase().contains("maker"))
        {
            LiquidityRole::Maker
        } else {
            LiquidityRole::Unknown
        },
        cause,
        timestamp_ns,
        source: "Hyperliquid WS userFills".into(),
    }));
    if cause != AccountOrderCause::Regular {
        events.push(AccountEvent::Order(AccountOrderUpdate {
            key: AccountOrderKey {
                account: request.account.clone(),
                market_type,
                instrument: symbol.into(),
                venue_order_id: order_id,
            },
            client_order_id: optional_text(row, "cloid").map(str::to_owned),
            side,
            position_side: PositionSide::OneWay,
            status: OrderStatus::Filled,
            requested_quantity: quantity,
            filled_quantity: quantity,
            average_fill_price: Some(price),
            cause,
            reason: Some(method).filter(|value| !value.is_empty()),
            source_version: u64_field(row, "time"),
            observed_at_ns: timestamp_ns,
            source: "Hyperliquid WS liquidation fill".into(),
        }));
    }
    Ok(())
}

fn parse_order(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<Option<AccountOrderUpdate>, AccountDataError> {
    let order = row.get("order").unwrap_or(row);
    let symbol = text(order, "coin")?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(None);
    }
    let status_text = text(row, "status")?;
    let status = match status_text {
        "open" | "triggered" => OrderStatus::Open,
        "filled" => OrderStatus::Filled,
        value if value.contains("Canceled") || value == "canceled" => OrderStatus::Cancelled,
        value if value.contains("Rejected") || value.contains("rejected") => OrderStatus::Rejected,
        _ => return Err(DataParseError::unparseable("status").into()),
    };
    let order_id = required_id(order, "oid")?;
    let requested = decimal(order, "origSz")?;
    let remaining = decimal(order, "sz")?;
    if remaining < Decimal::ZERO || remaining > requested {
        return Err(DataParseError::implausible("sz").into());
    }
    let side = order_side(text(order, "side")?)?;
    let timestamp = required_time(row, "statusTimestamp")?;
    Ok(Some(AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            venue_order_id: order_id,
        },
        client_order_id: optional_text(order, "cloid").map(str::to_owned),
        side,
        position_side: PositionSide::OneWay,
        status,
        requested_quantity: requested,
        filled_quantity: requested - remaining,
        average_fill_price: None,
        cause: if status_text == "liquidatedCanceled" {
            AccountOrderCause::Liquidation
        } else {
            AccountOrderCause::Regular
        },
        reason: (status != OrderStatus::Filled && status != OrderStatus::Open)
            .then(|| status_text.into()),
        source_version: Some(timestamp),
        observed_at_ns: millis_to_nanos(timestamp),
        source: "Hyperliquid WS orderUpdates".into(),
    }))
}

fn parse_funding(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<Option<FundingPayment>, AccountDataError> {
    let delta = row.get("delta").unwrap_or(row);
    let symbol = first_text(delta, &["coin", "instrument"])?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(None);
    }
    let time = if row.get("time").is_some() {
        required_time(row, "time")?
    } else {
        required_time(delta, "time")?
    };
    Ok(Some(FundingPayment {
        account: request.account.clone(),
        market_type,
        instrument: symbol.into(),
        payment_id: funding_payment_id(symbol, time),
        asset: optional_text(delta, "asset").unwrap_or("USDC").into(),
        amount: first_decimal(delta, &["usdc", "amount"])?,
        timestamp_ns: millis_to_nanos(time),
        source: "Hyperliquid WS userFundings".into(),
    }))
}

fn parse_web_data(
    data: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let states = clearinghouse_states(data);
    let empty_spot = Value::Null;
    let spot = data
        .get("spotState")
        .or_else(|| data.get("spotClearinghouseState"))
        .filter(|value| value.is_object())
        .unwrap_or(&empty_spot);
    if !states.is_empty() || spot.get("tokenToAvailableAfterMaintenance").is_some() {
        events.push(AccountEvent::Risk(AccountRisk {
            account: request.account.clone(),
            market_type,
            liquidation_probability: arbitern_account_liquidation_probability(spot, &states),
            risk_metrics: Vec::new(),
            source_version: None,
            observed_at_ns: unix_nanos(),
            source: "Hyperliquid WS clearinghouseStates risk".into(),
        }));
    }
    if market_type == MarketType::Spot {
        return parse_spot_state(data, request, events);
    }
    // A DEX pool is not a second USDC account balance. Preserve the default pool balance only.
    let default_state = data
        .get("clearinghouseState")
        .filter(|_| {
            data.get("dex")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        })
        .or_else(|| {
            data.get("clearinghouseStates")
                .and_then(Value::as_array)?
                .iter()
                .find_map(|row| {
                    row.get(0)?
                        .as_str()?
                        .is_empty()
                        .then(|| row.get(1))
                        .flatten()
                })
        });
    if let Some(state) = default_state {
        let summary = state
            .get("marginSummary")
            .ok_or(DataParseError::missing("marginSummary"))?;
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: "USDC".into(),
            },
            total: decimal(summary, "accountValue")?,
            available: decimal(state, "withdrawable")?,
            source_version: None,
            observed_at_ns: unix_nanos(),
            source: "Hyperliquid WS clearinghouseState".into(),
        }));
    }
    for state in &states {
        if let Some(rows) = state.get("assetPositions").and_then(Value::as_array) {
            for row in rows {
                let position = row.get("position").unwrap_or(row);
                let symbol = text(position, "coin")?;
                let Some(instrument) = instrument(request, market_type, symbol) else {
                    continue;
                };
                let signed_quantity = decimal(position, "szi")?;
                let item = AccountPosition {
                    key: PositionKey {
                        account: request.account.clone(),
                        market_type,
                        instrument: symbol.into(),
                        side: PositionSide::OneWay,
                    },
                    risk_metrics: position_metrics(
                        position,
                        &instrument.quote_asset,
                        observation_time(state, unix_nanos()),
                    ),
                    net_side: None,
                    quantity: signed_quantity.abs(),
                    entry_price: optional_decimal(position, "entryPx"),
                    liquidation_price: optional_decimal(position, "liquidationPx"),
                    leverage: position
                        .pointer("/leverage/value")
                        .and_then(Value::as_u64)
                        .map(Decimal::from),
                    source_version: None,
                    observed_at_ns: unix_nanos(),
                    source: "Hyperliquid WS clearinghouseState".into(),
                };
                events.push(AccountEvent::Position(if signed_quantity.is_zero() {
                    item
                } else {
                    item.with_net_quantity(signed_quantity)
                }));
            }
        }
    }
    Ok(())
}

fn parse_spot_state(
    data: &Value,
    request: &AccountSnapshotRequest,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let spot = data
        .get("spotState")
        .or_else(|| data.get("spotClearinghouseState"))
        .filter(|value| value.is_object())
        .unwrap_or(data);
    if spot.get("tokenToAvailableAfterMaintenance").is_some() {
        events.push(AccountEvent::Risk(AccountRisk {
            account: request.account.clone(),
            market_type: MarketType::Spot,
            liquidation_probability: arbitern_account_liquidation_probability(spot, &[]),
            risk_metrics: Vec::new(),
            source_version: None,
            observed_at_ns: unix_nanos(),
            source: "Hyperliquid WS spotState risk".into(),
        }));
    }
    let rows = spot
        .get("balances")
        .ok_or(DataParseError::missing("balances"))?
        .as_array()
        .ok_or(DataParseError::unparseable("balances"))?;
    for row in rows {
        let asset = text(row, "coin")?;
        let total = decimal(row, "total")?;
        let hold = decimal(row, "hold")?;
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type: MarketType::Spot,
                asset: asset.into(),
            },
            total,
            available: (total - hold).max(Decimal::ZERO),
            source_version: None,
            observed_at_ns: unix_nanos(),
            source: "Hyperliquid WS spotState".into(),
        }));
    }
    for instrument in request
        .instruments
        .iter()
        .filter(|instrument| instrument.key.market_type == MarketType::Spot)
    {
        // An asset absent from a complete balance snapshot has no position.
        let quantity = rows
            .iter()
            .find(|row| {
                optional_text(row, "coin")
                    .is_some_and(|asset| asset.eq_ignore_ascii_case(&instrument.base_asset))
            })
            .map_or(Ok(Decimal::ZERO), |row| decimal(row, "total"))?;
        events.push(AccountEvent::Position(AccountPosition {
            key: PositionKey {
                account: request.account.clone(),
                market_type: MarketType::Spot,
                instrument: instrument.key.instrument.clone(),
                side: PositionSide::OneWay,
            },
            risk_metrics: Vec::new(),
            net_side: None,
            quantity,
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: None,
            observed_at_ns: unix_nanos(),
            source: "Hyperliquid WS spotState".into(),
        }));
    }
    Ok(())
}

fn clearinghouse_states(data: &Value) -> Vec<Value> {
    if let Some(state) = data.get("clearinghouseState") {
        return vec![state.clone()];
    }
    data.get("clearinghouseStates")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| row.as_array().and_then(|row| row.get(1)).cloned())
        .collect()
}

fn validate(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Hyperliquid
        || request
            .instruments
            .iter()
            .any(|item| item.key.market_type != market_type)
    {
        Err(AccountDataError::InvalidRequest(
            "Hyperliquid private stream request does not match product adapter".into(),
        ))
    } else {
        Ok(())
    }
}
fn instrument<'a>(
    request: &'a AccountSnapshotRequest,
    market_type: MarketType,
    symbol: &str,
) -> Option<&'a arb_domain::AccountInstrument> {
    request
        .instruments
        .iter()
        .find(|item| item.key.market_type == market_type && item.key.instrument == symbol)
}
fn order_side(value: &str) -> Result<OrderSide, AccountDataError> {
    match value {
        "B" | "Buy" | "buy" => Ok(OrderSide::Buy),
        "A" | "Sell" | "sell" => Ok(OrderSide::Sell),
        _ => Err(DataParseError::unparseable("side").into()),
    }
}
fn first_text<'a>(value: &'a Value, fields: &[&str]) -> Result<&'a str, AccountDataError> {
    fields
        .iter()
        .find_map(|field| optional_text(value, field))
        .ok_or_else(|| AccountDataError::Transport(format!("missing Hyperliquid field {fields:?}")))
}
fn optional_text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}
fn first_decimal(value: &Value, fields: &[&'static str]) -> Result<Decimal, AccountDataError> {
    let field = fields
        .iter()
        .copied()
        .find(|field| value.get(field).is_some())
        .unwrap_or(fields[0]);
    decimal(value, field)
}

fn required_id(value: &Value, field: &'static str) -> Result<String, AccountDataError> {
    let raw = value.get(field).ok_or(DataParseError::missing(field))?;
    value_string(Some(raw))
        .filter(|id| !id.is_empty())
        .ok_or_else(|| DataParseError::unparseable(field).into())
}

fn required_time(value: &Value, field: &'static str) -> Result<u64, AccountDataError> {
    value.get(field).ok_or(DataParseError::missing(field))?;
    let time = u64_field(value, field).ok_or(DataParseError::unparseable(field))?;
    if time == 0 || millis_to_nanos(time) > unix_nanos().saturating_add(86_400_000_000_000) {
        return Err(DataParseError::implausible(field).into());
    }
    Ok(time)
}

fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    value.get(field).and_then(|value| {
        value
            .as_str()
            .and_then(|value| value.parse().ok())
            .or_else(|| value.as_i64().map(Decimal::from))
    })
}
fn value_string(value: Option<&Value>) -> Option<String> {
    value.and_then(|value| {
        value
            .as_str()
            .map(str::to_owned)
            .or_else(|| value.as_u64().map(|value| value.to_string()))
    })
}
fn u64_field(value: &Value, field: &str) -> Option<u64> {
    value.get(field).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
    })
}
fn millis_to_nanos(value: u64) -> i64 {
    i64::try_from(value.saturating_mul(1_000_000)).unwrap_or(i64::MAX)
}
fn unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}
fn transport(error: impl std::fmt::Display) -> AccountDataError {
    AccountDataError::Transport(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_spot_balance_and_perp_fill_report_product_anomalies() {
        let mut balance =
            json!({"channel":"spotState","data":{"balances":[{"coin":"PURR","hold":"0"}]}});
        let error = parse(&balance, &spot_request(), MarketType::Spot).unwrap_err();
        assert_eq!(
            error.data_anomaly(),
            Some((DataParseError::missing("total").kind, "total"))
        );
        balance["data"]["balances"][0]["total"] = json!("bad");
        let error = parse(&balance, &spot_request(), MarketType::Spot).unwrap_err();
        assert_eq!(
            error.data_anomaly(),
            Some((DataParseError::unparseable("total").kind, "total"))
        );

        let fill = json!({"channel":"userFills","data":{"fills":[{
            "coin":"BTC","side":"A","sz":"1","px":"100","oid":42,"tid":7
        }]}});
        let error = parse(&fill, &request(), MarketType::Futures).unwrap_err();
        assert_eq!(
            error.data_anomaly(),
            Some((DataParseError::missing("time").kind, "time"))
        );
    }

    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope};

    fn empty_futures_request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Hyperliquid,
                account_id: "main".into(),
            },
            instruments: Vec::new(),
        }
    }

    fn request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Hyperliquid,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Futures,
                    instrument: "BTC".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDC".into(),
                settle_asset: Some("USDC".into()),
            }],
        }
    }

    fn spot_request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Hyperliquid,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "PURR/USDC".into(),
                },
                base_asset: "PURR".into(),
                quote_asset: "USDC".into(),
                settle_asset: Some("USDC".into()),
            }],
        }
    }

    #[test]
    fn accepts_empty_request_for_account_level_futures_sync() {
        validate(&empty_futures_request(), MarketType::Futures).unwrap();
    }

    #[test]
    fn empty_futures_request_still_emits_web_data_balance() {
        let events = parse(
            &json!({
                "channel": "clearinghouseState",
                "data": {
                    "marginSummary": {"accountValue": "12.5"},
                    "withdrawable": "10.0",
                    "assetPositions": []
                }
            }),
            &empty_futures_request(),
            MarketType::Futures,
        )
        .unwrap();
        assert!(matches!(events.first(), Some(AccountEvent::Risk(_))));
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Balance(balance)
                if balance.total == Decimal::new(125, 1)
                    && balance.available == Decimal::new(10, 0)
        )));
    }

    #[test]
    fn all_dex_stream_keeps_native_namespaces_risk_times_and_default_balance() {
        let mut request = request();
        let mut hip3 = request.instruments[0].clone();
        hip3.key.instrument = "xyz:BTC".into();
        hip3.quote_asset = "USDH".into();
        request.instruments.push(hip3);
        let state = |coin: &str, size: &str, equity: &str| {
            json!({
                "time":123, "withdrawable":"0", "marginSummary":{"accountValue":equity},
                "assetPositions":[{"position":{"coin":coin,"szi":size,"liquidationPx":"80",
                    "positionValue":"200","leverage":{"type":"isolated","value":2}}}]
            })
        };
        let events = parse(&json!({"channel":"allDexsClearinghouseState","data":{
            "clearinghouseStates":[["xyz",state("xyz:BTC","-2","999")],["",state("BTC","1","10")]]
        }}), &request, MarketType::Futures).unwrap();
        let positions: Vec<_> = events
            .iter()
            .filter_map(|event| {
                if let AccountEvent::Position(p) = event {
                    Some(p)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].key.instrument, "xyz:BTC");
        assert_eq!(positions[0].net_side, Some(OrderSide::Sell));
        assert_eq!(
            positions[0].risk_metrics[1].currency.as_deref(),
            Some("USDH")
        );
        assert_eq!(positions[0].risk_metrics[0].observed_at_ns, 123_000_000);
        let balances: Vec<_> = events
            .iter()
            .filter_map(|event| {
                if let AccountEvent::Balance(b) = event {
                    Some(b)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(balances.len(), 1);
        assert_eq!(balances[0].total, Decimal::TEN);
        let wrapped = parse(
            &json!({"channel":"clearinghouseState","data":{
                "dex":"xyz","clearinghouseState":state("xyz:BTC","-2","999")
            }}),
            &request,
            MarketType::Futures,
        )
        .unwrap();
        assert!(wrapped.iter().any(
            |event| matches!(event,AccountEvent::Position(p) if p.key.instrument == "xyz:BTC")
        ));
        assert!(
            !wrapped
                .iter()
                .any(|event| matches!(event, AccountEvent::Balance(_)))
        );
    }

    #[test]
    fn parses_liquidation_fill_with_reason() {
        let events = parse(&json!({"channel":"userFills","data":{"fills":[{"coin":"BTC","side":"A","sz":"1","px":"100","fee":"0.1","feeToken":"USDC","oid":42,"tid":7,"time":10,"liquidation":{"method":"market"}}]}}), &request(), MarketType::Futures).unwrap();
        assert!(matches!(&events[0], AccountEvent::Fill(_)));
        assert!(
            matches!(&events[1], AccountEvent::Order(order) if order.cause == AccountOrderCause::Liquidation)
        );
    }

    #[test]
    fn skips_replayed_fill_and_funding_snapshots_after_reconnect() {
        let fills = parse(
            &json!({
                "channel":"userFills",
                "data":{"isSnapshot":true,"fills":[{
                    "coin":"BTC","side":"A","sz":"1","px":"100","fee":"0.1",
                    "feeToken":"USDC","oid":42,"tid":7,"time":10
                }]}
            }),
            &request(),
            MarketType::Futures,
        )
        .unwrap();
        let fundings = parse(
            &json!({
                "channel":"userFundings",
                "data":{"isSnapshot":true,"fundings":[{
                    "delta":{"coin":"BTC","usdc":"0.1","fundingRate":"0.0001"},
                    "time":10
                }]}
            }),
            &request(),
            MarketType::Futures,
        )
        .unwrap();

        assert!(fills.is_empty());
        assert!(fundings.is_empty());
    }

    #[test]
    fn portfolio_spot_web_data_emits_risk_without_perp_states() {
        let events = parse(
            &json!({
                "channel":"spotState",
                "data":{"user":"main","spotState":{
                    "balances":[{"token":7,"coin":"PURR","total":"100","hold":"30"}],
                    "tokenToAvailableAfterMaintenance":[[7,"30"]]
                }}
            }),
            &spot_request(),
            MarketType::Spot,
        )
        .unwrap();
        assert!(matches!(
            &events[0],
            AccountEvent::Risk(risk)
                if risk.liquidation_probability == Some(Decimal::new(7, 1))
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Balance(balance)
                if balance.key.asset == "PURR"
                    && balance.total == Decimal::from(100)
                    && balance.available == Decimal::from(70)
        )));
    }

    #[test]
    fn one_way_short_position_is_a_positive_magnitude() {
        let events = parse(
            &json!({"channel":"clearinghouseState","data":{"marginSummary":{"accountValue":"10"},"withdrawable":"0","assetPositions":[{"position":{"coin":"BTC","szi":"-2"}}]}}),
            &request(),
            MarketType::Futures,
        )
        .unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Position(position)
                if position.key.side == PositionSide::OneWay
                    && position.quantity == Decimal::from(2)
                    && position.net_side == Some(OrderSide::Sell)
        )));
    }

    #[test]
    fn one_way_long_position_preserves_net_direction() {
        let events = parse(
            &json!({"channel":"clearinghouseState","data":{"marginSummary":{"accountValue":"10"},"withdrawable":"0","assetPositions":[{"position":{"coin":"BTC","szi":"2"}}]}}),
            &request(),
            MarketType::Futures,
        )
        .unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Position(position)
                if position.key.side == PositionSide::OneWay
                    && position.quantity == Decimal::from(2)
                    && position.net_side == Some(OrderSide::Buy)
        )));
    }
}
