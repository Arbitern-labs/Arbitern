//! Gate 交易所 Adapter crate 的公开入口，按目录、行情、账户、执行、诊断和共享协议组织外部适配。
//! 应用通过这里导出的端口创建 Gate 与 Gate `CrossEx` 生命周期实例；策略、共享行情存储和账户编排不属于本 crate。

pub mod account;
pub mod diagnostics;
pub mod discovery;
pub mod execution;
pub mod market_data;
mod shared;

pub use account::cross_ex::cross_margin::GateCrossExCrossMarginAccountAdapter;
pub use account::cross_ex::futures::GateCrossExFuturesAccountAdapter;
pub use account::cross_ex::spot::GateCrossExSpotAccountAdapter;
pub use account::cross_ex::swap::GateCrossExSwapAccountAdapter;
pub use account::gate::cross_margin::GateCrossMarginAccountAdapter;
pub use account::gate::futures::GateFuturesAccountAdapter;
pub use account::gate::spot::GateSpotAccountAdapter;
pub use account::gate::stock::GateStockAccountAdapter;
pub use account::gate::swap::GateSwapAccountAdapter;
pub use account::gate::usdm_futures::GateUsdmFuturesAccountAdapter;
pub use diagnostics::gate::{
    GateConnectionDiagnostics, GateConnectionDiagnosticsAdapter, GateCrossExConnectionDiagnostics,
};
pub use discovery::cross_ex::GateCrossExPairCatalogAdapter;
pub use discovery::gate::GatePairCatalogAdapter;
pub use execution::cross_ex::cross_margin::GateCrossExCrossMarginOrderAdapter;
pub use execution::cross_ex::futures::GateCrossExFuturesOrderAdapter;
pub use execution::cross_ex::spot::GateCrossExSpotOrderAdapter;
pub use execution::cross_ex::swap::GateCrossExSwapOrderAdapter;
pub use execution::gate::cross_margin::GateCrossMarginOrderAdapter;
pub use execution::gate::futures::GateFuturesOrderAdapter;
pub use execution::gate::spot::GateSpotOrderAdapter;
pub use execution::gate::stock::GateStockOrderAdapter;
pub use execution::gate::swap::GateSwapOrderAdapter;
pub use execution::gate::usdm_futures::GateUsdmFuturesOrderAdapter;
pub use market_data::cross_ex::CrossExRouteTable;
pub use market_data::cross_ex::futures::{
    GateCrossExFuturesMarketDataAdapter, new as new_cross_ex_futures_market_data_adapter,
    new_with_scan as new_cross_ex_futures_market_data_adapter_with_scan,
};
pub use market_data::cross_ex::spot::{
    GateCrossExSpotMarketDataAdapter, new as new_cross_ex_spot_market_data_adapter,
    new_with_scan as new_cross_ex_spot_market_data_adapter_with_scan,
};
pub use market_data::gate::futures::{
    GateFuturesMarketDataAdapter, new as new_futures_market_data_adapter,
};
pub use market_data::gate::spot::{GateSpotMarketDataAdapter, new as new_spot_market_data_adapter};
pub use market_data::gate::stock::{
    GateStockMarketDataAdapter, new as new_stock_market_data_adapter,
};
pub use shared::private::{GateContractSpec, GateCredentials, GateCrossExContractSpec};

mod venue_module;
pub use venue_module::MODULE;

mod cross_ex_venue_module;
pub use cross_ex_venue_module::MODULE as CROSS_EX_MODULE;
