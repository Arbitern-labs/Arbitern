//! Binance 账户同步共用的私有 WebSocket 会话与事件解析实现。
//!
//! 本模块接收产品私有流配置、取消令牌和事件接收器，维护 ListenKey/签名订阅并输出统一账户事件；
//! 衍生品 `OneWay` 仓位保留原生 `pa` 符号；各市场的快照端点、订单 REST 和运行时重连监督仍由产品模块或上层负责。

use crate::account::usdm_futures::protocol;
use crate::shared::private::{
    BinanceCredentials, local_client_order_id, sign, unix_millis, unix_nanos,
};
use adapter_polling::websocket::send as send_ws;
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    AccountBalance, AccountEvent, AccountInstrument, AccountOrderCause, AccountOrderKey,
    AccountOrderUpdate, AccountPosition, AccountRisk, AccountSnapshotRequest,
    AccountSnapshotRequest as SnapshotRequest, BalanceKey, LiquidityRole, MarketType, OrderSide,
    OrderStatus, PositionKey, PositionSide, TradeFill,
};
use arb_ports::{AccountDataError, AccountEventSink};
use futures_util::{SinkExt, StreamExt};
use reqwest::StatusCode;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::time;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;
use url::form_urlencoded;

/// Which Binance private stream wire format is used by a product.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum BinancePrivateKind {
    Spot,
    CrossMargin,
    UsdmFutures,
}

/// Product-specific endpoints. The profile contains no account state and can be shared by
/// adapters; each call to [`run_binance_private_stream`] creates a fresh listen-key session.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BinancePrivateProfile {
    pub(crate) kind: BinancePrivateKind,
    pub(crate) rest_base: &'static str,
    pub(crate) listen_key_path: &'static str,
    pub(crate) websocket_base: &'static str,
    pub(crate) portfolio_margin: bool,
}

const LISTEN_KEY_KEEPALIVE_INTERVAL: Duration = Duration::from_mins(25);
const PRIVATE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Opens exactly one authenticated Binance private WebSocket session.
///
/// Reconnect policy belongs to `AccountSupervisor`. This function only creates a listen key,
/// renews it while the one WebSocket is alive, and returns every transport/protocol failure to the
/// supervisor. All waits, including listen-key HTTP calls, can be interrupted by `shutdown`.
pub(crate) async fn run_binance_private_stream(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    profile: BinancePrivateProfile,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    let listen_key = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = create_listen_key(client, credentials, profile) => result?,
    };
    let websocket_url = format!("{}{listen_key}", profile.websocket_base);
    let connect = time::timeout(PRIVATE_CONNECT_TIMEOUT, connect_async(websocket_url));
    let (socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => {
            match result {
                Ok(Ok(connection)) => connection,
                Ok(Err(_)) => return Err(private_transport("Binance private stream connection failed")),
                Err(_) => return Err(private_transport("Binance private stream connection timed out")),
            }
        }
    };

    let (mut writer, mut reader) = socket.split();
    let mut keepalive = time::interval(LISTEN_KEY_KEEPALIVE_INTERVAL);
    // The first interval tick is immediate. A newly created key does not need an immediate PUT;
    // consuming this tick keeps renewal at a predictable 25-minute cadence.
    keepalive.tick().await;

    let idle = time::sleep(Duration::from_secs(600));
    tokio::pin!(idle);
    loop {
        tokio::select! {
            () = &mut idle => return Err(private_transport("Binance private WS idle timed out")),
            () = shutdown.cancelled() => {
                let _ = time::timeout(Duration::from_secs(1), writer.send(Message::Close(None))).await;
                return Ok(());
            }
            _ = keepalive.tick() => {
                tokio::select! {
                    () = shutdown.cancelled() => {
                        let _ = time::timeout(Duration::from_secs(1), writer.send(Message::Close(None))).await;
                        return Ok(());
                    }
                    result = keepalive_listen_key(client, credentials, profile, &listen_key) => result?,
                }
            }
            message = reader.next() => {
                idle.as_mut().reset(time::Instant::now() + Duration::from_secs(600));
                let Some(message) = message else {
                    return Err(AccountDataError::UnexpectedStreamEnd);
                };
                let message = message
                    .map_err(|_| private_transport("Binance private stream read failed"))?;
                match message {
                    Message::Text(text) => {
                        dispatch_private_message(
                            text.as_ref(),
                            &request,
                            profile,
                            &sink,
                            &shutdown,
                        ).await?;
                    }
                    Message::Binary(bytes) => {
                        let text = std::str::from_utf8(bytes.as_ref())
                            .map_err(|_| private_transport("Binance private stream sent invalid UTF-8"))?;
                        dispatch_private_message(text, &request, profile, &sink, &shutdown).await?;
                    }
                    Message::Ping(payload) => {
                        tokio::select! {
                            () = shutdown.cancelled() => return Ok(()),
                            result = send_ws(&mut writer, Message::Pong(payload)) => result
                                .map_err(|_| private_transport("Binance private stream pong failed"))?,
                        }
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                    Message::Close(_) => {
                        return Err(private_transport("Binance private stream closed by server"));
                    }
                }
            }
        }
    }
}

