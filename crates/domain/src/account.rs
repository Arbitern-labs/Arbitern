//! 统一账户作用域、快照、仓位、余额、风险、成交与资金费等领域事实。
//!
//! 本模块接收 Adapter 已归一化的账户数据并提供可序列化的身份、查询和事件值对象；交易所协议、
//! 快照版本准入、内存收敛、执行编排与持久化不属于本模块。

use crate::{MarketType, OrderSide, OrderStatus, PositionSide, Venue};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Stable identity of one configured exchange account.
#[derive(Debug, Clone, Hash, Eq, PartialEq, Deserialize, Serialize)]
pub struct AccountScope {
    pub venue: Venue,
    pub account_id: String,
}

/// Identity of one independently reconciled position.
#[derive(Debug, Clone, Hash, Eq, PartialEq, Deserialize, Serialize)]
pub struct PositionKey {
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: String,
    pub side: PositionSide,
}

/// Venue-authoritative position state.
///
/// `quantity` is always a non-negative position magnitude. Explicit directional ledgers carry
/// `Long`/`Short` in [`PositionKey::side`]; a venue's one-way net ledger keeps `OneWay` and stores
/// its actual direction separately in [`Self::net_side`]. The configured Hedging role must not
/// overwrite that exchange fact. Adapters normalize native signed sizes with `with_net_quantity`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AccountPosition {
    pub key: PositionKey,
    /// Actual direction of a one-way net position: Buy = net long, Sell = net short.
    /// Cash balances and explicit Long/Short ledgers do not need a separate direction.
    #[serde(default)]
    pub net_side: Option<OrderSide>,
    #[serde(with = "rust_decimal::serde::str")]
    pub quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub entry_price: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub liquidation_price: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub leverage: Option<Decimal>,
    /// Independently timestamped native risk observations; sparse WS updates preserve other metrics.
    #[serde(default)]
    pub risk_metrics: Vec<crate::RiskMetric>,
    /// Exchange sequence/update id when the venue supplies a comparable value.
    pub source_version: Option<u64>,
    pub observed_at_ns: i64,
    pub source: String,
}

impl AccountPosition {
    /// Preserves a native net sign without making the position magnitude negative or changing
    /// its one-way exchange ledger identity.
    #[must_use]
    pub fn with_net_quantity(mut self, signed_quantity: Decimal) -> Self {
        self.quantity = signed_quantity.abs();
        self.net_side = (self.key.side == PositionSide::OneWay && !signed_quantity.is_zero())
            .then_some(if signed_quantity.is_sign_negative() {
                OrderSide::Sell
            } else {
                OrderSide::Buy
            });
        self
    }

    /// Checks a known net direction before a consumer treats the magnitude as a Hedging leg.
    /// Zero and legacy/cash facts without a net direction retain their existing semantics.
    #[must_use]
    pub fn matches_direction(&self, side: PositionSide) -> bool {
        self.quantity.is_zero()
            || self.key.side != PositionSide::OneWay
            || !matches!(
                (side, self.net_side),
                (PositionSide::Long, Some(OrderSide::Sell))
                    | (PositionSide::Short, Some(OrderSide::Buy))
            )
    }
}

#[derive(Debug, Clone, Hash, Eq, PartialEq, Deserialize, Serialize)]
pub struct BalanceKey {
    pub account: AccountScope,
    /// Wallet/product family whose available balance is being reported.
    pub market_type: MarketType,
    pub asset: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AccountBalance {
    pub key: BalanceKey,
    #[serde(with = "rust_decimal::serde::str")]
    pub total: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub available: Decimal,
    pub source_version: Option<u64>,
    pub observed_at_ns: i64,
    pub source: String,
}

/// Account-product liquidation risk exposed by the native exchange account model.
///
/// `liquidation_probability` is a legacy Formula compatibility signal clamped to `[0, 1]`, not a
/// statistical probability. Presentation uses unclamped, typed `risk_metrics` instead.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AccountRisk {
    pub account: AccountScope,
    pub market_type: MarketType,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub liquidation_probability: Option<Decimal>,
    /// Unclamped native account metrics, separate from the legacy Formula compatibility signal.
    #[serde(default)]
    pub risk_metrics: Vec<crate::RiskMetric>,
    pub source_version: Option<u64>,
    pub observed_at_ns: i64,
    pub source: String,
}

/// Builds the explicit per-product risk rows carried by one account snapshot.
pub fn account_risks(
    account: &AccountScope,
    markets: impl IntoIterator<Item = MarketType>,
    liquidation_probability: Option<Decimal>,
    observed_at_ns: i64,
    source: &str,
) -> Vec<AccountRisk> {
    markets
        .into_iter()
        .map(|market_type| AccountRisk {
            account: account.clone(),
            market_type,
            liquidation_probability,
            risk_metrics: Vec::new(),
            source_version: None,
            observed_at_ns,
            source: source.into(),
        })
        .collect()
}

