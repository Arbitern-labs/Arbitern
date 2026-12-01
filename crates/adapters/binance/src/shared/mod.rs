//! Binance 跨功能复用的认证、签名与单次传输能力。
//!
//! 输入请求构造所需的认证与公开目录参数，提供无状态签名和传输约束；
//! 这里不保存订阅、队列、重连或账户运行时状态，产品实例由所属功能目录独立创建。

pub(crate) mod broker;
pub(crate) mod private;

// Full public catalogs can exceed 2 MB; they must not inherit the short private-request timeout.
pub(crate) const PUBLIC_CATALOG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
