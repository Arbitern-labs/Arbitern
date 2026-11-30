//! 从 Gate 的 Spot、Futures、Stock 和 `CrossEx` REST 目录构造统一 `PairCatalogEntry`，并按需批量读取 Spot/Futures 选品用 24h 统计。
//! Adapter 接收 HTTP 响应文本并输出经状态、报价币种和 `CrossEx` 路由规则校验的目录快照。
//! 本模块不维护实时行情、账户状态或订单生命周期。
//!

use arb_domain::{MarketStats, MarketType, PairCatalogEntry, Venue};
use arb_ports::{PairCatalogError, PairCatalogPort, PairCatalogScope};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const BASE_URL: &str = "https://api.gateio.ws/api/v4";
const STOCK_PAGE_SIZE: usize = 500;
const GATE_SCOPES: &[PairCatalogScope] = &[
    PairCatalogScope {
        id: "spot",
        label: "现货",
        endpoint: "https://api.gateio.ws/api/v4/spot/currency_pairs",
        market_types: &[MarketType::Spot],
    },
    PairCatalogScope {
        id: "futures",
        label: "合约",
        endpoint: "https://api.gateio.ws/api/v4/futures/usdt/contracts",
        market_types: &[MarketType::Futures],
    },
    PairCatalogScope {
        id: "stock",
        label: "股票",
        endpoint: "https://api.gateio.ws/api/v4/stock/symbols/detail?exchange=us&page=1&page_size=500",
        market_types: &[MarketType::Stock],
    },
];
pub struct GatePairCatalogAdapter {
    client: Client,
}

impl GatePairCatalogAdapter {
    /// # Panics
    ///
    /// 当静态 HTTP/1.1 客户端配置无法由 reqwest 构造时 panic。
    #[must_use]
    pub fn new() -> Self {
        Self {
            // 标准 Gate 子市场会并发首刷；HTTP/1.1 可避免代理层把大响应复用到同一
            // HTTP/2 会话后相互阻塞。
            client: Client::builder()
                .http1_only()
                .build()
                .expect("Gate public catalog client configuration must be valid"),
        }
    }

    async fn get(&self, path: &str) -> Result<String, PairCatalogError> {
        get(&self.client, path).await
    }
}

impl Default for GatePairCatalogAdapter {
    fn default() -> Self {
        Self::new()
    }
}

async fn get(client: &Client, path: &str) -> Result<String, PairCatalogError> {
    client
        .get(format!("{BASE_URL}{path}"))
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| PairCatalogError::Transport(error.to_string()))?
        .text()
        .await
        .map_err(|error| PairCatalogError::Transport(error.to_string()))
}

#[async_trait]
impl PairCatalogPort for GatePairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::Gate
    }

    fn scopes(&self) -> &'static [PairCatalogScope] {
        GATE_SCOPES
    }

    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        match scope.id {
            "spot" => parse_spot_catalog(&self.get("/spot/currency_pairs").await?),
            "futures" => parse_futures_catalog(&self.get("/futures/usdt/contracts").await?),
            "stock" => fetch_stock_catalog(&self.client).await,
            id => Err(PairCatalogError::Protocol(format!(
                "Gate catalog scope {id} is unsupported"
            ))),
        }
    }

    async fn fetch_market_stats(
        &self,
        scope: PairCatalogScope,
        _instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        let (tickers, contracts, market_type) = match scope.id {
            "spot" => (self.get("/spot/tickers").await?, None, MarketType::Spot),
            "futures" => {
                // 持仓量是张数，需按合约乘数换算；乘数与行情轮询一样取自合约详情。
                let (tickers, contracts) = tokio::try_join!(
                    self.get("/futures/usdt/tickers"),
                    self.get("/futures/usdt/contracts"),
                )?;
                (tickers, Some(contracts), MarketType::Futures)
            }
            _ => return Ok(Vec::new()),
        };
        let received = adapter_polling::unix_timestamp_ns()
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
        crate::market_data::shared::protocol::parse_ticker_stats(
            &tickers,
            contracts.as_deref(),
            market_type,
            received,
        )
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))
    }
}

