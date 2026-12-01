//! Bitget 交易所适配器 crate 的公共门面。
//! 对外导出目录、诊断、凭据以及隔离的 Spot/Futures 行情、账户和订单适配器。
//! 线协议解析和私有实现细节保留在产品模块与 `shared` 边界之后。
mod account;
mod diagnostics;
mod discovery;
mod execution;
mod market_data;
mod shared;

/// Bitget derivative products supported by the arbitern Futures product.
///
/// Coin-margined/inverse contracts are intentionally outside this repository's product
/// surface, so full account/order recovery must cover both supported stablecoin categories
/// without deriving the query set from the currently loaded symbol catalog.
pub(crate) const FUTURES_PRODUCT_TYPES: [&str; 2] = ["USDT-FUTURES", "USDC-FUTURES"];

pub use account::{futures::BitgetFuturesAccountAdapter, spot::BitgetSpotAccountAdapter};
pub use diagnostics::account::{
    BitgetAccountMode, BitgetApiPermissions, BitgetConnectionDiagnostics,
    BitgetConnectionDiagnosticsAdapter,
};
pub use discovery::catalog::BitgetPairCatalogAdapter;
pub use execution::{futures::BitgetFuturesOrderAdapter, spot::BitgetSpotOrderAdapter};
pub use market_data::{
    futures::{BitgetFuturesMarketDataAdapter, new as new_futures_market_data_adapter},
    spot::{BitgetSpotMarketDataAdapter, new as new_spot_market_data_adapter},
};
pub use shared::private::BitgetCredentials;

mod venue_module;
pub use venue_module::MODULE;
