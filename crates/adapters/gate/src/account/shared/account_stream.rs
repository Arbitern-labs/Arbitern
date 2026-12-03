//! 运行 Gate 与 Gate `CrossEx` 私有 WebSocket，并把订单、成交、仓位、余额事件归一化。
//! 输入凭据、市场请求、事件接收器和取消令牌；连接、订阅、心跳及重连期间持续向 sink 输出事件。
//! Gate Futures 的订单、成交和仓位原生 `size`/`left` 均为张数，统一按 catalog multiplier 换成基础币数量（成交与 REST 历史共用同一规则）；单向合约转为 `OneWay` 净方向，双向 `mode` 保留 Long/Short；CrossEx 仅保留原生 `SINGLE`/`position_qty` 符号。
//! 本模块不读取 REST 快照、不提交订单，也不负责事件持久化或账户运行时编排。

use crate::execution::shared::history::futures_trade_fill;
use crate::shared::private::{GateCredentials, gate_spot_base_fill, gate_spot_market_buy};
use crate::{
    account::shared::account::position_side,
    market_data::cross_ex::router::{CrossExBusiness, parse_cross_ex_symbol},
};
use adapter_polling::websocket::{IDLE_TIMEOUT, send as send_ws};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    AccountBalance, AccountEvent, AccountOrderCause, AccountOrderKey, AccountOrderUpdate,
    AccountPosition, AccountSnapshotRequest, BalanceKey, LiquidityRole, MarketType, OrderSide,
    OrderStatus, PositionKey, PositionSide, TradeFill, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::Sha512;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

type HmacSha512 = Hmac<Sha512>;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum StreamPlane {
    Gate,
    CrossEx,
}

// 1. 校验产品身份并取得认证连接；2. 本次会话独占认证、心跳与事件投递，等待可取消。
// 3. 会话结束后最多等待 1 秒 Close，返回给 Supervisor；重连和上层停机 join 由 Supervisor 持有。
pub(crate) async fn run(
    credentials: &GateCredentials,
    plane: StreamPlane,
    market_type: MarketType,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    run_inner(
        credentials,
        plane,
        market_type,
        request,
        sink,
        shutdown,
        None,
    )
    .await
}

pub(crate) async fn run_futures(
    credentials: &GateCredentials,
    market_type: MarketType,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
    contract_multipliers: &HashMap<String, Decimal>,
) -> Result<(), AccountDataError> {
    run_inner(
        credentials,
        StreamPlane::Gate,
        market_type,
        request,
        sink,
        shutdown,
        Some(contract_multipliers),
    )
    .await
}

