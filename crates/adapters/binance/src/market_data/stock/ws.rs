//! Binance Stock/Equity 行情功能的专用公共 WebSocket 会话。
//!
//! 本模块接收订阅 watch 和取消令牌，维护心跳、批量订阅、重连并把报价消息转为统一行情帧；目录
//! 轮询、MarketStore 写入、账户私有流和订单执行由其他 Stock 模块负责。

use adapter_polling::websocket::send as send_ws;
use adapter_polling::{LifecycleReporter, PollingError, SourceError, frames, unix_timestamp_ns};
use arb_domain::{
    MarketFrame, MarketType, Subscription, TickType, Venue, data_anomaly::DataParseError,
};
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

const EQUITY_WS_URL: &str = "wss://nbstream.binance.com/equity/stream";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(500);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);
const SUBSCRIPTION_BATCH_SIZE: usize = 100;
pub(crate) async fn run_equity_stream(
    mut desired_rx: watch::Receiver<HashSet<Subscription>>,
    market_tx: mpsc::Sender<MarketFrame>,
    lifecycle: LifecycleReporter,
    shutdown: CancellationToken,
) -> Result<(), SourceError> {
    let mut desired = instruments(&desired_rx.borrow_and_update());
    let mut reconnect_delay = RECONNECT_INITIAL_DELAY;
    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        let Some(connection) = Box::pin(
            shutdown
                .run_until_cancelled(time::timeout(CONNECT_TIMEOUT, connect_async(EQUITY_WS_URL))),
        )
        .await
        else {
            return Ok(());
        };
        let result = match connection {
            Ok(Ok((socket, _))) => {
                reconnect_delay = RECONNECT_INITIAL_DELAY;
                run_session(
                    socket,
                    &mut desired,
                    &mut desired_rx,
                    &market_tx,
                    &lifecycle,
                    &shutdown,
                )
                .await
            }
            Ok(Err(error)) => Err(BinanceEquityStreamError::WebSocket(error)),
            Err(_) => Err(BinanceEquityStreamError::ConnectTimeout),
        };

        if shutdown.is_cancelled() {
            return Ok(());
        }
        if let Err(error) = result {
            let jitter_limit = u64::try_from(reconnect_delay.as_nanos() / 4).unwrap_or(u64::MAX);
            let delay = reconnect_delay
                .saturating_add(Duration::from_nanos(fastrand::u64(0..=jitter_limit)));
            lifecycle.reconnecting(
                u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX),
                error.to_string(),
            );
            tracing::warn!(%error, "Binance Equity public websocket session ended");
            let sleep = time::sleep(delay);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return Ok(()),
                    () = &mut sleep => break,
                    changed = desired_rx.changed() => {
                        if changed.is_err() {
                            return Ok(());
                        }
                        desired = instruments(&desired_rx.borrow_and_update());
                    }
                }
            }
            reconnect_delay = reconnect_delay.saturating_mul(2).min(RECONNECT_MAX_DELAY);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    desired: &mut HashSet<String>,
    desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
    shutdown: &CancellationToken,
) -> Result<(), BinanceEquityStreamError> {
    let (mut writer, mut reader) = socket.split();
    // Cancellation covers subscription writes and frame-queue backpressure as well as reads.
    let result = shutdown.run_until_cancelled(async {
    lifecycle.connected();
    send_operation(&mut writer, "SUBSCRIBE", desired, true).await?;
    let mut heartbeat = time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let idle = time::sleep(adapter_polling::websocket::IDLE_TIMEOUT);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => {

                return Ok(());
            }
            changed = desired_rx.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let next = instruments(&desired_rx.borrow_and_update());
                let removed = desired.difference(&next).cloned().collect::<HashSet<_>>();
                let added = next.difference(desired).cloned().collect::<HashSet<_>>();
                send_operation(&mut writer, "UNSUBSCRIBE", &removed, false).await?;
                send_operation(&mut writer, "SUBSCRIBE", &added, false).await?;
                *desired = next;
            }
            _ = heartbeat.tick() => {
                send_ws(&mut writer, Message::Ping(Vec::new().into())).await?;
            }
            () = &mut idle => return Err(BinanceEquityStreamError::ConnectionIdle),
            message = reader.next() => {
                let Some(message) = message else {
                    return Err(BinanceEquityStreamError::ConnectionClosed);
                };
                idle.as_mut().reset(time::Instant::now() + adapter_polling::websocket::IDLE_TIMEOUT);
                match message? {
                    Message::Text(text) => {
                        process_text(&text, desired, market_tx, lifecycle).await?;
                    }
                    Message::Binary(bytes) => {
                        let text = std::str::from_utf8(&bytes)
                            .map_err(|error| BinanceEquityStreamError::Protocol(error.to_string()))?;
                        process_text(text, desired, market_tx, lifecycle).await?;
                    }
                    Message::Ping(payload) => send_ws(&mut writer, Message::Pong(payload)).await?,
                    Message::Close(frame) => {
                        return Err(BinanceEquityStreamError::RemoteClose(
                            frame.map_or_else(|| "without close frame".into(), |value| value.to_string()),
                        ));
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                }
            }
        }
    }
    }).await.unwrap_or(Ok(()));
    let _ = time::timeout(Duration::from_secs(1), writer.send(Message::Close(None))).await;
    result
}

