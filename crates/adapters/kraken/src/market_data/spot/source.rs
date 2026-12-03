//! 通过 `PublicMarketSource` 提供 Kraken Spot 的公开行情和交易品种元数据。
//! 按需刷新 Kraken 别名并启动同订阅的 WS BBO 与 REST 轮询；一次性 OHLC 查询只返回交易所仍保留的闭合分钟。
//! 本模块不认证私有 API、不拥有共享轮询运行时，也不提交订单。
use crate::{
    market_data::shared::{
        bbo_protocol::KrakenBboProtocol, metadata::parse_spot_metadata, protocol::parse_spot_all,
    },
    shared::assets::normalize_asset,
};
use adapter_polling::public_ws::run_bbo_stream;
use adapter_polling::{PollGroup, PollingAdapter, PublicMarketSource, SourceError};
use arb_domain::{InstrumentMetadata, MarketFrame, MarketType, Subscription, TickType, Venue};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, mpsc, watch};
use tokio_util::sync::CancellationToken;

const ASSET_PAIRS_URL: &str = "https://api.kraken.com/0/public/AssetPairs";
const TICKER_URL: &str = "https://api.kraken.com/0/public/Ticker";
const PAIR_REFRESH_INTERVAL: Duration = Duration::from_secs(300);

pub type KrakenSpotMarketDataAdapter = PollingAdapter<KrakenSpotSource>;
#[must_use]
pub fn new(s: mpsc::Sender<AdapterStatus>) -> KrakenSpotMarketDataAdapter {
    PollingAdapter::new(KrakenSpotSource::default(), s)
}

#[derive(Debug, Clone, Default)]
struct KrakenSpotAliases {
    refreshed_at: Option<Instant>,
    response_key_to_instrument: HashMap<String, String>,
    tokenized_by_instrument: HashMap<String, bool>,
    ws_symbol_by_instrument: HashMap<String, String>,
}

#[derive(Default)]
pub struct KrakenSpotSource {
    aliases: Mutex<KrakenSpotAliases>,
    alias_refresh: Mutex<()>,
}

impl KrakenSpotSource {
    pub(crate) async fn ws_symbols(
        &self,
        client: &Client,
    ) -> Result<HashMap<String, String>, SourceError> {
        Ok(self.aliases(client, false).await?.ws_symbol_by_instrument)
    }

    async fn aliases(
        &self,
        client: &Client,
        force_refresh: bool,
    ) -> Result<KrakenSpotAliases, SourceError> {
        {
            let cache = self.aliases.lock().await;
            if !force_refresh
                && cache
                    .refreshed_at
                    .is_some_and(|refreshed| refreshed.elapsed() < PAIR_REFRESH_INTERVAL)
            {
                return Ok(cache.clone());
            }
        }

        let _refresh_guard = if force_refresh {
            self.alias_refresh.lock().await
        } else if let Ok(guard) = self.alias_refresh.try_lock() {
            guard
        } else {
            let cache = self.aliases.lock().await;
            if cache.refreshed_at.is_some() {
                return Ok(cache.clone());
            }
            drop(cache);
            self.alias_refresh.lock().await
        };

        if !force_refresh {
            let cache = self.aliases.lock().await;
            if cache
                .refreshed_at
                .is_some_and(|refreshed| refreshed.elapsed() < PAIR_REFRESH_INTERVAL)
            {
                return Ok(cache.clone());
            }
        }

        let regular_request = async {
            Ok::<String, SourceError>(
                client
                    .get(ASSET_PAIRS_URL)
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?,
            )
        };
        let tokenized_request = async {
            Ok::<String, SourceError>(
                client
                    .get(ASSET_PAIRS_URL)
                    .query(&[("aclass_base", "tokenized_asset")])
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?,
            )
        };
        let (regular, tokenized) = tokio::try_join!(regular_request, tokenized_request)?;
        let mut aliases = parse_aliases(&regular, false)?;
        merge_aliases(&mut aliases, &tokenized, true)?;
        aliases.refreshed_at = Some(Instant::now());
        let mut cache = self.aliases.lock().await;
        *cache = aliases.clone();
        Ok(aliases)
    }

    // The full public catalog would exceed the URL limit if passed as a pair query.
    pub(crate) async fn liquidity_stats(
        &self,
        client: &Client,
        instruments: &[String],
    ) -> Result<Vec<arb_domain::MarketStats>, SourceError> {
        let aliases = self.aliases(client, false).await?;
        let regular = Self::tickers(client, None, false).await?;
        let tokenized = Self::tickers(client, None, true).await?;
        let received = adapter_polling::unix_timestamp_ns()?;
        let mut frames = Vec::new();
        for text in [&regular, &tokenized] {
            frames.extend(
                parse_spot_all(text, &aliases.response_key_to_instrument, received)
                    .map_err(|error| error.into_poll_error(None))?,
            );
        }
        Ok(arb_domain::MarketStats::from_pair_frames(
            Venue::Kraken,
            MarketType::Spot,
            instruments,
            &frames,
        ))
    }

