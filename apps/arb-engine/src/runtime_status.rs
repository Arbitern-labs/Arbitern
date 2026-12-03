//! 进程运行状态观察、Store 预热和可选固定监控 Worker 生命周期。
//!
//! 本模块可按启动配置启动 `PairStrategyWorker`，汇总活动路由数、Adapter/策略状态，
//! 并在有行情 owner 时等待 `TickStore` 与 `MarketStore` 预热，无 owner 时明确等待配置。
//! 它只观察已经装配好的组件并处理 Ctrl-C/SIGTERM 停止信号，不读取配置、不构造 Adapter，
//! 也不负责账户、动态订阅或 HTTP 控制面的初始化。

use crate::{market_pipeline_runtime::MarketPipelineManager, shutdown_signal::ShutdownSignal};
use anyhow::{Context, Result};
use arb_engine_core::{
    MarketChangeHub, MarketStore, PairStrategySpec, PairStrategyState, PairStrategyWorker,
    PairStrategyWorkerError, TickStore,
    anomaly_tracker::{AnomalyAction, DataAnomaly},
};
use arb_ports::AdapterStatus;
use std::sync::Arc;
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

pub(crate) struct RunningPairStrategy {
    pub(crate) spec: PairStrategySpec,
    pub(crate) state: watch::Receiver<PairStrategyState>,
    task: JoinHandle<std::result::Result<(), PairStrategyWorkerError>>,
}

impl RunningPairStrategy {
    pub(crate) async fn join(self) -> Result<()> {
        self.task
            .await
            .context("固定监控任务异常退出")?
            .map_err(|error| anyhow::anyhow!(error.to_string()))
    }
}

/// 为固定双腿分别订阅 MarketChangeHub，再把只携带版本的唤醒交给策略 Worker。
pub(crate) async fn start_pair_strategy(
    spec: PairStrategySpec,
    store: Arc<TickStore>,
    changes: Arc<MarketChangeHub>,
    shutdown: &CancellationToken,
) -> Result<RunningPairStrategy> {
    let first_updates = changes
        .subscribe(spec.first_pair_id)
        .await
        .context("固定监控的第一条市场腿未注册")?;
    let second_updates = changes
        .subscribe(spec.second_pair_id)
        .await
        .context("固定监控的第二条市场腿未注册")?;
    let (state_tx, state) = watch::channel(PairStrategyState::WaitingForMarketData);
    let worker =
        PairStrategyWorker::new(spec.clone(), store, first_updates, second_updates, state_tx);
    let task = tokio::spawn(worker.run(shutdown.clone()));
    Ok(RunningPairStrategy { spec, state, task })
}

pub(crate) async fn wait_for_shutdown(
    status_rx: &mut mpsc::Receiver<AdapterStatus>,
    tick_store: &TickStore,
    market_store: &MarketStore,
    pipelines: &MarketPipelineManager,
    strategy_state: &mut Option<watch::Receiver<PairStrategyState>>,
) -> Result<()> {
    let mut warmup_check = tokio::time::interval(std::time::Duration::from_millis(100));
    warmup_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut shutdown_signal = ShutdownSignal::new().context("安装进程停止信号监听器")?;
    let mut active_routes = pipelines.active_count().await;
    let mut market_ready = false;
    let mut strategy_ready = strategy_state.is_none();
    loop {
        tokio::select! {
            status = status_rx.recv() => match status {
                Some(AdapterStatus { venue, market_type, state: arb_ports::AdapterState::DataAnomaly { symbol, error } }) => {
                    market_store.anomalies().record(DataAnomaly {
                        venue, market: market_type, symbol, field: error.field.into(), kind: error.kind,
                        action: AnomalyAction::Dropped,
                    });
                }
                Some(status) => tracing::debug!(?status, "行情 Adapter 状态已变化"),
                None => break,
            },
            signal_result = shutdown_signal.recv() => {
                let _signal = signal_result?;
                break;
            }
            _ = warmup_check.tick() => {
                let next_active_routes = pipelines.active_count().await;
                if next_active_routes == 0 {
                    if active_routes != 0 {
                        println!("所有行情 owner 已清空，实时行情管线已经停止；系统正在等待新配置");
                    }
                    market_ready = false;
                } else if next_active_routes != active_routes {
                    println!("检测到 {next_active_routes} 条活动行情路由，正在等待 TickStore 与 MarketStore 预热");
                    market_ready = false;
                }
                active_routes = next_active_routes;
                if active_routes > 0
                    && !market_ready
                    && tick_store.is_warm().await
                    && market_store.is_warm().await
                {
                    market_ready = true;
                    println!("共享 TickStore 与 MarketStore 预热完成，交易驱动层可以开始消费；按 Ctrl-C 或发送 SIGTERM 停止");
                }
            }
            changed = async {
                match strategy_state.as_mut() {
                    Some(state) => state.changed().await,
                    None => std::future::pending().await,
                }
            }, if !strategy_ready => {
                if changed.is_err() {
                    strategy_ready = true;
                    println!("固定监控已停用；行情与控制服务继续运行");
                    continue;
                }
                let Some(state) = strategy_state.as_ref() else {
                    continue;
                };
                if let PairStrategyState::Evaluated(evaluation) = &*state.borrow() {
                    strategy_ready = true;
                    println!(
                        "固定策略首次评估完成：{}，方向={:?}，毛价差={}",
                        evaluation.opportunity_id,
                        evaluation.preferred_direction,
                        evaluation.preferred_gross_edge,
                    );
                }
            }
        }
    }
    Ok(())
}