/// Opens Binance Spot's signed WebSocket API user-data subscription used by `arbitern`.
///
/// Binance Spot no longer shares the futures/margin `ListenKey` transport. The subscription request
/// is signed in-memory and only normalized account events leave this Adapter boundary.
pub(crate) async fn run_binance_spot_private_stream(
    credentials: &BinanceCredentials,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    let profile = BinancePrivateProfile {
        kind: BinancePrivateKind::Spot,
        rest_base: "https://api.binance.com",
        listen_key_path: "",
        websocket_base: "wss://ws-api.binance.com:443/ws-api/v3",
        portfolio_margin: false,
    };
    let connect = time::timeout(
        PRIVATE_CONNECT_TIMEOUT,
        connect_async(profile.websocket_base),
    );
    let (socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => match result {
            Ok(Ok(connection)) => connection,
            Ok(Err(_)) => return Err(private_transport("Binance Spot private stream connection failed")),
            Err(_) => return Err(private_transport("Binance Spot private stream connection timed out")),
        },
    };
    let (mut writer, mut reader) = socket.split();
    let timestamp = unix_millis().map_err(AccountDataError::Authentication)?;
    let subscription = spot_ws_api_subscription(credentials, timestamp)?;
    tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = send_ws(&mut writer, Message::Text(subscription.to_string().into())) => {
            result.map_err(|_| private_transport("Binance Spot private subscription failed"))?;
        }
    }

    let idle = time::sleep(Duration::from_secs(600));
    tokio::pin!(idle);
    loop {
        tokio::select! {
            () = &mut idle => return Err(private_transport("Binance private WS idle timed out")),
            () = shutdown.cancelled() => {
                let _ = time::timeout(Duration::from_secs(1), writer.send(Message::Close(None))).await;
                return Ok(());
            }
            message = reader.next() => {
                idle.as_mut().reset(time::Instant::now() + Duration::from_secs(600));
                let Some(message) = message else {
                    return Err(AccountDataError::UnexpectedStreamEnd);
                };
                let message = message
                    .map_err(|_| private_transport("Binance Spot private stream read failed"))?;
                match message {
                    Message::Text(text) => {
                        dispatch_spot_ws_api_message(text.as_ref(), &request, profile, &sink, &shutdown).await?;
                    }
                    Message::Binary(bytes) => {
                        let text = std::str::from_utf8(bytes.as_ref())
                            .map_err(|_| private_transport("Binance Spot private stream sent invalid UTF-8"))?;
                        dispatch_spot_ws_api_message(text, &request, profile, &sink, &shutdown).await?;
                    }
                    Message::Ping(payload) => {
                        tokio::select! {
                            () = shutdown.cancelled() => return Ok(()),
                            result = send_ws(&mut writer, Message::Pong(payload)) => result
                                .map_err(|_| private_transport("Binance Spot private stream pong failed"))?,
                        }
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                    Message::Close(_) => {
                        return Err(private_transport("Binance Spot private stream closed by server"));
                    }
                }
            }
        }
    }
}

fn spot_ws_api_subscription(
    credentials: &BinanceCredentials,
    timestamp: u64,
) -> Result<Value, AccountDataError> {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("apiKey", credentials.api_key());
    serializer.append_pair("timestamp", &timestamp.to_string());
    let signature = sign(credentials.api_secret(), &serializer.finish())
        .map_err(AccountDataError::Authentication)?;
    Ok(serde_json::json!({
        "id": format!("arbitern-{timestamp}"),
        "method": "userDataStream.subscribe.signature",
        "params": {
            "apiKey": credentials.api_key(),
            "timestamp": timestamp,
            "signature": signature,
        }
    }))
}

async fn dispatch_spot_ws_api_message(
    text: &str,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
    sink: &Arc<dyn AccountEventSink>,
    shutdown: &CancellationToken,
) -> Result<(), AccountDataError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|_| parse_error(DataParseError::unparseable("response")))?;
    let Some(message) = parse_spot_ws_api_value(&value, request, profile)? else {
        return Ok(());
    };
    dispatch_private_result(message, sink, shutdown).await
}

fn parse_spot_ws_api_value(
    value: &Value,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
) -> Result<Option<PrivateMessage>, AccountDataError> {
    if let Some(status_value) = value.get("status") {
        let status = status_value
            .as_u64()
            .ok_or_else(|| parse_error(DataParseError::unparseable("status")))?;
        if status == 200 {
            return Ok(None);
        }
        let error = value.get("error").unwrap_or(value);
        return Err(AccountDataError::Rejected {
            status: u16::try_from(status)
                .map_err(|_| parse_error(DataParseError::implausible("status")))?,
            code: error.get("code").map_or_else(String::new, Value::to_string),
            message: "Binance Spot private subscription was rejected".into(),
        });
    }
    let event = value.get("event").unwrap_or(value);
    parse_private_value(event, request, profile).map(Some)
}

async fn dispatch_private_message(
    text: &str,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
    sink: &Arc<dyn AccountEventSink>,
    shutdown: &CancellationToken,
) -> Result<(), AccountDataError> {
    dispatch_private_result(
        parse_private_message(text, request, profile)?,
        sink,
        shutdown,
    )
    .await
}

async fn dispatch_private_result(
    message: PrivateMessage,
    sink: &Arc<dyn AccountEventSink>,
    shutdown: &CancellationToken,
) -> Result<(), AccountDataError> {
    match message {
        PrivateMessage::ListenKeyExpired => {
            Err(private_transport("Binance private listen key expired"))
        }
        PrivateMessage::Events(events) => {
            for event in events {
                tokio::select! {
                    () = shutdown.cancelled() => return Ok(()),
                    result = sink.apply_account_event(event) => result?,
                }
            }
            Ok(())
        }
    }
}

