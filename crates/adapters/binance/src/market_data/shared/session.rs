//! Binance 行情功能共用的 WebSocket 会话、订阅协调与重连引擎。
//!
//! 本模块接收市场配置、订阅 watch、取消令牌和状态/帧输出，建立会话并把解析后的 BBO 帧转发给
//! 产品 Adapter；REST 轮询、私有账户流和产品特有字段不属于本模块。

use super::book_ticker;
use adapter_polling::websocket::send as send_ws;
use arb_domain::{MarketChannel, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::{AdapterState, AdapterStatus};
use book_ticker::{Inbound, Operation, parse_message, subscription_request};
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::{
    sync::{mpsc, watch},
    time,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECTION_IDLE_TIMEOUT: Duration = Duration::from_mins(10);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(500);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);
const MARKET_QUEUE_CAPACITY: usize = 8192;

#[derive(Debug, Clone, Copy)]
pub(crate) struct BinanceProfile {
    pub(crate) market_type: MarketType,
    pub(crate) ws_url: &'static str,
    pub(crate) log_name: &'static str,
}

pub(crate) struct BinanceSession {
    profile: BinanceProfile,
    market_tx: mpsc::Sender<MarketFrame>,
    market_rx: Mutex<Option<mpsc::Receiver<MarketFrame>>>,
    status: mpsc::Sender<AdapterStatus>,
}

impl BinanceSession {
    pub(crate) fn new(profile: BinanceProfile, status: mpsc::Sender<AdapterStatus>) -> Self {
        let (market_tx, market_rx) = mpsc::channel(MARKET_QUEUE_CAPACITY);
        Self {
            profile,
            market_tx,
            market_rx: Mutex::new(Some(market_rx)),
            status,
        }
    }

    /// 取得这个 Adapter 唯一的实时行情消费者。
    pub(crate) fn take_realtime_receiver(&self) -> Option<mpsc::Receiver<MarketFrame>> {
        self.market_rx.lock().ok()?.take()
    }

    pub(crate) fn market_sender(&self) -> mpsc::Sender<MarketFrame> {
        self.market_tx.clone()
    }

    pub(crate) fn status_sender(&self) -> mpsc::Sender<AdapterStatus> {
        self.status.clone()
    }

    fn report(&self, state: AdapterState) {
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Binance,
            market_type: self.profile.market_type,
            state,
        });
    }

    async fn session(
        &self,
        socket: tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        desired: &mut HashSet<Subscription>,
        desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
        shutdown: &CancellationToken,
    ) -> Result<SessionExit, BinanceError> {
        let (mut writer, mut reader) = socket.split();
        // Cancellation covers subscription writes and frame-queue backpressure as well as reads.
        let result = shutdown.run_until_cancelled(async {
        let mut requested = HashSet::new();
        let mut active = HashSet::new();
        let mut pending = HashMap::new();
        let mut request_id = 1_u64;

        let initial_subscriptions = desired.clone();
        reconcile_subscriptions(
            &mut writer,
            initial_subscriptions,
            desired,
            &mut requested,
            &mut pending,
            &mut request_id,
        )
        .await?;

        let mut idle_check = time::interval(Duration::from_secs(30));
        idle_check.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut last_received = Instant::now();

        loop {
            tokio::select! {
                () = shutdown.cancelled() => {

                    return Ok(SessionExit::Shutdown);
                }

                changed = desired_rx.changed() => {
                    if changed.is_err() {

                        return Ok(SessionExit::Shutdown);
                    }
                    let next = binance_subscriptions(desired_rx.borrow_and_update().clone())?;
                    reconcile_subscriptions(
                        &mut writer,
                        next,
                        desired,
                        &mut requested,
                        &mut pending,
                        &mut request_id,
                    ).await?;
                }

                _ = idle_check.tick() => {
                    if last_received.elapsed() >= CONNECTION_IDLE_TIMEOUT {
                        return Err(BinanceError::ConnectionIdle);
                    }
                }

                message = reader.next() => {
                    let Some(message) = message else {
                        return Err(BinanceError::ConnectionClosed);
                    };

                    let message = message?;
                    last_received = Instant::now();

                    match message {
                        Message::Text(text) => {
                            self.process_text(&text, &mut active, &mut pending).await?;
                        }
                        Message::Binary(bytes) => {
                            let text = std::str::from_utf8(&bytes)
                                .map_err(|error| BinanceError::Protocol(error.to_string()))?;
                            self.process_text(text, &mut active, &mut pending).await?;
                        }
                        Message::Ping(payload) => {
                            send_ws(&mut writer, Message::Pong(payload)).await?;
                        }
                        Message::Close(frame) => {
                            return Err(BinanceError::RemoteClose(
                                frame.map_or_else(|| "without close frame".into(), |f| f.to_string()),
                            ));
                        }
                        Message::Pong(_) | Message::Frame(_) => {}
                    }
                }
            }
        }
        }).await.unwrap_or(Ok(SessionExit::Shutdown));
        let _ = time::timeout(Duration::from_secs(1), writer.send(Message::Close(None))).await;
        result
    }

    async fn process_text(
        &self,
        text: &str,
        active: &mut HashSet<Subscription>,
        pending: &mut HashMap<u64, PendingOperation>,
    ) -> Result<(), BinanceError> {
        let received_timestamp_ns = unix_timestamp_ns()?;
        let inbound = match parse_message(text, received_timestamp_ns, self.profile.market_type) {
            Ok(inbound) => inbound,
            Err(book_ticker::ProtocolError::Data { symbol, error }) => {
                self.report(AdapterState::DataAnomaly { symbol, error });
                return Ok(());
            }
            Err(error) => return Err(BinanceError::Protocol(error.to_string())),
        };
        for inbound in inbound {
            match inbound {
                Inbound::Acknowledged(request_id) => {
                    let Some(operation) = pending.remove(&request_id) else {
                        self.report(AdapterState::ProtocolError(format!(
                            "received acknowledgement for unknown request {request_id}"
                        )));
                        continue;
                    };
                    for subscription in operation.subscriptions {
                        match operation.operation {
                            Operation::Subscribe => {
                                active.insert(subscription.clone());
                                self.report(AdapterState::Subscribed(subscription));
                            }
                            Operation::Unsubscribe => {
                                active.remove(&subscription);
                                self.report(AdapterState::Unsubscribed(subscription));
                            }
                        }
                    }
                }
                Inbound::Error {
                    request_id,
                    message,
                } => {
                    if let Some(request_id) = request_id {
                        pending.remove(&request_id);
                    }
                    self.report(AdapterState::ProtocolError(message));
                }
                Inbound::Market(event) => {
                    self.market_tx
                        .send(event)
                        .await
                        .map_err(|_| BinanceError::MarketQueueClosed)?;
                }
            }
        }
        Ok(())
    }

    async fn wait_before_reconnect(
        &self,
        base_delay: Duration,
        reason: String,
        desired: &mut HashSet<Subscription>,
        desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
        shutdown: &CancellationToken,
    ) -> Result<bool, BinanceError> {
        let jitter_max = u64::try_from(base_delay.as_nanos() / 4).unwrap_or(u64::MAX);
        let jitter_ns = fastrand::u64(0..=jitter_max);
        let delay = base_delay.saturating_add(Duration::from_nanos(jitter_ns));
        self.report(AdapterState::Reconnecting {
            delay_ns: u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX),
            reason,
        });

        let sleep = time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return Ok(false),
                () = &mut sleep => return Ok(true),
                changed = desired_rx.changed() => {
                    if changed.is_err() {
                        return Ok(false);
                    }
                    *desired = binance_subscriptions(desired_rx.borrow_and_update().clone())?;
                }
            }
        }
    }
    pub(crate) async fn run(
        self: Arc<Self>,
        mut desired_rx: watch::Receiver<HashSet<Subscription>>,
        shutdown: CancellationToken,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut desired = binance_subscriptions(desired_rx.borrow_and_update().clone())?;
        let mut epoch = 0_u64;
        let mut reconnect_delay = RECONNECT_INITIAL_DELAY;

        loop {
            if shutdown.is_cancelled() {
                break;
            }

            self.report(AdapterState::Connecting);
            let connect = time::timeout(CONNECT_TIMEOUT, connect_async(self.profile.ws_url));
            tokio::pin!(connect);

            let connection = loop {
                tokio::select! {
                    () = shutdown.cancelled() => break None,
                    changed = desired_rx.changed() => {
                        if changed.is_err() {
                            break None;
                        }
                        desired = binance_subscriptions(desired_rx.borrow_and_update().clone())?;
                    }
                    result = &mut connect => {
                        break Some(match result {
                            Ok(Ok((socket, _response))) => Ok(socket),
                            Ok(Err(error)) => Err(BinanceError::WebSocket(error)),
                            Err(_) => Err(BinanceError::ConnectTimeout),
                        });
                    }
                }
            };

            let Some(connection) = connection else {
                break;
            };

            match connection {
                Ok(socket) => {
                    epoch = epoch.saturating_add(1);
                    reconnect_delay = RECONNECT_INITIAL_DELAY;
                    self.report(AdapterState::Connected { epoch });
                    match self
                        .session(socket, &mut desired, &mut desired_rx, &shutdown)
                        .await
                    {
                        Ok(SessionExit::Shutdown) => break,
                        Err(error) => {
                            tracing::warn!(
                                venue = "binance",
                                market_type = self.profile.log_name,
                                %error,
                                "websocket session ended"
                            );
                            if !self
                                .wait_before_reconnect(
                                    reconnect_delay,
                                    error.to_string(),
                                    &mut desired,
                                    &mut desired_rx,
                                    &shutdown,
                                )
                                .await?
                            {
                                break;
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        venue = "binance",
                        market_type = self.profile.log_name,
                        %error,
                        "websocket connection failed"
                    );
                    if !self
                        .wait_before_reconnect(
                            reconnect_delay,
                            error.to_string(),
                            &mut desired,
                            &mut desired_rx,
                            &shutdown,
                        )
                        .await?
                    {
                        break;
                    }
                }
            }

            reconnect_delay = reconnect_delay.saturating_mul(2).min(RECONNECT_MAX_DELAY);
        }

        self.report(AdapterState::Stopped);
        Ok(())
    }
}

#[derive(Debug)]
struct PendingOperation {
    operation: Operation,
    subscriptions: Vec<Subscription>,
}

async fn reconcile_subscriptions<S>(
    writer: &mut S,
    next: HashSet<Subscription>,
    desired: &mut HashSet<Subscription>,
    requested: &mut HashSet<Subscription>,
    pending: &mut HashMap<u64, PendingOperation>,
    request_id: &mut u64,
) -> Result<(), BinanceError>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let removed = requested.difference(&next).cloned().collect::<Vec<_>>();
    let added = next.difference(requested).cloned().collect::<Vec<_>>();

    if !removed.is_empty() {
        let id = send_operation(writer, Operation::Unsubscribe, removed.iter(), request_id).await?;
        pending.insert(
            id,
            PendingOperation {
                operation: Operation::Unsubscribe,
                subscriptions: removed,
            },
        );
    }
    if !added.is_empty() {
        let id = send_operation(writer, Operation::Subscribe, added.iter(), request_id).await?;
        pending.insert(
            id,
            PendingOperation {
                operation: Operation::Subscribe,
                subscriptions: added,
            },
        );
    }

    *desired = next;
    requested.clone_from(desired);
    Ok(())
}

