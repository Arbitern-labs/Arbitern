//! 提供 Hyperliquid 公共 Info/WS 会话、按 DEX 的 REST 辅助行情调度（BBO 仅来自 WS）、执行时 mid 读取及一次性分钟 K 线读取。
//! 输入产品 Profile 与既有订阅 watch，输出原始响应或规范化行情；取消时回收该产品的 REST/WS 活动。
//! 线协议解析复用相邻 protocol，业务订阅所有权、私有账户与订单执行不属于本模块。

use super::protocol::{
    MAX_CANDLE_WINDOW_NS, parse_candle_snapshot, parse_context_rows, parse_contexts_filtered,
    parse_l2_book, parse_mid_price, parse_recent_price, settlement_frames,
};
use adapter_polling::websocket::send as send_ws;
use adapter_polling::{LifecycleReporter, SourceError, unix_timestamp_ns};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{KlinePoint, MarketFrame, MarketType, Subscription};
use arb_ports::AdapterState;
use futures_util::{Sink, SinkExt, StreamExt};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::{mpsc, watch},
    time,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

const INFO_URL: &str = "https://api.hyperliquid.xyz/info";
const WS_URL: &str = "wss://api.hyperliquid.xyz/ws";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(500);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);
const WATCHED_CONTEXT_INTERVAL: Duration = Duration::from_secs(30);
const WATCHED_POLL_CONCURRENCY: usize = 16;

#[derive(Debug, Clone)]
pub(crate) struct PublicMarketProfile {
    pub(crate) market_type: MarketType,
}

impl PublicMarketProfile {
    pub(crate) fn new(market_type: MarketType) -> Self {
        Self { market_type }
    }
}

pub(crate) async fn post_info(client: &Client, body: Value) -> Result<String, SourceError> {
    post_info_at(client, INFO_URL, body).await
}

pub(crate) async fn post_info_at(
    client: &Client,
    info_url: &str,
    body: Value,
) -> Result<String, SourceError> {
    Ok(client
        .post(info_url)
        .json(&body)
        .timeout(Duration::from_secs(15))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?)
}

pub(crate) async fn fetch_mid(
    client: &Client,
    info_url: &str,
    instrument: &str,
) -> Result<rust_decimal::Decimal, SourceError> {
    let dex = instrument.split_once(':').map(|(dex, _)| dex);
    let text = post_info_at(client, info_url, info_body("allMids", dex)).await?;
    Ok(parse_mid_price(&text, instrument)?)
}

pub(crate) async fn fetch_rest_price(
    client: &Client,
    instrument: &str,
) -> Result<rust_decimal::Decimal, SourceError> {
    let text = post_info(client, json!({"type": "recentTrades", "coin": instrument})).await?;
    Ok(parse_recent_price(&text, instrument)?)
}

