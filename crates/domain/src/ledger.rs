//! 不可变交易账本的统一事实、事件包络、自然键与审计值对象。
//!
//! 本模块接收已归一化的订单、成交、费用、资金费及余额调整数据，输出可持久化的领域事实；事实
//! 采集、去重写入、历史补拉、重放、Episode 投影和数据库实现不属于本模块。

use crate::{
    AccountOrderCause, AccountOrderUpdate, AccountPosition, AccountScope, ClientOrderId,
    FundingPayment, MarketType, OrderAcknowledgement, OrderSide, OrderState, OrderStatus,
    PositionSide, SubmitOrder, TimeInForce, TradeFill,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Stable classification stored next to every immutable ledger payload.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerFactKind {
    OrderIntent,
    OrderRequest,
    ExchangeAcknowledgement,
    OrderState,
    Fill,
    Fee,
    Funding,
    FundingAllocation,
    ForcedFillAllocation,
    BorrowRepay,
    Interest,
    BalanceAdjustment,
    PositionSnapshot,
    StrategyPositionReset,
}

impl LedgerFactKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OrderIntent => "order_intent",
            Self::OrderRequest => "order_request",
            Self::ExchangeAcknowledgement => "exchange_acknowledgement",
            Self::OrderState => "order_state",
            Self::Fill => "fill",
            Self::Fee => "fee",
            Self::Funding => "funding",
            Self::FundingAllocation => "funding_allocation",
            Self::ForcedFillAllocation => "forced_fill_allocation",
            Self::BorrowRepay => "borrow_repay",
            Self::Interest => "interest",
            Self::BalanceAdjustment => "balance_adjustment",
            Self::PositionSnapshot => "position_snapshot",
            Self::StrategyPositionReset => "strategy_position_reset",
        }
    }
}

/// Strategy decision captured before an exchange request is attempted.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OrderIntentFact {
    #[serde(default)]
    pub order_type: crate::OrderType,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub quote_quantity: Option<Decimal>,
    pub account: AccountScope,
    pub intent_id: String,
    pub strategy_id: Option<String>,
    /// Immutable card attribution; absent on legacy or external orders.
    #[serde(default)]
    pub ownership: Option<OrderOwnership>,
    pub market_type: MarketType,
    pub instrument: String,
    pub side: OrderSide,
    pub position_side: PositionSide,
    #[serde(with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub limit_price: Decimal,
    pub time_in_force: TimeInForce,
    pub reduce_only: bool,
    pub client_order_id: ClientOrderId,
}

/// Original card and trading legs captured before submitting either order.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OrderOwnership {
    #[serde(default)]
    pub transfer: Option<crate::CardTransferMode>,
    pub hedging: String,
    pub long: crate::HedgingLeg,
    pub short: crate::HedgingLeg,
    pub leg: crate::EpisodeLeg,
    pub opening: bool,
    #[serde(with = "rust_decimal::serde::str")]
    pub scale: Decimal,
    pub base_asset: String,
}

/// Immutable revision of a bill allocation; the latest revision projects its complete shares.
/// Shares plus the unallocated remainder always conserve the original exchange payment.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct FundingAllocationFact {
    #[serde(default)]
    pub revision: u64,
    pub payment: FundingPayment,
    pub shares: Vec<FundingShare>,
    #[serde(with = "rust_decimal::serde::str")]
    pub unallocated_amount: Decimal,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct FundingShare {
    pub hedging: String,
    pub leg: crate::EpisodeLeg,
    #[serde(with = "rust_decimal::serde::str")]
    pub amount: Decimal,
}

/// Attribution of an exchange-generated close; it is not a locally submitted order intent.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ForcedFillAllocationFact {
    pub fill: TradeFill,
    pub shares: Vec<ForcedFillShare>,
    #[serde(with = "rust_decimal::serde::str")]
    pub unallocated_quantity: Decimal,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct ForcedFillShare {
    pub ownership: OrderOwnership,
    #[serde(with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
}

impl ForcedFillAllocationFact {
    /// Project a validated share using the original fill identity and exact allocated quantity.
    #[must_use]
    pub fn attributed_fill(&self, share: &ForcedFillShare) -> TradeFill {
        let mut fill = self.fill.clone();
        fill.signed_quantity = if fill.signed_quantity.is_sign_negative() {
            -share.quantity
        } else {
            share.quantity
        };
        fill.fee = self
            .fill
            .fee
            .map(|fee| fee * share.quantity / self.fill.signed_quantity.abs());
        fill
    }
}

