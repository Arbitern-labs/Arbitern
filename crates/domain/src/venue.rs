//! 系统支持的逻辑交易场所稳定枚举及其展示/解析语义。
//!
//! 本模块输入输出仅是与协议无关的 Venue 标识；交易所别名发现、产品市场能力、端点选择、认证和
//! 网络连接不属于本模块。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Venue {
    Binance,
    Okx,
    Bybit,
    Bitget,
    Gate,
    GateCrossEx,
    Hyperliquid,
    Aster,
    Kraken,
}

impl Venue {
    /// 面向操作者的交易所标签，独立于序列化标识。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Binance => "Binance",
            Self::Okx => "OKX",
            Self::Bybit => "Bybit",
            Self::Bitget => "Bitget",
            Self::Gate => "Gate",
            Self::GateCrossEx => "Gate CrossEx",
            Self::Hyperliquid => "Hyperliquid",
            Self::Aster => "Aster",
            Self::Kraken => "Kraken",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Binance => "binance",
            Self::Okx => "okx",
            Self::Bybit => "bybit",
            Self::Bitget => "bitget",
            Self::Gate => "gate",
            Self::GateCrossEx => "gate_cross_ex",
            Self::Hyperliquid => "hyperliquid",
            Self::Aster => "aster",
            Self::Kraken => "kraken",
        }
    }
}
