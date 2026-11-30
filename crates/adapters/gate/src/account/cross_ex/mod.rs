//! Gate `CrossEx` 账户产品模块，复用 Gate 账户语义但保留 `CrossEx` 身份。
//! 子模块只负责账户快照和私有流；`CrossEx` 公共行情、目录及订单在对应功能目录中实现。

pub mod cross_margin;
pub mod futures;
pub mod spot;
pub mod swap;
