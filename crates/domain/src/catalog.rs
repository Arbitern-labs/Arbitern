//! 跨交易所币对目录条目、标的归一化与 `arbitern` 分组语义。
//!
//! 本模块接收已归一化的 Venue、市场类型、原生 instrument 和标的描述，输出可比较、可序列化的
//! 目录值对象；远程目录抓取、缓存分页、实时行情和交易可用性判断不属于本模块。

use crate::{MarketType, PairId, Venue, market_pair_id};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// `arbitern`'s opportunity grouping class. Names only match when both this class and the normalized
/// group name match, which prevents a crypto token and a stock ticker with the same text from
/// becoming a false hedge candidate.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairUnderlying {
    Coin,
    Equity,
    Commodity,
}

/// Product family exposed by the public pair catalog.
///
/// This is derived from the already-normalized [`MarketType`]. It deliberately keeps margin and
/// unsupported/other products out of the spot/contract strategy-card families.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairMarketKind {
    Spot,
    Contract,
    Margin,
    Other,
}

impl PairMarketKind {
    #[must_use]
    pub const fn from_market_type(market_type: MarketType) -> Self {
        match market_type {
            MarketType::Spot | MarketType::CrossExSpot => Self::Spot,
            MarketType::Swap
            | MarketType::UsdmFutures
            | MarketType::Futures
            | MarketType::CrossExFutures => Self::Contract,
            MarketType::CrossMargin => Self::Margin,
            MarketType::CoinmFutures | MarketType::Stock | MarketType::Options => Self::Other,
        }
    }
}

impl PairUnderlying {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coin => "coin",
            Self::Equity => "equity",
            Self::Commodity => "commodity",
        }
    }
}

/// Cross-market identity and unit conversion copied from `arbitern` 0.0.80's `pair.group` contract.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairGroup {
    pub name: String,
    pub underlying: PairUnderlying,
    #[serde(with = "rust_decimal::serde::str")]
    pub divider: Decimal,
}

impl PairGroup {
    #[must_use]
    pub fn coin(base: &str) -> Self {
        let (name, divider) = normalize_coin_base(base);
        Self {
            name,
            underlying: PairUnderlying::Coin,
            divider,
        }
    }

    #[must_use]
    pub fn equity(name: &str, divider: Decimal) -> Self {
        Self {
            name: name.to_owned(),
            underlying: PairUnderlying::Equity,
            divider,
        }
    }

    #[must_use]
    pub fn commodity(name: &str) -> Self {
        Self {
            name: match name {
                "XCU" => "COPPER",
                "NG" => "NATGAS",
                value => value,
            }
            .to_owned(),
            underlying: PairUnderlying::Commodity,
            divider: Decimal::ONE,
        }
    }

    /// Conservative fallback for catalogs without a venue classification field. Venue adapters
    /// may replace this with richer metadata (RWA category, xStock multiplier, and so on).
    #[must_use]
    pub fn classify(base: &str, market_type: MarketType) -> Self {
        if market_type == MarketType::Stock {
            let name = base.strip_suffix("STOCK").unwrap_or(base);
            return Self::equity(name, Decimal::ONE);
        }
        if matches!(base, "PAXG" | "XAUT") {
            return Self::commodity(base);
        }
        Self::coin(base)
    }

    /// Returns `arbitern`'s `long.divider / short.divider` conversion only for the same normalized
    /// underlying. Quote assets deliberately do not participate in this identity.
    #[must_use]
    pub fn scale_to(&self, short: &Self) -> Option<Decimal> {
        (self.underlying == short.underlying && self.name == short.name)
            .then(|| self.divider / short.divider)
    }
}

/// One tradable instrument discovered from a venue's public product catalog.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairCatalogEntry {
    pub venue: Venue,
    pub market_type: MarketType,
    /// Exchange-native pair identifier used by subscriptions and order entry.
    pub instrument: String,
    /// Human-readable pair name, normally `BASE/QUOTE`.
    pub name: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub group: PairGroup,
    /// `arbitern`'s Bitget spot RWA marker. Other market products leave it absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reality: Option<bool>,
    /// `arbitern`'s Kraken spot tokenized-asset marker. Other products leave it absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokenized: Option<bool>,
    /// `arbitern`'s Kraken spot websocket pair name, preserved independently from the canonical pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsname: Option<String>,
}

impl PairCatalogEntry {
    /// Returns the stable product family derived from the collector's market discriminator.
    #[must_use]
    pub const fn kind(&self) -> PairMarketKind {
        PairMarketKind::from_market_type(self.market_type)
    }

