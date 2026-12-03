//! 通过公开 REST 响应构建 Kraken Spot、Tokenized Spot 和 Futures 交易品种目录，并按需读取选品用 24h 统计。
//! 将交易所 JSON 归一化为 `PairCatalogEntry`，并为调用方解析 Kraken 资产别名。
//! 本模块不轮询行情、不认证账户，也不执行订单。
use crate::market_data::spot::KrakenSpotSource;
use crate::shared::assets::normalize_asset;
use adapter_polling::{PollGroup, PublicMarketSource};
use arb_domain::{
    MarketChannel, MarketStats, MarketType, PairCatalogEntry, PairGroup, Subscription, Venue,
};
use arb_ports::{PairCatalogError, PairCatalogPort, PairCatalogScope};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const SPOT_ENDPOINT: &str = "https://api.kraken.com/0/public/AssetPairs";
const FUTURES_ENDPOINT: &str = "https://futures.kraken.com/derivatives/api/v3/instruments";
const SCOPES: &[PairCatalogScope] = &[
    PairCatalogScope {
        id: "spot",
        label: "现货、代币化现货",
        endpoint: "https://api.kraken.com/0/public/AssetPairs + https://api.kraken.com/0/public/AssetPairs?aclass_base=tokenized_asset",
        market_types: &[MarketType::Spot],
    },
    PairCatalogScope {
        id: "futures",
        label: "合约",
        endpoint: FUTURES_ENDPOINT,
        market_types: &[MarketType::Futures],
    },
];

pub struct KrakenPairCatalogAdapter {
    client: Client,
    /// Spot Ticker 按交易所内部 key 返回，复用行情源的别名缓存把它映射回目录 instrument。
    spot_source: KrakenSpotSource,
}

impl KrakenPairCatalogAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: Client::new(),
            spot_source: KrakenSpotSource::default(),
        }
    }

    async fn get(&self, url: &str) -> Result<String, PairCatalogError> {
        self.client
            .get(url)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?
            .text()
            .await
            .map_err(|error| PairCatalogError::Transport(error.to_string()))
    }

    async fn get_tokenized_spot(&self) -> Result<String, PairCatalogError> {
        self.client
            .get("https://api.kraken.com/0/public/AssetPairs")
            .query(&[("aclass_base", "tokenized_asset")])
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?
            .text()
            .await
            .map_err(|error| PairCatalogError::Transport(error.to_string()))
    }
}

impl Default for KrakenPairCatalogAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PairCatalogPort for KrakenPairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::Kraken
    }

    fn scopes(&self) -> &'static [PairCatalogScope] {
        SCOPES
    }

    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        match scope.id {
            "spot" => {
                let (spot, tokenized_spot) =
                    tokio::try_join!(self.get(SPOT_ENDPOINT), self.get_tokenized_spot())?;
                parse_spot_catalogs(&spot, &tokenized_spot)
            }
            "futures" => parse_futures_catalog(&self.get(FUTURES_ENDPOINT).await?),
            id => Err(PairCatalogError::Protocol(format!(
                "Kraken catalog scope {id} is unsupported"
            ))),
        }
    }

    async fn fetch_liquidity_stats(
        &self,
        scope: PairCatalogScope,
        instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        if scope.id != "spot" {
            return self.fetch_market_stats(scope, instruments).await;
        }
        self.spot_source
            .liquidity_stats(&self.client, instruments)
            .await
            .map_err(|error| PairCatalogError::Transport(error.to_string()))
    }

    async fn fetch_market_stats(
        &self,
        scope: PairCatalogScope,
        instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        let received = adapter_polling::unix_timestamp_ns()
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
        match scope.id {
            "spot" => {
                let subscriptions = instruments
                    .iter()
                    .map(|instrument| Subscription {
                        venue: Venue::Kraken,
                        market_type: MarketType::Spot,
                        instrument: instrument.clone(),
                        channel: MarketChannel::BestBidAsk,
                    })
                    .collect();
                let frames = self
                    .spot_source
                    .poll(&self.client, &subscriptions, received, PollGroup::Price)
                    .await
                    .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
                Ok(MarketStats::from_pair_frames(
                    Venue::Kraken,
                    MarketType::Spot,
                    instruments,
                    &frames,
                ))
            }
            "futures" => crate::market_data::shared::protocol::parse_futures_stats(
                &self
                    .get("https://futures.kraken.com/derivatives/api/v3/tickers")
                    .await?,
                received,
            )
            .map_err(|error| PairCatalogError::Protocol(error.to_string())),
            _ => Ok(Vec::new()),
        }
    }
}

