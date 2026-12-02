//! 机会页上游推送：只读拉取机会后端的价差榜与资金费差榜，归一成 `OpportunityFeed`（按币分组的单标的 USDT 盘口）。
//! 输入是配置的机会源 `/api/opportunities` 的响应；输出供 `GET /api/v1/opportunity-feed`。
//! 上游不可用时返回 502；不订阅行情、不写状态，也不参与策略、账户或下单决策。

use super::{ApiError, Decimal, Json, StatusCode, normalized_decimal};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::OnceLock, time::Duration};

/// Upstream HTTP endpoint selected by the application.
#[derive(Clone)]
pub struct OpportunityFeedSource {
    url: Option<reqwest::Url>,
}

impl OpportunityFeedSource {
    #[must_use]
    pub fn new(url: impl AsRef<str>) -> Self {
        let url = reqwest::Url::parse(url.as_ref()).ok().filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        });
        Self { url }
    }

    async fn boards(&self) -> Result<(Value, Value), SourceUnavailable> {
        let url = self.url.as_ref().ok_or(SourceUnavailable)?.as_str();
        let (price, funding) = tokio::join!(fetch_board(url, "price"), fetch_board(url, "funding"));
        // 价差榜是主数据。资金费榜失败时，只省略该榜的补充数据。
        Ok((price?, funding.unwrap_or(Value::Null)))
    }
}

/// 价差榜与资金费榜各取前 100 行；页面再按每页 25 条分页。
const ROWS_PER_BOARD: u32 = 100;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// 只取两腿盘口 30 秒内更新的组合：低于成交额门槛而停采的市场不会交易，不推送给机会页。
const MAX_BOOK_AGE_MS: &str = "30000";

/// 本系统支持的 `(venue, market_type)`；机会后端上的其他交易所（如 MEXC）无法在此执行，整腿丢弃。
/// 现货腿（上游 `product = "spot"`）映射到该交易所的现货产品，其余按永续处理。
fn local_market_type(venue: &str, spot: bool) -> Option<(&'static str, &'static str)> {
    if spot {
        return match venue {
            "binance" => Some(("binance", "spot")),
            "okx" => Some(("okx", "spot")),
            "bybit" => Some(("bybit", "spot")),
            "bitget" => Some(("bitget", "spot")),
            "gate" => Some(("gate", "spot")),
            "hyperliquid" => Some(("hyperliquid", "spot")),
            "aster" => Some(("aster", "spot")),
            "kraken" => Some(("kraken", "spot")),
            _ => None,
        };
    }
    match venue {
        "binance" => Some(("binance", "usdm_futures")),
        "okx" => Some(("okx", "swap")),
        "bybit" => Some(("bybit", "futures")),
        "bitget" => Some(("bitget", "futures")),
        "gate" => Some(("gate", "futures")),
        "hyperliquid" => Some(("hyperliquid", "futures")),
        "aster" => Some(("aster", "futures")),
        "kraken" => Some(("kraken", "futures")),
        _ => None,
    }
}

pub(super) async fn get_opportunity_feed(
    super::State(state): super::State<super::ControlApiState>,
) -> Result<Json<Value>, ApiError> {
    let (price, funding) = state.opportunity_source.boards().await.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "opportunity_source_unavailable",
            "机会源暂时不可用。",
        )
    })?;
    Ok(Json(build_feed(&price, &funding)))
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("opportunity source HTTP client")
    })
}

struct SourceUnavailable;

async fn fetch_board(url: &str, mode: &str) -> Result<Value, SourceUnavailable> {
    let unavailable = |reason: &str| {
        tracing::warn!(mode, reason, "opportunity source request failed");
        SourceUnavailable
    };
    let response = client()
        .get(url)
        .query(&[
            ("mode", mode),
            ("offset", "0"),
            ("limit", &ROWS_PER_BOARD.to_string()),
            ("maxAgeMs", MAX_BOOK_AGE_MS),
        ])
        .send()
        .await
        .map_err(|error| unavailable(&error.without_url().to_string()))?;
    if !response.status().is_success() {
        return Err(unavailable(response.status().as_str()));
    }
    response
        .json::<Value>()
        .await
        .map_err(|error| unavailable(&error.without_url().to_string()))
}

