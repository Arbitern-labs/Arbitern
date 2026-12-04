//! 跨标的 FR/SR 比值循环的阈值与持仓价值比例规则。
//!
//! 输入是控制面的十进制配置或持久 Strategy 参数，输出已校验的比值参数；行情求值、
//! 数量量化、运行期 scale、订单和持久化生命周期由相邻 Engine/Ports 层负责。

use crate::{FormulaDimension, FormulaParameter, MarketType, PairMarketKind, StrategyDefinition};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub const FUTURES_RATIO_STRATEGY_ID: &str = "futures-ratio-position";
pub const SPOT_RATIO_STRATEGY_ID: &str = "spot-ratio-position";

/// The two built-in position cycles share execution and round boundaries.
#[must_use]
pub fn is_position_cycle_strategy(id: &str) -> bool {
    matches!(
        id,
        FUTURES_RATIO_STRATEGY_ID
            | SPOT_RATIO_STRATEGY_ID
            | crate::SPREAD_THRESHOLD_POSITION_STRATEGY_ID
    )
}

#[must_use]
pub fn is_ratio_strategy(id: &str) -> bool {
    matches!(id, FUTURES_RATIO_STRATEGY_ID | SPOT_RATIO_STRATEGY_ID)
}

/// Returns whether a ratio strategy may use the given ordered market pair and value ratio.
/// FR accepts two contract markets with a bounded value ratio; SR accepts Spot A and
/// Contract B only with the default one-to-one value ratio.
#[must_use]
pub fn ratio_strategy_accepts_markets(
    strategy: &str,
    long_market: MarketType,
    short_market: MarketType,
    value_ratio: Decimal,
) -> bool {
    ratio_strategy_for_markets(long_market, short_market) == Some(strategy)
        && match strategy {
            FUTURES_RATIO_STRATEGY_ID => {
                FuturesRatioConfig::is_supported_position_value_ratio(value_ratio)
            }
            SPOT_RATIO_STRATEGY_ID => value_ratio == Decimal::ONE,
            _ => false,
        }
}

/// Infers the supported ratio strategy from the ordered market pair.
#[must_use]
pub fn ratio_strategy_for_markets(
    long_market: MarketType,
    short_market: MarketType,
) -> Option<&'static str> {
    match (
        PairMarketKind::from_market_type(long_market),
        PairMarketKind::from_market_type(short_market),
    ) {
        (PairMarketKind::Spot, PairMarketKind::Contract) => Some(SPOT_RATIO_STRATEGY_ID),
        (PairMarketKind::Contract, PairMarketKind::Contract) => Some(FUTURES_RATIO_STRATEGY_ID),
        _ => None,
    }
}

fn ratio_strategy(id: &str, name: &str, note: &str) -> StrategyDefinition {
    let parameter = |label: &str, dimension, default| FormulaParameter {
        label: label.into(),
        dimension,
        min: Some(Decimal::ZERO),
        max: None,
        step: None,
        default,
    };
    StrategyDefinition {
        id: id.into(),
        name: name.into(),
        note: note.into(),
        // This resource displays current opening allowance only. Production uses raw BBO,
        // independent batch sizing and explicit close signals, not a Formula target cycle.
        expression: "#3 >= 0.1 && #3 <= 10 && (#4 ?? 1) > 0 && long.ask_price / short.bid_price < #1 && long.bid_price / short.ask_price <= #2 ? #0 : 0".into(),
        params: vec![
            parameter("最大仓位金额（较大腿）", FormulaDimension::Usd, Some(Decimal::ZERO)),
            parameter("开仓比值（A/B）", FormulaDimension::Decimal, Some(Decimal::ONE)),
            parameter("平仓比值（A/B）", FormulaDimension::Decimal, Some(Decimal::TWO)),
            parameter("持仓价值比例（A/B）", FormulaDimension::Decimal, Some(Decimal::ONE)),
            parameter("回归比值（可选）", FormulaDimension::Decimal, None),
        ],
    }
}

#[must_use]
pub fn futures_ratio_strategy() -> StrategyDefinition {
    ratio_strategy(
        FUTURES_RATIO_STRATEGY_ID,
        "期汇比值循环仓位",
        "A多/B空，当前 A/B 价格比值低于开仓阈值进入，高于平仓阈值退出；开仓均价用于成本差，每批数量独立计算。",
    )
}

#[must_use]
pub fn spot_ratio_strategy() -> StrategyDefinition {
    ratio_strategy(
        SPOT_RATIO_STRATEGY_ID,
        "现货比值循环仓位",
        "A现货多/B合约空，当前 A/B 价格比值低于开仓阈值进入，高于平仓阈值退出；两腿按默认价值比例定量。",
    )
}

