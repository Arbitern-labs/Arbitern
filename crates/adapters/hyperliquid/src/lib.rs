//! 提供 Hyperliquid Adapter crate 的公共入口，导出目录、诊断以及 Spot/Futures 产品实现。
//! 上层应用从这里取得端口实现和凭据类型；本模块不负责运行时装配、策略计算或状态持久化。

mod account;
mod diagnostics;
mod discovery;
mod execution;
mod market_data;
mod shared;

pub use account::{futures::HyperliquidFuturesAccountAdapter, spot::HyperliquidSpotAccountAdapter};
pub use diagnostics::account::{
    HyperliquidConnectionDiagnostics, HyperliquidConnectionDiagnosticsAdapter,
};
pub use discovery::catalog::HyperliquidPairCatalogAdapter;
pub use execution::shared::order::HyperliquidAssetSpec;
pub use execution::{futures::HyperliquidFuturesOrderAdapter, spot::HyperliquidSpotOrderAdapter};
pub use market_data::{
    futures::{HyperliquidFuturesMarketDataAdapter, new as new_futures_market_data_adapter},
    spot::{HyperliquidSpotMarketDataAdapter, new as new_spot_market_data_adapter},
};
pub use shared::credentials::HyperliquidCredentials;

mod venue_module;
pub use venue_module::MODULE;
