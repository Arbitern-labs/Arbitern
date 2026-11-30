//! Binance Cross Margin 行情功能的借币利率轮询与参考数据写入。
//!
//! 本模块按 watched symbols 分批调用公开/签名 Margin 端点，处理重试退避并输出当前利率帧及历史
//! 费率；它不拥有公共 BBO WebSocket、账户私有事件或跨市场订阅集合。

use super::interest_protocol::{
    MarginInterestProtocolError, SymbolAssets, interest_ticks, parse_daily_interest_history,
    parse_interest_rates, parse_symbol_assets,
};
use crate::market_data::shared::reference_protocol::hourly_borrow_rate_series;
use crate::market_data::shared::session::watched_instruments;
use adapter_polling::RetryBackoff;
use arb_domain::{HistoricalRateType, MarketFrame, MarketType, Subscription, Venue, market_pair};
use arb_ports::{AdapterState, AdapterStatus, MarketStoreWriter};
use hex::encode as hex_encode;
use hmac::{Hmac, Mac};
use reqwest::{Client, Url};
use sha2::Sha256;
use std::{
    collections::{HashMap, HashSet},
    env,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::{
    sync::{mpsc, watch},
    time::{self, Instant},
};
use tokio_util::sync::CancellationToken;

const PUBLIC_REST_BASE_URL: &str = "https://data-api.binance.vision";
const PRIVATE_REST_BASE_URL: &str = "https://api.binance.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const INTEREST_POLL_INTERVAL: Duration = Duration::from_secs(30);
const SCHEDULER_INTERVAL: Duration = Duration::from_secs(1);
const MAX_ASSETS_PER_REQUEST: usize = 20;
const MAX_SYMBOLS_PER_EXCHANGE_INFO_REQUEST: usize = 100;
const API_KEY_ENV: &str = "BINANCE_MARGIN_API_KEY";
const SECRET_KEY_ENV: &str = "BINANCE_MARGIN_SECRET_KEY";

type HmacSha256 = Hmac<Sha256>;

struct Credentials {
    api_key: String,
    secret_key: String,
}

impl Credentials {
    fn from_env() -> Result<Self, MarginInterestError> {
        let api_key = env::var(API_KEY_ENV).ok().filter(|value| !value.is_empty());
        let secret_key = env::var(SECRET_KEY_ENV)
            .ok()
            .filter(|value| !value.is_empty());
        match (api_key, secret_key) {
            (Some(api_key), Some(secret_key)) => Ok(Self {
                api_key,
                secret_key,
            }),
            (None, None) => Err(MarginInterestError::CredentialsMissing),
            _ => Err(MarginInterestError::CredentialsIncomplete),
        }
    }
}

pub(crate) struct MarginInterestPoller {
    client: Client,
    credentials: Option<Credentials>,
    credential_error: Option<MarginInterestError>,
    market_tx: mpsc::Sender<MarketFrame>,
    market_store: Arc<dyn MarketStoreWriter>,
    status: mpsc::Sender<AdapterStatus>,
}

impl MarginInterestPoller {
    pub(crate) fn new(
        market_tx: mpsc::Sender<MarketFrame>,
        market_store: Arc<dyn MarketStoreWriter>,
        status: mpsc::Sender<AdapterStatus>,
    ) -> Result<Self, MarginInterestError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        let (credentials, credential_error) = match Credentials::from_env() {
            Ok(credentials) => (Some(credentials), None),
            Err(error) => (None, Some(error)),
        };
        Ok(Self {
            client,
            credentials,
            credential_error,
            market_tx,
            market_store,
            status,
        })
    }

    pub(crate) async fn run(
        self,
        watched_rx: watch::Receiver<HashSet<Subscription>>,
        shutdown: CancellationToken,
    ) {
        let _ = shutdown
            .run_until_cancelled(self.run_loop(watched_rx))
            .await;
    }

    async fn run_loop(&self, mut watched_rx: watch::Receiver<HashSet<Subscription>>) {
        let mut watched = watched_instruments(&watched_rx.borrow_and_update());
        let mut symbols = HashMap::new();
        let mut credentials_reported = false;
        let mut scheduler = time::interval(SCHEDULER_INTERVAL);
        scheduler.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut next_poll = Instant::now();
        let mut backoff = RetryBackoff::new();

        loop {
            tokio::select! {
                changed = watched_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    watched = watched_instruments(&watched_rx.borrow_and_update());
                    if watched.is_empty() {
                        symbols.clear();
                        continue;
                    }
                    if self.credentials.is_none() {
                        if !credentials_reported {
                            if let Some(error) = &self.credential_error {
                                self.report_error("next-hourly-interest-rate", error);
                            }
                            credentials_reported = true;
                        }
                        continue;
                    }
                    symbols.clear();
                    backoff.reset();
                    next_poll = Instant::now();
                }
                _ = scheduler.tick(), if !watched.is_empty() && self.credentials.is_some() => {
                    if Instant::now() < next_poll {
                        continue;
                    }
                    if symbols.len() != watched.len() {
                        match self.fetch_symbol_assets(watched.clone()).await {
                            Ok(next_symbols) => symbols = next_symbols,
                            Err(error) => {
                                self.report_error("exchangeInfo", &error);
                                next_poll = Instant::now() + backoff.next_delay();
                                continue;
                            }
                        }
                    }
                    if self.poll_interest(symbols.clone()).await {
                        backoff.reset();
                        next_poll = Instant::now() + INTEREST_POLL_INTERVAL;
                    } else {
                        next_poll = Instant::now() + backoff.next_delay();
                    }
                }
            }
        }
    }

    async fn fetch_symbol_assets(
        &self,
        watched: HashSet<String>,
    ) -> Result<HashMap<String, SymbolAssets>, MarginInterestError> {
        let mut symbol_names = watched.iter().cloned().collect::<Vec<_>>();
        symbol_names.sort_unstable();
        let mut result = HashMap::new();
        let batches = symbol_names
            .chunks(MAX_SYMBOLS_PER_EXCHANGE_INFO_REQUEST)
            .map(<[String]>::to_vec)
            .collect::<Vec<_>>();
        for batch in batches {
            let symbols = serde_json::to_string(&batch)?;
            let response = self
                .client
                .get(format!("{PUBLIC_REST_BASE_URL}/api/v3/exchangeInfo"))
                .query(&[("symbols", symbols.as_str())])
                .send()
                .await?
                .error_for_status()?;
            result.extend(parse_symbol_assets(&response.text().await?)?);
        }
        for symbol in watched {
            if !result.contains_key(&symbol) {
                return Err(MarginInterestError::MissingSymbol(symbol));
            }
        }
        Ok(result)
    }

    async fn poll_interest(&self, symbols: HashMap<String, SymbolAssets>) -> bool {
        let mut success = true;
        match self.fetch_interest_rates(&symbols).await {
            Ok((rates, received_timestamp_ns)) => {
                match interest_ticks(&symbols, &rates, received_timestamp_ns) {
                    Ok(ticks) => self.send_ticks(ticks).await,
                    Err(error) => {
                        self.report_error("next-hourly-interest-rate", &error);
                        success = false;
                    }
                }
            }
            Err(error) => {
                self.report_error("next-hourly-interest-rate", &error);
                success = false;
            }
        }
        if let Err(error) = self.poll_interest_history(&symbols).await {
            self.report_error("interestRateHistory", &error);
            success = false;
        }
        success
    }

    async fn poll_interest_history(
        &self,
        symbols: &HashMap<String, SymbolAssets>,
    ) -> Result<(), MarginInterestError> {
        let credentials = self
            .credentials
            .as_ref()
            .ok_or(MarginInterestError::CredentialsMissing)?;
        let mut assets = symbols
            .values()
            .flat_map(|assets| [&assets.base, &assets.quote])
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        assets.sort_unstable();
        let mut history = HashMap::new();
        let mut received_timestamp_ns = 0;
        for asset in assets {
            let (body, received) = self.signed_history_request(credentials, &asset).await?;
            history.insert(asset, parse_daily_interest_history(&body)?);
            received_timestamp_ns = received_timestamp_ns.max(received);
        }
        for (symbol, assets) in symbols {
            let pair = market_pair(Venue::Binance, MarketType::CrossMargin, symbol);
            let base = history
                .get(&assets.base)
                .cloned()
                .ok_or_else(|| MarginInterestError::MissingHistory(assets.base.clone()))?;
            let quote = history
                .get(&assets.quote)
                .cloned()
                .ok_or_else(|| MarginInterestError::MissingHistory(assets.quote.clone()))?;
            for event in [
                hourly_borrow_rate_series(
                    pair.clone(),
                    HistoricalRateType::BaseBorrow,
                    base,
                    received_timestamp_ns,
                    "REST /sapi/v1/margin/interestRateHistory dailyInterestRate ÷ 24",
                ),
                hourly_borrow_rate_series(
                    pair.clone(),
                    HistoricalRateType::QuoteBorrow,
                    quote,
                    received_timestamp_ns,
                    "REST /sapi/v1/margin/interestRateHistory dailyInterestRate ÷ 24",
                ),
            ] {
                self.market_store.write(event).await;
            }
        }
        Ok(())
    }

    async fn fetch_interest_rates(
        &self,
        symbols: &HashMap<String, SymbolAssets>,
    ) -> Result<(HashMap<String, rust_decimal::Decimal>, i64), MarginInterestError> {
        let credentials = self
            .credentials
            .as_ref()
            .ok_or(MarginInterestError::CredentialsMissing)?;
        let mut assets = symbols
            .values()
            .flat_map(|assets| [&assets.base, &assets.quote])
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        assets.sort_unstable();
        let mut rates = HashMap::new();
        let mut received_timestamp_ns = 0;
        let batches = assets
            .chunks(MAX_ASSETS_PER_REQUEST)
            .map(<[String]>::to_vec)
            .collect::<Vec<_>>();
        for batch in batches {
            let (body, received) = self.signed_interest_request(credentials, batch).await?;
            rates.extend(parse_interest_rates(&body)?);
            received_timestamp_ns = received_timestamp_ns.max(received);
        }
        Ok((rates, received_timestamp_ns))
    }

    async fn signed_interest_request(
        &self,
        credentials: &Credentials,
        assets: Vec<String>,
    ) -> Result<(String, i64), MarginInterestError> {
        let mut url = Url::parse(&format!(
            "{PRIVATE_REST_BASE_URL}/sapi/v1/margin/next-hourly-interest-rate"
        ))
        .map_err(|error| MarginInterestError::Url(error.to_string()))?;
        let timestamp = unix_timestamp_ms()?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("assets", &assets.join(","));
            query.append_pair("isIsolated", "FALSE");
            query.append_pair("timestamp", &timestamp.to_string());
        }
        let payload = url.query().ok_or(MarginInterestError::MissingQuery)?;
        let signature = sign_payload(payload.as_bytes(), credentials.secret_key.as_bytes())?;
        url.query_pairs_mut().append_pair("signature", &signature);

        let response = self
            .client
            .get(url)
            .header("X-MBX-APIKEY", &credentials.api_key)
            .send()
            .await?
            .error_for_status()?;
        let body = response.text().await?;
        Ok((body, unix_timestamp_ns()?))
    }

    async fn signed_history_request(
        &self,
        credentials: &Credentials,
        asset: &str,
    ) -> Result<(String, i64), MarginInterestError> {
        let mut url = Url::parse(&format!(
            "{PRIVATE_REST_BASE_URL}/sapi/v1/margin/interestRateHistory"
        ))
        .map_err(|error| MarginInterestError::Url(error.to_string()))?;
        let timestamp = unix_timestamp_ms()?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("asset", asset);
            query.append_pair("timestamp", &timestamp.to_string());
        }
        let payload = url.query().ok_or(MarginInterestError::MissingQuery)?;
        let signature = sign_payload(payload.as_bytes(), credentials.secret_key.as_bytes())?;
        url.query_pairs_mut().append_pair("signature", &signature);
        let response = self
            .client
            .get(url)
            .header("X-MBX-APIKEY", &credentials.api_key)
            .send()
            .await?
            .error_for_status()?;
        Ok((response.text().await?, unix_timestamp_ns()?))
    }

    async fn send_ticks(&self, ticks: Vec<MarketFrame>) {
        for tick in ticks {
            if self.market_tx.send(tick).await.is_err() {
                break;
            }
        }
    }

    fn report_error(&self, endpoint: &str, error: &dyn std::fmt::Display) {
        let message = format!("Binance Cross Margin REST {endpoint}: {error}");
        tracing::warn!(venue = "binance", market_type = "cross_margin", %message);
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Binance,
            market_type: MarketType::CrossMargin,
            state: AdapterState::ProtocolError(message),
        });
    }
}