/// 把两腿组合行拆成按 `marketId` 去重的单腿，再按上游每腿的资产身份 `identity` 分组（缺失时回退 `asset`）：
/// 上游的 `asset` 名不唯一，如 `CAT` 同时指迷因币（`crypto:auto-CAT`）与 Caterpillar 股票（`stock:auto-CAT`），
/// 只按名字分组会让页面两两组合出跨资产对子。直接使用已统一单位与计价币的比较价，
/// `price_unit` 固定为 1，原生数量倍率独立保存在 `group.divider`。资金费优先取上游 `pairFunding`
/// 中该腿状态为 `current` 或 `disconnected`（保留的最后观测）的数据（价差榜行内 `funding` 只在两腿都有效时才非空），再回退行内比较字段。
fn build_feed(price: &Value, funding: &Value) -> Value {
    struct Leg {
        value: Value,
        base: String,
        identity: String,
        received_at: i64,
    }
    let volumes = price.get("marketData");
    let mut legs: HashMap<String, Leg> = HashMap::new();
    let boards = [
        (price, "priceOpportunities"),
        (funding, "fundingOpportunities"),
    ];
    for (board, row_key) in boards {
        let pair_funding = board.get("pairFunding");
        let Some(rows) = board.get(row_key).and_then(Value::as_array) else {
            continue;
        };
        for row in rows {
            let asset = row.get("asset").and_then(Value::as_str).unwrap_or_default();
            for side in ["long", "short"] {
                let Some(leg) = row.get(side) else { continue };
                let text = |key: &str| leg.get(key).and_then(Value::as_str);
                let (Some(venue), Some(market_id), Some(native), Some(bid), Some(ask)) = (
                    text("venue"),
                    text("marketId"),
                    text("nativeSymbol"),
                    text("comparisonBid"),
                    text("comparisonAsk"),
                ) else {
                    continue;
                };
                let is_spot = text("product") == Some("spot");
                let Some((venue, market_type)) = local_market_type(venue, is_spot) else {
                    continue;
                };
                let divider = text("priceMultiplier")
                    .and_then(|value| value.parse::<Decimal>().ok())
                    .filter(|multiplier| *multiplier > Decimal::ZERO)
                    .and_then(|multiplier| Decimal::ONE.checked_div(multiplier))
                    .unwrap_or(Decimal::ONE);
                let volume = volumes
                    .and_then(|m| m.get(market_id))
                    .and_then(|m| m.get("quoteVolume24h"))
                    .cloned()
                    .unwrap_or(Value::Null);
                // 现货没有资金费（上游状态为“不适用”），不能沿用同一行里对腿的费率字段。
                let (funding_rate, funding_hours, next_settlement) = if is_spot {
                    (None, None, None)
                } else {
                    leg_funding(row, pair_funding, side)
                };
                let entry = legs.entry(market_id.to_owned()).or_insert_with(|| Leg {
                    value: json!({
                        "venue": venue,
                        "market_type": market_type,
                        "kind": if is_spot { "spot" } else { "contract" },
                        "instrument": native,
                        "base_asset": asset,
                        "quote_asset": text("quote").unwrap_or("USDT"),
                        "bid": bid,
                        "ask": ask,
                        "price_unit": 1,
                        "group": {"name": asset, "divider": normalized_decimal(divider)},
                        "volume_24h_quote": volume,
                        "funding_rate": Value::Null,
                        "funding_interval_hours": Value::Null,
                        "next_funding_at": Value::Null,
                    }),
                    base: asset.to_owned(),
                    identity: text("identity").unwrap_or(asset).to_owned(),
                    received_at: leg.get("receivedAtMs").and_then(Value::as_i64).unwrap_or(0),
                });
                if entry.value["funding_rate"].is_null()
                    && let (Some(rate), Some(hours)) = (funding_rate, funding_hours)
                {
                    entry.value["funding_rate"] = rate;
                    entry.value["funding_interval_hours"] = hours;
                    entry.value["next_funding_at"] = next_settlement.unwrap_or(Value::Null);
                }
            }
        }
    }
    let mut coins: HashMap<String, (String, i64, Vec<Value>)> = HashMap::new();
    for leg in legs.into_values() {
        let coin = coins
            .entry(leg.identity)
            .or_insert_with(|| (leg.base, 0, Vec::new()));
        coin.1 = coin.1.max(leg.received_at);
        coin.2.push(leg.value);
    }
    // 同名不同身份的组（两组 CAT）按身份稳定排序，避免页面在轮询间跳动。
    let mut coins: Vec<_> = coins
        .into_iter()
        .filter(|(_, (_, _, legs))| legs.len() >= 2)
        .collect();
    coins.sort_by(|(ia, (ba, ..)), (ib, (bb, ..))| (ba, ia).cmp(&(bb, ib)));
    let coins: Vec<_> = coins
        .into_iter()
        .map(|(_, (base, observed_at, legs))| json!({"base": base, "observed_at": observed_at, "legs": legs}))
        .collect();
    json!({"source": "opportunity-backend", "coins": coins})
}

