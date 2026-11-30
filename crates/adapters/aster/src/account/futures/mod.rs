//! Aster Futures 账户产品入口，导出独立快照与私有流 Adapter。
//! 具体会话装配位于 account.rs；Spot、公共行情和订单执行不属于本模块。

mod account;

pub use account::AsterFuturesAccountAdapter;
