//! Binance Spot、Cross Margin、USDⓈ-M 与 Stock 公共交易对目录发现适配器。
//!
//! 本模块读取各市场公开目录，筛选可用产品并输出统一 `PairCatalogEntry`，并按需读取选品用 24h
//! 统计；它只负责目录获取和字段映射，不负责实时行情会话、私有账户认证或订单执行。

use crate::shared::PUBLIC_CATALOG_TIMEOUT;
use arb_domain::{MarketStats, MarketType, PairCatalogEntry, PairGroup, Venue};
use arb_ports::{PairCatalogError, PairCatalogPort, PairCatalogScope};
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashSet;

const SPOT_ENDPOINT: &str =
    "https://api.binance.com/api/v3/exchangeInfo?symbolStatus=TRADING&showPermissionSets=false";
const USDM_ENDPOINT: &str = "https://fapi.binance.com/fapi/v1/exchangeInfo";
const EQUITY_ENDPOINT: &str =
    "https://www.binance.com/bapi/equity/v2/public/equity/symbol/get-exchange-info";
/// USDⓈ-M 没有批量持仓接口，只对本次请求的品种逐个查询；并发上限避免突发占用 IP 权重。
const OPEN_INTEREST_CONCURRENCY: usize = 8;
/// Spot `symbols` 参数每批最多 100 个品种。
const SPOT_TICKER_BATCH: usize = 100;
const TOKENISED_ENDPOINT: &str =
    "https://www.binance.com/bapi/asset/v2/public/asset/asset/get-tokenised-asset";
const SCOPES: &[PairCatalogScope] = &[
    PairCatalogScope {
        id: "spot_margin",
        label: "现货、全仓杠杆",
        endpoint: SPOT_ENDPOINT,
        market_types: &[MarketType::Spot, MarketType::CrossMargin],
    },
    PairCatalogScope {
        id: "usdm_futures",
        label: "U 本位合约",
        endpoint: USDM_ENDPOINT,
        market_types: &[MarketType::UsdmFutures],
    },
    PairCatalogScope {
        id: "stock",
        label: "股票",
        endpoint: concat!(
            "https://www.binance.com/bapi/equity/v2/public/equity/symbol/get-exchange-info",
            " + ",
            "https://www.binance.com/bapi/asset/v2/public/asset/asset/get-tokenised-asset"
        ),
        market_types: &[MarketType::Stock],
    },
];

pub struct BinancePairCatalogAdapter {
    client: Client,
}

impl BinancePairCatalogAdapter {
    /// # Panics
    ///
    /// 当静态 HTTP/1.1 客户端配置无法由 reqwest 构造时 panic。
    #[must_use]
    pub fn new() -> Self {
        Self {
            // 大目录范围会并发首刷；使用独立 HTTP/1.1 连接，避免代理层复用同一 HTTP/2
            // 会话时一个慢响应阻塞同 Venue 的其他范围。
            client: Client::builder()
                .http1_only()
                .build()
                .expect("Binance public catalog client configuration must be valid"),
        }
    }

