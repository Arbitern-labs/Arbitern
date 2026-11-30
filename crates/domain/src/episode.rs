//! Episode 聚合、腿级成交/资金费投影以及分页查询值对象。
//!
//! 本模块接收已归属的统一成交与资金费事实，维护可序列化的 Episode 汇总并输出查询投影；事实
//! 持久化、Hedging 匹配、结算时钟、权威历史补拉和数据库事务不属于本模块。

use crate::{AccountOrderCause, HedgingLeg, TradeFill};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EpisodeStatus {
    Open,
    Settling,
    Closed,
}

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EpisodeLeg {
    Long,
    Short,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct EpisodeCursor {
    pub open_time_ns: i64,
    pub id: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct EpisodeQuery {
    pub search: String,
    pub statuses: Vec<EpisodeStatus>,
    pub hedging: Option<String>,
    pub cursor: Option<EpisodeCursor>,
    pub limit: usize,
}

impl EpisodeQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.statuses
            .iter()
            .enumerate()
            .all(|(index, status)| !self.statuses[..index].contains(status))
            && self.hedging.as_deref().is_none_or(valid_query_identity)
            && self
                .cursor
                .as_ref()
                .is_none_or(|cursor| cursor.open_time_ns >= 0 && valid_query_identity(&cursor.id))
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct EpisodePage {
    pub items: Vec<Episode>,
    pub cursor: Option<EpisodeCursor>,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct EpisodeEventCursor {
    pub timestamp_ns: i64,
    pub leg: HedgingLeg,
    pub id: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct EpisodeEventQuery {
    pub cursor: Option<EpisodeEventCursor>,
    pub limit: usize,
}

impl EpisodeEventQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.cursor.as_ref().is_none_or(|cursor| {
            cursor.timestamp_ns >= 0 && cursor.leg.is_valid() && valid_query_identity(&cursor.id)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct EpisodeFillPage {
    pub items: Vec<EpisodeFill>,
    pub cursor: Option<EpisodeEventCursor>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct EpisodeFundingPage {
    pub items: Vec<EpisodeFunding>,
    pub cursor: Option<EpisodeEventCursor>,
}

fn valid_query_identity(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= 128
        && !value.chars().any(char::is_control)
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct EpisodeFill {
    pub event_id: String,
    pub episode: String,
    pub leg: EpisodeLeg,
    pub fill: TradeFill,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub scale: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub fee_quote: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str")]
    pub base_fee: Decimal,
    pub reason: AccountOrderCause,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct EpisodeFunding {
    /// Monotonic allocation revision; older deliveries cannot overwrite a corrected share.
    #[serde(default)]
    pub revision: u64,
    pub event_id: String,
    pub episode: String,
    pub leg: EpisodeLeg,
    pub payment_id: String,
    pub asset: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub amount: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub amount_quote: Option<Decimal>,
    pub timestamp_ns: i64,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Episode {
    pub id: String,
    pub hedging: String,
    pub long: HedgingLeg,
    pub short: HedgingLeg,
    pub status: EpisodeStatus,
    pub open_time_ns: i64,
    pub close_time_ns: Option<i64>,
    #[serde(with = "rust_decimal::serde::str")]
    pub long_cash_flow: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub long_basis_notional: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str")]
    pub long_base_fee: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub long_fee: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub long_funding: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str")]
    pub long_open_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub long_open_notional: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub long_close_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub long_close_notional: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub long_peak_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub long_peak_notional: Decimal,
    pub long_count: u64,
    #[serde(with = "rust_decimal::serde::str")]
    pub short_cash_flow: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub short_basis_notional: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str")]
    pub short_base_fee: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub short_fee: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub short_funding: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str")]
    pub short_open_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub short_open_notional: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub short_close_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub short_close_notional: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub short_open_scaled_quantity: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub short_close_scaled_quantity: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub short_peak_scaled_quantity: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str")]
    pub short_peak_quantity: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub short_peak_notional: Decimal,
    pub short_count: u64,
}

impl Episode {
    #[must_use]
    pub fn leg_signed_quantity(&self, leg: EpisodeLeg) -> Decimal {
        match leg {
            EpisodeLeg::Long => {
                self.long_open_quantity - self.long_close_quantity + self.long_base_fee
            }
            EpisodeLeg::Short => {
                self.short_close_quantity - self.short_open_quantity + self.short_base_fee
            }
        }
    }

    #[must_use]
    pub fn leg_basis(&self, leg: EpisodeLeg) -> Option<Decimal> {
        match leg {
            EpisodeLeg::Long => self.long_basis_notional,
            EpisodeLeg::Short => self.short_basis_notional,
        }
    }

    /// A quantity-only order acknowledgement has no execution price; costs stay unknown until
    /// actual fills or the original order's average price cover that acknowledgement.
    pub fn set_leg_basis(&mut self, leg: EpisodeLeg, basis: Option<Decimal>) {
        match leg {
            EpisodeLeg::Long => self.long_basis_notional = basis,
            EpisodeLeg::Short => self.short_basis_notional = basis,
        }
    }
    #[must_use]
    pub fn open(
        id: String,
        hedging: String,
        long: HedgingLeg,
        short: HedgingLeg,
        open_time_ns: i64,
    ) -> Self {
        Self {
            id,
            hedging,
            long,
            short,
            status: EpisodeStatus::Open,
            open_time_ns,
            close_time_ns: None,
            long_cash_flow: Decimal::ZERO,
            long_basis_notional: Some(Decimal::ZERO),
            long_base_fee: Decimal::ZERO,
            long_fee: Some(Decimal::ZERO),
            long_funding: Some(Decimal::ZERO),
            long_open_quantity: Decimal::ZERO,
            long_open_notional: Decimal::ZERO,
            long_close_quantity: Decimal::ZERO,
            long_close_notional: Decimal::ZERO,
            long_peak_quantity: Decimal::ZERO,
            long_peak_notional: Decimal::ZERO,
            long_count: 0,
            short_cash_flow: Decimal::ZERO,
            short_basis_notional: Some(Decimal::ZERO),
            short_base_fee: Decimal::ZERO,
            short_fee: Some(Decimal::ZERO),
            short_funding: Some(Decimal::ZERO),
            short_open_quantity: Decimal::ZERO,
            short_open_notional: Decimal::ZERO,
            short_close_quantity: Decimal::ZERO,
            short_close_notional: Decimal::ZERO,
            short_open_scaled_quantity: Some(Decimal::ZERO),
            short_close_scaled_quantity: Some(Decimal::ZERO),
            short_peak_scaled_quantity: Some(Decimal::ZERO),
            short_peak_quantity: Decimal::ZERO,
            short_peak_notional: Decimal::ZERO,
            short_count: 0,
        }
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && !self.hedging.trim().is_empty()
            && self.open_time_ns >= 0
            && self
                .close_time_ns
                .is_none_or(|value| value >= self.open_time_ns)
            && match self.status {
                EpisodeStatus::Open => self.close_time_ns.is_none(),
                EpisodeStatus::Settling | EpisodeStatus::Closed => self.close_time_ns.is_some(),
            }
    }

    pub fn apply_fill(&mut self, observation: &EpisodeFill) {
        let leg = match observation.leg {
            EpisodeLeg::Long => LegAccounting::from_long(self),
            EpisodeLeg::Short => LegAccounting::from_short(self),
        };
        let updated = leg.apply_fill(observation);
        match observation.leg {
            EpisodeLeg::Long => updated.write_long(self),
            EpisodeLeg::Short => updated.write_short(self),
        }
    }

    pub fn apply_funding(&mut self, observation: &EpisodeFunding) {
        let target = match observation.leg {
            EpisodeLeg::Long => &mut self.long_funding,
            EpisodeLeg::Short => &mut self.short_funding,
        };
        *target = nullable_sum(*target, observation.amount_quote);
    }

    pub fn begin_settling(&mut self, close_time_ns: i64) {
        self.status = EpisodeStatus::Settling;
        self.close_time_ns = Some(close_time_ns);
    }

    pub fn close(&mut self, long_last_price: Decimal, short_last_price: Decimal) {
        let long = LegAccounting::from_long(self).close(EpisodeLeg::Long, long_last_price);
        let short = LegAccounting::from_short(self).close(EpisodeLeg::Short, short_last_price);
        long.write_long(self);
        short.write_short(self);
        self.status = EpisodeStatus::Closed;
    }
}

#[derive(Clone, Copy)]
struct LegAccounting {
    cash_flow: Decimal,
    basis: Option<Decimal>,
    base_fee: Decimal,
    fee_quote: Option<Decimal>,
    funding: Option<Decimal>,
    open_quantity: Decimal,
    open_notional: Decimal,
    close_quantity: Decimal,
    close_notional: Decimal,
    open_scaled: Option<Decimal>,
    close_scaled: Option<Decimal>,
    peak_scaled: Option<Decimal>,
    peak_quantity: Decimal,
    peak_notional: Decimal,
    count: u64,
}

impl LegAccounting {
    fn from_long(episode: &Episode) -> Self {
        Self {
            cash_flow: episode.long_cash_flow,
            basis: episode.long_basis_notional,
            base_fee: episode.long_base_fee,
            fee_quote: episode.long_fee,
            funding: episode.long_funding,
            open_quantity: episode.long_open_quantity,
            open_notional: episode.long_open_notional,
            close_quantity: episode.long_close_quantity,
            close_notional: episode.long_close_notional,
            open_scaled: Some(episode.long_open_quantity),
            close_scaled: Some(episode.long_close_quantity),
            peak_scaled: Some(episode.long_peak_quantity),
            peak_quantity: episode.long_peak_quantity,
            peak_notional: episode.long_peak_notional,
            count: episode.long_count,
        }
    }

    fn from_short(episode: &Episode) -> Self {
        Self {
            cash_flow: episode.short_cash_flow,
            basis: episode.short_basis_notional,
            base_fee: episode.short_base_fee,
            fee_quote: episode.short_fee,
            funding: episode.short_funding,
            open_quantity: episode.short_open_quantity,
            open_notional: episode.short_open_notional,
            close_quantity: episode.short_close_quantity,
            close_notional: episode.short_close_notional,
            open_scaled: episode.short_open_scaled_quantity,
            close_scaled: episode.short_close_scaled_quantity,
            peak_scaled: episode.short_peak_scaled_quantity,
            peak_quantity: episode.short_peak_quantity,
            peak_notional: episode.short_peak_notional,
            count: episode.short_count,
        }
    }

    fn apply_fill(mut self, observation: &EpisodeFill) -> Self {
        let quantity = observation.fill.signed_quantity;
        let magnitude = quantity.abs();
        let price = observation.fill.price;
        let opening = quantity.is_sign_positive() == (observation.leg == EpisodeLeg::Long);
        let scale = match observation.leg {
            EpisodeLeg::Long => Some(Decimal::ONE),
            EpisodeLeg::Short => observation.scale.filter(|value| *value > Decimal::ZERO),
        };
        let scaled = scale.map(|value| magnitude / value);
        if opening {
            self.open_quantity += magnitude;
            self.open_notional += magnitude * price;
            self.open_scaled = nullable_sum(self.open_scaled, scaled);
        } else {
            self.close_quantity += magnitude;
            self.close_notional += magnitude * price;
            self.close_scaled = nullable_sum(self.close_scaled, scaled);
        }
        let remaining =
            remaining_quantity(observation.leg, self.open_quantity, self.close_quantity).abs();
        self.peak_quantity = self.peak_quantity.max(remaining);
        self.peak_notional = self.peak_notional.max(remaining * price);
        self.peak_scaled = match (self.peak_scaled, self.open_scaled, self.close_scaled) {
            (Some(peak), Some(open), Some(close)) => {
                Some(peak.max(remaining_quantity(observation.leg, open, close).abs()))
            }
            _ => None,
        };
        let before_quantity = remaining_quantity(
            observation.leg,
            self.open_quantity - if opening { magnitude } else { Decimal::ZERO },
            self.close_quantity - if opening { Decimal::ZERO } else { magnitude },
        ) + self.base_fee;
        let after_fill_quantity = before_quantity + quantity;
        self.basis = self.basis.and_then(|basis| {
            if opening {
                Some(basis + quantity * price)
            } else {
                proportional_basis(basis, before_quantity, after_fill_quantity)
            }
        });
        if !observation.base_fee.is_zero() {
            self.basis = self.basis.and_then(|basis| {
                proportional_basis(
                    basis,
                    after_fill_quantity,
                    after_fill_quantity + observation.base_fee,
                )
            });
        }
        self.cash_flow -= quantity * price;
        // arbitern keeps quote-denominated fees in the fee accumulator. Only a fee charged in the
        // traded base asset changes the leg cash flow as well, because that fee reduces the actual
        // base quantity owned after the fill. `fee_quote` is signed: costs are negative and rebates
        // are positive, so subtracting the base-fee quote value reproduces that quantity loss.
        if !observation.base_fee.is_zero()
            && let Some(base_fee_quote) = observation.fee_quote
        {
            self.cash_flow -= base_fee_quote;
        }
        self.base_fee += observation.base_fee;
        self.fee_quote = nullable_sum(self.fee_quote, observation.fee_quote);
        self.count = self.count.saturating_add(1);
        self
    }

    fn close(mut self, leg: EpisodeLeg, last_price: Decimal) -> Self {
        let remaining = remaining_quantity(leg, self.open_quantity, self.close_quantity);
        let with_base_fee = remaining + self.base_fee;
        self.cash_flow += with_base_fee * last_price;
        self.basis = Some(Decimal::ZERO);
        self
    }

    fn write_long(self, episode: &mut Episode) {
        episode.long_cash_flow = self.cash_flow;
        episode.long_basis_notional = self.basis;
        episode.long_base_fee = self.base_fee;
        episode.long_fee = self.fee_quote;
        episode.long_funding = self.funding;
        episode.long_open_quantity = self.open_quantity;
        episode.long_open_notional = self.open_notional;
        episode.long_close_quantity = self.close_quantity;
        episode.long_close_notional = self.close_notional;
        episode.long_peak_quantity = self.peak_quantity;
        episode.long_peak_notional = self.peak_notional;
        episode.long_count = self.count;
    }

    fn write_short(self, episode: &mut Episode) {
        episode.short_cash_flow = self.cash_flow;
        episode.short_basis_notional = self.basis;
        episode.short_base_fee = self.base_fee;
        episode.short_fee = self.fee_quote;
        episode.short_funding = self.funding;
        episode.short_open_quantity = self.open_quantity;
        episode.short_open_notional = self.open_notional;
        episode.short_close_quantity = self.close_quantity;
        episode.short_close_notional = self.close_notional;
        episode.short_open_scaled_quantity = self.open_scaled;
        episode.short_close_scaled_quantity = self.close_scaled;
        episode.short_peak_scaled_quantity = self.peak_scaled;
        episode.short_peak_quantity = self.peak_quantity;
        episode.short_peak_notional = self.peak_notional;
        episode.short_count = self.count;
    }
}

fn remaining_quantity(leg: EpisodeLeg, open: Decimal, close: Decimal) -> Decimal {
    match leg {
        EpisodeLeg::Long => open - close,
        EpisodeLeg::Short => close - open,
    }
}

fn proportional_basis(
    basis: Decimal,
    before_quantity: Decimal,
    after_quantity: Decimal,
) -> Option<Decimal> {
    if before_quantity.is_zero()
        || (!after_quantity.is_zero()
            && before_quantity.is_sign_positive() != after_quantity.is_sign_positive())
    {
        None
    } else {
        Some(basis * after_quantity / before_quantity)
    }
}

fn nullable_sum(left: Option<Decimal>, right: Option<Decimal>) -> Option<Decimal> {
    Some(left? + right?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountScope, LiquidityRole, MarketType, Venue};

    fn leg(venue: Venue, market_type: MarketType, instrument: &str) -> HedgingLeg {
        HedgingLeg {
            venue,
            market_type,
            instrument: instrument.into(),
            account_id: "main".into(),
        }
    }

    fn episode() -> Episode {
        Episode::open(
            "episode-1".into(),
            "hedging-1".into(),
            leg(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP"),
            leg(Venue::Binance, MarketType::UsdmFutures, "BTCUSDT"),
            1_000,
        )
    }

    fn fill(
        id: &str,
        leg: EpisodeLeg,
        quantity: Decimal,
        price: Decimal,
        fee_quote: Option<Decimal>,
        base_fee: Decimal,
        scale: Option<Decimal>,
    ) -> EpisodeFill {
        let (venue, market_type, instrument) = match leg {
            EpisodeLeg::Long => (Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP"),
            EpisodeLeg::Short => (Venue::Binance, MarketType::UsdmFutures, "BTCUSDT"),
        };
        EpisodeFill {
            event_id: format!("event-{id}"),
            episode: "episode-1".into(),
            leg,
            fill: TradeFill {
                account: AccountScope {
                    venue,
                    account_id: "main".into(),
                },
                market_type,
                instrument: instrument.into(),
                fill_id: id.into(),
                venue_order_id: format!("order-{id}"),
                client_order_id: None,
                signed_quantity: quantity,
                price,
                fee_asset: Some("USDT".into()),
                fee: fee_quote,
                liquidity: LiquidityRole::Taker,
                cause: AccountOrderCause::Regular,
                timestamp_ns: 1_000,
                source: "test".into(),
            },
            scale,
            fee_quote,
            base_fee,
            reason: AccountOrderCause::Regular,
        }
    }

    #[test]
    fn folds_long_open_and_close_like_arbitern_0_0_80() {
        let mut value = episode();
        value.apply_fill(&fill(
            "long-open",
            EpisodeLeg::Long,
            Decimal::new(2, 0),
            Decimal::new(100, 0),
            Some(-Decimal::ONE),
            Decimal::ZERO,
            Some(Decimal::ONE),
        ));
        value.apply_fill(&fill(
            "long-close",
            EpisodeLeg::Long,
            -Decimal::ONE,
            Decimal::new(110, 0),
            Some(Decimal::new(-5, 1)),
            Decimal::ZERO,
            Some(Decimal::ONE),
        ));

        assert_eq!(value.long_cash_flow, Decimal::new(-90, 0));
        assert_eq!(value.long_fee, Some(Decimal::new(-15, 1)));
        assert_eq!(value.long_basis_notional, Some(Decimal::new(100, 0)));
        assert_eq!(value.long_open_quantity, Decimal::new(2, 0));
        assert_eq!(value.long_close_quantity, Decimal::ONE);
        assert_eq!(value.long_peak_quantity, Decimal::new(2, 0));
        assert_eq!(value.long_count, 2);
    }

    #[test]
    fn base_asset_fee_changes_cash_flow_and_basis_with_arbitern_signs() {
        let mut value = episode();
        value.apply_fill(&fill(
            "base-fee",
            EpisodeLeg::Long,
            Decimal::ONE,
            Decimal::new(100, 0),
            Some(Decimal::new(-10, 1)),
            Decimal::new(-1, 2),
            Some(Decimal::ONE),
        ));

        assert_eq!(value.long_cash_flow, Decimal::new(-990, 1));
        assert_eq!(value.long_base_fee, Decimal::new(-1, 2));
        assert_eq!(value.long_fee, Some(Decimal::new(-10, 1)));
        assert_eq!(value.long_basis_notional, Some(Decimal::new(99, 0)));
    }

    #[test]
    fn fee_rebate_remains_positive_and_does_not_change_quote_fee_cash_flow() {
        let mut value = episode();
        value.apply_fill(&fill(
            "rebate",
            EpisodeLeg::Long,
            Decimal::ONE,
            Decimal::new(100, 0),
            Some(Decimal::new(2, 1)),
            Decimal::ZERO,
            Some(Decimal::ONE),
        ));

        assert_eq!(value.long_cash_flow, Decimal::new(-100, 0));
        assert_eq!(value.long_fee, Some(Decimal::new(2, 1)));
    }

    #[test]
    fn folds_short_scaled_quantities_and_residual_close() {
        let mut value = episode();
        value.apply_fill(&fill(
            "short-open",
            EpisodeLeg::Short,
            Decimal::new(-4, 0),
            Decimal::new(50, 0),
            Some(Decimal::ZERO),
            Decimal::ZERO,
            Some(Decimal::new(2, 0)),
        ));
        value.apply_fill(&fill(
            "short-close",
            EpisodeLeg::Short,
            Decimal::new(2, 0),
            Decimal::new(40, 0),
            Some(Decimal::ZERO),
            Decimal::ZERO,
            Some(Decimal::new(2, 0)),
        ));

        assert_eq!(value.short_cash_flow, Decimal::new(120, 0));
        assert_eq!(value.short_basis_notional, Some(Decimal::new(-100, 0)));
        assert_eq!(value.short_open_scaled_quantity, Some(Decimal::new(2, 0)));
        assert_eq!(value.short_close_scaled_quantity, Some(Decimal::ONE));
        assert_eq!(value.short_peak_scaled_quantity, Some(Decimal::new(2, 0)));

        value.begin_settling(2_000);
        value.close(Decimal::new(100, 0), Decimal::new(45, 0));
        assert_eq!(value.status, EpisodeStatus::Closed);
        assert_eq!(value.short_cash_flow, Decimal::new(30, 0));
        assert_eq!(value.short_basis_notional, Some(Decimal::ZERO));
    }

    #[test]
    fn nullable_fee_and_funding_remain_unknown_after_unknown_observation() {
        let mut value = episode();
        value.apply_fill(&fill(
            "unknown-fee",
            EpisodeLeg::Long,
            Decimal::ONE,
            Decimal::new(100, 0),
            None,
            Decimal::ZERO,
            Some(Decimal::ONE),
        ));
        value.apply_funding(&EpisodeFunding {
            revision: 0,
            event_id: "funding-1".into(),
            episode: value.id.clone(),
            leg: EpisodeLeg::Long,
            payment_id: "payment-1".into(),
            asset: "UNKNOWN".into(),
            amount: Decimal::ONE,
            amount_quote: None,
            timestamp_ns: 2_000,
        });

        assert_eq!(value.long_fee, None);
        assert_eq!(value.long_funding, None);
    }

    #[test]
    fn arbitern_episode_queries_require_unique_filters_and_complete_cursors() {
        assert!(
            EpisodeQuery {
                search: "btc".into(),
                statuses: vec![EpisodeStatus::Open, EpisodeStatus::Closed],
                hedging: Some("hedging-1".into()),
                cursor: Some(EpisodeCursor {
                    open_time_ns: 1_000,
                    id: "episode-1".into(),
                }),
                limit: 20,
            }
            .is_valid()
        );
        assert!(
            !EpisodeQuery {
                search: String::new(),
                statuses: vec![EpisodeStatus::Open, EpisodeStatus::Open],
                hedging: None,
                cursor: None,
                limit: 20,
            }
            .is_valid()
        );
        assert!(
            !EpisodeEventQuery {
                cursor: Some(EpisodeEventCursor {
                    timestamp_ns: -1,
                    leg: leg(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP"),
                    id: "event-1".into(),
                }),
                limit: 20,
            }
            .is_valid()
        );
    }
}