/// `arbitern` `pL`: normalizes a direct exchange risk value to `[0, 1]`.
#[must_use]
pub fn clamp_probability(value: Option<Decimal>) -> Option<Decimal> {
    value.map(|value| value.clamp(Decimal::ZERO, Decimal::ONE))
}

/// `arbitern` `B3`: converts a native maintenance ratio into a normalized probability.
#[must_use]
pub fn reciprocal_probability(numerator: Decimal, denominator: Option<Decimal>) -> Option<Decimal> {
    let denominator = denominator?;
    if denominator.is_zero() {
        return None;
    }
    numerator
        .checked_div(denominator)
        .map(|value| value.clamp(Decimal::ZERO, Decimal::ONE))
}

/// Complete REST account view captured by one request/reconciliation pass.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AccountSnapshot {
    pub account: AccountScope,
    /// Exact instruments for which missing long/short/net positions may be cleared.
    pub covered_positions: Vec<AccountInstrumentKey>,
    /// Wallet families for which missing assets may be cleared.
    pub covered_balance_markets: Vec<MarketType>,
    pub positions: Vec<AccountPosition>,
    pub balances: Vec<AccountBalance>,
    /// Explicit account-risk results for product families covered by positions or balances.
    /// Position-only products do not need to declare wallet coverage to report risk.
    #[serde(default)]
    pub risks: Vec<AccountRisk>,
    pub observed_at_ns: i64,
    pub source: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AccountSnapshotRequest {
    pub account: AccountScope,
    pub instruments: Vec<AccountInstrument>,
}

#[derive(Debug, Clone, Hash, Eq, PartialEq, Deserialize, Serialize)]
pub struct AccountInstrumentKey {
    pub market_type: MarketType,
    pub instrument: String,
}

/// Catalog-backed mapping needed to turn wallet balances into spot/margin positions.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AccountInstrument {
    pub key: AccountInstrumentKey,
    pub base_asset: String,
    pub quote_asset: String,
    pub settle_asset: Option<String>,
}

/// Inclusive-exclusive time window used by immutable account-history queries.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
pub struct HistoryWindow {
    pub start_ns: i64,
    pub end_ns: i64,
}

impl HistoryWindow {
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.start_ns >= 0 && self.end_ns > self.start_ns
    }
}

/// Cursor-based request for fills or funding facts from one native account product.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct ExecutionHistoryQuery {
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: Option<String>,
    pub window: HistoryWindow,
    pub cursor: Option<String>,
    pub limit: u16,
}

impl ExecutionHistoryQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.window.is_valid()
            && (1..=1_000).contains(&self.limit)
            && self
                .instrument
                .as_deref()
                .is_none_or(|instrument| !instrument.trim().is_empty())
    }
}

/// One page of immutable venue facts. A missing cursor means the window is exhausted.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ExecutionHistoryPage<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionMode {
    OneWay,
    Hedge,
    NotApplicable,
    Unknown,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarginMode {
    Cash,
    Cross,
    Isolated,
    Portfolio,
    Unknown,
}

/// Venue-authoritative trading configuration used by preparation and risk services.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AccountCapability {
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: Option<String>,
    pub position_mode: PositionMode,
    pub margin_mode: MarginMode,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub leverage: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub maximum_leverage: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub maker_fee_rate: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub taker_fee_rate: Option<Decimal>,
    pub observed_at_ns: i64,
    pub source: String,
}

/// Margin debt/capacity is separate from a wallet balance because it is not owned inventory.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct MarginAssetState {
    pub key: BalanceKey,
    #[serde(with = "rust_decimal::serde::str")]
    pub borrowed: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub accrued_interest: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub borrowable: Option<Decimal>,
    pub observed_at_ns: i64,
    pub source: String,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiquidityRole {
    Maker,
    Taker,
    Unknown,
}

/// Immutable execution fact emitted by an exchange account stream or REST history query.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct TradeFill {
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: String,
    pub fill_id: String,
    pub venue_order_id: String,
    pub client_order_id: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    pub signed_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub price: Decimal,
    pub fee_asset: Option<String>,
    /// Adapter-normalized fee cash flow: a charged fee is negative and a rebate is positive.
    #[serde(with = "rust_decimal::serde::str_option")]
    pub fee: Option<Decimal>,
    pub liquidity: LiquidityRole,
    /// Venue-authoritative execution cause. Persisting it on the immutable fill keeps `arbitern`'s
    /// liquidation/ADL accounting semantics intact across restart and history reconciliation.
    pub cause: AccountOrderCause,
    pub timestamp_ns: i64,
    pub source: String,
}

/// Immutable funding/borrow ledger fact.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct FundingPayment {
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: String,
    /// Stable settlement identity shared by private streams and REST history. Adapters must not
    /// turn an aggregate wallet update into a payment with an unrelated synthetic identity;
    /// when the stream lacks a matching payment ID, authoritative history supplies the fact.
    pub payment_id: String,
    pub asset: String,
    /// Positive means the account received value; negative means it paid value.
    #[serde(with = "rust_decimal::serde::str")]
    pub amount: Decimal,
    pub timestamp_ns: i64,
    pub source: String,
}

