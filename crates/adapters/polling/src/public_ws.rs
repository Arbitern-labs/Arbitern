//! 为公共 BBO 协议提供可取消的 WS 会话、订退订差量、心跳、重连及有界队列投递。
//! 每个产品传入独占协议实例、既有 desired watch 和 Sender；收到有效帧后才报告订阅可用。
//! 交易所 URL、wire 编解码与单位换算由产品协议负责；本模块不读写 Store、不处理账户或订单。

use crate::websocket::{IDLE_TIMEOUT, send};
use crate::{LifecycleReporter, PublicDataError, RetryBackoff, SourceError, unix_timestamp_ns};
use arb_domain::{MarketFrame, MarketType, Subscription, TickType, Venue, market_pair_id};
use arb_ports::AdapterState;
use async_trait::async_trait;
use futures_util::StreamExt;
use rust_decimal::Decimal;
use std::{collections::HashSet, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{mpsc, watch},
    time,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Wire behavior supplied by each exchange; instances and any mapping caches belong to one product.
#[async_trait]
pub trait BboProtocol: Send {
    fn url(&self) -> &str;
    /// # Errors
    /// Returns malformed identity, metadata or subscription-encoding errors.
    async fn subscription_messages(
        &mut self,
        instruments: &[String],
        subscribe: bool,
    ) -> Result<Vec<String>, SourceError>;
    fn heartbeat(&self) -> String;
    /// # Errors
    /// Returns a service rejection or invalid public BBO payload; the runtime reconnects.
    fn parse(
        &mut self,
        text: &str,
        received: i64,
    ) -> Result<Vec<(String, MarketFrame)>, SourceError>;
    /// Clear connection-scoped state before a fresh session. Product metadata may remain cached.
    fn reset(&mut self) {}
}

/// Runs the WS producer alongside the existing REST producer until cancellation or queue closure.
///
/// # Errors
/// Exchange/transport failures are reported and retried; terminal queue/watch closure returns Ok.
#[allow(clippy::implicit_hasher)]
pub async fn run_bbo_stream(
    mut protocol: impl BboProtocol,
    mut desired_rx: watch::Receiver<HashSet<Subscription>>,
    market_tx: mpsc::Sender<MarketFrame>,
    lifecycle: LifecycleReporter,
    shutdown: CancellationToken,
) -> Result<(), SourceError> {
    // 1. Wait for an owned subscription; the caller owns this long-running producer and joins it
    // after cancelling the shared product token. No independent subscription watch is created.
    let mut backoff = RetryBackoff::new();
    loop {
        if shutdown.is_cancelled() || market_tx.is_closed() {
            return Ok(());
        }
        if desired_rx.borrow().is_empty() {
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                () = market_tx.closed() => return Ok(()),
                changed = desired_rx.changed() => {
                    if changed.is_err() { return Ok(()); }
                }
            }
            continue;
        }
        protocol.reset();
        // 2. Cancellation covers connect as well as protocol metadata preparation, socket writes
        // and queue backpressure. Reconnection always snapshots the latest desired subscriptions.
        let connection = tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            () = market_tx.closed() => return Ok(()),
            result = time::timeout(IO_TIMEOUT, connect_async(protocol.url())) => result,
        };
        let mut observed = false;
        let result = match connection {
            Ok(Ok((mut socket, _))) => {
                lifecycle.connected();
                let result = tokio::select! {
                    () = shutdown.cancelled() => Ok(()),
                    () = market_tx.closed() => Ok(()),
                    result = session(&mut socket, &mut protocol, &mut desired_rx,
                        &market_tx, &lifecycle, &mut observed) => result,
                };
                // 3. Bound the close handshake; then return or retry. The parent joins this producer
                // before completing shutdown, while its consumer drains already-submitted frames.
                let _ = time::timeout(Duration::from_secs(1), socket.close(None)).await;
                result
            }
            Ok(Err(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        };
        if shutdown.is_cancelled() || market_tx.is_closed() || result.is_ok() {
            return Ok(());
        }
        if observed {
            backoff.reset();
        }
        let delay = backoff.next_delay();
        if let Err(error) = result {
            let reason = format!("public BBO WS {}: {error}", protocol.url());
            lifecycle.report(AdapterState::ProtocolError(reason.clone()));
            lifecycle.reconnecting(u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX), reason);
        }
        tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            () = market_tx.closed() => return Ok(()),
            () = time::sleep(delay) => {},
        }
    }
}

