//! 运行 Gate `CrossEx` 公共行情的 watched 与 scanned 两条 WebSocket 会话。
//! 输入产品订阅和路由器提供的扫描 symbol 集，负责批量订阅、心跳、重连并向队列输出统一行情帧。
//! 本模块解析公共 `ticker` 与 `funding_rate` 推送；上游路由、目录和元数据由其他模块负责。

use adapter_polling::{
    LifecycleReporter, PollingError, SourceError, frames, milliseconds_to_nanoseconds,
    unix_timestamp_ns,
};
use arb_domain::{MarketFrame, MarketType, Subscription, TickType, Venue};
use arb_ports::AdapterState;
use futures_util::{Sink, SinkExt, StreamExt};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{collections::HashSet, str::FromStr, time::Duration};
use thiserror::Error;
use tokio::{
    sync::{mpsc, watch},
    time,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

const WS_URL: &str = "wss://api.gateio.ws/ws/crossex/public";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(500);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);
const SCAN_DWELL: Duration = Duration::from_secs(10);
const SEND_INTERVAL: Duration = Duration::from_millis(100);
const BATCH_SIZE: usize = 100;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum ConnectionMode {
    Watch,
    Scan,
}

pub(crate) async fn run_cross_ex_public_market(
    market_type: MarketType,
    desired_rx: watch::Receiver<HashSet<Subscription>>,
    scan_rx: watch::Receiver<HashSet<String>>,
    market_tx: mpsc::Sender<MarketFrame>,
    lifecycle: LifecycleReporter,
    shutdown: CancellationToken,
) -> Result<(), SourceError> {
    let watch = run_watch_connection(
        market_type,
        desired_rx,
        market_tx.clone(),
        lifecycle.clone(),
        shutdown.clone(),
    );
    let scan = run_scan_connection(market_type, scan_rx, market_tx, lifecycle, shutdown);
    tokio::try_join!(watch, scan)?;
    Ok(())
}

async fn run_watch_connection(
    market_type: MarketType,
    mut desired_rx: watch::Receiver<HashSet<Subscription>>,
    market_tx: mpsc::Sender<MarketFrame>,
    lifecycle: LifecycleReporter,
    shutdown: CancellationToken,
) -> Result<(), SourceError> {
    let mut symbols = desired_instruments(&desired_rx.borrow_and_update());
    let mut reconnect_delay = RECONNECT_INITIAL_DELAY;
    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        let result = match time::timeout(CONNECT_TIMEOUT, connect_async(WS_URL)).await {
            Ok(Ok((socket, _))) => {
                reconnect_delay = RECONNECT_INITIAL_DELAY;
                run_watch_session(
                    market_type,
                    socket,
                    &mut symbols,
                    &mut desired_rx,
                    &market_tx,
                    &lifecycle,
                    &shutdown,
                )
                .await
            }
            Ok(Err(error)) => Err(CrossExStreamError::WebSocket(error)),
            Err(_) => Err(CrossExStreamError::ConnectTimeout),
        };
        if shutdown.is_cancelled() {
            return Ok(());
        }
        if let Err(error) = result {
            reconnect_delay = reconnect_wait(
                market_type,
                ConnectionMode::Watch,
                error,
                reconnect_delay,
                &lifecycle,
                &shutdown,
            )
            .await?;
            symbols = desired_instruments(&desired_rx.borrow_and_update());
        }
    }
}

