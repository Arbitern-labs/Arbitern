//! Bybit Cross Margin 执行产品边界：订单提交与恢复。
//! 本目录只导出该产品的订单实现；账户事件流、公开行情和线性 Futures 执行由相邻功能目录负责。
//! 本目录不拥有跨产品协议共享状态或执行生命周期。
mod order;
pub use order::*;
