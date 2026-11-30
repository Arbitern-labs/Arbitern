//! 按产品导出 Bybit 账户快照与私有事件流 Adapter。
//! 每个产品拥有独立的账户同步入口，底层私有流解码可复用 `account::shared` 中的单次会话函数。
//! 本模块不负责公开行情、目录发现或订单执行。

pub(crate) mod cross_margin;
pub(crate) mod futures;
pub(crate) mod shared;
pub(crate) mod spot;
