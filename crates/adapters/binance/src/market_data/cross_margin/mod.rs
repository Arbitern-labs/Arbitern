//! Binance Cross Margin 公共行情产品实现。

mod interest;
mod interest_protocol;
mod market_data;

pub use market_data::BinanceCrossMarginMarketDataAdapter;
