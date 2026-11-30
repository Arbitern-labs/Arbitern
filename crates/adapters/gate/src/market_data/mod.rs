//! Gate 公共行情功能目录，按 Gate 与 `CrossEx` 来源组织会话、路由和产品行情适配器。
//! 共享解析模块只归一化外部协议；账户、执行和目录发现位于其他功能目录。

pub mod cross_ex;
pub mod gate;
pub(crate) mod shared;