/// Exact normalized command handed to an exchange Adapter.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OrderRequestFact {
    pub account: AccountScope,
    pub request_id: String,
    pub attempt: u16,
    pub order: SubmitOrder,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct ExchangeAcknowledgementFact {
    pub account: AccountScope,
    pub acknowledgement: OrderAcknowledgement,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OrderStateFact {
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: String,
    pub venue_order_id: Option<String>,
    pub client_order_id: Option<String>,
    pub status: OrderStatus,
    #[serde(with = "rust_decimal::serde::str")]
    pub requested_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub filled_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub average_fill_price: Option<Decimal>,
    pub cause: Option<AccountOrderCause>,
    pub reason: Option<String>,
    pub source_version: Option<u64>,
}

impl OrderStateFact {
    #[must_use]
    pub fn from_recovery(account: AccountScope, state: OrderState) -> Self {
        let venue_order_id = state
            .venue_order_id
            .clone()
            .or_else(|| state.locator.venue_order_id.clone());
        Self {
            account,
            market_type: state.locator.market_type,
            instrument: state.locator.instrument,
            venue_order_id,
            client_order_id: Some(state.locator.client_order_id.to_string()),
            status: state.status,
            requested_quantity: state.requested_quantity,
            filled_quantity: state.filled_quantity,
            average_fill_price: state.average_fill_price,
            cause: None,
            reason: None,
            source_version: state.source_version,
        }
    }

    #[must_use]
    pub fn from_account_update(update: AccountOrderUpdate) -> Self {
        Self {
            account: update.key.account,
            market_type: update.key.market_type,
            instrument: update.key.instrument,
            venue_order_id: Some(update.key.venue_order_id),
            client_order_id: update.client_order_id,
            status: update.status,
            requested_quantity: update.requested_quantity,
            filled_quantity: update.filled_quantity,
            average_fill_price: update.average_fill_price,
            cause: Some(update.cause),
            reason: update.reason,
            source_version: update.source_version,
        }
    }
}

/// A fee is its own accounting line even when the upstream fill also carried fee fields.
/// The amount sign preserves the Adapter-normalized convention: costs are negative and rebates
/// are positive.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct FeeFact {
    pub account: AccountScope,
    pub fee_id: String,
    pub market_type: MarketType,
    pub instrument: String,
    pub venue_order_id: Option<String>,
    pub fill_id: Option<String>,
    pub asset: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub amount: Decimal,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BorrowRepayAction {
    Borrow,
    Repay,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct BorrowRepayFact {
    pub account: AccountScope,
    pub transaction_id: String,
    pub market_type: MarketType,
    pub asset: String,
    pub action: BorrowRepayAction,
    /// Positive magnitude borrowed or repaid. Direction is expressed by `action`.
    #[serde(with = "rust_decimal::serde::str")]
    pub amount: Decimal,
}

/// Accrued or settled interest. Positive values credit and negative values debit the account.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct InterestFact {
    pub account: AccountScope,
    pub interest_id: String,
    pub market_type: MarketType,
    pub asset: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub amount: Decimal,
}

/// Exchange-authoritative balance delta that is not represented by another fact type.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct BalanceAdjustmentFact {
    pub account: AccountScope,
    pub adjustment_id: String,
    pub market_type: MarketType,
    pub asset: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub amount: Decimal,
    pub reason: String,
}

/// Strategy card bookkeeping reset; it never claims the exchange position is zero or deletes fills.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct StrategyPositionResetFact {
    /// Explicit liquidation verified completion, allowing only sub-step spot dust; retire prior
    /// recovery identities without changing exchange balances.
    #[serde(default)]
    pub retire_orders: bool,
    #[serde(default, with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub price: Option<Decimal>,
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: String,
    pub hedging: String,
    pub leg: crate::EpisodeLeg,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum LedgerFact {
    OrderIntent(OrderIntentFact),
    OrderRequest(OrderRequestFact),
    ExchangeAcknowledgement(ExchangeAcknowledgementFact),
    OrderState(OrderStateFact),
    Fill(TradeFill),
    Fee(FeeFact),
    Funding(FundingPayment),
    FundingAllocation(FundingAllocationFact),
    ForcedFillAllocation(ForcedFillAllocationFact),
    BorrowRepay(BorrowRepayFact),
    Interest(InterestFact),
    BalanceAdjustment(BalanceAdjustmentFact),
    PositionSnapshot(AccountPosition),
    StrategyPositionReset(StrategyPositionResetFact),
}

