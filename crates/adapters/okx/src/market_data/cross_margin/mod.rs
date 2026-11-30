//! OKX Cross Margin 公共行情产品实现。

mod market_data;

pub use market_data::{OkxCrossMarginMarketDataAdapter, new as new_market_data_adapter};