async fn create_listen_key(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    profile: BinancePrivateProfile,
) -> Result<String, AccountDataError> {
    let response = client
        .post(format!("{}{}", profile.rest_base, profile.listen_key_path))
        .header("X-MBX-APIKEY", credentials.api_key().to_owned())
        .send()
        .await
        .map_err(|_| private_transport("Binance private listen-key request failed"))?;
    let status = response.status();
    let value: Value = response
        .json()
        .await
        .map_err(|_| parse_error(DataParseError::unparseable("response")))?;
    if !status.is_success() || value.get("code").is_some() {
        return Err(private_rejected(status, &value));
    }
    value
        .get("listenKey")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| parse_error(DataParseError::missing("listenKey")))
}

async fn keepalive_listen_key(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    profile: BinancePrivateProfile,
    listen_key: &str,
) -> Result<(), AccountDataError> {
    let query = {
        let mut serializer = form_urlencoded::Serializer::new(String::new());
        serializer.append_pair("listenKey", listen_key);
        serializer.finish()
    };
    let response = client
        .put(format!(
            "{}{}?{}",
            profile.rest_base, profile.listen_key_path, query
        ))
        .header("X-MBX-APIKEY", credentials.api_key().to_owned())
        .send()
        .await
        .map_err(|_| private_transport("Binance private listen-key renewal failed"))?;
    let status = response.status();
    let value: Value = response
        .json()
        .await
        .map_err(|_| parse_error(DataParseError::unparseable("response")))?;
    if !status.is_success() || value.get("code").is_some() {
        return Err(private_rejected(status, &value));
    }
    Ok(())
}

fn private_transport(message: &'static str) -> AccountDataError {
    AccountDataError::Transport(message.into())
}

fn parse_error(error: DataParseError) -> AccountDataError {
    AccountDataError::from(error)
}

fn private_rejected(status: StatusCode, value: &Value) -> AccountDataError {
    let code = value
        .get("code")
        .and_then(Value::as_i64)
        .map_or_else(String::new, |code| code.to_string());
    AccountDataError::Rejected {
        status: status.as_u16(),
        code,
        message: if status == StatusCode::UNAUTHORIZED {
            "Binance private stream authentication failed".into()
        } else {
            "Binance private stream endpoint rejected request".into()
        },
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum PrivateMessage {
    Events(Vec<AccountEvent>),
    ListenKeyExpired,
}

/// Parses one direct (non-combined) Binance user-data payload. It deliberately receives the
/// catalog-backed request so symbols and wallet balances cannot be guessed into another product.
pub(crate) fn parse_private_message(
    text: &str,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
) -> Result<PrivateMessage, AccountDataError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|_| parse_error(DataParseError::unparseable("response")))?;
    parse_private_value(&value, request, profile)
}

fn parse_private_value(
    value: &Value,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
) -> Result<PrivateMessage, AccountDataError> {
    let event = value.get("e").and_then(Value::as_str).ok_or_else(|| {
        if value.get("code").is_some() {
            private_transport("Binance private stream control message was rejected")
        } else {
            parse_error(DataParseError::missing("event"))
        }
    })?;
    if event == "listenKeyExpired" {
        return Ok(PrivateMessage::ListenKeyExpired);
    }

    if profile.portfolio_margin {
        match (profile.kind, value.get("fs").and_then(Value::as_str)) {
            (BinancePrivateKind::CrossMargin, Some("UM"))
            | (BinancePrivateKind::UsdmFutures, Some("CM")) => {
                return Ok(PrivateMessage::Events(Vec::new()));
            }
            _ => {}
        }
    }

    let events = match profile.kind {
        BinancePrivateKind::Spot | BinancePrivateKind::CrossMargin => {
            parse_cash_event(event, value, request, profile)?
        }
        BinancePrivateKind::UsdmFutures => parse_derivatives_event(event, value, request, profile)?,
    };
    Ok(PrivateMessage::Events(events))
}

fn parse_cash_event(
    event: &str,
    value: &Value,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    match event {
        "outboundAccountPosition" => parse_cash_balances(value, request, profile),
        "executionReport" => parse_order_event(value, request, profile, None),
        // Deposits/withdrawals are deltas, not authoritative balances. The next outbound account
        // position frame or REST snapshot supplies the total and available values.
        // Deltas and warnings do not carry an authoritative total or stable venue order id.
        // Liquidation and ADL orders are represented by execution reports with an explicit cause.
        "balanceUpdate"
        | "externalLockUpdate"
        | "MARGIN_CALL"
        | "accountUpdate"
        | "ACCOUNT_UPDATE"
        | "ORDER_TRADE_UPDATE"
        | "CONDITIONAL_ORDER_TRADE_UPDATE"
        | "ACCOUNT_CONFIG_UPDATE"
        | "TRADE_LITE"
        | "ALGO_UPDATE"
        | "POSITION_HISTORY_UPDATE"
        | "openOrderLoss"
        | "riskLevelChange"
        | "liabilityChange" => Ok(Vec::new()),
        "eventStreamTerminated" => Err(private_transport("Binance private stream terminated")),
        _ => Err(parse_error(DataParseError::unparseable("event"))),
    }
}