async fn run_inner(
    credentials: &GateCredentials,
    plane: StreamPlane,
    market_type: MarketType,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
    contract_multipliers: Option<&HashMap<String, Decimal>>,
) -> Result<(), AccountDataError> {
    validate(&request, plane, market_type)?;
    let url = match plane {
        StreamPlane::CrossEx => "wss://api.gateio.ws/ws/crossex",
        StreamPlane::Gate
            if matches!(
                market_type,
                MarketType::Futures | MarketType::Swap | MarketType::UsdmFutures
            ) =>
        {
            "wss://fx-ws.gateio.ws/v4/ws/usdt"
        }
        StreamPlane::Gate => "wss://api.gateio.ws/ws/v4/",
    };
    let connect = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(url));
    let (mut socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => result
            .map_err(|_| AccountDataError::Transport("Gate private WS connect timed out".into()))?
            .map_err(transport)?,
    };

    // Cancel the entire auth/read/apply phase, including waits inside select branches.
    let result = shutdown.run_until_cancelled(async {
        if plane == StreamPlane::CrossEx {
            let time = unix_seconds()?;
            let signature = sign(credentials, "", "login", time)?;
            send_ws(&mut socket, Message::Text(json!({"time":time,"event":"login","payload":{"method":"api_key","api_key":credentials.api_key(),"sign":signature}}).to_string().into())).await.map_err(transport)?;
            let state_channel = if matches!(market_type, MarketType::Spot | MarketType::CrossMargin) {
                "asset"
            } else {
                "position"
            };
            for channel in ["order", "usertrades", state_channel] {
                send_ws(&mut socket, Message::Text(json!({"time":unix_seconds()?,"channel":channel,"event":"subscribe","payload":["!all"]}).to_string().into())).await.map_err(transport)?;
            }
        } else {
            let prefix = if matches!(market_type, MarketType::Spot | MarketType::CrossMargin) {
                "spot"
            } else {
                "futures"
            };
            let suffixes: &[&str] = if prefix == "spot" {
                &["orders", "usertrades", "balances"]
            } else {
                &["orders", "usertrades", "positions", "balances"]
            };
            for suffix in suffixes {
                let channel = format!("{prefix}.{suffix}");
                let time = unix_seconds()?;
                let signature = sign(credentials, &channel, "subscribe", time)?;
                send_ws(&mut socket, Message::Text(json!({"time":time,"channel":channel,"event":"subscribe","payload":["!all"],"auth":{"method":"api_key","KEY":credentials.api_key(),"SIGN":signature}}).to_string().into())).await.map_err(transport)?;
            }
        }
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let idle = tokio::time::sleep(IDLE_TIMEOUT);
        tokio::pin!(idle);
        loop {
            tokio::select! {
                () = &mut idle => return Err(AccountDataError::Transport("Gate private WS idle timed out".into())),

                _ = heartbeat.tick() => send_ws(&mut socket, Message::Ping(Vec::new().into())).await.map_err(transport)?,
                message = socket.next() => {
                    idle.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                    match message {
                    Some(Ok(Message::Text(text))) => {
                        let value: Value = serde_json::from_str(&text).map_err(|error| AccountDataError::Transport(format!("invalid Gate private JSON: {error}")))?;
                        if value.get("error").is_some() || value.pointer("/result/status").and_then(Value::as_str).is_some_and(|status| status != "success") { return Err(AccountDataError::Transport("Gate private WS rejected request".into())); }
                        for event in parse_with_multipliers(&value, &request, plane, market_type, contract_multipliers)? { sink.apply_account_event(event).await?; }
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

#[cfg(test)]
pub(crate) fn parse(
    value: &Value,
    request: &AccountSnapshotRequest,
    plane: StreamPlane,
    market_type: MarketType,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    parse_with_multipliers(value, request, plane, market_type, None)
}

fn parse_with_multipliers(
    value: &Value,
    request: &AccountSnapshotRequest,
    plane: StreamPlane,
    market_type: MarketType,
    contract_multipliers: Option<&HashMap<String, Decimal>>,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let Some(channel) = value.get("channel").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    if value
        .get("event")
        .and_then(Value::as_str)
        .is_some_and(|event| event != "update")
        && plane == StreamPlane::Gate
    {
        return Ok(Vec::new());
    }
    let payload = if plane == StreamPlane::CrossEx {
        value.get("payload")
    } else {
        value.get("result")
    }
    .unwrap_or(&Value::Null);
    let rows: Vec<&Value> = payload.as_array().map_or_else(
        || {
            if payload.is_null() {
                Vec::new()
            } else {
                vec![payload]
            }
        },
        |rows| rows.iter().collect(),
    );
    let observed_at_ns = u64_field(value, "time_ms").map_or_else(unix_nanos, millis_to_nanos);
    let mut events = Vec::new();
    for row in rows {
        if channel.ends_with("orders") || channel == "order" {
            if let Some(order) = parse_order(
                row,
                request,
                plane,
                market_type,
                observed_at_ns,
                contract_multipliers,
            )? {
                events.push(AccountEvent::Order(order));
            }
        } else if channel.ends_with("usertrades") || channel == "usertrades" {
            parse_trade(
                row,
                request,
                market_type,
                observed_at_ns,
                contract_multipliers,
                &mut events,
            )?;
        } else if channel.ends_with("positions") || channel == "position" {
            parse_position(
                row,
                request,
                plane,
                market_type,
                observed_at_ns,
                contract_multipliers,
                &mut events,
            )?;
        } else if channel.ends_with("balances") || channel == "asset" {
            parse_balance(
                row,
                request,
                plane,
                market_type,
                observed_at_ns,
                &mut events,
            )?;
        }
    }
    Ok(events)
}

fn parse_order(
    row: &Value,
    request: &AccountSnapshotRequest,
    plane: StreamPlane,
    market_type: MarketType,
    observed_at_ns: i64,
    contract_multipliers: Option<&HashMap<String, Decimal>>,
) -> Result<Option<AccountOrderUpdate>, AccountDataError> {
    let symbol = first_text(row, &["contract", "currency_pair", "symbol"])?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(None);
    }
    let multiplier = contract_multiplier(contract_multipliers, symbol)?;
    let order_id = value_string(row.get("id").or_else(|| row.get("order_id")))
        .ok_or_else(|| AccountDataError::Transport("missing Gate private order id".into()))?;
    let Some((requested, filled, quote_market_buy)) =
        gate_order_quantities(row, plane, market_type)?
    else {
        return Ok(None);
    };
    let (requested, filled) = (requested * multiplier, filled * multiplier);
    let (status, reason) =
        order_status(row, plane, market_type, requested, filled, quote_market_buy)?;
    // Regular orders can omit source annotations.
    let attribute = first_optional_text(row, &["attribute", "finish_as", "text"])
        .unwrap_or_default()
        .to_ascii_uppercase();
    let cause = if attribute.contains("ADL") {
        AccountOrderCause::AutoDeleveraging
    } else if row.get("is_liq").and_then(Value::as_bool) == Some(true) || attribute.contains("LIQ")
    {
        AccountOrderCause::Liquidation
    } else {
        AccountOrderCause::Regular
    };
    let signed_size = first_optional_decimal(row, &["size", "amount"]).unwrap_or(requested);
    let side = match optional_text(row, "side") {
        Some("buy" | "BUY") => OrderSide::Buy,
        Some("sell" | "SELL") => OrderSide::Sell,
        _ if signed_size.is_sign_negative() => OrderSide::Sell,
        _ => OrderSide::Buy,
    };
    Ok(Some(AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            venue_order_id: order_id,
        },
        client_order_id: optional_text(row, "text")
            .filter(|value| !value.is_empty())
            .map(|value| value.trim_start_matches("t-").to_owned()),
        side,
        position_side: match first_optional_text(row, &["position_side", "mode"]) {
            Some("LONG" | "long") => PositionSide::Long,
            Some("SHORT" | "short") => PositionSide::Short,
            _ => PositionSide::OneWay,
        },
        status,
        requested_quantity: requested,
        filled_quantity: filled,
        average_fill_price: first_optional_decimal(
            row,
            &["fill_price", "avg_deal_price", "avg_price"],
        ),
        cause,
        reason,
        source_version: first_u64(row, &["update_id", "update_time_ms", "update_time"]),
        observed_at_ns,
        source: "Gate private WS order".into(),
    }))
}

fn order_status(
    row: &Value,
    plane: StreamPlane,
    market_type: MarketType,
    requested: Decimal,
    filled: Decimal,
    quote_market_buy: bool,
) -> Result<(OrderStatus, Option<String>), AccountDataError> {
    // Native spot order pushes carry an event where REST and derivatives carry status.
    let state = if plane == StreamPlane::Gate
        && matches!(market_type, MarketType::Spot | MarketType::CrossMargin)
    {
        first_text(row, &["status", "state", "event"])?
    } else {
        first_text(row, &["status", "state"])?
    };
    let finish_as = match row.get("finish_as") {
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| DataParseError::unparseable("finish_as"))?,
        ),
        // Open orders and terminal states such as FILLED need no separate finish reason.
        None => None,
    };
    let status = match state {
        "open" | "put" | "update" | "OPEN" | "NEW" => {
            if filled.is_zero() {
                OrderStatus::Open
            } else {
                OrderStatus::PartiallyFilled
            }
        }
        "closed" | "finished" | "finish" => {
            if finish_as == Some("filled") || (!quote_market_buy && filled >= requested) {
                OrderStatus::Filled
            } else {
                finish_as
                    .filter(|reason| !reason.is_empty())
                    .ok_or_else(|| {
                        if row.get("finish_as").is_some() {
                            DataParseError::unparseable("finish_as")
                        } else {
                            DataParseError::missing("finish_as")
                        }
                    })?;
                OrderStatus::Cancelled
            }
        }
        "cancelled" | "canceled" | "CANCELLED" | "CANCELED" => OrderStatus::Cancelled,
        "PARTIALLY_FILLED" => OrderStatus::PartiallyFilled,
        "FILLED" => OrderStatus::Filled,
        "REJECT" | "REJECTED" | "FAIL" => OrderStatus::Rejected,
        _ => return Err(DataParseError::unparseable("status").into()),
    };
    Ok((
        status,
        finish_as
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned),
    ))
}

fn gate_order_quantities(
    row: &Value,
    plane: StreamPlane,
    market_type: MarketType,
) -> Result<Option<(Decimal, Decimal, bool)>, AccountDataError> {
    let quote_market_buy =
        plane == StreamPlane::Gate && market_type == MarketType::Spot && gate_spot_market_buy(row);
    let requested_wire = first_decimal(row, &["size", "amount", "qty"])?.abs();
    let explicit_filled = gate_spot_base_fill(row)?;
    if quote_market_buy && explicit_filled.is_none() {
        // Gate Spot order notifications can expose only quote left; usertrades
        // remains the independent base-unit fill source.
        return Ok(None);
    }
    let filled = match explicit_filled {
        Some(filled) if filled >= Decimal::ZERO => filled,
        Some(_) => {
            return Err(DataParseError::implausible("filled_amount").into());
        }
        None => crate::shared::private::filled_from_remaining(
            requested_wire,
            first_decimal(row, &["left", "remaining", "remaining_qty"])?,
        )?,
    };
    let requested = if quote_market_buy {
        filled
    } else {
        requested_wire
    };
    Ok(Some((requested, filled, quote_market_buy)))
}

fn parse_trade(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    contract_multipliers: Option<&HashMap<String, Decimal>>,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let symbol = first_text(row, &["contract", "currency_pair", "symbol"])?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(());
    }
    if contract_multipliers.is_some() {
        // Gate USDT 合约 usertrades 与 REST my_trades 同为张数字段，复用同一归一规则。
        let timestamp_ns =
            first_u64(row, &["create_time_ms"]).map_or(observed_at_ns, millis_to_nanos);
        events.push(AccountEvent::Fill(futures_trade_fill(
            row,
            request.account.clone(),
            market_type,
            symbol.into(),
            contract_multiplier(contract_multipliers, symbol)?,
            timestamp_ns,
            "Gate private WS usertrades",
        )?));
        return Ok(());
    }
    let mut quantity = first_decimal(row, &["size", "amount", "qty"])?;
    let side = match optional_text(row, "side") {
        Some("sell" | "SELL") => OrderSide::Sell,
        Some("buy" | "BUY") => OrderSide::Buy,
        _ if quantity.is_sign_negative() => OrderSide::Sell,
        _ => OrderSide::Buy,
    };
    quantity = quantity.abs();
    events.push(AccountEvent::Fill(TradeFill {
        account: request.account.clone(),
        market_type,
        instrument: symbol.into(),
        fill_id: value_string(row.get("id").or_else(|| row.get("trade_id")))
            .ok_or_else(|| AccountDataError::Transport("missing Gate private fill id".into()))?,
        venue_order_id: value_string(row.get("order_id")).ok_or_else(|| {
            AccountDataError::Transport("missing Gate private fill order id".into())
        })?,
        client_order_id: optional_text(row, "text")
            .filter(|value| !value.is_empty())
            .map(|value| value.trim_start_matches("t-").to_owned()),
        signed_quantity: if side == OrderSide::Buy {
            quantity
        } else {
            -quantity
        },
        price: first_decimal(row, &["price", "fill_price"])?,
        fee_asset: first_optional_text(row, &["fee_currency", "fee_coin"]).map(str::to_owned),
        fee: first_optional_decimal(row, &["fee"]).map(|value| -value),
        liquidity: match optional_text(row, "role") {
            Some("maker") => LiquidityRole::Maker,
            Some("taker") => LiquidityRole::Taker,
            _ => LiquidityRole::Unknown,
        },
        cause: AccountOrderCause::Regular,
        timestamp_ns: first_u64(row, &["create_time_ms", "time_ms"])
            .map_or(observed_at_ns, millis_to_nanos),
        source: "Gate private WS usertrades".into(),
    }));
    Ok(())
}

