//! 统一订单方向、仓位方向、时效、客户端订单号与提交/确认/状态模型。
//!
//! 本模块接收与交易所无关的下单字段并执行值对象级校验，输出 Adapter 和 Engine 共享的订单契约；
//! 交易规则准备、签名传输、重试确认、仓位规划和订单持久化不属于本模块。

use crate::{MarketType, Venue};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    Buy,
    Sell,
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionSide {
    OneWay,
    Long,
    Short,
}

/// Normalized order intent. Quantities are always base units; adapters convert cash market buys
/// to their native quote-unit amount where required.
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    #[default]
    Limit,
    Market,
}

impl OrderType {
    /// A quote-budget market buy has an estimated base quantity. Its authoritative base fill
    /// may exceed that estimate; base-unit orders retain their submitted quantity ceiling.
    #[must_use]
    pub fn accepts_filled_quantity(
        self,
        quantity: Decimal,
        quote_quantity: Option<Decimal>,
        filled: Decimal,
    ) -> bool {
        filled >= Decimal::ZERO
            && (filled <= quantity || self == Self::Market && quote_quantity.is_some())
    }
}

/// Time in force for native limit orders. Market adapters apply their product's market semantics.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeInForce {
    Gtc,
    Ioc,
    Fok,
    PostOnly,
}

/// Executable BBO and its receive-time validity window; prices never come from account cost.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExecutionQuote {
    pub best_bid: Decimal,
    pub best_ask: Decimal,
    pub observed_at_ns: i64,
    pub valid_until_ns: i64,
}

/// Caller-supplied idempotency key for one order submission.
#[derive(Clone, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct ClientOrderId(String);

impl ClientOrderId {
    /// Creates a client order identifier in the shared transport character set.
    /// Adapters enforce stricter native limits; this also permits reading existing external IDs.
    ///
    /// # Errors
    ///
    /// Returns [`ClientOrderIdError`] when the value is empty, longer than 32 bytes, or
    /// contains characters outside the portable ASCII subset.
    pub fn new(value: impl Into<String>) -> Result<Self, ClientOrderIdError> {
        let value = value.into();
        if value.is_empty() || value.len() > 32 {
            return Err(ClientOrderIdError::InvalidLength(value.len()));
        }
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(ClientOrderIdError::InvalidCharacter);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ClientOrderId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ClientOrderId")
            .field(&self.0)
            .finish()
    }
}

impl fmt::Display for ClientOrderId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, Error, Eq, PartialEq)]
pub enum ClientOrderIdError {
    #[error("client order id must contain 1..=32 ASCII characters, got {0}")]
    InvalidLength(usize),
    #[error("client order id may contain only ASCII letters, digits, '-' and '_'")]
    InvalidCharacter,
}

/// Venue-neutral command accepted by the execution port.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SubmitOrder {
    #[serde(default)]
    pub order_type: OrderType,
    /// Explicit quote budget for a market buy on products requiring quote-unit submission.
    /// None keeps normalized base quantity; only adapters with quote-unit buys consume this.
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub quote_quantity: Option<Decimal>,
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
    pub side: OrderSide,
    pub position_side: PositionSide,
    pub quantity: Decimal,
    /// Limit for Limit orders; executable BBO reference for Market conversion and preflight.
    /// Market adapters must never send this as a native limit unless the venue simulates markets.
    pub limit_price: Decimal,
    pub time_in_force: TimeInForce,
    pub reduce_only: bool,
    pub client_order_id: ClientOrderId,
}

/// Venue-neutral input for a product-specific preflight.
///
/// Leverage is an explicit operator preference, never a multiplier of the submitted quantity.
/// A missing preference preserves existing exchange settings for legacy strategies. Current and
/// projected quantities are non-negative magnitudes; the Adapter does not compute pair targets.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct PrepareOrder {
    pub order: SubmitOrder,
    #[serde(with = "rust_decimal::serde::str")]
    pub current_quantity: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub leverage: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub quantity_step: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub min_quantity: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub min_notional: Option<Decimal>,
}