async fn send_operation<'a, S, I>(
    writer: &mut S,
    operation: Operation,
    subscriptions: I,
    request_id: &mut u64,
) -> Result<u64, BinanceError>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    I: IntoIterator<Item = &'a Subscription>,
{
    let id = *request_id;
    let message = subscription_request(operation, subscriptions, id)
        .map_err(|error| BinanceError::Protocol(error.to_string()))?;
    *request_id = request_id.saturating_add(1);
    send_ws(writer, Message::Text(message.into())).await?;
    Ok(id)
}

pub(crate) fn binance_subscriptions(
    subscriptions: HashSet<Subscription>,
) -> Result<HashSet<Subscription>, BinanceError> {
    if subscriptions
        .iter()
        .any(|item| item.venue != Venue::Binance)
    {
        return Err(BinanceError::InvalidSubscription(
            "Binance adapter received a subscription for another venue".into(),
        ));
    }
    if subscriptions
        .iter()
        .any(|item| item.instrument.trim().is_empty())
    {
        return Err(BinanceError::InvalidSubscription(
            "instrument must not be empty".into(),
        ));
    }
    if subscriptions
        .iter()
        .any(|item| item.channel != MarketChannel::BestBidAsk)
    {
        return Err(BinanceError::InvalidSubscription(
            "only best-bid-ask subscriptions are supported".into(),
        ));
    }
    Ok(subscriptions)
}

