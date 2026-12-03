//! 轮询 OKX 公共 REST 接口，把明确订阅的参考价格、持仓量、元数据及历史序列归一化后写入统一
//! 市场存储。BBO 由 Swap WebSocket 提供。本模块也提供不触碰 Store 或实时队列的一次性价格快照
//! 和闭合 1m K 线历史；输入为订阅集合与关闭令牌，输出为 `MarketFrame`/`ReferenceData` 或有界
//! `KlinePoint`，不负责 WebSocket 行情、私有账户或订单执行。

use super::rest_protocol::{
    OkxRestProtocolError, parse_funding_rate, parse_index_price, parse_mark_price,
    parse_market_ticker, parse_open_interest,
};
use adapter_polling::rest::run_poll_jobs;
use adapter_polling::{HaltedInstruments, is_auxiliary_tick, rest_last_price};
use arb_domain::data_anomaly::{DataParseError, validate_instrument};
use arb_domain::{
    FundingRateQuote, HistoricalRatePoint, HistoricalRateSeries, HistoricalRateType,
    InstrumentKind, InstrumentMetadata, InstrumentTradingStatus, KlinePoint, KlineSeries,
    MarketFrame, MarketType, RateSemantics, ReferenceData, RiskLimitSource, Subscription, Venue,
    market_pair,
};
use arb_ports::{AdapterState, AdapterStatus, MarketStoreWriter};
use reqwest::Client;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    str::FromStr,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::sync::{RwLock, mpsc, watch};
use tokio_util::sync::CancellationToken;

const REST_BASE_URL: &str = "https://www.okx.com";
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const METADATA_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const ONE_MINUTE_NS: i64 = 60_000_000_000;
const ONE_DAY_NS: i64 = 86_400_000_000_000;
const MILLISECONDS_PER_NANOSECOND: i64 = 1_000_000;
const CANDLES_PER_REQUEST: usize = 300;
const AUXILIARY_POLL_INTERVAL: Duration = Duration::from_secs(30);
const REFERENCE_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Instrument catalog refresh; also how soon a suspension or delisting is noticed.
const METADATA_REFRESH_INTERVAL: Duration = Duration::from_mins(30);

/// Fetches one OKX Swap price and instrument-rule snapshot without touching runtime state.
pub(crate) async fn fetch_rest_snapshot(
    subscription: &Subscription,
) -> Result<(InstrumentMetadata, Decimal), Box<dyn Error + Send + Sync>> {
    validate_subscription(subscription)?;

    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    let instrument = subscription.instrument.as_str();
    let ticker_query = [("instId", instrument)];
    let (ticker, metadata) = tokio::try_join!(
        request(
            &client,
            "/api/v5/market/ticker",
            &ticker_query,
            REQUEST_TIMEOUT,
        ),
        fetch_instrument_metadata(subscription),
    )?;
    let last_price = rest_last_price(
        &parse_market_ticker(&ticker.0, instrument, ticker.1)?,
        subscription,
    )?;
    Ok((metadata, last_price))
}