/// 单腿资金费 `(费率, 周期小时, 下次结算毫秒)`：优先 `pairFunding[id][side]` 中 `current` 状态的观测，
/// 否则回退行内 `funding` 的 `{side}Rate` 等比较字段；断开时保留本周期最后观测避免闪烁；等待结算的已过期费率不冒充当前值。
fn leg_funding(
    row: &Value,
    pair_funding: Option<&Value>,
    side: &str,
) -> (Option<Value>, Option<Value>, Option<Value>) {
    let current = row
        .get("id")
        .and_then(Value::as_str)
        .and_then(|id| pair_funding?.get(id)?.get(side))
        .filter(|leg| {
            matches!(
                leg.get("status").and_then(Value::as_str),
                Some("current" | "disconnected")
            )
        })
        .and_then(|leg| leg.get("observation"));
    if let Some(observation) = current {
        return (
            observation.get("rate").cloned(),
            observation.get("intervalHours").cloned(),
            observation.get("nextSettlementMs").cloned(),
        );
    }
    let combined = row.get("funding").filter(|v| !v.is_null());
    let field = |suffix: &str| {
        combined
            .and_then(|f| f.get(format!("{side}{suffix}")))
            .cloned()
    };
    (
        field("Rate"),
        field("IntervalHours"),
        field("NextSettlementMs"),
    )
}

#[cfg(test)]
mod tests {
    use super::build_feed;
    use serde_json::json;

    #[test]
    fn source_accepts_only_http_endpoints_without_credentials() {
        for invalid in [
            "",
            "/api/opportunities",
            "ftp://example.test",
            "https://user:pass@example.test",
        ] {
            assert!(super::OpportunityFeedSource::new(invalid).url.is_none());
        }
        assert!(
            super::OpportunityFeedSource::new("https://example.test/api/opportunities")
                .url
                .is_some()
        );
    }

    fn leg(venue: &str, market: &str, native: &str, multiplier: &str) -> serde_json::Value {
        json!({
            "venue": venue, "marketId": market, "nativeSymbol": native, "quote": "USDT",
            "bid": "1", "ask": "2", "comparisonBid": "1", "comparisonAsk": "2",
            "priceMultiplier": multiplier, "receivedAtMs": 10
        })
    }

    #[test]
    fn splits_rows_into_deduplicated_coin_legs_and_drops_unsupported_venues() {
        let price = json!({
            "marketData": {"okx:BTC": {"quoteVolume24h": "500"}},
            "priceOpportunities": [
                {"asset": "BTC", "long": leg("okx", "okx:BTC", "BTC-USDT-SWAP", "1"),
                 "short": leg("binance", "binance:BTC", "BTCUSDT", "0.001"),
                 "funding": {"longRate": "0.0001", "longIntervalHours": 8, "shortRate": "0.0002", "shortIntervalHours": 4}},
                {"asset": "BTC", "long": leg("okx", "okx:BTC", "BTC-USDT-SWAP", "1"),
                 "short": leg("mexc", "mexc:BTC", "BTC_USDT", "1"), "funding": null},
                {"asset": "ETH", "long": leg("mexc", "mexc:ETH", "ETH_USDT", "1"),
                 "short": leg("okx", "okx:ETH", "ETH-USDT-SWAP", "1"), "funding": null}
            ]
        });
        let feed = build_feed(&price, &json!(null));
        let coins = feed["coins"].as_array().unwrap();
        assert_eq!(coins.len(), 1, "ETH 只剩一腿，不构成组合");
        let legs = coins[0]["legs"].as_array().unwrap();
        assert_eq!(legs.len(), 2);
        let okx = legs.iter().find(|l| l["venue"] == "okx").unwrap();
        assert_eq!(okx["market_type"], "swap");
        assert_eq!(okx["volume_24h_quote"], "500");
        assert_eq!(okx["funding_rate"], "0.0001");
        let binance = legs.iter().find(|l| l["venue"] == "binance").unwrap();
        assert_eq!(binance["market_type"], "usdm_futures");
        assert_eq!(binance["price_unit"], 1);
        assert_eq!(binance["group"]["divider"], "1000");
        assert_eq!(binance["funding_interval_hours"], 4);
    }