fn parse_position(
    row: &Value,
    request: &AccountSnapshotRequest,
    plane: StreamPlane,
    market_type: MarketType,
    observed_at_ns: i64,
    contract_multipliers: Option<&HashMap<String, Decimal>>,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let symbol = first_text(row, &["contract", "symbol"])?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(());
    }
    let side = position_side(row);
    let multiplier = contract_multiplier(contract_multipliers, symbol)?;
    let native_signed_quantity = match plane {
        StreamPlane::Gate if side == PositionSide::OneWay => {
            Some(first_decimal(row, &["size"])? * multiplier)
        }
        StreamPlane::CrossEx
            if side == PositionSide::OneWay
                && row
                    .get("position_side")
                    .and_then(Value::as_str)
                    .is_some_and(|value| value.eq_ignore_ascii_case("single")) =>
        {
            first_optional_decimal(row, &["position_qty"])
        }
        _ => None,
    };
    let quantity = native_signed_quantity
        .unwrap_or(
            first_decimal(row, &["position_qty", "size", "qty", "position_amt"])? * multiplier,
        )
        .abs();
    let normalized = AccountPosition {
        risk_metrics: Vec::new(),
        net_side: None,
        key: PositionKey {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            side,
        },
        quantity,
        entry_price: first_optional_decimal(row, &["entry_price", "avg_price"]),
        liquidation_price: first_optional_decimal(row, &["liq_price", "liquidation_price"]),
        leverage: first_optional_decimal(row, &["leverage"]),
        source_version: first_u64(row, &["update_id", "time_ms"]),
        observed_at_ns,
        source: "Gate private WS position".into(),
    };
    events.push(if let Some(signed_quantity) = native_signed_quantity {
        AccountEvent::Position(normalized.with_net_quantity(signed_quantity))
    } else {
        AccountEvent::Position(normalized)
    });
    Ok(())
}