    #[must_use]
    pub fn new(
        venue: Venue,
        market_type: MarketType,
        instrument: impl Into<String>,
        base_asset: impl Into<String>,
        quote_asset: impl Into<String>,
    ) -> Self {
        let base_asset = base_asset.into();
        let quote_asset = quote_asset.into();
        Self {
            venue,
            market_type,
            instrument: instrument.into(),
            name: format!("{base_asset}/{quote_asset}"),
            group: PairGroup::classify(&base_asset, market_type),
            base_asset,
            quote_asset,
            reality: None,
            tokenized: None,
            wsname: None,
        }
    }

    #[must_use]
    pub fn unclassified(
        venue: Venue,
        market_type: MarketType,
        instrument: impl Into<String>,
    ) -> Self {
        let instrument = instrument.into();
        Self {
            venue,
            market_type,
            name: instrument.clone(),
            instrument,
            base_asset: String::new(),
            quote_asset: String::new(),
            group: PairGroup::coin(""),
            reality: None,
            tokenized: None,
            wsname: None,
        }
    }

    #[must_use]
    pub fn with_group(mut self, group: PairGroup) -> Self {
        self.group = group;
        self
    }

    #[must_use]
    pub fn pair_id(&self) -> PairId {
        market_pair_id(self.venue, self.market_type, &self.instrument)
    }

    #[must_use]
    pub fn identity(&self) -> String {
        format!(
            "{}:{}:{}",
            self.venue.as_str(),
            self.market_type.as_str(),
            self.instrument,
        )
    }
}

fn normalize_coin_base(base: &str) -> (String, Decimal) {
    if let Some(canonical) = match base {
        "XBT" => Some("BTC"),
        "XDG" => Some("DOGE"),
        _ => None,
    } {
        return (canonical.to_owned(), Decimal::ONE);
    }
    for (prefix, divider) in [
        ("1000000", 1_000_000_u32),
        ("10000", 10_000_u32),
        ("1000", 1_000_u32),
        ("1M", 1_000_000_u32),
        ("k", 1_000_u32),
    ] {
        if let Some(name) = base.strip_prefix(prefix).filter(|name| !name.is_empty()) {
            return (name.to_owned(), Decimal::from(divider));
        }
    }
    if base == "SHIB1000" {
        return ("SHIB".into(), Decimal::from(1_000_u32));
    }
    (base.to_owned(), Decimal::ONE)
}

/// 目录展示用的 24h 成交与持仓摘要。数量统一按标的币计（合约已按面值换算），金额按计价币计。
///
/// 只由 Adapter 复用自身行情解析结果生成，供选品时参考；它不是实时行情，也不参与下单或风控。
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MarketStats {
    pub instrument: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_price: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_volume_24h: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_volume_24h: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_interest: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_interest_value: Option<Decimal>,
}