async fn process_text(
    text: &str,
    desired: &HashSet<String>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
) -> Result<(), BinanceEquityStreamError> {
    let received = unix_timestamp_ns()
        .map_err(|error| BinanceEquityStreamError::Protocol(error.to_string()))?;
    match parse_message(text, desired, received) {
        Ok(items) => {
            for (instrument, frame) in items {
                market_tx
                    .send(frame)
                    .await
                    .map_err(|_| BinanceEquityStreamError::MarketQueueClosed)?;
                lifecycle.observed_instrument(&instrument);
            }
        }
        Err(error) => {
            if let Some((symbol, data_error)) = error.data_anomaly() {
                lifecycle.report(AdapterState::DataAnomaly {
                    symbol,
                    error: data_error,
                });
            } else {
                lifecycle.report(AdapterState::ProtocolError(format!(
                    "Binance Equity websocket: {error}"
                )));
            }
        }
    }
    Ok(())
}

fn parse_message(
    text: &str,
    desired: &HashSet<String>,
    received: i64,
) -> Result<Vec<(String, MarketFrame)>, BinanceEquityStreamError> {
    let root: Value = serde_json::from_str(text)?;
    if let Some(code) = root.get("code") {
        return Err(BinanceEquityStreamError::Protocol(format!(
            "subscription rejected with code {code}"
        )));
    }
    let Some(stream) = root.get("stream").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    let data = root
        .get("data")
        .ok_or(BinanceEquityStreamError::MissingField("data"))?;
    let mut output = Vec::new();
    if stream == "price" {
        let rates = data
            .get("rates")
            .and_then(Value::as_array)
            .ok_or(BinanceEquityStreamError::MissingField("data.rates"))?;
        for rate in rates {
            let instrument = text_field(rate, "s")?;
            if !desired.contains(instrument) {
                continue;
            }
            let phase = text_field(rate, "mp").map_err(|error| error.with_symbol(instrument))?;
            if phase != "O" {
                continue;
            }
            let values = [(
                TickType::LastPrice,
                decimal_field(rate, "p").map_err(|error| error.with_symbol(instrument))?,
            )];
            output.extend(
                frames(
                    Venue::Binance,
                    MarketType::Stock,
                    instrument,
                    None,
                    received,
                    received,
                    &values,
                )
                .map_err(|error| BinanceEquityStreamError::from(error).with_symbol(instrument))?
                .into_iter()
                .map(|frame| (instrument.to_owned(), frame)),
            );
        }
    } else if stream.ends_with("@quote") {
        let instrument = text_field(data, "s")?;
        if desired.contains(instrument) {
            let values = [
                (
                    TickType::BidPrice,
                    decimal_field(data, "bp").map_err(|error| error.with_symbol(instrument))?,
                ),
                (
                    TickType::BidSize,
                    decimal_field(data, "bs").map_err(|error| error.with_symbol(instrument))?,
                ),
                (
                    TickType::AskPrice,
                    decimal_field(data, "ap").map_err(|error| error.with_symbol(instrument))?,
                ),
                (
                    TickType::AskSize,
                    decimal_field(data, "as").map_err(|error| error.with_symbol(instrument))?,
                ),
            ];
            output.extend(
                frames(
                    Venue::Binance,
                    MarketType::Stock,
                    instrument,
                    None,
                    received,
                    received,
                    &values,
                )
                .map_err(|error| BinanceEquityStreamError::from(error).with_symbol(instrument))?
                .into_iter()
                .map(|frame| (instrument.to_owned(), frame)),
            );
        }
    }
    Ok(output)
}

