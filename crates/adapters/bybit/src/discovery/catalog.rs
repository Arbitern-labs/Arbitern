//! 通过公开 REST 分页构建 Bybit 支持的 Spot 与线性 Futures 交易品种目录，并按需批量读取选品用 24h 统计。
//! 校验交易所 JSON，并为配置的 Venue 转换为归一化 `PairCatalogEntry`。
//! 本模块不负责行情轮询、私有账户会话或订单执行。
use arb_domain::{MarketStats, MarketType, PairCatalogEntry, PairGroup, Venue};
use arb_ports::{PairCatalogError, PairCatalogPort, PairCatalogScope};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const SCOPES: &[PairCatalogScope] = &[
    PairCatalogScope {
        id: "spot",
        label: "现货",
        endpoint: "https://api.bybit.com/v5/market/instruments-info?category=spot&limit=1000",
        market_types: &[MarketType::Spot],
    },
    PairCatalogScope {
        id: "linear_futures",
        label: "线性合约",
        endpoint: "https://api.bybit.com/v5/market/instruments-info?category=linear&limit=1000",
        market_types: &[MarketType::Futures],
    },
];

pub struct BybitPairCatalogAdapter {
    client: Client,
}

impl BybitPairCatalogAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: Client::new(),
        }
    }

    async fn fetch_category(
        &self,
        category: &str,
        market_type: MarketType,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        let mut cursor = String::new();
        let mut output = Vec::new();
        loop {
            let mut request = self
                .client
                .get("https://api.bybit.com/v5/market/instruments-info")
                .query(&[("category", category), ("limit", "1000")]);
            if !cursor.is_empty() {
                request = request.query(&[("cursor", cursor.as_str())]);
            }
            let text = request
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| PairCatalogError::Transport(error.to_string()))?
                .text()
                .await
                .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
            let (mut page, next_cursor) = parse_catalog_page(&text, market_type)?;
            output.append(&mut page);
            if next_cursor.is_empty() || next_cursor == cursor {
                break;
            }
            cursor = next_cursor;
        }
        Ok(output)
    }
}

impl Default for BybitPairCatalogAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PairCatalogPort for BybitPairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::Bybit
    }

    fn scopes(&self) -> &'static [PairCatalogScope] {
        SCOPES
    }

    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        match scope.id {
            "spot" => self.fetch_category("spot", MarketType::Spot).await,
            "linear_futures" => self.fetch_category("linear", MarketType::Futures).await,
            id => Err(PairCatalogError::Protocol(format!(
                "Bybit catalog scope {id} is unsupported"
            ))),
        }
    }

    async fn fetch_market_stats(
        &self,
        scope: PairCatalogScope,
        _instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        let (category, market_type) = match scope.id {
            "spot" => ("spot", MarketType::Spot),
            "linear_futures" => ("linear", MarketType::Futures),
            _ => return Ok(Vec::new()),
        };
        let text = self
            .client
            .get("https://api.bybit.com/v5/market/tickers")
            .query(&[("category", category)])
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?
            .text()
            .await
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
        let received = adapter_polling::unix_timestamp_ns()
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
        crate::market_data::shared::protocol::parse_ticker_stats(&text, market_type, received)
            .map_err(|error| PairCatalogError::Protocol(error.to_string()))
    }
}

fn parse_catalog_page(
    text: &str,
    market_type: MarketType,
) -> Result<(Vec<PairCatalogEntry>, String), PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    if root["retCode"].as_i64() != Some(0) {
        return Err(PairCatalogError::Protocol(
            root["retMsg"]
                .as_str()
                .unwrap_or("Bybit catalog rejected request")
                .into(),
        ));
    }
    let items = root["result"]["list"]
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Bybit catalog omitted result.list".into()))?;
    let entries = items
        .iter()
        .filter(|item| item["status"] == "Trading")
        .map(|item| {
            let instrument = required(item, "symbol")?;
            let base = required(item, "baseCoin")?;
            let quote = required(item, "quoteCoin")?;
            let mut entry =
                PairCatalogEntry::new(Venue::Bybit, market_type, instrument, base, quote);
            entry.group = match item["symbolType"].as_str() {
                Some("stock" | "ETF") => PairGroup::equity(
                    base.strip_suffix("STOCK").unwrap_or(base),
                    rust_decimal::Decimal::ONE,
                ),
                Some("commodity") => PairGroup::commodity(base),
                Some("xstocks") => PairGroup::equity(
                    base.strip_suffix('X').unwrap_or(base),
                    item["xstockMultiplier"]
                        .as_str()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(rust_decimal::Decimal::ONE),
                ),
                _ => entry.group,
            };
            Ok(entry)
        })
        .collect::<Result<Vec<_>, PairCatalogError>>()?;
    // An empty or omitted continuation cursor marks the last catalog page.
    let next_cursor = match root["result"].get("nextPageCursor") {
        None => String::new(),
        Some(cursor) => cursor
            .as_str()
            .ok_or_else(|| PairCatalogError::Protocol("invalid Bybit nextPageCursor".into()))?
            .to_owned(),
    };
    Ok((entries, next_cursor))
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Bybit catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trading_entries_and_cursor() {
        let (entries, cursor) = parse_catalog_page(
            r#"{"retCode":0,"result":{"nextPageCursor":"next","list":[{"symbol":"BTCUSDT","status":"Trading","baseCoin":"BTC","quoteCoin":"USDT"},{"symbol":"OLDUSDT","status":"Closed","baseCoin":"OLD","quoteCoin":"USDT"}]}}"#,
            MarketType::Futures,
        )
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "BTC/USDT");
        assert_eq!(cursor, "next");
    }
}
