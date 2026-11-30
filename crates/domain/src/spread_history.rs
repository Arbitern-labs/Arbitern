//! 双腿可执行价差历史的数据库无关值对象。
//!
//! 输入是明确监控或 active Hedging 的两腿身份、缩放比例和通过 TTL 门禁的完整 BBO，输出
//! 1 分钟基础桶、周期代表 BBO、关键点及有界查询结果；行情订阅、价差计算、聚合写入和
//! 数据库 schema 不属于本模块。

use crate::{MarketType, Venue};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// The smallest period represented by newly persisted spread history.
pub const SPREAD_HISTORY_BASE_PERIOD_NS: i64 = 60 * 1_000_000_000;
pub const SPREAD_HISTORY_RETENTION_NS: i64 = 30 * 24 * 60 * 60 * 1_000_000_000;

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpreadHistorySource {
    Opportunity,
    Hedging,
}

impl SpreadHistorySource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Opportunity => "opportunity",
            Self::Hedging => "hedging",
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpreadDirection {
    SellFirstBuySecond,
    BuyFirstSellSecond,
}

impl SpreadDirection {
    pub const ALL: [Self; 2] = [Self::SellFirstBuySecond, Self::BuyFirstSellSecond];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SellFirstBuySecond => "sell_first_buy_second",
            Self::BuyFirstSellSecond => "buy_first_sell_second",
        }
    }
}

#[derive(Debug, Clone, Eq, Hash, PartialEq, Deserialize, Serialize)]
pub struct SpreadHistoryLeg {
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
}

impl SpreadHistoryLeg {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.instrument.is_empty() && self.instrument.trim() == self.instrument
    }

    #[must_use]
    pub fn storage_key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.venue.as_str(),
            self.market_type.as_str(),
            self.instrument
        )
    }
}

/// Ordered A/B identity used to normalize every historical sample to the resource's current legs.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct SpreadHistoryOrientation {
    pub first: SpreadHistoryLeg,
    pub second: SpreadHistoryLeg,
    pub scale: Decimal,
}