async fn run_scan_connection(
    market_type: MarketType,
    mut scan_rx: watch::Receiver<HashSet<String>>,
    market_tx: mpsc::Sender<MarketFrame>,
    lifecycle: LifecycleReporter,
    shutdown: CancellationToken,
) -> Result<(), SourceError> {
    let mut symbols = scan_rx.borrow_and_update().clone();
    let mut reconnect_delay = RECONNECT_INITIAL_DELAY;
    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        let result = match time::timeout(CONNECT_TIMEOUT, connect_async(WS_URL)).await {
            Ok(Ok((socket, _))) => {
                reconnect_delay = RECONNECT_INITIAL_DELAY;
                run_scan_session(
                    market_type,
                    socket,
                    &mut symbols,
                    &mut scan_rx,
                    &market_tx,
                    &lifecycle,
                    &shutdown,
                )
                .await
            }
            Ok(Err(error)) => Err(CrossExStreamError::WebSocket(error)),
            Err(_) => Err(CrossExStreamError::ConnectTimeout),
        };
        if shutdown.is_cancelled() {
            return Ok(());
        }
        if let Err(error) = result {
            reconnect_delay = reconnect_wait(
                market_type,
                ConnectionMode::Scan,
                error,
                reconnect_delay,
                &lifecycle,
                &shutdown,
            )
            .await?;
            symbols.clone_from(&scan_rx.borrow_and_update());
        }
    }
}

async fn reconnect_wait(
    market_type: MarketType,
    mode: ConnectionMode,
    error: CrossExStreamError,
    current: Duration,
    lifecycle: &LifecycleReporter,
    shutdown: &CancellationToken,
) -> Result<Duration, SourceError> {
    let jitter_limit = u64::try_from(current.as_nanos() / 4).unwrap_or(u64::MAX);
    let delay = current.saturating_add(Duration::from_nanos(fastrand::u64(0..=jitter_limit)));
    lifecycle.reconnecting(
        u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX),
        error.to_string(),
    );
    tracing::warn!(market_type = market_type.as_str(), ?mode, %error,
        "Gate CrossEx public websocket session ended");
    tokio::select! {
        () = shutdown.cancelled() => return Ok(current),
        () = time::sleep(delay) => {}
    }
    Ok(current.saturating_mul(2).min(RECONNECT_MAX_DELAY))
}

async fn run_watch_session(
    market_type: MarketType,
    socket: PublicSocket,
    symbols: &mut HashSet<String>,
    desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
    shutdown: &CancellationToken,
) -> Result<(), CrossExStreamError> {
    let (mut writer, mut reader) = socket.split();
    lifecycle.connected();
    send_operations(&mut writer, market_type, "subscribe", symbols).await?;
    let mut heartbeat = time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                let _ = writer.send(Message::Close(None)).await;
                return Ok(());
            }
            changed = desired_rx.changed() => {
                if changed.is_err() { return Ok(()); }
                let next = desired_instruments(&desired_rx.borrow_and_update());
                let removed = symbols.difference(&next).cloned().collect::<HashSet<_>>();
                let added = next.difference(symbols).cloned().collect::<HashSet<_>>();
                send_operations(&mut writer, market_type, "unsubscribe", &removed).await?;
                send_operations(&mut writer, market_type, "subscribe", &added).await?;
                *symbols = next;
            }
            _ = heartbeat.tick() => writer.send(Message::Ping(Vec::new().into())).await?,
            message = reader.next() => {
                let Some(message) = message else { return Err(CrossExStreamError::ConnectionClosed); };
                process_message(
                    message?,
                    market_type,
                    ConnectionMode::Watch,
                    symbols,
                    market_tx,
                    lifecycle,
                    &mut writer,
                ).await?;
            }
        }
    }
}

