//! 按产品导出 Bitget 订单准备、提交、恢复与执行历史 Adapter。
//! 产品模块保留 Classic/UTA 与市场专属确认语义，仅共享无状态协议辅助能力。
//! 本模块不负责账户事件流、公开行情或目录刷新。

pub(crate) mod futures;
pub(crate) mod open_orders;
pub(crate) mod shared;
pub(crate) mod spot;