pub(crate) async fn fetch_minute_candles(
    client: &Client,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, SourceError> {
    if instrument.trim().is_empty() || from_ns < 0 {
        return Err("invalid Hyperliquid candle request".into());
    }
    let (start_ms, end_ms) = candle_time_bounds(from_ns, to_ns)?;
    let text = post_info(
        client,
        json!({
            "type": "candleSnapshot",
            "req": {
                "coin": instrument,
                "interval": "1m",
                "startTime": start_ms,
                "endTime": end_ms,
            }
        }),
    )
    .await?;
    let received = unix_timestamp_ns()?;
    Ok(parse_candle_snapshot(
        &text, instrument, from_ns, to_ns, received,
    )?)
}

fn candle_time_bounds(from_ns: i64, to_ns: i64) -> Result<(i64, i64), SourceError> {
    to_ns
        .checked_sub(from_ns)
        .filter(|width| *width > 0 && *width <= MAX_CANDLE_WINDOW_NS)
        .ok_or("Hyperliquid candle window must be in (0, 24h]")?;
    let start_ms = from_ns / 1_000_000;
    let end_ms = (to_ns - 1) / 1_000_000;
    Ok((start_ms, end_ms))
}

pub(crate) async fn fetch_perp_dexes(client: &Client) -> Result<Vec<Option<String>>, SourceError> {
    let text = post_info(client, json!({"type":"perpDexs"})).await?;
    let root: Value = serde_json::from_str(&text)?;
    parse_perp_dexes(&root)
}

fn parse_perp_dexes(root: &Value) -> Result<Vec<Option<String>>, SourceError> {
    root.as_array()
        .ok_or("Hyperliquid perpDexs response is not an array")?
        .iter()
        .enumerate()
        .map(|(index, row)| {
            if row.is_null() {
                return Ok(None);
            }
            row["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(|name| Some(name.to_owned()))
                .ok_or_else(|| format!("Hyperliquid perpDexs row {index} omitted name").into())
        })
        .collect()
}

pub(crate) fn info_body(kind: &'static str, dex: Option<&str>) -> Value {
    dex.map_or_else(
        || json!({"type":kind}),
        |dex| json!({"type":kind,"dex":dex}),
    )
}

pub(crate) async fn run_public_market(
    profile: PublicMarketProfile,
    desired_rx: watch::Receiver<HashSet<Subscription>>,
    market_tx: mpsc::Sender<MarketFrame>,
    lifecycle: LifecycleReporter,
    shutdown: CancellationToken,
) -> Result<(), SourceError> {
    // Both producers use the product's existing watch and bounded queue. REST internally joins
    // independent DEX context jobs; cancellation drops their requests, and try_join owns REST/WS
    // together so no producer survives this activity.
    let watched = run_watched_rest(
        profile.clone(),
        desired_rx.clone(),
        market_tx.clone(),
        lifecycle.clone(),
        shutdown.clone(),
    );
    let websocket = run_book_websocket(
        profile.clone(),
        desired_rx,
        market_tx.clone(),
        lifecycle.clone(),
        shutdown.clone(),
    );
    tokio::try_join!(watched, websocket)?;
    Ok(())
}

async fn run_watched_rest(
    profile: PublicMarketProfile,
    desired_rx: watch::Receiver<HashSet<Subscription>>,
    market_tx: mpsc::Sender<MarketFrame>,
    lifecycle: LifecycleReporter,
    shutdown: CancellationToken,
) -> Result<(), SourceError> {
    let client = Client::builder().timeout(Duration::from_secs(8)).build()?;
    let context_shutdown = shutdown.clone();
    adapter_polling::rest::run_poll_jobs(
        desired_rx,
        |desired| context_jobs(profile.market_type, desired),
        Some(WATCHED_CONTEXT_INTERVAL),
        WATCHED_POLL_CONCURRENCY,
        shutdown,
        {
            let profile = profile.clone();
            let client = client.clone();
            let market_tx = market_tx.clone();
            let lifecycle = lifecycle.clone();
            let shutdown = context_shutdown;
            move |(dex, allowed): ContextJob| {
                let client = client.clone();
                let market_tx = market_tx.clone();
                let lifecycle = lifecycle.clone();
                let shutdown = shutdown.clone();
                async move {
                    match fetch_context(
                        &client,
                        profile.market_type,
                        dex.as_deref(),
                        &allowed,
                        &market_tx,
                        &lifecycle,
                    )
                    .await
                    {
                        Ok(()) => true,
                        Err(error) => {
                            if is_queue_closed(&error) {
                                shutdown.cancel();
                            }
                            report_protocol(&lifecycle, "watched context", error.as_ref());
                            false
                        }
                    }
                }
            }
        },
    )
    .await;
    Ok(())
}

type ContextJob = (Option<String>, HashSet<String>);

fn context_jobs(market_type: MarketType, desired: &HashSet<Subscription>) -> Vec<ContextJob> {
    if market_type == MarketType::Spot {
        let allowed = instruments(desired);
        return (!allowed.is_empty())
            .then_some((None, allowed))
            .into_iter()
            .collect();
    }
    let mut jobs = instruments_by_dex(&instruments(desired))
        .into_iter()
        .collect::<Vec<_>>();
    jobs.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    jobs
}

/// 选品用 24h 统计：按与 REST 辅助轮询相同的 DEX 分组读取资产上下文，只返回请求的 instrument。
pub(crate) async fn fetch_context_stats(
    client: &Client,
    market_type: MarketType,
    instruments: &[String],
) -> Result<Vec<arb_domain::MarketStats>, SourceError> {
    let allowed = instruments.iter().cloned().collect::<HashSet<_>>();
    let kind = if market_type == MarketType::Spot {
        "spotMetaAndAssetCtxs"
    } else {
        "metaAndAssetCtxs"
    };
    let jobs = if market_type == MarketType::Spot {
        vec![(None, allowed)]
    } else {
        instruments_by_dex(&allowed).into_iter().collect()
    };
    let responses =
        futures_util::future::try_join_all(jobs.iter().map(|(dex, allowed)| async move {
            let text = post_info(client, info_body(kind, dex.as_deref())).await?;
            Ok::<_, SourceError>(parse_contexts_filtered(
                &text,
                market_type,
                unix_timestamp_ns()?,
                allowed,
            )?)
        }))
        .await?;
    Ok(arb_domain::MarketStats::from_pair_frames(
        arb_domain::Venue::Hyperliquid,
        market_type,
        instruments,
        &responses.concat(),
    ))
}

async fn fetch_context(
    client: &Client,
    market_type: MarketType,
    dex: Option<&str>,
    allowed: &HashSet<String>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
) -> Result<(), SourceError> {
    let kind = if market_type == MarketType::Spot {
        "spotMetaAndAssetCtxs"
    } else {
        "metaAndAssetCtxs"
    };
    let text = post_info(client, info_body(kind, dex)).await?;
    let received = unix_timestamp_ns()?;
    let mut frames = filter_frames(
        parse_context_rows(&text, market_type, received, allowed, |symbol, error| {
            lifecycle.report(AdapterState::DataAnomaly {
                symbol: symbol.map(str::to_owned),
                error,
            });
        })?,
        |kind| {
            market_type == MarketType::Futures
                || matches!(
                    kind,
                    arb_domain::TickType::BaseVolume | arb_domain::TickType::QuoteVolume
                )
        },
    );
    if market_type == MarketType::Futures {
        frames.extend(settlement_frames(allowed, received)?);
    }
    send_watched(frames, market_tx, lifecycle).await
}

fn is_queue_closed(error: &SourceError) -> bool {
    error
        .downcast_ref::<PublicMarketError>()
        .is_some_and(|error| matches!(error, PublicMarketError::MarketQueueClosed))
}

async fn send_watched(
    frames: Vec<MarketFrame>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
) -> Result<(), SourceError> {
    for frame in frames {
        market_tx
            .send(frame)
            .await
            .map_err(|_| PublicMarketError::MarketQueueClosed)?;
    }
    lifecycle.connected();
    Ok(())
}

fn filter_frames(
    frames: Vec<MarketFrame>,
    predicate: impl Fn(arb_domain::TickType) -> bool,
) -> Vec<MarketFrame> {
    frames
        .into_iter()
        .filter_map(|frame| frame.filter_values(&predicate))
        .collect()
}
async fn run_book_websocket(
    profile: PublicMarketProfile,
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
            shutdown.run_until_cancelled(time::timeout(CONNECT_TIMEOUT, connect_async(WS_URL))),
        )
        .await
        else {
            return Ok(());
        };
        let result = match connection {
            Ok(Ok((socket, _))) => {
                reconnect_delay = RECONNECT_INITIAL_DELAY;
                run_book_session(
                    profile.clone(),
                    socket,
                    &mut desired,
                    &mut desired_rx,
                    &market_tx,
                    &lifecycle,
                    &shutdown,
                )
                .await
            }
            Ok(Err(error)) => Err(PublicMarketError::WebSocket(error)),
            Err(_) => Err(PublicMarketError::ConnectTimeout),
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
            tracing::warn!(market_type = profile.market_type.as_str(), %error,
                "Hyperliquid public websocket session ended");
            let sleep = time::sleep(delay);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return Ok(()),
                    () = &mut sleep => break,
                    changed = desired_rx.changed() => {
                        if changed.is_err() { return Ok(()); }
                        desired = instruments(&desired_rx.borrow_and_update());
                    }
                }
            }
            reconnect_delay = reconnect_delay.saturating_mul(2).min(RECONNECT_MAX_DELAY);
        }
    }
}