impl SpreadHistoryOrientation {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.first.is_valid()
            && self.second.is_valid()
            && self.first != self.second
            && self.scale > Decimal::ZERO
    }

    #[must_use]
    pub fn combination_key(&self) -> String {
        format!(
            "{}|{}|{}",
            self.first.storage_key(),
            self.second.storage_key(),
            self.scale.normalize()
        )
    }

    #[must_use]
    pub fn reversed(&self) -> Self {
        Self {
            first: self.second.clone(),
            second: self.first.clone(),
            scale: self.scale,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SpreadHistoryOwner {
    pub source: SpreadHistorySource,
    pub owner_id: String,
    pub first: SpreadHistoryLeg,
    pub second: SpreadHistoryLeg,
    #[serde(with = "rust_decimal::serde::str")]
    pub scale: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub key_threshold_bps: Option<Decimal>,
}

impl SpreadHistoryOwner {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.owner_id.is_empty()
            && self.owner_id.trim() == self.owner_id
            && self.first.is_valid()
            && self.second.is_valid()
            && self.first != self.second
            && self.scale > Decimal::ZERO
            && self
                .key_threshold_bps
                .is_none_or(|threshold| threshold >= Decimal::ZERO)
    }

    #[must_use]
    pub fn combination_key(&self) -> String {
        self.orientation().combination_key()
    }

    #[must_use]
    pub fn orientation(&self) -> SpreadHistoryOrientation {
        SpreadHistoryOrientation {
            first: self.first.clone(),
            second: self.second.clone(),
            scale: self.scale,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SpreadBboSnapshot {
    #[serde(with = "rust_decimal::serde::str")]
    pub bid_price: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub bid_size: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub ask_price: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub ask_size: Decimal,
    pub source_at_ns: i64,
    pub received_at_ns: i64,
    pub source_sequence: Option<u64>,
}

impl SpreadBboSnapshot {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.bid_price > Decimal::ZERO
            && self.bid_size > Decimal::ZERO
            && self.ask_price >= self.bid_price
            && self.ask_size > Decimal::ZERO
            && self.source_at_ns >= 0
            // 交易所与本机时钟独立；负 timeliness 不代表无效报价，TTL 由接收时间判断。
            && self.received_at_ns >= 0
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SpreadHistorySample {
    pub combination_key: String,
    pub observed_at_ns: i64,
    pub first: SpreadBboSnapshot,
    pub second: SpreadBboSnapshot,
    #[serde(with = "rust_decimal::serde::str")]
    pub sell_first_buy_second_bps: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub buy_first_sell_second_bps: Decimal,
    #[serde(default)]
    pub key_directions: Vec<SpreadDirection>,
}

impl SpreadHistorySample {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.combination_key.is_empty()
            && self.observed_at_ns >= 0
            && self.first.is_valid()
            && self.second.is_valid()
            && self
                .key_directions
                .iter()
                .enumerate()
                .all(|(index, direction)| !self.key_directions[..index].contains(direction))
    }

    #[must_use]
    pub const fn spread(&self, direction: SpreadDirection) -> Decimal {
        match direction {
            SpreadDirection::SellFirstBuySecond => self.sell_first_buy_second_bps,
            SpreadDirection::BuyFirstSellSecond => self.buy_first_sell_second_bps,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SpreadHistoryBucket {
    pub direction: SpreadDirection,
    pub bucket_start_ns: i64,
    #[serde(with = "rust_decimal::serde::str")]
    pub open_bps: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub high_bps: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub low_bps: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub close_bps: Decimal,
    pub sample_count: u64,
}

/// One representative BBO for both legs in an aggregated history period.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SpreadHistoryPricePoint {
    pub bucket_start_ns: i64,
    pub first: SpreadBboSnapshot,
    pub second: SpreadBboSnapshot,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpreadKeyPointReason {
    ThresholdCrossing,
    RangeHigh,
    RangeLow,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SpreadHistoryKeyPoint {
    pub direction: SpreadDirection,
    pub reason: SpreadKeyPointReason,
    pub observed_at_ns: i64,
    #[serde(with = "rust_decimal::serde::str")]
    pub spread_bps: Decimal,
    pub first: SpreadBboSnapshot,
    pub second: SpreadBboSnapshot,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct SpreadHistoryQuery {
    pub source: SpreadHistorySource,
    pub owner_id: String,
    /// Current ordered legs. When present, old reverse-order samples are transformed into this
    /// orientation and unrelated historical combinations for the same stable ID are excluded.
    pub orientation: Option<SpreadHistoryOrientation>,
    pub from_ns: i64,
    pub to_ns: i64,
    pub period_ns: i64,
    /// Chart-only read: OHLC buckets without representative BBO price points or key points.
    /// Storage may answer it from lighter rollups because no snapshot is decoded.
    pub line_only: bool,
}

impl SpreadHistoryQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.owner_id.is_empty()
            && self.owner_id.trim() == self.owner_id
            && self
                .orientation
                .as_ref()
                .is_none_or(SpreadHistoryOrientation::is_valid)
            && self.from_ns >= 0
            && self.to_ns > self.from_ns
            && self.to_ns - self.from_ns <= SPREAD_HISTORY_RETENTION_NS
            && self.period_ns >= SPREAD_HISTORY_BASE_PERIOD_NS
            && self.period_ns % SPREAD_HISTORY_BASE_PERIOD_NS == 0
            && self.period_ns <= 24 * 60 * 60 * 1_000_000_000
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SpreadHistory {
    pub buckets: Vec<SpreadHistoryBucket>,
    pub price_points: Vec<SpreadHistoryPricePoint>,
    pub key_points: Vec<SpreadHistoryKeyPoint>,
}