async fn session(
    socket: &mut Socket,
    protocol: &mut impl BboProtocol,
    desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
    observed: &mut bool,
) -> Result<(), SourceError> {
    let mut requested = instruments(&desired_rx.borrow_and_update());
    send_subscriptions(socket, protocol, requested.iter().cloned().collect(), true).await?;
    let mut heartbeat = time::interval_at(
        time::Instant::now() + HEARTBEAT_INTERVAL,
        HEARTBEAT_INTERVAL,
    );
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let idle = time::sleep(IDLE_TIMEOUT);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            changed = desired_rx.changed() => {
                if changed.is_err() { return Ok(()); }
                let next = instruments(&desired_rx.borrow_and_update());
                let removed = requested.difference(&next).cloned().collect();
                let added = next.difference(&requested).cloned().collect();
                send_subscriptions(socket, protocol, removed, false).await?;
                send_subscriptions(socket, protocol, added, true).await?;
                requested = next;
            }
            _ = heartbeat.tick() => send(socket, Message::Text(protocol.heartbeat().into())).await?,
            () = &mut idle => return Err("public BBO websocket idle timeout".into()),
            message = socket.next() => {
                let message = message.ok_or("public BBO websocket ended")??;
                idle.as_mut().reset(time::Instant::now() + IDLE_TIMEOUT);
                let text = match message {
                    Message::Text(text) => text.to_string(),
                    Message::Binary(bytes) => String::from_utf8(bytes.to_vec())?,
                    Message::Ping(payload) => { send(socket, Message::Pong(payload)).await?; continue; }
                    Message::Close(_) => return Err("public BBO websocket closed by peer".into()),
                    Message::Pong(_) | Message::Frame(_) => continue,
                };
                let parsed = match protocol.parse(&text, unix_timestamp_ns()?) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        if let Some(data_error) = error.downcast_ref::<PublicDataError>() {
                            lifecycle.report(AdapterState::DataAnomaly {
                                symbol: data_error.symbol.clone(),
                                error: data_error.error,
                            });
                            continue;
                        }
                        return Err(error);
                    }
                };
                for (instrument, frame) in parsed {
                    // Check the live watch, not merely the last sent request: a frame already in
                    // flight must not revive a removed subscription or cross a product identity.
                    if desired_rx.borrow().iter().any(|item| item.instrument == instrument
                        && frame.pair_id == market_pair_id(item.venue, item.market_type, &instrument)) {
                        market_tx.send(frame).await.map_err(|_| "public BBO queue closed")?;
                        lifecycle.observed_instrument(&instrument);
                        *observed = true;
                    }
                }
            }
        }
    }
}

async fn send_subscriptions(
    socket: &mut Socket,
    protocol: &mut impl BboProtocol,
    mut instruments: Vec<String>,
    subscribe: bool,
) -> Result<(), SourceError> {
    if instruments.is_empty() {
        return Ok(());
    }
    instruments.sort_unstable();
    let messages = time::timeout(
        IO_TIMEOUT,
        protocol.subscription_messages(&instruments, subscribe),
    )
    .await??;
    for message in messages {
        send(socket, Message::Text(message.into())).await?;
    }
    Ok(())
}

fn instruments(desired: &HashSet<Subscription>) -> HashSet<String> {
    desired.iter().map(|item| item.instrument.clone()).collect()
}

