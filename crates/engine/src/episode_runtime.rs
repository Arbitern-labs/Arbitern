//! Episode 后台任务的调度、监督与生命周期管理。
//!
//! 本模块启动并持有 Settler 与 Reconciler 循环，提供固定调度周期、失败退避、可取消等待
//! 和优雅 join。它只负责编排 Engine 服务，不判断 Episode 如何归属、何时 Settling/Closed，
//! 也不直接读取交易所历史；这些业务规则和外部能力分别由 Engine 与 Port 实现。
//! 唯一的卡片动作是“单回合”：Settler 确认某张卡片持平进入结算后，若该卡片打开了单回合，
//! 就按人工全平完成时的同一方式停用卡片（持久状态与运行时状态）。它在 2 秒后台循环里执行，
//! 不进入 Tick→place 热路径，也不作为下单放行条件。

use crate::{
    EpisodeReconciler, EpisodeReconciliationAction, EpisodeSettlementAction, EpisodeSettler,
    RuntimeHedgingStore,
};
use anyhow::{Context, Result};
use arb_domain::HedgingStatus;
use arb_ports::{ControlStatePort, EpisodeStatePort};
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

// 保留原有日志过滤目标和未指定 event 的默认标识。
const LOG_TARGET: &str = "arb_engine::episode_runtime";

use crate::runtime_support::{WorkerBackoff, unix_timestamp_ns, wait_or_cancel};

/// Episode 后台任务的生命周期句柄。
///
/// Settler 可以在账户运行时装配完成前启动；Reconciler 依赖执行注册表，因此通过
/// [`EpisodeRuntime::start_reconciler`] 在后续装配阶段加入同一个生命周期句柄。
pub struct EpisodeRuntime {
    settler_task: JoinHandle<()>,
    reconciler_task: Option<JoinHandle<()>>,
}

impl EpisodeRuntime {
    /// 启动 Episode Settler 的 2 秒监督循环；进入结算的 Episode 交给单回合检查。
    #[must_use]
    pub fn start(
        settler: Arc<EpisodeSettler>,
        round_stop: Arc<RoundStop>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            settler_task: start_settler_loop(settler, round_stop, shutdown),
            reconciler_task: None,
        }
    }

    /// 将 Episode Settlement/Funding Reconciler 加入同一生命周期。
    ///
    /// Reconciler 的两个内部 Worker 会独立监督：Settlement 成功后每 2 秒运行一次，Funding
    /// 首次等待 10 秒、成功后每 60 秒核对已保存分摊并补拉 Open 资金费；任一失败只影响自己的退避序列。
    ///
    /// # Errors
    /// Reconciler 已经启动时返回错误。
    pub fn start_reconciler(
        &mut self,
        reconciler: Arc<EpisodeReconciler>,
        shutdown: CancellationToken,
    ) -> Result<()> {
        anyhow::ensure!(
            self.reconciler_task.is_none(),
            "episode reconciler runtime has already been started"
        );
        self.reconciler_task = Some(start_reconciler_loop(reconciler, shutdown));
        Ok(())
    }

    /// 广播取消后等待 Episode 任务退出，并把 Tokio task panic 传播给调用方。
    ///
    /// # Errors
    /// 任一任务未能正常 join 时返回错误。
    pub async fn join(self) -> Result<()> {
        self.settler_task
            .await
            .context("episode settler task panicked")?;
        if let Some(reconciler_task) = self.reconciler_task {
            reconciler_task
                .await
                .context("episode reconciler task panicked")?;
        }
        Ok(())
    }
}

/// 单回合：卡片一次建仓并全部平仓后自动停用。
pub struct RoundStop {
    episodes: Arc<dyn EpisodeStatePort>,
    control: Arc<dyn ControlStatePort>,
    runtime_hedgings: Arc<RuntimeHedgingStore>,
}

impl RoundStop {
    #[must_use]
    pub fn new(
        episodes: Arc<dyn EpisodeStatePort>,
        control: Arc<dyn ControlStatePort>,
        runtime_hedgings: Arc<RuntimeHedgingStore>,
    ) -> Self {
        Self {
            episodes,
            control,
            runtime_hedgings,
        }
    }

