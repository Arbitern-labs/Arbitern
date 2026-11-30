//! 从 Hyperliquid 公共 Info API 汇总永续、命名 DEX 与现货产品目录，并输出统一 `PairCatalogEntry`；另按需读取选品用 24h 统计。
//! 输入是交易所公开元数据与注解响应，输出供控制面搜索和路由；本模块不维护行情订阅或账户状态。

use crate::market_data::shared::public_market::{
    fetch_context_stats, fetch_perp_dexes, info_body, post_info,
};
use arb_domain::{MarketStats, MarketType, PairCatalogEntry, PairGroup, Venue};
use arb_ports::{PairCatalogError, PairCatalogPort, PairCatalogScope};
use async_trait::async_trait;
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;

const SCOPES: &[PairCatalogScope] = &[
    PairCatalogScope {
        id: "spot",
        label: "现货",
        endpoint: "https://api.hyperliquid.xyz/info (type=spotMetaAndAssetCtxs)",
        market_types: &[MarketType::Spot],
    },
    PairCatalogScope {
        id: "futures",
        label: "永续合约",
        endpoint: "https://api.hyperliquid.xyz/info (type=perpDexs/allPerpMetas/perpConciseAnnotations/spotMetaAndAssetCtxs)",
        market_types: &[MarketType::Futures],
    },
];

pub struct HyperliquidPairCatalogAdapter {
    client: Client,
}

impl HyperliquidPairCatalogAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: Client::new(),
        }
    }
}

impl Default for HyperliquidPairCatalogAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PairCatalogPort for HyperliquidPairCatalogAdapter {
    fn venue(&self) -> Venue {
        Venue::Hyperliquid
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
                let spot = post_info(&self.client, info_body("spotMetaAndAssetCtxs", None))
                    .await
                    .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
                let parsed = parse_spot_catalog(&spot)?;
                Ok(parsed.entries)
            }
            "futures" => {
                let (dexes, futures, annotations, spot) = tokio::try_join!(
                    fetch_perp_dexes(&self.client),
                    post_info(&self.client, info_body("allPerpMetas", None)),
                    post_info(&self.client, info_body("perpConciseAnnotations", None)),
                    post_info(&self.client, info_body("spotMetaAndAssetCtxs", None)),
                )
                .map_err(|error| PairCatalogError::Transport(error.to_string()))?;
                let parsed = parse_futures_catalog(&dexes, &futures, &spot, &annotations)?;
                Ok(parsed.entries)
            }
            id => Err(PairCatalogError::Protocol(format!(
                "Hyperliquid catalog scope {id} is unsupported"
            ))),
        }
    }

    async fn fetch_market_stats(
        &self,
        scope: PairCatalogScope,
        instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        let market_type = match scope.id {
            "spot" => MarketType::Spot,
            "futures" => MarketType::Futures,
            _ => return Ok(Vec::new()),
        };
        fetch_context_stats(&self.client, market_type, instruments)
            .await
            .map_err(|error| PairCatalogError::Transport(error.to_string()))
    }
}

#[derive(Debug)]
// 成功刷新不再输出统计日志；这些计数仍用于测试固定原生、HIP-3 与历史下线解析口径。
#[cfg_attr(not(test), allow(dead_code))]
struct ParsedFuturesCatalog {
    entries: Vec<PairCatalogEntry>,
    active_native_count: usize,
    active_hip3_count: usize,
    historical_delisted_count: usize,
    named_dex_count: usize,
}