async fn send_operation<S>(
    writer: &mut S,
    method: &str,
    instruments: &HashSet<String>,
    include_price: bool,
) -> Result<(), BinanceEquityStreamError>
where
    S: Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    if instruments.is_empty() && !include_price {
        return Ok(());
    }
    let mut channels = instruments
        .iter()
        .map(|instrument| format!("{instrument}@quote"))
        .collect::<Vec<_>>();
    channels.sort_unstable();
    if include_price {
        channels.insert(0, "price".into());
    }
    for chunk in channels.chunks(SUBSCRIPTION_BATCH_SIZE) {
        send_ws(
            writer,
            Message::Text(
                json!({
                    "method": method,
                    "params": chunk,
                    "id": unix_timestamp_ns()
                        .map_err(|error| BinanceEquityStreamError::Protocol(error.to_string()))?
                        .to_string(),
                })
                .to_string()
                .into(),
            ),
        )
        .await?;
    }
    Ok(())
}

fn instruments(subscriptions: &HashSet<Subscription>) -> HashSet<String> {
    subscriptions
        .iter()
        .map(|subscription| subscription.instrument.clone())
        .collect()
}

fn text_field<'a>(
    value: &'a Value,
    field: &'static str,
) -> Result<&'a str, BinanceEquityStreamError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or(BinanceEquityStreamError::MissingField(field))
}

fn decimal_field(value: &Value, field: &'static str) -> Result<Decimal, BinanceEquityStreamError> {
    let raw = value
        .get(field)
        .ok_or(BinanceEquityStreamError::MissingField(field))?
        .as_str()
        .map_or_else(|| value[field].to_string(), ToOwned::to_owned);
    Decimal::from_str(&raw).map_err(|_| BinanceEquityStreamError::InvalidNumber(field, raw))
}

#[derive(Debug, Error)]
enum BinanceEquityStreamError {
    #[error(transparent)]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("websocket connection timed out")]
    ConnectTimeout,
    #[error("websocket connection became idle")]
    ConnectionIdle,
    #[error("websocket connection closed")]
    ConnectionClosed,
    #[error("websocket closed by peer: {0}")]
    RemoteClose(String),
    #[error("websocket protocol error: {0}")]
    Protocol(String),
    #[error("Binance Equity message is missing {0}")]
    MissingField(&'static str),
    #[error("invalid Binance Equity decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("Binance Equity data anomaly for {symbol}: {error}")]
    Data {
        symbol: String,
        error: DataParseError,
    },
    #[error("market frame queue closed")]
    MarketQueueClosed,
}

impl BinanceEquityStreamError {
    fn with_symbol(self, symbol: &str) -> Self {
        let error = match &self {
            Self::MissingField(field) => Some(DataParseError::missing(field)),
            Self::InvalidNumber(field, _) => Some(DataParseError::unparseable(field)),
            Self::Polling(_) => Some(DataParseError::unparseable("frame")),
            Self::Data { .. }
            | Self::Json(_)
            | Self::WebSocket(_)
            | Self::ConnectTimeout
            | Self::ConnectionIdle
            | Self::ConnectionClosed
            | Self::RemoteClose(_)
            | Self::Protocol(_)
            | Self::MarketQueueClosed => None,
        };
        error.map_or(self, |error| Self::Data {
            symbol: symbol.to_owned(),
            error,
        })
    }

