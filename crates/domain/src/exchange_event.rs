//! 进程内交易所成交广播与运行告警的统一领域载荷。
//!
//! 输入是已归一化的成交、Hedging 腿和故障阶段，输出与传输无关的事件值对象；事件扇出、冷却、
//! 日志记录、账本持久化和 Episode 归属不属于本模块。

use crate::{HedgingLeg, TradeFill};
use serde::{Deserialize, Serialize};

/// One globally observable private fill, independent from Episode assignment.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ExchangeFillEvent {
    pub fill: TradeFill,
    pub leg: HedgingLeg,
}

/// `arbitern` 0.0.80's four execution-alert stages.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExchangeAlertStage {
    Strategy,
    Book,
    Prepare,
    Place,
}

/// A cooldown-filtered execution alert emitted for one concrete account market leg.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct ExchangeAlert {
    pub leg: HedgingLeg,
    pub stage: ExchangeAlertStage,
    pub reason: String,
    /// JavaScript-compatible Unix timestamp in milliseconds, matching `arbitern`'s public contract.
    pub timestamp_ms: i64,
}
