//! OKX Swap 公共行情产品实现（含一次性溢价/费率历史读取）。

mod market_data;
pub(crate) mod protocol;
mod rate_history;
pub(crate) mod reference;
pub(crate) mod rest_protocol;

pub use market_data::{OkxError, OkxSwapMarketDataAdapter};