/// Fetches one settled funding rate and the first mark-price candle after the target hour.
pub(crate) async fn fetch_funding_quote(
    subscription: &Subscription,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, Box<dyn Error + Send + Sync>> {
    validate_subscription(subscription)?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    let instrument = subscription.instrument.as_str();
    let funding_query = [("instId", instrument), ("limit", "100")];
    let target_millis = target_ns
        .checked_div(MILLISECONDS_PER_NANOSECOND)
        .ok_or(OkxReferenceError::TimestampOutOfRange(target_ns))?;
    let after_millis = target_millis
        .checked_add(15_000)
        .ok_or(OkxReferenceError::TimestampOutOfRange(target_ns))?;
    let after = after_millis.to_string();
    let mark_query = [
        ("instId", instrument),
        ("after", after.as_str()),
        ("bar", "1m"),
        ("limit", "1"),
    ];
    let (funding, mark) = tokio::try_join!(
        request(
            &client,
            "/api/v5/public/funding-rate-history",
            &funding_query,
            REQUEST_TIMEOUT,
        ),
        request(
            &client,
            "/api/v5/market/mark-price-candles",
            &mark_query,
            REQUEST_TIMEOUT,
        ),
    )?;
    parse_funding_quote(&funding.0, &mark.0, target_ns)
        .map_err(|error| Box::new(error) as Box<dyn Error + Send + Sync>)
}

fn parse_funding_quote(
    funding_text: &str,
    mark_text: &str,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, OkxReferenceError> {
    let funding: Envelope = serde_json::from_str(funding_text)?;
    ensure_success(&funding)?;
    let Some(funding) = funding.data.into_iter().next() else {
        return Ok(None);
    };
    let mark: Envelope = serde_json::from_str(mark_text)?;
    ensure_success(&mark)?;
    let Some(row) = mark.data.into_iter().next() else {
        return Ok(None);
    };
    let row = row
        .as_array()
        .ok_or(OkxReferenceError::InvalidField("mark-price-candle"))?;
    if row.len() < 2 {
        return Err(OkxReferenceError::InvalidKline(row.len()));
    }
    let quote = FundingRateQuote {
        rate: required_decimal(&funding, "fundingRate")?,
        mark_price: parse_decimal_value(&row[1], "mark-price")?,
        timestamp_ns: milliseconds_to_nanoseconds(parse_i64_field(&funding, "fundingTime")?)?,
    };
    Ok(quote.is_valid_for(target_ns).then_some(quote))
}

/// Fetches one OKX Swap instrument's rules without requesting a ticker.
pub(crate) async fn fetch_instrument_metadata(
    subscription: &Subscription,
) -> Result<InstrumentMetadata, OkxReferenceError> {
    validate_subscription(subscription)?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder()
        .timeout(METADATA_REQUEST_TIMEOUT)
        .build()?;
    let query = [
        ("instType", "SWAP"),
        ("instId", subscription.instrument.as_str()),
    ];
    let (body, received) = request(
        &client,
        "/api/v5/public/instruments",
        &query,
        METADATA_REQUEST_TIMEOUT,
    )
    .await?;
    select_metadata(
        parse_instrument_rows(&body, received, |symbol| symbol == subscription.instrument)?
            .into_iter()
            .map(|(_, result)| result)
            .collect::<Result<_, _>>()?,
        subscription.instrument.as_str(),
    )
}

fn validate_subscription(subscription: &Subscription) -> Result<(), OkxReferenceError> {
    if subscription.venue != Venue::Okx
        || subscription.market_type != MarketType::Swap
        || subscription.instrument.trim().is_empty()
    {
        return Err(OkxReferenceError::InvalidSubscription(format!(
            "expected OKX Swap with a non-empty instrument, got {:?} {:?} {}",
            subscription.venue, subscription.market_type, subscription.instrument
        )));
    }
    Ok(())
}

fn select_metadata(
    events: Vec<ReferenceData>,
    instrument: &str,
) -> Result<InstrumentMetadata, OkxReferenceError> {
    events
        .into_iter()
        .find_map(|event| match event {
            ReferenceData::Instrument(metadata)
                if metadata.venue == Venue::Okx
                    && metadata.market_type == MarketType::Swap
                    && metadata.instrument == instrument =>
            {
                Some(*metadata)
            }
            _ => None,
        })
        .ok_or_else(|| OkxReferenceError::MissingMetadata(instrument.into()))
}

/// Fetches OKX's closed one-minute trade candles for the inclusive/exclusive open-time range.
pub(crate) async fn fetch_minute_candles(
    client: &Client,
    subscription: &Subscription,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, OkxReferenceError> {
    if subscription.venue != Venue::Okx
        || subscription.instrument.trim().is_empty()
        || !matches!(
            subscription.market_type,
            MarketType::Spot | MarketType::CrossMargin | MarketType::Swap
        )
    {
        return Err(OkxReferenceError::InvalidCandleSubscription);
    }
    if from_ns >= to_ns {
        return Ok(Vec::new());
    }
    if from_ns < 0 || to_ns <= 0 {
        return Err(OkxReferenceError::InvalidCandleRange { from_ns, to_ns });
    }

    let mut points = Vec::new();
    let mut chunk_from = from_ns;
    while chunk_from < to_ns {
        let chunk_to = chunk_from
            .checked_add(ONE_DAY_NS)
            .unwrap_or(to_ns)
            .min(to_ns);
        let mut after_ms = timestamp_ms_ceil(chunk_to)?;
        loop {
            let after = after_ms.to_string();
            let limit = CANDLES_PER_REQUEST.to_string();
            let query = [
                ("instId", subscription.instrument.as_str()),
                ("after", after.as_str()),
                ("bar", "1m"),
                ("limit", limit.as_str()),
            ];
            let (body, _received) = request(
                client,
                "/api/v5/market/history-candles",
                &query,
                REQUEST_TIMEOUT,
            )
            .await?;
            let mut page = parse_kline_points(&body, subscription.market_type)?;
            if page.is_empty() {
                break;
            }
            page.sort_by_key(|point| point.open_time);
            points.extend(
                page.iter()
                    .filter(|point| point.open_time >= chunk_from && point.open_time < chunk_to)
                    .cloned(),
            );

            let oldest_open = page
                .first()
                .map(|point| point.open_time)
                .ok_or(OkxReferenceError::CandlePaginationStalled)?;
            if oldest_open < chunk_from {
                break;
            }
            let next_after_ms = oldest_open / MILLISECONDS_PER_NANOSECOND;
            if next_after_ms >= after_ms {
                return Err(OkxReferenceError::CandlePaginationStalled);
            }
            after_ms = next_after_ms;
        }
        chunk_from = chunk_to;
    }

    points.sort_by_key(|point| point.open_time);
    points.dedup_by_key(|point| point.open_time);
    Ok(points)
}

#[derive(Debug, Clone, Default)]
struct OkxIndexMap {
    swap_to_index: HashMap<String, Option<String>>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum AuxiliaryEndpoint {
    FundingRate,
    OpenInterest,
    Ticker,
    MarkPrice,
    IndexTickers,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct AuxiliaryJob {
    instrument: String,
    endpoint: AuxiliaryEndpoint,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum HistoryEndpoint {
    Kline,
    FundingHistory,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct HistoryJob {
    instrument: String,
    endpoint: HistoryEndpoint,
}

pub(crate) struct OkxReferencePoller {
    client: Client,
    market_tx: mpsc::Sender<MarketFrame>,
    market_store: Arc<dyn MarketStoreWriter>,
    status: mpsc::Sender<AdapterStatus>,
    index_map: RwLock<OkxIndexMap>,
    contract_multipliers: Arc<Mutex<HashMap<String, Decimal>>>,
    halted: HaltedInstruments,
}

impl OkxReferencePoller {
    pub(crate) fn new(
        market_tx: mpsc::Sender<MarketFrame>,
        market_store: Arc<dyn MarketStoreWriter>,
        status: mpsc::Sender<AdapterStatus>,
        contract_multipliers: Arc<Mutex<HashMap<String, Decimal>>>,
    ) -> Result<Self, OkxReferenceError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Ok(Self {
            client: Client::builder().timeout(REQUEST_TIMEOUT).build()?,
            market_tx,
            market_store,
            status,
            index_map: RwLock::new(OkxIndexMap::default()),
            contract_multipliers,
            halted: HaltedInstruments::default(),
        })
    }

    pub(crate) async fn run(
        self,
        watched_rx: watch::Receiver<HashSet<Subscription>>,
        shutdown: CancellationToken,
    ) {
        // One desired watch feeds independently limited auxiliary, history and metadata jobs.
        // Each owns its request/retry; changes or shutdown drop in-flight work. join keeps every
        // job under this poller's lifetime, including shutdown triggered by a closed queue.
        let this = &self;
        let lane_shutdown = shutdown.child_token();
        let auxiliary = {
            let shutdown = lane_shutdown.clone();
            let poll_shutdown = lane_shutdown.clone();
            run_poll_jobs(
                watched_rx.clone(),
                auxiliary_jobs,
                Some(AUXILIARY_POLL_INTERVAL),
                16,
                shutdown,
                move |job| {
                    let shutdown = poll_shutdown.clone();
                    async move {
                        let success = this.poll_auxiliary_job(job).await;
                        if !success && this.market_tx.is_closed() {
                            shutdown.cancel();
                        }
                        success
                    }
                },
            )
        };
        let reference = {
            let shutdown = lane_shutdown.clone();
            run_poll_jobs(
                watched_rx.clone(),
                history_jobs,
                Some(REFERENCE_POLL_INTERVAL),
                8,
                shutdown,
                move |job| async move { this.poll_history_job(job).await },
            )
        };
        let metadata = {
            let shutdown = lane_shutdown;
            run_poll_jobs(
                watched_rx,
                |subscriptions| {
                    let instruments = watched_instruments(subscriptions);
                    if instruments.is_empty() {
                        Vec::new()
                    } else {
                        vec![instruments]
                    }
                },
                Some(METADATA_REFRESH_INTERVAL),
                1,
                shutdown,
                move |watched| async move {
                    match this.poll_metadata(&watched).await {
                        Ok(()) => true,
                        Err(error) => {
                            this.report_error("instruments", &error);
                            false
                        }
                    }
                },
            )
        };
        tokio::join!(auxiliary, reference, metadata);
    }

    async fn poll_auxiliary_job(&self, job: AuxiliaryJob) -> bool {
        // Suspended or delisted contracts reject these queries; skip until trading resumes.
        if self.halted.contains(&job.instrument) {
            return true;
        }
        let instrument = job.instrument.as_str();
        let instrument_query = [("instId", instrument)];
        let swap_query = [("instType", "SWAP"), ("instId", instrument)];
        match job.endpoint {
            AuxiliaryEndpoint::FundingRate => {
                self.publish_realtime_response(
                    "funding-rate",
                    instrument,
                    self.get("/api/v5/public/funding-rate", &instrument_query)
                        .await,
                    parse_funding_rate,
                    include_all_ticks,
                )
                .await
            }
            AuxiliaryEndpoint::OpenInterest => {
                self.publish_realtime_response(
                    "open-interest",
                    instrument,
                    self.get("/api/v5/public/open-interest", &swap_query).await,
                    parse_open_interest,
                    is_auxiliary_tick,
                )
                .await
            }
            AuxiliaryEndpoint::Ticker => {
                self.publish_realtime_response(
                    "ticker",
                    instrument,
                    self.get("/api/v5/market/ticker", &instrument_query).await,
                    parse_market_ticker,
                    include_all_ticks,
                )
                .await
            }
            AuxiliaryEndpoint::MarkPrice => {
                self.publish_realtime_response(
                    "mark-price",
                    instrument,
                    self.get("/api/v5/public/mark-price", &swap_query).await,
                    parse_mark_price,
                    include_all_ticks,
                )
                .await
            }
            AuxiliaryEndpoint::IndexTickers => {
                let index_instrument = match self.index_instrument(instrument).await {
                    Ok(index) => index,
                    Err(error) => {
                        self.report_error("index mapping", &error);
                        return false;
                    }
                };
                let Some(index_instrument) = index_instrument else {
                    return true;
                };
                self.publish_realtime_response(
                    "index-tickers",
                    instrument,
                    self.get(
                        "/api/v5/market/index-tickers",
                        &[("instId", index_instrument.as_str())],
                    )
                    .await,
                    parse_index_price,
                    include_all_ticks,
                )
                .await
            }
        }
    }

    async fn publish_realtime_response(
        &self,
        endpoint: &str,
        instrument: &str,
        response: Result<(String, i64), OkxReferenceError>,
        parse: fn(&str, &str, i64) -> Result<Vec<MarketFrame>, OkxRestProtocolError>,
        include: fn(arb_domain::TickType) -> bool,
    ) -> bool {
        let frames = match response {
            Ok((body, received_timestamp_ns)) => {
                match parse(&body, instrument, received_timestamp_ns) {
                    Ok(frames) => frames,
                    Err(error) => {
                        if let Some(data_error) = error.data_error() {
                            self.report_data_anomaly(Some(instrument), data_error);
                        } else {
                            self.report_error(endpoint, &error);
                        }
                        return false;
                    }
                }
            }
            Err(error) => {
                self.report_error(endpoint, &error);
                return false;
            }
        };

        for frame in frames
            .into_iter()
            .filter_map(|frame| frame.filter_values(include))
        {
            if self.market_tx.send(frame).await.is_err() {
                self.report_error(endpoint, &"realtime market queue closed");
                return false;
            }
        }
        true
    }

    pub(crate) async fn poll_metadata(
        &self,
        watched: &HashSet<String>,
    ) -> Result<(), OkxReferenceError> {
        let (body, received) = self
            .get_with_timeout(
                "/api/v5/public/instruments",
                &[("instType", "SWAP")],
                METADATA_REQUEST_TIMEOUT,
            )
            .await?;
        let mut watched_events = Vec::new();
        let mut missing = watched.clone();
        let rows = match parse_instrument_rows(&body, received, |symbol| watched.contains(symbol)) {
            Ok(rows) => rows,
            Err(error @ (OkxReferenceError::Json(_) | OkxReferenceError::Data(_))) => {
                let data_error = match &error {
                    OkxReferenceError::Data(error) => *error,
                    _ => DataParseError::unparseable("instruments"),
                };
                for symbol in watched {
                    self.market_store
                        .reject_instrument_metadata(
                            Venue::Okx,
                            MarketType::Swap,
                            symbol,
                            data_error,
                        )
                        .await;
                }
                self.contract_multipliers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        for (symbol, result) in rows {
            missing.remove(&symbol);
            match result {
                Ok(event) => {
                    if let ReferenceData::Instrument(item) = &event {
                        self.halted.note(item);
                    }
                    watched_events.push(event);
                }
                Err(error) => {
                    self.market_store
                        .reject_instrument_metadata(Venue::Okx, MarketType::Swap, &symbol, error)
                        .await;
                }
            }
        }
        for symbol in missing {
            self.market_store
                .reject_instrument_metadata(
                    Venue::Okx,
                    MarketType::Swap,
                    &symbol,
                    DataParseError::missing("instId"),
                )
                .await;
        }
        {
            let mut multipliers = self
                .contract_multipliers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            multipliers.clear();
            for event in &watched_events {
                if let ReferenceData::Instrument(item) = event
                    && let Some(multiplier) = item.contract_multiplier
                {
                    multipliers.insert(item.instrument.clone(), multiplier);
                }
            }
        }
        self.send(watched_events).await;
        Ok(())
    }

    async fn poll_history_job(&self, job: HistoryJob) -> bool {
        if self.halted.contains(&job.instrument) {
            return true;
        }
        let instrument = job.instrument.as_str();
        let endpoint = format!("reference({instrument})");
        match job.endpoint {
            HistoryEndpoint::Kline => {
                let query = [("instId", instrument), ("bar", "1m"), ("limit", "100")];
                self.publish_history_response(
                    &endpoint,
                    instrument,
                    self.get("/api/v5/market/history-candles", &query).await,
                    parse_klines,
                )
                .await
            }
            HistoryEndpoint::FundingHistory => {
                let query = [("instId", instrument), ("limit", "100")];
                self.publish_history_response(
                    &endpoint,
                    instrument,
                    self.get("/api/v5/public/funding-rate-history", &query)
                        .await,
                    parse_funding_history,
                )
                .await
            }
        }
    }

    async fn publish_history_response(
        &self,
        endpoint: &str,
        instrument: &str,
        response: Result<(String, i64), OkxReferenceError>,
        parse: fn(&str, &str, i64) -> Result<ReferenceData, OkxReferenceError>,
    ) -> bool {
        let event = match response {
            Ok((body, received)) => match parse(&body, instrument, received) {
                Ok(event) => event,
                Err(error) => {
                    self.report_error(endpoint, &error);
                    return false;
                }
            },
            Err(error) => {
                self.report_error(endpoint, &error);
                return false;
            }
        };
        self.send([event]).await;
        true
    }

    async fn index_instrument(
        &self,
        swap_instrument: &str,
    ) -> Result<Option<String>, OkxReferenceError> {
        {
            let mapping = self.index_map.read().await;
            if let Some(index) = mapping.swap_to_index.get(swap_instrument) {
                return Ok(index.clone());
            }
        }
        let (body, _) = self
            .get_with_timeout(
                "/api/v5/public/instruments",
                &[("instType", "SWAP"), ("instId", swap_instrument)],
                METADATA_REQUEST_TIMEOUT,
            )
            .await?;
        let index = parse_index_instrument(&body, swap_instrument)?;
        self.index_map
            .write()
            .await
            .swap_to_index
            .insert(swap_instrument.to_owned(), index.clone());
        Ok(index)
    }

    async fn get(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<(String, i64), OkxReferenceError> {
        self.get_with_timeout(path, query, REQUEST_TIMEOUT).await
    }

    async fn get_with_timeout(
        &self,
        path: &str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<(String, i64), OkxReferenceError> {
        request(&self.client, path, query, timeout).await
    }

    async fn send(&self, events: impl IntoIterator<Item = ReferenceData>) {
        for event in events {
            self.market_store.write(event).await;
        }
    }

    fn report_error(&self, endpoint: &str, error: &dyn std::fmt::Display) {
        let message = format!("OKX REST {endpoint}: {error}");
        tracing::warn!(venue = "okx", market_type = "swap", %message);
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            state: AdapterState::ProtocolError(message),
        });
    }

    fn report_data_anomaly(
        &self,
        symbol: Option<&str>,
        error: arb_domain::data_anomaly::DataParseError,
    ) {
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            state: AdapterState::DataAnomaly {
                symbol: symbol.map(str::to_owned),
                error,
            },
        });
    }
}

pub(super) async fn request(
    client: &Client,
    path: &str,
    query: &[(&str, &str)],
    timeout: Duration,
) -> Result<(String, i64), OkxReferenceError> {
    let response = client
        .get(format!("{REST_BASE_URL}{path}"))
        .query(query)
        .timeout(timeout)
        .send()
        .await?
        .error_for_status()?;
    let body = response.text().await?;
    Ok((body, unix_timestamp_ns()?))
}

fn watched_instruments(subscriptions: &HashSet<Subscription>) -> HashSet<String> {
    subscriptions
        .iter()
        .map(|subscription| subscription.instrument.clone())
        .collect()
}

fn auxiliary_jobs(subscriptions: &HashSet<Subscription>) -> Vec<AuxiliaryJob> {
    watched_instruments(subscriptions)
        .into_iter()
        .flat_map(|instrument| {
            [
                AuxiliaryEndpoint::FundingRate,
                AuxiliaryEndpoint::OpenInterest,
                AuxiliaryEndpoint::Ticker,
                AuxiliaryEndpoint::MarkPrice,
                AuxiliaryEndpoint::IndexTickers,
            ]
            .into_iter()
            .map(move |endpoint| AuxiliaryJob {
                instrument: instrument.clone(),
                endpoint,
            })
        })
        .collect()
}

fn history_jobs(subscriptions: &HashSet<Subscription>) -> Vec<HistoryJob> {
    watched_instruments(subscriptions)
        .into_iter()
        .flat_map(|instrument| {
            [HistoryEndpoint::Kline, HistoryEndpoint::FundingHistory]
                .into_iter()
                .map(move |endpoint| HistoryJob {
                    instrument: instrument.clone(),
                    endpoint,
                })
        })
        .collect()
}

fn parse_index_instrument(
    text: &str,
    swap_instrument: &str,
) -> Result<Option<String>, OkxReferenceError> {
    let envelope: Envelope = serde_json::from_str(text)?;
    ensure_success(&envelope)?;
    for item in envelope.data {
        if item["instId"].as_str() != Some(swap_instrument)
            || item["ctType"].as_str() != Some("linear")
        {
            continue;
        }
        return Ok(non_empty(&item, "uly"));
    }
    Ok(None)
}

fn include_all_ticks(_: arb_domain::TickType) -> bool {
    true
}

#[derive(Deserialize)]
pub(super) struct Envelope {
    code: String,
    // The message is diagnostic text and successful responses may omit it.
    #[serde(default)]
    msg: String,
    pub(super) data: Vec<Value>,
}

type InstrumentRows = Vec<(String, Result<ReferenceData, DataParseError>)>;

fn parse_instrument_rows(
    text: &str,
    received: i64,
    wanted: impl Fn(&str) -> bool,
) -> Result<InstrumentRows, OkxReferenceError> {
    let envelope: Envelope = serde_json::from_str(text)?;
    ensure_success(&envelope)?;
    Ok(envelope
        .data
        .into_iter()
        .filter_map(|item| {
            let instrument = non_empty(&item, "instId")?;
            if !wanted(&instrument) {
                return None;
            }
            let result = parse_instrument_row(&item, &instrument, received)
                .map(|metadata| ReferenceData::Instrument(Box::new(metadata)));
            Some((instrument, result))
        })
        .collect())
}

fn parse_instrument_row(
    item: &Value,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, DataParseError> {
    // SWAP leaves baseCcy/quoteCcy empty and encodes the underlying pair in instId.
    let mut parts = instrument.split('-');
    let base = parts
        .next()
        .filter(|asset| !asset.is_empty())
        .ok_or_else(|| DataParseError::unparseable("instId"))?;
    let quote = parts
        .next()
        .filter(|asset| !asset.is_empty())
        .ok_or_else(|| DataParseError::unparseable("instId"))?;
    let required = |field| match item.get(field) {
        None | Some(Value::Null) => Err(DataParseError::missing(field)),
        Some(Value::String(raw)) if !raw.is_empty() => Ok(raw.as_str()),
        Some(_) => Err(DataParseError::unparseable(field)),
    };
    let decimal = |field| {
        required(field)?
            .parse::<Decimal>()
            .map_err(|_| DataParseError::unparseable(field))
    };
    let multiplier = decimal("ctVal")?;
    if multiplier <= Decimal::ZERO {
        return Err(DataParseError::implausible("ctVal"));
    }
    let base_quantity = |field| {
        decimal(field)?
            .checked_mul(multiplier)
            .ok_or_else(|| DataParseError::implausible(field))
    };
    let status = required("state")?;
    let metadata = InstrumentMetadata {
        pair: market_pair(Venue::Okx, MarketType::Swap, instrument),
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: instrument.into(),
        base_asset: non_empty(item, "baseCcy").unwrap_or_else(|| base.into()),
        quote_asset: non_empty(item, "quoteCcy").unwrap_or_else(|| quote.into()),
        settle_asset: Some(required("settleCcy")?.into()),
        instrument_kind: InstrumentKind::Perpetual,
        contract_multiplier: Some(multiplier),
        contract_multiplier_asset: Some(required("ctValCcy")?.into()),
        price_tick: Some(decimal("tickSz")?),
        quantity_step: Some(base_quantity("lotSz")?),
        min_quantity: Some(base_quantity("minSz")?),
        max_market_quantity: Some(base_quantity("maxMktSz")?),
        // The instrument feed does not publish a minimum notional for swaps.
        min_notional: None,
        status: status.into(),
        trading_status: if status == "live" {
            InstrumentTradingStatus::Trading
        } else {
            InstrumentTradingStatus::Halted
        },
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
        time: received,
        timeliness: 0,
        source: "REST /api/v5/public/instruments?instType=SWAP".into(),
    };
    validate_instrument(&metadata)?;
    Ok(metadata)
}

pub(crate) fn parse_klines(
    text: &str,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<ReferenceData, OkxReferenceError> {
    let points = parse_kline_points(text, MarketType::Swap)?;
    let time = points
        .last()
        .map_or(received_timestamp_ns, |point| point.close_time);
    Ok(ReferenceData::KlineSeries(KlineSeries {
        pair: market_pair(Venue::Okx, MarketType::Swap, instrument),
        interval: "1m".into(),
        interval_ns: ONE_MINUTE_NS,
        points,
        time,
        timeliness: received_timestamp_ns.saturating_sub(time),
        source: "REST /api/v5/market/history-candles".into(),
    }))
}

pub(crate) fn parse_kline_points(
    text: &str,
    market_type: MarketType,
) -> Result<Vec<KlinePoint>, OkxReferenceError> {
    let envelope: Envelope = serde_json::from_str(text)?;
    ensure_success(&envelope)?;
    let base_volume_index = match market_type {
        MarketType::Spot | MarketType::CrossMargin => 5,
        MarketType::Swap => 6,
        _ => return Err(OkxReferenceError::InvalidCandleSubscription),
    };
    let mut points = envelope
        .data
        .into_iter()
        .map(|row| {
            let row = row
                .as_array()
                .ok_or(OkxReferenceError::InvalidField("candle"))?;
            if row.len() < 9 {
                return Err(OkxReferenceError::InvalidKline(row.len()));
            }
            if row[8].as_str() != Some("1") {
                return Ok(None);
            }
            let open_time = milliseconds_to_nanoseconds(parse_i64(&row[0], "ts")?)?;
            Ok(Some(KlinePoint {
                open_time,
                close_time: open_time
                    .checked_add(ONE_MINUTE_NS - 1)
                    .ok_or(OkxReferenceError::TimestampOutOfRange(open_time))?,
                open: parse_decimal_value(&row[1], "open")?,
                high: parse_decimal_value(&row[2], "high")?,
                low: parse_decimal_value(&row[3], "low")?,
                close: parse_decimal_value(&row[4], "close")?,
                base_volume: parse_decimal_value(&row[base_volume_index], "volume")?,
                quote_volume: parse_decimal_value(&row[7], "volCcyQuote")?,
                trade_count: None,
            }))
        })
        .collect::<Result<Vec<_>, OkxReferenceError>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    points.sort_by_key(|point| point.open_time);
    Ok(points)
}

pub(super) fn timestamp_ms_ceil(ns: i64) -> Result<i64, OkxReferenceError> {
    let milliseconds = ns / MILLISECONDS_PER_NANOSECOND;
    if ns % MILLISECONDS_PER_NANOSECOND == 0 {
        Ok(milliseconds)
    } else {
        milliseconds
            .checked_add(1)
            .ok_or(OkxReferenceError::TimestampOutOfRange(ns))
    }
}

pub(crate) fn parse_funding_history(
    text: &str,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<ReferenceData, OkxReferenceError> {
    let envelope: Envelope = serde_json::from_str(text)?;
    ensure_success(&envelope)?;
    let mut points = envelope
        .data
        .into_iter()
        .map(|item| {
            Ok(HistoricalRatePoint {
                time: milliseconds_to_nanoseconds(parse_i64_field(&item, "fundingTime")?)?,
                value: required_decimal(&item, "fundingRate")?,
            })
        })
        .collect::<Result<Vec<_>, OkxReferenceError>>()?;
    points.sort_by_key(|point| point.time);
    let period_ns = points
        .windows(2)
        .last()
        .map(|items| items[1].time.saturating_sub(items[0].time));
    let time = points
        .last()
        .map_or(received_timestamp_ns, |point| point.time);
    Ok(ReferenceData::HistoricalRateSeries(HistoricalRateSeries {
        pair: market_pair(Venue::Okx, MarketType::Swap, instrument),
        r#type: HistoricalRateType::Funding,
        semantics: RateSemantics::PositiveLongPaysShort,
        period_ns,
        points,
        time,
        timeliness: received_timestamp_ns.saturating_sub(time),
        source: "REST /api/v5/public/funding-rate-history".into(),
    }))
}

pub(super) fn ensure_success(envelope: &Envelope) -> Result<(), OkxReferenceError> {
    if envelope.code == "0" {
        Ok(())
    } else {
        Err(OkxReferenceError::Api(format!(
            "code={} message={}",
            envelope.code, envelope.msg
        )))
    }
}

fn string(value: &Value, field: &'static str) -> Result<String, OkxReferenceError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(OkxReferenceError::MissingField(field))
}

fn non_empty(value: &Value, field: &'static str) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(super) fn required_decimal(
    value: &Value,
    field: &'static str,
) -> Result<Decimal, OkxReferenceError> {
    parse_decimal(field, &string(value, field)?)
}

fn parse_decimal_value(value: &Value, field: &'static str) -> Result<Decimal, OkxReferenceError> {
    value
        .as_str()
        .ok_or(OkxReferenceError::InvalidField(field))
        .and_then(|value| parse_decimal(field, value))
}

fn parse_decimal(field: &'static str, value: &str) -> Result<Decimal, OkxReferenceError> {
    Decimal::from_str(value).map_err(|_| OkxReferenceError::InvalidNumber(field, value.to_owned()))
}

fn parse_i64(value: &Value, field: &'static str) -> Result<i64, OkxReferenceError> {
    value
        .as_str()
        .ok_or(OkxReferenceError::InvalidField(field))?
        .parse()
        .map_err(|_| OkxReferenceError::InvalidNumber(field, value.to_string()))
}

pub(super) fn parse_i64_field(
    value: &Value,
    field: &'static str,
) -> Result<i64, OkxReferenceError> {
    value
        .get(field)
        .ok_or(OkxReferenceError::MissingField(field))
        .and_then(|value| parse_i64(value, field))
}

pub(super) fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, OkxReferenceError> {
    value
        .checked_mul(1_000_000)
        .ok_or(OkxReferenceError::TimestampOutOfRange(value))
}

fn unix_timestamp_ns() -> Result<i64, OkxReferenceError> {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| OkxReferenceError::Clock(error.to_string()))?
        .as_nanos();
    i64::try_from(nanoseconds)
        .map_err(|_| OkxReferenceError::Clock("timestamp does not fit i64".into()))
}

#[derive(Debug, Error)]
pub(crate) enum OkxReferenceError {
    #[error(transparent)]
    Data(#[from] DataParseError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("OKX API error: {0}")]
    Api(String),
    #[error("missing required field {0}")]
    MissingField(&'static str),
    #[error("invalid field {0}")]
    InvalidField(&'static str),
    #[error("invalid number in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("millisecond timestamp cannot be represented as nanoseconds: {0}")]
    TimestampOutOfRange(i64),
    #[error("kline row has {0} fields; expected at least 9")]
    InvalidKline(usize),
    #[error("system clock error: {0}")]
    Clock(String),
    #[error("invalid snapshot subscription: {0}")]
    InvalidSubscription(String),
    #[error("missing OKX instrument metadata for {0}")]
    MissingMetadata(String),
    #[error("invalid minute candle subscription")]
    InvalidCandleSubscription,
    #[error("invalid minute candle range: [{from_ns}, {to_ns})")]
    InvalidCandleRange { from_ns: i64, to_ns: i64 },
    #[error("minute candle pagination did not advance")]
    CandlePaginationStalled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_swap_metadata() {
        let events = parse_instrument_rows(
            r#"{"code":"0","msg":"","data":[{"instId":"BTC-USDT-SWAP","baseCcy":"","quoteCcy":"","settleCcy":"USDT","ctVal":"0.01","ctValCcy":"BTC","tickSz":"0.1","lotSz":"0.01","minSz":"0.01","maxMktSz":"1000","state":"live"}]}"#,
            1_700_000_000_000_000_000,
            |_| true,
        )
        .unwrap();
        let ReferenceData::Instrument(item) = events[0].1.as_ref().unwrap() else {
            panic!("expected metadata");
        };
        assert_eq!(item.base_asset, "BTC");
        assert_eq!(item.quote_asset, "USDT");
        assert_eq!(item.contract_multiplier, Some(Decimal::new(1, 2)));
        assert_eq!(item.contract_multiplier_asset.as_deref(), Some("BTC"));
        assert_eq!(item.quantity_step, Some(Decimal::new(1, 4)));
        assert_eq!(item.min_quantity, Some(Decimal::new(1, 4)));
        assert_eq!(item.max_market_quantity, Some(Decimal::from(10)));
    }

    #[test]
    fn scales_swap_quantity_rules_from_contracts_to_base() {
        let events = parse_instrument_rows(
            r#"{"code":"0","msg":"","data":[{"instId":"DOOD-USDT-SWAP","baseCcy":"","quoteCcy":"","settleCcy":"USDT","ctVal":"1000","ctValCcy":"DOOD","tickSz":"0.000001","lotSz":"1","minSz":"1","maxMktSz":"2","state":"live"},{"instId":"X-USDT-SWAP","settleCcy":"USDT","tickSz":"0.1","lotSz":"1","minSz":"1","maxMktSz":"5","state":"live"}]}"#,
            1_700_000_000_000_000_000,
            |_| true,
        )
        .unwrap();
        let ReferenceData::Instrument(item) = events[0].1.as_ref().unwrap() else {
            panic!("expected metadata");
        };
        assert_eq!(item.quantity_step, Some(Decimal::from(1000)));
        assert_eq!(item.min_quantity, Some(Decimal::from(1000)));
        assert_eq!(item.max_market_quantity, Some(Decimal::from(2000)));
        assert_eq!(
            events[1].1.as_ref().unwrap_err(),
            &DataParseError::missing("ctVal")
        );
    }

    #[test]
    fn parses_only_linear_swap_underlying_index() {
        let index = parse_index_instrument(
            r#"{"code":"0","msg":"","data":[{"instId":"BTC-USDT-SWAP","uly":"BTC-USDT","ctType":"linear"}]}"#,
            "BTC-USDT-SWAP",
        )
        .unwrap();
        assert_eq!(index, Some("BTC-USDT".to_owned()));

        let inverse = parse_index_instrument(
            r#"{"code":"0","msg":"","data":[{"instId":"BTC-USD-SWAP","uly":"BTC-USD","ctType":"inverse"}]}"#,
            "BTC-USD-SWAP",
        )
        .unwrap();
        assert_eq!(inverse, None);
    }

    #[test]
    fn parses_confirmed_candles_only() {
        let event = parse_klines(
            r#"{"code":"0","msg":"","data":[["1700000000000","1","2","0.5","1.5","100","10","15","1"],["1700000060000","1.5","2","1","1.7","20","2","3","0"]]}"#,
            "BTC-USDT-SWAP",
            1_700_000_120_000_000_000,
        )
        .unwrap();
        let ReferenceData::KlineSeries(series) = event else {
            panic!("expected klines");
        };
        assert_eq!(series.points.len(), 1);
        assert_eq!(series.points[0].base_volume, Decimal::from(10));
    }

    #[test]
    fn closed_candle_range_uses_open_time_and_preserves_decimal_values() {
        let points = parse_kline_points(
            r#"{"code":"0","msg":"","data":[["1700000000000","1.10","2.20","0.90","2.00","3.5","10.5","20.0","1"],["1700000060000","2","3","1","2.5","4","11","22","1"],["1700000120000","2.5","3","2","2.7","0","0","0","0"]]}"#,
            MarketType::Swap,
        )
        .unwrap();
        let selected = points
            .into_iter()
            .filter(|point| point.open_time >= 1_700_000_000_000_000_000)
            .filter(|point| point.open_time < 1_700_000_060_000_000_000)
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].open, Decimal::new(110, 2));
        assert_eq!(selected[0].base_volume, Decimal::new(105, 1));

        let spot_points = parse_kline_points(
            r#"{"code":"0","msg":"","data":[["1700000000000","1.10","2.20","0.90","2.00","3.5","10.5","20.0","1"]]}"#,
            MarketType::Spot,
        )
        .unwrap();
        assert_eq!(spot_points[0].base_volume, Decimal::new(35, 1));
        assert_eq!(spot_points[0].quote_volume, Decimal::new(200, 1));
    }

    #[test]
    fn runtime_jobs_are_keyed_by_symbol_and_endpoint() {
        let subscriptions = ["BTC-USDT-SWAP", "ETH-USDT-SWAP"]
            .into_iter()
            .map(|instrument| Subscription {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: instrument.into(),
                channel: arb_domain::MarketChannel::BestBidAsk,
            })
            .collect();

        let auxiliary = auxiliary_jobs(&subscriptions);
        assert_eq!(auxiliary.len(), 10);
        assert!(auxiliary.iter().any(|job| {
            job.instrument == "BTC-USDT-SWAP" && job.endpoint == AuxiliaryEndpoint::IndexTickers
        }));
        assert!(auxiliary.iter().any(|job| {
            job.instrument == "ETH-USDT-SWAP" && job.endpoint == AuxiliaryEndpoint::FundingRate
        }));

        let history = history_jobs(&subscriptions);
        assert_eq!(history.len(), 4);
        assert!(history.iter().any(|job| {
            job.instrument == "BTC-USDT-SWAP" && job.endpoint == HistoryEndpoint::Kline
        }));
        assert!(history.iter().any(|job| {
            job.instrument == "ETH-USDT-SWAP" && job.endpoint == HistoryEndpoint::FundingHistory
        }));
    }

    #[test]
    fn funding_quote_uses_zero_rate_and_mark_candle_open() {
        let target = 1_700_000_000_000_000_000;
        let quote = parse_funding_quote(
            r#"{"code":"0","msg":"","data":[{"fundingRate":"0","fundingTime":"1700000000000"}]}"#,
            r#"{"code":"0","msg":"","data":[["1700000015000","101.25","102","100","101","0","0","0","1"]]}"#,
            target,
        )
        .unwrap()
        .unwrap();
        assert_eq!(quote.rate, Decimal::ZERO);
        assert_eq!(quote.mark_price, Decimal::new(10125, 2));
        assert_eq!(quote.timestamp_ns, target);
    }

    #[test]
    fn funding_quote_rejects_bad_mark_and_strict_time_boundary() {
        let target = 1_700_000_000_000_000_000;
        let mark =
            r#"{"code":"0","msg":"","data":[["1700000015000","0","0","0","0","0","0","0","1"]]}"#;
        assert!(parse_funding_quote(
            r#"{"code":"0","msg":"","data":[{"fundingRate":"0.1","fundingTime":"1700000000000"}]}"#,
            mark,
            target,
        )
        .unwrap()
        .is_none());
        assert!(parse_funding_quote(
            r#"{"code":"0","msg":"","data":[{"fundingRate":"0.1","fundingTime":"1700600000000"}]}"#,
            r#"{"code":"0","msg":"","data":[["1700600015000","101","102","100","101","0","0","0","1"]]}"#,
            target,
        )
        .unwrap()
        .is_none());
        assert!(
            parse_funding_quote(
                r#"{"code":"0","msg":"","data":[]}"#,
                r#"{"code":"0","msg":"","data":[]}"#,
                target,
            )
            .unwrap()
            .is_none()
        );
    }
}
