//! Binance USDⓈ-M Futures 公共行情产品实现。

mod market_data;
mod rest;
pub(crate) mod rest_protocol;

pub use market_data::BinanceUsdmFuturesMarketDataAdapter;
