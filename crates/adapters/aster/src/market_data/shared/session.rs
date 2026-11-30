//! Aster Futures 与 Spot 公共行情生命周期和协议归一化。
//!
//! 本模块管理每个市场独立的 WebSocket BBO 会话、订阅重协调、重连
//! 与独立 REST 元数据刷新，并提供不触碰运行时状态的一次性价格、交易规则、闭合 1m 成交 K 线，
//! 以及 Futures 1m 溢价指数与已结算资金费率历史查询；
//! 将外部 JSON 写成统一 `MarketFrame` 或 `ReferenceData`，不处理私有账户、订单签名或交易执行。

use crate::{
    discovery::catalog::{filter_decimal, notional_filter},
    shared::{FUTURES_BASE, SPOT_BASE},
};
use adapter_polling::websocket::send as send_ws;
use arb_domain::{
    FundingRateQuote, HistoricalRatePoint, InstrumentKind, InstrumentMetadata,
    InstrumentTradingStatus, KlinePoint, MarketChannel, MarketFrame, MarketType, ReferenceData,
    RiskLimitSource, Subscription, TickType, Venue, market_pair, market_pair_id,
};
use arb_ports::{
    AdapterCommand, AdapterState, AdapterStatus, MarketStoreWriter, RateHistoryKind,
    RateHistoryUnsupported,
};
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    str::FromStr,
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
const METADATA_POLL_INTERVAL: Duration = Duration::from_mins(10);
const MARKET_QUEUE_CAPACITY: usize = 8192;

#[derive(Debug, Clone, Copy)]
pub(crate) struct AsterMarketProfile {
    market_type: MarketType,
    ws_url: &'static str,
    rest_base: &'static str,
    price_path: &'static str,
    klines_path: &'static str,
    exchange_info_path: &'static str,
    log_name: &'static str,
}

pub(crate) const FUTURES_PROFILE: AsterMarketProfile = AsterMarketProfile {
    market_type: MarketType::Futures,
    ws_url: "wss://fstream.asterdex.com/stream",
    rest_base: FUTURES_BASE,
    price_path: "/fapi/v3/ticker/price",
    klines_path: "/fapi/v3/klines",
    exchange_info_path: "/fapi/v3/exchangeInfo",
    log_name: "aster-futures",
};

pub(crate) const SPOT_PROFILE: AsterMarketProfile = AsterMarketProfile {
    market_type: MarketType::Spot,
    ws_url: "wss://sstream.asterdex.com/stream",
    rest_base: SPOT_BASE,
    price_path: "/api/v3/ticker/price",
    klines_path: "/api/v3/klines",
    exchange_info_path: "/api/v3/exchangeInfo",
    log_name: "aster-spot",
};

const REST_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const METADATA_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MINUTE_NS: i64 = 60_000_000_000;
const MAX_CANDLE_WINDOW_NS: i64 = 86_400_000_000_000;
const CANDLE_LIMIT: &str = "1440";

/// Fetches one Aster price and instrument-rule snapshot without touching runtime state.
pub(crate) async fn fetch_rest_snapshot(
    profile: AsterMarketProfile,
    subscription: &Subscription,
) -> Result<(InstrumentMetadata, Decimal), Box<dyn Error + Send + Sync>> {
    validate_subscription(profile, subscription)?;

    let client = Client::builder().timeout(REST_REQUEST_TIMEOUT).build()?;
    let instrument = subscription.instrument.as_str();
    let price_query = [("symbol", instrument)];
    let (price, metadata) = tokio::try_join!(
        request(
            profile,
            &client,
            profile.price_path,
            &price_query,
            REST_REQUEST_TIMEOUT,
        ),
        fetch_instrument_metadata(profile, subscription),
    )?;
    let last_price = parse_price_ticker(&price.0, instrument)?;
    Ok((metadata, last_price))
}

/// Fetches one Aster instrument's rules without requesting a ticker.
pub(crate) async fn fetch_instrument_metadata(
    profile: AsterMarketProfile,
    subscription: &Subscription,
) -> Result<InstrumentMetadata, AsterMarketError> {
    validate_subscription(profile, subscription)?;
    let client = Client::builder()
        .timeout(METADATA_REQUEST_TIMEOUT)
        .build()?;
    let metadata = fetch_metadata(profile, &client).await?;
    select_metadata(metadata, profile, subscription.instrument.as_str())
}

fn validate_subscription(
    profile: AsterMarketProfile,
    subscription: &Subscription,
) -> Result<(), AsterMarketError> {
    if subscription.venue != Venue::Aster
        || subscription.market_type != profile.market_type
        || subscription.instrument.trim().is_empty()
    {
        return Err(AsterMarketError::InvalidSubscription(format!(
            "expected Aster {:?} with a non-empty instrument, got {:?} {:?} {}",
            profile.market_type,
            subscription.venue,
            subscription.market_type,
            subscription.instrument,
        )));
    }
    Ok(())
}

fn select_metadata(
    events: Vec<ReferenceData>,
    profile: AsterMarketProfile,
    instrument: &str,
) -> Result<InstrumentMetadata, AsterMarketError> {
    events
        .into_iter()
        .find_map(|event| match event {
            ReferenceData::Instrument(metadata)
                if metadata.venue == Venue::Aster
                    && metadata.market_type == profile.market_type
                    && metadata.instrument == instrument =>
            {
                Some(*metadata)
            }
            _ => None,
        })
        .ok_or_else(|| {
            AsterMarketError::Protocol(format!(
                "missing Aster instrument metadata for {instrument}"
            ))
        })
}

