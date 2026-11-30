//! 启动期行情市场与固定双腿监控配置加载器。
//!
//! 本模块读取并验证 `markets.json` 和 `strategy.json`：检查 schema、物理路由、频道能力、
//! 文本字段和 `PairId` 碰撞。空市场集合表示系统启动后等待运行期配置；`strategy.json` 为
//! `null` 表示不启动固定监控，存在固定监控时才校验两腿都已注册 BBO。验证结果用于生成
//! Adapter 订阅、Store 准入、目录种子和可选 `PairStrategySpec`。这里不观察文件变化，也不
//! 启动网络任务；运行期 last-known-good 重载由 `dynamic_config` 负责。

use anyhow::{Context, Result, bail};
#[cfg(test)]
use arb_domain::market_pair;
use arb_domain::{
    MarketChannel, MarketType, PairCatalogEntry, PairId, Subscription, Venue, market_pair_id,
};
use arb_engine_core::{DEFAULT_SLIPPAGE_TICKS, PairStrategySpec};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

const MARKET_CONFIG_SCHEMA_VERSION: u32 = 1;
const STRATEGY_CONFIG_SCHEMA_VERSION: u32 = 1;

/// 已验证的进程级行情配置。
#[derive(Debug, Clone, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarketDataConfig {
    schema_version: u32,
    markets: Vec<MarketSubscription>,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarketSubscription {
    venue: Venue,
    market_type: MarketType,
    instrument: String,
    channels: Vec<MarketChannel>,
}

/// 固定策略和控制面可安全引用的已注册 BBO 市场描述。
#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct RegisteredBboMarket {
    pub(crate) venue: Venue,
    pub(crate) market_type: MarketType,
    pub(crate) instrument: String,
    pub(crate) pair_id: PairId,
}

/// 磁盘上的固定双腿机会配置；每个进程当前只装配这一组启动策略。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FixedPairStrategyConfig {
    schema_version: u32,
    opportunity_id: String,
    first: StrategyMarket,
    second: StrategyMarket,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrategyMarket {
    venue: Venue,
    market_type: MarketType,
    instrument: String,
    #[serde(default = "default_slippage_ticks")]
    slippage_ticks: u32,
}

/// 提供给控制面展示的稳定策略描述，不暴露加载器内部结构。
#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct FixedPairStrategyDescriptor {
    pub(crate) opportunity_id: String,
    pub(crate) first: StrategyMarketDescriptor,
    pub(crate) second: StrategyMarketDescriptor,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct StrategyMarketDescriptor {
    pub(crate) venue: Venue,
    pub(crate) market_type: MarketType,
    pub(crate) instrument: String,
}

const fn default_slippage_ticks() -> u32 {
    DEFAULT_SLIPPAGE_TICKS
}

