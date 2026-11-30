//! OKX Spot 公共行情产品实现。

pub(crate) mod market_data;

pub use market_data::{OkxSpotMarketDataAdapter, new};
