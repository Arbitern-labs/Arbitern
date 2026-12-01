//! OKX 跨功能共享的不可变凭据与认证时间戳编码。
//! 输入凭据和时间，为账户与执行模块提供值对象和 REST 认证格式；不持有产品状态、网络会话或生命周期。

pub(crate) mod auth;
pub(crate) mod broker;
pub(crate) mod credentials;