impl MarketDataConfig {
    /// 从磁盘读取并完整验证；返回成功后调用方才可以启动任何 Producer。
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)
            .with_context(|| format!("failed to read market data config {}", path.display()))?;
        Self::from_slice(&bytes)
            .with_context(|| format!("invalid market data config {}", path.display()))
    }

    #[cfg(test)]
    pub(crate) fn subscriptions_for(
        &self,
        venue: Venue,
        market_type: MarketType,
    ) -> HashSet<Subscription> {
        // 每条物理管线只接收自己的 Venue/MarketType 子集，产品身份不能因原生 symbol 相同而合并。
        self.markets
            .iter()
            .filter(|market| market.venue == venue && market.market_type == market_type)
            .flat_map(|market| {
                market.channels.iter().map(|channel| Subscription {
                    venue: market.venue,
                    market_type,
                    instrument: market.instrument.clone(),
                    channel: *channel,
                })
            })
            .collect()
    }

    /// 按物理 `(Venue, MarketType)` 路由返回完整订阅集合。
    ///
    /// 动态配置协调器只比较这份已验证快照，不接触 Adapter 构造细节。
    pub(crate) fn subscriptions_by_route(
        &self,
    ) -> HashMap<(Venue, MarketType), HashSet<Subscription>> {
        let mut routes = HashMap::<(Venue, MarketType), HashSet<Subscription>>::new();
        for market in &self.markets {
            let route = routes
                .entry((market.venue, market.market_type))
                .or_default();
            route.extend(market.channels.iter().map(|channel| Subscription {
                venue: market.venue,
                market_type: market.market_type,
                instrument: market.instrument.clone(),
                channel: *channel,
            }));
        }
        routes
    }

    pub(crate) fn has_subscription(
        &self,
        venue: Venue,
        market_type: MarketType,
        instrument: &str,
        channel: MarketChannel,
    ) -> bool {
        self.markets.iter().any(|market| {
            market.venue == venue
                && market.market_type == market_type
                && market.instrument == instrument
                && market.channels.contains(&channel)
        })
    }

    pub(crate) fn market_count(&self) -> usize {
        self.markets.len()
    }

    #[cfg(test)]
    pub(crate) fn active_pair_ids(&self) -> HashSet<PairId> {
        self.markets
            .iter()
            .map(|market| market_pair_id(market.venue, market.market_type, &market.instrument))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn active_market_pairs(&self) -> HashSet<String> {
        self.markets
            .iter()
            .map(|market| market_pair(market.venue, market.market_type, &market.instrument))
            .collect()
    }

    pub(crate) fn registered_bbo_markets(&self) -> Vec<RegisteredBboMarket> {
        self.markets
            .iter()
            .filter(|market| market.channels.contains(&MarketChannel::BestBidAsk))
            .map(|market| RegisteredBboMarket {
                venue: market.venue,
                market_type: market.market_type,
                instrument: market.instrument.clone(),
                pair_id: market_pair_id(market.venue, market.market_type, &market.instrument),
            })
            .collect()
    }

    pub(crate) fn pair_catalog_seed(&self) -> Vec<PairCatalogEntry> {
        // 启动种子仅保证已配置币对在首次远程目录成功前可见，不伪造 base/quote 分类信息。
        self.registered_bbo_markets()
            .into_iter()
            .map(|market| {
                PairCatalogEntry::unclassified(market.venue, market.market_type, market.instrument)
            })
            .collect()
    }

    fn from_slice(bytes: &[u8]) -> Result<Self> {
        let config: Self =
            serde_json::from_slice(bytes).context("market data config is not valid JSON")?;
        config.validate()?;
        Ok(config)
    }

    #[cfg(test)]
    pub(crate) fn from_slice_for_test(bytes: &[u8]) -> Result<Self> {
        Self::from_slice(bytes)
    }

    fn validate(&self) -> Result<()> {
        if self.schema_version != MARKET_CONFIG_SCHEMA_VERSION {
            bail!(
                "unsupported schema_version {}; expected {MARKET_CONFIG_SCHEMA_VERSION}",
                self.schema_version
            );
        }
        // 同时验证可读市场身份唯一性和其压缩 PairId 唯一性；两者承担不同故障诊断职责。
        let mut markets = HashSet::new();
        let mut pair_ids = HashMap::<PairId, String>::new();
        for market in &self.markets {
            validate_text("instrument", &market.instrument)
                .with_context(|| format!("market {:?}", market.venue))?;

            if !markets.insert((market.venue, market.market_type, market.instrument.as_str())) {
                bail!(
                    "duplicate market {:?}/{:?} {}",
                    market.venue,
                    market.market_type,
                    market.instrument
                );
            }

            let pair_id = market_pair_id(market.venue, market.market_type, &market.instrument);
            let identity = format!(
                "{}:{}:{}",
                market.venue.as_str(),
                market.market_type.as_str(),
                market.instrument
            );
            if let Some(existing_identity) = pair_ids.insert(pair_id, identity.clone()) {
                bail!("market pair id collision {pair_id:?}: {existing_identity} and {identity}");
            }
            if market.channels.is_empty() {
                bail!(
                    "market {:?} {} must define at least one channel",
                    market.venue,
                    market.instrument
                );
            }

            let mut channels = HashSet::new();
            for channel in &market.channels {
                if !channels.insert(*channel) {
                    bail!(
                        "market {:?} {} contains duplicate channel {:?}",
                        market.venue,
                        market.instrument,
                        channel
                    );
                }
                validate_market_route(
                    market.venue,
                    market.market_type,
                    &market.instrument,
                    *channel,
                )?;
            }
        }

        Ok(())
    }
}

