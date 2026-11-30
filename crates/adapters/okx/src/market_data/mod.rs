//! OKX 公共行情功能及其产品实现。
//!
//! 各产品实例独立持有订阅、队列、重连和停止状态；跨产品复用只限于无状态协议构件。

pub(crate) mod cross_margin;
pub(crate) mod shared;
pub(crate) mod spot;
pub(crate) mod swap;
