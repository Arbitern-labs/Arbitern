//! 按产品导出 Kraken 订单准备、提交、恢复与执行历史 Adapter。
//! 产品模块保留 Spot/Futures 端点、确认和杠杆语义，仅复用共享签名与协议能力。
//! 本模块不负责账户事件流、公开行情或目录刷新。

pub(crate) mod futures;
pub(crate) mod shared;
pub(crate) mod spot;
