//! Binance USDⓈ-M Futures 公共行情与参考数据轮询器及一次性 snapshot helper。
//!
//! 本模块按独立 instrument/端点异步调度 Futures 价格、标记价、OI、资金费、24h ticker、目录和
//! 历史参考数据，把实时辅助帧送入队列并把低频数据写入 Store；目录定期刷新，非 TRADING 合约跳过逐品种请求；`fetch_rest_snapshot` 和分钟
//! 历史、溢价指数 K 线与已结算资金费率历史 helper 只做一次性请求并返回指定合约的结果，不启动订阅或写入 Store/实时队列。

use super::rest_protocol::{
    PremiumFrame, RestProtocolError, parse_funding_info, parse_open_interest, parse_premium_index,
    parse_price_ticker, parse_ticker_24h,
};
use crate::market_data::shared::instrument_rules::publish_instrument_rules;
use crate::market_data::shared::reference_protocol::{
    KlineContext, ReferenceProtocolError, fetch_minute_candles as fetch_binance_minute_candles,
    parse_exchange_info, parse_exchange_info_rows, parse_funding_rate_history, parse_klines,
};
use crate::market_data::shared::session::watched_instruments;
use adapter_polling::{
    HaltedInstruments, kline_close_points, rest::run_poll_jobs, rest_last_price,
};
use arb_domain::{
    FundingRateQuote, HistoricalRatePoint, InstrumentMetadata, KlinePoint, MarketFrame, MarketType,
    ReferenceData, Subscription, Venue,
};
use arb_ports::{AdapterState, AdapterStatus, MarketStoreWriter, RateHistoryKind};
use reqwest::Client;
use rust_decimal::Decimal;
use serde::Deserialize;
use std::{
    collections::HashSet,
    error::Error,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const REST_BASE_URL: &str = "https://fapi.binance.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const METADATA_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const AUXILIARY_POLL_INTERVAL: Duration = Duration::from_secs(30);
const REFERENCE_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// exchangeInfo refresh; also how soon a delisting/settlement is noticed while subscribed.
const METADATA_REFRESH_INTERVAL: Duration = Duration::from_mins(30);

/// Fetches one Binance USDⓈ-M instrument snapshot without touching runtime state.
pub(crate) async fn fetch_rest_snapshot(
    subscription: &Subscription,
) -> Result<(InstrumentMetadata, Decimal), Box<dyn Error + Send + Sync>> {
    validate_subscription(subscription)?;

    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    let symbol = subscription.instrument.as_str();
    let price_query = [("symbol", symbol)];
    let (price, metadata) = tokio::try_join!(
        request(
            &client,
            "/fapi/v2/ticker/price",
            &price_query,
            REQUEST_TIMEOUT,
        ),
        fetch_instrument_metadata(subscription),
    )?;
    let last_price = rest_last_price(
        &parse_price_ticker(&price.body, price.received_timestamp_ns)?,
        subscription,
    )?;
    Ok((metadata, last_price))
}

/// Fetches one Binance USDⓈ-M instrument's rules without requesting a price.
pub(crate) async fn fetch_instrument_metadata(
    subscription: &Subscription,
) -> Result<InstrumentMetadata, RestError> {
    validate_subscription(subscription)?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder()
        .timeout(METADATA_REQUEST_TIMEOUT)
        .build()?;
    let response = request(
        &client,
        "/fapi/v1/exchangeInfo",
        &[],
        METADATA_REQUEST_TIMEOUT,
    )
    .await?;
    select_metadata(
        parse_exchange_info(
            &response.body,
            MarketType::UsdmFutures,
            response.received_timestamp_ns,
            "REST /fapi/v1/exchangeInfo",
            subscription.instrument.as_str(),
        )?,
        subscription.instrument.as_str(),
    )
}

fn validate_subscription(subscription: &Subscription) -> Result<(), RestError> {
    if subscription.venue != Venue::Binance
        || subscription.market_type != MarketType::UsdmFutures
        || subscription.instrument.is_empty()
    {
        return Err(RestError::InvalidSubscription(format!(
            "expected Binance {:?} with a non-empty instrument, got {:?} {:?} {}",
            MarketType::UsdmFutures,
            subscription.venue,
            subscription.market_type,
            subscription.instrument,
        )));
    }
    Ok(())
}

fn select_metadata(
    events: Vec<ReferenceData>,
    symbol: &str,
) -> Result<InstrumentMetadata, RestError> {
    events
        .into_iter()
        .find_map(|event| match event {
            ReferenceData::Instrument(metadata)
                if metadata.venue == Venue::Binance
                    && metadata.market_type == MarketType::UsdmFutures
                    && metadata.instrument == symbol =>
            {
                Some(*metadata)
            }
            _ => None,
        })
        .ok_or_else(|| RestError::MissingMetadata(symbol.into()))
}

/// Fetches closed one-minute trade candles for Binance USDⓈ-M Futures.
pub(crate) async fn fetch_minute_candles(
    subscription: &Subscription,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, Box<dyn Error + Send + Sync>> {
    validate_subscription(subscription)?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    Ok(fetch_binance_minute_candles(
        &client,
        REST_BASE_URL,
        "/fapi/v1/klines",
        subscription,
        from_ns,
        to_ns,
    )
    .await?)
}

/// Fetches 1m premium-index closes (`premiumIndexKlines`) or settled funding (`fundingRate`).
pub(crate) async fn fetch_rate_history(
    subscription: &Subscription,
    kind: RateHistoryKind,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<HistoricalRatePoint>, Box<dyn Error + Send + Sync>> {
    validate_subscription(subscription)?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    if kind == RateHistoryKind::PremiumIndex {
        let candles = fetch_binance_minute_candles(
            &client,
            REST_BASE_URL,
            "/fapi/v1/premiumIndexKlines",
            subscription,
            from_ns,
            to_ns,
        )
        .await?;
        return Ok(kline_close_points(candles));
    }
    let start = (from_ns / 1_000_000).to_string();
    let end = (to_ns / 1_000_000).to_string();
    let response = request(
        &client,
        "/fapi/v1/fundingRate",
        &[
            ("symbol", subscription.instrument.as_str()),
            ("startTime", start.as_str()),
            ("endTime", end.as_str()),
            ("limit", "1000"),
        ],
        REQUEST_TIMEOUT,
    )
    .await?;
    let ReferenceData::HistoricalRateSeries(series) = parse_funding_rate_history(
        &response.body,
        MarketType::UsdmFutures,
        &subscription.instrument,
        response.received_timestamp_ns,
        "REST /fapi/v1/fundingRate",
    )?
    else {
        return Err("Binance funding history parser returned another series".into());
    };
    Ok(series.points)
}

/// Fetches the first nearby settled funding record and its Binance-provided mark price.
pub(crate) async fn fetch_funding_quote(
    subscription: &Subscription,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, Box<dyn Error + Send + Sync>> {
    validate_subscription(subscription)?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    let limit = "24";
    let response = request(
        &client,
        "/fapi/v1/fundingRate",
        &[
            ("symbol", subscription.instrument.as_str()),
            ("limit", limit),
        ],
        REQUEST_TIMEOUT,
    )
    .await?;
    Ok(parse_funding_quote(&response.body, target_ns)?)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FundingQuoteItem {
    funding_rate: String,
    funding_time: i64,
    mark_price: String,
}

fn parse_funding_quote(text: &str, target_ns: i64) -> Result<Option<FundingRateQuote>, RestError> {
    let Some(item) = serde_json::from_str::<Vec<FundingQuoteItem>>(text)?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    let quote = FundingRateQuote {
        rate: item
            .funding_rate
            .parse()
            .map_err(|_| ReferenceProtocolError::InvalidNumber("fundingRate", item.funding_rate))?,
        mark_price: item
            .mark_price
            .parse()
            .map_err(|_| ReferenceProtocolError::InvalidNumber("markPrice", item.mark_price))?,
        timestamp_ns: item.funding_time.checked_mul(1_000_000).ok_or(
            ReferenceProtocolError::TimestampOutOfRange(item.funding_time),
        )?,
    };
    Ok(quote.is_valid_for(target_ns).then_some(quote))
}

pub(crate) struct UsdmRestPoller {
    client: Client,
    market_tx: mpsc::Sender<MarketFrame>,
    market_store: Arc<dyn MarketStoreWriter>,
    status: mpsc::Sender<AdapterStatus>,
    halted: HaltedInstruments,
}

impl UsdmRestPoller {
    pub(crate) fn new(
        market_tx: mpsc::Sender<MarketFrame>,
        market_store: Arc<dyn MarketStoreWriter>,
        status: mpsc::Sender<AdapterStatus>,
    ) -> Result<Self, RestError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        Ok(Self {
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
        // Each symbol/endpoint has its own cadence and backoff. All futures share the existing
        // watch and are cancelled/joined here.
        let this = &self;
        tokio::join!(
            run_poll_jobs(
                watched_rx.clone(),
                |set| request_jobs(
                    set,
                    &[
                        UsdmRequest::Last,
                        UsdmRequest::Volume,
                        UsdmRequest::PremiumInterest
                    ]
                ),
                Some(AUXILIARY_POLL_INTERVAL),
                16,
                shutdown.clone(),
                |(symbol, kind)| async move { this.poll_symbol(&symbol, kind).await },
            ),
            run_poll_jobs(
                watched_rx.clone(),
                |set| request_jobs(set, &[UsdmRequest::Kline, UsdmRequest::FundingHistory]),
                Some(REFERENCE_POLL_INTERVAL),
                4,
                shutdown.clone(),
                |(symbol, kind)| async move { this.poll_reference(&symbol, kind).await },
            ),
            run_poll_jobs(
                watched_rx.clone(),
                |set| if set.is_empty() {
                    Vec::new()
                } else {
                    vec![watched_instruments(set)]
                },
                Some(AUXILIARY_POLL_INTERVAL),
                1,
                shutdown.clone(),
                |symbols| async move { this.poll_funding_info(&symbols).await == 1 },
            ),
            run_poll_jobs(
                watched_rx,
                |set| if set.is_empty() {
                    Vec::new()
                } else {
                    vec![watched_instruments(set)]
                },
                Some(METADATA_REFRESH_INTERVAL),
                1,
                shutdown,
                |symbols| async move { this.poll_metadata(&symbols).await },
            ),
        );
    }

    async fn poll_symbol(&self, symbol: &str, kind: UsdmRequest) -> bool {
        // SETTLING/delisted symbols reject ticker and OI queries; skip until trading resumes.
        if self.halted.contains(symbol) {
            return true;
        }
        if kind == UsdmRequest::PremiumInterest {
            return self.poll_premium_interest(symbol).await;
        }
        let endpoint = match kind {
            UsdmRequest::Last => "/fapi/v2/ticker/price",
            UsdmRequest::Volume => "/fapi/v1/ticker/24hr",
            _ => unreachable!("reference and dependent requests have separate handlers"),
        };
        let response = self.get(endpoint, Some(symbol)).await;
        self.handle_response(endpoint, symbol, response, |response| match kind {
            UsdmRequest::Last => parse_price_ticker(&response.body, response.received_timestamp_ns),
            UsdmRequest::Volume => parse_ticker_24h(&response.body, response.received_timestamp_ns),
            _ => unreachable!("reference and dependent requests have separate handlers"),
        })
        .await
            == 1
    }

    async fn poll_premium_interest(&self, symbol: &str) -> bool {
        // Quote OI really depends on this sample's mark price. Publish premium as soon as it is
        // available; only the derived OI calculation waits for both responses, never other jobs.
        let premium = async {
            match self.get("/fapi/v1/premiumIndex", Some(symbol)).await {
                Ok(response) => {
                    match parse_premium_index(&response.body, response.received_timestamp_ns) {
                        Ok(PremiumFrame { frames, mark_price }) => {
                            self.send_ticks(frames).await;
                            Some(mark_price)
                        }
                        Err(error) => {
                            self.report_data_anomaly(Some(symbol), error.data_error());
                            None
                        }
                    }
                }
                Err(error) => {
                    self.report_error("premiumIndex", Some(symbol), &error);
                    None
                }
            }
        };
        let (mark_price, interest) =
            tokio::join!(premium, self.get("/fapi/v1/openInterest", Some(symbol)),);
        let success = self
            .handle_response("openInterest", symbol, interest, |response| {
                parse_open_interest(&response.body, mark_price, response.received_timestamp_ns)
            })
            .await;
        mark_price.is_some() && success == 1
    }

    async fn handle_response<F>(
        &self,
        endpoint: &'static str,
        symbol: &str,
        response: Result<RestResponse, RestError>,
        parse: F,
    ) -> usize
    where
        F: FnOnce(RestResponse) -> Result<Vec<MarketFrame>, RestProtocolError>,
    {
        match response {
            Ok(response) => match parse(response) {
                Ok(ticks) => {
                    self.send_ticks(ticks).await;
                    1
                }
                Err(error) => {
                    self.report_data_anomaly(Some(symbol), error.data_error());
                    0
                }
            },
            Err(error) => {
                self.report_error(endpoint, Some(symbol), &error);
                0
            }
        }
    }

    async fn poll_funding_info(&self, watched: &HashSet<String>) -> usize {
        match self.get("/fapi/v1/fundingInfo", None).await {
            Ok(response) => {
                match parse_funding_info(&response.body, watched, response.received_timestamp_ns) {
                    Ok(ticks) => {
                        self.send_ticks(ticks).await;
                        1
                    }
                    Err(error) => {
                        self.report_data_anomaly(None, error.data_error());
                        0
                    }
                }
            }
            Err(error) => {
                self.report_error("fundingInfo", None, &error);
                0
            }
        }
    }

    async fn poll_metadata(&self, watched: &HashSet<String>) -> bool {
        match self
            .get_with_timeout("/fapi/v1/exchangeInfo", None, METADATA_REQUEST_TIMEOUT)
            .await
        {
            Ok(response) => {
                let rows = parse_exchange_info_rows(
                    &response.body,
                    MarketType::UsdmFutures,
                    response.received_timestamp_ns,
                    "REST /fapi/v1/exchangeInfo",
                    |symbol| watched.contains(symbol),
                );
                match publish_instrument_rules(
                    rows,
                    watched,
                    MarketType::UsdmFutures,
                    self.market_store.as_ref(),
                    &self.halted,
                )
                .await
                {
                    Ok(success) => return success,
                    Err(error) => self.report_error("exchangeInfo", None, &error),
                }
            }
            Err(error) => self.report_error("exchangeInfo", None, &error),
        }
        false
    }

    async fn poll_reference(&self, symbol: &str, kind: UsdmRequest) -> bool {
        if self.halted.contains(symbol) {
            return true;
        }
        let (endpoint, query) = match kind {
            UsdmRequest::Kline => (
                "/fapi/v1/klines",
                vec![("symbol", symbol), ("interval", "1m"), ("limit", "100")],
            ),
            UsdmRequest::FundingHistory => (
                "/fapi/v1/fundingRate",
                vec![("symbol", symbol), ("limit", "100")],
            ),
            _ => unreachable!("only reference requests enter this handler"),
        };
        match self.get_query(endpoint, &query).await {
            Ok(response) => {
                let parsed = match kind {
                    UsdmRequest::Kline => parse_klines(
                        &response.body,
                        KlineContext {
                            market_type: MarketType::UsdmFutures,
                            symbol,
                            interval: "1m",
                            interval_ns: 60_000_000_000,
                            received_timestamp_ns: response.received_timestamp_ns,
                            source: "REST /fapi/v1/klines",
                        },
                    ),
                    UsdmRequest::FundingHistory => parse_funding_rate_history(
                        &response.body,
                        MarketType::UsdmFutures,
                        symbol,
                        response.received_timestamp_ns,
                        "REST /fapi/v1/fundingRate",
                    ),
                    _ => unreachable!("only reference requests enter this handler"),
                };
                match parsed {
                    Ok(event) => {
                        self.send_reference([event]).await;
                        true
                    }
                    Err(error) => {
                        self.report_error(endpoint, Some(symbol), &error);
                        false
                    }
                }
            }
            Err(error) => {
                self.report_error(endpoint, Some(symbol), &error);
                false
            }
        }
    }

    async fn get(
        &self,
        path: &'static str,
        symbol: Option<&str>,
    ) -> Result<RestResponse, RestError> {
        self.get_with_timeout(path, symbol, REQUEST_TIMEOUT).await
    }

    async fn get_with_timeout(
        &self,
        path: &'static str,
        symbol: Option<&str>,
        timeout: Duration,
    ) -> Result<RestResponse, RestError> {
        match symbol {
            Some(symbol) => request(&self.client, path, &[("symbol", symbol)], timeout).await,
            None => request(&self.client, path, &[], timeout).await,
        }
    }

    async fn get_query(
        &self,
        path: &'static str,
        query: &[(&str, &str)],
    ) -> Result<RestResponse, RestError> {
        request(&self.client, path, query, REQUEST_TIMEOUT).await
    }

    async fn send_ticks(&self, ticks: impl IntoIterator<Item = MarketFrame>) {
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

    fn report_error(&self, endpoint: &str, symbol: Option<&str>, error: &dyn std::fmt::Display) {
        let source = symbol.map_or_else(
            || format!("Binance USDⓈ-M REST {endpoint}"),
            |symbol| format!("Binance USDⓈ-M REST {endpoint}({symbol})"),
        );
        let message = format!("{source}: {error}");
        tracing::warn!(venue = "binance", market_type = "usdm_futures", %message);
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            state: AdapterState::ProtocolError(message),
        });
    }

    fn report_data_anomaly(
        &self,
        symbol: Option<&str>,
        error: arb_domain::data_anomaly::DataParseError,
    ) {
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            state: AdapterState::DataAnomaly {
                symbol: symbol.map(str::to_owned),
                error,
            },
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UsdmRequest {
    Last,
    Volume,
    PremiumInterest,
    Kline,
    FundingHistory,
}

fn request_jobs(
    desired: &HashSet<Subscription>,
    kinds: &[UsdmRequest],
) -> Vec<(String, UsdmRequest)> {
    let mut symbols = watched_instruments(desired).into_iter().collect::<Vec<_>>();
    symbols.sort_unstable();
    symbols
        .into_iter()
        .flat_map(|symbol| kinds.iter().map(move |kind| (symbol.clone(), *kind)))
        .collect()
}

fn unix_timestamp_ns() -> Result<i64, RestError> {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| RestError::Clock(error.to_string()))?
        .as_nanos();
    i64::try_from(nanoseconds).map_err(|_| RestError::Clock("timestamp does not fit i64".into()))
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
) -> Result<RestResponse, RestError> {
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
pub(crate) enum RestError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Reference(#[from] ReferenceProtocolError),
    #[error("system clock error: {0}")]
    Clock(String),
    #[error("invalid Binance USDⓈ-M REST snapshot subscription: {0}")]
    InvalidSubscription(String),
    #[error("Binance USDⓈ-M REST snapshot omitted metadata for {0}")]
    MissingMetadata(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::MarketChannel;

    #[test]
    fn each_symbol_and_endpoint_gets_its_own_auxiliary_request() {
        assert!(request_jobs(&HashSet::new(), &[UsdmRequest::Last]).is_empty());
        let desired = ["BTCUSDT", "ETHUSDT"]
            .into_iter()
            .map(|symbol| Subscription {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: symbol.into(),
                channel: MarketChannel::BestBidAsk,
            })
            .collect();
        let price = request_jobs(&desired, &[UsdmRequest::Last, UsdmRequest::Volume]);
        assert_eq!(price.len(), 4);
        assert!(
            price
                .iter()
                .all(|(_, kind)| { matches!(kind, UsdmRequest::Last | UsdmRequest::Volume) })
        );
        let history = request_jobs(&desired, &[UsdmRequest::Kline, UsdmRequest::FundingHistory]);
        assert_eq!(history.len(), 4);
    }

    #[test]
    fn funding_quote_accepts_zero_rate_and_real_mark_price() {
        let target = 1_700_000_000_000_000_000;
        let quote = parse_funding_quote(
            r#"[{"symbol":"BTCUSDT","fundingRate":"0","fundingTime":1700000000000,"markPrice":"101.25"}]"#,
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
        assert!(parse_funding_quote(
            r#"[{"symbol":"BTCUSDT","fundingRate":"0.1","fundingTime":1700000000000,"markPrice":"0"}]"#,
            target,
        )
        .unwrap()
        .is_none());
        assert!(parse_funding_quote(
            r#"[{"symbol":"BTCUSDT","fundingRate":"0.1","fundingTime":1700600000000,"markPrice":"101"}]"#,
            target,
        )
        .unwrap()
        .is_none());
        assert!(parse_funding_quote("[]", target).unwrap().is_none());
    }
}
