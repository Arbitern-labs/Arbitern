//! Binance 公共行情功能及其产品实现。
//!
//! 产品行情实例独立持有订阅、队列、重连和停止状态；共享子模块只提供无状态协议或构件。

pub(crate) mod cross_margin;
pub(crate) mod shared;
pub(crate) mod spot;
pub(crate) mod stock;
pub(crate) mod usdm_futures;