async fn run_book_session(
    profile: PublicMarketProfile,
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    desired: &mut HashSet<String>,
    desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
    shutdown: &CancellationToken,
) -> Result<(), PublicMarketError> {
    let (mut writer, mut reader) = socket.split();
    // Cancellation covers subscription writes and frame-queue backpressure as well as reads.
    let result = shutdown.run_until_cancelled(async {
    lifecycle.connected();
    send_book_operations(&mut writer, "subscribe", desired).await?;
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
                if changed.is_err() { return Ok(()); }
                let next = instruments(&desired_rx.borrow_and_update());
                let removed = desired.difference(&next).cloned().collect::<HashSet<_>>();
                let added = next.difference(desired).cloned().collect::<HashSet<_>>();
                send_book_operations(&mut writer, "unsubscribe", &removed).await?;
                send_book_operations(&mut writer, "subscribe", &added).await?;
                *desired = next;
            }
            _ = heartbeat.tick() => {
                send_ws(&mut writer, Message::Text(r#"{"method":"ping"}"#.into())).await?;
            }
            () = &mut idle => return Err(PublicMarketError::ConnectionIdle),
            message = reader.next() => {
                let Some(message) = message else { return Err(PublicMarketError::ConnectionClosed); };
                idle.as_mut().reset(time::Instant::now() + adapter_polling::websocket::IDLE_TIMEOUT);
                match message? {
                    Message::Text(text) => process_book_text(&profile, &text, desired, market_tx, lifecycle).await?,
                    Message::Binary(bytes) => {
                        let text = std::str::from_utf8(&bytes)
                            .map_err(|error| PublicMarketError::Protocol(error.to_string()))?;
                        process_book_text(&profile, text, desired, market_tx, lifecycle).await?;
                    }
                    Message::Ping(payload) => send_ws(&mut writer, Message::Pong(payload)).await?,
                    Message::Close(frame) => return Err(PublicMarketError::RemoteClose(
                        frame.map_or_else(|| "without close frame".into(), |value| value.to_string())
                    )),
                    Message::Pong(_) | Message::Frame(_) => {}
                }
            }
        }
    }
    }).await.unwrap_or(Ok(()));
    let _ = time::timeout(Duration::from_secs(1), writer.send(Message::Close(None))).await;
    result
}