fn parse_cash_balances(
    value: &Value,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let rows = array_field(value, "B")?;
    let observed_at_ns = required_event_timestamp_ns(value)?;
    let source_version = optional_u64(value, "u")?.or(optional_u64(value, "E")?);
    let market_type = balance_market_type(request, profile.kind)?;
    let mut events = Vec::with_capacity(rows.len() * 2);
    for row in rows {
        let asset = required_text(row, "a")?;
        let free = required_decimal(row, "f")?;
        let locked = required_decimal(row, "l")?;
        let total = free + locked;
        let source = format!("Binance {market_type:?} outboundAccountPosition");
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: asset.to_owned(),
            },
            total,
            available: free,
            source_version,
            observed_at_ns,
            source: source.clone(),
        }));
        for instrument in request
            .instruments
            .iter()
            .filter(|instrument| instrument.base_asset.eq_ignore_ascii_case(asset))
        {
            events.push(AccountEvent::Position(cash_position(
                request,
                instrument,
                total,
                source_version,
                observed_at_ns,
                &source,
            )));
        }
    }
    Ok(events)
}

fn cash_position(
    request: &AccountSnapshotRequest,
    instrument: &AccountInstrument,
    quantity: Decimal,
    source_version: Option<u64>,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    AccountPosition {
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side: PositionSide::OneWay,
        },
        risk_metrics: Vec::new(),
        net_side: None,
        quantity,
        entry_price: None,
        liquidation_price: None,
        leverage: None,
        source_version,
        observed_at_ns,
        source: source.into(),
    }
}

fn parse_derivatives_event(
    event: &str,
    value: &Value,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    match event {
        "ACCOUNT_UPDATE" => parse_account_update(value, request, profile),
        "riskLevelChange" => parse_portfolio_margin_risk(value, request, profile),
        "ORDER_TRADE_UPDATE" | "CONDITIONAL_ORDER_TRADE_UPDATE" => {
            let order = value
                .get("o")
                .ok_or_else(|| parse_error(DataParseError::missing("order")))?;
            parse_order_event(order, request, profile, Some(value))
        }
        // Position mode/leverage changes do not carry an account fact understood by the current
        // domain model. The next account update/snapshot is authoritative.
        "ACCOUNT_CONFIG_UPDATE"
        | "listenKeyExpired"
        | "MARGIN_CALL"
        | "outboundAccountPosition"
        | "executionReport"
        | "balanceUpdate"
        | "liabilityChange"
        | "openOrderLoss"
        | "TRADE_LITE"
        | "ALGO_UPDATE"
        | "POSITION_HISTORY_UPDATE" => Ok(Vec::new()),
        _ => Err(parse_error(DataParseError::unparseable("event"))),
    }
}

fn parse_portfolio_margin_risk(
    value: &Value,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    if !profile.portfolio_margin || profile.kind != BinancePrivateKind::UsdmFutures {
        return Ok(Vec::new());
    }
    let observed_at_ns = required_event_timestamp_ns(value)?;
    let metrics = protocol::account_equity_to_maintenance_metric(
        value,
        "u",
        observed_at_ns,
        "Binance Portfolio Margin private riskLevelChange u",
    );
    if metrics.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec![AccountEvent::Risk(AccountRisk {
        account: request.account.clone(),
        market_type: MarketType::UsdmFutures,
        liquidation_probability: None,
        risk_metrics: metrics,
        source_version: optional_u64(value, "E")?.or(optional_u64(value, "T")?),
        observed_at_ns,
        source: "Binance Portfolio Margin private riskLevelChange".into(),
    })])
}

fn parse_account_update(
    value: &Value,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let account = value
        .get("a")
        .filter(|value| value.is_object())
        .ok_or_else(|| parse_error(DataParseError::missing("account")))?;
    let observed_at_ns = required_event_timestamp_ns(value)?;
    let source_version = optional_u64(value, "E")?.or(optional_u64(value, "T")?);
    let market_type = balance_market_type(request, profile.kind)?;
    let source = format!("Binance {market_type:?} ACCOUNT_UPDATE");
    let balance_rows =
        if profile.portfolio_margin && profile.kind == BinancePrivateKind::UsdmFutures {
            // arbitern keeps Portfolio Margin wallet equity on the account.equity control path. The UM
            // product stream therefore contributes positions/fills only and must not project the
            // unified ACCOUNT_UPDATE wallet into a USDⓈ-M product balance.
            &[]
        } else {
            // Binance omits unchanged legs from ACCOUNT_UPDATE. Missing B therefore means this
            // frame has no balance delta; a present but malformed array is still an anomaly.
            optional_array_field(account, "B")?
        };
    // Position-only ACCOUNT_UPDATE frames are also valid sparse updates.
    let position_rows = optional_array_field(account, "P")?;
    let mut events = Vec::with_capacity(balance_rows.len() + position_rows.len());

    for row in balance_rows {
        let asset = required_text(row, "a")?;
        let total = required_decimal(row, "wb")?;
        let available = required_decimal(row, "cw")?;
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: asset.to_owned(),
            },
            total,
            available,
            source_version,
            observed_at_ns,
            source: source.clone(),
        }));
    }

    for row in position_rows {
        let symbol = required_text(row, "s")?;
        let Some(instrument) = find_instrument(request, symbol) else {
            continue;
        };
        let side = parse_position_side(row.get("ps").and_then(Value::as_str))?;
        let signed_quantity = required_decimal(row, "pa")?;
        let mut position = AccountPosition {
            key: PositionKey {
                account: request.account.clone(),
                market_type: instrument.key.market_type,
                instrument: instrument.key.instrument.clone(),
                side,
            },
            risk_metrics: Vec::new(),
            net_side: None,
            quantity: signed_quantity.abs(),
            entry_price: optional_nonzero_decimal(row, "ep")?,
            liquidation_price: None,
            leverage: None,
            source_version,
            observed_at_ns,
            source: source.clone(),
        };
        position.risk_metrics = protocol::metrics_from_stream_row(
            &position,
            instrument,
            row,
            observed_at_ns,
            &source,
            profile
                .portfolio_margin
                .then_some(arb_domain::MarginMode::Portfolio),
        );
        events.push(AccountEvent::Position(if signed_quantity.is_zero() {
            position
        } else {
            position.with_net_quantity(signed_quantity)
        }));
    }

    Ok(events)
}

