//! Gate 账户同步模块，按 Gate 与 `CrossEx` 身份暴露各产品账户端口。
//! 快照和私有流由共享实现接收外部响应并更新生命周期状态；下单、行情和目录职责不属于本模块。

pub mod cross_ex;
pub mod gate;
pub(crate) mod shared;
