//! OKX 账户同步功能及其产品实现。
//!
//! 每个产品通过独立包装器固定市场类型，并复用账户同步共用客户端而不共享运行时状态。

pub(crate) mod cross_margin;
pub(crate) mod shared;
pub(crate) mod spot;
pub(crate) mod swap;
