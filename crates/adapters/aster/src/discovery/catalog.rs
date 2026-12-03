//! Aster Futures/Spot 公共交易对目录适配器。
//!
//! 本模块请求两类市场的 `exchangeInfo`，筛选可交易产品并输出 `PairCatalogEntry`；过滤器数值
//! 解析供行情和下单模块复用。另按需读取选品用 24h 成交与持仓统计（Binance 兼容 ticker 字段）；
//! 不负责实时订阅、行情轮询或账户凭据认证。

use arb_domain::{MarketStats, MarketType, PairCatalogEntry, PairGroup, Venue};
use arb_ports::{PairCatalogError, PairCatalogPort, PairCatalogScope};
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::{str::FromStr, time::Duration};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const FUTURES_ENDPOINT: &str = "https://fapi.asterdex.com/fapi/v3/exchangeInfo";
const SPOT_ENDPOINT: &str = "https://sapi.asterdex.com/api/v3/exchangeInfo";
/// Futures 没有批量持仓接口，只对请求品种逐个查询并限制并发。
const OPEN_INTEREST_CONCURRENCY: usize = 8;
const SCOPES: &[PairCatalogScope] = &[
    PairCatalogScope {
        id: "futures",
        label: "永续合约",
        endpoint: FUTURES_ENDPOINT,
        market_types: &[MarketType::Futures],
    },
    PairCatalogScope {
        id: "spot",
        label: "现货",
        endpoint: SPOT_ENDPOINT,
        market_types: &[MarketType::Spot],
    },
];

/// `arbitern` Aster Futures/Spot 公开交易对目录。
pub struct AsterPairCatalogAdapter {
    client: Client,
}

impl AsterPairCatalogAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: Client::new(),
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
}

impl Default for AsterPairCatalogAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PairCatalogPort for AsterPairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::Aster
    }

    fn scopes(&self) -> &'static [PairCatalogScope] {
        SCOPES
    }

    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        match scope.id {
            "futures" => parse_catalog(&self.get(FUTURES_ENDPOINT).await?, MarketType::Futures),
            "spot" => parse_catalog(&self.get(SPOT_ENDPOINT).await?, MarketType::Spot),
            id => Err(PairCatalogError::Protocol(format!(
                "Aster catalog scope {id} is unsupported"
            ))),
        }
    }

    async fn fetch_liquidity_stats(
        &self,
        scope: PairCatalogScope,
        _instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        self.fetch_market_stats(scope, &[]).await
    }

    async fn fetch_market_stats(
        &self,
        scope: PairCatalogScope,
        instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        let (url, futures) = match scope.id {
            "futures" => ("https://fapi.asterdex.com/fapi/v3/ticker/24hr", true),
            "spot" => ("https://sapi.asterdex.com/api/v3/ticker/24hr", false),
            _ => return Ok(Vec::new()),
        };
        let mut stats = parse_ticker_24h_stats(&self.get(url).await?)?;
        if futures {
            let wanted = instruments.iter().collect::<HashSet<_>>();
            let targets = stats
                .iter()
                .filter(|item| wanted.contains(&item.instrument))
                .map(|item| item.instrument.clone())
                .collect::<Vec<_>>();
            let open_interest = stream::iter(targets)
                .map(|symbol| async move {
                    let text = self
                        .get(&format!(
                            "https://fapi.asterdex.com/fapi/v3/openInterest?symbol={symbol}"
                        ))
                        .await
                        .ok()?;
                    let root: Value = serde_json::from_str(&text).ok()?;
                    let value = Decimal::from_str(root["openInterest"].as_str()?).ok()?;
                    Some((symbol, value))
                })
                .buffer_unordered(OPEN_INTEREST_CONCURRENCY)
                .filter_map(std::future::ready)
                .collect::<HashMap<_, _>>()
                .await;
            for item in &mut stats {
                if let Some(value) = open_interest.get(&item.instrument) {
                    item.open_interest = Some(*value);
                    item.fill_derived();
                }
            }
        }
        Ok(stats)
    }
}

/// Binance 兼容 24h ticker 数组：`volume` 为标的数量、`quoteVolume` 为计价金额；坏行跳过。
fn parse_ticker_24h_stats(text: &str) -> Result<Vec<MarketStats>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let field = |item: &Value, name: &str| {
        item[name]
            .as_str()
            .and_then(|value| Decimal::from_str(value).ok())
    };
    Ok(root
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let mut stats = MarketStats {
                instrument: item["symbol"].as_str()?.to_owned(),
                last_price: field(item, "lastPrice"),
                base_volume_24h: field(item, "volume"),
                quote_volume_24h: field(item, "quoteVolume"),
                ..MarketStats::default()
            };
            stats.fill_derived();
            Some(stats)
        })
        .collect())
}