    #[test]
    fn same_asset_name_with_different_identities_splits_into_groups() {
        // 上游 asset 都叫 CAT：1000CAT 迷因币与 Caterpillar 股票只能由腿上的 identity 区分。
        let with_identity = |venue: &str, market: &str, native: &str, identity: &str| {
            let mut leg = leg(venue, market, native, "1");
            leg["identity"] = json!(identity);
            leg
        };
        let price = json!({"priceOpportunities": [
            {"asset": "CAT", "long": with_identity("binance", "binance:1000CAT", "1000CATUSDT", "crypto:auto-CAT"),
             "short": with_identity("bybit", "bybit:1000CAT", "1000CATUSDT", "crypto:auto-CAT")}
        ]});
        let funding = json!({"fundingOpportunities": [
            {"asset": "CAT", "long": with_identity("bybit", "bybit:CATSTOCK", "CATSTOCKUSDT", "stock:auto-CAT"),
             "short": with_identity("binance", "binance:CAT", "CATUSDT", "stock:auto-CAT")}
        ]});
        let feed = build_feed(&price, &funding);
        let groups: Vec<Vec<&str>> = feed["coins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|coin| {
                assert_eq!(coin["base"], "CAT");
                let mut legs: Vec<&str> = coin["legs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|l| l["instrument"].as_str().unwrap())
                    .collect();
                legs.sort_unstable();
                legs
            })
            .collect();
        assert_eq!(
            groups,
            vec![
                vec!["1000CATUSDT", "1000CATUSDT"],
                vec!["CATSTOCKUSDT", "CATUSDT"]
            ]
        );
    }

    #[test]
    fn spot_legs_map_to_spot_products_without_funding() {
        let mut spot = leg("gate", "gate:PROMPT/USDT:spot", "PROMPTUSDT", "1");
        spot["product"] = json!("spot");
        let mut perp = leg("bitget", "bitget:PROMPT/USDT:USDT:perp", "PROMPTUSDT", "1");
        perp["product"] = json!("perpetual");
        let feed = build_feed(
            &json!({"priceOpportunities": [{
                "asset": "PROMPT", "long": spot, "short": perp,
                "funding": {"longRate": "0.0001", "longIntervalHours": 8, "shortRate": "0.0002", "shortIntervalHours": 8}
            }]}),
            &json!({}),
        );
        let legs = feed["coins"][0]["legs"].as_array().unwrap();
        let gate = legs.iter().find(|l| l["venue"] == "gate").unwrap();
        assert_eq!(gate["market_type"], "spot");
        assert_eq!(gate["kind"], "spot");
        assert!(gate["funding_rate"].is_null());
        let bitget = legs.iter().find(|l| l["venue"] == "bitget").unwrap();
        assert_eq!(bitget["market_type"], "futures");
        assert_eq!(bitget["kind"], "contract");
        assert_eq!(bitget["funding_rate"], "0.0002");
    }

    #[test]
    fn scaled_markets_keep_already_normalized_prices_in_both_boards() {
        for (asset, venue, native, multiplier, divider, peer_venue, peer_native) in [
            (
                "SATS",
                "bybit",
                "10000SATSUSDT",
                "0.0001",
                "10000",
                "gate",
                "SATS_USDT",
            ),
            (
                "LUNC",
                "aster",
                "1000LUNCUSDT",
                "0.001",
                "1000",
                "gate",
                "LUNC_USDT",
            ),
            (
                "LUNC",
                "aster",
                "1000LUNCUSDT",
                "0.001",
                "1000",
                "bitget",
                "LUNCUSDT",
            ),
        ] {
            for board_name in ["priceOpportunities", "fundingOpportunities"] {
                let mut board = json!({});
                board[board_name] = json!([{
                    "asset": asset,
                    "long": leg(venue, &format!("{venue}:{asset}"), native, multiplier),
                    "short": leg(peer_venue, &format!("{peer_venue}:{asset}"), peer_native, "1")
                }]);
                let feed = build_feed(&board, &board);
                let coin = &feed["coins"][0];
                assert_eq!(coin["base"], asset);
                let legs = coin["legs"].as_array().unwrap();
                assert_eq!(legs.len(), 2);
                for leg in legs {
                    assert_eq!(leg["bid"], "1");
                    assert_eq!(leg["ask"], "2");
                    assert_eq!(leg["price_unit"], 1);
                }
                let scaled = legs.iter().find(|leg| leg["venue"] == venue).unwrap();
                assert_eq!(scaled["instrument"], native);
                assert_eq!(scaled["group"]["name"], asset);
                assert_eq!(scaled["group"]["divider"], divider);
            }
        }
    }

