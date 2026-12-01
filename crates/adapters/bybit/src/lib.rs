//! Bybit 交易所适配器 crate 的公共门面。
//! 对外导出目录、诊断、凭据以及支持的 Spot、Cross Margin 和线性 Futures 适配器。
//! 协议解析器、签名辅助能力和产品内部实现保留在各自模块边界之后。
mod account;
mod diagnostics;
mod discovery;
mod execution;
mod market_data;
mod shared;

pub use account::{
    cross_margin::BybitCrossMarginAccountAdapter, futures::BybitFuturesAccountAdapter,
    spot::BybitSpotAccountAdapter,
};
pub use diagnostics::account::{BybitConnectionDiagnostics, BybitConnectionDiagnosticsAdapter};
pub use discovery::catalog::BybitPairCatalogAdapter;
pub use execution::{
    cross_margin::BybitCrossMarginOrderAdapter, futures::BybitFuturesOrderAdapter,
    spot::BybitSpotOrderAdapter,
};
pub use market_data::{
    futures::{BybitFuturesMarketDataAdapter, new as new_futures_market_data_adapter},
    spot::{BybitSpotMarketDataAdapter, new as new_spot_market_data_adapter},
};

pub use shared::private::BybitCredentials;

mod venue_module;
pub use venue_module::MODULE;
