//! 行情 API 家族标识与单一原生市场订阅值对象。
//!
//! 输入是 Venue、MarketType、原生 instrument 和期望频道，输出可比较、可序列化的订阅描述；
//! 配置加载、集合差分、连接管理、交易所请求编码和重连恢复不属于本模块。

use crate::{MarketChannel, Venue};
use serde::{Deserialize, Serialize};

/// Selects the exchange API family used to collect a market.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketType {
    Spot,
    CrossMargin,
    Swap,
    UsdmFutures,
    /// Legacy persistence discriminator only; no production route currently supports it.
    CoinmFutures,
    Futures,
    Stock,
    /// Gate `CrossEx` perpetual product; logically belongs to the Gate account while using the
    /// dedicated `CrossEx` protocol plane.
    CrossExFutures,
    /// Gate `CrossEx` spot product; logically belongs to the Gate account while using the
    /// dedicated `CrossEx` protocol plane.
    CrossExSpot,
    Options,
}

impl MarketType {
    /// 面向操作者的产品标签，按交易所区分永续产品。
    #[must_use]
    pub const fn label(self, venue: Venue) -> &'static str {
        match (venue, self) {
            (Venue::Hyperliquid, Self::Futures) | (_, Self::Swap) => "永续合约",
            (_, Self::Spot) => "现货",
            (_, Self::CrossMargin) => "全仓杠杆",
            (_, Self::Futures) => "期货",
            (_, Self::UsdmFutures) => "U 本位合约",
            (_, Self::CoinmFutures) => "暂不支持的币本位合约",
            (_, Self::Stock) => "股票合约",
            (_, Self::CrossExFutures) => "CrossEx 合约",
            (_, Self::CrossExSpot) => "CrossEx 现货",
            (_, Self::Options) => "期权",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spot => "spot",
            Self::CrossMargin => "cross_margin",
            Self::Swap => "swap",
            Self::UsdmFutures => "usdm_futures",
            Self::CoinmFutures => "coinm_futures",
            Self::Futures => "futures",
            Self::Stock => "stock",
            Self::CrossExFutures => "cross_ex_futures",
            Self::CrossExSpot => "cross_ex_spot",
            Self::Options => "options",
        }
    }
}

#[derive(Debug, Clone, Hash, Eq, PartialEq, Deserialize, Serialize)]
pub struct Subscription {
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
    pub channel: MarketChannel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_market_types_for_the_config_contract() {
        let cases = [
            (MarketType::Spot, "spot"),
            (MarketType::CrossMargin, "cross_margin"),
            (MarketType::Swap, "swap"),
            (MarketType::UsdmFutures, "usdm_futures"),
            (MarketType::CoinmFutures, "coinm_futures"),
            (MarketType::Futures, "futures"),
            (MarketType::Stock, "stock"),
            (MarketType::CrossExFutures, "cross_ex_futures"),
            (MarketType::CrossExSpot, "cross_ex_spot"),
            (MarketType::Options, "options"),
        ];

        for (market_type, expected) in cases {
            assert_eq!(serde_json::to_value(market_type).unwrap(), expected);
        }
    }
}
