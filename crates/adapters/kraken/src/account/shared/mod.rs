//! Kraken Spot/Futures 账户产品共用的签名客户端、快照解析与单次私有流机制。
//! 产品 Adapter 拥有凭据范围和生命周期入口；公共行情与订单执行不属于这里。

pub(crate) mod account;
pub(crate) mod account_stream;