impl PrepareOrder {
    /// Validates order fields and the optional leverage before any private request.
    ///
    /// # Errors
    /// Returns a field validation error; venue-specific leverage limits remain the Adapter's job.
    pub fn validate(&self) -> Result<(), SubmitOrderError> {
        self.order.validate()?;
        if !self.leverage.is_none_or(valid_leverage) {
            return Err(SubmitOrderError::InvalidLeverage);
        }
        Ok(())
    }

    #[must_use]
    pub fn signed_delta(&self) -> Decimal {
        match (self.order.position_side, self.order.side) {
            (PositionSide::Long, OrderSide::Buy) | (PositionSide::Short, OrderSide::Sell) => {
                self.order.quantity
            }
            (PositionSide::Long, OrderSide::Sell) | (PositionSide::Short, OrderSide::Buy) => {
                -self.order.quantity
            }
            (PositionSide::OneWay, _) if self.order.reduce_only => -self.order.quantity,
            (PositionSide::OneWay, _) => self.order.quantity,
        }
    }

    #[must_use]
    pub fn projected_quantity(&self) -> Decimal {
        self.current_quantity + self.signed_delta()
    }

    #[must_use]
    pub fn projected_notional(&self) -> Decimal {
        self.projected_quantity().abs() * self.order.limit_price
    }
}

pub(crate) fn valid_leverage(value: Decimal) -> bool {
    value >= Decimal::ONE && value <= Decimal::from(u32::MAX)
}

/// Exchange-reported range for a contract's manually configurable leverage.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
pub struct LeverageLimits {
    #[serde(with = "rust_decimal::serde::str")]
    pub min: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub max: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub step: Decimal,
}

impl LeverageLimits {
    #[must_use]
    pub fn is_valid(self) -> bool {
        valid_leverage(self.min)
            && valid_leverage(self.max)
            && self.max >= self.min
            && self.step > Decimal::ZERO
    }

    #[must_use]
    pub fn contains(self, value: Decimal) -> bool {
        self.is_valid()
            && value >= self.min
            && value <= self.max
            && ((value - self.min) % self.step).is_zero()
    }
}

impl SubmitOrder {
    /// Validates the venue-neutral invariants before an Adapter builds a request.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitOrderError`] when the instrument is blank or a quantity/price is not
    /// strictly positive.
    pub fn validate(&self) -> Result<(), SubmitOrderError> {
        if self.instrument.trim().is_empty() {
            return Err(SubmitOrderError::EmptyInstrument);
        }
        if self.quantity <= Decimal::ZERO {
            return Err(SubmitOrderError::NonPositiveQuantity);
        }
        if self.quote_quantity.is_some_and(|quote| {
            quote <= Decimal::ZERO
                || self.order_type != OrderType::Market
                || self.side != OrderSide::Buy
        }) {
            return Err(SubmitOrderError::InvalidQuoteQuantity);
        }
        if self.limit_price <= Decimal::ZERO {
            return Err(SubmitOrderError::NonPositiveLimitPrice);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Error, Eq, PartialEq)]
pub enum SubmitOrderError {
    #[error("instrument must not be empty")]
    EmptyInstrument,
    #[error("quantity must be positive")]
    NonPositiveQuantity,
    #[error("quote quantity must be positive and is only valid for market buys")]
    InvalidQuoteQuantity,
    #[error("limit or market reference price must be positive")]
    NonPositiveLimitPrice,
    #[error("leverage must be at least 1 and within the supported range")]
    InvalidLeverage,
}

/// Normalized venue acknowledgement. Accepted does not mean filled.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OrderAcknowledgement {
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
    pub venue_order_id: String,
    pub client_order_id: ClientOrderId,
    pub immediately_filled: Decimal,
}

/// Stable locator used to recover, inspect or cancel an order after submission.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OrderLocator {
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
    /// Preferred after acknowledgement; some venues cannot recover an order by client id alone.
    pub venue_order_id: Option<String>,
    pub client_order_id: ClientOrderId,
}