    async fn get(&self, url: &str) -> Result<String, PairCatalogError> {
        self.client
            .get(url)
            .timeout(PUBLIC_CATALOG_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?
            .text()
            .await
            .map_err(|error| PairCatalogError::Transport(error.to_string()))
    }
}

impl Default for BinancePairCatalogAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PairCatalogPort for BinancePairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::Binance
    }

    fn scopes(&self) -> &'static [PairCatalogScope] {
        SCOPES
    }

    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        match scope.id {
            "spot_margin" => parse_spot_catalog(&self.get(SPOT_ENDPOINT).await?),
            "usdm_futures" => parse_usdm_catalog(&self.get(USDM_ENDPOINT).await?),
            "stock" => {
                let (equity, tokenised_assets) =
                    tokio::try_join!(self.get(EQUITY_ENDPOINT), self.get(TOKENISED_ENDPOINT),)?;
                parse_stock_catalog(&equity, &tokenised_assets)
            }
            id => Err(PairCatalogError::Protocol(format!(
                "Binance catalog scope {id} is unsupported"
            ))),
        }
    }

    async fn fetch_liquidity_stats(
        &self,
        scope: PairCatalogScope,
        instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        self.fetch_market_stats(
            scope,
            if scope.id == "usdm_futures" {
                &[]
            } else {
                instruments
            },
        )
        .await
    }

    async fn fetch_market_stats(
        &self,
        scope: PairCatalogScope,
        instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        let received = || {
            adapter_polling::unix_timestamp_ns()
                .map_err(|error| PairCatalogError::Transport(error.to_string()))
        };
        match scope.id {
            "spot_margin" => {
                // 全量 Spot 24h ticker 权重最高；只按请求品种分批查询。
                let mut output = Vec::new();
                for batch in instruments.chunks(SPOT_TICKER_BATCH) {
                    let symbols = serde_json::to_string(batch)
                        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
                    let text = self
                        .get(&format!(
                            "https://api.binance.com/api/v3/ticker/24hr?symbols={}",
                            url::form_urlencoded::byte_serialize(symbols.as_bytes())
                                .collect::<String>()
                        ))
                        .await?;
                    let frames = crate::market_data::shared::spot_rest_protocol::parse_ticker_24h(
                        &text,
                        MarketType::Spot,
                        received()?,
                    )
                    .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
                    output.extend(MarketStats::from_pair_frames(
                        Venue::Binance,
                        MarketType::Spot,
                        batch,
                        &frames,
                    ));
                }
                Ok(output)
            }
            "usdm_futures" => {
                use crate::market_data::usdm_futures::rest_protocol::{
                    parse_open_interest, parse_ticker_24h_stats,
                };
                let text = self
                    .get("https://fapi.binance.com/fapi/v1/ticker/24hr")
                    .await?;
                let mut stats = parse_ticker_24h_stats(&text, received()?)
                    .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
                let wanted = instruments.iter().collect::<HashSet<_>>();
                let targets = stats
                    .iter()
                    .filter(|item| wanted.contains(&item.instrument))
                    .map(|item| (item.instrument.clone(), item.last_price))
                    .collect::<Vec<_>>();
                let open_interest = stream::iter(targets)
                    .map(|(symbol, price)| async move {
                        let text = self
                            .get(&format!(
                                "https://fapi.binance.com/fapi/v1/openInterest?symbol={symbol}"
                            ))
                            .await
                            .ok()?;
                        let frames = parse_open_interest(&text, price, received().ok()?).ok()?;
                        Some(MarketStats::from_frames(symbol, &frames))
                    })
                    .buffer_unordered(OPEN_INTEREST_CONCURRENCY)
                    .filter_map(std::future::ready)
                    .collect::<Vec<_>>()
                    .await;
                let open_interest = open_interest
                    .into_iter()
                    .map(|item| (item.instrument.clone(), item))
                    .collect::<std::collections::HashMap<_, _>>();
                for item in &mut stats {
                    if let Some(extra) = open_interest.get(&item.instrument) {
                        item.merge(extra);
                    }
                }
                Ok(stats)
            }
            _ => Ok(Vec::new()),
        }
    }
}

fn parse_spot_catalog(text: &str) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let symbols = root["symbols"]
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Binance spot catalog omitted symbols".into()))?;
    let mut entries = Vec::new();
    for item in symbols {
        if required(item, "status")? != "TRADING" {
            continue;
        }
        let instrument = required(item, "symbol")?;
        let base = required(item, "baseAsset")?;
        let quote = required(item, "quoteAsset")?;
        entries.push(entry(MarketType::Spot, instrument, base, quote));
        if item["isMarginTradingAllowed"].as_bool() == Some(true) {
            entries.push(entry(MarketType::CrossMargin, instrument, base, quote));
        }
    }
    Ok(entries)
}