fn parse_spot_catalogs(
    regular: &str,
    tokenized: &str,
) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let mut by_instrument = std::collections::BTreeMap::new();
    for (text, tokenized_request) in [(regular, false), (tokenized, true)] {
        for entry in parse_spot_catalog(text, tokenized_request)? {
            by_instrument.insert(entry.instrument.clone(), entry);
        }
    }
    Ok(by_instrument.into_values().collect())
}

fn parse_spot_catalog(
    text: &str,
    tokenized_request: bool,
) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    if root["error"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(PairCatalogError::Protocol(format!(
            "Kraken catalog error: {}",
            root["error"]
        )));
    }
    let items = root["result"]
        .as_object()
        .ok_or_else(|| PairCatalogError::Protocol("Kraken spot catalog omitted result".into()))?;
    items
        .values()
        .filter(|item| matches!(item["status"].as_str(), Some("online" | "reduce_only")))
        .map(|item| {
            let instrument = required(item, "altname")?;
            let wsname = item["wsname"].as_str().ok_or_else(|| {
                PairCatalogError::Protocol(format!("Kraken spot pair {instrument} omitted wsname"))
            })?;
            let (base, quote) = wsname.split_once('/').ok_or_else(|| {
                PairCatalogError::Protocol(format!(
                    "Kraken spot pair {instrument} has invalid wsname"
                ))
            })?;
            let is_tokenized = tokenized_request
                || item["aclass_base"]
                    .as_str()
                    .is_some_and(|value| value == "tokenized_asset");
            let base = normalize_asset(base);
            let quote = normalize_asset(quote);
            let mut entry = entry(MarketType::Spot, instrument, &base, &quote);
            entry.tokenized = Some(is_tokenized);
            entry.wsname = Some(wsname.to_owned());
            if is_tokenized {
                let equity = base.strip_suffix('x').unwrap_or(&base).to_ascii_uppercase();
                entry.group = PairGroup::equity(&equity, rust_decimal::Decimal::ONE);
            }
            Ok(entry)
        })
        .collect()
}

fn parse_futures_catalog(text: &str) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let items = root["instruments"].as_array().ok_or_else(|| {
        PairCatalogError::Protocol("Kraken futures catalog omitted instruments".into())
    })?;
    items
        .iter()
        .filter(|item| item["type"] == "flexible_futures" && item["tradeable"] == true)
        .filter(|item| {
            item["symbol"]
                .as_str()
                .is_none_or(crate::shared::assets::is_supported_future)
        })
        .map(|item| {
            let base = normalize_asset(required(item, "base")?);
            let quote = normalize_asset(required(item, "quote")?);
            Ok(entry(
                MarketType::Futures,
                required(item, "symbol")?,
                &base,
                &quote,
            ))
        })
        .collect()
}

fn entry(market_type: MarketType, instrument: &str, base: &str, quote: &str) -> PairCatalogEntry {
    PairCatalogEntry::new(Venue::Kraken, market_type, instrument, base, quote)
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Kraken catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spot_and_flexible_futures() {
        let spot = parse_spot_catalogs(
            r#"{"error":[],"result":{"XXBTZUSD":{"altname":"XBTUSD","wsname":"XBT/USD","status":"online"}}}"#,
            r#"{"error":[],"result":{"AAPLUSD":{"altname":"AAPLUSD","wsname":"AAPLx/USD","status":"online","aclass_base":"tokenized_asset"}}}"#,
        ).unwrap();
        let futures = parse_futures_catalog(
            r#"{"instruments":[{"symbol":"PF_XBTUSD","type":"flexible_futures","tradeable":true,"base":"BTC","quote":"USD"},{"symbol":"FF_XBTUSD_270326","type":"flexible_futures","tradeable":true,"base":"BTC","quote":"USD"}]}"#,
        )
        .unwrap();
        let crypto = spot
            .iter()
            .find(|entry| entry.instrument == "XBTUSD")
            .unwrap();
        let tokenized = spot
            .iter()
            .find(|entry| entry.instrument == "AAPLUSD")
            .unwrap();
        assert_eq!(crypto.name, "BTC/USD");
        assert_eq!(
            tokenized.group,
            PairGroup::equity("AAPL", rust_decimal::Decimal::ONE)
        );
        assert_eq!(futures.len(), 1);
        assert_eq!(futures[0].instrument, "PF_XBTUSD");
        assert_eq!(futures[0].market_type, MarketType::Futures);
    }
}
