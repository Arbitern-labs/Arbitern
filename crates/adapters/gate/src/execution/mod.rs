//! Gate 执行功能目录，按 Gate 与 `CrossEx` 产品组织下单、撤单和历史恢复。
//! 子模块维护订单端口生命周期并解析执行响应；账户快照、公共行情和目录发现不属于此处。

pub mod cross_ex;
pub mod gate;
pub(crate) mod shared;
