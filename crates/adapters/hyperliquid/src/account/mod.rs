//! 按产品导出 Hyperliquid 账户快照与私有事件流 Adapter。
//! 每个产品拥有独立账户同步入口，共享客户端只按传入的账户身份读取事实。
//! 本模块不负责公开行情、目录发现或订单执行。

pub(crate) mod futures;
pub(crate) mod shared;
pub(crate) mod spot;
