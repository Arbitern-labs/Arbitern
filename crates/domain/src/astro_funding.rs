//! Astro 整点估算资金费的可恢复仓位快照。
//!
//! 后台服务冻结仍存在卡片的原生腿、带方向数量及利润分类，跨短暂重启继续同一小时计算；
//! 本模型不代表交易所真实扣款，不参与订单、Episode 或账户余额。

use crate::{AstroProfitKind, HedgingLeg};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AstroFundingSnapshot {
    pub timestamp_ns: i64,
    pub cards: Vec<AstroFundingCard>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AstroFundingCard {
    pub hedging: String,
    pub kind: AstroProfitKind,
    pub legs: Vec<AstroFundingLeg>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AstroFundingLeg {
    pub leg: HedgingLeg,
    /// Funding cash-flow sign: negative for long, positive for short; native base units.
    #[serde(with = "rust_decimal::serde::str")]
    pub signed_quantity: Decimal,
}
