//! Aster 公共行情功能目录，按产品组织公共会话和统一行情事件。
//! 产品共享运行时保留各产品会话状态；账户、订单和目录发现位于其他功能目录。

pub mod futures;
mod shared;
pub mod spot;
