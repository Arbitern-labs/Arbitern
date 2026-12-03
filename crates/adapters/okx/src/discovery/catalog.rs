//! 从 OKX 公共 instruments 接口发现可交易 Spot 与线性 Swap 产品，并输出统一 `PairCatalogEntry`；
//! 另按需批量读取选品用 24h 成交与持仓统计。
//! 输入是公开目录响应，输出供控制面搜索与路由；本模块不启动行情订阅，也不读取私有账户能力。

use arb_domain::{MarketStats, MarketType, PairCatalogEntry, PairGroup, Venue};
use arb_ports::{PairCatalogError, PairCatalogPort, PairCatalogScope};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const SCOPES: &[PairCatalogScope] = &[
    PairCatalogScope {
        id: "spot_margin",
        label: "现货、全仓杠杆",
        endpoint: "https://www.okx.com/api/v5/public/instruments?instType=SPOT",
        market_types: &[MarketType::Spot, MarketType::CrossMargin],
    },
    PairCatalogScope {
        id: "swap",
        label: "线性永续",
        endpoint: "https://www.okx.com/api/v5/public/instruments?instType=SWAP",
        market_types: &[MarketType::Swap],
    },
];

pub struct OkxPairCatalogAdapter {
    client: Client,
}

impl OkxPairCatalogAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: Client::new(),
        }
    }

    async fn get(&self, instrument_type: &str) -> Result<String, PairCatalogError> {
        self.get_url(
            "https://www.okx.com/api/v5/public/instruments",
            instrument_type,
        )
        .await
    }

    async fn get_url(&self, url: &str, instrument_type: &str) -> Result<String, PairCatalogError> {
        self.client
            .get(url)
            .query(&[("instType", instrument_type)])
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

impl Default for OkxPairCatalogAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PairCatalogPort for OkxPairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::Okx
    }

    fn scopes(&self) -> &'static [PairCatalogScope] {
        SCOPES
    }

    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        match scope.id {
            "spot_margin" => {
                let mut entries = parse_catalog(&self.get("SPOT").await?, MarketType::Spot)?;
                let margin = entries
                    .iter()
                    .cloned()
                    .map(|mut entry| {
                        entry.market_type = MarketType::CrossMargin;
                        entry
                    })
                    .collect::<Vec<_>>();
                entries.extend(margin);
                Ok(entries)
            }
            "swap" => parse_catalog(&self.get("SWAP").await?, MarketType::Swap),
            id => Err(PairCatalogError::Protocol(format!(
                "OKX catalog scope {id} is unsupported"
            ))),
        }
    }

    async fn fetch_market_stats(
        &self,
        scope: PairCatalogScope,
        _instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        const TICKERS: &str = "https://www.okx.com/api/v5/market/tickers";
        let received = || {
            adapter_polling::unix_timestamp_ns()
                .map_err(|error| PairCatalogError::Transport(error.to_string()))
        };
        let protocol =
            |error: &dyn std::fmt::Display| PairCatalogError::Protocol(error.to_string());
        match scope.id {
            "spot_margin" => {
                let text = self.get_url(TICKERS, "SPOT").await?;
                crate::market_data::spot::market_data::parse_spot_stats(&text, received()?)
                    .map_err(|error| protocol(&error))
            }
            "swap" => {
                let (tickers, open_interest) = tokio::try_join!(
                    self.get_url(TICKERS, "SWAP"),
                    self.get_url("https://www.okx.com/api/v5/public/open-interest", "SWAP"),
                )?;
                crate::market_data::swap::rest_protocol::parse_swap_stats(
                    &tickers,
                    &open_interest,
                    received()?,
                )
                .map_err(|error| protocol(&error))
            }
            _ => Ok(Vec::new()),
        }
    }
}

fn parse_catalog(
    text: &str,
    market_type: MarketType,
) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    if root["code"] != "0" {
        return Err(PairCatalogError::Protocol(
            root["msg"]
                .as_str()
                .unwrap_or("OKX catalog rejected request")
                .into(),
        ));
    }
    let items = root["data"]
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("OKX catalog omitted data".into()))?;
    items
        .iter()
        .filter_map(|item| match required(item, "state") {
            Ok("live") if market_type == MarketType::Swap => match required(item, "ctType") {
                Ok("inverse") => None,
                Ok(_) => Some(Ok(item)),
                Err(error) => Some(Err(error)),
            },
            Ok("live") => Some(Ok(item)),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .map(|item| {
            let item = item?;
            let instrument = required(item, "instId")?;
            let (native_base, suffix) = instrument.split_once('-').unwrap_or((instrument, ""));
            let native_quote = suffix.split('-').next().filter(|asset| !asset.is_empty());
            let base = optional(item, "baseCcy").unwrap_or(native_base);
            let quote = optional(item, "quoteCcy")
                .or(native_quote)
                .ok_or_else(|| PairCatalogError::Protocol("OKX catalog omitted quoteCcy".into()))?;
            let mut entry = PairCatalogEntry::new(Venue::Okx, market_type, instrument, base, quote);
            entry.group = match item["instCategory"].as_str() {
                Some("3") => PairGroup::equity(
                    if market_type == MarketType::Spot {
                        base.strip_prefix('X').unwrap_or(base)
                    } else {
                        base
                    },
                    rust_decimal::Decimal::ONE,
                ),
                Some("4") => PairGroup::commodity(base),
                _ => entry.group,
            };
            Ok(entry)
        })
        .collect()
}

fn optional<'a>(item: &'a Value, field: &str) -> Option<&'a str> {
    item[field].as_str().filter(|value| !value.is_empty())
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    optional(item, field)
        .ok_or_else(|| PairCatalogError::Protocol(format!("OKX catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spot_and_infers_swap_name_from_native_id() {
        let spot = parse_catalog(
            r#"{"code":"0","data":[{"instId":"BTC-USDT","state":"live","baseCcy":"BTC","quoteCcy":"USDT"}]}"#,
            MarketType::Spot,
        )
        .unwrap();
        assert_eq!(spot[0].name, "BTC/USDT");

        let swap = parse_catalog(
            r#"{"code":"0","data":[{"instId":"ETH-USDT-SWAP","state":"live","ctType":"linear","baseCcy":"","quoteCcy":""},{"instId":"BTC-USD-SWAP","state":"live","ctType":"inverse","baseCcy":"","quoteCcy":""}]}"#,
            MarketType::Swap,
        )
        .unwrap();
        assert_eq!(swap.len(), 1);
        assert_eq!(swap[0].name, "ETH/USDT");
    }
}
