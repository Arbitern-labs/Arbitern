//! Binance USDⓈ-M Futures 账户同步产品实现。

mod account;
pub(crate) mod protocol;

pub use account::BinanceUsdmFuturesAccountAdapter;
