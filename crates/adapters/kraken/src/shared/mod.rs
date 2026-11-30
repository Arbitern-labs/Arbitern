//! Kraken 跨功能共享的不可变凭据、资产身份与 REST 信封分类。
//! 各功能输入原生凭据、资产或响应，得到统一值或错误；本模块不持有跨产品订阅或账户生命周期。
pub(crate) mod assets;
pub(crate) mod credentials;
pub(crate) mod response;
