//! 构造身份独立的 OKX Cross Margin 公共行情 Adapter，并复用 Spot 的公开 ticker 协议实现。
//! 输入是 Cross Margin 订阅，输出带独立 `MarketType`/`PairId` 的帧；不得与 Spot 共享运行时状态或队列。

use crate::market_data::spot::market_data::{OkxSpotMarketDataAdapter, new_with_market_type};
use arb_domain::MarketType;
use arb_ports::AdapterStatus;
use tokio::sync::mpsc;

pub type OkxCrossMarginMarketDataAdapter = OkxSpotMarketDataAdapter;

#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> OkxCrossMarginMarketDataAdapter {
    new_with_market_type(status, MarketType::CrossMargin)
}