impl LedgerFact {
    #[must_use]
    pub const fn kind(&self) -> LedgerFactKind {
        match self {
            Self::OrderIntent(_) => LedgerFactKind::OrderIntent,
            Self::OrderRequest(_) => LedgerFactKind::OrderRequest,
            Self::ExchangeAcknowledgement(_) => LedgerFactKind::ExchangeAcknowledgement,
            Self::OrderState(_) => LedgerFactKind::OrderState,
            Self::Fill(_) => LedgerFactKind::Fill,
            Self::Fee(_) => LedgerFactKind::Fee,
            Self::Funding(_) => LedgerFactKind::Funding,
            Self::FundingAllocation(_) => LedgerFactKind::FundingAllocation,
            Self::ForcedFillAllocation(_) => LedgerFactKind::ForcedFillAllocation,
            Self::BorrowRepay(_) => LedgerFactKind::BorrowRepay,
            Self::Interest(_) => LedgerFactKind::Interest,
            Self::BalanceAdjustment(_) => LedgerFactKind::BalanceAdjustment,
            Self::PositionSnapshot(_) => LedgerFactKind::PositionSnapshot,
            Self::StrategyPositionReset(_) => LedgerFactKind::StrategyPositionReset,
        }
    }

    #[must_use]
    pub fn account(&self) -> &AccountScope {
        match self {
            Self::OrderIntent(value) => &value.account,
            Self::OrderRequest(value) => &value.account,
            Self::ExchangeAcknowledgement(value) => &value.account,
            Self::OrderState(value) => &value.account,
            Self::Fill(value) => &value.account,
            Self::Fee(value) => &value.account,
            Self::Funding(value) => &value.account,
            Self::FundingAllocation(value) => &value.payment.account,
            Self::ForcedFillAllocation(value) => &value.fill.account,
            Self::BorrowRepay(value) => &value.account,
            Self::Interest(value) => &value.account,
            Self::BalanceAdjustment(value) => &value.account,
            Self::PositionSnapshot(value) => &value.key.account,
            Self::StrategyPositionReset(value) => &value.account,
        }
    }

    #[must_use]
    pub const fn market_type(&self) -> MarketType {
        match self {
            Self::OrderIntent(value) => value.market_type,
            Self::OrderRequest(value) => value.order.market_type,
            Self::ExchangeAcknowledgement(value) => value.acknowledgement.market_type,
            Self::OrderState(value) => value.market_type,
            Self::Fill(value) => value.market_type,
            Self::Fee(value) => value.market_type,
            Self::Funding(value) => value.market_type,
            Self::FundingAllocation(value) => value.payment.market_type,
            Self::ForcedFillAllocation(value) => value.fill.market_type,
            Self::BorrowRepay(value) => value.market_type,
            Self::Interest(value) => value.market_type,
            Self::BalanceAdjustment(value) => value.market_type,
            Self::PositionSnapshot(value) => value.key.market_type,
            Self::StrategyPositionReset(value) => value.market_type,
        }
    }

    #[must_use]
    pub fn instrument(&self) -> Option<&str> {
        match self {
            Self::OrderIntent(value) => Some(&value.instrument),
            Self::OrderRequest(value) => Some(&value.order.instrument),
            Self::ExchangeAcknowledgement(value) => Some(&value.acknowledgement.instrument),
            Self::OrderState(value) => Some(&value.instrument),
            Self::Fill(value) => Some(&value.instrument),
            Self::Fee(value) => Some(&value.instrument),
            Self::Funding(value) => Some(&value.instrument),
            Self::FundingAllocation(value) => Some(&value.payment.instrument),
            Self::ForcedFillAllocation(value) => Some(&value.fill.instrument),
            Self::BorrowRepay(_) | Self::Interest(_) | Self::BalanceAdjustment(_) => None,
            Self::PositionSnapshot(value) => Some(&value.key.instrument),
            Self::StrategyPositionReset(value) => Some(&value.instrument),
        }
    }

    #[must_use]
    pub fn venue_order_id(&self) -> Option<&str> {
        match self {
            Self::ExchangeAcknowledgement(value) => Some(&value.acknowledgement.venue_order_id),
            Self::OrderState(value) => value.venue_order_id.as_deref(),
            Self::Fill(value) => Some(&value.venue_order_id),
            Self::ForcedFillAllocation(value) => Some(&value.fill.venue_order_id),
            Self::Fee(value) => value.venue_order_id.as_deref(),
            _ => None,
        }
    }

    #[must_use]
    pub fn fill_id(&self) -> Option<&str> {
        match self {
            Self::Fill(value) => Some(&value.fill_id),
            Self::ForcedFillAllocation(value) => Some(&value.fill.fill_id),
            Self::Fee(value) => value.fill_id.as_deref(),
            _ => None,
        }
    }

