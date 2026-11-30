//! Kraken Spot/Futures 行情产品共用的 WS/REST 协议与元数据解析。
//! 产品 Source 独占别名缓存和 WS 协议实例；私有账户与订单执行不属于这里。

pub(crate) mod bbo_protocol;
pub(crate) mod funding_history;
pub(crate) mod metadata;
pub(crate) mod minute_candles;
pub(crate) mod protocol;