/// Thresholds always store the raw A/B price ratio. The optional regression ratio only changes
/// their presentation to a symmetric percentage; it is independent of the A/B position value.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FuturesRatioConfig {
    #[serde(with = "rust_decimal::serde::str")]
    pub entry_ratio: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub exit_ratio: Decimal,
    #[serde(default = "one", with = "rust_decimal::serde::str")]
    pub position_value_ratio: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub regression_ratio: Option<Decimal>,
}

const fn one() -> Decimal {
    Decimal::ONE
}

impl FuturesRatioConfig {
    /// Accepts a finite A/B value ratio in [0.1, 10]. Decimal is always finite.
    /// Kept separate from parsing so older saved records remain readable for explicit exit.
    #[must_use]
    pub fn is_supported_position_value_ratio(ratio: Decimal) -> bool {
        (Decimal::new(1, 1)..=Decimal::TEN).contains(&ratio)
    }

    /// Invalid value-ratio requests fall back to the default one-to-one value ratio.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if !Self::is_supported_position_value_ratio(self.position_value_ratio) {
            self.position_value_ratio = Decimal::ONE;
        }
        self
    }

    #[must_use]
    pub fn is_valid(self) -> bool {
        self.entry_ratio > Decimal::ZERO
            && self.exit_ratio > self.entry_ratio
            && self.position_value_ratio > Decimal::ZERO
            && self
                .regression_ratio
                .is_none_or(|ratio| ratio > Decimal::ZERO)
    }

    /// `#0` is the larger leg's position limit; remaining fields retain raw ratios.
    #[must_use]
    pub fn params(self, maximum: Decimal) -> Vec<Option<Decimal>> {
        vec![
            Some(maximum),
            Some(self.entry_ratio),
            Some(self.exit_ratio),
            Some(self.position_value_ratio),
            self.regression_ratio,
        ]
    }

    #[must_use]
    pub fn from_params(params: &[Option<Decimal>]) -> Option<Self> {
        let [
            Some(maximum),
            Some(entry_ratio),
            Some(exit_ratio),
            Some(value_ratio),
            regression,
        ] = params
        else {
            return None;
        };
        let config = Self {
            entry_ratio: *entry_ratio,
            exit_ratio: *exit_ratio,
            position_value_ratio: *value_ratio,
            regression_ratio: *regression,
        }
        .normalized();
        (*maximum > Decimal::ZERO && config.is_valid()).then_some(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratio_configuration_preserves_units_and_rejects_invalid_thresholds() {
        let config: FuturesRatioConfig = serde_json::from_str(
            r#"{"entry_ratio":"40","exit_ratio":"42","position_value_ratio":"2","regression_ratio":"43"}"#,
        )
        .unwrap();
        assert_eq!(
            FuturesRatioConfig::from_params(&config.params(Decimal::from(500))),
            Some(config)
        );
        assert!(
            !FuturesRatioConfig {
                exit_ratio: config.entry_ratio,
                ..config
            }
            .is_valid()
        );
        assert!(
            !FuturesRatioConfig {
                position_value_ratio: Decimal::ZERO,
                ..config
            }
            .is_valid()
        );
        assert!(
            !FuturesRatioConfig {
                regression_ratio: Some(Decimal::ZERO),
                ..config
            }
            .is_valid()
        );
    }

    #[test]
    fn ratio_strategy_registry_keeps_fr_and_sr_on_the_same_default_math() {
        assert!(is_ratio_strategy(FUTURES_RATIO_STRATEGY_ID));
        assert!(is_ratio_strategy(SPOT_RATIO_STRATEGY_ID));
        assert!(is_position_cycle_strategy(SPOT_RATIO_STRATEGY_ID));
        assert_eq!(
            futures_ratio_strategy().params[3].default,
            Some(Decimal::ONE)
        );
        assert_eq!(spot_ratio_strategy().params[3].default, Some(Decimal::ONE));
        assert_eq!(
            futures_ratio_strategy().expression,
            spot_ratio_strategy().expression
        );
    }

    #[test]
    fn ratio_strategy_market_admissibility_preserves_order_and_ratio_rules() {
        assert!(ratio_strategy_accepts_markets(
            FUTURES_RATIO_STRATEGY_ID,
            MarketType::UsdmFutures,
            MarketType::Swap,
            Decimal::ONE
        ));
        assert!(ratio_strategy_accepts_markets(
            SPOT_RATIO_STRATEGY_ID,
            MarketType::Spot,
            MarketType::Futures,
            Decimal::ONE
        ));
        assert!(!ratio_strategy_accepts_markets(
            SPOT_RATIO_STRATEGY_ID,
            MarketType::Spot,
            MarketType::Futures,
            Decimal::TWO
        ));
        assert!(!ratio_strategy_accepts_markets(
            SPOT_RATIO_STRATEGY_ID,
            MarketType::Futures,
            MarketType::Spot,
            Decimal::ONE
        ));
        assert!(!ratio_strategy_accepts_markets(
            FUTURES_RATIO_STRATEGY_ID,
            MarketType::Spot,
            MarketType::Futures,
            Decimal::ONE
        ));
    }
}
