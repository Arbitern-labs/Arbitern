//! 暴露 Hyperliquid Futures 账户适配器；产品实现位于 `account.rs`，共享账户协议不在此声明。

mod account;
pub(crate) mod protocol;
pub use account::*;