impl FixedPairStrategyConfig {
    /// 读取可选固定策略，并与已经验证过的市场订阅做交叉校验。
    ///
    /// 整份 JSON 为 `null` 时明确表示没有启动期固定监控；运行期监控仍由控制面创建。
    pub(crate) fn load(path: &Path, markets: &MarketDataConfig) -> Result<Option<Self>> {
        let bytes = fs::read(path)
            .with_context(|| format!("failed to read strategy config {}", path.display()))?;
        Self::from_optional_slice(&bytes, markets)
            .with_context(|| format!("invalid strategy config {}", path.display()))
    }

    pub(crate) fn spec(&self) -> PairStrategySpec {
        PairStrategySpec::new(
            self.opportunity_id.clone(),
            self.first.pair_id(),
            self.second.pair_id(),
        )
        .map(|spec| spec.with_slippage_ticks(self.first.slippage_ticks, self.second.slippage_ticks))
        .expect("validated strategy config must produce a valid fixed pair spec")
    }

    pub(crate) fn descriptor(&self) -> FixedPairStrategyDescriptor {
        FixedPairStrategyDescriptor {
            opportunity_id: self.opportunity_id.clone(),
            first: self.first.descriptor(),
            second: self.second.descriptor(),
        }
    }

    fn from_slice(bytes: &[u8], markets: &MarketDataConfig) -> Result<Self> {
        let config: Self =
            serde_json::from_slice(bytes).context("strategy config is not valid JSON")?;
        config.validate(markets)?;
        Ok(config)
    }

    fn from_optional_slice(bytes: &[u8], markets: &MarketDataConfig) -> Result<Option<Self>> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).context("strategy config is not valid JSON")?;
        if value.is_null() {
            return Ok(None);
        }
        Self::from_slice(bytes, markets).map(Some)
    }

    fn validate(&self, markets: &MarketDataConfig) -> Result<()> {
        if self.schema_version != STRATEGY_CONFIG_SCHEMA_VERSION {
            bail!(
                "unsupported schema_version {}; expected {STRATEGY_CONFIG_SCHEMA_VERSION}",
                self.schema_version
            );
        }
        validate_text("opportunity_id", &self.opportunity_id)?;
        self.first.validate("first", markets)?;
        self.second.validate("second", markets)?;
        PairStrategySpec::new(
            self.opportunity_id.clone(),
            self.first.pair_id(),
            self.second.pair_id(),
        )?;
        Ok(())
    }
}

impl StrategyMarket {
    fn descriptor(&self) -> StrategyMarketDescriptor {
        StrategyMarketDescriptor {
            venue: self.venue,
            market_type: self.market_type,
            instrument: self.instrument.clone(),
        }
    }

    fn pair_id(&self) -> PairId {
        market_pair_id(self.venue, self.market_type, &self.instrument)
    }

    fn validate(&self, field: &str, markets: &MarketDataConfig) -> Result<()> {
        validate_text(&format!("{field}.instrument"), &self.instrument)?;
        if !markets.has_subscription(
            self.venue,
            self.market_type,
            &self.instrument,
            MarketChannel::BestBidAsk,
        ) {
            bail!(
                "{field} market {}:{}:{} must exist in markets config with best_bid_ask",
                self.venue.as_str(),
                self.market_type.as_str(),
                self.instrument
            );
        }
        Ok(())
    }
}

