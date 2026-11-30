//! Hyperliquid Spot/Futures 账户产品共用的私有客户端、快照映射与单次事件流机制。
//! 产品 Adapter 拥有账户身份和生命周期入口；公共行情与订单执行不属于这里。

pub(crate) mod account;
pub(crate) mod account_stream;
