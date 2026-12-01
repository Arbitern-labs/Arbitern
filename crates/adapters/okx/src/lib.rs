//! 提供 OKX Adapter crate 的公共入口，导出目录、诊断及 Spot、Cross Margin、Swap 产品实现。
//! 上层应用从这里取得端口实现和凭据类型；本模块不负责生产装配、策略计算或状态持久化。

mod account;
mod diagnostics;
mod discovery;
mod execution;
mod market_data;
mod shared;

pub use account::cross_margin::OkxCrossMarginAccountAdapter;
pub use account::spot::OkxSpotAccountAdapter;
pub use account::swap::OkxSwapAccountAdapter;
pub use diagnostics::connection::{OkxConnectionDiagnostics, OkxConnectionDiagnosticsAdapter};
pub use discovery::catalog::OkxPairCatalogAdapter;
pub use execution::cross_margin::OkxCrossMarginOrderAdapter;
pub use execution::spot::OkxSpotOrderAdapter;
pub use execution::swap::{OkxSwapContractSpec, OkxSwapOrderAdapter};
pub use market_data::cross_margin::{
    OkxCrossMarginMarketDataAdapter,
    new_market_data_adapter as new_cross_margin_market_data_adapter,
};
pub use market_data::spot::{OkxSpotMarketDataAdapter, new as new_spot_market_data_adapter};
pub use market_data::swap::{OkxError, OkxSwapMarketDataAdapter};
pub use shared::credentials::OkxCredentials;

mod venue_module;
pub use venue_module::MODULE;