fn parse_futures_catalog(
    dexes: &[Option<String>],
    text: &str,
    spot_text: &str,
    annotations_text: &str,
) -> Result<ParsedFuturesCatalog, PairCatalogError> {
    let metas: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let metas = metas
        .as_array()
        .ok_or_else(|| PairCatalogError::Protocol("Hyperliquid allPerpMetas is invalid".into()))?;
    if metas.len() != dexes.len() {
        return Err(PairCatalogError::Protocol(format!(
            "Hyperliquid perpDexs/allPerpMetas length mismatch: {} != {}",
            dexes.len(),
            metas.len()
        )));
    }
    let spot: Value = serde_json::from_str(spot_text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let spot_meta = spot
        .as_array()
        .and_then(|items| items.first())
        .ok_or_else(|| PairCatalogError::Protocol("Hyperliquid spot metadata is empty".into()))?;
    let annotations = parse_annotations(annotations_text)?;
    let mut output = Vec::new();
    let mut active_native_count = 0;
    let mut active_hip3_count = 0;
    let mut historical_delisted_count = 0;
    for (index, meta) in metas.iter().enumerate() {
        if index > 0 && dexes[index].is_none() {
            return Err(PairCatalogError::Protocol(format!(
                "Hyperliquid named perp metadata {index} omitted its DEX identity"
            )));
        }
        let collateral = meta["collateralToken"].as_u64().ok_or_else(|| {
            PairCatalogError::Protocol("Hyperliquid perp metadata omitted collateralToken".into())
        })?;
        let quote = token_name(
            spot_meta["tokens"].as_array().ok_or_else(|| {
                PairCatalogError::Protocol("Hyperliquid spot catalog omitted tokens".into())
            })?,
            Some(&Value::from(collateral)),
        )?;
        let universe = meta["universe"].as_array().ok_or_else(|| {
            PairCatalogError::Protocol("Hyperliquid futures catalog omitted universe".into())
        })?;
        for item in universe {
            if item["isDelisted"].as_bool() == Some(true) {
                historical_delisted_count += 1;
                continue;
            }
            let instrument = required(item, "name")?;
            let base = display_base(instrument);
            let mut item = entry(MarketType::Futures, instrument, base, quote);
            if index > 0 {
                item.group = annotation_group(instrument, annotations.get(instrument));
                active_hip3_count += 1;
            } else {
                active_native_count += 1;
            }
            output.push(item);
        }
    }
    Ok(ParsedFuturesCatalog {
        entries: output,
        active_native_count,
        active_hip3_count,
        historical_delisted_count,
        named_dex_count: dexes.len().saturating_sub(1),
    })
}

#[derive(Debug)]
struct PerpAnnotation {
    category: Option<String>,
}

fn parse_annotations(text: &str) -> Result<HashMap<String, PerpAnnotation>, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let rows = root.as_array().ok_or_else(|| {
        PairCatalogError::Protocol("Hyperliquid perp annotations are invalid".into())
    })?;
    let mut output = HashMap::new();
    for row in rows.iter().filter(|row| !row.is_null()) {
        let Some(tuple) = row.as_array().filter(|tuple| tuple.len() == 2) else {
            continue;
        };
        let Some(instrument) = tuple[0].as_str() else {
            continue;
        };
        output.insert(
            instrument.to_owned(),
            PerpAnnotation {
                category: tuple[1]["category"].as_str().map(str::to_owned),
            },
        );
    }
    Ok(output)
}

fn display_base(instrument: &str) -> &str {
    match instrument {
        "xyz:SKHX" => "SKHYNIX",
        "xyz:SMSN" => "SAMSUNG",
        "mkts:USTECH" => "arbitern",
        "mkts:US500" => "SPY",
        value => value.split_once(':').map_or(value, |(_, base)| base),
    }
}

fn annotation_group(instrument: &str, annotation: Option<&PerpAnnotation>) -> PairGroup {
    let base = display_base(instrument);
    match annotation.and_then(|value| value.category.as_deref()) {
        Some("stocks" | "stock" | "indices" | "preipo") => PairGroup::equity(base, Decimal::ONE),
        Some("commodities") => PairGroup::commodity(match base {
            "GOLD" => "XAU",
            "SILVER" => "XAG",
            "PLATINUM" => "XPT",
            "PALLADIUM" => "XPD",
            "BRENTOIL" => "BZ",
            value => value,
        }),
        _ => PairGroup::coin(base),
    }
}

#[derive(Debug)]
// 成功刷新不再输出统计日志；这些计数仍用于测试固定 token 与历史下线解析口径。
#[cfg_attr(not(test), allow(dead_code))]
struct ParsedSpotCatalog {
    entries: Vec<PairCatalogEntry>,
    token_definition_count: usize,
    historical_delisted_count: usize,
}

fn parse_spot_catalog(text: &str) -> Result<ParsedSpotCatalog, PairCatalogError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| PairCatalogError::Protocol(error.to_string()))?;
    let meta = root
        .as_array()
        .and_then(|items| items.first())
        .ok_or_else(|| PairCatalogError::Protocol("Hyperliquid spot catalog is empty".into()))?;
    let tokens = meta["tokens"].as_array().ok_or_else(|| {
        PairCatalogError::Protocol("Hyperliquid spot catalog omitted tokens".into())
    })?;
    let universe = meta["universe"].as_array().ok_or_else(|| {
        PairCatalogError::Protocol("Hyperliquid spot catalog omitted universe".into())
    })?;
    let historical_delisted_count = universe
        .iter()
        .filter(|item| item["isDelisted"].as_bool() == Some(true))
        .count();
    let entries = universe
        .iter()
        .filter(|item| item["isDelisted"].as_bool() != Some(true))
        .map(|item| {
            let instrument = required(item, "name")?;
            let pair = item["tokens"].as_array().ok_or_else(|| {
                PairCatalogError::Protocol("Hyperliquid spot pair omitted tokens".into())
            })?;
            let base = token_name(tokens, pair.first())?;
            let quote = token_name(tokens, pair.get(1))?;
            Ok(entry(MarketType::Spot, instrument, base, quote))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ParsedSpotCatalog {
        entries,
        token_definition_count: tokens.len(),
        historical_delisted_count,
    })
}