async fn process_book_text(
    profile: &PublicMarketProfile,
    text: &str,
    desired: &HashSet<String>,
    market_tx: &mpsc::Sender<MarketFrame>,
    lifecycle: &LifecycleReporter,
) -> Result<(), PublicMarketError> {
    let root: Value = serde_json::from_str(text)?;
    let Some(channel) = root["channel"].as_str() else {
        return Ok(());
    };
    if channel != "l2Book" {
        return Ok(());
    }
    let Some(data) = root.get("data") else {
        lifecycle.report(AdapterState::DataAnomaly {
            symbol: None,
            error: DataParseError::missing("data"),
        });
        return Ok(());
    };
    let Some(coin) = data["coin"].as_str().filter(|coin| !coin.is_empty()) else {
        lifecycle.report(AdapterState::DataAnomaly {
            symbol: None,
            error: if data.get("coin").is_some() {
                DataParseError::unparseable("coin")
            } else {
                DataParseError::missing("coin")
            },
        });
        return Ok(());
    };
    if !desired.contains(coin) {
        return Ok(());
    }
    let received =
        unix_timestamp_ns().map_err(|error| PublicMarketError::Protocol(error.to_string()))?;
    let frames = match parse_l2_book(&data.to_string(), profile.market_type, received) {
        Ok(frames) => frames,
        Err(error) => {
            lifecycle.report(AdapterState::DataAnomaly {
                symbol: Some(coin.to_owned()),
                error: error.book_data_error(),
            });
            return Ok(());
        }
    };
    for frame in frames {
        market_tx
            .send(frame)
            .await
            .map_err(|_| PublicMarketError::MarketQueueClosed)?;
    }
    lifecycle.observed_instrument(coin);
    Ok(())
}