async fn run_scan_session(
    market_type: MarketType,
    socket: PublicSocket,
    symbols: &mut HashSet<String>,
    scan_rx: &mut watch::Receiver<HashSet<String>>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
    shutdown: &CancellationToken,
) -> Result<(), CrossExStreamError> {
    let (mut writer, mut reader) = socket.split();
    lifecycle.connected();
    let mut batches = symbol_batches(symbols);
    let mut cursor = 0_usize;
    let mut previous = HashSet::new();
    let dwell = time::sleep(Duration::ZERO);
    tokio::pin!(dwell);
    let mut heartbeat = time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                let _ = writer.send(Message::Close(None)).await;
                return Ok(());
            }
            changed = scan_rx.changed() => {
                if changed.is_err() { return Ok(()); }
                symbols.clone_from(&scan_rx.borrow_and_update());
                batches = symbol_batches(symbols);
                if batches.is_empty() && !previous.is_empty() {
                    send_operations(&mut writer, market_type, "unsubscribe", &previous).await?;
                    previous.clear();
                }
            }
            () = &mut dwell => {
                if !batches.is_empty() {
                    let next = batches[cursor % batches.len()].clone();
                    cursor = cursor.wrapping_add(1);
                    if !previous.is_empty() {
                        send_operations(&mut writer, market_type, "unsubscribe", &previous).await?;
                    }
                    send_operations(&mut writer, market_type, "subscribe", &next).await?;
                    previous = next;
                }
                dwell.as_mut().reset(time::Instant::now() + SCAN_DWELL);
            }
            _ = heartbeat.tick() => writer.send(Message::Ping(Vec::new().into())).await?,
            message = reader.next() => {
                let Some(message) = message else { return Err(CrossExStreamError::ConnectionClosed); };
                process_message(
                    message?,
                    market_type,
                    ConnectionMode::Scan,
                    symbols,
                    market_tx,
                    lifecycle,
                    &mut writer,
                ).await?;
            }
        }
    }
}

async fn process_message<S>(
    message: Message,
    market_type: MarketType,
    mode: ConnectionMode,
    accepted: &HashSet<String>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
    writer: &mut S,
) -> Result<(), CrossExStreamError>
where
    S: Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let text = match message {
        Message::Text(text) => text.to_string(),
        Message::Binary(bytes) => std::str::from_utf8(&bytes)
            .map_err(|error| CrossExStreamError::Protocol(error.to_string()))?
            .to_owned(),
        Message::Ping(payload) => {
            writer.send(Message::Pong(payload)).await?;
            return Ok(());
        }
        Message::Close(frame) => {
            return Err(CrossExStreamError::RemoteClose(frame.map_or_else(
                || "without close frame".into(),
                |value| value.to_string(),
            )));
        }
        Message::Pong(_) | Message::Frame(_) => return Ok(()),
    };
    let received =
        unix_timestamp_ns().map_err(|error| CrossExStreamError::Protocol(error.to_string()))?;
    match parse_public_message(&text, market_type, mode, received) {
        Ok(Some((instrument, frames))) if accepted.contains(&instrument) => {
            // Funding can arrive before the ticker and only the ticker confirms the BBO subscription.
            let observed_bbo = mode == ConnectionMode::Watch
                && frames.first().is_some_and(|frame| {
                    frame
                        .values()
                        .iter()
                        .any(|value| value.kind == TickType::BidPrice)
                });
            for frame in frames {
                market_tx
                    .send(frame)
                    .await
                    .map_err(|_| CrossExStreamError::MarketQueueClosed)?;
            }
            if observed_bbo {
                lifecycle.observed_instrument(&instrument);
            } else if mode == ConnectionMode::Scan {
                lifecycle.connected();
            }
        }
        Ok(_) => {}
        Err(error) => lifecycle.report(AdapterState::ProtocolError(format!(
            "Gate CrossEx websocket: {error}"
        ))),
    }
    Ok(())
}