    /// Episode 已持平进入结算：卡片打开了单回合且仍在运行时，先持久停用，再同步运行时状态。
    /// 返回被停用的卡片 ID；其他情况不改变任何状态。
    async fn on_settling(&self, episode: &str) -> Result<Option<String>> {
        let Some(episode) = self.episodes.get_episode(episode).await? else {
            return Ok(None);
        };
        let _settings = self.runtime_hedgings.lock_settings().await;
        let Some(record) = self.control.load_hedging(&episode.hedging).await? else {
            return Ok(None);
        };
        if !stops_after_round(&record) {
            return Ok(None);
        }
        self.control.pause_card(&episode.hedging).await?;
        if let Some(shared) = self.runtime_hedgings.shared(&episode.hedging).await {
            shared.write().await.state.hedging.status = HedgingStatus::Disabled;
        }
        Ok(Some(episode.hedging))
    }
}

/// 打开了单回合且仍未停用的卡片，在本回合持平后需要停用。
fn stops_after_round(record: &arb_domain::HedgingRecord) -> bool {
    record.execution.stop_after_round
        && record.state.hedging.status != HedgingStatus::Disabled
        && !record.state.hedging.is_manual_close()
}

fn start_settler_loop(
    settler: Arc<EpisodeSettler>,
    round_stop: Arc<RoundStop>,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut backoff = WorkerBackoff::default();
        loop {
            // Settler 接收显式时间，便于 Engine 保持确定性和离线测试能力。
            let now_ns = unix_timestamp_ns().unwrap_or(0);
            let delay = match settler.iteration(now_ns).await {
                Ok(actions) => {
                    backoff.reset();
                    for action in actions {
                        log_settlement_action(&action);
                        if let EpisodeSettlementAction::BeganSettling { episode } = &action {
                            match round_stop.on_settling(episode).await {
                                Ok(Some(hedging)) => {
                                    tracing::info!(target: LOG_TARGET,
                                        event = "hedging.round.stopped",
                                        hedging,
                                        episode,
                                        "单回合已完成，卡片已停用"
                                    );
                                }
                                Ok(None) => {}
                                Err(error) => tracing::warn!(target: LOG_TARGET,
                                    event = "hedging.round.stop_failed",
                                    episode,
                                    %error,
                                    "单回合停用失败，下一次结算检查不会重试；请手动停用"
                                ),
                            }
                        }
                    }
                    std::time::Duration::from_secs(2)
                }
                Err(error) => {
                    let delay = backoff.failure_delay();
                    tracing::warn!(target: LOG_TARGET,
                        event = "episode.settler.failed",
                        %error,
                        retry_ms = delay.as_millis(),
                        "episode settler iteration failed; backing off"
                    );
                    delay
                }
            };
            if !wait_or_cancel(&shutdown, delay).await {
                break;
            }
        }
    })
}

fn start_reconciler_loop(
    reconciler: Arc<EpisodeReconciler>,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let settlement_reconciler = Arc::clone(&reconciler);
        let settlement_shutdown = shutdown.clone();
        let settlement = async move {
            let mut backoff = WorkerBackoff::default();
            loop {
                let now_ns = unix_timestamp_ns().unwrap_or(0);
                let delay = match settlement_reconciler.settlement_iteration(now_ns).await {
                    Ok(actions) => {
                        backoff.reset();
                        for action in actions {
                            log_reconciliation_action(&action);
                        }
                        std::time::Duration::from_secs(2)
                    }
                    Err(error) => {
                        let delay = backoff.failure_delay();
                        tracing::warn!(target: LOG_TARGET,
                            event = "episode.reconcile.failed",
                            %error,
                            retry_ms = delay.as_millis(),
                            "episode settlement reconciliation failed; backing off"
                        );
                        delay
                    }
                };
                if !wait_or_cancel(&settlement_shutdown, delay).await {
                    break;
                }
            }
        };

        let funding = async move {
            // arbitern Funder 启动后先等待 10 秒，再进入 60 秒正常周期/失败退避监督器。
            if !wait_or_cancel(&shutdown, std::time::Duration::from_secs(10)).await {
                return;
            }
            let mut backoff = WorkerBackoff::default();
            loop {
                let now_ns = unix_timestamp_ns().unwrap_or(0);
                let delay = match reconciler.funding_iteration(now_ns).await {
                    Ok(actions) => {
                        backoff.reset();
                        for action in actions {
                            log_reconciliation_action(&action);
                        }
                        std::time::Duration::from_secs(60)
                    }
                    Err(error) => {
                        let delay = backoff.failure_delay();
                        tracing::warn!(target: LOG_TARGET,
                            event = "episode.funding.failed",
                            %error,
                            retry_ms = delay.as_millis(),
                            "open episode funding reconciliation failed; backing off"
                        );
                        delay
                    }
                };
                if !wait_or_cancel(&shutdown, delay).await {
                    break;
                }
            }
        };

        tokio::join!(settlement, funding);
    })
}

