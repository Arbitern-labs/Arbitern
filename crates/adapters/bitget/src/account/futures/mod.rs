//! Bitget USDT-Futures 账户产品边界：快照、余额、仓位及私有事件流。
//! 本目录只导出该产品的账户实现；公开行情、订单执行和其他市场产品由相邻功能目录负责。
//! 账户流的跨产品无状态辅助位于 `account::shared`，本目录不拥有共享凭据或轮询生命周期。
mod account;
pub(crate) mod protocol;
pub use account::*;
