//! Gate 与 `CrossEx` 账户产品共用的快照解析和单次私有流机制。
//! 产品 Adapter 拥有凭据、请求范围与生命周期入口；本模块不处理公共行情或订单执行。

pub(crate) mod account;
pub(crate) mod account_stream;
