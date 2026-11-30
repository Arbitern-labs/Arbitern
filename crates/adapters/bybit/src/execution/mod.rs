//! 按产品导出 Bybit 订单准备、提交、恢复与执行历史 Adapter。
//! 产品模块保留各自的端点、风险和确认语义，仅通过 `execution::shared` 复用无状态历史辅助能力。
//! 本模块不负责账户事件流、公开行情或目录刷新。

pub(crate) mod cross_margin;
pub(crate) mod futures;
pub(crate) mod shared;
pub(crate) mod spot;