/// Fetches closed one-minute trade candles for one Aster product without touching runtime state.
pub(crate) async fn fetch_minute_candles(
    profile: AsterMarketProfile,
    subscription: &Subscription,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, Box<dyn Error + Send + Sync>> {
    validate_candle_request(profile, subscription, from_ns, to_ns)?;
    let client = Client::builder().timeout(REST_REQUEST_TIMEOUT).build()?;
    let start_ms = from_ns / 1_000_000;
    let end_ms = (to_ns - 1) / 1_000_000;
    let symbol = subscription.instrument.as_str();
    let start = start_ms.to_string();
    let end = end_ms.to_string();
    let query = [
        ("symbol", symbol),
        ("interval", "1m"),
        ("startTime", start.as_str()),
        ("endTime", end.as_str()),
        ("limit", CANDLE_LIMIT),
    ];
    let (text, received_timestamp_ns) = request(
        profile,
        &client,
        profile.klines_path,
        &query,
        REST_REQUEST_TIMEOUT,
    )
    .await?;
    Ok(parse_klines(&text, from_ns, to_ns, received_timestamp_ns)?)
}

/// Fetches one Aster Futures funding record and the first mark-price candle after the target hour.
pub(crate) async fn fetch_funding_quote(
    profile: AsterMarketProfile,
    subscription: &Subscription,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, Box<dyn Error + Send + Sync>> {
    validate_subscription(profile, subscription)?;
    if profile.market_type != MarketType::Futures {
        return Err(AsterMarketError::Protocol(
            "funding history is only available for Aster Futures".into(),
        )
        .into());
    }
    let client = Client::builder().timeout(REST_REQUEST_TIMEOUT).build()?;
    let symbol = subscription.instrument.as_str();
    let funding_query = [("symbol", symbol), ("limit", "24")];
    let end_ms = target_ns
        .checked_div(1_000_000)
        .and_then(|value| value.checked_add(15_000))
        .ok_or_else(|| AsterMarketError::Protocol("funding timestamp out of range".into()))?;
    let end = end_ms.to_string();
    let mark_query = [
        ("symbol", symbol),
        ("endTime", end.as_str()),
        ("interval", "1m"),
        ("limit", "1"),
    ];
    let (funding, mark) = tokio::try_join!(
        request(
            profile,
            &client,
            "/fapi/v3/fundingRate",
            &funding_query,
            REST_REQUEST_TIMEOUT,
        ),
        request(
            profile,
            &client,
            "/fapi/v3/markPriceKlines",
            &mark_query,
            REST_REQUEST_TIMEOUT,
        ),
    )?;
    Ok(parse_funding_quote(&funding.0, &mark.0, target_ns)?)
}

/// Fetches Aster Futures 1m premium-index closes or settled funding rates for one window.
pub(crate) async fn fetch_rate_history(
    profile: AsterMarketProfile,
    subscription: &Subscription,
    kind: RateHistoryKind,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<HistoricalRatePoint>, Box<dyn Error + Send + Sync>> {
    validate_candle_request(profile, subscription, from_ns, to_ns)?;
    if profile.market_type != MarketType::Futures {
        return Err(Box::new(RateHistoryUnsupported(kind)));
    }
    let client = Client::builder().timeout(REST_REQUEST_TIMEOUT).build()?;
    let symbol = subscription.instrument.as_str();
    let start = (from_ns / 1_000_000).to_string();
    let end = ((to_ns - 1) / 1_000_000).to_string();
    let (path, limit) = match kind {
        RateHistoryKind::PremiumIndex => ("/fapi/v3/premiumIndexKlines", CANDLE_LIMIT),
        RateHistoryKind::SettledFunding => ("/fapi/v3/fundingRate", "1000"),
    };
    let mut query = vec![
        ("symbol", symbol),
        ("startTime", start.as_str()),
        ("endTime", end.as_str()),
        ("limit", limit),
    ];
    if kind == RateHistoryKind::PremiumIndex {
        query.push(("interval", "1m"));
    }
    let (text, received) = request(profile, &client, path, &query, REST_REQUEST_TIMEOUT).await?;
    Ok(match kind {
        RateHistoryKind::PremiumIndex => {
            adapter_polling::kline_close_points(parse_klines(&text, from_ns, to_ns, received)?)
        }
        RateHistoryKind::SettledFunding => parse_funding_points(&text)?,
    })
}

fn parse_funding_points(text: &str) -> Result<Vec<HistoricalRatePoint>, AsterMarketError> {
    let items: Vec<Value> = serde_json::from_str(text)?;
    items
        .iter()
        .map(|item| {
            let time = item["fundingTime"]
                .as_i64()
                .and_then(|value| value.checked_mul(1_000_000))
                .ok_or_else(|| AsterMarketError::Protocol("fundingTime is invalid".into()))?;
            Ok(HistoricalRatePoint {
                time,
                value: decimal("fundingRate", string_field(item, "fundingRate")?)?,
            })
        })
        .collect()
}

fn parse_funding_quote(
    funding_text: &str,
    mark_text: &str,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, AsterMarketError> {
    let funding: Vec<Value> = serde_json::from_str(funding_text)?;
    let Some(funding) = funding.into_iter().next() else {
        return Ok(None);
    };
    let mark: Vec<Vec<Value>> = serde_json::from_str(mark_text)?;
    let Some(row) = mark.into_iter().next() else {
        return Ok(None);
    };
    if row.len() < 2 {
        return Err(AsterMarketError::Protocol(
            "markPriceKlines row omitted open price".into(),
        ));
    }
    let funding_time = funding["fundingTime"]
        .as_i64()
        .or_else(|| funding["fundingTime"].as_str()?.parse().ok())
        .ok_or_else(|| AsterMarketError::Protocol("fundingTime is invalid".into()))?;
    let rate = decimal("fundingRate", string_field(&funding, "fundingRate")?)?;
    let mark_price = decimal(
        "markPriceKlines.open",
        row[1]
            .as_str()
            .ok_or_else(|| AsterMarketError::Protocol("markPriceKlines open is invalid".into()))?,
    )?;
    let quote = FundingRateQuote {
        rate,
        mark_price,
        timestamp_ns: funding_time
            .checked_mul(1_000_000)
            .ok_or_else(|| AsterMarketError::Protocol("fundingTime is out of range".into()))?,
    };
    Ok(quote.is_valid_for(target_ns).then_some(quote))
}

fn validate_candle_request(
    profile: AsterMarketProfile,
    subscription: &Subscription,
    from_ns: i64,
    to_ns: i64,
) -> Result<(), AsterMarketError> {
    if subscription.venue != Venue::Aster
        || subscription.market_type != profile.market_type
        || subscription.instrument.trim().is_empty()
    {
        return Err(AsterMarketError::InvalidSubscription(format!(
            "expected Aster {:?} with a non-empty instrument, got {:?} {:?} {}",
            profile.market_type,
            subscription.venue,
            subscription.market_type,
            subscription.instrument,
        )));
    }
    to_ns
        .checked_sub(from_ns)
        .filter(|width| *width > 0 && *width <= MAX_CANDLE_WINDOW_NS)
        .ok_or_else(|| AsterMarketError::Protocol("candle window must be in (0, 24h]".into()))?;
    if from_ns < 0 {
        return Err(AsterMarketError::Protocol(
            "candle timestamps must be non-negative".into(),
        ));
    }
    Ok(())
}

pub(crate) struct AsterPublicSession {
    profile: AsterMarketProfile,
    market_tx: mpsc::Sender<MarketFrame>,
    market_rx: Mutex<Option<mpsc::Receiver<MarketFrame>>>,
    status: mpsc::Sender<AdapterStatus>,
}

impl AsterPublicSession {
    pub(crate) fn new(profile: AsterMarketProfile, status: mpsc::Sender<AdapterStatus>) -> Self {
        let (market_tx, market_rx) = mpsc::channel(MARKET_QUEUE_CAPACITY);
        Self {
            profile,
            market_tx,
            market_rx: Mutex::new(Some(market_rx)),
            status,
        }
    }

    pub(crate) fn take_realtime_receiver(&self) -> Option<mpsc::Receiver<MarketFrame>> {
        self.market_rx.lock().ok()?.take()
    }

    fn report(&self, state: AdapterState) {
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Aster,
            market_type: self.profile.market_type,
            state,
        });
    }

    async fn run(
        self: Arc<Self>,
        mut desired_rx: watch::Receiver<HashSet<Subscription>>,
        shutdown: CancellationToken,
    ) -> Result<(), AsterMarketError> {
        let mut desired = validate_subscriptions(
            desired_rx.borrow_and_update().clone(),
            self.profile.market_type,
        )?;
        let mut epoch = 0_u64;
        let mut reconnect_delay = RECONNECT_INITIAL_DELAY;
        while !shutdown.is_cancelled() {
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
                        desired = validate_subscriptions(
                            desired_rx.borrow_and_update().clone(),
                            self.profile.market_type,
                        )?;
                    }
                    result = &mut connect => break Some(result),
                }
            };
            let Some(connection) = connection else {
                break;
            };
            match connection {
                Ok(Ok((socket, _))) => {
                    epoch = epoch.saturating_add(1);
                    reconnect_delay = RECONNECT_INITIAL_DELAY;
                    self.report(AdapterState::Connected { epoch });
                    if let Err(error) = self
                        .connected_session(socket, &mut desired, &mut desired_rx, &shutdown)
                        .await
                    {
                        tracing::warn!(
                            venue = "aster",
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
                Ok(Err(error)) => {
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
                Err(_) => {
                    if !self
                        .wait_before_reconnect(
                            reconnect_delay,
                            "connection timeout".into(),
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

    async fn connected_session(
        &self,
        socket: tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        desired: &mut HashSet<Subscription>,
        desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
        shutdown: &CancellationToken,
    ) -> Result<(), AsterMarketError> {
        let (mut writer, mut reader) = socket.split();
        // Cancellation covers subscription writes and frame-queue backpressure as well as reads.
        let result = shutdown.run_until_cancelled(async {
        let mut requested = HashSet::new();
        let mut active = HashSet::new();
        let mut pending = HashMap::new();
        let mut request_id = 1_u64;
        reconcile_subscriptions(
            &mut writer,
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

                    return Ok(());
                }
                changed = desired_rx.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    let next = validate_subscriptions(
                        desired_rx.borrow_and_update().clone(),
                        self.profile.market_type,
                    )?;
                    reconcile_subscriptions(
                        &mut writer,
                        &next,
                        &mut requested,
                        &mut pending,
                        &mut request_id,
                    ).await?;
                    *desired = next;
                }
                _ = idle_check.tick() => {
                    if last_received.elapsed() >= CONNECTION_IDLE_TIMEOUT {
                        return Err(AsterMarketError::ConnectionIdle);
                    }
                }
                message = reader.next() => {
                    let Some(message) = message else {
                        return Err(AsterMarketError::ConnectionClosed);
                    };
                    last_received = Instant::now();
                    match message? {
                        Message::Text(text) => {
                            self.process_text(&text, &mut active, &mut pending).await?;
                        }
                        Message::Binary(bytes) => {
                            let text = std::str::from_utf8(&bytes)
                                .map_err(|error| AsterMarketError::Protocol(error.to_string()))?;
                            self.process_text(text, &mut active, &mut pending).await?;
                        }
                        Message::Ping(payload) => send_ws(&mut writer, Message::Pong(payload)).await?,
                        Message::Close(_) => return Err(AsterMarketError::ConnectionClosed),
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
        &self,
        text: &str,
        active: &mut HashSet<Subscription>,
        pending: &mut HashMap<u64, PendingOperation>,
    ) -> Result<(), AsterMarketError> {
        match parse_message(text, self.profile.market_type, unix_nanos()?)? {
            Inbound::Acknowledged(id) => {
                let Some(operation) = pending.remove(&id) else {
                    self.report(AdapterState::ProtocolError(format!(
                        "received acknowledgement for unknown request {id}"
                    )));
                    return Ok(());
                };
                for subscription in operation.subscriptions {
                    if operation.subscribe {
                        active.insert(subscription.clone());
                        self.report(AdapterState::Subscribed(subscription));
                    } else {
                        active.remove(&subscription);
                        self.report(AdapterState::Unsubscribed(subscription));
                    }
                }
            }
            Inbound::Error { id, message } => {
                if let Some(id) = id {
                    pending.remove(&id);
                }
                self.report(AdapterState::ProtocolError(message));
            }
            Inbound::Market(frame) => {
                self.market_tx
                    .send(frame)
                    .await
                    .map_err(|_| AsterMarketError::MarketQueueClosed)?;
            }
        }
        Ok(())
    }

    async fn wait_before_reconnect(
        &self,
        delay: Duration,
        reason: String,
        desired: &mut HashSet<Subscription>,
        desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
        shutdown: &CancellationToken,
    ) -> Result<bool, AsterMarketError> {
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
                    *desired = validate_subscriptions(
                        desired_rx.borrow_and_update().clone(),
                        self.profile.market_type,
                    )?;
                }
            }
        }
    }
}

struct PendingOperation {
    subscribe: bool,
    subscriptions: Vec<Subscription>,
}

async fn reconcile_subscriptions<S>(
    writer: &mut S,
    desired: &HashSet<Subscription>,
    requested: &mut HashSet<Subscription>,
    pending: &mut HashMap<u64, PendingOperation>,
    request_id: &mut u64,
) -> Result<(), AsterMarketError>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let removed = requested.difference(desired).cloned().collect::<Vec<_>>();
    let added = desired.difference(requested).cloned().collect::<Vec<_>>();
    for (subscribe, subscriptions) in [(false, removed), (true, added)] {
        if subscriptions.is_empty() {
            continue;
        }
        let id = *request_id;
        *request_id = request_id.saturating_add(1);
        let params = subscriptions
            .iter()
            .map(|item| format!("{}@depth20@100ms", item.instrument.to_ascii_lowercase()))
            .collect::<Vec<_>>();
        send_ws(
            writer,
            Message::Text(
                json!({
                    "method": if subscribe { "SUBSCRIBE" } else { "UNSUBSCRIBE" },
                    "params": params,
                    "id": id,
                })
                .to_string()
                .into(),
            ),
        )
        .await?;
        pending.insert(
            id,
            PendingOperation {
                subscribe,
                subscriptions,
            },
        );
    }
    requested.clone_from(desired);
    Ok(())
}

fn validate_subscriptions(
    subscriptions: HashSet<Subscription>,
    market_type: MarketType,
) -> Result<HashSet<Subscription>, AsterMarketError> {
    if subscriptions
        .iter()
        .any(|item| item.venue != Venue::Aster || item.market_type != market_type)
    {
        return Err(AsterMarketError::InvalidSubscription(
            "Aster adapter received a subscription for another market".into(),
        ));
    }
    if subscriptions
        .iter()
        .any(|item| item.instrument.trim().is_empty())
    {
        return Err(AsterMarketError::InvalidSubscription(
            "instrument must not be empty".into(),
        ));
    }
    if subscriptions
        .iter()
        .any(|item| item.channel != MarketChannel::BestBidAsk)
    {
        return Err(AsterMarketError::InvalidSubscription(
            "Aster supports best-bid-ask subscriptions only".into(),
        ));
    }
    Ok(subscriptions)
}

#[derive(Deserialize)]
struct CombinedDepth {
    stream: String,
    data: DepthData,
}

#[derive(Deserialize)]
struct DepthData {
    #[serde(rename = "E")]
    event_time_ms: i64,
    #[serde(rename = "T", default)]
    transaction_time_ms: Option<i64>,
    #[serde(rename = "s")]
    symbol: String,
    #[serde(rename = "u")]
    update_id: u64,
    #[serde(rename = "b")]
    bids: Vec<[String; 2]>,
    #[serde(rename = "a")]
    asks: Vec<[String; 2]>,
}

enum Inbound {
    Acknowledged(u64),
    Error { id: Option<u64>, message: String },
    Market(MarketFrame),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PriceTicker {
    symbol: String,
    price: String,
}

fn parse_price_ticker(text: &str, expected_instrument: &str) -> Result<Decimal, AsterMarketError> {
    let ticker: PriceTicker = serde_json::from_str(text)?;
    if ticker.symbol != expected_instrument {
        return Err(AsterMarketError::Protocol(format!(
            "ticker returned {} for {expected_instrument}",
            ticker.symbol
        )));
    }
    let price = decimal("last price", &ticker.price)?;
    if price <= Decimal::ZERO {
        return Err(AsterMarketError::Protocol(format!(
            "ticker returned a non-positive price for {expected_instrument}"
        )));
    }
    Ok(price)
}

fn parse_klines(
    text: &str,
    from_ns: i64,
    to_ns: i64,
    received_timestamp_ns: i64,
) -> Result<Vec<KlinePoint>, AsterMarketError> {
    let rows: Vec<Vec<Value>> = serde_json::from_str(text)?;
    let mut candles = Vec::with_capacity(rows.len());
    for row in rows {
        if row.len() < 9 {
            return Err(AsterMarketError::Protocol(
                "kline row omitted required fields".into(),
            ));
        }
        let open_time = timestamp_ns(&row, 0, "open time")?;
        let close_time = timestamp_ns(&row, 6, "close time")?;
        if open_time % MINUTE_NS != 0 {
            return Err(AsterMarketError::Protocol(
                "kline open time is not aligned to one minute".into(),
            ));
        }
        if open_time < from_ns
            || open_time >= to_ns
            || close_time <= open_time
            || close_time > received_timestamp_ns
            || open_time
                .checked_add(MINUTE_NS)
                .is_none_or(|end_time| end_time > received_timestamp_ns)
        {
            continue;
        }
        candles.push(KlinePoint {
            open_time,
            close_time,
            open: decimal_value(&row[1], "open")?,
            high: decimal_value(&row[2], "high")?,
            low: decimal_value(&row[3], "low")?,
            close: decimal_value(&row[4], "close")?,
            base_volume: decimal_value(&row[5], "base volume")?,
            quote_volume: decimal_value(&row[7], "quote volume")?,
            trade_count: Some(
                row[8]
                    .as_u64()
                    .ok_or_else(|| AsterMarketError::Protocol("invalid trade count".into()))?,
            ),
        });
    }
    candles.sort_unstable_by_key(|candle| candle.open_time);
    Ok(candles)
}

fn timestamp_ns(row: &[Value], index: usize, field: &'static str) -> Result<i64, AsterMarketError> {
    row[index]
        .as_i64()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AsterMarketError::Protocol(format!("invalid {field}")))
}

fn decimal_value(value: &Value, field: &'static str) -> Result<Decimal, AsterMarketError> {
    value
        .as_str()
        .ok_or_else(|| AsterMarketError::Protocol(format!("invalid {field}")))
        .and_then(|value| decimal(field, value))
}

fn parse_message(
    text: &str,
    market_type: MarketType,
    received_timestamp_ns: i64,
) -> Result<Inbound, AsterMarketError> {
    let root: Value = serde_json::from_str(text)?;
    if let Some(code) = root.get("code") {
        return Ok(Inbound::Error {
            id: root.get("id").and_then(Value::as_u64),
            message: format!(
                "code={} message={}",
                code,
                root.get("msg").and_then(Value::as_str).unwrap_or("unknown")
            ),
        });
    }
    if root.get("result").is_some() {
        return root
            .get("id")
            .and_then(Value::as_u64)
            .map(Inbound::Acknowledged)
            .ok_or_else(|| AsterMarketError::Protocol("acknowledgement omitted id".into()));
    }
    let event: CombinedDepth = serde_json::from_value(root)?;
    if !event.stream.ends_with("@depth20@100ms") {
        return Err(AsterMarketError::Protocol(
            "unexpected Aster public stream".into(),
        ));
    }
    let bid = event
        .data
        .bids
        .first()
        .ok_or_else(|| AsterMarketError::Protocol("depth update omitted best bid".into()))?;
    let ask = event
        .data
        .asks
        .first()
        .ok_or_else(|| AsterMarketError::Protocol("depth update omitted best ask".into()))?;
    let exchange_timestamp_ns = event
        .data
        .transaction_time_ms
        .unwrap_or(event.data.event_time_ms)
        .checked_mul(1_000_000)
        .ok_or_else(|| AsterMarketError::Protocol("timestamp is out of range".into()))?;
    let frame = MarketFrame::new(
        market_pair_id(Venue::Aster, market_type, &event.data.symbol),
        Some(event.data.update_id),
        exchange_timestamp_ns,
        received_timestamp_ns.saturating_sub(exchange_timestamp_ns),
        [
            (TickType::BidPrice, decimal("bid price", &bid[0])?),
            (TickType::BidSize, decimal("bid size", &bid[1])?),
            (TickType::AskPrice, decimal("ask price", &ask[0])?),
            (TickType::AskSize, decimal("ask size", &ask[1])?),
        ],
    )?;
    Ok(Inbound::Market(frame))
}

async fn poll_metadata(
    profile: AsterMarketProfile,
    desired_rx: watch::Receiver<HashSet<Subscription>>,
    market_store: Arc<dyn MarketStoreWriter>,
    status: mpsc::Sender<AdapterStatus>,
    shutdown: CancellationToken,
) {
    let client = Client::new();
    adapter_polling::rest::run_poll_jobs(
        desired_rx,
        metadata_jobs,
        Some(METADATA_POLL_INTERVAL),
        1,
        shutdown,
        move |desired| {
            let client = client.clone();
            let market_store = Arc::clone(&market_store);
            let status = status.clone();
            async move {
                fetch_and_write_metadata(profile, &client, &desired, &market_store, &status).await
            }
        },
    )
    .await;
}

fn metadata_jobs(desired: &HashSet<Subscription>) -> Vec<HashSet<Subscription>> {
    if desired.is_empty() {
        Vec::new()
    } else {
        vec![desired.clone()]
    }
}

async fn fetch_and_write_metadata(
    profile: AsterMarketProfile,
    client: &Client,
    desired: &HashSet<Subscription>,
    market_store: &Arc<dyn MarketStoreWriter>,
    status: &mpsc::Sender<AdapterStatus>,
) -> bool {
    if desired.is_empty() {
        return true;
    }
    let parsed = fetch_metadata(profile, client).await;
    match parsed {
        Ok(events) => {
            let instruments = desired
                .iter()
                .map(|item| item.instrument.as_str())
                .collect::<HashSet<_>>();
            for event in events.into_iter().filter(|event| {
                matches!(event, ReferenceData::Instrument(item) if instruments.contains(item.instrument.as_str()))
            }) {
                market_store.write(event).await;
            }
            true
        }
        Err(error) => {
            let _ = status.try_send(AdapterStatus {
                venue: Venue::Aster,
                market_type: profile.market_type,
                state: AdapterState::ProtocolError(format!("exchangeInfo: {error}")),
            });
            false
        }
    }
}

async fn fetch_metadata(
    profile: AsterMarketProfile,
    client: &Client,
) -> Result<Vec<ReferenceData>, AsterMarketError> {
    let (text, received_timestamp_ns) = request(
        profile,
        client,
        profile.exchange_info_path,
        &[],
        METADATA_REQUEST_TIMEOUT,
    )
    .await?;
    parse_metadata(&text, profile.market_type, received_timestamp_ns)
}

async fn request(
    profile: AsterMarketProfile,
    client: &Client,
    path: &str,
    query: &[(&str, &str)],
    timeout: Duration,
) -> Result<(String, i64), AsterMarketError> {
    let response = client
        .get(format!("{}{path}", profile.rest_base))
        .query(query)
        .timeout(timeout)
        .send()
        .await?
        .error_for_status()?;
    let text = response.text().await?;
    Ok((text, unix_nanos()?))
}

fn parse_metadata(
    text: &str,
    market_type: MarketType,
    received_timestamp_ns: i64,
) -> Result<Vec<ReferenceData>, AsterMarketError> {
    let root: Value = serde_json::from_str(text)?;
    let exchange_timestamp_ns = root["serverTime"]
        .as_i64()
        .filter(|value| *value > 0)
        .and_then(|value| value.checked_mul(1_000_000))
        .unwrap_or(received_timestamp_ns);
    let symbols = root["symbols"]
        .as_array()
        .ok_or_else(|| AsterMarketError::Protocol("exchangeInfo omitted symbols".into()))?;
    let mut events = Vec::new();
    for item in symbols {
        if market_type == MarketType::Futures && item["contractType"].as_str() != Some("PERPETUAL")
        {
            continue;
        }
        // Non-TRADING symbols (SETTLING, PENDING_TRADING, ...) still publish as halted metadata.
        let status = item["status"].as_str().unwrap_or("UNKNOWN");
        let filters = item["filters"]
            .as_array()
            .ok_or_else(|| AsterMarketError::Protocol("symbol omitted filters".into()))?;
        let instrument = string_field(item, "symbol")?;
        if market_type == MarketType::Spot && instrument.starts_with("TEST") {
            continue;
        }
        let metadata = InstrumentMetadata {
            pair: market_pair(Venue::Aster, market_type, instrument),
            venue: Venue::Aster,
            market_type,
            instrument: instrument.into(),
            base_asset: string_field(item, "baseAsset")?.into(),
            quote_asset: string_field(item, "quoteAsset")?.into(),
            settle_asset: (market_type == MarketType::Futures)
                .then(|| item["marginAsset"].as_str().map(str::to_owned))
                .flatten(),
            instrument_kind: if market_type == MarketType::Futures {
                InstrumentKind::Perpetual
            } else {
                InstrumentKind::Spot
            },
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: filter_decimal(filters, "PRICE_FILTER", "tickSize"),
            quantity_step: filter_decimal(filters, "LOT_SIZE", "stepSize"),
            min_quantity: filter_decimal(filters, "LOT_SIZE", "minQty"),
            max_market_quantity: filter_decimal(filters, "MARKET_LOT_SIZE", "maxQty"),
            min_notional: notional_filter(filters),
            status: status.into(),
            trading_status: if status == "TRADING" {
                InstrumentTradingStatus::Trading
            } else {
                InstrumentTradingStatus::Halted
            },
            maintenance_margin_tiers: None,
            risk_limit_source: if market_type == MarketType::Futures {
                RiskLimitSource::ExchangeFiltersFallback
            } else {
                RiskLimitSource::NotApplicable
            },
            time: exchange_timestamp_ns,
            timeliness: received_timestamp_ns.saturating_sub(exchange_timestamp_ns),
            source: format!(
                "REST {}",
                if market_type == MarketType::Futures {
                    "/fapi/v3/exchangeInfo"
                } else {
                    "/api/v3/exchangeInfo"
                }
            ),
        };
        events.push(ReferenceData::Instrument(Box::new(metadata)));
    }
    Ok(events)
}

fn string_field<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, AsterMarketError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AsterMarketError::Protocol(format!("symbol omitted {field}")))
}

fn decimal(field: &'static str, value: &str) -> Result<Decimal, AsterMarketError> {
    Decimal::from_str(value)
        .map_err(|_| AsterMarketError::Protocol(format!("invalid {field}: {value}")))
}

fn unix_nanos() -> Result<i64, AsterMarketError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AsterMarketError::Protocol("system clock before Unix epoch".into()))?
        .as_nanos();
    i64::try_from(nanos).map_err(|_| AsterMarketError::Protocol("clock out of range".into()))
}

/// Stages: create the child cancellation/watch, start independent WS/metadata lanes,
/// process commands, then cancel and join all lanes before returning.
pub(crate) async fn run_adapter(
    session: Arc<AsterPublicSession>,
    mut commands: mpsc::Receiver<AdapterCommand>,
    market_store: Arc<dyn MarketStoreWriter>,
    shutdown: CancellationToken,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let child_shutdown = shutdown.child_token();
    let (desired_tx, desired_rx) = watch::channel(HashSet::new());
    let session_shutdown = child_shutdown.clone();
    let session_clone = Arc::clone(&session);
    let mut session_task =
        tokio::spawn(
            async move { Box::pin(session_clone.run(desired_rx, session_shutdown)).await },
        );
    let metadata_shutdown = child_shutdown.clone();
    let metadata_profile = session.profile;
    let metadata_status = session.status.clone();
    let mut metadata_task = tokio::spawn(poll_metadata(
        metadata_profile,
        desired_tx.subscribe(),
        market_store,
        metadata_status,
        metadata_shutdown,
    ));
    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            command = commands.recv() => match command {
                Some(AdapterCommand::SetDesiredSubscriptions { subscriptions }) => {
                    desired_tx.send_replace(validate_subscriptions(subscriptions, session.profile.market_type)?);
                }
                Some(AdapterCommand::Shutdown) | None => break,
            },
            result = &mut session_task => {
                child_shutdown.cancel();
                let _ = metadata_task.await;
                result.map_err(|error| AsterMarketError::Task(error.to_string()))??;
                return Ok(());
            }
            result = &mut metadata_task => {
                child_shutdown.cancel();
                let session_result = session_task
                    .await
                    .map_err(|error| AsterMarketError::Task(error.to_string()))?;
                result.map_err(|error| AsterMarketError::Task(error.to_string()))?;
                // 停机时元数据任务与 select 的取消分支同时就绪，按正常停止处理（与 OKX 一致）。
                if shutdown.is_cancelled() {
                    session_result?;
                    return Ok(());
                }
                return Err(Box::new(AsterMarketError::MetadataTaskStopped));
            }
        }
    }
    child_shutdown.cancel();
    session_task
        .await
        .map_err(|error| AsterMarketError::Task(error.to_string()))??;
    metadata_task
        .await
        .map_err(|error| AsterMarketError::Task(error.to_string()))?;
    Ok(())
}

#[derive(Debug, Error)]
pub(crate) enum AsterMarketError {
    #[error("invalid subscription: {0}")]
    InvalidSubscription(String),
    #[error("Aster protocol error: {0}")]
    Protocol(String),
    #[error("Aster websocket closed")]
    ConnectionClosed,
    #[error("Aster websocket became idle")]
    ConnectionIdle,
    #[error("Aster realtime queue closed")]
    MarketQueueClosed,
    #[error("Aster metadata task stopped unexpectedly")]
    MetadataTaskStopped,
    #[error("Aster task failed: {0}")]
    Task(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Frame(#[from] arb_domain::MarketFrameError),
    #[error(transparent)]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_settled_funding_points() {
        // Shape captured from /fapi/v3/fundingRate on 2026-10-19.
        let points = parse_funding_points(
            r#"[{"symbol":"BTCUSDT","fundingTime":1792368000000,"fundingRate":"0.00007133"}]"#,
        )
        .unwrap();
        assert_eq!(points[0].time, 1_792_368_000_000_000_000);
        assert_eq!(points[0].value, Decimal::new(7_133, 8));
    }

    #[tokio::test]
    async fn websocket_session_cancels_under_queue_backpressure() {
        use arb_domain::{MarketChannel, Venue};
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        for profile in [FUTURES_PROFILE, SPOT_PROFILE] {
            let market_type = profile.market_type;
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
                Venue::Aster,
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
                venue: Venue::Aster,
                market_type,
                instrument: "BTCUSDT".into(),
                channel: MarketChannel::BestBidAsk,
            }]);
            let (_desired_tx, mut desired_rx) = watch::channel(desired.clone());
            let shutdown = CancellationToken::new();
            let task_shutdown = shutdown.clone();
            let mut session = AsterPublicSession::new(profile, status_tx);
            session.market_tx = market_tx;
            let mut task = tokio::spawn(async move {
                session
                    .connected_session(socket, &mut desired, &mut desired_rx, &task_shutdown)
                    .await
            });
            assert!(peer.next().await.unwrap().unwrap().is_text());
            peer.send(Message::Text(r#"{"stream":"btcusdt@depth20@100ms","data":{"e":"depthUpdate","E":1720000000000,"T":1720000000001,"s":"BTCUSDT","U":1,"u":2,"pu":0,"b":[["100","1"]],"a":[["101","1"]]}}"#.into())).await.unwrap();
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
    fn parses_arbitern_combined_depth_stream_as_atomic_bbo() {
        for market_type in [MarketType::Futures, MarketType::Spot] {
            let parsed = parse_message(
            r#"{"stream":"btcusdt@depth20@100ms","data":{"e":"depthUpdate","E":1720000000000,"T":1720000000001,"s":"BTCUSDT","U":1,"u":2,"pu":0,"b":[["60000.1","2.5"]],"a":[["60000.2","3.5"]]}}"#,
            market_type,
            1_720_000_000_002_000_000,
        )
        .unwrap();
            let Inbound::Market(frame) = parsed else {
                panic!("expected market frame");
            };
            assert_eq!(frame.source_sequence(), Some(2));
            assert_eq!(frame.values().len(), 4);
            assert_eq!(
                frame.pair_id,
                market_pair_id(Venue::Aster, market_type, "BTCUSDT")
            );
        }
    }

    #[test]
    fn parses_latest_price_as_decimal() {
        assert_eq!(
            parse_price_ticker(
                r#"{"symbol":"BTCUSDT","price":"60000.123456","time":1720000000000}"#,
                "BTCUSDT",
            )
            .unwrap(),
            Decimal::new(60_000_123_456, 6),
        );
        assert!(
            parse_price_ticker(
                r#"{"symbol":"BTCUSDT","price":"0","time":1720000000000}"#,
                "BTCUSDT",
            )
            .is_err()
        );
    }

    #[test]
    fn parses_closed_aster_klines_in_inclusive_exclusive_window() {
        let from = 1_700_000_040_000_000_000;
        let to = from + 3 * MINUTE_NS;
        let text = r#"[
            [1700000040000,"100","102","99","101.5","12.5",1700000099999,"1268.75",7],
            [1700000100000,"101.5","104","101","103","3",1700000159999,"309",8],
            [1700000160000,"103","105","102","104","4",1700000219999,"416",9]
        ]"#;
        let candles = parse_klines(text, from, to, from + 2 * MINUTE_NS + 30_000_000_000).unwrap();
        assert_eq!(candles.len(), 2);
        assert_eq!(candles[0].open_time, from);
        assert_eq!(candles[0].quote_volume, Decimal::new(126_875, 2));
        assert_eq!(candles[1].trade_count, Some(8));

        let subscription = Subscription {
            venue: Venue::Aster,
            market_type: MarketType::Futures,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::BestBidAsk,
        };
        assert!(
            validate_candle_request(FUTURES_PROFILE, &subscription, 0, MAX_CANDLE_WINDOW_NS)
                .is_ok()
        );
        assert!(
            validate_candle_request(FUTURES_PROFILE, &subscription, 0, MAX_CANDLE_WINDOW_NS + 1,)
                .is_err()
        );
    }

    #[test]
    fn rejects_subscriptions_for_the_other_aster_market() {
        let subscriptions = HashSet::from([Subscription {
            venue: Venue::Aster,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::BestBidAsk,
        }]);
        assert!(validate_subscriptions(subscriptions, MarketType::Futures).is_err());
    }

    #[test]
    fn parses_aster_exchange_info_into_domain_metadata() {
        let events = parse_metadata(
            r#"{"serverTime":1720000000000,"symbols":[{"symbol":"BTCUSDT","contractType":"PERPETUAL","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","marginAsset":"USDT","filters":[{"filterType":"PRICE_FILTER","tickSize":"0.1"},{"filterType":"LOT_SIZE","minQty":"0.001","stepSize":"0.001"},{"filterType":"MIN_NOTIONAL","notional":"5"}]}]}"#,
            MarketType::Futures,
            1_720_000_000_001_000_000,
        )
        .unwrap();
        let ReferenceData::Instrument(metadata) = &events[0] else {
            panic!("expected instrument metadata");
        };
        assert_eq!(metadata.venue, Venue::Aster);
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 1)));
        assert_eq!(metadata.min_notional, Some(Decimal::new(5, 0)));
    }

    #[test]
    fn funding_quote_uses_zero_rate_and_mark_kline_open() {
        let target = 1_700_000_000_000_000_000;
        let quote = parse_funding_quote(
            r#"[{"symbol":"BTCUSDT","fundingRate":"0","fundingTime":1700000000000}]"#,
            r#"[[1700000015000,"101.25","102","100","101","0",1700000059999,"0",1]]"#,
            target,
        )
        .unwrap()
        .unwrap();
        assert_eq!(quote.rate, Decimal::ZERO);
        assert_eq!(quote.mark_price, Decimal::new(10125, 2));
        assert_eq!(quote.timestamp_ns, target);
    }

    #[test]
    fn funding_quote_rejects_bad_price_and_strict_time_boundary() {
        let target = 1_700_000_000_000_000_000;
        assert!(
            parse_funding_quote(
                r#"[{"symbol":"BTCUSDT","fundingRate":"0.1","fundingTime":1700000000000}]"#,
                r#"[[1700000015000,"0","0","0","0","0",1700000059999,"0",1]]"#,
                target,
            )
            .unwrap()
            .is_none()
        );
        assert!(
            parse_funding_quote(
                r#"[{"symbol":"BTCUSDT","fundingRate":"0.1","fundingTime":1700600000000}]"#,
                r#"[[1700600015000,"101","102","100","101","0",1700600059999,"0",1]]"#,
                target,
            )
            .unwrap()
            .is_none()
        );
        assert!(parse_funding_quote("[]", "[]", target).unwrap().is_none());
    }
}