fn parse_balance(
    row: &Value,
    request: &AccountSnapshotRequest,
    plane: StreamPlane,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let asset = first_text(row, &["currency", "coin", "asset"])?;
    let exchange = (plane == StreamPlane::CrossEx)
        .then(|| first_text(row, &["exchange_type"]))
        .transpose()?;
    let available = first_decimal(row, &["available", "available_balance", "balance"])?;
    let total = first_optional_decimal(row, &["total", "equity", "balance"]).unwrap_or(available);
    let version = first_u64(row, &["time_ms", "update_time", "uTime"]);
    events.push(AccountEvent::Balance(AccountBalance {
        key: BalanceKey {
            account: request.account.clone(),
            market_type,
            asset: exchange.map_or_else(|| asset.into(), |exchange| format!("{exchange}:{asset}")),
        },
        total,
        available,
        source_version: version,
        observed_at_ns,
        source: "Gate private WS balance".into(),
    }));
    if matches!(market_type, MarketType::Spot | MarketType::CrossMargin) {
        for item in request.instruments.iter().filter(|item| {
            if let Some(exchange) = exchange {
                parse_cross_ex_symbol(&item.key.instrument).is_some_and(|parts| {
                    parts.business == CrossExBusiness::Spot
                        && parts.exchange == exchange
                        && parts.base.eq_ignore_ascii_case(asset)
                })
            } else {
                item.base_asset.eq_ignore_ascii_case(asset)
            }
        }) {
            events.push(AccountEvent::Position(AccountPosition {
                risk_metrics: Vec::new(),
                net_side: None,
                key: PositionKey {
                    account: request.account.clone(),
                    market_type,
                    instrument: item.key.instrument.clone(),
                    side: PositionSide::OneWay,
                },
                quantity: total,
                entry_price: None,
                liquidation_price: None,
                leverage: None,
                source_version: version,
                observed_at_ns,
                source: "Gate private WS balance".into(),
            }));
        }
    }
    Ok(())
}

