//! Binance Stock/Equity 公共行情产品实现。

mod market_data;
mod ws;

pub use market_data::{BinanceStockMarketDataAdapter, new};
