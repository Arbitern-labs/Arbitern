//! Aster 公开行情与账户 Adapter。
//!
//! Aster 使用一个 EVM API Wallet 私钥。所有私有 REST 请求都把
//! `signer`、微秒 `nonce` 和 EIP-712 `signature` 追加到查询串；账户 ID 是该私钥
//! 派生的 Ethereum 地址。Futures 与 Spot 共用同一身份，但各自拥有独立快照和私有流。
//! crate 根只导出目录、诊断、行情、账户和订单端口；应用装配、策略计算与持久化不属于本模块。

pub mod account;
pub mod diagnostics;
pub mod discovery;
pub mod execution;
pub mod market_data;
mod shared;

pub use account::futures::AsterFuturesAccountAdapter;
pub use account::spot::AsterSpotAccountAdapter;
pub use diagnostics::account::{AsterConnectionDiagnostics, AsterConnectionDiagnosticsAdapter};
pub use discovery::catalog::AsterPairCatalogAdapter;
pub use execution::futures::AsterFuturesOrderAdapter;
pub use execution::spot::AsterSpotOrderAdapter;
pub use market_data::futures::AsterFuturesMarketDataAdapter;
pub use market_data::spot::AsterSpotMarketDataAdapter;
pub use shared::private::AsterCredentials;

mod venue_module;
pub use venue_module::MODULE;
