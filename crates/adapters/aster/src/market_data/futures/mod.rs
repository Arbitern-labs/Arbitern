//! Aster Futures 公共行情产品入口。
//! 本模块导出拥有独立队列、订阅状态与关闭生命周期的 Adapter；共享连接算法位于相邻 shared 模块。

pub(super) mod protocol;
mod runtime;

pub use runtime::AsterFuturesMarketDataAdapter;