    #[test]
    fn uses_usdt_comparison_prices_and_preserves_native_quote_identity() {
        let mut converted = leg("bybit", "bybit:SATS", "10000SATSUSDC", "0.0001");
        converted["quote"] = json!("USDC");
        converted["comparisonBid"] = json!("0.998");
        converted["comparisonAsk"] = json!("1.996");
        let board = json!({"priceOpportunities": [{
            "asset": "SATS", "long": converted,
            "short": leg("gate", "gate:SATS", "SATS_USDT", "1")
        }]});
        let feed = build_feed(&board, &json!(null));
        let legs = feed["coins"][0]["legs"].as_array().unwrap();
        let converted = legs.iter().find(|leg| leg["venue"] == "bybit").unwrap();
        assert_eq!(converted["bid"], "0.998");
        assert_eq!(converted["ask"], "1.996");
        assert_eq!(converted["quote_asset"], "USDC");
        assert_eq!(converted["instrument"], "10000SATSUSDC");
        assert_eq!(converted["price_unit"], 1);
    }

    #[test]
    fn missing_comparison_prices_do_not_fall_back_to_native_quotes() {
        for field in ["comparisonBid", "comparisonAsk"] {
            for missing in [false, true] {
                let mut unavailable = leg("bybit", "bybit:SATS", "10000SATSUSDC", "0.0001");
                unavailable["quote"] = json!("USDC");
                if missing {
                    unavailable.as_object_mut().unwrap().remove(field);
                } else {
                    unavailable[field] = serde_json::Value::Null;
                }
                let board = json!({"priceOpportunities": [{
                    "asset": "SATS", "long": unavailable,
                    "short": leg("gate", "gate:SATS", "SATS_USDT", "1")
                }]});
                assert_eq!(build_feed(&board, &json!(null))["coins"], json!([]));
            }
        }
    }
    #[test]
    fn per_leg_pair_funding_fills_price_rows_without_combined_funding() {
        let mut spot = leg("bitget", "bitget:AVA/USDT:spot", "AVAUSDT", "1");
        spot["product"] = json!("spot");
        let perp = |venue: &str, market: &str| {
            let mut perp = leg(venue, market, "AVAUSDT", "1");
            perp["product"] = json!("perpetual");
            perp
        };
        let price = json!({
            "priceOpportunities": [
                {"id": "a", "asset": "AVA", "long": spot, "short": perp("bybit", "bybit:AVA"), "funding": null},
                {"id": "b", "asset": "AVA", "long": perp("binance", "binance:AVA"), "short": perp("aster", "aster:AVA"), "funding": null},
                {"id": "c", "asset": "AVA", "long": perp("okx", "okx:AVA"), "short": perp("gate", "gate:AVA"), "funding": null}
            ],
            "pairFunding": {
                "a": {"long": {"status": "not_applicable", "observation": null},
                      "short": {"status": "current", "observation": {"rate": "-0.000308", "intervalHours": 4, "nextSettlementMs": 99}}},
                "b": {"long": {"status": "current", "observation": {"rate": "0.0001", "intervalHours": 8, "nextSettlementMs": 77}},
                      "short": {"status": "awaiting_settlement", "observation": {"rate": "0.00005", "intervalHours": 4, "nextSettlementMs": 1}}},
                "c": {"long": {"status": "disconnected", "observation": {"rate": "0.0002", "intervalHours": 8, "nextSettlementMs": 88}},
                      "short": {"status": "unavailable", "observation": null}}
            }
        });
        let feed = build_feed(&price, &json!(null));
        let legs = feed["coins"][0]["legs"].as_array().unwrap();
        let by_venue = |venue: &str| legs.iter().find(|l| l["venue"] == venue).unwrap();
        assert!(by_venue("bitget")["funding_rate"].is_null());
        assert_eq!(by_venue("bybit")["funding_rate"], "-0.000308");
        assert_eq!(by_venue("bybit")["funding_interval_hours"], 4);
        assert_eq!(by_venue("bybit")["next_funding_at"], 99);
        assert_eq!(by_venue("binance")["funding_rate"], "0.0001");
        assert!(
            by_venue("aster")["funding_rate"].is_null(),
            "等待结算的过期费率不冒充当前值"
        );
        assert_eq!(
            by_venue("okx")["funding_rate"],
            "0.0002",
            "断开时保留最后观测"
        );
        assert!(by_venue("gate")["funding_rate"].is_null());
    }
}