fn sign(
    credentials: &GateCredentials,
    channel: &str,
    event: &str,
    time: u64,
) -> Result<String, AccountDataError> {
    let mut mac = HmacSha512::new_from_slice(credentials.api_secret().as_bytes())
        .map_err(|_| AccountDataError::Authentication("invalid HMAC secret".into()))?;
    mac.update(format!("channel={channel}&event={event}&time={time}").as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}
fn validate(
    request: &AccountSnapshotRequest,
    plane: StreamPlane,
    market_type: MarketType,
) -> Result<(), AccountDataError> {
    let venue = if plane == StreamPlane::Gate {
        Venue::Gate
    } else {
        Venue::GateCrossEx
    };
    if request.account.venue != venue
        || request
            .instruments
            .iter()
            .any(|item| item.key.market_type != market_type)
    {
        Err(AccountDataError::InvalidRequest(
            "Gate private stream request does not match product adapter".into(),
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
fn first_text<'a>(value: &'a Value, fields: &[&str]) -> Result<&'a str, AccountDataError> {
    first_optional_text(value, fields).ok_or_else(|| {
        AccountDataError::Transport(format!("missing Gate private field {fields:?}"))
    })
}
fn first_optional_text<'a>(value: &'a Value, fields: &[&str]) -> Option<&'a str> {
    fields.iter().find_map(|field| optional_text(value, field))
}
/// Gate USDT 合约私有流的 `size`/`left` 都是张数；只有 `run_futures` 传入目录乘数，
/// 现货、全仓杠杆和 `CrossEx` 原生字段已是基础币数量，按 1 处理。
fn contract_multiplier(
    contract_multipliers: Option<&HashMap<String, Decimal>>,
    symbol: &str,
) -> Result<Decimal, AccountDataError> {
    contract_multipliers.map_or(Ok(Decimal::ONE), |multipliers| {
        multipliers.get(symbol).copied().ok_or_else(|| {
            AccountDataError::InvalidRequest(format!(
                "Gate Futures WS instrument {symbol} has no catalog quanto multiplier"
            ))
        })
    })
}

fn optional_text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}
fn first_decimal(value: &Value, fields: &[&'static str]) -> Result<Decimal, AccountDataError> {
    Ok(crate::shared::private::required_decimal(value, fields)?)
}
fn first_optional_decimal(value: &Value, fields: &[&str]) -> Option<Decimal> {
    fields.iter().find_map(|field| {
        value.get(field).and_then(|value| {
            value
                .as_str()
                .and_then(|value| value.parse().ok())
                .or_else(|| value.as_i64().map(Decimal::from))
        })
    })
}
fn value_string(value: Option<&Value>) -> Option<String> {
    value.and_then(|value| {
        value
            .as_str()
            .map(str::to_owned)
            .or_else(|| value.as_u64().map(|value| value.to_string()))
            .or_else(|| value.as_i64().map(|value| value.to_string()))
    })
}
fn first_u64(value: &Value, fields: &[&str]) -> Option<u64> {
    fields.iter().find_map(|field| u64_field(value, field))
}
fn u64_field(value: &Value, field: &str) -> Option<u64> {
    value.get(field).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
    })
}
fn unix_seconds() -> Result<u64, AccountDataError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| AccountDataError::Transport(error.to_string()))
        .map(|duration| duration.as_secs())
}
fn unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}
fn millis_to_nanos(value: u64) -> i64 {
    i64::try_from(value.saturating_mul(1_000_000)).unwrap_or(i64::MAX)
}
fn transport(error: impl std::fmt::Display) -> AccountDataError {
    AccountDataError::Transport(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope};
    fn request() -> AccountSnapshotRequest {
        let mut request =
            arb_adapter_testkit::account_snapshot_request(Venue::Gate, MarketType::Futures);
        request.account.account_id = "main".into();
        request.instruments[0].key.instrument = "BTC_USDT".into();
        request
    }

    /// 没有受管币对的账户仍要同步余额：空品种列表不能让私有流反复被拒并重连。
    #[test]
    fn private_spot_event_uses_base_remaining_and_reports_invalid_data() {
        use arb_domain::data_anomaly::DataErrorKind;

        for (row, expected) in [
            (json!({"amount":"2"}), DataErrorKind::Missing),
            (
                json!({"amount":"2", "left":"unknown"}),
                DataErrorKind::Unparseable,
            ),
            (
                json!({"amount":"2", "left":"3"}),
                DataErrorKind::Implausible,
            ),
        ] {
            let error =
                gate_order_quantities(&row, StreamPlane::Gate, MarketType::Spot).unwrap_err();
            assert_eq!(error.data_anomaly(), Some((expected, "left")));
        }
    }

    #[test]
    fn accepts_an_account_without_managed_instruments() {
        let mut empty = request();
        empty.instruments.clear();
        for market_type in [MarketType::Spot, MarketType::Futures] {
            validate(&empty, StreamPlane::Gate, market_type).unwrap();
        }
    }

    fn cross_spot_request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::GateCrossEx,
                account_id: "main".into(),
            },
            instruments: vec![
                AccountInstrument {
                    key: AccountInstrumentKey {
                        market_type: MarketType::Spot,
                        instrument: "BINANCE_SPOT_BTC_USDT".into(),
                    },
                    base_asset: "BTC".into(),
                    quote_asset: "USDT".into(),
                    settle_asset: Some("USDT".into()),
                },
                AccountInstrument {
                    key: AccountInstrumentKey {
                        market_type: MarketType::Spot,
                        instrument: "OKX_SPOT_BTC_USDT".into(),
                    },
                    base_asset: "BTC".into(),
                    quote_asset: "USDT".into(),
                    settle_asset: Some("USDT".into()),
                },
            ],
        }
    }

    fn spot_request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Gate,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "BTC_USDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        }
    }
    #[test]
    fn parses_liquidation_order_and_fill() {
        let order = parse(&json!({"channel":"futures.orders","event":"update","result":[{"id":42,"contract":"BTC_USDT","size":2,"left":1,"fill_price":"100","status":"open","is_liq":true,"update_id":2}]}), &request(), StreamPlane::Gate, MarketType::Futures).unwrap();
        assert!(
            matches!(&order[0], AccountEvent::Order(order) if order.status == OrderStatus::PartiallyFilled && order.cause == AccountOrderCause::Liquidation)
        );
        let fill = parse(&json!({"channel":"futures.usertrades","event":"update","result":[{"id":7,"order_id":42,"contract":"BTC_USDT","size":-1,"price":"100","fee":"0.1","fee_currency":"USDT","create_time_ms":10}]}), &request(), StreamPlane::Gate, MarketType::Futures).unwrap();
        assert!(matches!(
            &fill[0],
            AccountEvent::Fill(fill) if fill.fee == Some(Decimal::new(-1, 1))
        ));
    }

    #[test]
    fn gate_futures_orders_fills_and_dual_positions_scale_contracts_to_base_quantity() {
        // 线上 PTB_USDT 每张 100 币：私有流的张数必须与 REST 快照/历史按同一乘数换算。
        let multipliers = HashMap::from([(String::from("BTC_USDT"), Decimal::from(100))]);
        let parse_scaled = |value: Value| {
            parse_with_multipliers(
                &value,
                &request(),
                StreamPlane::Gate,
                MarketType::Futures,
                Some(&multipliers),
            )
            .unwrap()
        };
        let order = parse_scaled(
            json!({"channel":"futures.orders","event":"update","result":[{"id":42,"contract":"BTC_USDT","size":2,"left":1,"fill_price":"100","status":"open","update_id":2}]}),
        );
        assert!(matches!(
            &order[0],
            AccountEvent::Order(order)
                if order.requested_quantity == Decimal::from(200)
                    && order.filled_quantity == Decimal::from(100)
        ));
        let trade = json!({"id":7,"order_id":42,"contract":"BTC_USDT","size":-1,"price":"100","fee":"0.1","role":"taker","text":"t-abc","create_time":10.5,"create_time_ms":10500});
        let fill = parse_scaled(
            json!({"channel":"futures.usertrades","event":"update","result":[trade.clone()]}),
        );
        let AccountEvent::Fill(fill) = &fill[0] else {
            panic!("expected fill");
        };
        let rest = futures_trade_fill(
            &trade,
            request().account,
            MarketType::Futures,
            "BTC_USDT".into(),
            Decimal::from(100),
            fill.timestamp_ns,
            "Gate private WS usertrades",
        )
        .unwrap();
        assert_eq!(fill, &rest);
        assert_eq!(fill.signed_quantity, Decimal::from(-100));
        assert_eq!(fill.fee_asset.as_deref(), Some("USDT"));
        let position = parse_scaled(
            json!({"channel":"futures.positions","event":"update","result":[{"contract":"BTC_USDT","mode":"dual_long","size":"127"}]}),
        );
        assert!(matches!(
            &position[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::Long
                    && position.quantity == Decimal::from(12_700)
        ));
    }

    #[test]
    fn gate_hedged_short_position_keeps_positive_magnitude() {
        let events = parse(
            &json!({"channel":"futures.positions","event":"update","result":[{"contract":"BTC_USDT","mode":"dual_short","size":"-2"}]}),
            &request(),
            StreamPlane::Gate,
            MarketType::Futures,
        )
        .unwrap();
        assert!(matches!(
            &events[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::Short
                    && position.quantity == Decimal::from(2)
                    && position.net_side.is_none()
        ));
    }

    #[test]
    fn gate_one_way_position_scales_native_signed_size_and_preserves_direction() {
        let multipliers = HashMap::from([(String::from("BTC_USDT"), Decimal::new(5, 1))]);
        let events = parse_with_multipliers(
            &json!({"channel":"futures.positions","event":"update","result":[{"contract":"BTC_USDT","mode":"single","size":"-2"}]}),
            &request(),
            StreamPlane::Gate,
            MarketType::Futures,
            Some(&multipliers),
        )
        .unwrap();
        assert!(matches!(
            &events[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::OneWay
                    && position.quantity == Decimal::ONE
                    && position.net_side == Some(OrderSide::Sell)
        ));
    }

    #[test]
    fn cross_ex_one_way_position_preserves_native_signed_position_quantity() {
        let events = parse(
            &json!({"channel":"futures.positions","event":"update","payload":[{"contract":"BTC_USDT","position_side":"SINGLE","position_qty":"-2"}]}),
            &AccountSnapshotRequest {
                account: AccountScope {
                    venue: Venue::GateCrossEx,
                    account_id: "main".into(),
                },
                instruments: vec![AccountInstrument {
                    key: AccountInstrumentKey {
                        market_type: MarketType::Futures,
                        instrument: "BTC_USDT".into(),
                    },
                    base_asset: "BTC".into(),
                    quote_asset: "USDT".into(),
                    settle_asset: Some("USDT".into()),
                }],
            },
            StreamPlane::CrossEx,
            MarketType::Futures,
        )
        .unwrap();
        assert!(matches!(
            &events[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::OneWay
                    && position.quantity == Decimal::from(2)
                    && position.net_side == Some(OrderSide::Sell)
        ));
    }

    #[test]
    fn cross_spot_asset_update_only_changes_matching_exchange_leg() {
        let events = parse(
            &json!({
                "channel":"asset",
                "payload":{"exchange_type":"BINANCE","coin":"BTC","balance":"2","available_balance":"1.5","update_time":9}
            }),
            &cross_spot_request(),
            StreamPlane::CrossEx,
            MarketType::Spot,
        )
        .unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            AccountEvent::Balance(balance) if balance.key.asset == "BINANCE:BTC"
        ));
        assert!(matches!(
            &events[1],
            AccountEvent::Position(position)
                if position.key.instrument == "BINANCE_SPOT_BTC_USDT"
                    && position.quantity == Decimal::from(2)
        ));
    }

    #[test]
    fn spot_funding_balance_update_keeps_balance_and_position_without_synthetic_funding() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Gate,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "BTC_USDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        };
        let events = parse(
            &json!({"channel":"spot.balances","event":"update","result":[{"currency":"BTC","balance":"2","available_balance":"1.5","type":"funding","contract":"BTC_USDT","change":"0.1","time_ms":9}]}),
            &request,
            StreamPlane::Gate,
            MarketType::Spot,
        )
        .unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            AccountEvent::Balance(balance)
                if balance.total == Decimal::from(2)
                    && balance.available == Decimal::new(15, 1)
        ));
        assert!(matches!(
            &events[1],
            AccountEvent::Position(position)
                if position.key.instrument == "BTC_USDT"
                    && position.quantity == Decimal::from(2)
        ));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AccountEvent::Funding(_)))
        );
    }

    #[test]
    fn spot_market_buy_order_uses_explicit_base_fill_and_ignores_quote_left() {
        let events = parse(
            &json!({
                "channel": "spot.orders",
                "event": "update",
                "result": [{
                    "id": "42",
                    "currency_pair": "BTC_USDT",
                    "type": "market",
                    "side": "buy",
                    "amount": "70",
                    "left": "0.143511",
                    "filled_amount": "0.00299",
                    "status": "closed",
                    "finish_as": "filled"
                }]
            }),
            &spot_request(),
            StreamPlane::Gate,
            MarketType::Spot,
        )
        .unwrap();
        assert!(matches!(
            &events[0],
            AccountEvent::Order(order)
                if order.status == OrderStatus::Filled
                    && order.requested_quantity == Decimal::new(299, 5)
                    && order.filled_quantity == Decimal::new(299, 5)
        ));
    }

    #[test]
    fn spot_market_buy_order_without_base_fill_is_skipped() {
        let events = parse(
            &json!({
                "channel": "spot.orders",
                "event": "update",
                "result": [{
                    "id": "42",
                    "currency_pair": "BTC_USDT",
                    "type": "market",
                    "side": "buy",
                    "amount": "70",
                    "left": "0",
                    "status": "closed",
                    "finish_as": "filled"
                }]
            }),
            &spot_request(),
            StreamPlane::Gate,
            MarketType::Spot,
        )
        .unwrap();
        assert!(events.is_empty());
    }
}