fn validate_text(field: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("{field} must not be empty");
    }
    if value.trim() != value {
        bail!("{field} must not have leading or trailing whitespace");
    }
    Ok(())
}

/// 校验当前生产代码是否存在该物理 Adapter 路由及频道实现。
///
/// 这里有意是显式白名单：Domain 中存在某个枚举值，并不代表应用已经装配相应生产管线。
fn validate_market_route(
    venue: Venue,
    market_type: MarketType,
    instrument: &str,
    channel: MarketChannel,
) -> Result<()> {
    match (venue, market_type) {
        (Venue::Okx, MarketType::Swap | MarketType::Spot | MarketType::CrossMargin)
        | (
            Venue::Binance,
            MarketType::Spot
            | MarketType::CrossMargin
            | MarketType::UsdmFutures
            | MarketType::Stock,
        )
        | (
            Venue::Bybit
            | Venue::Bitget
            | Venue::Hyperliquid
            | Venue::Kraken
            | Venue::GateCrossEx
            | Venue::Aster,
            MarketType::Futures | MarketType::Spot,
        )
        | (Venue::Gate, MarketType::Futures | MarketType::Spot | MarketType::Stock) => {}
        _ => bail!("unsupported market route {venue:?}/{market_type:?} for {instrument}"),
    }
    if venue == Venue::Okx
        && market_type == MarketType::Swap
        && !instrument.contains("-USDT-")
        && !instrument.contains("-USDC-")
    {
        // Domain 保留逆向产品的兼容枚举，但当前产品范围明确不启动 Coin-M/inverse 数据源。
        bail!("OKX inverse Coin-M swap is temporarily unsupported: {instrument}");
    }
    if !(venue == Venue::Okx && market_type == MarketType::Swap)
        && channel != MarketChannel::BestBidAsk
    {
        bail!("market {venue:?} {instrument} requests unsupported channel {channel:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_CONFIG: &str = r#"
    {
      "schema_version": 1,
      "markets": [
        {
          "venue": "okx",
          "market_type": "swap",
          "instrument": "BTC-USDT-SWAP",
          "channels": ["best_bid_ask", "trades"]
        },
        {
          "venue": "binance",
          "market_type": "spot",
          "instrument": "BTCUSDT",
          "channels": ["best_bid_ask"]
        },
        {
          "venue": "binance",
          "market_type": "cross_margin",
          "instrument": "BTCUSDT",
          "channels": ["best_bid_ask"]
        },
        {
          "venue": "binance",
          "market_type": "usdm_futures",
          "instrument": "BTCUSDT",
          "channels": ["best_bid_ask"]
        }
      ]
    }
    "#;

    fn fixed_strategy_markets() -> MarketDataConfig {
        MarketDataConfig::from_slice_for_test(
            br#"{
              "schema_version": 1,
              "markets": [
                {"venue":"okx","market_type":"swap","instrument":"BTC-USDT-SWAP","channels":["best_bid_ask"]},
                {"venue":"binance","market_type":"usdm_futures","instrument":"BTCUSDT","channels":["best_bid_ask"]}
              ]
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn checked_in_strategy_config_is_valid() {
        let strategy = FixedPairStrategyConfig::from_optional_slice(
            include_bytes!("../../../configs/strategy.json"),
            &MarketDataConfig::from_slice_for_test(include_bytes!("../../../configs/markets.json"))
                .unwrap(),
        )
        .unwrap();
        assert!(strategy.is_none());
    }

    #[test]
    fn resolves_the_fixed_pair_to_distinct_registered_pair_ids() {
        let config = FixedPairStrategyConfig::from_slice(
            br#"{
              "schema_version": 1,
              "opportunity_id": "btc-okx-binance-usdm",
              "first": {"venue":"okx","market_type":"swap","instrument":"BTC-USDT-SWAP"},
              "second": {"venue":"binance","market_type":"usdm_futures","instrument":"BTCUSDT"}
            }"#,
            &fixed_strategy_markets(),
        )
        .unwrap();

        let spec = config.spec();
        assert_eq!(spec.opportunity_id, "btc-okx-binance-usdm");
        assert_ne!(spec.first_pair_id, spec.second_pair_id);
        assert_eq!(spec.first_slippage_ticks, DEFAULT_SLIPPAGE_TICKS);
        assert_eq!(spec.second_slippage_ticks, DEFAULT_SLIPPAGE_TICKS);
    }

    #[test]
    fn accepts_per_leg_slippage_tick_overrides() {
        let config = FixedPairStrategyConfig::from_slice(
            br#"{
              "schema_version": 1,
              "opportunity_id": "btc-okx-binance-usdm",
              "first": {"venue":"okx","market_type":"swap","instrument":"BTC-USDT-SWAP","slippage_ticks":2},
              "second": {"venue":"binance","market_type":"usdm_futures","instrument":"BTCUSDT","slippage_ticks":8}
            }"#,
            &fixed_strategy_markets(),
        )
        .unwrap();

        let spec = config.spec();
        assert_eq!(spec.first_slippage_ticks, 2);
        assert_eq!(spec.second_slippage_ticks, 8);
    }

    #[test]
    fn rejects_a_leg_without_a_registered_bbo_subscription() {
        let error = FixedPairStrategyConfig::from_slice(
            br#"{
              "schema_version": 1,
              "opportunity_id": "missing",
              "first": {"venue":"okx","market_type":"swap","instrument":"ETH-USDT-SWAP"},
              "second": {"venue":"binance","market_type":"usdm_futures","instrument":"BTCUSDT"}
            }"#,
            &fixed_strategy_markets(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("must exist in markets config"));
    }

    #[test]
    fn checked_in_market_config_is_valid() {
        MarketDataConfig::from_slice(include_bytes!("../../../configs/markets.json")).unwrap();
    }

    #[test]
    fn groups_market_subscriptions_by_market_route() {
        let config = MarketDataConfig::from_slice(VALID_CONFIG.as_bytes()).unwrap();

        let okx = config.subscriptions_for(Venue::Okx, MarketType::Swap);
        let binance_spot = config.subscriptions_for(Venue::Binance, MarketType::Spot);
        let binance_cross_margin =
            config.subscriptions_for(Venue::Binance, MarketType::CrossMargin);
        let binance_futures = config.subscriptions_for(Venue::Binance, MarketType::UsdmFutures);

        assert_eq!(config.market_count(), 4);
        assert_eq!(config.active_pair_ids().len(), 4);
        assert_eq!(config.active_market_pairs().len(), 4);
        assert_eq!(okx.len(), 2);
        assert_eq!(binance_spot.len(), 1);
        assert_eq!(binance_cross_margin.len(), 1);
        assert_eq!(binance_futures.len(), 1);
        assert!(binance_spot.contains(&Subscription {
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::BestBidAsk,
        }));
        assert!(okx.contains(&Subscription {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            channel: MarketChannel::Trades,
        }));
        assert!(binance_cross_margin.contains(&Subscription {
            venue: Venue::Binance,
            market_type: MarketType::CrossMargin,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::BestBidAsk,
        }));
    }

    #[test]
    fn accepts_a_single_market_without_a_trading_leg_pair() {
        let json = r#"
        {
          "schema_version": 1,
          "markets": [
            {
              "venue": "okx",
              "market_type": "swap",
              "instrument": "ETH-USDT-SWAP",
              "channels": ["best_bid_ask"]
            }
          ]
        }
        "#;

        let config = MarketDataConfig::from_slice(json.as_bytes()).unwrap();

        assert_eq!(config.market_count(), 1);
        assert_eq!(
            config.subscriptions_for(Venue::Okx, MarketType::Swap).len(),
            1
        );
        assert!(
            config
                .subscriptions_for(Venue::Binance, MarketType::UsdmFutures)
                .is_empty()
        );
    }

    #[test]
    fn accepts_an_empty_market_set_as_waiting_for_configuration() {
        let json = r#"{"schema_version":1,"markets":[]}"#;

        let config = MarketDataConfig::from_slice(json.as_bytes()).unwrap();

        assert_eq!(config.market_count(), 0);
        assert!(config.subscriptions_by_route().is_empty());
        assert!(config.registered_bbo_markets().is_empty());
    }

    #[test]
    fn rejects_a_market_without_channels() {
        let json = VALID_CONFIG.replace(r#""channels": ["best_bid_ask"]"#, r#""channels": []"#);

        let error = MarketDataConfig::from_slice(json.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("at least one channel"));
    }

    #[test]
    fn rejects_an_unsupported_channel_before_startup() {
        let json = VALID_CONFIG.replace(
            r#""channels": ["best_bid_ask"]"#,
            r#""channels": ["trades"]"#,
        );

        let error = MarketDataConfig::from_slice(json.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("unsupported channel"));
    }

    #[test]
    fn rejects_a_duplicate_venue_instrument_market() {
        let json = VALID_CONFIG.replace(
            r#""venue": "binance",
          "market_type": "usdm_futures",
          "instrument": "BTCUSDT",
          "channels": ["best_bid_ask"]"#,
            r#""venue": "okx",
          "market_type": "swap",
          "instrument": "BTC-USDT-SWAP",
          "channels": ["best_bid_ask"]"#,
        );

        let error = MarketDataConfig::from_slice(json.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("duplicate market"));
    }

    #[test]
    fn rejects_an_unavailable_market_route() {
        let json = VALID_CONFIG.replace(
            r#""market_type": "usdm_futures""#,
            r#""market_type": "options""#,
        );

        let error = MarketDataConfig::from_slice(json.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("unsupported market route"));
    }

    #[test]
    fn rejects_okx_inverse_swap() {
        let json = VALID_CONFIG.replace("BTC-USDT-SWAP", "BTC-USD-SWAP");

        let error = MarketDataConfig::from_slice(json.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("inverse Coin-M"));
    }

    #[test]
    fn cross_margin_has_an_independent_subscription_route() {
        let config = MarketDataConfig::from_slice(VALID_CONFIG.as_bytes()).unwrap();
        let spot = config.subscriptions_for(Venue::Binance, MarketType::Spot);
        let cross_margin = config.subscriptions_for(Venue::Binance, MarketType::CrossMargin);

        assert_eq!(spot.len(), 1);
        assert_eq!(cross_margin.len(), 1);
        assert!(
            cross_margin
                .iter()
                .all(|item| item.market_type == MarketType::CrossMargin)
        );
    }

    #[test]
    fn okx_cross_margin_is_an_available_bbo_route() {
        let json = r#"
        {
          "schema_version": 1,
          "markets": [
            {
              "venue": "okx",
              "market_type": "cross_margin",
              "instrument": "BTC-USDT",
              "channels": ["best_bid_ask"]
            }
          ]
        }
        "#;
        let config = MarketDataConfig::from_slice(json.as_bytes()).unwrap();
        let subscriptions = config.subscriptions_for(Venue::Okx, MarketType::CrossMargin);

        assert_eq!(subscriptions.len(), 1);
        assert_eq!(config.registered_bbo_markets().len(), 1);
        assert!(subscriptions.contains(&Subscription {
            venue: Venue::Okx,
            market_type: MarketType::CrossMargin,
            instrument: "BTC-USDT".into(),
            channel: MarketChannel::BestBidAsk,
        }));
    }
}
