//! Gate 跨功能共享认证与签名值对象。
//! 账户、行情和执行共享机制分别位于对应功能目录；本模块不持有产品运行状态或业务生命周期。

pub(crate) mod broker;
pub(crate) mod private;