fn log_settlement_action(action: &EpisodeSettlementAction) {
    match action {
        EpisodeSettlementAction::DeletedEmpty { episode } => {
            tracing::info!(target: LOG_TARGET,
                event = "episode.empty.deleted",
                episode,
                "空 Episode 已删除"
            );
        }
        EpisodeSettlementAction::BeganSettling { episode } => {
            tracing::info!(target: LOG_TARGET,
                event = "episode.settling.started",
                episode,
                "Episode 已进入结算"
            );
        }
    }
}

fn log_reconciliation_action(action: &EpisodeReconciliationAction) {
    match action {
        EpisodeReconciliationAction::OrderHistoryBlocked { leg, reason } => {
            tracing::warn!(target: LOG_TARGET, event = "episode.order_history.blocked", leg = %leg.storage_key(), %reason, "原订单成交历史补拉暂不可用");
        }
        EpisodeReconciliationAction::FundingAllocationBlocked { leg, reason } => {
            tracing::warn!(target: LOG_TARGET, event = "episode.funding_allocation.blocked", leg = %leg.storage_key(), %reason, "资金费归属修订暂不可用");
        }
        EpisodeReconciliationAction::Closed { episode } => {
            tracing::info!(target: LOG_TARGET, event = "episode.closed", episode, "Episode 权威结算已关闭");
        }
        EpisodeReconciliationAction::Blocked { episode, reason } => {
            tracing::warn!(target: LOG_TARGET,
                event = "episode.settlement.blocked",
                episode,
                reason,
                "Episode 权威结算暂时阻塞"
            );
        }
        EpisodeReconciliationAction::FundingApplied { episode, events } => {
            tracing::info!(target: LOG_TARGET,
                event = "episode.funding.applied",
                episode,
                events,
                "Episode 资金费事实已补齐"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        Hedging, HedgingExecutionSettings, HedgingLeg, HedgingRecord, MarketType, StoredHedging,
        Venue,
    };

    fn record(status: HedgingStatus, stop_after_round: bool) -> HedgingRecord {
        let leg = |instrument: &str| HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: instrument.into(),
            account_id: "account".into(),
        };
        HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: "card".into(),
                    long: leg("BTCUSDT"),
                    short: leg("BTCUSDT"),
                    scale: rust_decimal::Decimal::ONE,
                    quantity: rust_decimal::Decimal::ONE,
                    status,
                    strategy: "spread-threshold-position".into(),
                    params: Vec::new(),
                    position_ladder: None,
                    created_at_ns: 0,
                },
                display_name: "BTC".into(),
                keyword: String::new(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings {
                stop_after_round,
                ..HedgingExecutionSettings::default()
            },
        }
    }

    #[tokio::test]
    async fn round_stop_uses_card_settings_lock_before_persisting_disable() {
        let state = crate::hedging_runtime::HedgingTestState::new();
        let store = Arc::new(RuntimeHedgingStore::new());
        let record = record(HedgingStatus::Running, true);
        let card = &record.state.hedging;
        *state.episode.write().await = Some(arb_domain::Episode::open(
            "round".into(),
            card.id.clone(),
            card.long.clone(),
            card.short.clone(),
            0,
        ));
        state.control.insert_hedging(record.clone()).await.unwrap();
        let shared = store.install(record).await;
        let round_stop = RoundStop::new(state.clone(), state.control.clone(), store.clone());
        let settings = store.lock_settings().await;
        let stop = round_stop.on_settling("round");
        tokio::pin!(stop);
        assert!(futures_util::poll!(&mut stop).is_pending());
        assert!(state.control.pauses().is_empty());
        assert_eq!(
            shared.read().await.state.hedging.status,
            HedgingStatus::Running
        );
        drop(settings);
        assert_eq!(stop.await.unwrap().as_deref(), Some("card"));
        assert_eq!(state.control.pauses().len(), 1);
        assert_eq!(
            shared.read().await.state.hedging.status,
            HedgingStatus::Disabled
        );
    }

    #[test]
    fn single_round_stops_only_enabled_cards_that_opted_in() {
        assert!(stops_after_round(&record(HedgingStatus::Running, true)));
        assert!(stops_after_round(&record(HedgingStatus::ReduceOnly, true)));
        let mut closing = record(HedgingStatus::ReduceOnly, true);
        closing.state.hedging.quantity = rust_decimal::Decimal::ZERO;
        assert!(!stops_after_round(&closing));
        assert!(!stops_after_round(&record(HedgingStatus::Disabled, true)));
        assert!(!stops_after_round(&record(HedgingStatus::Running, false)));
    }
}