/// Construct an executable, atomic four-value BBO after exchange-specific unit normalization.
///
/// # Errors
/// Rejects empty/invalid identities, nonpositive prices/sizes, crossed quotes and invalid time.
pub fn bbo_frame(
    venue: Venue,
    market: MarketType,
    instrument: &str,
    sequence: Option<u64>,
    time_ns: i64,
    received_ns: i64,
    values: [Decimal; 4],
) -> Result<MarketFrame, SourceError> {
    if instrument.trim().is_empty()
        || time_ns <= 0
        || values.iter().any(|value| *value <= Decimal::ZERO)
        || values[0] > values[2]
    {
        return Err(format!(
            "invalid public BBO for {}:{}:{instrument}",
            venue.as_str(),
            market.as_str()
        )
        .into());
    }
    Ok(MarketFrame::new(
        market_pair_id(venue, market, instrument),
        sequence,
        time_ns,
        received_ns.saturating_sub(time_ns),
        [
            (TickType::BidPrice, values[0]),
            (TickType::BidSize, values[1]),
            (TickType::AskPrice, values[2]),
            (TickType::AskSize, values[3]),
        ],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::MarketChannel;
    use futures_util::SinkExt;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    struct TestProtocol(String);

    #[async_trait]
    impl BboProtocol for TestProtocol {
        fn url(&self) -> &str {
            &self.0
        }
        async fn subscription_messages(
            &mut self,
            instruments: &[String],
            subscribe: bool,
        ) -> Result<Vec<String>, SourceError> {
            Ok(vec![format!(
                "{}:{}",
                if subscribe { "sub" } else { "unsub" },
                instruments.join(",")
            )])
        }
        fn heartbeat(&self) -> String {
            "ping".into()
        }
        fn parse(
            &mut self,
            text: &str,
            received: i64,
        ) -> Result<Vec<(String, MarketFrame)>, SourceError> {
            if text == "ack" {
                return Ok(Vec::new());
            }
            Ok(vec![(
                text.into(),
                bbo_frame(
                    Venue::Bybit,
                    MarketType::Spot,
                    text,
                    Some(7),
                    received,
                    received,
                    [100.into(), 2.into(), 101.into(), 3.into()],
                )?,
            )])
        }
    }

    fn subscription(instrument: &str) -> Subscription {
        Subscription {
            venue: Venue::Bybit,
            market_type: MarketType::Spot,
            instrument: instrument.into(),
            channel: MarketChannel::BestBidAsk,
        }
    }

    #[test]
    fn bbo_is_atomic_exact_and_rejects_invalid_quotes() {
        let values = [
            Decimal::new(123_456_789, 7),
            Decimal::new(123, 8),
            Decimal::new(123_456_790, 7),
            Decimal::new(456, 8),
        ];
        let frame = bbo_frame(
            Venue::Bybit,
            MarketType::Spot,
            "BTCUSDT",
            Some(7),
            100,
            110,
            values,
        )
        .unwrap();
        assert_eq!(
            frame.pair_id,
            market_pair_id(Venue::Bybit, MarketType::Spot, "BTCUSDT")
        );
        assert_eq!(
            frame
                .values()
                .iter()
                .map(|value| value.value())
                .collect::<Vec<_>>(),
            values
        );
        assert_eq!(frame.timeliness_ns, 10);
        for bad in [
            [100.into(), 0.into(), 101.into(), 1.into()],
            [102.into(), 1.into(), 101.into(), 1.into()],
            [100.into(), 1.into(), 101.into(), (-1).into()],
        ] {
            assert!(
                bbo_frame(
                    Venue::Bybit,
                    MarketType::Spot,
                    "BTCUSDT",
                    None,
                    100,
                    110,
                    bad
                )
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn stream_tracks_desired_reconnects_and_cancels_under_backpressure() {
        time::timeout(Duration::from_secs(10), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let protocol = TestProtocol(format!("ws://{}", listener.local_addr().unwrap()));
            let initial = HashSet::from([subscription("BTCUSDT")]);
            let (desired_tx, desired_rx) = watch::channel(initial.clone());
            let (market_tx, mut market_rx) = mpsc::channel(1);
            let (status_tx, mut status_rx) = mpsc::channel(32);
            let lifecycle = LifecycleReporter::new(Venue::Bybit, MarketType::Spot, status_tx);
            lifecycle.set_desired(initial);
            let shutdown = CancellationToken::new();
            let task = tokio::spawn(run_bbo_stream(
                protocol,
                desired_rx,
                market_tx,
                lifecycle.clone(),
                shutdown.clone(),
            ));
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            assert_eq!(
                socket.next().await.unwrap().unwrap().to_text().unwrap(),
                "sub:BTCUSDT"
            );
            socket.send(Message::Text("ack".into())).await.unwrap();
            socket
                .send(Message::Text("UNWATCHED".into()))
                .await
                .unwrap();
            socket.send(Message::Text("BTCUSDT".into())).await.unwrap();
            let frame = market_rx.recv().await.unwrap();
            assert_eq!(frame.values().len(), 4);
            assert_eq!(
                frame.pair_id,
                market_pair_id(Venue::Bybit, MarketType::Spot, "BTCUSDT")
            );
            let mut subscribed = Vec::new();
            while let Ok(status) = status_rx.try_recv() {
                if let AdapterState::Subscribed(item) = status.state {
                    subscribed.push(item.instrument);
                }
            }
            assert_eq!(subscribed, ["BTCUSDT"]);

            let next = HashSet::from([subscription("BTCUSDT"), subscription("ETHUSDT")]);
            lifecycle.set_desired(next.clone());
            desired_tx.send_replace(next);
            assert_eq!(
                socket.next().await.unwrap().unwrap().to_text().unwrap(),
                "sub:ETHUSDT"
            );
            let next = HashSet::from([subscription("ETHUSDT")]);
            lifecycle.set_desired(next.clone());
            desired_tx.send_replace(next);
            assert_eq!(
                socket.next().await.unwrap().unwrap().to_text().unwrap(),
                "unsub:BTCUSDT"
            );
            socket.send(Message::Text("BTCUSDT".into())).await.unwrap();
            socket.send(Message::Text("ETHUSDT".into())).await.unwrap();
            assert_eq!(
                market_rx.recv().await.unwrap().pair_id,
                market_pair_id(Venue::Bybit, MarketType::Spot, "ETHUSDT")
            );
            socket.close(None).await.unwrap();
            drop(socket);

            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            assert_eq!(
                socket.next().await.unwrap().unwrap().to_text().unwrap(),
                "sub:ETHUSDT"
            );
            socket.send(Message::Text("ETHUSDT".into())).await.unwrap();
            socket.send(Message::Text("ETHUSDT".into())).await.unwrap();
            // Once the first frame fills the queue, the next send must remain cancellable.
            while market_rx.is_empty() {
                tokio::task::yield_now().await;
            }
            shutdown.cancel();
            time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(market_rx.recv().await.unwrap().values().len(), 4);
        })
        .await
        .unwrap();
    }
}
