//! 按产品导出 Hyperliquid 订单准备、提交、恢复与执行历史 Adapter。
//! 产品模块保留资产索引、风险档位和杠杆语义，共享签名订单 client 位于 `shared`。
//! 本模块不负责账户事件流、公开行情或目录刷新。

pub(crate) mod futures;
pub(crate) mod shared;
pub(crate) mod spot;
