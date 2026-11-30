//! 统一实时行情频道、Tick 类型、稳定 `PairId` 与定长 `MarketFrame` 进程内模型。
//!
//! 输入是 Adapter 已校验的精确十进制行情字段与纳秒时间，输出带固定布局和 schema 版本的原子帧；
//! 交易所协议解析、队列投递、最新值存储、TTL 判断、历史行情和网络 wire format 不属于本模块。

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MARKET_FRAME_SCHEMA_VERSION: u16 = 1;
pub const MARKET_FRAME_SIZE: usize = 192;
pub const MARKET_FRAME_ALIGNMENT: usize = 64;
pub const MARKET_FRAME_VALUE_CAPACITY: usize = 4;
pub const TICK_TYPE_COUNT: usize = 19;

const FLAG_SOURCE_SEQUENCE_PRESENT: u8 = 1;
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketChannel {
    BestBidAsk,
    Trades,
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Deserialize, Serialize)]
#[repr(u8)]
#[serde(rename_all = "kebab-case")]
/// Public market-value categories. Numeric discriminants are part of the binary frame contract.
pub enum TickType {
    LastPrice = 0,
    AskPrice = 1,
    AskSize = 2,
    BidPrice = 3,
    BidSize = 4,
    MarkPrice = 5,
    IndexPrice = 6,
    PremiumIndex = 7,
    BaseVolume = 8,
    QuoteVolume = 9,
    BaseOpenInterest = 10,
    QuoteOpenInterest = 11,
    SettleInterval = 12,
    SettleTimeNext = 13,
    FundingRateNext = 14,
    FundingRateUpper = 15,
    FundingRateLower = 16,
    InterestBaseRateNext = 17,
    InterestQuoteRateNext = 18,
}

impl TickType {
    /// Fast price/rate fields; the remaining auxiliary fields use the slower polling cadence.
    #[must_use]
    pub const fn is_price(self) -> bool {
        matches!(
            self,
            Self::LastPrice
                | Self::AskPrice
                | Self::AskSize
                | Self::BidPrice
                | Self::BidSize
                | Self::MarkPrice
                | Self::IndexPrice
                | Self::PremiumIndex
                | Self::FundingRateNext
        )
    }

    #[must_use]
    pub const fn as_index(self) -> usize {
        self as usize
    }
}

/// Stable numeric identity for one venue/market/instrument tuple on the realtime hot path.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[repr(transparent)]
#[serde(transparent)]
pub struct PairId(pub u64);

impl PairId {
    #[must_use]
    pub fn from_parts(venue: &str, market_type: &str, instrument: &str) -> Self {
        let mut hash = FNV_OFFSET_BASIS;
        for part in [
            venue.as_bytes(),
            market_type.as_bytes(),
            instrument.as_bytes(),
        ] {
            for byte in part {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(FNV_PRIME);
            }
            hash ^= 0xff;
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        Self(hash)
    }
}

/// One fixed-width decimal value inside a [`MarketFrame`].
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[repr(C)]
pub struct TickValue {
    mantissa: i128,
    pub kind: TickType,
    scale: u8,
    flags: u16,
    reserved: [u8; 12],
}

impl TickValue {
    const EMPTY: Self = Self {
        mantissa: 0,
        kind: TickType::LastPrice,
        scale: 0,
        flags: 0,
        reserved: [0; 12],
    };

    fn new(kind: TickType, value: Decimal) -> Result<Self, MarketFrameError> {
        let scale = u8::try_from(value.scale())
            .map_err(|_| MarketFrameError::ScaleOutOfRange(value.scale()))?;
        Ok(Self {
            mantissa: value.mantissa(),
            kind,
            scale,
            flags: 0,
            reserved: [0; 12],
        })
    }

    #[must_use]
    pub fn value(self) -> Decimal {
        Decimal::from_i128_with_scale(self.mantissa, u32::from(self.scale))
    }

    #[must_use]
    pub const fn scale(self) -> u8 {
        self.scale
    }

