//! Kraken 交易所适配器 crate 的公共门面。
//! 对外导出目录、凭据、诊断以及隔离的 Spot/Futures 行情、账户和订单适配器。
//! 共享协议和签名传输细节保留在 crate 的内部模块中。
mod account;
mod diagnostics;
mod discovery;
mod execution;
mod market_data;
mod shared;

pub use account::{futures::KrakenFuturesAccountAdapter, spot::KrakenSpotAccountAdapter};
pub use diagnostics::account::{KrakenConnectionDiagnostics, KrakenConnectionDiagnosticsAdapter};
pub use discovery::catalog::KrakenPairCatalogAdapter;
pub use execution::{futures::KrakenFuturesOrderAdapter, spot::KrakenSpotOrderAdapter};
pub use market_data::{
    futures::{KrakenFuturesMarketDataAdapter, new as new_futures_market_data_adapter},
    spot::{KrakenSpotMarketDataAdapter, new as new_spot_market_data_adapter},
};
pub use shared::credentials::KrakenCredentials;

mod venue_module;
pub use venue_module::MODULE;
