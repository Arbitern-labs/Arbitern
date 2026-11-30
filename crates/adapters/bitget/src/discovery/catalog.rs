//! 通过公开 REST 响应构建 Bitget 的 Spot 与 Futures 交易对目录，并按需批量读取选品用 24h 统计。
//! 输入交易所 JSON，按市场类型输出归一化的 `PairCatalogEntry`；本适配器由目录刷新流程调用。
//! 本模块不负责行情轮询、私有账户认证或订单执行。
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
        endpoint: "https://api.bitget.com/api/v3/market/instruments?category=SPOT",
        market_types: &[MarketType::Spot],
    },
    PairCatalogScope {
        id: "usdt_futures",
        label: "U 本位合约",
        endpoint: "https://api.bitget.com/api/v3/market/instruments?category=USDT-FUTURES",
        market_types: &[MarketType::Futures],
    },
];

pub struct BitgetPairCatalogAdapter {
    client: Client,
}

impl BitgetPairCatalogAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: Client::new(),
        }
    }

    async fn get(&self, category: &str) -> Result<String, PairCatalogError> {
        self.get_url(
            "https://api.bitget.com/api/v3/market/instruments",
            &[("category", category)],
        )
        .await
    }

    async fn get_url(&self, url: &str, query: &[(&str, &str)]) -> Result<String, PairCatalogError> {
        self.client
            .get(url)
            .query(query)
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

impl Default for BitgetPairCatalogAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PairCatalogPort for BitgetPairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::Bitget
    }

    fn scopes(&self) -> &'static [PairCatalogScope] {
        SCOPES
    }

    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        match scope.id {
            "spot" => parse_catalog(&self.get("SPOT").await?, MarketType::Spot),
            "usdt_futures" => parse_catalog(&self.get("USDT-FUTURES").await?, MarketType::Futures),
            id => Err(PairCatalogError::Protocol(format!(
                "Bitget catalog scope {id} is unsupported"
            ))),
        }
    }

    async fn fetch_market_stats(
        &self,
        scope: PairCatalogScope,
        _instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        // 与行情轮询使用同一组 ticker 端点，只是不带 symbol 以一次取回整个品类。
        let (text, market_type) = match scope.id {
            "spot" => (
                self.get_url("https://api.bitget.com/api/v2/spot/market/tickers", &[])
                    .await?,
                MarketType::Spot,
            ),
            "usdt_futures" => (
                self.get_url(
                    "https://api.bitget.com/api/v3/market/tickers",
                    &[("category", "USDT-FUTURES")],
                )
                .await?,
                MarketType::Futures,
            ),
            _ => return Ok(Vec::new()),
        };
        let received = adapter_polling::unix_timestamp_ns()
            .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
        crate::market_data::shared::protocol::parse_ticker_stats(&text, market_type, received)
            .map_err(|error| PairCatalogError::Protocol(error.to_string()))
    }
}

fn parse_catalog(
    text: &str,
    market_type: MarketType,
) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    if root["code"] != "00000" {
        return Err(PairCatalogError::Protocol(
            root["msg"]
                .as_str()
                .unwrap_or("Bitget catalog rejected request")
                .into(),
        ));
    }
    let items = root["data"]
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Bitget catalog omitted data".into()))?;
    items
        .iter()
        .filter(|item| item["status"] == "online")
        .map(|item| {
            let instrument = required(item, "symbol")?;
            let base = required(item, "baseCoin")?;
            let quote = required(item, "quoteCoin")?;
            let mut entry =
                PairCatalogEntry::new(Venue::Bitget, market_type, instrument, base, quote);
            let reality = item["isRwa"].as_str() == Some("YES");
            entry.reality = Some(reality);
            if reality {
                entry.group = if matches!(
                    base,
                    "XAU"
                        | "XAG"
                        | "XPT"
                        | "XPD"
                        | "COPPER"
                        | "CL"
                        | "BZ"
                        | "NATGAS"
                        | "PAXG"
                        | "XAUT"
                ) {
                    PairGroup::commodity(base)
                } else {
                    PairGroup::equity(
                        base.strip_suffix("STOCK").unwrap_or(base),
                        rust_decimal::Decimal::ONE,
                    )
                };
            }
            Ok(entry)
        })
        .collect()
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Bitget catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_online_entries() {
        let entries = parse_catalog(
            r#"{"code":"00000","data":[{"symbol":"BTCUSDT","status":"online","baseCoin":"BTC","quoteCoin":"USDT"},{"symbol":"ANTHROPICUSDT","status":"online","baseCoin":"ANTHROPIC","quoteCoin":"USDT","isRwa":"YES","symbolType":"stock"},{"symbol":"OLDUSDT","status":"offline","baseCoin":"OLD","quoteCoin":"USDT"}]}"#,
            MarketType::Futures,
        )
        .unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].instrument, "BTCUSDT");
        let anthropic = entries
            .iter()
            .find(|entry| entry.instrument == "ANTHROPICUSDT")
            .expect("online RWA contracts must remain searchable");
        assert_eq!(anthropic.name, "ANTHROPIC/USDT");
        assert_eq!(anthropic.reality, Some(true));
        assert_eq!(
            anthropic.group,
            PairGroup::equity("ANTHROPIC", rust_decimal::Decimal::ONE)
        );
    }
}