    #[must_use]
    pub const fn mantissa(self) -> i128 {
        self.mantissa
    }
}

/// Fixed-size realtime market message. All timestamps and durations use nanoseconds.
///
/// Only the first `value_count` entries are valid. The whole frame is the atomic update boundary.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[repr(C, align(64))]
pub struct MarketFrame {
    pub pair_id: PairId,
    source_sequence: u64,
    pub time_ns: i64,
    pub timeliness_ns: i64,
    pub schema_version: u16,
    value_count: u8,
    flags: u8,
    reserved: [u8; 12],
    values: [TickValue; MARKET_FRAME_VALUE_CAPACITY],
    tail_reserved: [u8; 16],
}

// A layout change is a contract change and must fail compilation until the schema/docs are revised.
const _: [(); 32] = [(); std::mem::size_of::<TickValue>()];
const _: [(); MARKET_FRAME_SIZE] = [(); std::mem::size_of::<MarketFrame>()];
const _: [(); MARKET_FRAME_ALIGNMENT] = [(); std::mem::align_of::<MarketFrame>()];

impl MarketFrame {
    /// Builds one normalized realtime frame.
    ///
    /// # Errors
    ///
    /// Returns an error when the frame is empty, contains more than four values, repeats a
    /// [`TickType`], or contains a decimal scale that does not fit the fixed field.
    pub fn new<const N: usize>(
        pair_id: PairId,
        source_sequence: Option<u64>,
        time_ns: i64,
        timeliness_ns: i64,
        values: [(TickType, Decimal); N],
    ) -> Result<Self, MarketFrameError> {
        if N == 0 || N > MARKET_FRAME_VALUE_CAPACITY {
            return Err(MarketFrameError::InvalidValueCount(N));
        }

        let mut encoded = [TickValue::EMPTY; MARKET_FRAME_VALUE_CAPACITY];
        for (index, (kind, value)) in values.into_iter().enumerate() {
            if encoded[..index]
                .iter()
                .any(|existing| existing.kind == kind)
            {
                return Err(MarketFrameError::DuplicateTickType(kind));
            }
            encoded[index] = TickValue::new(kind, value)?;
        }

        Ok(Self {
            pair_id,
            source_sequence: source_sequence.unwrap_or_default(),
            time_ns,
            timeliness_ns,
            schema_version: MARKET_FRAME_SCHEMA_VERSION,
            value_count: u8::try_from(N).map_err(|_| MarketFrameError::InvalidValueCount(N))?,
            flags: if source_sequence.is_some() {
                FLAG_SOURCE_SEQUENCE_PRESENT
            } else {
                0
            },
            reserved: [0; 12],
            values: encoded,
            tail_reserved: [0; 16],
        })
    }

    #[must_use]
    pub const fn source_sequence(self) -> Option<u64> {
        if self.flags & FLAG_SOURCE_SEQUENCE_PRESENT == 0 {
            None
        } else {
            Some(self.source_sequence)
        }
    }

    #[must_use]
    pub fn values(&self) -> &[TickValue] {
        &self.values[..usize::from(self.value_count)]
    }

    #[must_use]
    pub const fn value_count(self) -> u8 {
        self.value_count
    }

    /// Retains only values accepted by `predicate` while preserving the frame identity and
    /// timestamp. Returns `None` when no value remains.
    #[must_use]
    pub fn filter_values(self, mut predicate: impl FnMut(TickType) -> bool) -> Option<Self> {
        let mut filtered = self;
        let mut values = [TickValue::EMPTY; MARKET_FRAME_VALUE_CAPACITY];
        let mut value_count = 0_usize;
        for value in self.values().iter().copied() {
            if predicate(value.kind) {
                values[value_count] = value;
                value_count += 1;
            }
        }
        if value_count == 0 {
            return None;
        }
        filtered.values = values;
        filtered.value_count = u8::try_from(value_count).ok()?;
        Some(filtered)
    }

    /// Rebinds a normalized frame to another catalog identity without changing its source
    /// timestamp, sequence, atomic value grouping, or decimal representation.
    ///
    /// Gate `CrossEx` uses this for `arbitern`'s verified upstream-ticker routing: the external protocol
    /// declares that one upstream market value is also the value of a `CrossEx` instrument.
    #[must_use]
    pub const fn with_pair_id(mut self, pair_id: PairId) -> Self {
        self.pair_id = pair_id;
        self
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum MarketFrameError {
    #[error(
        "market frame must contain between 1 and {MARKET_FRAME_VALUE_CAPACITY} values, got {0}"
    )]
    InvalidValueCount(usize),
    #[error("market frame contains duplicate tick type {0:?}")]
    DuplicateTickType(TickType),
    #[error("decimal scale does not fit the fixed binary field: {0}")]
    ScaleOutOfRange(u32),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    #[test]
    fn market_frame_has_a_stable_fixed_size() {
        assert_eq!(size_of::<TickValue>(), 32);
        assert_eq!(std::mem::offset_of!(TickValue, kind), 16);
        assert_eq!(std::mem::offset_of!(TickValue, reserved), 20);
        assert_eq!(size_of::<MarketFrame>(), MARKET_FRAME_SIZE);
        assert_eq!(align_of::<MarketFrame>(), MARKET_FRAME_ALIGNMENT);
        assert_eq!(std::mem::offset_of!(MarketFrame, values), 48);
        assert_eq!(std::mem::offset_of!(MarketFrame, tail_reserved), 176);
    }