pub(crate) fn parse_catalog(
    text: &str,
    market_type: MarketType,
) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let symbols = root["symbols"]
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Aster catalog omitted symbols".into()))?;
    let mut entries = Vec::new();
    for item in symbols {
        if item["status"].as_str() != Some("TRADING") {
            continue;
        }
        if market_type == MarketType::Futures && item["contractType"].as_str() != Some("PERPETUAL")
        {
            continue;
        }
        let instrument = required(item, "symbol")?;
        if market_type == MarketType::Spot && instrument.starts_with("TEST") {
            continue;
        }
        // PairCatalog 是可搜索产品身份目录，不是下单规则门禁。Spot 即使暂缺某个
        // price/lot/notional filter 也必须保留；具体下单元数据由 MarketStore 单独校验。
        if market_type == MarketType::Futures {
            has_required_filters(item, market_type)?;
        }
        let base = required(item, "baseAsset")?;
        let quote = required(item, "quoteAsset")?;
        let mut entry = PairCatalogEntry::new(Venue::Aster, market_type, instrument, base, quote);
        if market_type == MarketType::Futures {
            let subtypes = item["underlyingSubType"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            entry.group = if subtypes
                .iter()
                .any(|value| matches!(*value, "STOCK" | "ETF"))
            {
                PairGroup::equity(base, Decimal::ONE)
            } else if subtypes.contains(&"Commodities") {
                PairGroup::commodity(base)
            } else {
                PairGroup::coin(base)
            };
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn has_required_filters(item: &Value, market_type: MarketType) -> Result<bool, PairCatalogError> {
    let filters = item["filters"].as_array().ok_or_else(|| {
        PairCatalogError::Protocol(format!("Aster {} omitted filters", item["symbol"]))
    })?;
    let has_price = filter_decimal(filters, "PRICE_FILTER", "tickSize").is_some();
    let has_quantity = filter_decimal(filters, "LOT_SIZE", "stepSize").is_some();
    let has_notional = filters.iter().any(|filter| {
        matches!(
            filter["filterType"].as_str(),
            Some("MIN_NOTIONAL" | "NOTIONAL")
        ) && (decimal_value(&filter["notional"]).is_some()
            || decimal_value(&filter["minNotional"]).is_some())
    });
    if market_type == MarketType::Futures && !(has_price && has_quantity && has_notional) {
        return Err(PairCatalogError::Protocol(format!(
            "Aster futures {} omitted required order filters",
            item["symbol"]
        )));
    }
    Ok(has_price && has_quantity && has_notional)
}

pub(crate) fn filter_decimal(filters: &[Value], kind: &str, field: &str) -> Option<Decimal> {
    filters
        .iter()
        .find(|item| item["filterType"].as_str() == Some(kind))
        .and_then(|item| decimal_value(&item[field]))
}

pub(crate) fn notional_filter(filters: &[Value]) -> Option<Decimal> {
    filters
        .iter()
        .filter(|item| {
            matches!(
                item["filterType"].as_str(),
                Some("MIN_NOTIONAL" | "NOTIONAL")
            )
        })
        .filter_map(|item| {
            decimal_value(&item["notional"]).or_else(|| decimal_value(&item["minNotional"]))
        })
        .max()
}

fn decimal_value(value: &Value) -> Option<Decimal> {
    value
        .as_str()
        .and_then(|value| Decimal::from_str(value).ok())
        .or_else(|| value.as_f64().and_then(Decimal::from_f64_retain))
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Aster catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arbitern_futures_and_spot_catalog_rules() {
        let futures = parse_catalog(
            r#"{"symbols":[{"symbol":"BTCUSDT","contractType":"PERPETUAL","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","underlyingSubType":[],"filters":[{"filterType":"PRICE_FILTER","tickSize":"0.1"},{"filterType":"LOT_SIZE","stepSize":"0.001"},{"filterType":"MIN_NOTIONAL","notional":"5"}]}]}"#,
            MarketType::Futures,
        )
        .unwrap();
        assert_eq!(futures.len(), 1);
        assert_eq!(futures[0].venue, Venue::Aster);

        let spot = parse_catalog(
            r#"{"symbols":[{"symbol":"TESTUSDT","status":"TRADING","baseAsset":"TEST","quoteAsset":"USDT","filters":[{"filterType":"PRICE_FILTER","tickSize":"0.1"},{"filterType":"LOT_SIZE","stepSize":"1"},{"filterType":"NOTIONAL","minNotional":"5"}]},{"symbol":"ETHUSDT","status":"TRADING","baseAsset":"ETH","quoteAsset":"USDT","filters":[{"filterType":"PRICE_FILTER","tickSize":"0.01"},{"filterType":"LOT_SIZE","stepSize":"0.001"},{"filterType":"NOTIONAL","minNotional":"5"}]},{"symbol":"NEWUSDT","status":"TRADING","baseAsset":"NEW","quoteAsset":"USDT"}]}"#,
            MarketType::Spot,
        )
        .unwrap();
        assert_eq!(spot.len(), 2);
        assert_eq!(spot[0].instrument, "ETHUSDT");
        assert_eq!(spot[1].instrument, "NEWUSDT");
    }

    #[test]
    fn parses_binance_compatible_ticker_stats() {
        let stats = parse_ticker_24h_stats(
            r#"[{"symbol":"ASTERUSDT","lastPrice":"2","volume":"10","quoteVolume":"20"},{"lastPrice":"1"}]"#,
        )
        .unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].quote_volume_24h, Some(Decimal::from(20)));
    }
}