    fn data_anomaly(&self) -> Option<(Option<String>, DataParseError)> {
        match self {
            Self::Json(_) => Some((None, DataParseError::unparseable("response"))),
            Self::Polling(_) => Some((None, DataParseError::unparseable("frame"))),
            Self::MissingField(field) => Some((None, DataParseError::missing(field))),
            Self::InvalidNumber(field, _) => Some((None, DataParseError::unparseable(field))),
            Self::Data { symbol, error } => Some((Some(symbol.clone()), *error)),
            Self::WebSocket(_)
            | Self::ConnectTimeout
            | Self::ConnectionIdle
            | Self::ConnectionClosed
            | Self::RemoteClose(_)
            | Self::Protocol(_)
            | Self::MarketQueueClosed => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn websocket_session_cancels_under_queue_backpressure() {
        use arb_domain::{MarketChannel, MarketType, Venue};
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        {
            let market_type = MarketType::Stock;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let connect = tokio::spawn(connect_async(format!(
                "ws://{}",
                listener.local_addr().unwrap()
            )));
            let (stream, _) = listener.accept().await.unwrap();
            let mut peer = accept_async(stream).await.unwrap();
            let (socket, _) = connect.await.unwrap().unwrap();
            let (market_tx, market_rx) = mpsc::channel(1);
            let frame = adapter_polling::public_ws::bbo_frame(
                Venue::Binance,
                market_type,
                "AAPL",
                None,
                1,
                1,
                [100.into(), 1.into(), 101.into(), 1.into()],
            )
            .unwrap();
            market_tx.send(frame).await.unwrap();
            let (status_tx, _status_rx) = mpsc::channel(32);
            let desired = HashSet::from([Subscription {
                venue: Venue::Binance,
                market_type,
                instrument: "AAPL".into(),
                channel: MarketChannel::BestBidAsk,
            }]);
            let (_desired_tx, mut desired_rx) = watch::channel(desired.clone());
            let shutdown = CancellationToken::new();
            let task_shutdown = shutdown.clone();
            let lifecycle = LifecycleReporter::new(Venue::Binance, market_type, status_tx);
            let mut task = tokio::spawn(async move {
                run_session(
                    socket,
                    &mut instruments(&desired),
                    &mut desired_rx,
                    &market_tx,
                    &lifecycle,
                    &task_shutdown,
                )
                .await
            });
            assert!(peer.next().await.unwrap().unwrap().is_text());
            peer.send(Message::Text(r#"{"stream":"AAPL@quote","data":{"s":"AAPL","bp":"100","bs":"1","ap":"101","as":"1"}}"#.into())).await.unwrap();
            assert!(
                time::timeout(Duration::from_millis(50), &mut task)
                    .await
                    .is_err()
            );
            shutdown.cancel();
            let result = time::timeout(Duration::from_secs(2), &mut task).await;
            if result.is_err() {
                task.abort();
                let _ = task.await;
            }
            assert!(
                result.is_ok(),
                "{market_type:?} WS did not cancel while its queue was full"
            );
            assert!(result.unwrap().unwrap().is_ok());
            assert_eq!(
                market_rx.len(),
                1,
                "cancellation must not replace the queued frame"
            );
        }
    }

    #[test]
    fn parses_price_and_quote_streams_for_desired_symbols_only() {
        let desired = HashSet::from(["arbitern".to_owned()]);
        let price = parse_message(
            r#"{"stream":"price","data":{"e":"price","rates":[{"s":"arbitern","p":"713.2","mp":"O"},{"s":"NVDA","p":"182.1","mp":"O"}]}}"#,
            &desired,
            1,
        )
        .unwrap();
        assert_eq!(price.len(), 1);
        assert_eq!(price[0].0, "arbitern");

        let quote = parse_message(
            r#"{"stream":"arbitern@quote","data":{"e":"quote","s":"arbitern","bp":"712.68","bs":658,"ap":"713.78","as":1618}}"#,
            &desired,
            1,
        )
        .unwrap();
        assert_eq!(quote.len(), 1);
        assert_eq!(quote[0].1.values().len(), 4);
        assert_eq!(quote[0].1.values()[1].kind, TickType::BidSize);
        assert_eq!(quote[0].1.values()[3].kind, TickType::AskSize);
    }

    #[test]
    fn classifies_invalid_quote_field_as_data_anomaly() {
        let desired = HashSet::from(["arbitern".to_owned()]);
        let result = parse_message(
            r#"{"stream":"arbitern@quote","data":{"s":"arbitern","bp":"bad","bs":"1","ap":"101","as":"1"}}"#,
            &desired,
            1,
        );
        let Err(error) = result else {
            panic!("expected malformed quote to be rejected");
        };
        assert_eq!(
            error.data_anomaly(),
            Some((
                Some("arbitern".to_owned()),
                DataParseError::unparseable("bp"),
            ))
        );
    }
}