#[must_use]
pub(crate) fn watched_instruments(subscriptions: &HashSet<Subscription>) -> HashSet<String> {
    subscriptions
        .iter()
        .map(|subscription| subscription.instrument.clone())
        .collect()
}

fn unix_timestamp_ns() -> Result<i64, BinanceError> {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| BinanceError::Clock(error.to_string()))?
        .as_nanos();
    i64::try_from(nanoseconds).map_err(|_| BinanceError::Clock("timestamp does not fit i64".into()))
}

#[derive(Debug)]
enum SessionExit {
    Shutdown,
}

#[derive(Debug, Error)]
pub enum BinanceError {
    #[error("invalid subscription: {0}")]
    InvalidSubscription(String),
    #[error("Binance connection timed out")]
    ConnectTimeout,
    #[error("Binance connection became idle")]
    ConnectionIdle,
    #[error("Binance connection closed")]
    ConnectionClosed,
    #[error("Binance closed the connection: {0}")]
    RemoteClose(String),
    #[error("system clock error: {0}")]
    Clock(String),
    #[error("Binance protocol error: {0}")]
    Protocol(String),
    #[error("Binance realtime market queue closed")]
    MarketQueueClosed,
    #[error("Binance REST poller stopped unexpectedly")]
    RestPollerStopped,
    #[error("Binance background task failed: {0}")]
    Task(String),
    #[error(transparent)]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn websocket_session_cancels_under_queue_backpressure() {
        use arb_domain::{MarketChannel, MarketType, Venue};
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        for market_type in [
            MarketType::Spot,
            MarketType::CrossMargin,
            MarketType::UsdmFutures,
        ] {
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
                "BTCUSDT",
                None,
                1,
                1,
                [100.into(), 1.into(), 101.into(), 1.into()],
            )
            .unwrap();
            market_tx.send(frame).await.unwrap();
            let (status_tx, _status_rx) = mpsc::channel(32);
            let mut desired = HashSet::from([Subscription {
                venue: Venue::Binance,
                market_type,
                instrument: "BTCUSDT".into(),
                channel: MarketChannel::BestBidAsk,
            }]);
            let (_desired_tx, mut desired_rx) = watch::channel(desired.clone());
            let shutdown = CancellationToken::new();
            let task_shutdown = shutdown.clone();
            let mut session = BinanceSession::new(
                BinanceProfile {
                    market_type,
                    ws_url: "ws://unused",
                    log_name: "test",
                },
                status_tx,
            );
            session.market_tx = market_tx;
            let mut task = tokio::spawn(async move {
                session
                    .session(socket, &mut desired, &mut desired_rx, &task_shutdown)
                    .await
            });
            assert!(peer.next().await.unwrap().unwrap().is_text());
            peer.send(Message::Text(
                r#"{"u":1,"s":"BTCUSDT","b":"100","B":"1","a":"101","A":"1"}"#.into(),
            ))
            .await
            .unwrap();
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
    fn rejects_trade_subscription() {
        let subscriptions = HashSet::from([Subscription {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::Trades,
        }]);
        assert!(binance_subscriptions(subscriptions).is_err());
    }

    #[test]
    fn one_subscription_watch_fans_out_to_ws_and_rest_readers() {
        let (desired_tx, mut websocket_rx) = watch::channel(HashSet::new());
        let mut rest_rx = websocket_rx.clone();
        let desired = HashSet::from([Subscription {
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::BestBidAsk,
        }]);

        desired_tx.send_replace(desired.clone());

        assert_eq!(*websocket_rx.borrow_and_update(), desired);
        assert_eq!(*rest_rx.borrow_and_update(), desired);
    }
}
