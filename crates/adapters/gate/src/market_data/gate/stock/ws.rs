//! 管理 Gate Stock 公共 WebSocket 的连接、批量订阅、心跳、重连和消息转发。
//! 输入所选订阅、市场帧发送队列、生命周期报告器和取消令牌，持续输出股票 orderbook 帧。
//! 本模块不做目录获取、账户认证或通用轮询；行情字段解析委托给行情功能的 `shared::protocol`。

use super::{protocol::parse_stock_orderbooks_ws, source::StockOrderVolumes};
use adapter_polling::{LifecycleReporter, SourceError, unix_timestamp_ns};
use arb_domain::{MarketFrame, Subscription};
use arb_ports::AdapterState;
use futures_util::{Sink, SinkExt, StreamExt};
use serde_json::json;
use std::{collections::HashSet, time::Duration};
use thiserror::Error;
use tokio::{
    sync::{mpsc, watch},
    time,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

const STOCK_WS_URL: &str = "wss://fx-ws.gateio.ws/v4/ws/stock";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(500);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const SUBSCRIPTION_BATCH_SIZE: usize = 100;

pub(super) async fn run_public_stream(
    order_volumes: &StockOrderVolumes,
    mut desired_rx: watch::Receiver<HashSet<Subscription>>,
    market_tx: mpsc::Sender<MarketFrame>,
    lifecycle: LifecycleReporter,
    shutdown: CancellationToken,
) -> Result<(), SourceError> {
    let mut reconnect_delay = RECONNECT_INITIAL_DELAY;

    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }

        let connection = time::timeout(CONNECT_TIMEOUT, connect_async(STOCK_WS_URL)).await;
        let result = match connection {
            Ok(Ok((socket, _))) => {
                reconnect_delay = RECONNECT_INITIAL_DELAY;
                run_session(
                    order_volumes,
                    socket,
                    &mut desired_rx,
                    &market_tx,
                    &lifecycle,
                    &shutdown,
                )
                .await
            }
            Ok(Err(error)) => Err(GateStreamError::WebSocket(error)),
            Err(_) => Err(GateStreamError::ConnectTimeout),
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
            tracing::warn!(
                venue = "gate",
                market_type = "stock",
                %error,
                "Gate public websocket session ended"
            );
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                () = time::sleep(delay) => {}
            }
            reconnect_delay = reconnect_delay.saturating_mul(2).min(RECONNECT_MAX_DELAY);
        }
    }
}

async fn run_session(
    order_volumes: &StockOrderVolumes,
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
    shutdown: &CancellationToken,
) -> Result<(), GateStreamError> {
    let (mut writer, mut reader) = socket.split();
    lifecycle.connected();
    let mut requested = HashSet::new();
    sync_subscriptions(&mut writer, &mut requested, desired_rx, order_volumes).await?;
    let mut heartbeat = time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                let _ = writer.send(Message::Close(None)).await;
                return Ok(());
            }
            changed = desired_rx.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                sync_subscriptions(&mut writer, &mut requested, desired_rx, order_volumes).await?;
            }
            () = order_volumes.availability_changed.notified() => {
                sync_subscriptions(&mut writer, &mut requested, desired_rx, order_volumes).await?;
            }
            _ = heartbeat.tick() => {
                writer.send(Message::Text(r#"{"channel":"stock.ping"}"#.into())).await?;
            }
            message = reader.next() => {
                let Some(message) = message else {
                    return Err(GateStreamError::ConnectionClosed);
                };
                match message? {
                    Message::Text(text) => {
                        process_text(&text, &requested, order_volumes, market_tx, lifecycle).await?;
                    }
                    Message::Binary(bytes) => {
                        let text = std::str::from_utf8(&bytes)
                            .map_err(|error| GateStreamError::Protocol(error.to_string()))?;
                        process_text(text, &requested, order_volumes, market_tx, lifecycle).await?;
                    }
                    Message::Ping(payload) => writer.send(Message::Pong(payload)).await?,
                    Message::Close(frame) => {
                        return Err(GateStreamError::RemoteClose(
                            frame.map_or_else(|| "without close frame".into(), |value| value.to_string()),
                        ));
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                }
            }
        }
    }
}

// Wait for reference data before subscribing, so an initial quote can be used even
// on quiet symbols that only send a snapshot after subscribe.
async fn sync_subscriptions<S>(
    writer: &mut S,
    requested: &mut HashSet<String>,
    desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
    order_volumes: &StockOrderVolumes,
) -> Result<(), GateStreamError>
where
    S: Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let next = order_volumes.available(&desired_rx.borrow_and_update());
    let removed = requested.difference(&next).cloned().collect();
    let added = next.difference(requested).cloned().collect();
    send_operation(writer, "unsubscribe", &removed).await?;
    send_operation(writer, "subscribe", &added).await?;
    *requested = next;
    Ok(())
}

async fn process_text(
    text: &str,
    requested: &HashSet<String>,
    order_volumes: &StockOrderVolumes,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
) -> Result<(), GateStreamError> {
    let received =
        unix_timestamp_ns().map_err(|error| GateStreamError::Protocol(error.to_string()))?;
    let item = parse_stock_orderbooks_ws(text, received, |instrument| {
        requested
            .contains(instrument)
            .then(|| order_volumes.get(instrument))
            .flatten()
    })
    .map_err(|error| {
        lifecycle.report(AdapterState::ProtocolError(format!(
            "Gate websocket: {error}"
        )));
        GateStreamError::Protocol(error.to_string())
    })?;
    if let Some((instrument, frame)) = item {
        market_tx
            .send(frame)
            .await
            .map_err(|_| GateStreamError::MarketQueueClosed)?;
        lifecycle.observed_instrument(&instrument);
    }
    Ok(())
}

async fn send_operation<S>(
    writer: &mut S,
    event: &str,
    instruments: &HashSet<String>,
) -> Result<(), GateStreamError>
where
    S: Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    if instruments.is_empty() {
        return Ok(());
    }
    let mut instruments = instruments.iter().cloned().collect::<Vec<_>>();
    instruments.sort_unstable();
    let seconds = unix_timestamp_ns()
        .map_err(|error| GateStreamError::Protocol(error.to_string()))?
        / 1_000_000_000;
    for batch in instruments.chunks(SUBSCRIPTION_BATCH_SIZE) {
        let payload = json!(batch);
        let message = json!({
            "time": seconds,
            "channel": "stock.orderbooks",
            "event": event,
            "payload": payload,
        });
        writer
            .send(Message::Text(message.to_string().into()))
            .await?;
    }
    Ok(())
}

#[derive(Debug, Error)]
enum GateStreamError {
    #[error(transparent)]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("websocket connection timed out")]
    ConnectTimeout,
    #[error("websocket connection closed")]
    ConnectionClosed,
    #[error("websocket closed by peer: {0}")]
    RemoteClose(String),
    #[error("websocket protocol error: {0}")]
    Protocol(String),
    #[error("market frame queue closed")]
    MarketQueueClosed,
}
