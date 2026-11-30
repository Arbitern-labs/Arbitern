//! 按产品导出 Kraken 账户快照与私有事件流 Adapter。
//! Spot 与 Futures 使用独立产品入口和凭据范围，共享客户端不会合并产品状态。
//! 本模块不负责公开行情、目录发现或订单执行。

pub(crate) mod futures;
pub(crate) mod shared;
pub(crate) mod spot;