impl OrderLocator {
    /// Locates an existing exchange order without inventing a submission identity. Native order
    /// ids are mandatory; the local placeholder is used only when an external client id is absent
    /// or not portable. Query/cancel implementations must prefer the native id in this case.
    #[must_use]
    pub fn existing(
        venue: Venue,
        market_type: MarketType,
        instrument: impl Into<String>,
        venue_order_id: impl Into<String>,
        client_order_id: Option<&str>,
    ) -> Option<Self> {
        let instrument = instrument.into();
        let venue_order_id = venue_order_id.into();
        if instrument.trim().is_empty() || venue_order_id.trim().is_empty() {
            return None;
        }
        Some(Self {
            venue,
            market_type,
            instrument,
            venue_order_id: Some(venue_order_id),
            client_order_id: client_order_id
                .and_then(|value| ClientOrderId::new(value).ok())
                .unwrap_or_else(|| ClientOrderId("operator-existing".into())),
        })
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    Pending,
    Open,
    PartiallyFilled,
    Filled,
    Cancelled,
    Rejected,
    Expired,
}

impl OrderStatus {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Filled | Self::Cancelled | Self::Rejected | Self::Expired
        )
    }
}

/// Venue-authoritative order state returned by query/cancel recovery ports.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OrderState {
    pub locator: OrderLocator,
    pub venue_order_id: Option<String>,
    pub status: OrderStatus,
    #[serde(with = "rust_decimal::serde::str")]
    pub requested_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub filled_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub average_fill_price: Option<Decimal>,
    pub source_version: Option<u64>,
    pub observed_at_ns: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_order_id_rejects_values_that_are_not_portable() {
        assert!(ClientOrderId::new("arb_20260817-01").is_ok());
        assert_eq!(
            ClientOrderId::new("contains:colon").unwrap_err(),
            ClientOrderIdError::InvalidCharacter
        );
    }

    #[test]
    fn exchange_leverage_limits_enforce_range_and_decimal_step() {
        let limits = LeverageLimits {
            min: Decimal::ONE,
            max: Decimal::from(25),
            step: Decimal::new(1, 2),
        };
        for value in [Decimal::ONE, Decimal::new(125, 2), Decimal::from(25)] {
            assert!(limits.contains(value));
        }
        for value in [Decimal::ZERO, Decimal::from(50), Decimal::new(1005, 3)] {
            assert!(!limits.contains(value));
        }
        assert!(
            !LeverageLimits {
                step: Decimal::ZERO,
                ..limits
            }
            .contains(Decimal::ONE)
        );
    }

    #[test]
    fn prepare_order_uses_directional_position_magnitude() {
        let prepare = PrepareOrder {
            order: SubmitOrder {
                order_type: crate::OrderType::Limit,
                quote_quantity: None,
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                side: OrderSide::Sell,
                position_side: PositionSide::Short,
                quantity: Decimal::from(2_u32),
                limit_price: Decimal::from(100_u32),
                time_in_force: TimeInForce::Ioc,
                reduce_only: false,
                client_order_id: ClientOrderId::new("prepare-1").unwrap(),
            },
            current_quantity: Decimal::ONE,
            leverage: Some(Decimal::from(25)),
            quantity_step: Some(Decimal::ONE),
            min_quantity: Some(Decimal::ONE),
            min_notional: Some(Decimal::from(5_u32)),
        };

        assert_eq!(prepare.signed_delta(), Decimal::from(2_u32));
        assert_eq!(prepare.projected_quantity(), Decimal::from(3_u32));
        assert_eq!(prepare.projected_notional(), Decimal::from(300_u32));

        let mut order = prepare.order;
        order.quote_quantity = Some(Decimal::from(200));
        assert_eq!(
            order.validate(),
            Err(SubmitOrderError::InvalidQuoteQuantity)
        );
        order.order_type = OrderType::Market;
        assert_eq!(
            order.validate(),
            Err(SubmitOrderError::InvalidQuoteQuantity)
        );
        order.side = OrderSide::Buy;
        assert!(order.validate().is_ok());
        order.quote_quantity = Some(Decimal::ZERO);
        assert_eq!(
            order.validate(),
            Err(SubmitOrderError::InvalidQuoteQuantity)
        );
        assert!(OrderType::Market.accepts_filled_quantity(
            Decimal::ONE,
            Some(Decimal::from(100)),
            Decimal::new(101, 2)
        ));
        assert!(!OrderType::Limit.accepts_filled_quantity(
            Decimal::ONE,
            None,
            Decimal::new(101, 2)
        ));
        assert!(!OrderType::Market.accepts_filled_quantity(
            Decimal::ONE,
            Some(Decimal::from(100)),
            -Decimal::ONE
        ));
    }
}
