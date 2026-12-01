//! Binance 多产品行情、账户与订单 Adapter crate 入口。
//!
//! 本 crate 组织 Spot、Cross Margin、Stock 和 USDⓈ-M Futures 的独立生命周期，并导出应用装配所需
//! 的目录、诊断和产品 Adapter；功能目录只组合产品实现，`shared` 仅提供无状态复用，不在这里
//! 持有运行时状态。

mod account;
mod diagnostics;
mod discovery;
mod execution;
mod market_data;
mod shared;

pub use account::cross_margin::BinanceCrossMarginAccountAdapter;
pub use account::spot::BinanceSpotAccountAdapter;
pub use account::stock::BinanceStockAccountAdapter;
pub use account::usdm_futures::BinanceUsdmFuturesAccountAdapter;
pub use diagnostics::connection::{
    BinanceApiPermissions, BinanceConnectionDiagnostics, BinanceConnectionDiagnosticsAdapter,
};
pub use discovery::catalog::BinancePairCatalogAdapter;
pub use execution::spot::BinanceSpotOrderAdapter;
pub use execution::stock::BinanceStockOrderAdapter;
pub use execution::usdm_futures::BinanceUsdmFuturesOrderAdapter;
pub use market_data::cross_margin::BinanceCrossMarginMarketDataAdapter;
pub use market_data::shared::session::BinanceError;
pub use market_data::spot::BinanceSpotMarketDataAdapter;
pub use market_data::stock::{BinanceStockMarketDataAdapter, new as new_stock_market_data_adapter};
pub use market_data::usdm_futures::BinanceUsdmFuturesMarketDataAdapter;
pub use shared::private::BinanceCredentials;

mod venue_module;
pub use venue_module::MODULE;