fn unix_timestamp_ms() -> Result<i64, MarginInterestError> {
    let milliseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| MarginInterestError::Clock(error.to_string()))?
        .as_millis();
    i64::try_from(milliseconds)
        .map_err(|_| MarginInterestError::Clock("timestamp does not fit i64".into()))
}

fn sign_payload(payload: &[u8], secret: &[u8]) -> Result<String, MarginInterestError> {
    let mut mac =
        HmacSha256::new_from_slice(secret).map_err(|_| MarginInterestError::InvalidSecretKey)?;
    mac.update(payload);
    Ok(hex_encode(mac.finalize().into_bytes()))
}

fn unix_timestamp_ns() -> Result<i64, MarginInterestError> {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| MarginInterestError::Clock(error.to_string()))?
        .as_nanos();
    i64::try_from(nanoseconds)
        .map_err(|_| MarginInterestError::Clock("timestamp does not fit i64".into()))
}

#[derive(Debug, Error)]
pub(crate) enum MarginInterestError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("URL parse error: {0}")]
    Url(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Protocol(#[from] MarginInterestProtocolError),
    #[error("system clock error: {0}")]
    Clock(String),
    #[error("{API_KEY_ENV} and {SECRET_KEY_ENV} are required for Cross Margin interest rates")]
    CredentialsMissing,
    #[error("{API_KEY_ENV} and {SECRET_KEY_ENV} must either both be set or both be absent")]
    CredentialsIncomplete,
    #[error("exchangeInfo omitted watched symbol {0}")]
    MissingSymbol(String),
    #[error("interest history omitted asset {0}")]
    MissingHistory(String),
    #[error("signed request has no query string")]
    MissingQuery,
    #[error("invalid HMAC secret key")]
    InvalidSecretKey,
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::ReferenceData;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn run_cancels_while_fetching_symbol_assets() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy =
            reqwest::Proxy::all(format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let client = Client::builder()
            .proxy(proxy)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap();
        let (market_tx, _market_rx) = mpsc::channel(1);
        let store = Arc::new(TestStore);
        let (status_tx, _status_rx) = mpsc::channel(4);
        let poller = MarginInterestPoller {
            client,
            credentials: Some(Credentials {
                api_key: "test-key".into(),
                secret_key: "test-secret".into(),
            }),
            credential_error: None,
            market_tx,
            market_store: store,
            status: status_tx,
        };
        let (watched_tx, watched_rx) = watch::channel(HashSet::new());
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(poller.run(watched_rx, task_shutdown));

        watched_tx
            .send(HashSet::from([Subscription {
                venue: Venue::Binance,
                market_type: MarketType::CrossMargin,
                instrument: "BTCUSDT".into(),
                channel: arb_domain::MarketChannel::BestBidAsk,
            }]))
            .unwrap();
        let (mut proxy_stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut connect = [0; 8];
        tokio::time::timeout(
            Duration::from_secs(1),
            proxy_stream.read_exact(&mut connect),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&connect, b"CONNECT ");
        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }

    struct TestStore;

    #[async_trait::async_trait]
    impl MarketStoreWriter for TestStore {
        async fn write(&self, _event: ReferenceData) {}
    }

    #[test]
    fn signs_with_hmac_sha256() {
        let secret = [0x0b; 20];
        assert_eq!(
            sign_payload(b"Hi There", &secret).unwrap(),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }
}
