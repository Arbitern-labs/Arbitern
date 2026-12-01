//! `arb-engine` 二进制入口和应用模块清单。
//!
//! 本模块只安装 Tokio 入口，显式执行 `Application::bootstrap`，再运行到收到 Ctrl-C
//! （所有平台）或 SIGTERM（Unix）停止信号。
//! 它不装配具体 Adapter、不读取配置，也不包含业务循环；初始化、动态配置和运行状态分别
//! 由 `application`、`dynamic_config` 与 `runtime_status` 承担。

mod account_bootstrap;
mod account_discovery;
mod account_runtime;
mod account_store;
mod account_verifier;
mod application;
mod architecture_contract;
mod auth;
mod card_funding_runtime;
mod clock_runtime;
mod config;
mod control_api;
mod diagnostic_journal;
mod dynamic_config;
mod episode_runtime;
mod hedging_runtime;
mod instrument_status_runtime;
mod log_runtime;
mod market_pipeline_runtime;
mod market_stats;
mod minute_candle_cache;
mod pair_catalog_runtime;
mod repair_runtime;
mod runtime_status;
mod runtime_support;
mod shutdown_signal;
mod spread_history_runtime;
mod stable_fx_runtime;
mod subscription_registry;
#[cfg(test)]
mod test_support;
mod trade_trace;
mod trading_reset;
mod venue_registry;

use anyhow::Result;
use application::Application;

#[tokio::main]
async fn main() -> Result<()> {
    // 显式保留初始化结果，便于 IDE 分别解析、跳转和断点调试两个生命周期阶段。
    let application: Application = Application::bootstrap().await?;
    application.run_until_shutdown().await
}
