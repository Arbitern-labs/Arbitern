//! Binance 账户同步功能及其产品实现。
//!
//! 每个产品拥有独立的快照与私有事件生命周期；只共享无状态解析和认证能力。

pub(crate) mod cross_margin;
pub(crate) mod shared;
pub(crate) mod spot;
pub(crate) mod stock;
pub(crate) mod usdm_futures;