    #[must_use]
    pub fn client_order_id(&self) -> Option<&str> {
        match self {
            Self::OrderIntent(value) => Some(value.client_order_id.as_str()),
            Self::OrderRequest(value) => Some(value.order.client_order_id.as_str()),
            Self::ExchangeAcknowledgement(value) => {
                Some(value.acknowledgement.client_order_id.as_str())
            }
            Self::OrderState(value) => value.client_order_id.as_deref(),
            Self::Fill(value) => value.client_order_id.as_deref(),
            _ => None,
        }
    }
}

/// One immutable append request. IDs and both timestamps are supplied by the caller so retries
/// and historical imports remain deterministic.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct LedgerEvent {
    pub event_id: String,
    pub occurred_at_ns: i64,
    pub recorded_at_ns: i64,
    pub source: String,
    pub fact: LedgerFact,
}

impl LedgerEvent {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.event_id.trim().is_empty()
            && !self.source.trim().is_empty()
            && !self.fact.account().account_id.trim().is_empty()
            && self.occurred_at_ns >= 0
            && self.recorded_at_ns >= 0
            && self
                .fact
                .instrument()
                .is_none_or(|instrument| !instrument.trim().is_empty())
            && self
                .fact
                .venue_order_id()
                .is_none_or(|order_id| !order_id.trim().is_empty())
            && self
                .fact
                .fill_id()
                .is_none_or(|fill_id| !fill_id.trim().is_empty())
            && match &self.fact {
                LedgerFact::OrderIntent(intent) => intent.ownership.as_ref().is_none_or(|owner| {
                    let leg = match owner.leg {
                        crate::EpisodeLeg::Long => &owner.long,
                        crate::EpisodeLeg::Short => &owner.short,
                    };
                    !owner.hedging.trim().is_empty()
                        && !owner.base_asset.trim().is_empty()
                        && owner.scale > Decimal::ZERO
                        && intent.quantity > Decimal::ZERO
                        && intent.limit_price > Decimal::ZERO
                        && leg.venue == intent.account.venue
                        && leg.account_id == intent.account.account_id
                        && leg.market_type == intent.market_type
                        && leg.instrument == intent.instrument
                        && (intent.side == OrderSide::Buy)
                            == (owner.opening == (owner.leg == crate::EpisodeLeg::Long))
                }),
                LedgerFact::FundingAllocation(allocation) => {
                    let mut identities = std::collections::HashSet::new();
                    !allocation.payment.payment_id.trim().is_empty()
                        && allocation.shares.iter().all(|share| {
                            !share.hedging.trim().is_empty()
                                && identities.insert((&share.hedging, share.leg))
                                && (share.amount.is_zero()
                                    || share.amount.is_sign_positive()
                                        == allocation.payment.amount.is_sign_positive())
                        })
                        && (allocation.unallocated_amount.is_zero()
                            || allocation.unallocated_amount.is_sign_positive()
                                == allocation.payment.amount.is_sign_positive())
                        && allocation
                            .shares
                            .iter()
                            .try_fold(allocation.unallocated_amount, |sum, share| {
                                sum.checked_add(share.amount)
                            })
                            == Some(allocation.payment.amount)
                }
                LedgerFact::ForcedFillAllocation(allocation) => {
                    let fill = &allocation.fill;
                    let mut identities = std::collections::HashSet::new();
                    matches!(
                        fill.cause,
                        AccountOrderCause::Liquidation | AccountOrderCause::AutoDeleveraging
                    ) && fill.price > Decimal::ZERO
                        && !fill.signed_quantity.is_zero()
                        && allocation.unallocated_quantity >= Decimal::ZERO
                        && allocation.shares.iter().all(|share| {
                            let owner = &share.ownership;
                            let leg = if owner.leg == crate::EpisodeLeg::Long {
                                &owner.long
                            } else {
                                &owner.short
                            };
                            !owner.hedging.trim().is_empty()
                                && !owner.opening
                                && owner.transfer.is_none()
                                && owner.scale > Decimal::ZERO
                                && share.quantity > Decimal::ZERO
                                && identities.insert((&owner.hedging, owner.leg))
                                && leg.venue == fill.account.venue
                                && leg.account_id == fill.account.account_id
                                && leg.market_type == fill.market_type
                                && leg.instrument == fill.instrument
                                && (fill.signed_quantity.is_sign_negative()
                                    == (owner.leg == crate::EpisodeLeg::Long))
                        })
                        && allocation
                            .shares
                            .iter()
                            .try_fold(allocation.unallocated_quantity, |sum, share| {
                                sum.checked_add(share.quantity)
                            })
                            == Some(fill.signed_quantity.abs())
                }
                _ => true,
            }
    }
}