fn parse_usdm_catalog(text: &str) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let symbols = root["symbols"].as_array().ok_or_else(|| {
        PairCatalogError::Protocol("Binance derivatives catalog omitted symbols".into())
    })?;
    let mut entries = Vec::new();
    for item in symbols {
        if required(item, "status")? != "TRADING" {
            continue;
        }
        let contract_type = required(item, "contractType")?;
        // Binance 把链股/RWA 永续标记为 `TRADIFI_PERPETUAL`。目录按“永续产品族”采集，
        // 不能只接受裸 `PERPETUAL`，否则公开接口里的可交易链股会被静默漏掉。
        if !contract_type.ends_with("PERPETUAL") {
            continue;
        }
        let base = required(item, "baseAsset")?;
        let mut parsed = entry(
            MarketType::UsdmFutures,
            required(item, "symbol")?,
            base,
            required(item, "quoteAsset")?,
        );
        parsed.group = match item["underlyingType"].as_str() {
            Some("EQUITY" | "KR_EQUITY" | "HK_EQUITY" | "CN_EQUITY" | "PREMARKET") => {
                PairGroup::equity(base, rust_decimal::Decimal::ONE)
            }
            Some("COMMODITY") => PairGroup::commodity(base),
            _ => parsed.group,
        };
        entries.push(parsed);
    }
    Ok(entries)
}

fn parse_stock_catalog(
    exchange_info: &str,
    tokenised_assets: &str,
) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let exchange_info: Value = serde_json::from_str(exchange_info)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let symbols = exchange_info["data"]["syms"].as_array().ok_or_else(|| {
        PairCatalogError::Protocol("Binance Equity exchange info omitted data.syms".into())
    })?;
    let tokenised_assets: Value = serde_json::from_str(tokenised_assets)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let tokenised = tokenised_assets["data"]
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Binance tokenised assets omitted data".into()))?
        .iter()
        .filter_map(|item| item["uq"].as_str())
        .collect::<HashSet<_>>();

    let mut entries = Vec::new();
    for item in symbols {
        let symbol = required(item, "s")?;
        if !tokenised.contains(symbol) {
            continue;
        }
        let mut parsed = entry(MarketType::Stock, symbol, symbol, "USDT");
        parsed.group = PairGroup::equity(symbol, rust_decimal::Decimal::ONE);
        entries.push(parsed);
    }
    Ok(entries)
}

fn entry(market_type: MarketType, instrument: &str, base: &str, quote: &str) -> PairCatalogEntry {
    PairCatalogEntry::new(Venue::Binance, market_type, instrument, base, quote)
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Binance catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spot_margin_usdm_futures_and_stock() {
        let spot = parse_spot_catalog(
            r#"{"symbols":[{"symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","isMarginTradingAllowed":true}]}"#,
        )
        .unwrap();
        assert_eq!(spot.len(), 2);
        assert!(
            spot.iter()
                .any(|entry| entry.market_type == MarketType::CrossMargin)
        );

        let futures = parse_usdm_catalog(
            r#"{"symbols":[{"symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","contractType":"PERPETUAL"},{"symbol":"ANTHROPICUSDT","status":"TRADING","baseAsset":"ANTHROPIC","quoteAsset":"USDT","contractType":"TRADIFI_PERPETUAL","underlyingType":"PREMARKET"},{"symbol":"BTCUSDT_260925","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","contractType":"CURRENT_QUARTER"}]}"#,
        )
        .unwrap();
        assert_eq!(futures.len(), 2);
        let anthropic = futures
            .iter()
            .find(|entry| entry.instrument == "ANTHROPICUSDT")
            .expect("TRADIFI_PERPETUAL must remain searchable");
        assert_eq!(anthropic.name, "ANTHROPIC/USDT");
        assert_eq!(
            anthropic.group,
            PairGroup::equity("ANTHROPIC", rust_decimal::Decimal::ONE)
        );

        let stock = parse_stock_catalog(
            r#"{"code":"000000","data":{"syms":[{"s":"AAPL"},{"s":"NVDA"}]}}"#,
            r#"{"code":"000000","data":[{"uq":"NVDA"}]}"#,
        )
        .unwrap();
        assert_eq!(stock.len(), 1);
        assert_eq!(stock[0].instrument, "NVDA");
        assert_eq!(stock[0].market_type, MarketType::Stock);
    }
}