impl MarketStats {
    /// 从同一 instrument 的已归一化行情帧中取出成交量、成交额、持仓和最新价；其它字段忽略。
    /// 只给出持仓量时按最新价补出持仓金额，与行情解析器的口径一致。
    #[must_use]
    pub fn from_frames<'a>(
        instrument: impl Into<String>,
        frames: impl IntoIterator<Item = &'a crate::MarketFrame>,
    ) -> Self {
        use crate::TickType;
        let mut stats = Self {
            instrument: instrument.into(),
            ..Self::default()
        };
        for value in frames.into_iter().flat_map(crate::MarketFrame::values) {
            let slot = match value.kind {
                TickType::LastPrice => &mut stats.last_price,
                TickType::BaseVolume => &mut stats.base_volume_24h,
                TickType::QuoteVolume => &mut stats.quote_volume_24h,
                TickType::BaseOpenInterest => &mut stats.open_interest,
                TickType::QuoteOpenInterest => &mut stats.open_interest_value,
                _ => continue,
            };
            *slot = Some(value.value());
        }
        stats.fill_derived();
        stats
    }

    /// 把按 `PairId` 标识的行情帧还原到请求的 instrument 上，没有任何帧的 instrument 不输出。
    #[must_use]
    pub fn from_pair_frames(
        venue: Venue,
        market_type: MarketType,
        instruments: &[String],
        frames: &[crate::MarketFrame],
    ) -> Vec<Self> {
        instruments
            .iter()
            .filter_map(|instrument| {
                let pair_id = market_pair_id(venue, market_type, instrument);
                let mut own = frames
                    .iter()
                    .filter(|frame| frame.pair_id == pair_id)
                    .peekable();
                own.peek()?;
                Some(Self::from_frames(instrument.clone(), own))
            })
            .collect()
    }

    /// 用另一来源（如逐品种持仓查询）补齐本条缺失的字段，再按最新价补出派生金额。
    pub fn merge(&mut self, other: &Self) {
        for (slot, value) in [
            (&mut self.last_price, other.last_price),
            (&mut self.base_volume_24h, other.base_volume_24h),
            (&mut self.quote_volume_24h, other.quote_volume_24h),
            (&mut self.open_interest, other.open_interest),
            (&mut self.open_interest_value, other.open_interest_value),
        ] {
            if slot.is_none() {
                *slot = value;
            }
        }
        self.fill_derived();
    }

    /// 只有一侧时按最新价补另一侧（成交额或持仓金额），不覆盖交易所给出的值。
    pub fn fill_derived(&mut self) {
        let Some(price) = self.last_price else { return };
        if self.quote_volume_24h.is_none() {
            self.quote_volume_24h = self.base_volume_24h.and_then(|v| v.checked_mul(price));
        }
        if self.open_interest_value.is_none() {
            self.open_interest_value = self.open_interest.and_then(|v| v.checked_mul(price));
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.base_volume_24h.is_none()
            && self.quote_volume_24h.is_none()
            && self.open_interest.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_market_kind_is_derived_for_new_unclassified_and_legacy_payloads() {
        let cases = [
            (MarketType::Spot, PairMarketKind::Spot),
            (MarketType::CrossExSpot, PairMarketKind::Spot),
            (MarketType::Swap, PairMarketKind::Contract),
            (MarketType::UsdmFutures, PairMarketKind::Contract),
            (MarketType::Futures, PairMarketKind::Contract),
            (MarketType::CrossExFutures, PairMarketKind::Contract),
            (MarketType::CrossMargin, PairMarketKind::Margin),
            (MarketType::CoinmFutures, PairMarketKind::Other),
            (MarketType::Stock, PairMarketKind::Other),
            (MarketType::Options, PairMarketKind::Other),
        ];

        for (market_type, expected) in cases {
            assert_eq!(
                PairCatalogEntry::new(Venue::Binance, market_type, "BTCUSDT", "BTC", "USDT").kind(),
                expected
            );
            assert_eq!(
                PairCatalogEntry::unclassified(Venue::Binance, market_type, "BTCUSDT").kind(),
                expected
            );
        }

        let old_payload = serde_json::to_value(PairCatalogEntry::new(
            Venue::Okx,
            MarketType::Swap,
            "BTC-USDT-SWAP",
            "BTC",
            "USDT",
        ))
        .unwrap();
        assert!(old_payload.get("kind").is_none());
        let restored: PairCatalogEntry = serde_json::from_value(old_payload).unwrap();
        assert_eq!(restored.kind(), PairMarketKind::Contract);
    }

    #[test]
    fn catalog_identity_matches_market_pair_identity() {
        let entry = PairCatalogEntry {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            name: "BTC/USDT".into(),
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            group: PairGroup::coin("BTC"),
            reality: None,
            tokenized: None,
            wsname: None,
        };

        assert_eq!(entry.identity(), "okx:swap:BTC-USDT-SWAP");
        assert_eq!(
            entry.pair_id(),
            market_pair_id(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP")
        );
    }

    #[test]
    fn arbitern_group_normalizes_prefixed_contract_units_without_crossing_underlyings() {
        let thousand_pepe = PairGroup::coin("1000PEPE");
        assert_eq!(
            thousand_pepe,
            PairGroup {
                name: "PEPE".into(),
                underlying: PairUnderlying::Coin,
                divider: Decimal::from(1_000_u32),
            }
        );
        assert_ne!(PairGroup::coin("AI"), PairGroup::equity("AI", Decimal::ONE));
        assert_eq!(
            thousand_pepe.scale_to(&PairGroup::coin("PEPE")),
            Some(Decimal::from(1_000_u32))
        );
        assert_eq!(
            PairGroup::coin("AI").scale_to(&PairGroup::equity("AI", Decimal::ONE)),
            None
        );
    }

    #[test]
    fn market_stats_derive_quote_values_without_overwriting_exchange_values() {
        let mut stats = MarketStats {
            instrument: "BTCUSDT".into(),
            last_price: Some(Decimal::TEN),
            base_volume_24h: Some(Decimal::TWO),
            quote_volume_24h: Some(Decimal::from(19)),
            open_interest: Some(Decimal::ONE),
            ..MarketStats::default()
        };
        stats.fill_derived();
        assert_eq!(stats.quote_volume_24h, Some(Decimal::from(19)));
        assert_eq!(stats.open_interest_value, Some(Decimal::TEN));
    }
}
