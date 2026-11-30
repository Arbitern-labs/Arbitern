//! 暴露 Hyperliquid Futures 订单适配器；产品实现位于 `order.rs`，共享执行协议不在此声明。

mod order;
pub use order::*;
