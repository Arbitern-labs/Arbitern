//! 暴露 Kraken Futures 公共行情数据源；产品实现位于 `source.rs`，轮询生命周期不在此声明。

mod source;
pub use source::*;