    async fn tickers(
        client: &Client,
        pairs: Option<&[String]>,
        tokenized: bool,
    ) -> Result<String, SourceError> {
        let mut request = client.get(TICKER_URL);
        if let Some(pairs) = pairs {
            request = request.query(&[("pair", pairs.join(","))]);
        }
        if tokenized {
            request = request.query(&[("asset_class", "tokenized_asset")]);
        }
        Ok(request.send().await?.error_for_status()?.text().await?)
    }
}

#[async_trait]
impl PublicMarketSource for KrakenSpotSource {
    fn venue(&self) -> Venue {
        Venue::Kraken
    }
    fn market_type(&self) -> MarketType {
        MarketType::Spot
    }
    fn source_name(&self) -> &'static str {
        "Kraken Spot WS ticker BBO + GET /0/public/Ticker"
    }
    fn has_realtime_stream(&self) -> bool {
        true
    }
    async fn stream(
        &self,
        desired_rx: watch::Receiver<HashSet<Subscription>>,
        market_tx: mpsc::Sender<MarketFrame>,
        lifecycle: adapter_polling::LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        run_bbo_stream(
            KrakenBboProtocol::new(Some(self))?,
            desired_rx,
            market_tx,
            lifecycle,
            shutdown,
        )
        .await
    }

    fn has_auxiliary_fields(&self) -> bool {
        false
    }
    async fn fetch_minute_candles(
        &self,
        client: &Client,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::KlinePoint>, SourceError> {
        let aliases = self.aliases(client, false).await?;
        let response_key = aliases
            .response_key_to_instrument
            .iter()
            .find_map(|(key, value)| (value == &subscription.instrument).then_some(key))
            .ok_or("Kraken OHLC pair alias unavailable")?;
        let mut request = client.get("https://api.kraken.com/0/public/OHLC").query(&[
            ("pair", subscription.instrument.clone()),
            ("interval", "1".into()),
            ("since", (from_ns / 1_000_000_000).to_string()),
        ]);
        if aliases
            .tokenized_by_instrument
            .get(&subscription.instrument)
            == Some(&true)
        {
            request = request.query(&[("asset_class", "tokenized_asset")]);
        }
        let root: Value = request.send().await?.error_for_status()?.json().await?;
        crate::market_data::shared::minute_candles::parse_spot(
            &root,
            response_key,
            from_ns,
            to_ns,
            adapter_polling::unix_timestamp_ns()?,
        )
    }

    fn include_watched_tick(&self, group: PollGroup, _kind: TickType) -> bool {
        group == PollGroup::Price
    }
    async fn poll(
        &self,
        client: &Client,
        subscriptions: &HashSet<Subscription>,
        _received: i64,
        group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError> {
        if group != PollGroup::Price {
            return Ok(Vec::new());
        }
        let aliases = self.aliases(client, false).await?;
        let symbol = subscriptions
            .iter()
            .next()
            .map(|item| item.instrument.clone());
        let mut instruments = subscriptions
            .iter()
            .map(|item| item.instrument.as_str())
            .collect::<Vec<_>>();
        instruments.sort_unstable();
        instruments.dedup();
        let mut regular = Vec::new();
        let mut tokenized = Vec::new();
        for instrument in instruments {
            match aliases.tokenized_by_instrument.get(instrument) {
                Some(true) => tokenized.push(instrument.to_owned()),
                Some(false) => regular.push(instrument.to_owned()),
                None => {}
            }
        }
        let mut output = Vec::new();
        if !regular.is_empty() {
            let text = Self::tickers(client, Some(&regular), false).await?;
            let received = adapter_polling::unix_timestamp_ns()?;
            output.extend(
                parse_spot_all(&text, &aliases.response_key_to_instrument, received)
                    .map_err(|error| error.into_poll_error(symbol.clone()))?,
            );
        }
        if !tokenized.is_empty() {
            let text = Self::tickers(client, Some(&tokenized), true).await?;
            let received = adapter_polling::unix_timestamp_ns()?;
            output.extend(
                parse_spot_all(&text, &aliases.response_key_to_instrument, received)
                    .map_err(|error| error.into_poll_error(symbol.clone()))?,
            );
        }
        Ok(output)
    }
    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<InstrumentMetadata, SourceError> {
        let aliases = self.aliases(client, false).await?;
        let mut request = client
            .get(ASSET_PAIRS_URL)
            .query(&[("pair", subscription.instrument.as_str())]);
        if aliases
            .tokenized_by_instrument
            .get(&subscription.instrument)
            .copied()
            .unwrap_or(false)
        {
            request = request.query(&[("aclass_base", "tokenized_asset")]);
        }
        let text = request.send().await?.error_for_status()?.text().await?;
        parse_spot_metadata(&text, &subscription.instrument, received)
            .map_err(super::super::shared::metadata::KrakenMetadataError::into_poll_error)
    }
}

fn parse_aliases(text: &str, tokenized: bool) -> Result<KrakenSpotAliases, SourceError> {
    let mut aliases = KrakenSpotAliases::default();
    merge_aliases(&mut aliases, text, tokenized)?;
    Ok(aliases)
}

fn merge_aliases(
    aliases: &mut KrakenSpotAliases,
    text: &str,
    tokenized: bool,
) -> Result<(), SourceError> {
    let root: Value = serde_json::from_str(text)?;
    if root["error"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(format!("Kraken AssetPairs error: {}", root["error"]).into());
    }
    let result = root["result"]
        .as_object()
        .ok_or("Kraken AssetPairs omitted result")?;
    let mut preferred_by_altname = HashMap::<String, (String, bool)>::new();
    for (response_key, item) in result {
        let Some(altname) = item["altname"].as_str() else {
            continue;
        };
        if let Some(wsname) = item["wsname"].as_str() {
            // AssetPairs supplies the separator and xStocks spelling; only Kraken's two legacy
            // currency codes differ in WS v2. Keep the stored/native instrument unchanged.
            let (base, quote) = wsname.split_once('/').ok_or("invalid Kraken wsname")?;
            aliases.ws_symbol_by_instrument.insert(
                altname.to_owned(),
                format!("{}/{}", normalize_asset(base), normalize_asset(quote)),
            );
        }
        let item_tokenized = item["aclass_base"]
            .as_str()
            .is_some_and(|value| value == "tokenized_asset")
            || tokenized;
        let replace = response_key == altname || !preferred_by_altname.contains_key(altname);
        if replace {
            preferred_by_altname.insert(
                altname.to_owned(),
                (response_key.to_owned(), item_tokenized),
            );
        }
    }
    for (altname, (response_key, item_tokenized)) in preferred_by_altname {
        aliases
            .response_key_to_instrument
            .insert(response_key, altname.clone());
        aliases
            .tokenized_by_instrument
            .insert(altname, item_tokenized);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_aliases_preserve_native_identity_and_normalize_both_currency_sides() {
        let aliases = parse_aliases(
            r#"{"result":{
            "XXBTZUSD":{"altname":"XBTUSD","wsname":"XBT/USD"},
            "XDGXBT":{"altname":"XDGXBT","wsname":"XDG/XBT"},
            "AAPLUSD":{"altname":"AAPLUSD","wsname":"AAPLx/USD","aclass_base":"tokenized_asset"}
        },"error":[]}"#,
            false,
        )
        .unwrap();
        assert_eq!(aliases.ws_symbol_by_instrument["XBTUSD"], "BTC/USD");
        assert_eq!(aliases.ws_symbol_by_instrument["XDGXBT"], "DOGE/BTC");
        assert_eq!(aliases.ws_symbol_by_instrument["AAPLUSD"], "AAPLx/USD");
    }

    #[test]
    fn arbitern_aliases_prefer_altname_response_key_and_mark_tokenized_pairs() {
        let regular = r#"{"error":[],"result":{"XXBTZUSD":{"altname":"XBTUSD"},"XBTUSD":{"altname":"XBTUSD"}}}"#;
        let tokenized = r#"{"error":[],"result":{"AAPLUSD":{"altname":"AAPLUSD","aclass_base":"tokenized_asset"}}}"#;
        let mut aliases = parse_aliases(regular, false).unwrap();
        merge_aliases(&mut aliases, tokenized, true).unwrap();
        assert_eq!(
            aliases.response_key_to_instrument.get("XBTUSD"),
            Some(&"XBTUSD".to_owned())
        );
        assert_eq!(aliases.tokenized_by_instrument.get("AAPLUSD"), Some(&true));
    }

    #[tokio::test]
    async fn stale_cached_aliases_bypass_an_in_progress_refresh() {
        // Initialize TLS through the production constructor without starting its runtime.
        let (status_tx, _status_rx) = mpsc::channel(1);
        let _adapter = new(status_tx);
        let source = KrakenSpotSource::default();
        {
            let mut cache = source.aliases.lock().await;
            cache.refreshed_at = Some(
                Instant::now()
                    .checked_sub(PAIR_REFRESH_INTERVAL + Duration::from_secs(1))
                    .expect("test instant should be representable"),
            );
            cache
                .response_key_to_instrument
                .insert("XXBTZUSD".to_owned(), "XBTUSD".to_owned());
        }
        let _refresh_guard = source.alias_refresh.lock().await;

        let aliases = tokio::time::timeout(
            Duration::from_millis(100),
            source.aliases(&Client::new(), false),
        )
        .await
        .expect("cached aliases should not wait for refresh")
        .expect("cached aliases should be returned");
        assert_eq!(
            aliases.response_key_to_instrument.get("XXBTZUSD"),
            Some(&"XBTUSD".to_owned())
        );
    }
}
