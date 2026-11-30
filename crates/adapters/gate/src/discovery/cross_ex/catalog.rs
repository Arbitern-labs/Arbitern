//! Gate `CrossEx` 目录适配器，解析跨交易所现货和合约规则。
//! 输入 `crossex/rule/symbols` 响应，输出带 `CrossEx` 来源身份、市场类型和资产分组的目录条目；标准 Gate 目录及实时行情不属于本模块。
//!

use arb_domain::{MarketType, PairCatalogEntry, PairGroup, Venue};
use arb_ports::{PairCatalogError, PairCatalogPort, PairCatalogScope};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const BASE_URL: &str = "https://api.gateio.ws/api/v4";
const SCOPES: &[PairCatalogScope] = &[PairCatalogScope {
    id: "cross_ex",
    label: "CrossEx 跨市场现货、跨市场合约",
    endpoint: "https://api.gateio.ws/api/v4/crossex/rule/symbols",
    market_types: &[MarketType::Spot, MarketType::Futures],
}];

pub struct GateCrossExPairCatalogAdapter {
    client: Client,
}

impl GateCrossExPairCatalogAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: Client::new(),
        }
    }
}

impl Default for GateCrossExPairCatalogAdapter {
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
impl PairCatalogPort for GateCrossExPairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::GateCrossEx
    }

    fn scopes(&self) -> &'static [PairCatalogScope] {
        SCOPES
    }

    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
        match scope.id {
            "cross_ex" => {
                parse_cross_ex_catalog(&get(&self.client, "/crossex/rule/symbols").await?)
            }
            id => Err(PairCatalogError::Protocol(format!(
                "Gate CrossEx catalog scope {id} is unsupported"
            ))),
        }
    }
}

fn parse_cross_ex_catalog(text: &str) -> Result<Vec<PairCatalogEntry>, PairCatalogError> {
    let items: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let items = items
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Gate CrossEx catalog is not an array".into()))?;
    items
        .iter()
        .filter(|item| item["state"] == "live" && item["delist_time"].as_str() == Some("0"))
        .filter_map(|item| {
            let symbol = item["symbol"].as_str()?;
            let parts = crate::market_data::cross_ex::router::parse_cross_ex_symbol(symbol)?;
            let declared = item["business_type"].as_str()?;
            let market_type = match (parts.business, declared) {
                (crate::market_data::cross_ex::router::CrossExBusiness::Spot, "SPOT") => {
                    MarketType::Spot
                }
                (crate::market_data::cross_ex::router::CrossExBusiness::Future, "FUTURE") => {
                    MarketType::Futures
                }
                _ => return None,
            };
            (supported_cross_ex_quote(parts.quote) && supported_cross_ex_exchange(parts.exchange))
                .then_some((item, parts, market_type))
        })
        .map(|(item, parts, market_type)| {
            let instrument = required(item, "symbol")?;
            let alias = match parts.exchange {
                "BINANCE" => "bn",
                "BYBIT" => "by",
                "OKX" => "ok",
                "KRAKEN" => "kr",
                "GATE" => "gt",
                "HYPERLIQUID" => "hl",
                "DERIBIT" => "dr",
                _ => unreachable!("unsupported CrossEx sources are filtered above"),
            };
            let mut entry = PairCatalogEntry::new(
                Venue::GateCrossEx,
                market_type,
                instrument,
                parts.base,
                parts.quote,
            );
            entry.name = format!("{alias}:{}/{}", parts.base, parts.quote);
            entry.group = cross_ex_fallback_group(parts.exchange, parts.base);
            Ok(entry)
        })
        .collect()
}

fn supported_cross_ex_quote(quote: &str) -> bool {
    matches!(
        quote,
        "USDT" | "USDC" | "USD1" | "FDUSD" | "USDE" | "USD" | "U"
    )
}

fn supported_cross_ex_exchange(exchange: &str) -> bool {
    matches!(
        exchange,
        "BINANCE" | "BYBIT" | "OKX" | "KRAKEN" | "GATE" | "HYPERLIQUID" | "DERIBIT"
    )
}

fn cross_ex_fallback_group(exchange: &str, base: &str) -> PairGroup {
    if exchange == "BYBIT" && base.ends_with("STOCK") {
        return PairGroup::equity(
            base.strip_suffix("STOCK").unwrap_or(base),
            rust_decimal::Decimal::ONE,
        );
    }
    let commodity = match (exchange, base) {
        ("GATE" | "OKX", "XCU") => Some("COPPER"),
        ("GATE" | "OKX", "NG") => Some("NATGAS"),
        (_, "GOLD") => Some("XAU"),
        (_, "SILVER") => Some("XAG"),
        (_, "PLATINUM") => Some("XPT"),
        (_, "PALLADIUM") => Some("XPD"),
        (_, "BRENTOIL") => Some("BZ"),
        _ => None,
    };
    commodity.map_or_else(|| PairGroup::coin(base), PairGroup::commodity)
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Gate CrossEx catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cross_ex_market_type_from_business_type() {
        let entries = parse_cross_ex_catalog(
            r#"[{"symbol":"GATE_SPOT_BTC_USDT","business_type":"SPOT","state":"live","delist_time":"0"},{"symbol":"BINANCE_FUTURE_ETH_USDT","business_type":"FUTURE","state":"live","delist_time":"0"}]"#,
        )
        .unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "gt:BTC/USDT");
        assert_eq!(entries[1].market_type, MarketType::Futures);
        assert_eq!(entries[1].base_asset, "ETH");
    }

    #[test]
    fn rejects_malformed_or_business_mismatched_cross_ex_symbols() {
        let entries = parse_cross_ex_catalog(
            r#"[{"symbol":"BINANCE_FUTURE_BTC_USDT_EXTRA","business_type":"FUTURE","state":"live","delist_time":"0"},{"symbol":"BINANCE_SPOT_BTC_USDT","business_type":"FUTURE","state":"live","delist_time":"0"}]"#,
        )
        .unwrap();
        assert!(entries.is_empty());
    }
}