/// Why an exchange produced an order lifecycle update.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountOrderCause {
    Regular,
    Liquidation,
    AutoDeleveraging,
}

/// Stable identity of an order observed on a private account stream.
#[derive(Debug, Clone, Hash, Eq, PartialEq, Deserialize, Serialize)]
pub struct AccountOrderKey {
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: String,
    pub venue_order_id: String,
}

/// Venue-authoritative order lifecycle update.
///
/// Exchange-generated liquidation and ADL orders commonly have no portable client order id, so
/// this account-scoped representation deliberately does not reuse [`crate::OrderLocator`].
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AccountOrderUpdate {
    pub key: AccountOrderKey,
    pub client_order_id: Option<String>,
    pub side: OrderSide,
    pub position_side: PositionSide,
    pub status: OrderStatus,
    #[serde(with = "rust_decimal::serde::str")]
    pub requested_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub filled_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub average_fill_price: Option<Decimal>,
    pub cause: AccountOrderCause,
    pub reason: Option<String>,
    pub source_version: Option<u64>,
    pub observed_at_ns: i64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountEvent {
    Position(AccountPosition),
    Balance(AccountBalance),
    Risk(AccountRisk),
    Order(AccountOrderUpdate),
    Fill(TradeFill),
    Funding(FundingPayment),
}

impl AccountEvent {
    #[must_use]
    pub fn account(&self) -> &AccountScope {
        match self {
            Self::Position(value) => &value.key.account,
            Self::Balance(value) => &value.key.account,
            Self::Risk(value) => &value.account,
            Self::Order(value) => &value.key.account,
            Self::Fill(value) => &value.account,
            Self::Funding(value) => &value.account,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AccountFact {
    Order(AccountOrderUpdate),
    Fill(TradeFill),
    Funding(FundingPayment),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_positions_preserve_real_direction_and_legacy_payloads_remain_readable() {
        let legacy = serde_json::json!({
            "key": {
                "account": {"venue": "binance", "account_id": "test"},
                "market_type": "usdm_futures", "instrument": "BTCUSDT", "side": "one_way"
            },
            "quantity": "2", "entry_price": null, "liquidation_price": null,
            "leverage": null, "source_version": 7, "observed_at_ns": 1, "source": "test"
        });
        let position: AccountPosition = serde_json::from_value(legacy).unwrap();
        assert_eq!(position.net_side, None);
        let long = position.clone().with_net_quantity(Decimal::from(2));
        assert_eq!(long.net_side, Some(OrderSide::Buy));
        assert!(long.matches_direction(PositionSide::Long));
        assert!(!long.matches_direction(PositionSide::Short));
        let short = position.clone().with_net_quantity(Decimal::from(-2));
        assert_eq!(short.quantity, Decimal::from(2));
        assert_eq!(short.key.side, PositionSide::OneWay);
        assert_eq!(short.net_side, Some(OrderSide::Sell));
        assert!(short.matches_direction(PositionSide::Short));
        assert!(!short.matches_direction(PositionSide::Long));
        assert_eq!(
            serde_json::from_value::<AccountPosition>(serde_json::to_value(&short).unwrap())
                .unwrap(),
            short
        );
        let flat = position.with_net_quantity(Decimal::ZERO);
        assert_eq!(flat.net_side, None);
        assert!(flat.matches_direction(PositionSide::Long));
        assert!(flat.matches_direction(PositionSide::Short));
    }

    #[test]
    fn arbitern_probability_helpers_preserve_null_zero_and_clamping() {
        assert_eq!(clamp_probability(None), None);
        assert_eq!(
            clamp_probability(Some(Decimal::NEGATIVE_ONE)),
            Some(Decimal::ZERO)
        );
        assert_eq!(
            clamp_probability(Some(Decimal::new(12, 1))),
            Some(Decimal::ONE)
        );
        assert_eq!(reciprocal_probability(Decimal::ONE, None), None);
        assert_eq!(
            reciprocal_probability(Decimal::ONE, Some(Decimal::ZERO)),
            None
        );
        assert_eq!(
            reciprocal_probability(Decimal::ONE, Some(Decimal::new(4, 0))),
            Some(Decimal::new(25, 2))
        );
    }

    #[test]
    fn history_query_rejects_empty_or_unbounded_requests() {
        let query = ExecutionHistoryQuery {
            account: AccountScope {
                venue: Venue::Okx,
                account_id: "main".into(),
            },
            market_type: MarketType::Swap,
            instrument: Some(String::new()),
            window: HistoryWindow {
                start_ns: 20,
                end_ns: 10,
            },
            cursor: None,
            limit: 0,
        };
        assert!(!query.is_valid());
    }
}
