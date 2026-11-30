//! Gate 与 `CrossEx` 行情产品共用的无状态协议和元数据解析。
//! 产品 Source/Adapter 拥有轮询、WebSocket、队列和关闭生命周期；私有账户与执行不属于这里。

pub(crate) mod bbo_protocol;
pub(crate) mod metadata;
pub(crate) mod minute_candles;
pub(crate) mod protocol;
pub(crate) mod rate_history;
