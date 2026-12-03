//! Binance 行情功能共用的 Spot API 家族公共行情与参考数据轮询器及一次性 snapshot helper。
//!
//! 本模块按独立批次/端点调度 Spot/Cross Margin 的价格、24h ticker 和目录请求（目录定期刷新，
//! 非 TRADING 品种从批次中剔除），将
//! 实时辅助帧送入队列并把低频参考数据写入 `MarketStoreWriter`；`fetch_rest_snapshot` 和分钟
//! 历史 helper 只做一次性请求并返回调用方指定的结果，不管理 WebSocket 会话或私有认证。

use super::reference_protocol::{
    KlineContext, ReferenceProtocolError, fetch_minute_candles as fetch_binance_minute_candles,
    parse_exchange_info, parse_exchange_info_rows, parse_klines,
};
use super::session::watched_instruments;
use super::spot_rest_protocol::{SpotRestProtocolError, parse_price_tickers, parse_ticker_24h};
use crate::market_data::shared::instrument_rules::publish_instrument_rules;
use adapter_polling::{HaltedInstruments, rest::run_poll_jobs, rest_last_price};
use arb_domain::{
    InstrumentMetadata, KlinePoint, MarketFrame, MarketType, ReferenceData, Subscription, Venue,
};
use arb_ports::{AdapterState, AdapterStatus, MarketStoreWriter};
use reqwest::Client;
use rust_decimal::Decimal;
use std::{
    collections::HashSet,
    error::Error,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

// Use the same official API host as discovery and Spot execution. The data-api mirror can return
// a non-schema response in some regions, which prevents exchangeInfo metadata from reaching the
// MarketStore and blocks a newly monitored Spot leg from becoming executable.
const REST_BASE_URL: &str = "https://api.binance.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const METADATA_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const AUXILIARY_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// exchangeInfo refresh; also how soon a delisting or BREAK status is noticed while subscribed.
const METADATA_REFRESH_INTERVAL: Duration = Duration::from_mins(30);
const REFERENCE_POLL_INTERVAL: Duration = Duration::from_secs(30);
const SYMBOLS_PER_BATCH: usize = 20;

/// Fetches one Binance Spot-family instrument snapshot without touching runtime state.
pub(crate) async fn fetch_rest_snapshot(
    profile: SpotRestProfile,
    subscription: &Subscription,
) -> Result<(InstrumentMetadata, Decimal), Box<dyn Error + Send + Sync>> {
    validate_subscription(profile, subscription)?;

    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    let symbol = subscription.instrument.as_str();
    let price_query = [("symbol", symbol)];
    let (price, metadata) = tokio::try_join!(
        request(
            &client,
            "/api/v3/ticker/price",
            &price_query,
            REQUEST_TIMEOUT,
        ),
        fetch_instrument_metadata(profile, subscription),
    )?;
    let last_price = rest_last_price(
        &parse_price_tickers(
            &price.body,
            profile.market_type,
            price.received_timestamp_ns,
        )?,
        subscription,
    )?;
    Ok((metadata, last_price))
}

/// Fetches one Binance Spot-family instrument's rules without requesting a price.
pub(crate) async fn fetch_instrument_metadata(
    profile: SpotRestProfile,
    subscription: &Subscription,
) -> Result<InstrumentMetadata, SpotRestError> {
    validate_subscription(profile, subscription)?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder()
        .timeout(METADATA_REQUEST_TIMEOUT)
        .build()?;
    let symbol = subscription.instrument.as_str();
    let query = [("symbol", symbol), ("showPermissionSets", "false")];
    let response = request(
        &client,
        "/api/v3/exchangeInfo",
        &query,
        METADATA_REQUEST_TIMEOUT,
    )
    .await?;
    select_metadata(
        parse_exchange_info(
            &response.body,
            profile.market_type,
            response.received_timestamp_ns,
            "REST /api/v3/exchangeInfo?showPermissionSets=false",
            subscription.instrument.as_str(),
        )?,
        profile,
        symbol,
    )
}

fn validate_subscription(
    profile: SpotRestProfile,
    subscription: &Subscription,
) -> Result<(), SpotRestError> {
    if subscription.venue != Venue::Binance
        || subscription.market_type != profile.market_type
        || subscription.instrument.is_empty()
    {
        return Err(SpotRestError::InvalidSubscription(format!(
            "expected Binance {:?} with a non-empty instrument, got {:?} {:?} {}",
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
    profile: SpotRestProfile,
    symbol: &str,
) -> Result<InstrumentMetadata, SpotRestError> {
    events
        .into_iter()
        .find_map(|event| match event {
            ReferenceData::Instrument(metadata)
                if metadata.venue == Venue::Binance
                    && metadata.market_type == profile.market_type
                    && metadata.instrument == symbol =>
            {
                Some(*metadata)
            }
            _ => None,
        })
        .ok_or_else(|| SpotRestError::MissingMetadata(symbol.into()))
}

/// Fetches closed one-minute trade candles for a Binance Spot-family product.
pub(crate) async fn fetch_minute_candles(
    profile: SpotRestProfile,
    subscription: &Subscription,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, Box<dyn Error + Send + Sync>> {
    validate_subscription(profile, subscription)?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    Ok(fetch_binance_minute_candles(
        &client,
        REST_BASE_URL,
        "/api/v3/klines",
        subscription,
        from_ns,
        to_ns,
    )
    .await?)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SpotRestProfile {
    pub(crate) market_type: MarketType,
    pub(crate) log_name: &'static str,
}

pub(crate) struct SpotMarketRestPoller {
    profile: SpotRestProfile,
    client: Client,
    market_tx: mpsc::Sender<MarketFrame>,
    market_store: Arc<dyn MarketStoreWriter>,
    status: mpsc::Sender<AdapterStatus>,
    halted: HaltedInstruments,
}

impl SpotMarketRestPoller {
    pub(crate) fn new(
        profile: SpotRestProfile,
        market_tx: mpsc::Sender<MarketFrame>,
        market_store: Arc<dyn MarketStoreWriter>,
        status: mpsc::Sender<AdapterStatus>,
    ) -> Result<Self, SpotRestError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        if !matches!(
            profile.market_type,
            MarketType::Spot | MarketType::CrossMargin
        ) {
            return Err(SpotRestError::UnsupportedMarketType(profile.market_type));
        }
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        Ok(Self {
            profile,
            client,
            market_tx,
            market_store,
            status,
            halted: HaltedInstruments::default(),
        })
    }

    pub(crate) async fn run(
        self,
        watched_rx: watch::Receiver<HashSet<Subscription>>,
        shutdown: CancellationToken,
    ) {
        // All lanes consume the same desired watch. Each native batch/endpoint owns its cadence
        // and retry; slow metadata or one failed batch never delays the other auxiliary batches.
        // join owns all futures, and watch changes/shutdown cancel their network and queue waits.
        let this = &self;
        tokio::join!(
            run_poll_jobs(
                watched_rx.clone(),
                |desired| symbol_batches(desired)
                    .into_iter()
                    .flat_map(|symbols| [
                        (symbols.clone(), SpotTicker::Last),
                        (symbols, SpotTicker::Volume),
                    ])
                    .collect(),
                Some(AUXILIARY_POLL_INTERVAL),
                4,
                shutdown.clone(),
                |(symbols, kind)| async move { this.poll_ticker(&symbols, kind).await },
            ),
            run_poll_jobs(
                watched_rx.clone(),
                |desired| watched_instruments(desired).into_iter().collect(),
                Some(REFERENCE_POLL_INTERVAL),
                4,
                shutdown.clone(),
                |symbol| async move { this.poll_kline(&symbol).await },
            ),
            run_poll_jobs(
                watched_rx,
                |desired| if desired.is_empty() {
                    Vec::new()
                } else {
                    vec![watched_instruments(desired)]
                },
                Some(METADATA_REFRESH_INTERVAL),
                1,
                shutdown,
                |symbols| async move { this.poll_exchange_info(&symbols).await },
            ),
        );
    }

    async fn poll_ticker(&self, symbols: &[String], kind: SpotTicker) -> bool {
        let endpoint = match kind {
            SpotTicker::Last => "/api/v3/ticker/price",
            SpotTicker::Volume => "/api/v3/ticker/24hr",
        };
        // One halted symbol must not fail the whole batch request.
        let symbols = symbols
            .iter()
            .filter(|symbol| !self.halted.contains(symbol))
            .cloned()
            .collect::<Vec<_>>();
        if symbols.is_empty() {
            return true;
        }
        let response = self.get_symbols(endpoint, &symbols).await;
        self.handle_response(endpoint, response, |response| match kind {
            SpotTicker::Last => parse_price_tickers(
                &response.body,
                self.profile.market_type,
                response.received_timestamp_ns,
            ),
            SpotTicker::Volume => parse_ticker_24h(
                &response.body,
                self.profile.market_type,
                response.received_timestamp_ns,
            ),
        })
        .await
            == 1
    }

    async fn poll_exchange_info(&self, watched: &HashSet<String>) -> bool {
        match self
            .get_with_timeout(
                "/api/v3/exchangeInfo",
                &[("showPermissionSets", "false")],
                METADATA_REQUEST_TIMEOUT,
            )
            .await
        {
            Ok(response) => {
                let rows = parse_exchange_info_rows(
                    &response.body,
                    self.profile.market_type,
                    response.received_timestamp_ns,
                    "REST /api/v3/exchangeInfo?showPermissionSets=false",
                    |symbol| watched.contains(symbol),
                );
                match publish_instrument_rules(
                    rows,
                    watched,
                    self.profile.market_type,
                    self.market_store.as_ref(),
                    &self.halted,
                )
                .await
                {
                    Ok(success) => return success,
                    Err(error) => self.report_error("exchangeInfo", &error),
                }
            }
            Err(error) => self.report_error("exchangeInfo", &error),
        }
        false
    }

    async fn poll_kline(&self, symbol: &str) -> bool {
        if self.halted.contains(symbol) {
            return true;
        }
        let query = [("symbol", symbol), ("interval", "1m"), ("limit", "100")];
        match self.get("/api/v3/klines", &query).await {
            Ok(response) => match parse_klines(
                &response.body,
                KlineContext {
                    market_type: self.profile.market_type,
                    symbol,
                    interval: "1m",
                    interval_ns: 60_000_000_000,
                    received_timestamp_ns: response.received_timestamp_ns,
                    source: "REST /api/v3/klines",
                },
            ) {
                Ok(event) => {
                    self.send_reference([event]).await;
                    true
                }
                Err(error) => {
                    self.report_error("klines", &error);
                    false
                }
            },
            Err(error) => {
                self.report_error("klines", &error);
                false
            }
        }
    }

    async fn handle_response<F>(
        &self,
        endpoint: &'static str,
        response: Result<RestResponse, SpotRestError>,
        parse: F,
    ) -> usize
    where
        F: FnOnce(RestResponse) -> Result<Vec<MarketFrame>, SpotRestProtocolError>,
    {
        match response {
            Ok(response) => match parse(response) {
                Ok(ticks) => {
                    self.send_ticks(ticks).await;
                    1
                }
                Err(error) => {
                    if let Some(data_error) = error.data_error() {
                        self.report_data_anomaly(data_error);
                    } else {
                        self.report_error(endpoint, &error);
                    }
                    0
                }
            },
            Err(error) => {
                self.report_error(endpoint, &error);
                0
            }
        }
    }

    async fn get_symbols(
        &self,
        path: &'static str,
        symbols: &[String],
    ) -> Result<RestResponse, SpotRestError> {
        let symbols = serde_json::to_string(symbols)?;
        self.get(path, &[("symbols", symbols.as_str())]).await
    }

    async fn get(
        &self,
        path: &'static str,
        query: &[(&str, &str)],
    ) -> Result<RestResponse, SpotRestError> {
        self.get_with_timeout(path, query, REQUEST_TIMEOUT).await
    }

    async fn get_with_timeout(
        &self,
        path: &'static str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<RestResponse, SpotRestError> {
        request(&self.client, path, query, timeout).await
    }

    async fn send_ticks(&self, ticks: Vec<MarketFrame>) {
        for tick in ticks {
            if self.market_tx.send(tick).await.is_err() {
                break;
            }
        }
    }

    async fn send_reference(&self, events: impl IntoIterator<Item = ReferenceData>) {
        for event in events {
            self.market_store.write(event).await;
        }
    }

    fn report_error(&self, endpoint: &str, error: &dyn std::fmt::Display) {
        let source = format!("Binance {} REST {endpoint}", self.profile.log_name);
        let message = format!("{source}: {error}");
        tracing::warn!(venue = "binance", market_type = self.profile.log_name, %message);
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Binance,
            market_type: self.profile.market_type,
            state: AdapterState::ProtocolError(message),
        });
    }

    fn report_data_anomaly(&self, error: arb_domain::data_anomaly::DataParseError) {
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Binance,
            market_type: self.profile.market_type,
            state: AdapterState::DataAnomaly {
                symbol: None,
                error,
            },
        });
    }
}

#[derive(Clone, Copy)]
enum SpotTicker {
    Last,
    Volume,
}

fn symbol_batches(desired: &HashSet<Subscription>) -> Vec<Vec<String>> {
    let mut symbols = watched_instruments(desired).into_iter().collect::<Vec<_>>();
    symbols.sort_unstable();
    symbols
        .chunks(SYMBOLS_PER_BATCH)
        .map(<[String]>::to_vec)
        .collect()
}

fn unix_timestamp_ns() -> Result<i64, SpotRestError> {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| SpotRestError::Clock(error.to_string()))?
        .as_nanos();
    i64::try_from(nanoseconds)
        .map_err(|_| SpotRestError::Clock("timestamp does not fit i64".into()))
}

struct RestResponse {
    body: String,
    received_timestamp_ns: i64,
}

async fn request(
    client: &Client,
    path: &'static str,
    query: &[(&str, &str)],
    timeout: Duration,
) -> Result<RestResponse, SpotRestError> {
    let response = client
        .get(format!("{REST_BASE_URL}{path}"))
        .query(query)
        .timeout(timeout)
        .send()
        .await?
        .error_for_status()?;
    let body = response.text().await?;
    Ok(RestResponse {
        body,
        received_timestamp_ns: unix_timestamp_ns()?,
    })
}

#[derive(Debug, Error)]
pub(crate) enum SpotRestError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Reference(#[from] ReferenceProtocolError),
    #[error("system clock error: {0}")]
    Clock(String),
    #[error("spot REST poller does not support market type {0:?}")]
    UnsupportedMarketType(MarketType),
    #[error("invalid Binance Spot-family REST snapshot subscription: {0}")]
    InvalidSubscription(String),
    #[error("Binance Spot-family REST snapshot omitted metadata for {0}")]
    MissingMetadata(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::MarketChannel;

    #[test]
    fn native_batches_are_bounded_and_empty_watch_does_not_poll() {
        assert!(symbol_batches(&HashSet::new()).is_empty());
        let desired = (0..45)
            .map(|i| Subscription {
                venue: Venue::Binance,
                market_type: MarketType::Spot,
                instrument: format!("S{i:02}"),
                channel: MarketChannel::BestBidAsk,
            })
            .collect();
        let batches = symbol_batches(&desired);
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            [20, 20, 5]
        );
        assert_eq!(batches.concat().len(), 45);
    }
}