fn parse_spot_catalog(text: &str) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let items: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let items = items
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Gate spot catalog is not an array".into()))?;
    items
        .iter()
        .filter(|item| item["trade_status"] == "tradable")
        .map(|item| {
            Ok(gate_entry(
                Venue::Gate,
                MarketType::Spot,
                required(item, "id")?,
                required(item, "base")?,
                required(item, "quote")?,
            ))
        })
        .collect()
}

fn parse_futures_catalog(text: &str) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let items: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let items = items
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Gate futures catalog is not an array".into()))?;
    items
        .iter()
        .filter(|item| item["in_delisting"].as_bool() != Some(true))
        .map(|item| {
            let instrument = required(item, "name")?;
            let (base, quote) = split_pair(instrument, '_')?;
            Ok(gate_entry(
                Venue::Gate,
                MarketType::Futures,
                instrument,
                base,
                quote,
            ))
        })
        .collect()
}

pub(crate) async fn fetch_stock_catalog(
    client: &Client,
) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let mut page = 1_usize;
    let mut output = Vec::new();
    loop {
        let text = get(
            client,
            &format!("/stock/symbols/detail?exchange=us&page={page}&page_size={STOCK_PAGE_SIZE}"),
        )
        .await?;
        let (mut entries, returned) = parse_stock_catalog_page(&text)?;
        output.append(&mut entries);
        if returned < STOCK_PAGE_SIZE {
            break;
        }
        page = page.saturating_add(1);
    }
    Ok(output)
}

#[cfg(test)]
fn parse_stock_catalog(text: &str) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    parse_stock_catalog_page(text).map(|(entries, _)| entries)
}

fn parse_stock_catalog_page(
    text: &str,
) -> Result<(Vec<PairCatalogEntry>, usize), PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let items = root["data"]["list"]
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Gate stock catalog omitted data.list".into()))?;
    let returned = items.len();
    let entries = items
        .iter()
        // Gate Stock 的 `trade_status` 是当前交易时段状态：盘前会把全部美股标成
        // `pre_market`。目录必须保留这些已上市产品，实际下单继续由交易时段门禁控制。
        .filter(|item| item["quote_currency"].as_str() == Some("USD"))
        .filter(|item| item["settlement_currency"].as_str() == Some("USD"))
        .map(|item| {
            let instrument = required(item, "symbol")?;
            let quote = item["quote_currency"].as_str().unwrap_or("USD");
            let base = instrument
                .strip_suffix(&format!("_{quote}"))
                .unwrap_or(instrument);
            Ok(gate_entry(
                Venue::Gate,
                MarketType::Stock,
                instrument,
                base,
                quote,
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((entries, returned))
}

fn gate_entry(
    venue: Venue,
    market_type: MarketType,
    instrument: &str,
    base: &str,
    quote: &str,
) -> PairCatalogEntry {
    PairCatalogEntry::new(venue, market_type, instrument, base, quote)
}

fn split_pair(instrument: &str, separator: char) -> Result<(&str, &str), PairCatalogError> {
    instrument
        .split_once(separator)
        .ok_or_else(|| PairCatalogError::Protocol(format!("cannot split Gate pair {instrument}")))
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Gate catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gate_product_families() {
        let spot = parse_spot_catalog(
            r#"[{"id":"BTC_USDT","base":"BTC","quote":"USDT","trade_status":"tradable"}]"#,
        )
        .unwrap();
        let futures =
            parse_futures_catalog(r#"[{"name":"BTC_USDT","in_delisting":false}]"#).unwrap();
        let stock = parse_stock_catalog(
            r#"{"data":{"list":[{"symbol":"AAPL_USD","trade_status":"pre_market","quote_currency":"USD","settlement_currency":"USD"}]}}"#,
        )
        .unwrap();
        assert_eq!(spot[0].market_type, MarketType::Spot);
        assert_eq!(futures[0].name, "BTC/USDT");
        assert_eq!(stock[0].market_type, MarketType::Stock);
        assert_eq!(stock[0].name, "AAPL/USD");
    }
}