fn parse_public_message(
    text: &str,
    market_type: MarketType,
    mode: ConnectionMode,
    received: i64,
) -> Result<Option<(String, Vec<MarketFrame>)>, CrossExStreamError> {
    let root: Value = serde_json::from_str(text)?;
    if root["event"] != "update" {
        if root.get("error").is_some() {
            return Err(CrossExStreamError::Protocol(format!(
                "server rejected request: {}",
                root["error"]
            )));
        }
        return Ok(None);
    }
    let item = &root["result"];
    let instrument = text_field(item, "s")?;
    let timestamp = item["ts"]
        .as_i64()
        .or_else(|| root["time_ms"].as_i64())
        .map(milliseconds_to_nanoseconds)
        .transpose()?
        .unwrap_or(received);
    let mut values = Vec::new();
    match root["channel"].as_str() {
        Some("ticker") => {
            let bbo = (
                optional_decimal(item, "bp")?,
                optional_decimal(item, "bs")?,
                optional_decimal(item, "ap")?,
                optional_decimal(item, "as")?,
            );
            if let (Some(bid), Some(bid_size), Some(ask), Some(ask_size)) = bbo {
                values.extend([
                    (TickType::BidPrice, bid),
                    (TickType::BidSize, bid_size),
                    (TickType::AskPrice, ask),
                    (TickType::AskSize, ask_size),
                ]);
            }
            if mode == ConnectionMode::Scan {
                push_optional(&mut values, item, "lp", TickType::LastPrice)?;
                push_optional(&mut values, item, "v", TickType::BaseVolume)?;
                push_optional(&mut values, item, "q", TickType::QuoteVolume)?;
            }
        }
        Some("funding_rate") if market_type == MarketType::Futures => {
            push_optional(&mut values, item, "r", TickType::FundingRateNext)?;
            if let Some(value) = optional_decimal(item, "T")? {
                let millis = i64::try_from(value)
                    .ok()
                    .filter(|millis| Decimal::from(*millis) == value)
                    .ok_or_else(|| CrossExStreamError::InvalidNumber("T", value.to_string()))?;
                values.push((
                    TickType::SettleTimeNext,
                    Decimal::from(milliseconds_to_nanoseconds(millis)?),
                ));
            }
        }
        _ => return Ok(None),
    }
    if values.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        instrument.to_owned(),
        frames(
            Venue::GateCrossEx,
            market_type,
            instrument,
            None,
            timestamp,
            received,
            &values,
        )?,
    )))
}

async fn send_operations<S>(
    writer: &mut S,
    market_type: MarketType,
    event: &str,
    symbols: &HashSet<String>,
) -> Result<(), CrossExStreamError>
where
    S: Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    if symbols.is_empty() {
        return Ok(());
    }
    let mut symbols = symbols.iter().cloned().collect::<Vec<_>>();
    symbols.sort_unstable();
    let channels = if market_type == MarketType::Futures {
        &["ticker", "funding_rate"][..]
    } else {
        &["ticker"][..]
    };
    for channel in channels {
        for batch in symbols.chunks(BATCH_SIZE) {
            writer
                .send(Message::Text(
                    json!({
                        "time": unix_timestamp_ns()
                            .map_err(|error| CrossExStreamError::Protocol(error.to_string()))?
                            / 1_000_000_000,
                        "channel":channel,
                        "event":event,
                        "payload":batch,
                    })
                    .to_string()
                    .into(),
                ))
                .await?;
            time::sleep(SEND_INTERVAL).await;
        }
    }
    Ok(())
}

fn desired_instruments(subscriptions: &HashSet<Subscription>) -> HashSet<String> {
    subscriptions
        .iter()
        .map(|subscription| subscription.instrument.clone())
        .collect()
}

fn symbol_batches(symbols: &HashSet<String>) -> Vec<HashSet<String>> {
    let mut symbols = symbols.iter().cloned().collect::<Vec<_>>();
    symbols.sort_unstable();
    symbols
        .chunks(BATCH_SIZE)
        .map(|batch| batch.iter().cloned().collect())
        .collect()
}

fn text_field<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, CrossExStreamError> {
    item[field]
        .as_str()
        .ok_or(CrossExStreamError::MissingField(field))
}

fn push_optional(
    values: &mut Vec<(TickType, Decimal)>,
    item: &Value,
    field: &'static str,
    kind: TickType,
) -> Result<(), CrossExStreamError> {
    if let Some(value) = optional_decimal(item, field)? {
        values.push((kind, value));
    }
    Ok(())
}