fn token_name<'a>(tokens: &'a [Value], index: Option<&Value>) -> Result<&'a str, PairCatalogError> {
    let index = index.and_then(Value::as_u64).ok_or_else(|| {
        PairCatalogError::Protocol("Hyperliquid spot token index is invalid".into())
    })?;
    tokens
        .iter()
        .find(|token| token["index"].as_u64() == Some(index))
        .and_then(|token| token["name"].as_str())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Hyperliquid token {index} is missing")))
}

fn entry(market_type: MarketType, instrument: &str, base: &str, quote: &str) -> PairCatalogEntry {
    PairCatalogEntry::new(Venue::Hyperliquid, market_type, instrument, base, quote)
}

fn required<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, PairCatalogError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairCatalogError::Protocol(format!("Hyperliquid catalog omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_futures_and_spot_universes() {
        let futures = parse_futures_catalog(
            &[None],
            r#"[{"collateralToken":1,"universe":[{"name":"BTC","isDelisted":false},{"name":"OLD","isDelisted":true}]}]"#,
            r#"[{"tokens":[{"name":"USDC","index":1}],"universe":[]},[]]"#,
            "[]",
        ).unwrap();
        let spot = parse_spot_catalog(
            r#"[{"tokens":[{"name":"BTC","index":0},{"name":"USDC","index":1}],"universe":[{"name":"@1","tokens":[0,1],"isDelisted":false}]},[]]"#,
        )
        .unwrap();
        assert_eq!(futures.entries[0].name, "BTC/USDC");
        assert_eq!(futures.active_native_count, 1);
        assert_eq!(futures.active_hip3_count, 0);
        assert_eq!(futures.historical_delisted_count, 1);
        assert_eq!(futures.named_dex_count, 0);
        assert_eq!(spot.entries[0].name, "BTC/USDC");
        assert_eq!(spot.entries[0].instrument, "@1");
        assert_eq!(spot.token_definition_count, 2);
        assert_eq!(spot.historical_delisted_count, 0);
    }

    #[test]
    fn classifies_named_dex_annotations_like_arbitern() {
        let futures = parse_futures_catalog(
            &[None, Some("mkts".into())],
            r#"[{"collateralToken":1,"universe":[]},{"collateralToken":1,"universe":[{"name":"mkts:USTECH","isDelisted":false},{"name":"mkts:GOLD","isDelisted":false}]}]"#,
            r#"[{"tokens":[{"name":"USDC","index":1}],"universe":[]},[]]"#,
            r#"[["mkts:USTECH",{"category":"indices"}],["mkts:GOLD",{"category":"commodities"}]]"#,
        ).unwrap();
        assert_eq!(
            futures.entries[0].group,
            PairGroup::equity("arbitern", Decimal::ONE)
        );
        assert_eq!(futures.entries[1].group, PairGroup::commodity("XAU"));
    }

    #[test]
    fn includes_xyz_hip3_stock_perpetuals_in_the_futures_catalog() {
        let futures = parse_futures_catalog(
            &[None, Some("xyz".into())],
            r#"[{"collateralToken":1,"universe":[]},{"collateralToken":1,"universe":[{"name":"xyz:TSLA","isDelisted":false}]}]"#,
            r#"[{"tokens":[{"name":"USDC","index":1}],"universe":[]},[]]"#,
            r#"[["xyz:TSLA",{"category":"stocks"}]]"#,
        )
        .unwrap();

        assert_eq!(futures.entries.len(), 1);
        assert_eq!(futures.active_native_count, 0);
        assert_eq!(futures.active_hip3_count, 1);
        assert_eq!(futures.named_dex_count, 1);
        assert_eq!(futures.entries[0].market_type, MarketType::Futures);
        assert_eq!(futures.entries[0].instrument, "xyz:TSLA");
        assert_eq!(futures.entries[0].name, "TSLA/USDC");
        assert_eq!(
            futures.entries[0].group,
            PairGroup::equity("TSLA", Decimal::ONE)
        );
    }

    #[test]
    fn rejects_misaligned_named_dex_metadata_instead_of_silently_dropping_it() {
        let error = parse_futures_catalog(
            &[None],
            r#"[{"collateralToken":1,"universe":[]},{"collateralToken":1,"universe":[{"name":"xyz:TSLA","isDelisted":false}]}]"#,
            r#"[{"tokens":[{"name":"USDC","index":1}],"universe":[]},[]]"#,
            "[]",
        )
        .unwrap_err();

        assert!(error.to_string().contains("length mismatch"));
    }
}
