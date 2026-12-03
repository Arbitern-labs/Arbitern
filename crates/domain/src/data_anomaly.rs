//! Classifies invalid exchange fields and checks normalized realtime values before ingestion.
//!
//! Validation consumes normalized decimals and nanosecond timestamps. Wire decoding, storage,
//! account admission and operator event delivery belong to callers.

use crate::{MarketFrame, TickType};
use rust_decimal::Decimal;
use serde::Serialize;

const DAY_NS: i64 = 86_400_000_000_000;
/// Maximum absolute normalized funding rate accepted by market validation.
pub const FUNDING_LIMIT: Decimal = Decimal::from_parts(5, 0, 0, false, 2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataErrorKind {
    Missing,
    Unparseable,
    Implausible,
}

impl DataErrorKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Unparseable => "unparseable",
            Self::Implausible => "implausible",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{kind:?} exchange field {field}")]
pub struct DataParseError {
    pub field: &'static str,
    pub kind: DataErrorKind,
}

impl DataParseError {
    #[must_use]
    pub const fn missing(field: &'static str) -> Self {
        Self {
            field,
            kind: DataErrorKind::Missing,
        }
    }

    #[must_use]
    pub const fn unparseable(field: &'static str) -> Self {
        Self {
            field,
            kind: DataErrorKind::Unparseable,
        }
    }

    #[must_use]
    pub const fn implausible(field: &'static str) -> Self {
        Self {
            field,
            kind: DataErrorKind::Implausible,
        }
    }
}

/// Checks normalized values without allocating or modifying the original frame.
///
/// # Errors
/// Returns the first field that violates the ingest contract.
pub fn validate_market_frame(frame: &MarketFrame, now_ns: i64) -> Result<(), DataParseError> {
    if frame.time_ns > now_ns.saturating_add(DAY_NS) {
        return Err(DataParseError::implausible("timestamp"));
    }
    let mut bid = None;
    let mut ask = None;
    for tick in frame.values() {
        let value = tick.value();
        let invalid = match tick.kind {
            TickType::BidPrice => {
                bid = Some(value);
                (value <= Decimal::ZERO).then_some("bid_price")
            }
            TickType::AskPrice => {
                ask = Some(value);
                (value <= Decimal::ZERO).then_some("ask_price")
            }
            TickType::LastPrice | TickType::MarkPrice | TickType::IndexPrice => {
                (value <= Decimal::ZERO).then_some(match tick.kind {
                    TickType::LastPrice => "last_price",
                    TickType::MarkPrice => "mark_price",
                    _ => "index_price",
                })
            }
            TickType::BidSize
            | TickType::AskSize
            | TickType::BaseVolume
            | TickType::QuoteVolume
            | TickType::BaseOpenInterest
            | TickType::QuoteOpenInterest => (value < Decimal::ZERO).then_some("quantity"),
            TickType::FundingRateNext => (value.abs() > FUNDING_LIMIT).then_some("funding_rate"),
            TickType::SettleTimeNext => {
                let earliest = Decimal::from(now_ns.saturating_sub(DAY_NS));
                let latest = Decimal::from(now_ns.saturating_add(9 * DAY_NS));
                (value < earliest || value > latest).then_some("funding_time")
            }
            _ => None,
        };
        if let Some(field) = invalid {
            return Err(DataParseError::implausible(field));
        }
    }
    if bid.zip(ask).is_some_and(|(bid, ask)| bid > ask) {
        return Err(DataParseError::implausible("bid_ask"));
    }
    Ok(())
}

/// Checks required normalized trading rules supplied by the venue.
///
/// # Errors
/// Returns the first invalid or missing field.
pub fn validate_instrument(metadata: &crate::InstrumentMetadata) -> Result<(), DataParseError> {
    use crate::{MarketType, Venue};
    if metadata.status.trim().is_empty() {
        return Err(DataParseError::missing("status"));
    }
    let positive = |field, value: Option<Decimal>| {
        let value = value.ok_or_else(|| DataParseError::missing(field))?;
        if value <= Decimal::ZERO {
            return Err(DataParseError::implausible(field));
        }
        Ok(())
    };
    positive("price_tick", metadata.price_tick)?;
    positive("quantity_step", metadata.quantity_step)?;
    if (metadata.venue, metadata.market_type) == (Venue::Okx, MarketType::Swap)
        || metadata.contract_multiplier.is_some()
    {
        positive("contract_multiplier", metadata.contract_multiplier)?;
    }
    if metadata.venue == Venue::Binance {
        if metadata.min_notional.is_none() {
            return Err(DataParseError::missing("min_notional"));
        }
        if metadata.market_type != MarketType::Stock && metadata.min_quantity.is_none() {
            return Err(DataParseError::missing("min_quantity"));
        }
    }
    for (field, value) in [
        ("min_notional", metadata.min_notional),
        ("min_quantity", metadata.min_quantity),
        ("max_market_quantity", metadata.max_market_quantity),
    ] {
        if value.is_some_and(|value| value < Decimal::ZERO) {
            return Err(DataParseError::implausible(field));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PairId;

    #[test]
    fn rejects_crossed_and_nonpositive_prices_before_ingest() {
        let now = 1_700_000_000_000_000_000;
        for (bid, ask, field) in [(2, 1, "bid_ask"), (0, 1, "bid_price")] {
            let frame = MarketFrame::new(
                PairId(1),
                None,
                now,
                0,
                [
                    (TickType::BidPrice, Decimal::from(bid)),
                    (TickType::AskPrice, Decimal::from(ask)),
                ],
            )
            .unwrap();
            assert_eq!(
                validate_market_frame(&frame, now),
                Err(DataParseError::implausible(field))
            );
        }
    }

    #[test]
    fn rejects_outlying_funding_and_future_source_time() {
        let now = 1_700_000_000_000_000_000;
        let funding = MarketFrame::new(
            PairId(1),
            None,
            now,
            0,
            [(TickType::FundingRateNext, Decimal::new(-51, 3))],
        )
        .unwrap();
        assert_eq!(
            validate_market_frame(&funding, now),
            Err(DataParseError::implausible("funding_rate"))
        );
        let future = MarketFrame::new(
            PairId(1),
            None,
            now + DAY_NS + 1,
            0,
            [(TickType::LastPrice, Decimal::ONE)],
        )
        .unwrap();
        assert_eq!(
            validate_market_frame(&future, now),
            Err(DataParseError::implausible("timestamp"))
        );
        let funding_time = MarketFrame::new(
            PairId(1),
            None,
            now,
            0,
            [(
                TickType::SettleTimeNext,
                Decimal::from(now + 9 * DAY_NS + 1),
            )],
        )
        .unwrap();
        assert_eq!(
            validate_market_frame(&funding_time, now),
            Err(DataParseError::implausible("funding_time"))
        );
    }
}