fn optional_decimal(
    item: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, CrossExStreamError> {
    let Some(value) = item.get(field) else {
        return Ok(None);
    };
    let raw = match value {
        Value::Null => return Ok(None),
        Value::String(raw) if raw.is_empty() => return Ok(None),
        Value::String(raw) => raw.clone(),
        Value::Number(raw) => raw.to_string(),
        other => {
            return Err(CrossExStreamError::InvalidNumber(field, other.to_string()));
        }
    };
    Decimal::from_str(&raw)
        .map(Some)
        .map_err(|_| CrossExStreamError::InvalidNumber(field, raw))
}

type PublicSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, Error)]
enum CrossExStreamError {
    #[error(transparent)]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("websocket connection timed out")]
    ConnectTimeout,
    #[error("websocket connection closed")]
    ConnectionClosed,
    #[error("websocket closed by peer: {0}")]
    RemoteClose(String),
    #[error("websocket protocol error: {0}")]
    Protocol(String),
    #[error("CrossEx message is missing {0}")]
    MissingField(&'static str),
    #[error("invalid CrossEx decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("market frame queue closed")]
    MarketQueueClosed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_uses_atomic_cross_ex_bbo_with_sizes() {
        let (_, frames) = parse_public_message(
            r#"{"channel":"ticker","event":"update","result":{"s":"BINANCE_FUTURE_BTC_USDT","ts":1,"ap":"2","as":"9","bp":"1","bs":"8","lp":"1.5","v":"10","q":"15"}}"#,
            MarketType::Futures,
            ConnectionMode::Watch,
            2_000_000,
        ).unwrap().unwrap();
        let kinds = frames
            .iter()
            .flat_map(MarketFrame::values)
            .map(|value| value.kind)
            .collect::<HashSet<_>>();
        assert_eq!(
            kinds,
            HashSet::from([
                TickType::BidPrice,
                TickType::BidSize,
                TickType::AskPrice,
                TickType::AskSize,
            ])
        );
    }

    #[test]
    fn scan_adds_last_and_volumes() {
        let (_, frames) = parse_public_message(
            r#"{"channel":"ticker","event":"update","result":{"s":"DERIBIT_FUTURE_BTC_USDT","ts":1,"ap":"2","as":"9","bp":"1","bs":"8","lp":"1.5","v":"10","q":"15"}}"#,
            MarketType::Futures,
            ConnectionMode::Scan,
            2_000_000,
        ).unwrap().unwrap();
        let kinds = frames
            .iter()
            .flat_map(MarketFrame::values)
            .map(|value| value.kind)
            .collect::<HashSet<_>>();
        assert!(kinds.contains(&TickType::LastPrice));
        assert!(kinds.contains(&TickType::QuoteVolume));
    }

    #[test]
    fn captured_funding_update_is_accepted_on_watch_and_scan() {
        let text = r#"{"time":1796295302,"channel":"funding_rate","event":"update","result":{"s":"BYBIT_FUTURE_S_USDT","r":"0.00005","T":1796299200000},"time_ms":1796295302483}"#;
        let received = 1_796_295_303_000_000_000;
        for mode in [ConnectionMode::Watch, ConnectionMode::Scan] {
            let (instrument, frames) =
                parse_public_message(text, MarketType::Futures, mode, received)
                    .unwrap()
                    .unwrap();
            assert_eq!(instrument, "BYBIT_FUTURE_S_USDT");
            assert_eq!(frames.len(), 1);
            let frame = &frames[0];
            assert_eq!(frame.time_ns, 1_796_295_302_483_000_000);
            assert_eq!(frame.values()[0].kind, TickType::FundingRateNext);
            assert_eq!(frame.values()[0].value(), Decimal::new(5, 5));
            assert_eq!(frame.values()[1].kind, TickType::SettleTimeNext);
            assert_eq!(
                frame.values()[1].value(),
                Decimal::from(1_796_299_200_000_000_000_i64)
            );
            assert!(arb_domain::data_anomaly::validate_market_frame(frame, received).is_ok());
            assert!(
                parse_public_message(text, MarketType::Spot, mode, received)
                    .unwrap()
                    .is_none()
            );
        }
    }
}
