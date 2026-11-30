//! Aster 账户功能目录，按产品暴露隔离的 Futures 与 Spot 账户状态。
//! 共享运行时仅承载协议解析和生命周期协调；行情、目录与订单职责位于其他功能目录。

pub mod futures;
mod shared;
pub mod spot;
