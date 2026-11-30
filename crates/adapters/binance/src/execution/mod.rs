//! Binance 订单执行与历史功能及其产品实现。
//!
//! 下单、查询、撤单、恢复和执行历史均按产品隔离；签名和无状态历史工具位于共享子模块。

pub(crate) mod cross_margin;
pub(crate) mod shared;
pub(crate) mod spot;
pub(crate) mod stock;
pub(crate) mod usdm_futures;