    #[test]
    fn keeps_bbo_values_in_one_atomic_frame() {
        let frame = MarketFrame::new(
            PairId(17),
            Some(400_900_217),
            1_568_014_460_891_000_000,
            9_000_000,
            [
                (TickType::BidPrice, Decimal::new(6_012_340, 2)),
                (TickType::BidSize, Decimal::new(25, 1)),
                (TickType::AskPrice, Decimal::new(6_012_350, 2)),
                (TickType::AskSize, Decimal::new(375, 2)),
            ],
        )
        .unwrap();

        assert_eq!(frame.value_count(), 4);
        assert_eq!(frame.source_sequence(), Some(400_900_217));
        assert_eq!(frame.values()[0].kind, TickType::BidPrice);
        assert_eq!(frame.values()[0].value(), Decimal::new(6_012_340, 2));
        assert_eq!(frame.values()[3].kind, TickType::AskSize);
        assert_eq!(frame.values()[3].value(), Decimal::new(375, 2));
    }

    #[test]
    fn rejects_empty_frames_and_duplicate_tick_types() {
        let empty = MarketFrame::new(PairId(17), None, 1, 0, []);
        assert_eq!(empty.unwrap_err(), MarketFrameError::InvalidValueCount(0));

        let duplicate = MarketFrame::new(
            PairId(17),
            None,
            1,
            0,
            [
                (TickType::LastPrice, Decimal::new(60_000, 0)),
                (TickType::LastPrice, Decimal::new(60_001, 0)),
            ],
        );
        assert_eq!(
            duplicate.unwrap_err(),
            MarketFrameError::DuplicateTickType(TickType::LastPrice)
        );
    }

    #[test]
    fn filters_values_without_changing_frame_identity_or_time() {
        let frame = MarketFrame::new(
            PairId(17),
            Some(9),
            100,
            4,
            [
                (TickType::LastPrice, Decimal::new(10, 0)),
                (TickType::BaseVolume, Decimal::new(20, 0)),
            ],
        )
        .unwrap();

        let filtered = frame
            .filter_values(|kind| kind == TickType::LastPrice)
            .unwrap();
        assert_eq!(filtered.pair_id, frame.pair_id);
        assert_eq!(filtered.source_sequence(), frame.source_sequence());
        assert_eq!(filtered.time_ns, frame.time_ns);
        assert_eq!(filtered.timeliness_ns, frame.timeliness_ns);
        assert_eq!(filtered.values().len(), 1);
        assert_eq!(filtered.values()[0].kind, TickType::LastPrice);
        assert!(
            frame
                .filter_values(|kind| kind == TickType::QuoteVolume)
                .is_none()
        );
    }

    #[test]
    fn pair_id_is_stable_and_market_specific() {
        let first = PairId::from_parts("binance", "spot", "BTCUSDT");
        let second = PairId::from_parts("binance", "spot", "BTCUSDT");
        let futures = PairId::from_parts("binance", "usdm_futures", "BTCUSDT");
        assert_eq!(first, second);
        assert_ne!(first, futures);
    }

    #[test]
    fn serializes_all_public_tick_types() {
        let cases = [
            (TickType::LastPrice, "last-price"),
            (TickType::AskPrice, "ask-price"),
            (TickType::AskSize, "ask-size"),
            (TickType::BidPrice, "bid-price"),
            (TickType::BidSize, "bid-size"),
            (TickType::MarkPrice, "mark-price"),
            (TickType::IndexPrice, "index-price"),
            (TickType::PremiumIndex, "premium-index"),
            (TickType::BaseVolume, "base-volume"),
            (TickType::QuoteVolume, "quote-volume"),
            (TickType::BaseOpenInterest, "base-open-interest"),
            (TickType::QuoteOpenInterest, "quote-open-interest"),
            (TickType::SettleInterval, "settle-interval"),
            (TickType::SettleTimeNext, "settle-time-next"),
            (TickType::FundingRateNext, "funding-rate-next"),
            (TickType::FundingRateUpper, "funding-rate-upper"),
            (TickType::FundingRateLower, "funding-rate-lower"),
            (TickType::InterestBaseRateNext, "interest-base-rate-next"),
            (TickType::InterestQuoteRateNext, "interest-quote-rate-next"),
        ];

        for (tick_type, expected) in cases {
            assert_eq!(serde_json::to_value(tick_type).unwrap(), expected);
        }
    }

    #[test]
    fn rekeys_without_changing_frame_payload() {
        let frame = MarketFrame::new(
            PairId(17),
            Some(9),
            11,
            2,
            [(TickType::LastPrice, Decimal::ONE)],
        )
        .unwrap();
        let rekeyed = frame.with_pair_id(PairId(23));
        assert_eq!(rekeyed.pair_id, PairId(23));
        assert_eq!(rekeyed.source_sequence(), Some(9));
        assert_eq!(rekeyed.values(), frame.values());
        assert_eq!(rekeyed.time_ns, frame.time_ns);
        assert_eq!(rekeyed.timeliness_ns, frame.timeliness_ns);
    }
}