fn parse_order_event(
    value: &Value,
    request: &AccountSnapshotRequest,
    profile: BinancePrivateProfile,
    envelope: Option<&Value>,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let symbol = required_text(value, "s")?;
    let Some(instrument) = find_instrument(request, symbol) else {
        return Ok(Vec::new());
    };
    let venue_order_id = required_id(value, "i")?;
    let client_order_id = Some(local_client_order_id(&required_id(value, "c")?).to_owned());
    let cause = order_cause(client_order_id.as_deref());
    let side = parse_order_side(value.get("S").and_then(Value::as_str))?;
    let position_side = if matches!(
        profile.kind,
        BinancePrivateKind::Spot | BinancePrivateKind::CrossMargin
    ) {
        PositionSide::OneWay
    } else {
        parse_position_side(value.get("ps").and_then(Value::as_str))?
    };
    let status = parse_order_status(required_text(value, "X")?)?;
    let requested_quantity = nonnegative_decimal(value, "q")?;
    let filled_quantity = nonnegative_decimal(value, "z")?;
    let average_fill_price = average_fill_price(value, filled_quantity)?;
    let event_version = if let Some(envelope) = envelope {
        required_event_version(envelope)?
    } else {
        required_event_version(value)?
    };
    let observed_at_ns = millis_to_nanos_checked(event_version)?;
    let source = format!(
        "Binance {} private order",
        instrument.key.market_type.as_str()
    );
    let order = AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            venue_order_id: venue_order_id.clone(),
        },
        client_order_id: client_order_id.clone(),
        side,
        position_side,
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price,
        cause,
        reason: order_reason(value),
        source_version: Some(event_version),
        observed_at_ns,
        source: source.clone(),
    };
    let mut events = vec![AccountEvent::Order(order)];
    if value.get("x").and_then(Value::as_str) == Some("TRADE") {
        let quantity = nonnegative_decimal(value, "l")?;
        if !quantity.is_zero() {
            let price = positive_decimal(value, "L")?;
            let fill_id = required_id(value, "t")?;
            // Binance reports commission as a positive magnitude. The shared account contract uses
            // signed cash-flow semantics: a charged fee is negative and a rebate is positive.
            let fee = optional_decimal(value, "n")?.map(|value| -value);
            let fee_asset = optional_text(value, "N")?;
            events.push(AccountEvent::Fill(TradeFill {
                account: request.account.clone(),
                market_type: instrument.key.market_type,
                instrument: instrument.key.instrument.clone(),
                fill_id,
                venue_order_id,
                client_order_id,
                signed_quantity: match side {
                    OrderSide::Buy => quantity,
                    OrderSide::Sell => -quantity,
                },
                price,
                fee_asset,
                fee,
                liquidity: if value.get("m").and_then(Value::as_bool).unwrap_or(false) {
                    LiquidityRole::Maker
                } else {
                    LiquidityRole::Taker
                },
                cause,
                timestamp_ns: observed_at_ns,
                source,
            }));
        }
    }
    Ok(events)
}

fn average_fill_price(
    value: &Value,
    filled_quantity: Decimal,
) -> Result<Option<Decimal>, AccountDataError> {
    if let Some(price) = optional_nonzero_decimal(value, "ap")? {
        return Ok(Some(price));
    }
    if filled_quantity.is_zero() {
        return Ok(None);
    }
    let quote = optional_decimal(value, "Z")?;
    Ok(quote.and_then(|quote| (!quote.is_zero()).then_some(quote / filled_quantity)))
}

fn optional_decimal(
    value: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, AccountDataError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) if raw.is_empty() => Ok(None),
        Some(value) => value.as_str().and_then(|raw| raw.parse().ok()).map_or_else(
            || Err(parse_error(DataParseError::unparseable(field))),
            |value: Decimal| {
                if value.is_sign_negative() {
                    Err(parse_error(DataParseError::implausible(field)))
                } else {
                    Ok((!value.is_zero()).then_some(value))
                }
            },
        ),
    }
}

fn optional_nonzero_decimal(
    value: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, AccountDataError> {
    optional_decimal(value, field)
}

fn optional_text(value: &Value, field: &'static str) -> Result<Option<String>, AccountDataError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) if raw.trim().is_empty() => Ok(None),
        Some(value) => value
            .as_str()
            .map(ToOwned::to_owned)
            .filter(|value: &String| !value.trim().is_empty())
            .map(Some)
            .ok_or_else(|| parse_error(DataParseError::unparseable(field))),
    }
}

fn nonnegative_decimal(value: &Value, field: &'static str) -> Result<Decimal, AccountDataError> {
    let decimal = required_decimal(value, field)?;
    if decimal.is_sign_negative() {
        return Err(parse_error(DataParseError::implausible(field)));
    }
    Ok(decimal)
}

fn positive_decimal(value: &Value, field: &'static str) -> Result<Decimal, AccountDataError> {
    let decimal = nonnegative_decimal(value, field)?;
    if decimal.is_zero() {
        return Err(parse_error(DataParseError::implausible(field)));
    }
    Ok(decimal)
}

