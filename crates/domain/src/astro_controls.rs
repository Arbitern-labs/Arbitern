//! Astro 卡片的定时配置、移仓与价格提醒值对象。
//!
//! 控制面保存这些配置，Engine 在行情计算时消费；本模块校验单位和范围，不调度任务、
//! 连接交易所或修改真实成交账本。普通阈值使用 bps，比值阈值和回归基准使用原始 A/B 比值；
//! 旧显示倍率仅用于读取历史配置，不参与校验或业务计算。

use crate::{FUTURES_RATIO_STRATEGY_ID, HedgingLeg, PairMarketKind, SPOT_RATIO_STRATEGY_ID};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AstroTransferMode {
    ShortAToB,
    LongBToA,
}

impl AstroTransferMode {
    #[must_use]
    pub fn reduces(self, leg: crate::EpisodeLeg) -> bool {
        matches!(
            (self, leg),
            (Self::ShortAToB, crate::EpisodeLeg::Long) | (Self::LongBToA, crate::EpisodeLeg::Short)
        )
    }
    #[must_use]
    pub fn position_side(self) -> crate::PositionSide {
        match self {
            Self::ShortAToB => crate::PositionSide::Short,
            Self::LongBToA => crate::PositionSide::Long,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AstroRebalanceMode {
    Fill,
    Reduce,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AstroScheduledAdjustment {
    pub at_ms: i64,
    #[serde(default)]
    pub done: bool,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub entry: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub exit: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub min_order_notional: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub max_order_notional: Option<Decimal>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AstroCardOptions {
    pub start_time_ms: i64,
    pub adjustment: Option<AstroScheduledAdjustment>,
    pub transfer: Option<AstroTransferMode>,
    pub disable_hl_reverse_close: bool,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub price_alert: Option<Decimal>,
    pub price_alert_only_rise: bool,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub greater_price_alert: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub less_price_alert: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str")]
    /// Legacy configuration field, retained for stored JSON compatibility and otherwise ignored.
    pub rate_multiply: Decimal,
}

impl Default for AstroCardOptions {
    fn default() -> Self {
        Self {
            start_time_ms: 0,
            adjustment: None,
            transfer: None,
            disable_hl_reverse_close: false,
            price_alert: None,
            price_alert_only_rise: false,
            greater_price_alert: None,
            less_price_alert: None,
            rate_multiply: Decimal::ONE,
        }
    }
}

impl AstroCardOptions {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.start_time_ms >= 0
            && self
                .price_alert
                .is_none_or(|value| value >= Decimal::new(1, 2))
            && self.adjustment.is_none_or(|value| {
                value.at_ms > 0
                    && [value.min_order_notional, value.max_order_notional]
                        .into_iter()
                        .flatten()
                        .all(|amount| amount.is_zero() || amount >= Decimal::from(6))
            })
    }
}

/// Astro's card cache fields; orders and confirmed quantities are restored from the ledger.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct AstroCardCheckpoint {
    pub single_leg: bool,
    /// Runtime open latch (stop loss, full position, risk reduction) that only an explicit
    /// operator update clears; restart must not silently re-enable opening. Older rows lack it.
    #[serde(default)]
    pub disable_open: bool,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub position_rate: Option<Decimal>,
    /// Stop loss fired with a position: keep reduce-only closing until both legs are flat, even
    /// after the spread recovers. Cleared at flat or by an explicit operator update.
    #[serde(default)]
    pub stop_loss_closing: bool,
    /// Wall-clock milliseconds of the latest stop-loss trigger that had a position to close.
    #[serde(default)]
    pub stop_loss_at_ms: Option<i64>,
}

/// Numeric category stored by Astro for a card, funding, or manual profit record.
///
/// The transparent representation keeps the original numeric `profit.type` wire contract while
/// allowing callers to use named constants. Unknown values remain readable for forward
/// compatibility.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct AstroProfitKind(pub u16);

impl AstroProfitKind {
    pub const SF: Self = Self(0);
    pub const FF: Self = Self(1);
    pub const SR: Self = Self(2);
    pub const FR: Self = Self(3);
    pub const FS: Self = Self(4);
    pub const SS: Self = Self(5);
    pub const FUNDING_SF_SR: Self = Self(102);
    pub const FUNDING_OTHER: Self = Self(103);
    pub const FUNDING_FS: Self = Self(104);
    pub const MANUAL: Self = Self(200);

    #[must_use]
    pub fn from_legs(long: &HedgingLeg, short: &HedgingLeg, strategy_id: Option<&str>) -> Self {
        let pair = (
            PairMarketKind::from_market_type(long.market_type),
            PairMarketKind::from_market_type(short.market_type),
        );
        match pair {
            (PairMarketKind::Spot, PairMarketKind::Contract) => {
                if strategy_id == Some(SPOT_RATIO_STRATEGY_ID) {
                    Self::SR
                } else {
                    Self::SF
                }
            }
            (PairMarketKind::Contract, PairMarketKind::Contract) => {
                if strategy_id == Some(FUTURES_RATIO_STRATEGY_ID) {
                    Self::FR
                } else {
                    Self::FF
                }
            }
            (PairMarketKind::Contract, PairMarketKind::Spot) => Self::FS,
            (PairMarketKind::Spot, PairMarketKind::Spot) => Self::SS,
            _ => Self::default(),
        }
    }
}

/// Card display accounting, separate from exchange fills and immutable funding facts.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AstroCardProfitSummary {
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub long_open_average: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub short_open_average: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub long_close_average: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub short_close_average: Option<Decimal>,
    /// Astro `aMaxPos`/`bMaxPos` include opening order quantities before confirmation.
    #[serde(default, with = "rust_decimal::serde::str")]
    pub long_open_quantity: Decimal,
    #[serde(default, with = "rust_decimal::serde::str")]
    pub short_open_quantity: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub realized_profit: Option<Decimal>,
}

impl Default for AstroCardProfitSummary {
    fn default() -> Self {
        Self {
            long_open_average: None,
            short_open_average: None,
            long_close_average: None,
            short_close_average: None,
            long_open_quantity: Decimal::ZERO,
            short_open_quantity: Decimal::ZERO,
            realized_profit: None,
        }
    }
}

/// Card profit projection, separate from exchange fills and immutable funding facts.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AstroProfit {
    pub id: String,
    pub hedging: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub amount: Decimal,
    pub remark: String,
    pub created_at_ms: i64,
    /// JSON remains compatible with Astro's numeric `type` field.
    #[serde(rename = "type", default)]
    pub kind: AstroProfitKind,
    #[serde(default)]
    pub start_ts_ms: Option<i64>,
    /// Kept for existing API clients; `kind == MANUAL` is the persisted category.
    #[serde(default)]
    pub manual: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MarketType;

    #[test]
    fn card_checkpoint_keeps_open_latch_and_reads_rows_without_it() {
        let legacy: AstroCardCheckpoint =
            serde_json::from_str(r#"{"single_leg":true,"position_rate":null}"#).unwrap();
        assert!(legacy.single_leg && !legacy.disable_open);
        assert!(!legacy.stop_loss_closing && legacy.stop_loss_at_ms.is_none());
        let latched = AstroCardCheckpoint {
            disable_open: true,
            stop_loss_closing: true,
            stop_loss_at_ms: Some(1),
            ..AstroCardCheckpoint::default()
        };
        let restored: AstroCardCheckpoint =
            serde_json::from_str(&serde_json::to_string(&latched).unwrap()).unwrap();
        assert_eq!(restored, latched);
    }

    #[test]
    fn price_alert_uses_percent_units_for_the_source_minimum() {
        let mut options = AstroCardOptions {
            price_alert: Some(Decimal::new(1, 2)),
            ..AstroCardOptions::default()
        };
        assert!(options.is_valid());
        options.price_alert = Some(Decimal::new(9, 3));
        assert!(!options.is_valid());
    }

    #[test]
    fn profit_defaults_keep_legacy_payloads_readable() {
        let legacy: AstroProfit = serde_json::from_str(
            r#"{"id":"p","hedging":"h","amount":"1","remark":"r","created_at_ms":1,"manual":false}"#,
        )
        .expect("legacy profit payload");
        assert_eq!(legacy.kind, AstroProfitKind::SF);
        assert_eq!(legacy.start_ts_ms, None);

        let encoded = serde_json::to_value(AstroProfit {
            id: "p".into(),
            hedging: "h".into(),
            amount: Decimal::ONE,
            remark: "r".into(),
            created_at_ms: 1,
            kind: AstroProfitKind::FS,
            start_ts_ms: Some(2),
            manual: false,
        })
        .expect("profit payload");
        assert_eq!(encoded["type"], 4);
        assert_eq!(encoded["start_ts_ms"], 2);
    }

    #[test]
    fn profit_kind_distinguishes_ratio_strategies_from_market_pairs() {
        let spot = HedgingLeg {
            venue: crate::Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            account_id: "spot".into(),
        };
        let contract = HedgingLeg {
            market_type: MarketType::UsdmFutures,
            ..spot.clone()
        };
        assert_eq!(
            AstroProfitKind::from_legs(&spot, &contract, None),
            AstroProfitKind::SF
        );
        assert_eq!(
            AstroProfitKind::from_legs(&spot, &contract, Some(SPOT_RATIO_STRATEGY_ID)),
            AstroProfitKind::SR
        );
        assert_eq!(
            AstroProfitKind::from_legs(&contract, &contract, Some(FUTURES_RATIO_STRATEGY_ID)),
            AstroProfitKind::FR
        );
    }
}
