//! 统一 instrument 元数据（含规范化交易状态）、维持保证金档位、闭合 K 线与历史费率参考数据模型。
//!
//! 输入是 Adapter 已换算并标注来源、纳秒时间和时效的数据，输出共享 Store 可消费的精确值对象；
//! REST 抓取、轮询频率、序列裁剪、缓存覆盖、预热和实时 BBO 不属于本模块。

use crate::{MarketType, Venue};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// A settled historical rate and its reference mark price used only for card fee estimates.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
pub struct FundingRateQuote {
    #[serde(with = "rust_decimal::serde::str")]
    pub rate: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub mark_price: Decimal,
    pub timestamp_ns: i64,
}

impl FundingRateQuote {
    #[must_use]
    pub fn is_valid_for(self, target_ns: i64) -> bool {
        self.mark_price > Decimal::ZERO
            && self.timestamp_ns > 0
            && self.timestamp_ns.abs_diff(target_ns) < 600_000_000_000
    }
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstrumentKind {
    Spot,
    Margin,
    Perpetual,
    Delivery,
    Equity,
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLimitSource {
    /// Public exchange filters are order-entry ceilings, not liquidation brackets.
    ExchangeFiltersFallback,
    NotApplicable,
}

/// Venue-neutral trading state. Each Adapter maps its native status into this value; the raw
/// native string stays in `InstrumentMetadata::status` for operator-facing detail.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstrumentTradingStatus {
    Trading,
    /// Delisted, settling, suspended or otherwise closed to new public trading.
    Halted,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstrumentMetadata {
    pub pair: String,
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub settle_asset: Option<String>,
    pub instrument_kind: InstrumentKind,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub contract_multiplier: Option<Decimal>,
    /// Asset in which one contract's multiplier is denominated (for example USD or BTC).
    pub contract_multiplier_asset: Option<String>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub price_tick: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub quantity_step: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub min_quantity: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub max_market_quantity: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub min_notional: Option<Decimal>,
    pub status: String,
    pub trading_status: InstrumentTradingStatus,
    pub risk_limit_source: RiskLimitSource,
    /// Actual public maintenance tiers; order-entry filters are not a substitute.
    pub maintenance_margin_tiers: Option<MaintenanceMarginTiers>,
    pub time: i64,
    pub timeliness: i64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaintenanceMarginTier {
    pub id: u64,
    /// Inclusive notional floor; None means the venue selects this tier by native ID only.
    #[serde(with = "rust_decimal::serde::str_option")]
    pub notional_floor: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str")]
    pub maintenance_margin_rate: Decimal,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaintenanceMarginTiers {
    pub tiers: Vec<MaintenanceMarginTier>,
    pub observed_at_ns: i64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KlinePoint {
    pub open_time: i64,
    pub close_time: i64,
    #[serde(with = "rust_decimal::serde::str")]
    pub open: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub high: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub low: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub close: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub base_volume: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub quote_volume: Decimal,
    pub trade_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KlineSeries {
    pub pair: String,
    pub interval: String,
    pub interval_ns: i64,
    pub points: Vec<KlinePoint>,
    pub time: i64,
    pub timeliness: i64,
    pub source: String,
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistoricalRateType {
    Funding,
    BaseBorrow,
    QuoteBorrow,
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RateSemantics {
    PositiveLongPaysShort,
    PositiveBorrowerPays,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoricalRatePoint {
    pub time: i64,
    #[serde(with = "rust_decimal::serde::str")]
    pub value: Decimal,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoricalRateSeries {
    pub pair: String,
    pub r#type: HistoricalRateType,
    pub semantics: RateSemantics,
    pub period_ns: Option<i64>,
    pub points: Vec<HistoricalRatePoint>,
    pub time: i64,
    pub timeliness: i64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReferenceData {
    Instrument(Box<InstrumentMetadata>),
    KlineSeries(KlineSeries),
    HistoricalRateSeries(HistoricalRateSeries),
}

impl ReferenceData {
    #[must_use]
    pub fn pair(&self) -> &str {
        match self {
            Self::Instrument(item) => &item.pair,
            Self::KlineSeries(item) => &item.pair,
            Self::HistoricalRateSeries(item) => &item.pair,
        }
    }

    #[must_use]
    pub fn source(&self) -> &str {
        match self {
            Self::Instrument(item) => item.source.as_str(),
            Self::KlineSeries(item) => item.source.as_str(),
            Self::HistoricalRateSeries(item) => item.source.as_str(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_reference_timing_and_source() {
        let event = ReferenceData::HistoricalRateSeries(HistoricalRateSeries {
            pair: "binance:usdm_futures:BTCUSDT".into(),
            r#type: HistoricalRateType::Funding,
            semantics: RateSemantics::PositiveLongPaysShort,
            period_ns: Some(28_800_000_000_000),
            points: vec![HistoricalRatePoint {
                time: 1_700_000_000_000_000_000,
                value: Decimal::new(1, 4),
            }],
            time: 1_700_000_001_000_000_000,
            timeliness: 1_000_000_000,
            source: "REST /fapi/v1/fundingRate".into(),
        });

        let value = serde_json::to_value(event).unwrap();
        assert_eq!(value["kind"], "historical_rate_series");
        assert_eq!(value["points"][0]["value"], "0.0001");
        assert_eq!(value["timeliness"], 1_000_000_000_i64);
        assert_eq!(value["source"], "REST /fapi/v1/fundingRate");
    }
}