fn required_event_version(value: &Value) -> Result<u64, AccountDataError> {
    optional_u64(value, "E")?
        .or(optional_u64(value, "T")?)
        .ok_or_else(|| parse_error(DataParseError::missing("timestamp")))
}

fn required_event_timestamp_ns(value: &Value) -> Result<i64, AccountDataError> {
    millis_to_nanos_checked(required_event_version(value)?)
}

fn millis_to_nanos_checked(value: u64) -> Result<i64, AccountDataError> {
    let nanos = value
        .checked_mul(1_000_000)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| parse_error(DataParseError::implausible("timestamp")))?;
    let now = unix_nanos().map_err(AccountDataError::Transport)?;
    if nanos > now.saturating_add(86_400_000_000_000) {
        return Err(parse_error(DataParseError::implausible("timestamp")));
    }
    Ok(nanos)
}

fn optional_u64(value: &Value, field: &'static str) -> Result<Option<u64>, AccountDataError> {
    match value.get(field) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .map(Some)
            .ok_or_else(|| parse_error(DataParseError::unparseable(field))),
    }
}

fn order_cause(client_order_id: Option<&str>) -> AccountOrderCause {
    match client_order_id {
        Some(value) if value.starts_with("adl_autoclose") => AccountOrderCause::AutoDeleveraging,
        Some(value) if value.starts_with("autoclose-") => AccountOrderCause::Liquidation,
        _ => AccountOrderCause::Regular,
    }
}

fn order_reason(value: &Value) -> Option<String> {
    value
        .get("r")
        .and_then(Value::as_str)
        .filter(|reason| !reason.is_empty() && *reason != "NONE")
        .map(ToOwned::to_owned)
}

fn parse_order_side(value: Option<&str>) -> Result<OrderSide, AccountDataError> {
    match value {
        Some("BUY") => Ok(OrderSide::Buy),
        Some("SELL") => Ok(OrderSide::Sell),
        None => Err(parse_error(DataParseError::missing("side"))),
        Some(_) => Err(parse_error(DataParseError::unparseable("side"))),
    }
}

fn parse_position_side(value: Option<&str>) -> Result<PositionSide, AccountDataError> {
    match value {
        Some("BOTH") => Ok(PositionSide::OneWay),
        Some("LONG") => Ok(PositionSide::Long),
        Some("SHORT") => Ok(PositionSide::Short),
        None => Err(parse_error(DataParseError::missing("positionSide"))),
        Some(_) => Err(parse_error(DataParseError::unparseable("positionSide"))),
    }
}

fn parse_order_status(value: &str) -> Result<OrderStatus, AccountDataError> {
    match value {
        "NEW" | "PENDING_NEW" | "NEW_INSURANCE" => Ok(OrderStatus::Open),
        "PARTIALLY_FILLED" => Ok(OrderStatus::PartiallyFilled),
        "FILLED" => Ok(OrderStatus::Filled),
        "CANCELED" | "CANCELLED" | "TRADE_PREVENTION" => Ok(OrderStatus::Cancelled),
        "REJECTED" => Ok(OrderStatus::Rejected),
        "EXPIRED" | "EXPIRED_IN_MATCH" | "CALCULATED" => Ok(OrderStatus::Expired),
        _ => Err(parse_error(DataParseError::unparseable("status"))),
    }
}

fn balance_market_type(
    request: &SnapshotRequest,
    kind: BinancePrivateKind,
) -> Result<MarketType, AccountDataError> {
    request
        .instruments
        .first()
        .map(|instrument| instrument.key.market_type)
        .or(match kind {
            BinancePrivateKind::Spot => Some(MarketType::Spot),
            BinancePrivateKind::CrossMargin => Some(MarketType::CrossMargin),
            BinancePrivateKind::UsdmFutures => Some(MarketType::UsdmFutures),
        })
        .ok_or_else(|| private_transport("Binance private stream request has no instruments"))
}

fn find_instrument<'a>(
    request: &'a AccountSnapshotRequest,
    symbol: &str,
) -> Option<&'a arb_domain::AccountInstrument> {
    request
        .instruments
        .iter()
        .find(|instrument| instrument.key.instrument.eq_ignore_ascii_case(symbol))
}

fn array_field<'a>(value: &'a Value, field: &'static str) -> Result<&'a [Value], AccountDataError> {
    match value.get(field) {
        None => Err(parse_error(DataParseError::missing(field))),
        Some(value) => value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| parse_error(DataParseError::unparseable(field))),
    }
}

fn optional_array_field<'a>(
    value: &'a Value,
    field: &'static str,
) -> Result<&'a [Value], AccountDataError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(&[]),
        Some(value) => value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| parse_error(DataParseError::unparseable(field))),
    }
}

fn required_text<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| parse_error(DataParseError::missing(field)))
}

fn required_decimal(value: &Value, field: &'static str) -> Result<Decimal, AccountDataError> {
    required_text(value, field)?
        .parse()
        .map_err(|_| parse_error(DataParseError::unparseable(field)))
}

fn required_id(value: &Value, field: &'static str) -> Result<String, AccountDataError> {
    value
        .get(field)
        .and_then(id_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| parse_error(DataParseError::missing(field)))
}

