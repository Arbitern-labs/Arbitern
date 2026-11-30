//! OKX 订单执行与历史功能及其产品实现。
//!
//! 下单、查询、撤单、准备和历史查询按产品隔离；签名客户端位于跨功能共享子模块。

pub(crate) mod cross_margin;
pub(crate) mod shared;
pub(crate) mod spot;
pub(crate) mod swap;