async fn send_book_operations<S>(
    writer: &mut S,
    method: &str,
    instruments: &HashSet<String>,
) -> Result<(), PublicMarketError>
where
    S: Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let mut instruments = instruments.iter().collect::<Vec<_>>();
    instruments.sort_unstable();
    for coin in instruments {
        send_ws(
            writer,
            Message::Text(
                json!({
                    "method":method,
                    "subscription":{"type":"l2Book","coin":coin,"fast":true}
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

fn instruments_by_dex(instruments: &HashSet<String>) -> HashMap<Option<String>, HashSet<String>> {
    let mut output = HashMap::new();
    for instrument in instruments {
        let dex = instrument.split_once(':').map(|(dex, _)| dex.to_owned());
        output
            .entry(dex)
            .or_insert_with(HashSet::new)
            .insert(instrument.clone());
    }
    output
}

fn report_protocol(lifecycle: &LifecycleReporter, label: &str, error: &dyn std::error::Error) {
    lifecycle.report(AdapterState::ProtocolError(format!(
        "Hyperliquid {label}: {error}"
    )));
}

#[derive(Debug, Error)]
enum PublicMarketError {
    #[error(transparent)]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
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
    #[error("market frame queue closed")]
    MarketQueueClosed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn websocket_session_cancels_under_queue_backpressure() {
        use arb_domain::{MarketChannel, Venue};
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        for market_type in [MarketType::Futures, MarketType::Spot] {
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
                Venue::Hyperliquid,
                market_type,
                "BTC",
                None,
                1,
                1,
                [100.into(), 1.into(), 101.into(), 1.into()],
            )
            .unwrap();
            market_tx.send(frame).await.unwrap();
            let (status_tx, _status_rx) = mpsc::channel(32);
            let lifecycle = LifecycleReporter::new(Venue::Hyperliquid, market_type, status_tx);
            let (_desired_tx, mut desired_rx) = watch::channel(HashSet::from([Subscription {
                venue: Venue::Hyperliquid,
                market_type,
                instrument: "BTC".into(),
                channel: MarketChannel::BestBidAsk,
            }]));
            let shutdown = CancellationToken::new();
            let task_shutdown = shutdown.clone();
            let mut task = tokio::spawn(async move {
                run_book_session(
                    PublicMarketProfile::new(market_type),
                    socket,
                    &mut HashSet::from(["BTC".into()]),
                    &mut desired_rx,
                    &market_tx,
                    &lifecycle,
                    &task_shutdown,
                )
                .await
            });
            assert!(peer.next().await.unwrap().unwrap().is_text());
            peer.send(Message::Text(r#"{"channel":"l2Book","data":{"coin":"BTC","time":1000,"levels":[[{"px":"100","sz":"1","n":1}],[{"px":"101","sz":"1","n":1}]]}}"#.into())).await.unwrap();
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
    fn rejects_candle_windows_over_24_hours_before_network_access() {
        assert!(candle_time_bounds(0, MAX_CANDLE_WINDOW_NS + 1).is_err());
    }

    #[test]
    fn groups_default_and_named_perp_dex_instruments() {
        let desired = HashSet::from(["BTC".to_owned(), "xyz:XYZ100".to_owned()]);
        let grouped = instruments_by_dex(&desired);
        assert_eq!(grouped[&None], HashSet::from(["BTC".to_owned()]));
        assert_eq!(
            grouped[&Some("xyz".to_owned())],
            HashSet::from(["xyz:XYZ100".to_owned()])
        );
    }

    #[test]
    fn context_jobs_keep_spot_batch_and_perp_dex_keys() {
        let desired = HashSet::from([
            Subscription {
                venue: arb_domain::Venue::Hyperliquid,
                market_type: MarketType::Spot,
                instrument: "BTC".into(),
                channel: arb_domain::MarketChannel::BestBidAsk,
            },
            Subscription {
                venue: arb_domain::Venue::Hyperliquid,
                market_type: MarketType::Spot,
                instrument: "xyz:XYZ100".into(),
                channel: arb_domain::MarketChannel::BestBidAsk,
            },
        ]);
        let spot = context_jobs(MarketType::Spot, &desired);
        assert_eq!(
            spot,
            vec![(None, HashSet::from(["BTC".into(), "xyz:XYZ100".into()]))]
        );
        let futures = context_jobs(MarketType::Futures, &desired);
        assert_eq!(futures.len(), 2);
        assert_eq!(futures[0].0, None);
        assert_eq!(futures[0].1, HashSet::from(["BTC".into()]));
        assert_eq!(futures[1].0, Some("xyz".into()));
        assert_eq!(futures[1].1, HashSet::from(["xyz:XYZ100".into()]));
    }

    #[test]
    fn builds_default_and_named_dex_payloads() {
        assert_eq!(info_body("allMids", None), json!({"type":"allMids"}));
        assert_eq!(
            info_body("allMids", Some("xyz")),
            json!({"type":"allMids","dex":"xyz"})
        );
    }

    #[test]
    fn preserves_official_perp_dex_indexes_without_inserting_a_slot() {
        let dexes = parse_perp_dexes(&json!([null, {"name":"xyz"}])).unwrap();
        assert_eq!(dexes, vec![None, Some("xyz".to_owned())]);
    }

    #[test]
    fn rejects_a_named_perp_dex_without_a_name() {
        let error = parse_perp_dexes(&json!([null, {}])).unwrap_err();
        assert!(error.to_string().contains("row 1 omitted name"));
    }
}