fn id_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_i64().map(|value| value.to_string()))
        .or_else(|| value.as_u64().map(|value| value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::Venue;

    const SPOT_PROFILE: BinancePrivateProfile = BinancePrivateProfile {
        kind: BinancePrivateKind::Spot,
        rest_base: "https://api.binance.com",
        listen_key_path: "/api/v3/userDataStream",
        websocket_base: "wss://stream.binance.com:9443/ws/",
        portfolio_margin: false,
    };
    const USDM_PROFILE: BinancePrivateProfile = BinancePrivateProfile {
        kind: BinancePrivateKind::UsdmFutures,
        rest_base: "https://fapi.binance.com",
        listen_key_path: "/fapi/v1/listenKey",
        websocket_base: "wss://fstream.binance.com/ws/",
        portfolio_margin: false,
    };
    const PORTFOLIO_CROSS_PROFILE: BinancePrivateProfile = BinancePrivateProfile {
        kind: BinancePrivateKind::CrossMargin,
        rest_base: "https://papi.binance.com",
        listen_key_path: "/papi/v1/listenKey",
        websocket_base: "wss://fstream.binance.com/pm/ws/",
        portfolio_margin: true,
    };
    const PORTFOLIO_USDM_PROFILE: BinancePrivateProfile = BinancePrivateProfile {
        kind: BinancePrivateKind::UsdmFutures,
        rest_base: "https://papi.binance.com",
        listen_key_path: "/papi/v1/listenKey",
        websocket_base: "wss://fstream.binance.com/pm/ws/",
        portfolio_margin: true,
    };

    fn request(market_type: MarketType) -> AccountSnapshotRequest {
        let mut request =
            arb_adapter_testkit::account_snapshot_request(Venue::Binance, market_type);
        request.account.account_id = "fixture-account".into();
        request
    }

    #[test]
    fn spot_ws_api_subscription_matches_arbitern_signed_shape() {
        let value =
            spot_ws_api_subscription(&BinanceCredentials::new("key", "secret"), 1_700_000_000_123)
                .unwrap();
        assert_eq!(value["method"], "userDataStream.subscribe.signature");
        assert_eq!(value["params"]["apiKey"], "key");
        assert_eq!(value["params"]["timestamp"], 1_700_000_000_123_u64);
        assert_eq!(
            value["params"]["signature"],
            "c60158e02891dcee84a1e40caff3e9ce4d711c54ab6319c1ccf05d29d91ab350"
        );
    }

    #[test]
    fn spot_ws_api_unwraps_subscription_events_and_rejects_failed_ack() {
        let account = request(MarketType::Spot);
        let wrapped = serde_json::json!({
            "subscriptionId": 1,
            "event": {
                "e": "outboundAccountPosition",
                "E": 1_700_000_000_123_u64,
                "u": 7,
                "B": [{"a": "BTC", "f": "1", "l": "0.5"}]
            }
        });
        let Some(PrivateMessage::Events(events)) =
            parse_spot_ws_api_value(&wrapped, &account, SPOT_PROFILE).unwrap()
        else {
            panic!("expected wrapped account events");
        };
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AccountEvent::Balance(_)))
        );

        let rejection = serde_json::json!({
            "id": "probe",
            "status": 401,
            "error": {"code": -2015, "msg": "untrusted exchange text"}
        });
        let error = parse_spot_ws_api_value(&rejection, &account, SPOT_PROFILE).unwrap_err();
        assert!(matches!(
            error,
            AccountDataError::Rejected {
                status: 401,
                ref code,
                ref message,
            } if code == "-2015"
                && message == "Binance Spot private subscription was rejected"
        ));
    }

    #[test]
    fn parses_spot_partial_trade_and_balance_without_private_payload_in_errors() {
        let payload = r#"{
          "e":"executionReport","E":1700000000123,"s":"BTCUSDT","c":"client-1",
          "S":"BUY","x":"TRADE","X":"PARTIALLY_FILLED","i":42,"q":"0.500",
          "z":"0.125","p":"40000","L":"40100","l":"0.125","t":7,
          "n":"0.01","N":"USDT","m":true,"Z":"5012.5","r":"NONE"
        }"#;
        let parsed =
            parse_private_message(payload, &request(MarketType::Spot), SPOT_PROFILE).unwrap();
        let PrivateMessage::Events(events) = parsed else {
            panic!("expected events");
        };
        assert_eq!(events.len(), 2);
        let AccountEvent::Order(order) = &events[0] else {
            panic!("expected order");
        };
        assert_eq!(order.status, OrderStatus::PartiallyFilled);
        assert_eq!(order.filled_quantity, Decimal::new(125, 3));
        let AccountEvent::Fill(fill) = &events[1] else {
            panic!("expected fill");
        };
        assert_eq!(fill.signed_quantity, Decimal::new(125, 3));
        assert_eq!(fill.fee, Some(Decimal::new(-1, 2)));
        assert_eq!(fill.liquidity, LiquidityRole::Maker);
        assert_eq!(fill.timestamp_ns, 1_700_000_000_123_000_000);
    }

    #[test]
    fn parses_futures_position_and_balance_without_synthetic_funding() {
        let account = request(MarketType::UsdmFutures);
        let update = r#"{
          "e":"ACCOUNT_UPDATE","E":1700000000123,
          "a":{"m":"FUNDING_FEE","B":[{"a":"USDT","wb":"99.9","cw":"99.9","bc":"-0.1"}],
          "P":[{"s":"BTCUSDT","pa":"0.5","ep":"40000","ps":"LONG"}]}
        }"#;
        let PrivateMessage::Events(events) =
            parse_private_message(update, &account, USDM_PROFILE).unwrap()
        else {
            panic!("expected events");
        };
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Balance(balance)
                if balance.total == Decimal::new(999, 1)
                    && balance.available == Decimal::new(999, 1)
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Position(position)
                if position.key.side == PositionSide::Long
                    && position.quantity == Decimal::new(5, 1)
                    && position.net_side.is_none()
        )));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AccountEvent::Funding(_)))
        );
        let order = r#"{
          "e":"ORDER_TRADE_UPDATE","E":1700000000124,
          "o":{"s":"BTCUSDT","c":"adl_autoclose-42","S":"SELL","ps":"SHORT",
          "X":"FILLED","x":"TRADE","i":43,"q":"0.5","z":"0.5","ap":"40000",
          "l":"0.5","L":"40000","t":8,"n":"0","m":false}
        }"#;
        let PrivateMessage::Events(events) =
            parse_private_message(order, &account, USDM_PROFILE).unwrap()
        else {
            panic!("expected events");
        };
        let AccountEvent::Order(order) = &events[0] else {
            panic!("expected order");
        };
        assert_eq!(order.cause, AccountOrderCause::AutoDeleveraging);
        assert_eq!(order.position_side, PositionSide::Short);
    }

    #[test]
    fn parses_futures_one_way_position_sign_as_net_direction() {
        for (amount, expected) in [("2", OrderSide::Buy), ("-2", OrderSide::Sell)] {
            let update = serde_json::json!({
                "e": "ACCOUNT_UPDATE",
                "E": 1_700_000_000_123_u64,
                "a": {"P": [{"s": "BTCUSDT", "pa": amount, "ep": "40000", "ps": "BOTH"}]}
            });
            let PrivateMessage::Events(events) = parse_private_message(
                &update.to_string(),
                &request(MarketType::UsdmFutures),
                USDM_PROFILE,
            )
            .unwrap() else {
                panic!("expected events");
            };
            assert!(matches!(
                &events[0],
                AccountEvent::Position(position)
                    if position.key.side == PositionSide::OneWay
                        && position.quantity == Decimal::from(2)
                        && position.net_side == Some(expected)
            ));
        }
    }

    #[test]
    fn portfolio_margin_stream_routes_um_and_cm_frames_to_the_matching_product() {
        let um_update = r#"{
          "e":"ACCOUNT_UPDATE","fs":"UM","E":1700000000123,
          "a":{"m":"ORDER","B":[{"a":"USDT","wb":"10","cw":"10"}],
          "P":[{"s":"BTCUSDT","pa":"0.5","ep":"40000","ps":"LONG"}]}
        }"#;

        let PrivateMessage::Events(cross_events) = parse_private_message(
            um_update,
            &request(MarketType::CrossMargin),
            PORTFOLIO_CROSS_PROFILE,
        )
        .unwrap() else {
            panic!("expected events");
        };
        assert!(cross_events.is_empty());

        let PrivateMessage::Events(usdm_events) = parse_private_message(
            um_update,
            &request(MarketType::UsdmFutures),
            PORTFOLIO_USDM_PROFILE,
        )
        .unwrap() else {
            panic!("expected events");
        };
        assert!(
            usdm_events
                .iter()
                .any(|event| matches!(event, AccountEvent::Position(_)))
        );
        assert!(
            !usdm_events
                .iter()
                .any(|event| matches!(event, AccountEvent::Balance(_)))
        );

        let cm_update = r#"{"e":"ACCOUNT_UPDATE","fs":"CM","E":1700000000124,"a":{}}"#;
        let PrivateMessage::Events(usdm_events) = parse_private_message(
            cm_update,
            &request(MarketType::UsdmFutures),
            PORTFOLIO_USDM_PROFILE,
        )
        .unwrap() else {
            panic!("expected events");
        };
        assert!(usdm_events.is_empty());
    }

    #[test]
    fn portfolio_margin_risk_level_change_emits_raw_uni_mmr_account_metric() {
        let payload = r#"{
          "e":"riskLevelChange","E":1700000000125,"u":"4.8"
        }"#;
        let PrivateMessage::Events(events) = parse_private_message(
            payload,
            &request(MarketType::UsdmFutures),
            PORTFOLIO_USDM_PROFILE,
        )
        .unwrap() else {
            panic!("expected events");
        };
        let AccountEvent::Risk(risk) = &events[0] else {
            panic!("expected account risk");
        };
        assert_eq!(risk.market_type, MarketType::UsdmFutures);
        assert_eq!(risk.risk_metrics.len(), 1);
        assert_eq!(
            risk.risk_metrics[0].kind,
            arb_domain::RiskMetricKind::AccountEquityToMaintenance
        );
        assert_eq!(risk.risk_metrics[0].value, Some(Decimal::new(48, 1)));
        assert_eq!(risk.source_version, Some(1_700_000_000_125));

        let PrivateMessage::Events(events) =
            parse_private_message(payload, &request(MarketType::UsdmFutures), USDM_PROFILE)
                .unwrap()
        else {
            panic!("expected events");
        };
        assert!(events.is_empty());
    }

    #[test]
    fn expired_listen_key_is_a_supervisor_visible_signal() {
        let payload = r#"{"e":"listenKeyExpired","E":1700000000123}"#;
        assert_eq!(
            parse_private_message(payload, &request(MarketType::Spot), SPOT_PROFILE).unwrap(),
            PrivateMessage::ListenKeyExpired
        );
    }

    #[test]
    fn malformed_private_message_is_sanitized() {
        let error = parse_private_message(
            r#"{"e":"executionReport","s":"BTCUSDT","S":"BUY"}"#,
            &request(MarketType::Spot),
            SPOT_PROFILE,
        )
        .unwrap_err();
        let rendered = error.to_string();
        assert!(!rendered.contains("BTCUSDT"));
        assert!(!rendered.contains("client"));
    }
}
