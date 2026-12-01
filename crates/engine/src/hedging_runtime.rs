//! 策略卡片的 Tick 执行、独立修复及价格提醒 Worker 编排。
//!
//! 启动时安装共享卡片状态并订阅两腿行情；Tick 从内存读取源时间 BBO、订单分账和账户状态，
//! 依次处理行情新鲜度、pending 恢复、风险/止损、当前信号、独立腿数量与模式等待，再执行原生订单。
//! 有限阶梯以原生平仓最小量选档，普通配对按市值换算共同数量，FR/SR 保留成本配对。
//! 开仓最小量阻塞保留逐腿原因；控制面另按真实分账提示单腿敞口，不自动补单。
//! AB 只保留本次第二腿，未知单按原回调数量及次数重调；Episode 审计不参与交易放行。
//! prepare/place 全部返回后才批次提交日志，结束本轮释放组合锁；控制重建保留卡片状态。
//! 退出或全账户维护先取消并 join Worker、查询/只减仓扫描器及阈值任务。
//! 价格提醒使用原始比值及回归基准，不消费历史显示倍率。
//! 两腿为不同 USD 稳定币时，信号、止损与提醒把 B 腿价格乘以内存汇率快照；缺汇率只阻止开仓。
//! 交易所协议、账本写入、HTTP 请求和进程生命周期由相邻模块与应用负责。

use crate::execution_client_order_id;
use crate::repair_runtime::RepairCoordinator;
use crate::runtime_support::{WorkerBackoff, unix_timestamp_ns, wait_or_cancel};
use crate::trade_trace::{TradeTraceLog, classify_operation};
use crate::{
    AccountExecutionPorts, AccountExecutionRegistry, AccountMirror, ExchangeEventHub, ExecutionLeg,
    ExecutionQuote, FormulaLegInput, FormulaRuntimeInput, FreshPairBboSnapshot,
    FuturesRatioBatchInput, HedgingLegRole, LegExecutionResult, LegPlanDecision, LegPlanningInput,
    MarketChangeHub, MarketSnapshot, MarketStore, NotificationService, OpeningBalancePolicy,
    PairBboSnapshotError, PairLockRegistry, PairNotionalBbo, PlanBlockReason, PositionBatchSignal,
    PositionBatchSignalInput, PositionConvergenceExecutor, QuoteFx, RatioQuantityRange,
    RuntimeHedgingStore, SharedRuntimeHedgingRecord, SpreadBatchInput, SpreadThresholdCyclePhase,
    StableFxStore, StrategistMarketInput, TickStore, amount_order_size, common_lot_step,
    futures_ratio_amount_input, futures_ratio_close_batch, futures_ratio_open_batch,
    futures_ratio_quotes, hedging_account_scope, hedging_pair, hedging_pair_id, hedging_quote_fx,
    pair_leg_lock_key, plan_leg, position_batch_signal_with_close_tier, spread_order_batch,
    threshold_notification_messages,
};
use anyhow::{Context, Result, anyhow};
use arb_domain::{
    AccountPosition, AccountScope, ExchangeAlertStage, FuturesRatioConfig, HedgingLeg,
    HedgingRecord, HedgingStatus, InstrumentMetadata, InstrumentTradingStatus, MarketType,
    PairCatalogEntry, PairMarketKind, PositionSide, is_position_cycle_strategy,
    product_execution_policy, venue_execution_policy,
};
#[cfg(test)]
use arb_domain::{FUTURES_RATIO_STRATEGY_ID, SPREAD_THRESHOLD_POSITION_STRATEGY_ID, TickType};
use arb_ports::{ControlStatePort, SubscriptionCoordinator};
use rust_decimal::Decimal;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{sync::Mutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;

mod diagnostics;
mod persistent_gate;
use crate::record_execution_errors;
use diagnostics::funds_paused_diagnostic;
pub use diagnostics::{
    HedgingExecutionDiagnostic, degraded_account_diagnostic, halted_instrument_diagnostic,
};

const THRESHOLD_MONITOR_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
/// A manual open older than this is dropped instead of trading at a later price.
const MANUAL_OPEN_TTL_NS: i64 = 3_000_000_000;

struct RunningHedging {
    cancel: CancellationToken,
    task: JoinHandle<()>,
    runtime_state: SharedRuntimeHedging,
}

struct RunningThresholdMonitor {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

struct RuntimeHedgingState {
    record: SharedRuntimeHedgingRecord,
    spread_cycle_phase: Mutex<Option<SpreadThresholdCyclePhase>>,
    ratio_ranges: Mutex<(Option<RatioQuantityRange>, Option<RatioQuantityRange>)>,
    card: Arc<Mutex<crate::CardState>>,
    observation: Mutex<Option<HedgingTickObservation>>,
}

type SharedRuntimeHedging = Arc<RuntimeHedgingState>;

/// 为每个 Hedging 管理一条逐 Tick 策略任务，以及共享修复与提醒任务。
pub struct HedgingRuntime {
    state: Arc<dyn ControlStatePort>,
    ticks: Arc<TickStore>,
    markets: Arc<MarketStore>,
    changes: Arc<MarketChangeHub>,
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    accounts: Arc<AccountMirror>,
    execution: Arc<AccountExecutionRegistry>,
    notifications: Arc<NotificationService>,
    exchange_events: Arc<ExchangeEventHub>,
    locks: Arc<PairLockRegistry>,
    repairs: Arc<RepairCoordinator>,
    trade_logs: Arc<TradeTraceLog>,
    shutdown: CancellationToken,
    lifecycle: Mutex<()>,
    reset_paused: AtomicBool,
    tasks: Mutex<HashMap<String, RunningHedging>>,
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    fx: Arc<StableFxStore>,
    threshold_monitor: Mutex<Option<RunningThresholdMonitor>>,
}

impl HedgingRuntime {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        state: Arc<dyn ControlStatePort>,
        ticks: Arc<TickStore>,
        markets: Arc<MarketStore>,
        changes: Arc<MarketChangeHub>,
        subscriptions: Arc<dyn SubscriptionCoordinator>,
        accounts: Arc<AccountMirror>,
        execution: Arc<AccountExecutionRegistry>,
        notifications: Arc<NotificationService>,
        exchange_events: Arc<ExchangeEventHub>,
        runtime_hedgings: Arc<RuntimeHedgingStore>,
        fx: Arc<StableFxStore>,
        operator_log_emitter: crate::OperatorLogEmitter,
        shutdown: CancellationToken,
    ) -> Self {
        let locks = Arc::new(PairLockRegistry::new());
        let trade_logs = Arc::new(TradeTraceLog::new(operator_log_emitter));
        let repairs = Arc::new(
            RepairCoordinator::new(
                Arc::clone(&ticks),
                Arc::clone(&markets),
                Arc::clone(&accounts),
                Arc::clone(&execution),
                Arc::clone(&locks),
                Arc::clone(&runtime_hedgings),
                Arc::clone(&trade_logs),
                shutdown.child_token(),
            )
            .with_control_state(Arc::clone(&state)),
        );
        Self {
            state,
            ticks,
            markets,
            changes,
            subscriptions,
            accounts,
            execution,
            notifications,
            exchange_events,
            locks,
            repairs,
            trade_logs,
            shutdown,
            lifecycle: Mutex::new(()),
            reset_paused: AtomicBool::new(false),
            tasks: Mutex::new(HashMap::new()),
            runtime_hedgings,
            fx,
            threshold_monitor: Mutex::new(None),
        }
    }

    /// 控制面展示与下单信号共用的两腿计价币换算。
    pub async fn quote_fx(&self, long: &HedgingLeg, short: &HedgingLeg, now_ns: i64) -> QuoteFx {
        hedging_quote_fx(&self.markets, &self.fx, long, short, now_ns).await
    }

    /// Called only after a stopped, flat configuration rebind has been persisted.
    pub async fn clear_closing_ratio(&self, id: &str) {
        self.runtime_hedgings.clear_closing_ratio(id).await;
    }

    /// 恢复卡片及检查点，启动共享修复与提醒任务。
    ///
    /// # Errors
    /// 返回卡片配置、检查点恢复或策略同步失败。
    pub async fn restore(&self) -> Result<()> {
        // 独立补仓巡检器先取得生命周期所有权；它不接受 Tick 任务，只扫描随后安装的内存 Hedging。
        self.runtime_hedgings
            .set_global_settings(self.state.load_card_settings().await?)
            .await;
        self.repairs.start().await;
        // 重启只恢复当前产品范围内的定义；旧 Coin-M 状态必须显式迁移，不能创建不可达 Worker。
        for record in self
            .state
            .list_hedgings()
            .await
            .map_err(|error| anyhow!(error.to_string()))?
        {
            if record.state.hedging.long.market_type == MarketType::CoinmFutures
                || record.state.hedging.short.market_type == MarketType::CoinmFutures
            {
                self.state
                    .delete_hedging(&record.state.hedging.id)
                    .await
                    .map_err(|error| anyhow!(error.to_string()))?;
                tracing::info!(
                    target: "arb_engine::hedging_runtime",
                    hedging = %record.state.hedging.id,
                    "removed persisted hedging for temporarily unsupported Coin-M market"
                );
                continue;
            }
            let h = &record.state.hedging;
            if let Some(checkpoint) = self.state.load_card_checkpoint(&h.id).await? {
                {
                    let card = self.runtime_hedgings.card(&h.id).await;
                    let mut card = card.lock().await;
                    card.single_leg = checkpoint.single_leg;
                    card.disable_open = checkpoint.disable_open;
                    card.stop_loss_closing = checkpoint.stop_loss_closing;
                    card.stop_loss_at_ms = checkpoint.stop_loss_at_ms;
                }
                if let Some(rate) = checkpoint.position_rate {
                    self.accounts
                        .strategy_positions
                        .restore_position_rate(&h.id, &h.long, &h.short, rate)
                        .await;
                }
            }
            self.sync(&record.state.hedging.id, "startup-restore")
                .await?;
        }
        self.start_threshold_monitor().await;
        Ok(())
    }

    /// 在非交易热路径中恢复普通/FR 定义并重建指定 Hedging 的内存策略任务。
    ///
    /// # Errors
    /// 返回读取配置、校验策略或订阅行情失败。
    pub async fn sync(&self, id: &str, source: &'static str) -> Result<()> {
        let _lifecycle = self.lifecycle.lock().await;
        if self.reset_paused.load(Ordering::Acquire) {
            return Ok(());
        }
        // 先停旧任务，确保同一 Hedging 不会并发修改两份内存目标。
        self.stop_task(id).await;
        let Some(record) = self
            .state
            .load_hedging(id)
            .await
            .map_err(|error| anyhow!(error.to_string()))?
        else {
            tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.runtime.synced",
                hedging = id,
                source,
                stored_status = "missing",
                runtime_active = false,
                outcome = "not-found",
                "Hedging 运行时同步完成"
            );
            return Ok(());
        };
        if record.state.hedging.status == HedgingStatus::ReduceOnly {
            // Install the explicit command even if opening configuration or one product is
            // unavailable. The independent scanner validates and closes each healthy leg.
            self.runtime_hedgings.install(record.clone()).await;
            self.runtime_hedgings
                .card(id)
                .await
                .lock()
                .await
                .execution_error = None;
            for leg in [&record.state.hedging.long, &record.state.hedging.short] {
                if let Err(error) = self.ensure_leg(leg).await {
                    tracing::warn!(target: "arb_engine::hedging_runtime", hedging = id, %error, "explicit close is waiting for this leg's market data");
                }
            }
            return Ok(());
        }
        if let Err(error) = validate_runtime_strategy(&record) {
            tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.runtime.unsupported_strategy",
                hedging = %record.state.hedging.id,
                source,
                %error,
                "旧策略保留为只读记录，不启动自动交易任务"
            );
            return Ok(());
        }
        if let Err(error) = self.ensure_leg(&record.state.hedging.long).await {
            tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.runtime.sync_failed",
                hedging = %record.state.hedging.id,
                source,
                stored_status = record.state.hedging.status.as_str(),
                stage = "long-market-owner",
                %error,
                "Hedging 运行时同步失败"
            );
            return Err(error);
        }
        if let Err(error) = self.ensure_leg(&record.state.hedging.short).await {
            tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.runtime.sync_failed",
                hedging = %record.state.hedging.id,
                source,
                stored_status = record.state.hedging.status.as_str(),
                stage = "short-market-owner",
                %error,
                "Hedging 运行时同步失败"
            );
            return Err(error);
        }
        self.start_worker(id, source, record).await;
        Ok(())
    }

    async fn start_worker(&self, id: &str, source: &'static str, record: HedgingRecord) {
        let stored_status = record.state.hedging.status;
        if stored_status == HedgingStatus::Running {
            // 重新启用资金不足停用的卡片即恢复；其他 stopTrade 原因仍按卡片规则清除。
            self.runtime_hedgings
                .card(id)
                .await
                .lock()
                .await
                .resume_after_funds_pause();
        }
        let runtime_state = Arc::new(RuntimeHedgingState {
            record: self.runtime_hedgings.install(record).await,
            spread_cycle_phase: Mutex::new(None),
            ratio_ranges: Mutex::new((None, None)),
            card: self.runtime_hedgings.card(id).await,
            observation: Mutex::new(None),
        });

        // ensure_leg 已先扩容 Store allow-list 和物理管线。Worker 每次监督重启时重新取得
        // Watch，这样通知通道异常关闭不会让该 Hedging 永久停止。
        let cancel = self.shutdown.child_token();
        let worker = HedgingStrategyWorker {
            runtime_hedgings: Arc::clone(&self.runtime_hedgings),
            id: id.to_owned(),
            runtime_state: Arc::clone(&runtime_state),
            ticks: Arc::clone(&self.ticks),
            markets: Arc::clone(&self.markets),
            accounts: Arc::clone(&self.accounts),
            changes: Arc::clone(&self.changes),
            execution: Arc::clone(&self.execution),
            exchange_events: Arc::clone(&self.exchange_events),
            locks: Arc::clone(&self.locks),
            trade_logs: Arc::clone(&self.trade_logs),
            fx: Arc::clone(&self.fx),
        };
        let task_cancel = cancel.clone();
        let task_id = id.to_owned();
        let task = tokio::spawn(async move {
            if let Err(error) = Box::pin(worker.run(task_cancel)).await {
                tracing::warn!(target: "arb_engine::hedging_runtime", hedging = %task_id, %error, "hedging strategist stopped");
            }
        });
        self.tasks.lock().await.insert(
            id.to_owned(),
            RunningHedging {
                cancel,
                task,
                runtime_state,
            },
        );
        tracing::info!(
            target: "arb_engine::hedging_runtime",
            event = "hedging.runtime.synced",
            hedging = id,
            source,
            stored_status = stored_status.as_str(),
            runtime_active = true,
            outcome = "worker-started",
            "Hedging 运行时同步完成"
        );
    }

    /// 重新启动所有引用已变更 Strategy 的 Hedging，使控制面修改不必等待下一条行情。
    ///
    /// # Errors
    /// 返回读取或同步使用该策略的卡片时遇到的错误。
    pub async fn sync_strategy(&self, strategy_id: &str) -> Result<()> {
        let mut ids = Vec::new();
        for record in self.runtime_hedgings.snapshot().await {
            if record.state.hedging.strategy == strategy_id {
                ids.push(record.state.hedging.id);
            }
        }
        for id in ids {
            self.sync(&id, "strategy-resource-update").await?;
        }
        Ok(())
    }

    pub async fn stop(&self, id: &str) {
        let _lifecycle = self.lifecycle.lock().await;
        self.stop_task(id).await;
    }

    async fn stop_task(&self, id: &str) {
        self.runtime_hedgings.remove(id).await;
        let running = self.tasks.lock().await.remove(id);
        if let Some(running) = running {
            running.cancel.cancel();
            let _ = running.task.await;
        }
    }

    /// Stop and join every order producer before an explicit account reset can submit reductions.
    pub async fn pause_for_reset(&self) {
        self.reset_paused.store(true, Ordering::Release);
        self.repairs.stop().await;
        self.join().await;
    }

    pub async fn join(&self) {
        let _lifecycle = self.lifecycle.lock().await;
        // 先在锁内取走句柄，再在锁外等待，避免关闭慢任务阻塞并发 stop/sync。
        let tasks = self
            .tasks
            .lock()
            .await
            .drain()
            .map(|(_, task)| task)
            .collect::<Vec<_>>();
        for running in tasks {
            running.cancel.cancel();
            let _ = running.task.await;
        }
        self.repairs.join().await;
        if let Err(error) = self.repairs.persist_card_state().await {
            tracing::warn!(target: "arb_engine::hedging_runtime", %error, "card cache flush failed during shutdown");
        }
        self.runtime_hedgings.clear().await;
        if let Some(running) = self.threshold_monitor.lock().await.take() {
            running.cancel.cancel();
            let _ = running.task.await;
        }
    }

    async fn start_threshold_monitor(&self) {
        let mut running = self.threshold_monitor.lock().await;
        if running.is_some() {
            return;
        }
        let cancel = self.shutdown.child_token();
        let worker = ThresholdMonitor {
            state: Arc::clone(&self.state),
            runtime_hedgings: Arc::clone(&self.runtime_hedgings),
            ticks: Arc::clone(&self.ticks),
            markets: Arc::clone(&self.markets),
            accounts: Arc::clone(&self.accounts),
            notifications: Arc::clone(&self.notifications),
            fx: Arc::clone(&self.fx),
        };
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            worker.run(task_cancel).await;
        });
        *running = Some(RunningThresholdMonitor { cancel, task });
    }

    async fn ensure_leg(&self, leg: &HedgingLeg) -> Result<()> {
        // 运行期 Hedging 可以引用目录中新选择的市场，订阅 Registry 负责原子扩容底层管线。
        self.subscriptions
            .ensure_bbo(&PairCatalogEntry::unclassified(
                leg.venue,
                leg.market_type,
                leg.instrument.clone(),
            ))
            .await
    }

    /// Returns the current in-memory target for control-plane projection without touching `SQLite`.
    pub async fn current_record(&self, id: &str) -> Option<HedgingRecord> {
        let mut record = self.runtime_hedgings.current(id).await?;
        record.execution = self
            .runtime_hedgings
            .effective_execution(record.execution)
            .await;
        record.execution.disable_open |= self
            .runtime_hedgings
            .card(id)
            .await
            .lock()
            .await
            .disable_open;
        Some(record)
    }

    pub async fn global_settings(&self) -> serde_json::Value {
        let settings = self.runtime_hedgings.global_settings().await;
        serde_json::json!({
            "settings": settings.unwrap_or_default(),
            "configured": settings.is_some(),
            "held_cost": self.runtime_hedgings.held_cost(unix_timestamp_ns().unwrap_or_default()).await.to_string(),
        })
    }

    pub async fn set_global_settings(&self, settings: arb_domain::CardGlobalSettings) {
        self.runtime_hedgings
            .set_global_settings(Some(settings))
            .await;
    }

    pub async fn runtime_state(&self, id: &str) -> serde_json::Value {
        let pending = self.accounts.active_strategy_orders(id).await;
        let worker_running = self
            .tasks
            .lock()
            .await
            .get(id)
            .is_some_and(|task| !task.cancel.is_cancelled());
        let card = self.runtime_hedgings.card(id).await;
        let card = card.lock().await;
        serde_json::json!({
            "worker_running": worker_running,
            "stopped": card.stopped, "single_leg": card.single_leg, "disable_open": card.disable_open,
            "stop_loss_closing": card.stop_loss_closing, "stop_loss_at_ms": card.stop_loss_at_ms,
            "risk_reduction": card.risk_reduction, "risk_recovery_used": card.risk_recovery_used,
            "ab_pending": card.ab_pending.map(|pending| serde_json::json!({"leg": pending.leg, "opening": pending.opening, "quantity": pending.quantity.to_string()})),
            "rebalance": card.rebalance,
            "close_ladder": card.close_ladder.as_ref().map(|tier| serde_json::json!({"index": tier.index, "threshold": tier.threshold.map(|t| t.normalize().to_string()), "unexecutable": tier.unexecutable})),
            "pending": pending.iter().map(|order| serde_json::json!({"client_order_id": order.order.client_order_id.as_str(), "attempts": order.attempts, "age_ms": order.started_at.elapsed().as_millis()})).collect::<Vec<_>>(),
        })
    }

    /// 为卡片登记一次显式再平衡。
    ///
    /// # Errors
    /// 卡片不可用、比值无效或差额不足时返回错误。
    pub async fn request_rebalance(
        &self,
        id: &str,
        mode: arb_domain::CardRebalanceMode,
    ) -> Result<()> {
        let record = self
            .current_record(id)
            .await
            .ok_or_else(|| anyhow!("card worker is unavailable"))?;
        let h = &record.state.hedging;
        let a = self
            .accounts
            .strategy_positions
            .position(id, &h.long, arb_domain::EpisodeLeg::Long)
            .await;
        let b = self
            .accounts
            .strategy_positions
            .position(id, &h.short, arb_domain::EpisodeLeg::Short)
            .await;
        let difference = if arb_domain::is_ratio_strategy(&h.strategy) {
            let ratio = FuturesRatioConfig::from_params(&h.params)
                .ok_or_else(|| anyhow!("invalid ratio"))?
                .position_value_ratio;
            a.quantity * a.entry_price.unwrap_or_default()
                - ratio * b.quantity * b.entry_price.unwrap_or_default()
        } else {
            (a.quantity - b.quantity / h.scale)
                * a.entry_price.or(b.entry_price).unwrap_or_default()
        };
        if difference.abs() < Decimal::new(99, 1) {
            return Err(anyhow!("再平衡差额不足 9.9"));
        }
        self.runtime_hedgings.card(id).await.lock().await.rebalance = Some(mode);
        Ok(())
    }

    /// Records one manual open; the next two-leg Tick opens one minimum batch at its BBO.
    ///
    /// # Errors
    /// 卡片当前状态或策略不允许手动开仓，或读取时钟失败时返回错误。
    pub async fn request_manual_open(&self, id: &str) -> Result<()> {
        let record = self
            .current_record(id)
            .await
            .ok_or_else(|| anyhow!("卡片未运行"))?;
        let h = &record.state.hedging;
        if !is_position_cycle_strategy(&h.strategy) {
            return Err(anyhow!("该策略类型不支持一键开仓"));
        }
        if h.status != HedgingStatus::Running {
            return Err(anyhow!("请先运行策略"));
        }
        if record.execution.disable_open {
            return Err(anyhow!("卡片已设置禁止开仓"));
        }
        let now_ns = unix_timestamp_ns()?;
        let card = self.runtime_hedgings.card(id).await;
        let mut card = card.lock().await;
        if card.stopped {
            return Err(anyhow!("卡片已异常停单"));
        }
        if card.disable_open {
            return Err(anyhow!("卡片已触发禁止开仓"));
        }
        card.manual_open_requested_ns = Some(now_ns);
        Ok(())
    }

    /// 重置内存卡片分账或执行强制利润结算。
    ///
    /// # Errors
    /// 卡片不可用、执行锁被占用、结算条件不满足或持久化失败时返回错误。
    pub async fn reset_card_position(
        &self,
        id: &str,
        values: Option<[(Decimal, Option<Decimal>); 2]>,
    ) -> Result<()> {
        let record = self
            .current_record(id)
            .await
            .ok_or_else(|| anyhow!("card worker is unavailable"))?;
        let h = &record.state.hedging;
        let lock = self
            .locks
            .try_acquire(id, pair_leg_lock_key(&h.long), pair_leg_lock_key(&h.short))
            .await
            .ok_or_else(|| anyhow!("本卡片正在执行，请稍后重试"))?;
        let now = unix_timestamp_ns()?;
        let result = if let Some(values) = values {
            self.accounts
                .strategy_positions
                .reset_card(h, values, now)
                .await;
            Ok(())
        } else if record.execution.card_options.transfer.is_some() {
            Err(anyhow!("移仓卡片不进行普通利润结算"))
        } else if self
            .accounts
            .strategy_positions
            .force_settle_card(h, now)
            .await
        {
            Ok(())
        } else {
            Err(anyhow!("距最近开仓不足 2500ms"))
        };
        let _ = self.locks.release(&lock).await;
        if result.is_ok() {
            self.runtime_hedgings.clear_closing_ratio(id).await;
            self.repairs.persist_card_state().await?;
        }
        result
    }

    /// An explicit operator re-enable also ends an unfinished stop-loss close.
    pub async fn clear_disable_open(&self, id: &str) {
        let card = self.runtime_hedgings.card(id).await;
        let mut card = card.lock().await;
        card.disable_open = false;
        card.stop_loss_closing = false;
    }

    /// 全部已安装卡片当前的执行诊断，供后台诊断日志采样；只读内存。
    pub async fn execution_diagnostics(&self) -> Vec<(String, HedgingExecutionDiagnostic)> {
        let mut out = Vec::new();
        for id in self.runtime_hedgings.ids().await {
            if let Some(diagnostic) = self.execution_diagnostic(&id).await {
                out.push((id, diagnostic));
            }
        }
        out
    }

    /// 投影原单待确认状态或 Worker 最近 Tick 结果；只读内存，不触发评估或交易。
    pub async fn execution_diagnostic(&self, id: &str) -> Option<HedgingExecutionDiagnostic> {
        let card = self.runtime_hedgings.card(id).await;
        let card = card.lock().await;
        if let Some(message) = &card.execution_error {
            return Some(if card.funds_paused {
                funds_paused_diagnostic(message)
            } else {
                HedgingExecutionDiagnostic {
                    code: "exchange-order-error",
                    message: message.clone(),
                }
            });
        }
        if self
            .runtime_hedgings
            .current(id)
            .await
            .is_some_and(|r| r.state.hedging.is_manual_close())
        {
            return Some(HedgingExecutionDiagnostic {
                code: "manual-close",
                message: card
                    .manual_close_status
                    .as_deref()
                    .unwrap_or("人工清仓已接收，等待当前执行返回后开始减仓。")
                    .into(),
            });
        }
        if card.stopped {
            return HedgingTickObservation::BatchIdle {
                reason: "card-stop-trade",
            }
            .diagnostic();
        }
        let ab_pending = card.ab_pending.is_some();
        drop(card);
        let pending = self.accounts.active_strategy_orders(id).await;
        if pending
            .iter()
            .any(|order| order.started_at.elapsed() >= crate::CARD_ORDER_CHECK_DELAY)
        {
            return Some(HedgingExecutionDiagnostic {
                code: "order-confirmation-pending",
                message: "订单结果尚未确认，后台正在向交易所查询。你仍可手动清仓已确认的持仓。"
                    .into(),
            });
        }
        let runtime = self
            .tasks
            .lock()
            .await
            .get(id)
            .map(|task| task.runtime_state.clone());
        let observation = if let Some(runtime) = runtime {
            *runtime.observation.lock().await
        } else {
            None
        };
        if pending.is_empty()
            && !ab_pending
            && let Some(record) = self.runtime_hedgings.current(id).await
            && record.state.hedging.strategy == arb_domain::SPREAD_THRESHOLD_POSITION_STRATEGY_ID
            && record.execution.card_options.transfer.is_none()
            && record.execution.ab_first.is_none()
        {
            let h = &record.state.hedging;
            let a = self
                .accounts
                .strategy_positions
                .position(id, &h.long, arb_domain::EpisodeLeg::Long)
                .await;
            let b = self
                .accounts
                .strategy_positions
                .position(id, &h.short, arb_domain::EpisodeLeg::Short)
                .await;
            if let (Some(ma), Some(mb)) = (
                self.markets.instrument(&hedging_pair(&h.long)).await,
                self.markets.instrument(&hedging_pair(&h.short)).await,
            ) && let Some(mut diagnostic) = diagnostics::single_leg_position_diagnostic(
                a.quantity,
                b.quantity,
                h.scale,
                ma.quantity_step.unwrap_or_default(),
                mb.quantity_step.unwrap_or_default(),
            ) {
                if let Some(blocked @ HedgingTickObservation::OpeningMinimumBlocked { .. }) =
                    observation
                    && let Some(detail) = blocked.diagnostic()
                {
                    diagnostic.message.push(' ');
                    diagnostic.message.push_str(&detail.message);
                }
                return Some(diagnostic);
            }
        }
        observation.and_then(HedgingTickObservation::diagnostic)
    }
}

fn validate_runtime_strategy(record: &HedgingRecord) -> Result<()> {
    let h = &record.state.hedging;
    if h.status != HedgingStatus::Running {
        return Ok(());
    }
    if !is_position_cycle_strategy(&h.strategy) {
        return Err(anyhow!(
            "strategy {} is outside the card execution scope",
            h.strategy
        ));
    }
    if arb_domain::is_ratio_strategy(&h.strategy)
        && !FuturesRatioConfig::from_params(&h.params).is_some_and(|c| {
            arb_domain::ratio_strategy_accepts_markets(
                &h.strategy,
                h.long.market_type,
                h.short.market_type,
                c.position_value_ratio,
            )
        })
    {
        return Err(anyhow!("ratio strategy markets or value ratio are invalid"));
    }
    Ok(())
}

/// 单个 Hedging 的串行求值器；两腿通知都只负责唤醒，不携带行情值。
struct HedgingStrategyWorker {
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    id: String,
    runtime_state: SharedRuntimeHedging,
    ticks: Arc<TickStore>,
    markets: Arc<MarketStore>,
    accounts: Arc<AccountMirror>,
    changes: Arc<MarketChangeHub>,
    execution: Arc<AccountExecutionRegistry>,
    exchange_events: Arc<ExchangeEventHub>,
    locks: Arc<PairLockRegistry>,
    trade_logs: Arc<TradeTraceLog>,
    fx: Arc<StableFxStore>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct HedgingInputRevision {
    long_market: Option<u64>,
    short_market: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
enum HedgingTickObservation {
    PairLockBusy,
    MissingMetadata {
        role: &'static str,
    },
    MissingAccountState {
        role: &'static str,
    },
    InvalidBalance {
        long_actual: Decimal,
        short_actual: Decimal,
        scale: Decimal,
    },
    PendingIntent,
    MarketDataUnavailable {
        stage: &'static str,
        error: PairBboSnapshotError,
    },
    StrategyParametersMissing,
    NotionalSettingsMissing {
        stage: &'static str,
    },
    CommonLotStepUnavailable {
        stage: &'static str,
        long_step: Decimal,
        short_step: Decimal,
    },
    BatchIdle {
        reason: &'static str,
    },
    ExecutionPortUnavailable {
        role: &'static str,
    },
    InstrumentNotReady {
        role: &'static str,
        reason: &'static str,
    },
    OpeningBalanceUnavailable {
        role: &'static str,
    },
    OpeningBalanceInsufficient {
        role: &'static str,
        available: Decimal,
        minimum_per_leg: Decimal,
    },
    OrderSizeUnavailable,
    /// Flat ordinary card: the opening minimum block (A quantity) exceeds the per-leg limit.
    OpeningBlockAboveCapacity {
        minimum_quantity: Decimal,
        minimum_notional: Decimal,
        capacity_notional: Decimal,
        position_limit: Decimal,
    },
    OrderQuantityZero {
        selected_notional: Decimal,
        common_step: Decimal,
        minimum_opening_notional: Option<Decimal>,
    },
    OpeningAmountBelowMinimum {
        selected_notional: Decimal,
        minimum_pair_notional: Decimal,
    },
    OpeningMinimumBlocked {
        role: &'static str,
        reason: PlanBlockReason,
    },
    ExecutionResult {
        first: &'static str,
        second: &'static str,
    },
    ExecutionRecorded {
        first: &'static str,
        second: &'static str,
    },
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum HedgingTickObservationKind {
    PairLockBusy,
    MissingMetadata(&'static str),
    MissingAccountState(&'static str),
    InvalidBalance,
    PendingIntent,
    MarketDataUnavailable(&'static str, &'static str),
    StrategyParametersMissing,
    NotionalSettingsMissing(&'static str),
    CommonLotStepUnavailable(&'static str),
    BatchIdle(&'static str),
    ExecutionPortUnavailable(&'static str),
    InstrumentNotReady(&'static str, &'static str),
    OpeningBalanceUnavailable(&'static str),
    OpeningBalanceInsufficient,
    OrderSizeUnavailable,
    OpeningBlockAboveCapacity,
    OrderQuantityZero,
    OpeningAmountBelowMinimum,
    OpeningMinimumBlocked(&'static str),
    ExecutionResult(&'static str, &'static str),
    ExecutionRecorded,
}

impl HedgingTickObservation {
    fn kind(self) -> HedgingTickObservationKind {
        match self {
            Self::PairLockBusy => HedgingTickObservationKind::PairLockBusy,
            Self::MissingMetadata { role } => HedgingTickObservationKind::MissingMetadata(role),
            Self::MissingAccountState { role } => {
                HedgingTickObservationKind::MissingAccountState(role)
            }
            Self::InvalidBalance { .. } => HedgingTickObservationKind::InvalidBalance,
            Self::PendingIntent => HedgingTickObservationKind::PendingIntent,
            Self::MarketDataUnavailable { stage, error } => {
                HedgingTickObservationKind::MarketDataUnavailable(stage, pair_bbo_error_name(error))
            }
            Self::StrategyParametersMissing => {
                HedgingTickObservationKind::StrategyParametersMissing
            }
            Self::NotionalSettingsMissing { stage } => {
                HedgingTickObservationKind::NotionalSettingsMissing(stage)
            }
            Self::CommonLotStepUnavailable { stage, .. } => {
                HedgingTickObservationKind::CommonLotStepUnavailable(stage)
            }
            Self::BatchIdle { reason } => HedgingTickObservationKind::BatchIdle(reason),
            Self::ExecutionPortUnavailable { role } => {
                HedgingTickObservationKind::ExecutionPortUnavailable(role)
            }
            Self::InstrumentNotReady { role, reason } => {
                HedgingTickObservationKind::InstrumentNotReady(role, reason)
            }
            Self::OpeningBalanceUnavailable { role } => {
                HedgingTickObservationKind::OpeningBalanceUnavailable(role)
            }
            Self::OpeningBalanceInsufficient { .. } => {
                HedgingTickObservationKind::OpeningBalanceInsufficient
            }
            Self::OrderSizeUnavailable => HedgingTickObservationKind::OrderSizeUnavailable,
            Self::OpeningBlockAboveCapacity { .. } => {
                HedgingTickObservationKind::OpeningBlockAboveCapacity
            }
            Self::OrderQuantityZero { .. } => HedgingTickObservationKind::OrderQuantityZero,
            Self::OpeningAmountBelowMinimum { .. } => {
                HedgingTickObservationKind::OpeningAmountBelowMinimum
            }
            Self::OpeningMinimumBlocked { role, .. } => {
                HedgingTickObservationKind::OpeningMinimumBlocked(role)
            }
            Self::ExecutionResult { first, second } => {
                HedgingTickObservationKind::ExecutionResult(first, second)
            }
            Self::ExecutionRecorded { .. } => HedgingTickObservationKind::ExecutionRecorded,
        }
    }
}

fn pair_bbo_error_name(error: PairBboSnapshotError) -> &'static str {
    match error {
        PairBboSnapshotError::MissingMarket { .. } => "missing-market",
        PairBboSnapshotError::MissingBboField { .. } => "missing-bbo-field",
        PairBboSnapshotError::MixedFrameVersion { .. } => "mixed-frame-version",
        PairBboSnapshotError::InvalidBbo { .. } => "invalid-bbo",
        PairBboSnapshotError::TimestampOverflow { .. } => "timestamp-overflow",
        PairBboSnapshotError::Stale { .. } => "stale-bbo",
    }
}

struct TargetExecutionContext {
    hl_close_allow_reverse_position: bool,
    record: HedgingRecord,
    /// 两腿原币 BBO；下单价格、数量与预算都使用原币。
    quotes: FreshPairBboSnapshot,
    /// 只用于开平信号：B 腿价格乘以它后与 A 腿同币。
    fx: QuoteFx,
    long_actual: AccountPosition,
    short_actual: AccountPosition,
    long_metadata: Arc<InstrumentMetadata>,
    short_metadata: Arc<InstrumentMetadata>,
    long_ports: AccountExecutionPorts,
    short_ports: AccountExecutionPorts,
    now_ns: i64,
}

struct TargetExecutionSize {
    quantity: Decimal,
    selected_notional: Decimal,
    common_step: Decimal,
    opening_balance_limit: Option<Decimal>,
}

struct PlannedPairBatch {
    first: LegPlanDecision,
    second: LegPlanDecision,
    long_target: Decimal,
    short_target: Decimal,
    size: TargetExecutionSize,
    closing_rate: Option<Decimal>,
}

struct PairCloseCheck<'a> {
    record: &'a HedgingRecord,
    quotes: &'a FreshPairBboSnapshot,
    long_actual: &'a AccountPosition,
    short_actual: &'a AccountPosition,
    long_metadata: &'a InstrumentMetadata,
    short_metadata: &'a InstrumentMetadata,
    now_ns: i64,
}

/// 卡片与日志使用的停止交易原因；具体交易所状态由巡检通知和卡片腿信息给出。
const INSTRUMENT_HALTED_REASON: &str =
    "合约已停止交易（下架、结算或暂停），不再按信号下单；请清仓或从自选移除该组合。";

/// 每个 Tick 都可能短暂命中、随后自然放行的闸门。它们与真实等待状态逐 Tick 交替，
/// 若参与去重会让每个 Tick 都写一条日志（线上曾达每秒 80 条），淹没成交与告警。
const TRANSIENT_IDLE_REASONS: [&str; 4] = [
    "card-startup-warmup",
    "fr-calculation-throttle",
    "card-book-freshness",
    "card-order-rate-limit",
];

/// Tick 观测只在状态变化时记一条；瞬时闸门既不记录，也不改变“上一状态”。
/// 组合锁忙同属瞬时闸门：同腿正反卡在同一 Tick 竞争精确组合锁，落败方下一 Tick
/// 回到真实等待原因，若参与去重会让两条日志逐 Tick 交替写入。
fn should_log_observation(
    last: &mut Option<HedgingTickObservationKind>,
    kind: HedgingTickObservationKind,
) -> bool {
    if matches!(kind, HedgingTickObservationKind::PairLockBusy)
        || matches!(kind, HedgingTickObservationKind::BatchIdle(reason) if TRANSIENT_IDLE_REASONS.contains(&reason))
        || last.as_ref() == Some(&kind)
    {
        return false;
    }
    *last = Some(kind);
    true
}

/// Worker 独占的 Tick 日志去重状态；只在组合锁释放后更新，不参与任何下单决策。
#[derive(Debug, Default)]
struct TickLogState {
    last: Option<HedgingTickObservationKind>,
    gate: Option<persistent_gate::PersistentGate>,
}

// execution-contract: hot-path-begin (Tick-to-place; checked by scripts/check-execution-contract.sh)
impl HedgingStrategyWorker {
    fn log_tick_observation_after_unlock(
        &self,
        state: &mut TickLogState,
        observation: HedgingTickObservation,
    ) {
        let kind = observation.kind();
        // 瞬时闸门本身不逐 Tick 记录；连续阻塞超过阈值时只记一次开始与一次结束。
        match persistent_gate::observe(
            &mut state.gate,
            persistent_gate::gate_outcome(kind),
            std::time::Instant::now(),
        ) {
            Some(persistent_gate::GateTransition::Started { outcome, elapsed }) => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.persistent_gate",
                hedging = %self.id,
                outcome,
                state = "start",
                elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                "卡片持续被瞬时闸门阻塞，期间不会下单"
            ),
            Some(persistent_gate::GateTransition::Ended { outcome, elapsed }) => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.persistent_gate",
                hedging = %self.id,
                outcome,
                state = "end",
                elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                "卡片持续阻塞已解除"
            ),
            None => {}
        }
        if !should_log_observation(&mut state.last, kind) {
            return;
        }
        match kind {
            HedgingTickObservationKind::PairLockBusy
            | HedgingTickObservationKind::MissingMetadata(_)
            | HedgingTickObservationKind::MissingAccountState(_)
            | HedgingTickObservationKind::InvalidBalance
            | HedgingTickObservationKind::PendingIntent
            | HedgingTickObservationKind::MarketDataUnavailable(_, _) => {
                self.log_pair_gate_observation(observation);
            }
            HedgingTickObservationKind::StrategyParametersMissing
            | HedgingTickObservationKind::NotionalSettingsMissing(_)
            | HedgingTickObservationKind::CommonLotStepUnavailable(_)
            | HedgingTickObservationKind::BatchIdle(_) => {
                self.log_strategy_gate_observation(observation);
            }
            HedgingTickObservationKind::ExecutionPortUnavailable(_)
            | HedgingTickObservationKind::InstrumentNotReady(_, _)
            | HedgingTickObservationKind::OpeningBalanceUnavailable(_)
            | HedgingTickObservationKind::OpeningBalanceInsufficient
            | HedgingTickObservationKind::OrderSizeUnavailable
            | HedgingTickObservationKind::OpeningBlockAboveCapacity
            | HedgingTickObservationKind::OrderQuantityZero
            | HedgingTickObservationKind::OpeningAmountBelowMinimum
            | HedgingTickObservationKind::OpeningMinimumBlocked(_)
            | HedgingTickObservationKind::ExecutionResult(_, _)
            | HedgingTickObservationKind::ExecutionRecorded => {
                self.log_execution_observation(observation);
            }
        }
    }

    fn log_pair_gate_observation(&self, observation: HedgingTickObservation) {
        match observation {
            HedgingTickObservation::PairLockBusy => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "pair-lock-busy",
                "Hedging Tick 评估被组合锁阻止"
            ),
            HedgingTickObservation::MissingMetadata { role } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "missing-market-metadata",
                role,
                "Hedging Tick 缺少交易规则"
            ),
            HedgingTickObservation::MissingAccountState { role } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "missing-account-state",
                role,
                "Hedging Tick 缺少权威账户状态"
            ),
            HedgingTickObservation::InvalidBalance {
                long_actual,
                short_actual,
                scale,
            } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "invalid-pair-balance",
                %long_actual,
                %short_actual,
                %scale,
                "Hedging Tick 无法计算双腿平衡"
            ),
            HedgingTickObservation::PendingIntent => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "pending-intent",
                "Hedging Tick 等待未决订单事实"
            ),
            HedgingTickObservation::MarketDataUnavailable { stage, error } => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = pair_bbo_error_name(error),
                stage,
                %error,
                "Hedging Tick 缺少可执行 BBO"
            ),
            _ => unreachable!("pair gate observation category is exhaustive"),
        }
    }

    fn log_strategy_gate_observation(&self, observation: HedgingTickObservation) {
        match observation {
            HedgingTickObservation::StrategyParametersMissing => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "strategy-parameters-missing",
                "Hedging Tick 缺少价差策略参数"
            ),
            HedgingTickObservation::NotionalSettingsMissing { stage } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "notional-settings-missing",
                stage,
                "Hedging Tick 缺少金额执行设置"
            ),
            HedgingTickObservation::CommonLotStepUnavailable {
                stage,
                long_step,
                short_step,
            } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "common-lot-step-unavailable",
                stage,
                %long_step,
                %short_step,
                "Hedging Tick 无法得到两腿共同数量步长"
            ),
            HedgingTickObservation::BatchIdle { reason } => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.waiting",
                hedging = %self.id,
                outcome = "batch-not-submitted",
                reason,
                "本次行情未提交新批次"
            ),
            _ => unreachable!("strategy gate observation category is exhaustive"),
        }
    }

    #[allow(clippy::too_many_lines)] // One exhaustive match keeps each outcome's log fields visible.
    fn log_execution_observation(&self, observation: HedgingTickObservation) {
        match observation {
            HedgingTickObservation::OpeningMinimumBlocked { role, reason } => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked", hedging = %self.id,
                outcome = "opening-leg-below-minimum", role, %reason,
                "开仓低于本腿交易所最低要求，未提交本批开仓"
            ),
            HedgingTickObservation::InstrumentNotReady { role, reason } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "instrument-not-ready",
                role,
                reason,
                "Hedging 合约执行检查未通过"
            ),
            HedgingTickObservation::ExecutionPortUnavailable { role } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "execution-port-unavailable",
                role,
                "Hedging Tick 找不到精确账户产品执行端口"
            ),
            HedgingTickObservation::OpeningBalanceUnavailable { role } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "opening-balance-unavailable",
                role,
                "Hedging Tick 缺少扩仓所需的结算币可用余额"
            ),
            HedgingTickObservation::OpeningBalanceInsufficient {
                role,
                available,
                minimum_per_leg,
            } => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "opening-balance-below-minimum",
                role,
                %available,
                %minimum_per_leg,
                "任意一腿可用余额不足本批最低要求，本轮不提交双腿订单"
            ),
            HedgingTickObservation::OrderSizeUnavailable => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "order-size-unavailable",
                "Hedging Tick 无法计算本轮下单数量"
            ),
            HedgingTickObservation::OpeningBlockAboveCapacity {
                minimum_quantity,
                minimum_notional,
                capacity_notional,
                position_limit,
            } => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "opening-block-above-capacity",
                %minimum_quantity,
                %minimum_notional,
                %capacity_notional,
                %position_limit,
                "最小开仓块超过本腿规模上限剩余容量，未提交本批开仓"
            ),
            HedgingTickObservation::OrderQuantityZero {
                selected_notional,
                common_step,
                minimum_opening_notional,
            } => tracing::warn!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.blocked",
                hedging = %self.id,
                outcome = "order-quantity-rounded-to-zero",
                %selected_notional,
                %common_step,
                ?minimum_opening_notional,
                "本轮下单金额按共同数量步长量化后为零"
            ),
            HedgingTickObservation::OpeningAmountBelowMinimum {
                selected_notional,
                minimum_pair_notional,
            } => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.execution_skipped",
                hedging = %self.id,
                outcome = "opening-amount-below-minimum",
                %selected_notional,
                %minimum_pair_notional,
                "本批两腿金额不满足交易所最小数量或名义金额"
            ),
            // Idle pairs stay silent; submitted/failed executions already have a post-Future
            // trade batch. Remember either state without adding a diagnostic log row.
            HedgingTickObservation::ExecutionResult {
                first: "noop",
                second: "noop",
            }
            | HedgingTickObservation::ExecutionRecorded { .. } => {}
            HedgingTickObservation::ExecutionResult { first, second } => tracing::info!(
                target: "arb_engine::hedging_runtime",
                event = "hedging.tick.execution_skipped",
                hedging = %self.id,
                outcome = "pair-execution-without-submit",
                first_result = first,
                second_result = second,
                "Hedging 双腿计划未提交订单"
            ),
            _ => unreachable!("execution observation category is exhaustive"),
        }
    }

    async fn run(self, shutdown: CancellationToken) -> Result<()> {
        let mut backoff = WorkerBackoff::default();
        loop {
            let result = Box::pin(self.run_session(
                &shutdown,
                &mut backoff,
                #[cfg(test)]
                None,
            ))
            .await;
            if shutdown.is_cancelled() {
                return Ok(());
            }
            match result {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let delay = backoff.failure_delay();
                    tracing::warn!(target: "arb_engine::hedging_runtime", hedging = %self.id, %error, retry_ms = delay.as_millis(), "hedging strategist failed; backing off before restart");
                    if !wait_or_cancel(&shutdown, delay).await {
                        return Ok(());
                    }
                }
            }
        }
    }

    #[allow(clippy::large_futures)] // run_session already boxes the whole evaluation.
    async fn evaluate_measured_tick(
        &self,
        last_input_revision: &mut Option<HedgingInputRevision>,
        tick_log: &mut TickLogState,
        group: u64,
        wake: Option<std::time::Instant>,
    ) -> Result<()> {
        use crate::latency_metrics::{Counter, ROUND, RoundSamples, count};
        count(
            group,
            if wake.is_some() {
                Counter::WakeRounds
            } else {
                Counter::StartupRounds
            },
        );
        ROUND
            .scope(RoundSamples::new(group, wake), async {
                let result = self.evaluate_tick(last_input_revision, tick_log).await;
                ROUND.with(RoundSamples::finish);
                result
            })
            .await
    }

    async fn run_session(
        &self,
        shutdown: &CancellationToken,
        backoff: &mut WorkerBackoff,
        #[cfg(test)] ready: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> Result<()> {
        let record = self.runtime_state.record.read().await.clone();
        let mut long_updates = self
            .changes
            .subscribe(hedging_pair_id(&record.state.hedging.long))
            .await
            .context("long-leg market notification is unavailable")?;
        let mut short_updates = self
            .changes
            .subscribe(hedging_pair_id(&record.state.hedging.short))
            .await
            .context("short-leg market notification is unavailable")?;
        let mut last_input_revision = None;
        let mut tick_log = TickLogState::default();
        // 启动后把当前最新行情视作第一份 Tick；后续只有两腿行情提交才会进入正常交易路径。
        let group = hedging_pair_id(&record.state.hedging.long).0
            ^ hedging_pair_id(&record.state.hedging.short)
                .0
                .rotate_right(17);
        Box::pin(self.evaluate_measured_tick(&mut last_input_revision, &mut tick_log, group, None))
            .await?;
        backoff.reset();
        #[cfg(test)]
        if let Some(ready) = ready {
            let _ = ready.send(());
        }
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                changed = long_updates.changed() => {
                    changed.context("long-leg market notification closed")?;
                }
                changed = short_updates.changed() => {
                    changed.context("short-leg market notification closed")?;
                }
            }
            // 同一个 Worker 串行消费两腿 Tick；账户变化只由持锁补仓器消费，不能触发新开仓。
            let wake = std::time::Instant::now();
            Box::pin(self.evaluate_measured_tick(
                &mut last_input_revision,
                &mut tick_log,
                group,
                Some(wake),
            ))
            .await?;
            backoff.reset();
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn evaluate_tick(
        &self,
        last_input_revision: &mut Option<HedgingInputRevision>,
        tick_log: &mut TickLogState,
    ) -> Result<()> {
        // 控制面变更会重建 Worker；逐 Tick 只读取当前 Worker 独占的内存快照。
        let record = {
            let mut record = self.runtime_state.record.write().await;
            if record.apply_card_adjustment(unix_timestamp_ns()? / 1_000_000) {
                self.runtime_state.card.lock().await.adjustment_to_persist = record
                    .execution
                    .card_options
                    .adjustment
                    .map(|value| value.at_ms);
                *self.runtime_state.ratio_ranges.lock().await = (None, None);
            }
            record.clone()
        };
        let record = HedgingRecord {
            execution: self
                .runtime_hedgings
                .effective_execution(record.execution)
                .await,
            ..record
        };
        let long_pair = hedging_pair_id(&record.state.hedging.long);
        let short_pair = hedging_pair_id(&record.state.hedging.short);
        let (long_snapshot, short_snapshot) = self
            .ticks
            .pair_market_snapshots(long_pair, short_pair)
            .await;
        let input_revision = HedgingInputRevision {
            long_market: long_snapshot
                .as_ref()
                .map(|snapshot| snapshot.frame_version),
            short_market: short_snapshot
                .as_ref()
                .map(|snapshot| snapshot.frame_version),
        };
        if last_input_revision.as_ref() == Some(&input_revision) {
            return Ok(());
        }
        *last_input_revision = Some(input_revision);

        let Some(lock) = self
            .locks
            .try_acquire(
                self.id.clone(),
                pair_leg_lock_key(&record.state.hedging.long),
                pair_leg_lock_key(&record.state.hedging.short),
            )
            .await
        else {
            let mut current = self.runtime_state.observation.lock().await;
            *current = Some(HedgingTickObservation::PairLockBusy.after(*current));
            drop(current);
            self.log_tick_observation_after_unlock(tick_log, HedgingTickObservation::PairLockBusy);
            return Ok(());
        };
        // The decision future owns fixed-size snapshots; keep it inline to avoid a Box per Tick.
        #[allow(clippy::large_futures)]
        let result = self.evaluate_locked(record.clone()).await;
        let _ = self.locks.release(&lock).await;
        // Return before alert evaluation when the 20ms FR calculation
        // throttle is active. Keep that outer gate around ratio alerts; all alert families also
        // share the pure helper's strict 10s warning interval.
        let evaluate_price_alerts = !matches!(
            &result,
            Ok(HedgingTickObservation::BatchIdle {
                reason: "fr-calculation-throttle",
            })
        );
        if evaluate_price_alerts {
            self.evaluate_price_alerts(&record).await;
        }
        match result {
            Ok(observation) => {
                // 组合锁已释放、执行 Future 已返回：资金不足只改内存为停用并保留原因，
                // 写库由后台卡片持久化负责，之后不再逐 Tick 重复同一失败。
                if observation.is_funds_shortage()
                    && let Some(diagnostic) = observation.diagnostic()
                {
                    self.runtime_hedgings
                        .pause_for_funds(&self.id, diagnostic.message)
                        .await;
                }
                let mut current = self.runtime_state.observation.lock().await;
                *current = Some(observation.after(*current));
                drop(current);
                self.log_tick_observation_after_unlock(tick_log, observation);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Price alerts use the same card averages, but queue only after trading and unlock.
    async fn evaluate_price_alerts(&self, record: &HedgingRecord) {
        let options = &record.execution.card_options;
        if options.price_alert.is_none()
            && options.greater_price_alert.is_none()
            && options.less_price_alert.is_none()
        {
            return;
        }
        let h = &record.state.hedging;
        let Ok(quotes) = self
            .ticks
            .latest_pair_bbo(hedging_pair_id(&h.long), hedging_pair_id(&h.short))
            .await
        else {
            return;
        };
        let Ok(now_ns) = unix_timestamp_ns() else {
            return;
        };
        let a = self
            .accounts
            .strategy_positions
            .position(&h.id, &h.long, arb_domain::EpisodeLeg::Long)
            .await;
        let b = self
            .accounts
            .strategy_positions
            .position(&h.id, &h.short, arb_domain::EpisodeLeg::Short)
            .await;
        let config = FuturesRatioConfig::from_params(&h.params)
            .filter(|_| arb_domain::is_ratio_strategy(&h.strategy));
        // 价格指标与开平信号同一口径：B 腿价格先换算到 A 腿计价币。
        let fx = hedging_quote_fx(&self.markets, &self.fx, &h.long, &h.short, now_ns)
            .await
            .rate;
        let mut card = self.runtime_state.card.lock().await;
        let evaluation = crate::evaluate_card_price_alerts(
            options,
            card.price_alert,
            crate::CardPriceAlertInput {
                is_ratio: config.is_some(),
                open_point: if config.is_some() {
                    quotes
                        .first
                        .ask_price
                        .checked_div(quotes.second.bid_price * fx)
                } else {
                    crate::symmetric_spread_bps(
                        quotes.second.bid_price * h.scale * fx,
                        quotes.first.ask_price,
                    )
                },
                close_point: if config.is_some() {
                    quotes
                        .first
                        .bid_price
                        .checked_div(quotes.second.ask_price * fx)
                } else {
                    crate::symmetric_spread_bps(
                        quotes.second.ask_price * h.scale * fx,
                        quotes.first.bid_price,
                    )
                },
                open_change_percent: a.entry_price.and_then(|price| {
                    crate::card_price_change_percent(
                        price,
                        (quotes.first.bid_price + quotes.first.ask_price) / Decimal::from(2),
                    )
                }),
                close_change_percent: b.entry_price.and_then(|price| {
                    crate::card_price_change_percent(
                        price,
                        (quotes.second.bid_price + quotes.second.ask_price) / Decimal::from(2),
                    )
                }),
                regression: config.and_then(|config| config.regression_ratio),
                now_ms: now_ns / 1_000_000,
            },
        );
        card.price_alert = evaluation.next_state;
        drop(card);
        for event in evaluation.events {
            use crate::CardPriceAlertEvent;
            let text = match event {
                CardPriceAlertEvent::PriceChange {
                    open_change_percent,
                    close_change_percent,
                } => format!("价格变化 A={open_change_percent:?}% B={close_change_percent:?}%"),
                CardPriceAlertEvent::Greater { label } => format!("价格指标高于 {label}"),
                CardPriceAlertEvent::Less { label } => format!("价格指标低于 {label}"),
            };
            self.runtime_hedgings
                .enqueue_notification(format!("{}: {text}", record.state.display_name))
                .await;
        }
    }

    /// The Tick path owns the combination lock only for this evaluation and always releases it.
    /// Pending descriptors use card timeout handling; no account imbalance schedules normal orders.
    #[allow(clippy::too_many_lines)]
    async fn evaluate_locked(&self, record: HedgingRecord) -> Result<HedgingTickObservation> {
        // An explicit close is owned by the independent reducer. In particular, do not retry
        // old opening requests, consume a rebalance, or apply signal gates while it is active.
        if record.state.hedging.status == HedgingStatus::ReduceOnly {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "explicit-close",
            });
        }
        validate_runtime_strategy(&record)?;
        let hedging = &record.state.hedging;
        // A delisted, settling or suspended product publishes metadata but must not receive new
        // signal orders. Only the in-memory MarketStore is read here.
        for (role, leg) in [("long", &hedging.long), ("short", &hedging.short)] {
            if self
                .markets
                .instrument(&hedging_pair(leg))
                .await
                .is_some_and(|metadata| metadata.trading_status == InstrumentTradingStatus::Halted)
            {
                return Ok(HedgingTickObservation::InstrumentNotReady {
                    role,
                    reason: INSTRUMENT_HALTED_REASON,
                });
            }
        }
        for (role, leg) in [("long", &hedging.long), ("short", &hedging.short)] {
            let Some(ports) = self
                .execution
                .resolve(&hedging_account_scope(leg), leg.market_type)
                .await
                .filter(|ports| ports.has_initial_positions(&leg.instrument))
            else {
                return Ok(HedgingTickObservation::ExecutionPortUnavailable { role });
            };
            if let Some(reason) = ports
                .preparation
                .instrument_execution_block(&leg.instrument)
            {
                return Ok(HedgingTickObservation::InstrumentNotReady { role, reason });
            }
        }
        self.execute_target(record).await
    }
}

/// 正常订单由 Tick Worker 选择；本轮结束后释放组合锁，后台只查询原单及显式减仓。
impl HedgingStrategyWorker {
    #[allow(clippy::too_many_lines)] // Keep the final fact recheck adjacent to BBO and port resolution.
    async fn execute_target(&self, record: HedgingRecord) -> Result<HedgingTickObservation> {
        let clock_sample = std::time::Instant::now();
        let now_ns = unix_timestamp_ns()?;
        {
            let mut card = self.runtime_state.card.lock().await;
            if card
                .started_at_ns
                .is_some_and(|started| now_ns.saturating_sub(started) < 1_200_000_000)
            {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "card-startup-warmup",
                });
            }
            if arb_domain::is_ratio_strategy(&record.state.hedging.strategy)
                && card
                    .last_calculation_ns
                    .is_some_and(|last| now_ns - last < 20_000_000)
            {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "fr-calculation-throttle",
                });
            }
            card.last_calculation_ns = Some(now_ns);
        }
        let long_pair = hedging_pair_id(&record.state.hedging.long);
        let short_pair = hedging_pair_id(&record.state.hedging.short);
        let mut quotes = match self.ticks.latest_pair_bbo(long_pair, short_pair).await {
            Ok(quotes) => quotes,
            Err(error) => {
                if let PairBboSnapshotError::Stale { pair_id, .. } = error {
                    let leg = if pair_id == long_pair {
                        Some(record.state.hedging.long.clone())
                    } else if pair_id == short_pair {
                        Some(record.state.hedging.short.clone())
                    } else {
                        None
                    };
                    if let Some(leg) = leg {
                        self.exchange_events
                            .publish_alert(leg, ExchangeAlertStage::Book, "盘口不新鲜")
                            .await;
                    }
                }
                return Ok(HedgingTickObservation::MarketDataUnavailable {
                    stage: "execution",
                    error,
                });
            }
        };
        {
            let snapshot_ns = now_ns.saturating_add(
                i64::try_from(clock_sample.elapsed().as_nanos()).unwrap_or(i64::MAX),
            );
            let timestamps = [
                quotes.first.source_at_ns / 1_000_000,
                quotes.second.source_at_ns / 1_000_000,
            ];
            let mut card = self.runtime_state.card.lock().await;
            card.books.observe(timestamps);
            let clock_offset_ms = self
                .runtime_hedgings
                .clock_offset_ms
                .load(Ordering::Relaxed);
            let corrected_now = now_ns / 1_000_000 + clock_offset_ms;
            let slow_venue = [
                record.state.hedging.long.venue,
                record.state.hedging.short.venue,
            ]
            .into_iter()
            .any(|venue| venue_execution_policy(venue).slow_book_freshness);
            let accepted =
                card.books
                    .accepts(timestamps, corrected_now, record.execution.mode, slow_venue);
            let source_now = snapshot_ns.saturating_add(clock_offset_ms.saturating_mul(1_000_000));
            let age = |now: i64, at| {
                now.checked_sub(at)
                    .and_then(|value| u64::try_from(value).ok())
            };
            let books = [quotes.first, quotes.second];
            crate::latency_metrics::save_freshness(crate::latency_metrics::Freshness {
                receipt: books.map(|book| age(snapshot_ns, book.received_at_ns)),
                source: books.map(|book| age(source_now, book.source_at_ns)),
                rejected: !accepted,
            });
            if !accepted {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "card-book-freshness",
                });
            }
            // The source rule approves this calculation. Do not reintroduce receipt TTL in plan_leg.
            quotes.first.valid_until_ns = now_ns;
            quotes.second.valid_until_ns = now_ns;
        }
        let Some(long_metadata) = self
            .markets
            .instrument(&hedging_pair(&record.state.hedging.long))
            .await
        else {
            return Ok(HedgingTickObservation::MissingMetadata { role: "long" });
        };
        let Some(short_metadata) = self
            .markets
            .instrument(&hedging_pair(&record.state.hedging.short))
            .await
        else {
            return Ok(HedgingTickObservation::MissingMetadata { role: "short" });
        };
        let Some(long_actual) = self
            .accounts
            .strategy_position_for_transfer_with_metadata(
                &record.state.hedging.id,
                &record.state.hedging.long,
                PositionSide::Long,
                record.execution.card_options.transfer,
                &long_metadata,
            )
            .await
        else {
            return Ok(HedgingTickObservation::MissingAccountState { role: "long" });
        };
        let Some(short_actual) = self
            .accounts
            .strategy_position_for_transfer_with_metadata(
                &record.state.hedging.id,
                &record.state.hedging.short,
                PositionSide::Short,
                record.execution.card_options.transfer,
                &short_metadata,
            )
            .await
        else {
            return Ok(HedgingTickObservation::MissingAccountState { role: "short" });
        };
        let Some(long_ports) = self
            .execution
            .resolve(&long_actual.key.account, long_actual.key.market_type)
            .await
            .filter(|ports| ports.has_initial_positions(&long_actual.key.instrument))
        else {
            return Ok(HedgingTickObservation::ExecutionPortUnavailable { role: "long" });
        };
        let Some(short_ports) = self
            .execution
            .resolve(&short_actual.key.account, short_actual.key.market_type)
            .await
            .filter(|ports| ports.has_initial_positions(&short_actual.key.instrument))
        else {
            return Ok(HedgingTickObservation::ExecutionPortUnavailable { role: "short" });
        };
        let context = TargetExecutionContext {
            hl_close_allow_reverse_position: self
                .runtime_hedgings
                .hl_close_allow_reverse_position
                .load(Ordering::Relaxed),
            fx: self.fx.conversion(
                &short_metadata.quote_asset,
                &long_metadata.quote_asset,
                now_ns,
            ),
            record,
            quotes,
            long_actual,
            short_actual,
            long_metadata,
            short_metadata,
            long_ports,
            short_ports,
            now_ns,
        };
        // Existing confirmationPendingUntil guards belong to excluded CFD products. The eight
        // native products consume explicit rebalance before status/startTime and ordinary pending.
        let rebalance = self.runtime_state.card.lock().await.rebalance.take();
        if let Some(mode) = rebalance {
            return self.execute_explicit_rebalance(context, mode).await;
        }
        // Disabled or unstarted card status pauses ordinary calculations; account-risk reduction precedes that gate.
        let (_, force_reduce) = self.card_risk(&context).await;
        if !force_reduce
            && (context.record.state.hedging.status == HedgingStatus::Disabled
                || context.now_ns / 1_000_000 < context.record.execution.card_options.start_time_ms)
        {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "card-disabled",
            });
        }
        if let Some(observation) = self.handle_card_pending(&context).await? {
            return Ok(observation);
        }
        if is_position_cycle_strategy(&context.record.state.hedging.strategy)
            && (context.record.state.hedging.status == HedgingStatus::Running || force_reduce)
        {
            self.execute_signal_batch(context).await
        } else {
            self.execute_resolved_target(context).await
        }
    }

    #[allow(clippy::too_many_lines)] // One explicitly requested action, including no-borrow checks.
    async fn execute_explicit_rebalance(
        &self,
        mut context: TargetExecutionContext,
        mode: arb_domain::CardRebalanceMode,
    ) -> Result<HedgingTickObservation> {
        use crate::{CardRebalanceInput, CardRebalancePair};
        {
            let mut card = self.runtime_state.card.lock().await;
            card.stopped = false;
            card.execution_error = None;
            card.single_leg = false;
            card.ab_pending = None;
            card.last_trade_ns = Some(context.now_ns);
        }
        let old_orders = self.accounts.active_strategy_orders(&self.id).await;
        self.accounts.supersede_strategy_orders(&old_orders).await;
        context.record.execution.mode = arb_domain::TradingMode::Boost;
        context.record.execution.ab_first = None;
        let h = &context.record.state.hedging;
        let a_kind = PairMarketKind::from_market_type(h.long.market_type);
        let b_kind = PairMarketKind::from_market_type(h.short.market_type);
        let ratio = arb_domain::is_ratio_strategy(&h.strategy);
        let pair = match (a_kind, b_kind, ratio) {
            (PairMarketKind::Spot, PairMarketKind::Contract, true) => CardRebalancePair::Sr,
            (PairMarketKind::Contract, PairMarketKind::Contract, true) => CardRebalancePair::Fr,
            (PairMarketKind::Spot, PairMarketKind::Contract, false) => CardRebalancePair::Sf,
            (PairMarketKind::Contract, PairMarketKind::Contract, false) => CardRebalancePair::Ff,
            (PairMarketKind::Contract, PairMarketKind::Spot, false) => CardRebalancePair::Fs,
            _ => CardRebalancePair::Ss,
        };
        let quantities = [context.long_actual.quantity, context.short_actual.quantity];
        let prices = [
            context.long_actual.entry_price.unwrap_or(
                (context.quotes.first.bid_price + context.quotes.first.ask_price) / Decimal::TWO,
            ),
            context.short_actual.entry_price.unwrap_or(
                (context.quotes.second.bid_price + context.quotes.second.ask_price) / Decimal::TWO,
            ),
        ];
        let metadata = [&context.long_metadata, &context.short_metadata];
        let step = metadata.map(|m| m.quantity_step.unwrap_or_default());
        let mut minimum = metadata.map(|m| m.min_quantity.unwrap_or_default());
        if ratio {
            let min_notional = card_minimum_notional(&context);
            for index in 0..2 {
                let m = metadata[index];
                let Some(range) = RatioQuantityRange::refresh(
                    None,
                    prices[index],
                    StrategistMarketInput {
                        max_quantity: m.max_market_quantity,
                        last_price: prices[index],
                        lot_size: step[index],
                        min_quantity: minimum[index],
                        min_notional: m.min_notional.unwrap_or_default(),
                    },
                    min_notional,
                    context
                        .record
                        .execution
                        .max_order_notional
                        .max(min_notional),
                ) else {
                    return Ok(HedgingTickObservation::OrderSizeUnavailable);
                };
                minimum[index] = range.minimum;
            }
        }
        let value_ratio = FuturesRatioConfig::from_params(&h.params)
            .filter(|_| ratio)
            .map_or(Decimal::ONE, |config| config.position_value_ratio);
        let Some((leg, quantity)) = crate::plan_card_rebalance(CardRebalanceInput {
            pair,
            mode,
            a_kind,
            b_kind,
            custom_ratio: value_ratio != Decimal::ONE,
            value_ratio,
            scale: h.scale,
            quantities,
            prices,
            order_prices: {
                let bbo =
                    target_action_bbo(&context.quotes, mode == arb_domain::CardRebalanceMode::Fill);
                [bbo.long_price, bbo.short_price]
            },
            max_notional: Some(context.record.execution.max_order_notional),
            minimum,
            step,
        }) else {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "rebalance-noop",
            });
        };
        let index = usize::from(leg == arb_domain::EpisodeLeg::Short);
        let physical_opening = (mode == arb_domain::CardRebalanceMode::Fill)
            != context
                .record
                .execution
                .card_options
                .transfer
                .is_some_and(|transfer| transfer.reduces(leg));
        // Rebalance bypasses ordinary signals, but the selected opening still obeys its card
        // capacity. FS's spot B leg has an inventory checker rather than a holding ceiling.
        if physical_opening && !self.runtime_hedgings.allows_opening(context.now_ns).await {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "card-max-hold",
            });
        }
        if physical_opening && !(pair == CardRebalancePair::Fs && index == 1) {
            let Some(settings) = context.record.execution.notional else {
                return Ok(HedgingTickObservation::NotionalSettingsMissing { stage: "rebalance" });
            };
            let (reference, held, amount) = if ratio {
                let value_scale = if index == 0 {
                    value_ratio.min(Decimal::ONE)
                } else {
                    (Decimal::ONE / value_ratio).min(Decimal::ONE)
                };
                (prices[index] / value_scale, quantities[index], quantity)
            } else {
                let reference = context
                    .long_actual
                    .entry_price
                    .zip(context.short_actual.entry_price)
                    .filter(|(a, b)| *a > Decimal::ZERO && *b > Decimal::ZERO)
                    .map_or_else(
                        || {
                            if a_kind == PairMarketKind::Spot {
                                (context.quotes.first.bid_price + context.quotes.first.ask_price)
                                    / Decimal::TWO
                            } else {
                                (context.quotes.second.bid_price + context.quotes.second.ask_price)
                                    * h.scale
                                    / Decimal::TWO
                            }
                        },
                        |(a, b)| (a + b * h.scale) / Decimal::TWO,
                    );
                let scale = if index == 1 { h.scale } else { Decimal::ONE };
                (reference, quantities[index] / scale, quantity / scale)
            };
            if amount
                > crate::card_opening_capacity(settings.max_position_notional, reference, held)
            {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "rebalance-capacity",
                });
            }
        }
        let mut targets = quantities;
        targets[index] = if physical_opening {
            quantities[index] + quantity
        } else {
            (quantities[index] - quantity).max(Decimal::ZERO)
        };
        let mut limits = [Decimal::ZERO; 2];
        limits[index] = quantity;
        let (first, second) = plan_order_legs(
            &context, targets[0], targets[1], limits[0], limits[1], false,
        )?;
        let (decision, trading_leg, ports, role) = if index == 0 {
            (&first, &h.long, &context.long_ports, "long")
        } else {
            (&second, &h.short, &context.short_ports, "short")
        };
        if let LegPlanDecision::Ready(plan) = decision
            && PairMarketKind::from_market_type(trading_leg.market_type) == PairMarketKind::Spot
        {
            let cash_role = if plan.order.side == arb_domain::OrderSide::Sell {
                "short"
            } else {
                "long"
            };
            let available = leg_available_opening_balance(
                &self.accounts,
                trading_leg,
                metadata[index],
                ports,
                cash_role,
                plan.order.limit_price,
            )
            .await
            .unwrap_or_default();
            let required = plan
                .order
                .quote_quantity
                .unwrap_or(plan.order.quantity * plan.order.limit_price);
            if available < required {
                return Ok(HedgingTickObservation::OpeningBalanceInsufficient {
                    role,
                    available,
                    minimum_per_leg: required,
                });
            }
        }
        self.submit_planned_batch(
            &context,
            PlannedPairBatch {
                first,
                second,
                long_target: targets[0],
                short_target: targets[1],
                closing_rate: None,
                size: TargetExecutionSize {
                    quantity,
                    selected_notional: quantity * prices[index],
                    common_step: step[index],
                    opening_balance_limit: None,
                },
            },
        )
        .await
    }

    async fn card_risk(&self, context: &TargetExecutionContext) -> (bool, bool) {
        let mut mmr = [None, None];
        let mut liq = [None, None];
        for (index, position) in [&context.long_actual, &context.short_actual]
            .into_iter()
            .enumerate()
        {
            if PairMarketKind::from_market_type(position.key.market_type)
                != PairMarketKind::Contract
            {
                continue;
            }
            if let Some(risk) = self
                .accounts
                .account_risk(&position.key.account, position.key.market_type)
                .await
            {
                mmr[index] = crate::card_maintenance_ratio(&risk.risk_metrics);
            }
            if venue_execution_policy(position.key.account.venue).reads_liquidation_distance {
                let positions = self.accounts.positions(&position.key.account).await;
                // FS reads the leg A futures liquidation position under SHORT, whereas
                // FF/FR use LONG for leg A.
                let side = if index == 0
                    && PairMarketKind::from_market_type(context.short_actual.key.market_type)
                        == PairMarketKind::Contract
                {
                    PositionSide::Long
                } else {
                    PositionSide::Short
                };
                let Some(position) = positions.iter().find(|p| {
                    p.key.market_type == position.key.market_type
                        && p.key.instrument == position.key.instrument
                        && (p.key.side == side || p.key.side == PositionSide::OneWay)
                        && p.matches_direction(side)
                }) else {
                    continue;
                };
                let metric = |kind| {
                    position
                        .risk_metrics
                        .iter()
                        .find(|m| m.kind == kind)
                        .and_then(|m| m.value)
                };
                liq[index] = metric(arb_domain::RiskMetricKind::LiquidationDistance)
                    .map(|value| value.abs())
                    .or_else(|| {
                        metric(arb_domain::RiskMetricKind::MarkPrice)
                            .zip(position.liquidation_price)
                            .filter(|(mark, price)| *mark > Decimal::ZERO && *price > Decimal::ZERO)
                            .map(|(mark, price)| ((mark - price) / mark).abs().round_dp(4))
                    });
            }
        }
        let hedging = &context.record.state.hedging;
        let spot_spot = [hedging.long.market_type, hedging.short.market_type]
            .into_iter()
            .all(|m| PairMarketKind::from_market_type(m) == PairMarketKind::Spot);
        crate::card_risk_action(&context.record.execution, mmr, liq, spot_spot)
    }

    async fn handle_card_pending(
        &self,
        context: &TargetExecutionContext,
    ) -> Result<Option<HedgingTickObservation>> {
        use crate::CardPendingAction;
        let pending = self.accounts.active_strategy_orders(&self.id).await;
        let (_, force_reduce) = self.card_risk(context).await;
        if self
            .runtime_state
            .card
            .lock()
            .await
            .recover_for_risk(force_reduce)
        {
            self.accounts.supersede_strategy_orders(&pending).await;
            return Ok(Some(HedgingTickObservation::BatchIdle {
                reason: "card-risk-recovery",
            }));
        }
        let action = {
            let mut card = self.runtime_state.card.lock().await;
            if card.last_trade_ns.is_none() && !pending.is_empty() {
                card.last_trade_ns = Some(context.now_ns);
            }
            let attempts = pending
                .iter()
                .map(|order| order.attempts)
                .max()
                .unwrap_or(0);
            card.risk_reduction = force_reduce;
            card.pending_action(
                pending.len(),
                attempts,
                if force_reduce { 12 } else { 2 },
                context.now_ns,
            )
        };
        match action {
            CardPendingAction::Continue => Ok(None),
            CardPendingAction::Wait => Ok(Some(HedgingTickObservation::PendingIntent)),
            CardPendingAction::Stop => Ok(Some(HedgingTickObservation::BatchIdle {
                reason: "card-stop-trade",
            })),
            CardPendingAction::Retry => {
                let original = &pending[0];
                if product_execution_policy(original.order.venue, original.order.market_type)
                    .unknown_submit_stops_instead_of_retry
                {
                    self.runtime_state.card.lock().await.stopped = true;
                    return Ok(Some(HedgingTickObservation::BatchIdle {
                        reason: "stock-unknown-no-resubmit",
                    }));
                }
                self.retry_card_order(original).await?;
                Ok(Some(HedgingTickObservation::PendingIntent))
            }
        }
    }

    async fn retry_card_order(&self, pending: &crate::PendingOrder) -> Result<()> {
        let Some(owner) = self
            .accounts
            .strategy_positions
            .order_owner(pending.account(), &pending.order)
            .await
        else {
            return Ok(());
        };
        let (leg, role) = if owner.leg == arb_domain::EpisodeLeg::Long {
            (&owner.long, PositionSide::Long)
        } else {
            (&owner.short, PositionSide::Short)
        };
        let Some(metadata) = self.markets.instrument(&hedging_pair(leg)).await else {
            return Ok(());
        };
        let Some(ports) = self
            .execution
            .resolve(pending.account(), pending.order.market_type)
            .await
        else {
            return Ok(());
        };
        let Some(position) = self
            .accounts
            .strategy_position_for_transfer_with_metadata(
                &owner.hedging,
                leg,
                role,
                owner.transfer,
                &metadata,
            )
            .await
        else {
            return Ok(());
        };
        let mut order = pending.order.clone();
        order.client_order_id = execution_client_order_id()?;
        let delta = if owner.opening {
            order.quantity
        } else {
            -order.quantity
        };
        let plan = crate::PlannedLeg {
            order,
            position_seed: position,
            account_seed: None,
            signed_delta: delta,
            opening: owner.opening,
            ownership: Some(owner.clone()),
            strategy_id: self
                .accounts
                .strategy_positions
                .order_strategy_id(pending.account(), &pending.order)
                .await,
            quantity_step: metadata.quantity_step,
            min_quantity: metadata.min_quantity,
            min_notional: metadata.min_notional,
            instrument_kind: metadata.instrument_kind,
            margin_asset: metadata
                .settle_asset
                .as_ref()
                .unwrap_or(&metadata.quote_asset)
                .clone(),
        };
        let execution_settings = self.runtime_state.record.read().await.execution;
        let leverage = if owner.leg == arb_domain::EpisodeLeg::Long {
            execution_settings.long_leverage
        } else {
            execution_settings.short_leverage
        };
        let result = PositionConvergenceExecutor::new(&self.accounts)
            .execute_retry(
                ExecutionLeg {
                    decision: LegPlanDecision::Ready(Box::new(plan)),
                    leverage,
                    preparation: ports.preparation.as_ref(),
                    execution: ports.execution.as_ref(),
                },
                &pending.token,
            )
            .await;
        record_execution_errors(&self.runtime_hedgings, &self.id, &[(leg, &result)]).await;
        self.trade_logs
            .emit_repair_result(&self.id, "retry", leg, &result);
        Ok(())
    }

    #[allow(clippy::too_many_lines)] // Resolve one coherent in-memory snapshot before approving a batch.
    async fn execute_signal_batch(
        &self,
        mut context: TargetExecutionContext,
    ) -> Result<HedgingTickObservation> {
        let (risk_forbid, force_reduce) = self.card_risk(&context).await;
        // A manual open is consumed by the first batch evaluation; it never waits for a later price.
        let manual_open = self
            .runtime_state
            .card
            .lock()
            .await
            .manual_open_requested_ns
            .take()
            .is_some_and(|requested| {
                context.now_ns.saturating_sub(requested) <= MANUAL_OPEN_TTL_NS
            });
        if self.runtime_state.card.lock().await.stopped && !force_reduce {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "card-stop-trade",
            });
        }
        let record = &context.record;
        let hedging = &record.state.hedging;
        let ratio_mode = arb_domain::is_ratio_strategy(&hedging.strategy);
        let transfer = record.execution.card_options.transfer;
        let reducing_transfer_leg = |role: &str| {
            transfer.is_some_and(|transfer| {
                transfer.reduces(if role == "long" {
                    arb_domain::EpisodeLeg::Long
                } else {
                    arb_domain::EpisodeLeg::Short
                })
            })
        };
        let full_latch_enabled = |role: &str| {
            !ratio_mode
                && record.execution.full_to_disable_open
                && !reducing_transfer_leg(role)
                && (role == "long"
                    || PairMarketKind::from_market_type(hedging.short.market_type)
                        == PairMarketKind::Contract)
        };
        let Some(settings) = record.execution.notional else {
            return Ok(HedgingTickObservation::NotionalSettingsMissing { stage: "target" });
        };
        let flat = pair_close_is_noop(&PairCloseCheck {
            record,
            quotes: &context.quotes,
            long_actual: &context.long_actual,
            short_actual: &context.short_actual,
            long_metadata: &context.long_metadata,
            short_metadata: &context.short_metadata,
            now_ns: context.now_ns,
        })?;
        let reference = |position: &AccountPosition, bid: Decimal, ask: Decimal| {
            position
                .entry_price
                .filter(|p| *p > Decimal::ZERO)
                .unwrap_or((bid + ask) / Decimal::TWO)
        };
        let a_ref = reference(
            &context.long_actual,
            context.quotes.first.bid_price,
            context.quotes.first.ask_price,
        );
        let b_ref = reference(
            &context.short_actual,
            context.quotes.second.bid_price,
            context.quotes.second.ask_price,
        );
        let market = |metadata: &InstrumentMetadata, price| StrategistMarketInput {
            max_quantity: metadata.max_market_quantity,
            last_price: price,
            lot_size: metadata.quantity_step.unwrap_or_default(),
            min_quantity: metadata.min_quantity.unwrap_or_default(),
            min_notional: metadata.min_notional.unwrap_or_default(),
        };
        let minimum_notional = card_minimum_notional(&context);
        let maximum_notional = record.execution.max_order_notional.max(minimum_notional);
        let mut ranges = self.runtime_state.ratio_ranges.lock().await;
        let refreshed = if ratio_mode {
            RatioQuantityRange::refresh(
                ranges.0,
                a_ref,
                market(&context.long_metadata, a_ref),
                minimum_notional,
                maximum_notional,
            )
            .zip(RatioQuantityRange::refresh(
                ranges.1,
                b_ref,
                market(&context.short_metadata, b_ref),
                minimum_notional,
                maximum_notional,
            ))
        } else {
            crate::spread_quantity_range(
                ranges.0,
                market(
                    &context.long_metadata,
                    (context.quotes.first.bid_price + context.quotes.first.ask_price)
                        / Decimal::TWO,
                ),
                market(
                    &context.short_metadata,
                    (context.quotes.second.bid_price + context.quotes.second.ask_price)
                        / Decimal::TWO,
                ),
                hedging.scale,
                PairMarketKind::from_market_type(hedging.long.market_type),
                minimum_notional,
                maximum_notional,
            )
            .map(|range| (range, range))
        };
        let Some((a_range, b_range)) = refreshed else {
            return Ok(HedgingTickObservation::OrderSizeUnavailable);
        };
        *ranges = (Some(a_range), Some(b_range));
        drop(ranges);
        let (open_metric, close_metric, entry, exit) = if ratio_mode {
            let Some(config) = FuturesRatioConfig::from_params(&hedging.params) else {
                return Ok(HedgingTickObservation::StrategyParametersMissing);
            };
            let Some(q) = futures_ratio_quotes(
                context.quotes.first.bid_price,
                context.quotes.first.ask_price,
                context.quotes.second.bid_price * context.fx.rate,
                context.quotes.second.ask_price * context.fx.rate,
                config.regression_ratio,
            ) else {
                return Ok(HedgingTickObservation::OrderSizeUnavailable);
            };
            (
                q.open_ratio,
                q.close_ratio,
                config.entry_ratio,
                config.exit_ratio,
            )
        } else {
            let Some((_, entry, exit)) = spread_threshold_parameters(hedging) else {
                return Ok(HedgingTickObservation::StrategyParametersMissing);
            };
            let open = crate::symmetric_spread_bps(
                context.quotes.second.bid_price * hedging.scale * context.fx.rate,
                context.quotes.first.ask_price,
            );
            let close = crate::symmetric_spread_bps(
                context.quotes.second.ask_price * hedging.scale * context.fx.rate,
                context.quotes.first.bid_price,
            );
            let (Some(open), Some(close)) = (open, close) else {
                return Ok(HedgingTickObservation::OrderSizeUnavailable);
            };
            (open, close, entry, exit)
        };
        let stop_crossed = record.execution.stop_loss.is_some_and(|stop| {
            if ratio_mode {
                close_metric < stop
            } else {
                close_metric > stop
            }
        });
        // Stop loss outranks completing an AB pair: every exit of the AB branch below returns
        // before the stop-loss evaluation, so a back leg that cannot be sent would otherwise
        // hold a single-leg position past the stop. The memory is dropped, not deferred, so the
        // back leg cannot open after the stop-loss close. A closing back leg still completes:
        // it only reduces, and dropping it would unbalance the stop-loss close itself.
        let ab_pending = {
            let mut card = self.runtime_state.card.lock().await;
            if (stop_crossed || card.stop_loss_closing)
                && card.ab_pending.is_some_and(|pending| pending.opening)
            {
                card.ab_pending = None;
            }
            card.ab_pending
        };
        if let Some(pending) = ab_pending.filter(|_| !force_reduce) {
            if !self
                .runtime_hedgings
                .allows_trades(&[&hedging.long, &hedging.short], context.now_ns)
                .await
            {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "card-order-rate-limit",
                });
            }
            let (qa, qb) = match pending.leg {
                arb_domain::EpisodeLeg::Long => (pending.quantity, Decimal::ZERO),
                arb_domain::EpisodeLeg::Short => (Decimal::ZERO, pending.quantity),
            };
            if pending.opening {
                if !self.runtime_hedgings.allows_opening(context.now_ns).await {
                    return Ok(HedgingTickObservation::BatchIdle {
                        reason: "card-max-hold",
                    });
                }
                let (leg, metadata, ports, role, price, held) =
                    if pending.leg == arb_domain::EpisodeLeg::Long {
                        (
                            &hedging.long,
                            &context.long_metadata,
                            &context.long_ports,
                            "long",
                            context.quotes.first.ask_price,
                            context.long_actual.quantity,
                        )
                    } else {
                        (
                            &hedging.short,
                            &context.short_metadata,
                            &context.short_ports,
                            "short",
                            context.quotes.second.bid_price,
                            context.short_actual.quantity / hedging.scale,
                        )
                    };
                let reference = context
                    .long_actual
                    .entry_price
                    .zip(context.short_actual.entry_price)
                    .filter(|(a, b)| *a > Decimal::ZERO && *b > Decimal::ZERO)
                    .map_or(a_range.reference_price, |(a, b)| {
                        (a + b * hedging.scale) / Decimal::TWO
                    });
                let normalized = if role == "long" {
                    pending.quantity
                } else {
                    pending.quantity / hedging.scale
                };
                if normalized
                    > crate::card_opening_capacity(settings.max_position_notional, reference, held)
                {
                    if full_latch_enabled(role) {
                        self.runtime_state.card.lock().await.disable_open = true;
                    }
                    return Ok(HedgingTickObservation::BatchIdle {
                        reason: "ab-capacity",
                    });
                }
                if ports.opening_balance_policy != OpeningBalancePolicy::ExchangeMargin {
                    let available = leg_available_opening_balance(
                        &self.accounts,
                        leg,
                        metadata,
                        ports,
                        role,
                        price,
                    )
                    .await
                    .unwrap_or_default();
                    if available < pending.quantity * price {
                        return Ok(HedgingTickObservation::OpeningBalanceInsufficient {
                            role,
                            available,
                            minimum_per_leg: pending.quantity * price,
                        });
                    }
                }
            }
            let direction = if pending.opening {
                Decimal::ONE
            } else {
                -Decimal::ONE
            };
            let long_target = context.long_actual.quantity + direction * qa;
            let short_target = context.short_actual.quantity + direction * qb;
            let (first, second) = plan_order_legs(
                &context,
                long_target,
                short_target,
                qa,
                qb,
                !pending.opening,
            )?;
            return self
                .submit_planned_batch(
                    &context,
                    PlannedPairBatch {
                        first,
                        second,
                        long_target,
                        short_target,
                        closing_rate: None,
                        size: TargetExecutionSize {
                            quantity: qa,
                            selected_notional: qa * context.quotes.first.ask_price
                                + qb * context.quotes.second.bid_price,
                            common_step: context.long_metadata.quantity_step.unwrap_or_default(),
                            opening_balance_limit: None,
                        },
                    },
                )
                .await;
        }
        let (held, reserve) = crate::position_batch_amounts(
            ratio_mode,
            (context.long_actual.quantity, context.short_actual.quantity),
            (a_ref, b_ref),
            (a_range, b_range),
        );
        let closing_bbo = target_action_bbo(&context.quotes, false);
        let (market_close_value, _) = crate::spread_close_amounts(
            closing_bbo,
            (context.long_actual.quantity, context.short_actual.quantity),
            hedging.scale,
        );
        if !force_reduce
            && !self
                .runtime_hedgings
                .allows_trades(&[&hedging.long, &hedging.short], context.now_ns)
                .await
        {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "card-order-rate-limit",
            });
        }
        // A trigger with a position latches reduce-only closing until flat: one rate-limited
        // batch per crossing Tick would otherwise leave the rest open once the spread recovers.
        let (stop_loss, stopped, disabled_open, single_leg) = {
            let mut card = self.runtime_state.card.lock().await;
            if stop_crossed {
                card.disable_open = true;
                if !flat && !card.stop_loss_closing {
                    card.stop_loss_closing = true;
                    card.stop_loss_at_ms = Some(context.now_ns / 1_000_000);
                }
            }
            if flat || record.execution.stop_loss.is_none() {
                card.stop_loss_closing = false;
            }
            (
                stop_crossed || card.stop_loss_closing,
                card.stopped,
                card.disable_open,
                card.single_leg,
            )
        };
        let forced_close = force_reduce || stop_loss;
        if stopped && !force_reduce {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "card-stop-trade",
            });
        }
        let position_reference = context
            .long_actual
            .entry_price
            .zip(context.short_actual.entry_price)
            .filter(|(a, b)| *a > Decimal::ZERO && *b > Decimal::ZERO)
            .map_or(a_range.reference_price, |(a, b)| {
                (a + b * hedging.scale) / Decimal::TWO
            });
        let ratio_input = FuturesRatioBatchInput {
            bbo: closing_bbo,
            long_quantity: context.long_actual.quantity,
            short_quantity: context.short_actual.quantity,
            long_cost_price: a_ref,
            short_cost_price: b_ref,
            long_range: a_range,
            short_range: b_range,
            position_limit: settings.max_position_notional,
            reduce_notional: None,
            position_rate: if ratio_mode {
                self.runtime_hedgings
                    .closing_ratio(
                        hedging,
                        context.long_actual.quantity,
                        context.short_actual.quantity,
                    )
                    .await
            } else {
                None
            },
            value_ratio: FuturesRatioConfig::from_params(&hedging.params)
                .map_or(Decimal::ONE, |config| config.position_value_ratio),
            cold: false,
        };
        let spread_input = SpreadBatchInput {
            transfer,
            bbo: closing_bbo,
            long_quantity: context.long_actual.quantity,
            short_quantity: context.short_actual.quantity,
            scale: hedging.scale,
            long_market: market(&context.long_metadata, a_ref),
            short_market: market(&context.short_metadata, b_ref),
            position_limit: settings.max_position_notional,
            range: a_range,
            position_reference_price: position_reference,
            opening: false,
            reduce_notional: None,
            cold: false,
            long_kind: PairMarketKind::from_market_type(hedging.long.market_type),
            short_kind: PairMarketKind::from_market_type(hedging.short.market_type),
        };
        let close_quantities = |reduce_notional| {
            if ratio_mode {
                futures_ratio_close_batch(FuturesRatioBatchInput {
                    reduce_notional,
                    ..ratio_input
                })
            } else {
                spread_order_batch(&SpreadBatchInput {
                    reduce_notional,
                    ..spread_input
                })
            }
        };
        let native_close_minimum = |metadata: &InstrumentMetadata, price| {
            crate::minimum_order_quantity(target_order_market(metadata, price, false))
        };
        let close_minima =
            native_close_minimum(&context.long_metadata, closing_bbo.long_price).zip(
                native_close_minimum(&context.short_metadata, closing_bbo.short_price),
            );
        let (signal, close_ladder) = if forced_close {
            (
                PositionBatchSignal::Close {
                    reduce_notional: None,
                },
                None,
            )
        } else if manual_open {
            (
                PositionBatchSignal::Open {
                    position_limit: settings.max_position_notional,
                },
                None,
            )
        } else {
            position_batch_signal_with_close_tier(
                PositionBatchSignalInput {
                    ratio: ratio_mode,
                    open_metric,
                    close_metric,
                    entry,
                    exit,
                    position_limit: settings.max_position_notional,
                    held_notional: held,
                    reserve_notional: reserve,
                    close_held_notional: if ratio_mode { held } else { market_close_value },
                    ladder: hedging.position_ladder.as_ref(),
                },
                |amount| {
                    // Check the same native-rounded batch that execution will consume: FR cost
                    // corrections and ordinary ceil sizing cannot be approximated by one amount gate.
                    close_quantities(Some(amount))
                        .zip(close_minima)
                        .is_some_and(|((a, b), (min_a, min_b))| a >= min_a && b >= min_b)
                },
            )
        };
        // Display-only: the card shows the close tier this Tick actually compared.
        self.runtime_state.card.lock().await.close_ladder = close_ladder;
        // 跨稳定币卡片没有可信汇率时只阻止开仓；平仓仍用最后已知汇率判断。
        if matches!(signal, PositionBatchSignal::Open { .. }) && !context.fx.allows_opening() {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "stable-fx-unavailable",
            });
        }
        let signal = match signal {
            PositionBatchSignal::Open { .. }
                if record.execution.disable_open
                    || disabled_open
                    || risk_forbid
                    || !self.runtime_hedgings.allows_opening(context.now_ns).await =>
            {
                PositionBatchSignal::Idle
            }
            PositionBatchSignal::Close { .. }
                if record.execution.disable_close && !forced_close =>
            {
                PositionBatchSignal::Idle
            }
            signal => signal,
        };
        let (opening, limit, reduce) = match signal {
            PositionBatchSignal::Open { position_limit } => (true, position_limit, None),
            PositionBatchSignal::Close { reduce_notional } if !flat => {
                (false, settings.max_position_notional, reduce_notional)
            }
            PositionBatchSignal::Conflict => {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "open-close-signal-conflict",
                });
            }
            _ => {
                *self.runtime_state.spread_cycle_phase.lock().await = Some(if flat {
                    SpreadThresholdCyclePhase::WaitingEntry
                } else {
                    SpreadThresholdCyclePhase::Holding
                });
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "no-current-signal",
                });
            }
        };
        // Cold batches use the card's minimum order notional; manual open always sizes that way.
        let cold = manual_open
            || self
                .runtime_state
                .card
                .lock()
                .await
                .last_trade_ns
                .is_none_or(|last| context.now_ns.saturating_sub(last) > 600_000_000_000);
        let selected = |role: &str| {
            record
                .execution
                .ab_first
                .is_none_or(|leg| (role == "long") == (leg == arb_domain::EpisodeLeg::Long))
        };
        let mut bbo = target_action_bbo(&context.quotes, opening);
        if !ratio_mode
            && !single_leg
            && record.execution.ab_first.is_none()
            && (opening || reduce.is_none_or(|amount| amount >= market_close_value))
            && pretrade_balance_has_cash_long(&hedging.long)
            && let Some((leg, quantity)) = crate::card_pretrade_rebalance(
                [
                    context.long_actual.quantity,
                    context.short_actual.quantity / hedging.scale,
                ],
                a_range.minimum,
                context.long_metadata.quantity_step.unwrap_or_default(),
                [bbo.long_price, bbo.short_price * hedging.scale],
                opening,
            )
        {
            let (trading_leg, metadata, ports, role, qa, qb, price) = match leg {
                arb_domain::EpisodeLeg::Long => (
                    &hedging.long,
                    &context.long_metadata,
                    &context.long_ports,
                    "long",
                    quantity,
                    Decimal::ZERO,
                    bbo.long_price,
                ),
                arb_domain::EpisodeLeg::Short => (
                    &hedging.short,
                    &context.short_metadata,
                    &context.short_ports,
                    "short",
                    Decimal::ZERO,
                    quantity * hedging.scale,
                    bbo.short_price,
                ),
            };
            if pretrade_balance_uses_venue(&hedging.long, &hedging.short, trading_leg) {
                if opening && ports.opening_balance_policy != OpeningBalancePolicy::ExchangeMargin {
                    let available = leg_available_opening_balance(
                        &self.accounts,
                        trading_leg,
                        metadata,
                        ports,
                        role,
                        price,
                    )
                    .await
                    .unwrap_or_default();
                    if available < (qa + qb) * price {
                        return Ok(HedgingTickObservation::OpeningBalanceInsufficient {
                            role,
                            available,
                            minimum_per_leg: (qa + qb) * price,
                        });
                    }
                }
                let held = if role == "long" {
                    context.long_actual.quantity
                } else {
                    context.short_actual.quantity / hedging.scale
                };
                if opening
                    && quantity > crate::card_opening_capacity(limit, position_reference, held)
                {
                    if full_latch_enabled(role) {
                        self.runtime_state.card.lock().await.disable_open = true;
                    }
                    return Ok(HedgingTickObservation::BatchIdle {
                        reason: "pretrade-capacity",
                    });
                }
                let direction = if opening { Decimal::ONE } else { -Decimal::ONE };
                let long_target = context.long_actual.quantity + direction * qa;
                let short_target = context.short_actual.quantity + direction * qb;
                let (first, second) =
                    plan_order_legs(&context, long_target, short_target, qa, qb, !opening)?;
                return self
                    .submit_planned_batch(
                        &context,
                        PlannedPairBatch {
                            first,
                            second,
                            long_target,
                            short_target,
                            closing_rate: None,
                            size: TargetExecutionSize {
                                quantity: qa,
                                selected_notional: (qa + qb) * price,
                                common_step: metadata.quantity_step.unwrap_or_default(),
                                opening_balance_limit: None,
                            },
                        },
                    )
                    .await;
            }
        }
        let mut balance_limit: Option<Decimal> = None;
        if opening {
            // Check the initial block, fall back to minimum, then apply cost correction.
            // The no-borrow boundary also checks inventory for spot B sells.
            // Contract legs size against cached available margin at notional / leverage. A batch
            // the pooled margin cannot carry falls back to the minimum block; whether even that
            // fits stays the executor's single pooled admission (`margin-insufficient`).
            let mut margin_pools =
                Vec::<(AccountScope, String, Decimal, Decimal, Vec<(&str, Decimal)>)>::new();
            for (role, leg, metadata, ports, range, price, depth, leverage) in [
                (
                    "long",
                    &hedging.long,
                    &context.long_metadata,
                    &context.long_ports,
                    a_range,
                    bbo.long_price,
                    bbo.long_size,
                    record
                        .execution
                        .long_leverage
                        .or(context.long_actual.leverage),
                ),
                (
                    "short",
                    &hedging.short,
                    &context.short_metadata,
                    &context.short_ports,
                    b_range,
                    bbo.short_price,
                    bbo.short_size,
                    record
                        .execution
                        .short_leverage
                        .or(context.short_actual.leverage),
                ),
            ] {
                if !selected(role) || reducing_transfer_leg(role) {
                    continue;
                }
                let minimum = range.minimum
                    * if !ratio_mode && role == "short" {
                        hedging.scale
                    } else {
                        Decimal::ONE
                    };
                let candidate = if ratio_mode {
                    range.depth_quantity(depth).unwrap_or(minimum)
                } else {
                    a_range
                        .depth_quantity(bbo.long_size.min(bbo.short_size / hedging.scale))
                        .unwrap_or(minimum)
                        * if role == "short" {
                            hedging.scale
                        } else {
                            Decimal::ONE
                        }
                };
                if ports.opening_balance_policy == OpeningBalancePolicy::ExchangeMargin {
                    let margin_asset = metadata
                        .settle_asset
                        .as_ref()
                        .unwrap_or(&metadata.quote_asset);
                    let account = hedging_account_scope(leg);
                    // Unpublished or stale margin leaves sizing unchanged; the executor applies
                    // the same unavailable/insufficient semantics before submission.
                    let Some(metric) = crate::opening_margin_metric(
                        &self.accounts,
                        &account,
                        leg.market_type,
                        margin_asset,
                    )
                    .await
                    else {
                        continue;
                    };
                    let Some((available, leverage)) =
                        crate::fresh_opening_margin(&metric, leverage, context.now_ns)
                    else {
                        continue;
                    };
                    let currency = metric.currency.unwrap_or_default();
                    let required = candidate * price / leverage;
                    if let Some(pool) = margin_pools
                        .iter_mut()
                        .find(|pool| pool.0 == account && pool.1 == currency)
                    {
                        pool.2 = pool.2.min(available);
                        pool.3 += required;
                        pool.4.push((role, minimum));
                    } else {
                        margin_pools.push((
                            account,
                            currency,
                            available,
                            required,
                            vec![(role, minimum)],
                        ));
                    }
                    continue;
                }
                let Some(available) = leg_available_opening_balance(
                    &self.accounts,
                    leg,
                    metadata,
                    ports,
                    role,
                    price,
                )
                .await
                else {
                    return Ok(HedgingTickObservation::OpeningBalanceUnavailable { role });
                };
                if available < minimum * price {
                    return Ok(HedgingTickObservation::OpeningBalanceInsufficient {
                        role,
                        available,
                        minimum_per_leg: minimum * price,
                    });
                }
                if candidate * price > available {
                    if role == "long" {
                        bbo.long_size = minimum;
                    } else {
                        bbo.short_size = minimum;
                    }
                }
                balance_limit =
                    Some(balance_limit.map_or(available, |previous| previous.min(available)));
            }
            for (_, _, available, required, legs) in margin_pools {
                if required > available {
                    for (role, minimum) in legs {
                        if role == "long" {
                            bbo.long_size = minimum;
                        } else {
                            bbo.short_size = minimum;
                        }
                    }
                }
            }
        }
        if opening && !ratio_mode && record.execution.full_to_disable_open {
            let qa = if cold {
                a_range.minimum
            } else {
                a_range
                    .depth_quantity(bbo.long_size.min(if ratio_mode {
                        bbo.long_size
                    } else {
                        bbo.short_size / hedging.scale
                    }))
                    .unwrap_or(a_range.minimum)
            };
            let qb = if ratio_mode {
                if cold {
                    b_range.minimum
                } else {
                    b_range
                        .depth_quantity(bbo.short_size)
                        .unwrap_or(b_range.minimum)
                }
            } else {
                qa * hedging.scale
            };
            let full = [
                (
                    "long",
                    qa,
                    context.long_actual.quantity,
                    if ratio_mode {
                        a_ref
                    } else {
                        position_reference
                    },
                ),
                (
                    "short",
                    if ratio_mode { qb } else { qb / hedging.scale },
                    if ratio_mode {
                        context.short_actual.quantity
                    } else {
                        context.short_actual.quantity / hedging.scale
                    },
                    if ratio_mode {
                        b_ref
                    } else {
                        position_reference
                    },
                ),
            ]
            .into_iter()
            .any(|(role, q, held, price)| {
                selected(role)
                    && full_latch_enabled(role)
                    && q > crate::card_opening_capacity(limit, price, held)
            });
            if full {
                self.runtime_state.card.lock().await.disable_open = true;
            }
        }
        let closing_rate = if !opening && ratio_mode {
            ratio_input.closing_rate()
        } else {
            None
        };
        let spread_open_input = SpreadBatchInput {
            bbo,
            long_quantity: if selected("long") {
                context.long_actual.quantity
            } else {
                Decimal::ZERO
            },
            short_quantity: if selected("short") {
                context.short_actual.quantity
            } else {
                Decimal::ZERO
            },
            position_limit: limit,
            opening: true,
            cold,
            ..spread_input
        };
        let quantities = if !opening {
            close_quantities(reduce)
        } else if ratio_mode {
            futures_ratio_open_batch(FuturesRatioBatchInput {
                bbo,
                position_limit: limit,
                cold,
                position_rate: None,
                ..ratio_input
            })
        } else {
            spread_order_batch(&spread_open_input)
        };
        let Some((qa, qb)) = quantities else {
            *self.runtime_state.spread_cycle_phase.lock().await = Some(if opening {
                SpreadThresholdCyclePhase::Holding
            } else {
                SpreadThresholdCyclePhase::Closing
            });
            // Explain a flat card whose per-leg limit cannot hold even one minimum block. Any
            // holding is treated as the normal full state and stays silent. This only reports
            // the existing capacity filter and never resizes the batch.
            if opening
                && !ratio_mode
                && context.long_actual.quantity.is_zero()
                && context.short_actual.quantity.is_zero()
                && let Some(capacity) = crate::spread_opening_capacity(&spread_open_input)
                && a_range.minimum > capacity
            {
                return Ok(HedgingTickObservation::OpeningBlockAboveCapacity {
                    minimum_quantity: a_range.minimum,
                    minimum_notional: a_range.minimum * position_reference,
                    capacity_notional: capacity * position_reference,
                    position_limit: limit,
                });
            }
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "batch-quantity-unavailable",
            });
        };
        let direction = |role| {
            if opening && !reducing_transfer_leg(role) {
                Decimal::ONE
            } else {
                -Decimal::ONE
            }
        };
        let long_target = context.long_actual.quantity + direction("long") * qa;
        let short_target = context.short_actual.quantity + direction("short") * qb;
        let (first, second) =
            plan_order_legs(&context, long_target, short_target, qa, qb, !opening)?;
        if forced_close {
            context.record.execution.mode = arb_domain::TradingMode::Boost;
        }
        self.submit_planned_batch(
            &context,
            PlannedPairBatch {
                first,
                second,
                long_target,
                short_target,
                closing_rate,
                size: TargetExecutionSize {
                    quantity: qa,
                    selected_notional: if ratio_mode {
                        (qa * bbo.long_price).max(qb * bbo.short_price)
                    } else {
                        qa * bbo.long_price + qb * bbo.short_price
                    },
                    common_step: context.long_metadata.quantity_step.unwrap_or_default(),
                    opening_balance_limit: balance_limit,
                },
            },
        )
        .await
    }

    async fn mode_signal_ready(&self, record: &HedgingRecord, now_ns: i64) -> bool {
        let hedging = &record.state.hedging;
        let sf_ff_or_ss = !arb_domain::is_ratio_strategy(&hedging.strategy)
            && (PairMarketKind::from_market_type(hedging.short.market_type)
                == PairMarketKind::Contract
                || PairMarketKind::from_market_type(hedging.long.market_type)
                    == PairMarketKind::Spot);
        hedging.status != HedgingStatus::Running
            || self
                .runtime_state
                .card
                .lock()
                .await
                .trading_mode
                .signal_ready(record.execution.mode, sf_ff_or_ss, now_ns)
    }

    #[allow(clippy::too_many_lines)] // Keep the prepare/place and post-return logging boundary visible together.
    async fn execute_resolved_target(
        &self,
        context: TargetExecutionContext,
    ) -> Result<HedgingTickObservation> {
        let (long_target, short_target) = context.record.state.hedging.target_quantities();
        let long_actual_quantity = context.long_actual.quantity;
        let short_actual_quantity = context.short_actual.quantity;
        let opening = long_target > long_actual_quantity || short_target > short_actual_quantity;
        let size = match self
            .resolve_target_execution_size(&context, opening)
            .await?
        {
            Ok(size) => size,
            Err(observation) => return Ok(observation),
        };
        if size.quantity <= Decimal::ZERO {
            // An existing balanced holding can leave less than one opening batch. Treat that as
            // idle; the next Tick still evaluates exit before resolving this opening-only cap.
            if opening
                && size.selected_notional.is_zero()
                && long_actual_quantity > Decimal::ZERO
                && short_actual_quantity > Decimal::ZERO
            {
                return Ok(HedgingTickObservation::ExecutionResult {
                    first: "noop",
                    second: "noop",
                });
            }
            return Ok(HedgingTickObservation::OrderQuantityZero {
                selected_notional: size.selected_notional,
                common_step: size.common_step,
                minimum_opening_notional: if opening {
                    minimum_target_opening_notional(&context)
                } else {
                    None
                },
            });
        }
        let close_only = context.record.state.hedging.status != HedgingStatus::Running;
        let (first, second) = plan_target_legs(
            &context,
            long_target,
            short_target,
            size.quantity,
            close_only,
        )?;
        if opening
            && long_actual_quantity > Decimal::ZERO
            && short_actual_quantity > Decimal::ZERO
            && matches!(first, LegPlanDecision::Noop)
            && matches!(second, LegPlanDecision::Noop)
        {
            return Ok(HedgingTickObservation::ExecutionResult {
                first: "noop",
                second: "noop",
            });
        }
        self.submit_planned_batch(
            &context,
            PlannedPairBatch {
                first,
                second,
                long_target,
                short_target,
                size,
                closing_rate: None,
            },
        )
        .await
    }

    /// Card state retains only the pending AB peer. No logs or storage participate until both
    /// execution futures return.
    #[allow(clippy::too_many_lines)]
    async fn submit_planned_batch(
        &self,
        context: &TargetExecutionContext,
        batch: PlannedPairBatch,
    ) -> Result<HedgingTickObservation> {
        let PlannedPairBatch {
            mut first,
            mut second,
            long_target,
            short_target,
            size,
            closing_rate,
        } = batch;
        let id = &context.record.state.hedging.id;
        let long_actual_quantity = context.long_actual.quantity;
        let short_actual_quantity = context.short_actual.quantity;
        let operation = classify_operation(
            long_actual_quantity,
            short_actual_quantity,
            long_target,
            short_target,
        );
        let opening = long_target > long_actual_quantity || short_target > short_actual_quantity;
        let finishing_ab = self.runtime_state.card.lock().await.ab_pending.is_some();
        let mut next_ab = None;
        if !finishing_ab && let Some(first_leg) = context.record.execution.ab_first {
            let (selected, peer, peer_leg) = match first_leg {
                arb_domain::EpisodeLeg::Long => {
                    (&mut first, &mut second, arb_domain::EpisodeLeg::Short)
                }
                arb_domain::EpisodeLeg::Short => {
                    (&mut second, &mut first, arb_domain::EpisodeLeg::Long)
                }
            };
            // Tail branches with one executable leg remain single calls.
            if matches!(selected, LegPlanDecision::Ready(_))
                && let LegPlanDecision::Ready(plan) = peer
            {
                next_ab = Some(crate::CardAbPending {
                    leg: peer_leg,
                    opening,
                    quantity: plan.order.quantity,
                });
                *peer = LegPlanDecision::Noop;
            }
        }
        if !finishing_ab
            && (matches!(first, LegPlanDecision::Ready(_))
                || matches!(second, LegPlanDecision::Ready(_)))
            && !self
                .mode_signal_ready(&context.record, context.now_ns)
                .await
        {
            return Ok(HedgingTickObservation::BatchIdle {
                reason: "mode-signal-wait",
            });
        }
        if matches!(first, LegPlanDecision::Ready(_)) || matches!(second, LegPlanDecision::Ready(_))
        {
            self.runtime_state
                .record
                .write()
                .await
                .state
                .hedging
                .quantity = long_target;
            *self.runtime_state.spread_cycle_phase.lock().await = Some(if opening {
                SpreadThresholdCyclePhase::Accumulating
            } else {
                SpreadThresholdCyclePhase::Closing
            });
        }
        let called = [
            matches!(first, LegPlanDecision::Ready(_)),
            matches!(second, LegPlanDecision::Ready(_)),
        ];
        let report = PositionConvergenceExecutor::new(&self.accounts)
            .execute_pair(
                ExecutionLeg {
                    decision: first.with_ownership(
                        &context.record,
                        arb_domain::EpisodeLeg::Long,
                        &context.long_metadata.base_asset,
                    ),
                    leverage: context.record.execution.long_leverage,
                    preparation: context.long_ports.preparation.as_ref(),
                    execution: context.long_ports.execution.as_ref(),
                },
                ExecutionLeg {
                    decision: second.with_ownership(
                        &context.record,
                        arb_domain::EpisodeLeg::Short,
                        &context.short_metadata.base_asset,
                    ),
                    leverage: context.record.execution.short_leverage,
                    preparation: context.short_ports.preparation.as_ref(),
                    execution: context.short_ports.execution.as_ref(),
                },
            )
            .await;
        let hedging = &context.record.state.hedging;
        record_execution_errors(
            &self.runtime_hedgings,
            &hedging.id,
            &[
                (&hedging.long, &report.first),
                (&hedging.short, &report.second),
            ],
        )
        .await;
        // FR records both limiter calls even when its value-ratio plan selects one leg.
        let ratio = arb_domain::is_ratio_strategy(&hedging.strategy);
        for (leg, invoked) in [(&hedging.long, called[0]), (&hedging.short, called[1])] {
            if invoked || (ratio && called.into_iter().any(|called| called)) {
                self.runtime_hedgings
                    .record_trades(&[leg], unix_timestamp_ns()?)
                    .await;
            }
        }
        let sent = matches!(
            report.first,
            LegExecutionResult::Submitted(_) | LegExecutionResult::SubmitFailed(_)
        ) || matches!(
            report.second,
            LegExecutionResult::Submitted(_) | LegExecutionResult::SubmitFailed(_)
        );
        if sent {
            {
                let mut card = self.runtime_state.card.lock().await;
                card.last_trade_ns = Some(context.now_ns);
                // The back leg completes a front leg that reached the venue. A front leg the
                // venue refused filled nothing; remembering its peer would later open it alone.
                card.ab_pending = next_ab.filter(|pending| {
                    let front = if pending.leg == arb_domain::EpisodeLeg::Short {
                        &report.first
                    } else {
                        &report.second
                    };
                    match front {
                        LegExecutionResult::Submitted(_) => true,
                        LegExecutionResult::SubmitFailed(error) => !error.request_not_accepted(),
                        _ => false,
                    }
                });
                if card.risk_reduction {
                    card.disable_open = true;
                }
            }
            if let Some(rate) = closing_rate
                && (matches!(report.first, LegExecutionResult::Submitted(_))
                    || matches!(report.second, LegExecutionResult::Submitted(_))
                    || self
                        .accounts
                        .has_pending_position_intents(
                            &context.long_actual.key.account,
                            context.long_actual.key.market_type,
                            &context.long_actual.key.instrument,
                        )
                        .await
                    || self
                        .accounts
                        .has_pending_position_intents(
                            &context.short_actual.key.account,
                            context.short_actual.key.market_type,
                            &context.short_actual.key.instrument,
                        )
                        .await)
            {
                self.runtime_hedgings
                    .commit_closing_ratio(&context.record.state.hedging, rate)
                    .await;
            }
        }
        // 双腿 prepare/place 都已返回后才组装日志，并用一次 try_send 提交整批；此处不等待
        // 持久化层，也不会在两个订单并发提交期间格式化或发送逐条日志。
        self.trade_logs.emit_normal_result(
            id,
            operation,
            &context.record.state.hedging.long,
            &context.record.state.hedging.short,
            long_actual_quantity,
            short_actual_quantity,
            long_target,
            short_target,
            size.selected_notional,
            size.opening_balance_limit,
            &report,
        );
        self.publish_execution_alert(&context.record.state.hedging.long, &report.first)
            .await;
        self.publish_execution_alert(&context.record.state.hedging.short, &report.second)
            .await;
        let first = leg_tick_result_name(&report.first, long_target != long_actual_quantity);
        let second = leg_tick_result_name(&report.second, short_target != short_actual_quantity);
        if let Some((role, reason)) = [("long", &report.first), ("short", &report.second)]
            .into_iter()
            .find_map(|(role, result)| match result {
                LegExecutionResult::Blocked(
                    reason @ (PlanBlockReason::OpeningQuantityBelowMinimum { .. }
                    | PlanBlockReason::OpeningNotionalBelowMinimum { .. }),
                ) => Some((role, *reason)),
                _ => None,
            })
        {
            return Ok(HedgingTickObservation::OpeningMinimumBlocked { role, reason });
        }
        if leg_result_is_recorded(&report.first) || leg_result_is_recorded(&report.second) {
            Ok(HedgingTickObservation::ExecutionRecorded { first, second })
        } else if opening
            && (first == "plan-noop" || second == "plan-noop")
            && let Some(minimum_pair_notional) = minimum_target_opening_notional(context)
            && size.selected_notional < minimum_pair_notional
        {
            // Explain an existing plan filter after execution has returned; this is not a new
            // gate and must never loosen minNotional, change budget, or trigger a retry.
            Ok(HedgingTickObservation::OpeningAmountBelowMinimum {
                selected_notional: size.selected_notional,
                minimum_pair_notional,
            })
        } else {
            Ok(HedgingTickObservation::ExecutionResult { first, second })
        }
    }

    async fn resolve_target_execution_size(
        &self,
        context: &TargetExecutionContext,
        opening: bool,
    ) -> Result<Result<TargetExecutionSize, HedgingTickObservation>> {
        let Some(_) = context.record.execution.notional else {
            return Ok(Err(HedgingTickObservation::NotionalSettingsMissing {
                stage: "execution",
            }));
        };
        let long_step = context.long_metadata.quantity_step.unwrap_or(Decimal::ZERO);
        let short_step = context
            .short_metadata
            .quantity_step
            .unwrap_or(Decimal::ZERO);
        let Some(common_step) =
            cycle_quantity_step(&context.record.state.hedging, long_step, short_step)
        else {
            return Ok(Err(HedgingTickObservation::CommonLotStepUnavailable {
                stage: "execution",
                long_step,
                short_step,
            }));
        };
        let Some(short_in_long_units) = context
            .short_actual
            .quantity
            .checked_div(context.record.state.hedging.scale)
        else {
            return Ok(Err(HedgingTickObservation::InvalidBalance {
                long_actual: context.long_actual.quantity,
                short_actual: context.short_actual.quantity,
                scale: context.record.state.hedging.scale,
            }));
        };
        let Some(minimum_quantity) = minimum_target_order_quantity(context, opening) else {
            return Ok(Err(HedgingTickObservation::OrderSizeUnavailable));
        };
        let Some(minimum_notional) = minimum_target_opening_notional(context) else {
            return Ok(Err(HedgingTickObservation::OrderSizeUnavailable));
        };
        let opening_balance_limit = self
            .resolve_opening_balance_limit(context, minimum_notional, opening)
            .await?;
        let opening_balance_limit = match opening_balance_limit {
            Ok(limit) => limit,
            Err(observation) => return Ok(Err(observation)),
        };
        let Some((amount_settings, amount_bbo)) =
            cycle_amount_input(&context.record, target_action_bbo(&context.quotes, opening))
        else {
            return Ok(Err(HedgingTickObservation::OrderSizeUnavailable));
        };
        let Some(size) = amount_order_size(
            amount_settings,
            amount_bbo,
            common_step,
            minimum_quantity,
            opening_balance_limit,
            opening,
            context.long_actual.quantity.min(short_in_long_units),
        ) else {
            return Ok(Err(HedgingTickObservation::OrderSizeUnavailable));
        };
        Ok(Ok(TargetExecutionSize {
            quantity: size.quantity,
            selected_notional: if arb_domain::is_ratio_strategy(
                &context.record.state.hedging.strategy,
            ) {
                size.selected_notional / Decimal::TWO
            } else {
                size.selected_notional
            },
            common_step,
            opening_balance_limit: opening_balance_limit.map(|limit| {
                if arb_domain::is_ratio_strategy(&context.record.state.hedging.strategy) {
                    limit / Decimal::TWO
                } else {
                    limit
                }
            }),
        }))
    }

    async fn resolve_opening_balance_limit(
        &self,
        context: &TargetExecutionContext,
        minimum_notional: Decimal,
        opening: bool,
    ) -> Result<Result<Option<Decimal>, HedgingTickObservation>> {
        if !opening {
            return Ok(Ok(None));
        }
        let ratio_mode = arb_domain::is_ratio_strategy(&context.record.state.hedging.strategy);
        let short_price = context
            .quotes
            .second
            .bid_price
            .checked_mul(context.record.state.hedging.scale)
            .ok_or_else(|| anyhow!("scaled price overflow"))?;
        let maximum_price = context.quotes.first.ask_price.max(short_price);
        let mut available_limit: Option<Decimal> = None;
        for (role, leg, metadata, ports) in [
            (
                "long",
                &context.record.state.hedging.long,
                &context.long_metadata,
                &context.long_ports,
            ),
            (
                "short",
                &context.record.state.hedging.short,
                &context.short_metadata,
                &context.short_ports,
            ),
        ] {
            // Portfolio/unified derivative wallets have collateral, not an independent cash
            // budget equal to order notional. The verified route declares this arbitern exception;
            // missing or zero cash on any other route still blocks the entire pair.
            if ports.opening_balance_policy == OpeningBalancePolicy::ExchangeMargin {
                continue;
            }
            let weight = if ratio_mode {
                let price = if role == "long" {
                    context.quotes.first.ask_price
                } else {
                    short_price
                };
                price
                    .checked_div(maximum_price)
                    .ok_or_else(|| anyhow!("invalid value weight"))?
            } else {
                Decimal::ONE / Decimal::TWO
            };
            let minimum_per_leg = minimum_notional
                .checked_mul(weight)
                .ok_or_else(|| anyhow!("minimum leg amount overflow"))?;
            let price = if role == "long" {
                context.quotes.first.ask_price
            } else {
                short_price
            };
            let Some(available) =
                leg_available_opening_balance(&self.accounts, leg, metadata, ports, role, price)
                    .await
            else {
                return Ok(Err(HedgingTickObservation::OpeningBalanceUnavailable {
                    role,
                }));
            };
            if available < minimum_per_leg {
                return Ok(Err(HedgingTickObservation::OpeningBalanceInsufficient {
                    role,
                    available,
                    minimum_per_leg,
                }));
            }
            let normalized_available = available
                .checked_div(weight)
                .ok_or_else(|| anyhow!("opening balance overflow"))?;
            available_limit = Some(available_limit.map_or(normalized_available, |limit| {
                limit.min(normalized_available)
            }));
        }
        let Some(available) = available_limit else {
            return Ok(Ok(None));
        };
        let pair_limit = if ratio_mode {
            available
                .checked_mul(Decimal::TWO)
                .ok_or_else(|| anyhow!("pair opening balance limit overflow"))?
        } else {
            available
        };
        Ok(Ok(Some(pair_limit)))
    }

    async fn publish_execution_alert(&self, leg: &HedgingLeg, result: &LegExecutionResult) {
        let (stage, reason) = match result {
            LegExecutionResult::Blocked(PlanBlockReason::StaleQuote) => {
                (ExchangeAlertStage::Book, "盘口不新鲜".to_owned())
            }
            LegExecutionResult::Blocked(PlanBlockReason::StaleAccount) => (
                ExchangeAlertStage::Prepare,
                "账户状态不新鲜，禁止扩大仓位".to_owned(),
            ),
            LegExecutionResult::PreparationFailed(error) => {
                (ExchangeAlertStage::Prepare, error.to_string())
            }
            LegExecutionResult::SubmitFailed(error) => {
                (ExchangeAlertStage::Place, error.to_string())
            }
            LegExecutionResult::Noop
            | LegExecutionResult::Blocked(_)
            | LegExecutionResult::Submitted(_) => return,
        };
        self.exchange_events
            .publish_alert(leg.clone(), stage, reason)
            .await;
    }
}

async fn leg_available_opening_balance(
    accounts: &AccountMirror,
    leg: &HedgingLeg,
    metadata: &InstrumentMetadata,
    ports: &AccountExecutionPorts,
    role: &str,
    price: Decimal,
) -> Option<Decimal> {
    let inventory_sale = role == "short"
        && PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot;
    let asset = if inventory_sale {
        metadata.base_asset.as_str()
    } else {
        metadata
            .settle_asset
            .as_deref()
            .filter(|asset| !asset.is_empty())
            .unwrap_or(metadata.quote_asset.as_str())
    };
    if asset.is_empty() {
        return None;
    }
    // Only the product adapter translates namespaced cash identity; never borrow another
    // wallet's balance as a fallback for a missing asset.
    let asset = ports
        .preparation
        .cash_balance_asset(&leg.instrument, asset)?;
    accounts
        .available_balance(&hedging_account_scope(leg), leg.market_type, asset.as_ref())
        .await
        .and_then(|available| {
            if inventory_sale {
                available.checked_mul(price)
            } else {
                Some(available)
            }
        })
}

const fn leg_execution_result_name(result: &LegExecutionResult) -> &'static str {
    match result {
        LegExecutionResult::Noop => "noop",
        // 具体拦截码进入去重分类、卡片提示与持久日志，不能再折叠成笼统的 blocked。
        LegExecutionResult::Blocked(reason) => reason.code(),
        LegExecutionResult::PreparationFailed(_) => "preparation-failed",
        LegExecutionResult::Submitted(_) => "submitted",
        LegExecutionResult::SubmitFailed(_) => "submit-failed",
    }
}

fn leg_tick_result_name(result: &LegExecutionResult, target_unreached: bool) -> &'static str {
    if target_unreached && matches!(result, LegExecutionResult::Noop) {
        // A lot/minNotional/close-only no-op is not the same as already being at target.
        // This classification is post-execution observation only, never an order decision.
        "plan-noop"
    } else {
        leg_execution_result_name(result)
    }
}

const fn leg_result_is_recorded(result: &LegExecutionResult) -> bool {
    matches!(
        result,
        LegExecutionResult::PreparationFailed(_)
            | LegExecutionResult::Submitted(_)
            | LegExecutionResult::SubmitFailed(_)
    )
}

fn cycle_quantity_step(
    hedging: &arb_domain::Hedging,
    long: Decimal,
    short: Decimal,
) -> Option<Decimal> {
    if arb_domain::is_ratio_strategy(&hedging.strategy) {
        // Price-derived quantity ratios use each leg's own lot. Remaining imbalance must still
        // pass the shared executable-dust test; a common-lot tolerance is never used.
        (long > Decimal::ZERO && short > Decimal::ZERO).then_some(long)
    } else {
        common_lot_step(long, short, hedging.scale)
    }
}

fn cycle_amount_input(
    record: &HedgingRecord,
    mut bbo: PairNotionalBbo,
) -> Option<(
    arb_domain::HedgingNotionalExecutionSettings,
    PairNotionalBbo,
)> {
    let settings = record.execution.notional?;
    let hedging = &record.state.hedging;
    if arb_domain::is_ratio_strategy(&hedging.strategy) {
        futures_ratio_amount_input(settings, bbo, hedging.scale)
    } else {
        bbo.short_price = bbo.short_price.checked_mul(hedging.scale)?;
        bbo.short_size = bbo.short_size.checked_div(hedging.scale)?;
        Some((settings, bbo))
    }
}

fn target_action_bbo(quotes: &FreshPairBboSnapshot, opening: bool) -> PairNotionalBbo {
    if opening {
        PairNotionalBbo {
            long_price: quotes.first.ask_price,
            long_size: quotes.first.ask_size,
            short_price: quotes.second.bid_price,
            short_size: quotes.second.bid_size,
        }
    } else {
        PairNotionalBbo {
            long_price: quotes.first.bid_price,
            long_size: quotes.first.bid_size,
            short_price: quotes.second.ask_price,
            short_size: quotes.second.ask_size,
        }
    }
}

fn pretrade_balance_has_cash_long(long: &HedgingLeg) -> bool {
    PairMarketKind::from_market_type(long.market_type) == PairMarketKind::Spot
}

fn pretrade_balance_uses_venue(
    long: &HedgingLeg,
    short: &HedgingLeg,
    trading_leg: &HedgingLeg,
) -> bool {
    let venue = if PairMarketKind::from_market_type(short.market_type) == PairMarketKind::Spot {
        trading_leg.venue
    } else {
        long.venue
    };
    venue_execution_policy(venue).single_leg_pretrade_balance
}

fn card_minimum_notional(context: &TargetExecutionContext) -> Decimal {
    context
        .record
        .execution
        .min_order_notional
        .max(context.long_metadata.min_notional.unwrap_or_default())
        .max(context.short_metadata.min_notional.unwrap_or_default())
        .max(
            venue_execution_policy(context.long_metadata.venue)
                .min_opening_notional_floor
                .max(
                    venue_execution_policy(context.short_metadata.venue).min_opening_notional_floor,
                ),
        )
}

fn minimum_target_opening_notional(context: &TargetExecutionContext) -> Option<Decimal> {
    let quantity = minimum_target_order_quantity(context, true)?;
    let hedging = &context.record.state.hedging;
    let price = context
        .quotes
        .first
        .ask_price
        .max(context.quotes.second.bid_price.checked_mul(hedging.scale)?);
    quantity
        .checked_mul(price)?
        .checked_mul(if arb_domain::is_ratio_strategy(&hedging.strategy) {
            Decimal::ONE
        } else {
            Decimal::TWO
        })
}

fn target_order_market(
    metadata: &InstrumentMetadata,
    price: Decimal,
    opening: bool,
) -> StrategistMarketInput {
    let exempt = !opening
        && arb_domain::arbitern_market_capabilities_for_instrument(metadata)
            .is_some_and(|capability| capability.reduce_exempt_min_notional);
    StrategistMarketInput {
        max_quantity: metadata.max_market_quantity,
        last_price: price,
        lot_size: metadata.quantity_step.unwrap_or(Decimal::ZERO),
        min_quantity: metadata.min_quantity.unwrap_or(Decimal::ZERO),
        min_notional: if exempt {
            Decimal::ZERO
        } else {
            metadata.min_notional.unwrap_or(Decimal::ZERO)
        },
    }
}

fn minimum_target_order_quantity(
    context: &TargetExecutionContext,
    opening: bool,
) -> Option<Decimal> {
    let bbo = target_action_bbo(&context.quotes, opening);
    let long = target_order_market(&context.long_metadata, bbo.long_price, opening);
    let short = target_order_market(&context.short_metadata, bbo.short_price, opening);
    let scale = context.record.state.hedging.scale;
    let hedging = &context.record.state.hedging;
    if arb_domain::is_ratio_strategy(&hedging.strategy) {
        crate::minimum_futures_ratio_order_quantity(long, short, scale)
    } else {
        let step = common_lot_step(long.lot_size, short.lot_size, scale)?;
        crate::strategist_steps(long, short, scale, Decimal::ZERO, step)
            .map(|steps| steps.executable)
    }
}

fn plan_target_legs(
    context: &TargetExecutionContext,
    long_target: Decimal,
    short_target: Decimal,
    max_order_quantity: Decimal,
    close_only: bool,
) -> Result<(LegPlanDecision, LegPlanDecision)> {
    let scale = context.record.state.hedging.scale;
    let (long_limit, short_limit) =
        if arb_domain::is_ratio_strategy(&context.record.state.hedging.strategy)
            && long_target >= context.long_actual.quantity
            && short_target >= context.short_actual.quantity
        {
            let available = max_order_quantity
                .min(long_target - context.long_actual.quantity)
                .min(
                    (short_target - context.short_actual.quantity)
                        .checked_div(scale)
                        .ok_or_else(|| anyhow!("invalid ratio scale"))?,
                );
            crate::futures_ratio_order_quantities(
                available,
                scale,
                context.long_metadata.quantity_step.unwrap_or_default(),
                context.short_metadata.quantity_step.unwrap_or_default(),
            )
            .ok_or_else(|| anyhow!("invalid ratio lots"))?
        } else {
            (
                max_order_quantity,
                max_order_quantity
                    .checked_mul(scale)
                    .ok_or_else(|| anyhow!("short order quantity overflow"))?,
            )
        };
    plan_order_legs(
        context,
        long_target,
        short_target,
        long_limit,
        short_limit,
        close_only,
    )
}

fn plan_order_legs(
    context: &TargetExecutionContext,
    long_target: Decimal,
    short_target: Decimal,
    long_limit: Decimal,
    short_limit: Decimal,
    close_only: bool,
) -> Result<(LegPlanDecision, LegPlanDecision)> {
    let physical_role = |role| match context.record.execution.card_options.transfer {
        Some(arb_domain::CardTransferMode::ShortAToB) => HedgingLegRole::Short,
        Some(arb_domain::CardTransferMode::LongBToA) => HedgingLegRole::Long,
        None => role,
    };
    let first = gate_stale_account_opening(
        plan_leg(LegPlanningInput {
            role: physical_role(HedgingLegRole::Long),
            actual: context.long_actual.clone(),
            target_quantity: long_target,
            max_order_quantity: Some(long_limit),
            slippage_ticks: 0,
            quote: ExecutionQuote {
                best_bid: context.quotes.first.bid_price,
                best_ask: context.quotes.first.ask_price,
                observed_at_ns: context.quotes.first.received_at_ns,
                valid_until_ns: context.quotes.first.valid_until_ns,
            },
            metadata: &context.long_metadata,
            client_order_id: execution_client_order_id()?,
            close_only,
            now_ns: context.now_ns,
        }),
        &context.long_ports,
        context.now_ns,
    );
    let second = gate_stale_account_opening(
        plan_leg(LegPlanningInput {
            role: physical_role(HedgingLegRole::Short),
            actual: context.short_actual.clone(),
            target_quantity: short_target,
            max_order_quantity: Some(short_limit),
            slippage_ticks: 0,
            quote: ExecutionQuote {
                best_bid: context.quotes.second.bid_price,
                best_ask: context.quotes.second.ask_price,
                observed_at_ns: context.quotes.second.received_at_ns,
                valid_until_ns: context.quotes.second.valid_until_ns,
            },
            metadata: &context.short_metadata,
            client_order_id: execution_client_order_id()?,
            close_only,
            now_ns: context.now_ns,
        }),
        &context.short_ports,
        context.now_ns,
    );
    let market = |decision: LegPlanDecision, quote: crate::FreshBboSnapshot, role| {
        let price = if let LegPlanDecision::Ready(plan) = &decision {
            if plan.order.side == arb_domain::OrderSide::Buy {
                quote.ask_price
            } else {
                quote.bid_price
            }
        } else {
            quote.ask_price
        };
        apply_card_reverse_close(
            decision.into_card_market(price, role),
            context.hl_close_allow_reverse_position,
            context
                .record
                .execution
                .card_options
                .disable_hl_reverse_close,
        )
    };
    Ok((
        market(first, context.quotes.first, HedgingLegRole::Long),
        market(second, context.quotes.second, HedgingLegRole::Short),
    ))
}

fn apply_card_reverse_close(
    mut decision: LegPlanDecision,
    hl_close_allow_reverse_position: bool,
    disable_hl_reverse_close: bool,
) -> LegPlanDecision {
    if let LegPlanDecision::Ready(plan) = &mut decision
        && !plan.opening
        && venue_execution_policy(plan.order.venue).close_may_reverse_contract_position
        && PairMarketKind::from_market_type(plan.order.market_type) == PairMarketKind::Contract
        && hl_close_allow_reverse_position
        && !disable_hl_reverse_close
    {
        plan.order.reduce_only = false;
    }
    decision
}

fn gate_stale_account_opening(
    decision: LegPlanDecision,
    ports: &AccountExecutionPorts,
    now_ns: i64,
) -> LegPlanDecision {
    match decision {
        LegPlanDecision::Ready(plan)
            if plan.opening && !ports.allows_opening(now_ns, &plan.order.instrument) =>
        {
            LegPlanDecision::Blocked(PlanBlockReason::StaleAccount)
        }
        decision => decision,
    }
}

// execution-contract: hot-path-end

/// Threshold Monitor 是独立于 Strategist/Executor 的 5 秒全局循环。
/// 一次迭代只创建一个受控 Future，不随行情 Tick 派生后台任务。
struct ThresholdMonitor {
    state: Arc<dyn ControlStatePort>,
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    ticks: Arc<TickStore>,
    markets: Arc<MarketStore>,
    accounts: Arc<AccountMirror>,
    notifications: Arc<NotificationService>,
    fx: Arc<StableFxStore>,
}

impl ThresholdMonitor {
    async fn run(&self, shutdown: CancellationToken) {
        let mut backoff = WorkerBackoff::default();
        let mut last_price_notification: Option<std::time::Instant> = None;
        loop {
            let delay = match self.evaluate().await {
                Ok(()) => {
                    backoff.reset();
                    THRESHOLD_MONITOR_INTERVAL
                }
                Err(error) => {
                    let delay = backoff.failure_delay();
                    tracing::warn!(target: "arb_engine::hedging_runtime", %error, retry_ms = delay.as_millis(), "threshold monitor iteration failed; backing off");
                    delay
                }
            };
            let wait = tokio::time::sleep(delay);
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = &mut wait => break,
                    () = self.runtime_hedgings.notification_ready.notified() => {
                        // Batch later warnings through a 954ms timeout when the last
                        // actual send is at most 888ms old. Trading never waits for this timer.
                        if last_price_notification.is_some_and(|last| last.elapsed() <= std::time::Duration::from_millis(888))
                            && !wait_or_cancel(&shutdown, std::time::Duration::from_millis(954)).await { return; }
                        let messages = self.runtime_hedgings.take_notifications().await;
                        if !messages.is_empty() {
                            last_price_notification = Some(std::time::Instant::now());
                            let result = tokio::select! {
                                () = shutdown.cancelled() => return,
                                result = self.notifications.send(messages) => result,
                            };
                            if let Err(error) = result { tracing::warn!(target: "arb_engine::hedging_runtime", %error, "card price notification failed"); }
                        }
                    }
                }
            }
        }
    }

    async fn evaluate(&self) -> Result<()> {
        let thresholds = self
            .state
            .list_thresholds()
            .await
            .map_err(|error| anyhow!(error.to_string()))?;
        if thresholds
            .iter()
            .all(|threshold| threshold.notify.is_none())
        {
            return Ok(());
        }
        let hedgings = self.runtime_hedgings.snapshot().await;
        if hedgings.is_empty() {
            return Ok(());
        }
        let now_ns = unix_timestamp_ns()?;
        let formula_time_ms = Decimal::from(now_ns / 1_000_000);
        for record in hedgings {
            let hedging = &record.state.hedging;
            let (long_snapshot, short_snapshot) = self
                .ticks
                .pair_market_snapshots(
                    hedging_pair_id(&hedging.long),
                    hedging_pair_id(&hedging.short),
                )
                .await;
            let long_position = self
                .accounts
                .strategy_position(&hedging.id, &hedging.long, PositionSide::Long)
                .await;
            let short_position = self
                .accounts
                .strategy_position(&hedging.id, &hedging.short, PositionSide::Short)
                .await;
            let long_risk = leg_account_risk(&self.accounts, &hedging.long).await;
            let short_risk = leg_account_risk(&self.accounts, &hedging.short).await;
            let messages = threshold_notification_messages(
                &thresholds,
                FormulaRuntimeInput {
                    now_ns,
                    now_ms: formula_time_ms,
                    scale: hedging.scale,
                    price_fx: hedging_quote_fx(
                        &self.markets,
                        &self.fx,
                        &hedging.long,
                        &hedging.short,
                        now_ns,
                    )
                    .await
                    .rate,
                    params: &hedging.params,
                    long: formula_leg_input(
                        long_snapshot.as_ref(),
                        long_position.as_ref(),
                        long_risk,
                    ),
                    short: formula_leg_input(
                        short_snapshot.as_ref(),
                        short_position.as_ref(),
                        short_risk,
                    ),
                },
                &notification_leg_label(&hedging.long),
                &notification_leg_label(&hedging.short),
            );
            for message in messages {
                if let Err(error) = self.notifications.send(message).await {
                    tracing::warn!(target: "arb_engine::hedging_runtime", hedging = %hedging.id, %error, "threshold notification failed");
                }
            }
        }
        Ok(())
    }
}

/// 把可选行情和账户仓位投影成公式运行时的一条腿；缺失值继续保持 `None` 语义。
fn formula_leg_input<'a>(
    market: Option<&'a MarketSnapshot>,
    position: Option<&'a AccountPosition>,
    account_liquidation_probability: Option<Decimal>,
) -> FormulaLegInput<'a> {
    FormulaLegInput {
        market,
        position_quantity: position.map(|position| position.quantity),
        liquidation_price: position.and_then(|position| position.liquidation_price),
        account_liquidation_probability,
    }
}

async fn leg_account_risk(accounts: &AccountMirror, leg: &HedgingLeg) -> Option<Decimal> {
    accounts
        .account_liquidation_probability(&hedging_account_scope(leg), leg.market_type)
        .await
}

/// A cycle is flat only when neither leg can produce a legal close-to-zero order under that
/// product's own quantity, min-notional and reduce capability rules. Opening minima must not end a
/// close phase early because several venues exempt reductions from minNotional.
fn pair_close_is_noop(input: &PairCloseCheck<'_>) -> Result<bool> {
    let long = plan_leg(LegPlanningInput {
        role: HedgingLegRole::Long,
        actual: input.long_actual.clone(),
        target_quantity: Decimal::ZERO,
        max_order_quantity: None,
        slippage_ticks: input.record.execution.long_slippage_ticks,
        quote: ExecutionQuote {
            best_bid: input.quotes.first.bid_price,
            best_ask: input.quotes.first.ask_price,
            observed_at_ns: input.quotes.first.received_at_ns,
            valid_until_ns: input.quotes.first.valid_until_ns,
        },
        metadata: input.long_metadata,
        client_order_id: execution_client_order_id()?,
        close_only: true,
        now_ns: input.now_ns,
    });
    let short = plan_leg(LegPlanningInput {
        role: HedgingLegRole::Short,
        actual: input.short_actual.clone(),
        target_quantity: Decimal::ZERO,
        max_order_quantity: None,
        slippage_ticks: input.record.execution.short_slippage_ticks,
        quote: ExecutionQuote {
            best_bid: input.quotes.second.bid_price,
            best_ask: input.quotes.second.ask_price,
            observed_at_ns: input.quotes.second.received_at_ns,
            valid_until_ns: input.quotes.second.valid_until_ns,
        },
        metadata: input.short_metadata,
        client_order_id: execution_client_order_id()?,
        close_only: true,
        now_ns: input.now_ns,
    });
    Ok(matches!(long, crate::LegPlanDecision::Noop)
        && matches!(short, crate::LegPlanDecision::Noop))
}

fn spread_threshold_parameters(
    hedging: &arb_domain::Hedging,
) -> Option<(Decimal, Decimal, Decimal)> {
    let max_quantity = hedging.params.first().copied().flatten()?;
    let entry_spread_bps = hedging.params.get(1).copied().flatten()?;
    let exit_spread_bps = hedging.params.get(2).copied().flatten()?;
    Some((max_quantity, entry_spread_bps, exit_spread_bps))
}

/// 从账户镜像读取指定方向仓位，并兼容交易所的单向持仓模式。
#[cfg(test)]
async fn leg_position(
    accounts: &AccountMirror,
    leg: &HedgingLeg,
    preferred_side: PositionSide,
    base_asset: Option<&str>,
) -> Option<AccountPosition> {
    if preferred_side == PositionSide::Short
        && arb_domain::PairMarketKind::from_market_type(leg.market_type)
            == arb_domain::PairMarketKind::Spot
    {
        return accounts.spot_sold_position(leg).await;
    }
    let scope = hedging_account_scope(leg);
    if accounts.account_revision(&scope).await == 0 {
        // revision=0 表示账户从未完成权威同步，此时不能把“未知”伪装成零仓位。
        return None;
    }
    if leg.market_type == MarketType::Spot
        && let Some(base_asset) = base_asset
        && let Some(balance) = accounts.balances(&scope).await.into_iter().find(|balance| {
            balance.key.market_type == leg.market_type
                && balance.key.asset.eq_ignore_ascii_case(base_asset)
        })
    {
        return Some(AccountPosition {
            risk_metrics: Vec::new(),
            net_side: None,
            key: arb_domain::PositionKey {
                account: scope,
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                side: PositionSide::OneWay,
            },
            quantity: balance.available,
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: balance.source_version,
            observed_at_ns: balance.observed_at_ns,
            source: format!("{}:available-balance", balance.source),
        });
    }
    let positions = accounts.positions(&scope).await;
    positions
        .iter()
        .find(|position| {
            position.key.market_type == leg.market_type
                && position.key.instrument == leg.instrument
                && position.key.side == preferred_side
        })
        .or_else(|| {
            positions.iter().find(|position| {
                position.key.market_type == leg.market_type
                    && position.key.instrument == leg.instrument
                    && position.key.side == PositionSide::OneWay
            })
        })
        .cloned()
        .or_else(|| {
            // 已同步账户中没有对应持仓行表示权威零仓位，构造零值供公式统一消费。
            Some(AccountPosition {
                risk_metrics: Vec::new(),
                net_side: None,
                key: arb_domain::PositionKey {
                    account: scope,
                    market_type: leg.market_type,
                    instrument: leg.instrument.clone(),
                    side: preferred_side,
                },
                quantity: Decimal::ZERO,
                entry_price: None,
                liquidation_price: None,
                leverage: None,
                source_version: None,
                observed_at_ns: 0,
                source: "account-mirror-zero".into(),
            })
        })
        .filter(|position| position.matches_direction(preferred_side))
}

fn notification_leg_label(leg: &HedgingLeg) -> String {
    format!(
        "{} · {} · {} · {}",
        leg.venue.label(),
        leg.market_type.label(leg.venue),
        leg.instrument,
        leg.account_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    mod opening_funds;
    mod workflow;
    use crate::MarketIngestor;
    use arb_domain::{
        AccountScope, HedgingExecutionSettings, HedgingNotionalExecutionSettings, HedgingRecord,
        InstrumentKind, InstrumentMetadata, MarketFrame, MarketType, OrderAcknowledgement,
        OrderSide, PositionKey, ReferenceData, RiskLimitSource, StoredHedging, SubmitOrder, Venue,
    };
    use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderPreparationPort};
    use async_trait::async_trait;

    #[test]
    fn transient_idle_gates_do_not_defeat_observation_dedup() {
        let mut last = None;
        let disabled = HedgingTickObservationKind::BatchIdle("card-disabled");
        let throttle = HedgingTickObservationKind::BatchIdle("fr-calculation-throttle");
        let stale = HedgingTickObservationKind::BatchIdle("card-book-freshness");
        assert!(should_log_observation(&mut last, disabled));
        for _ in 0..3 {
            assert!(!should_log_observation(&mut last, throttle));
            assert!(!should_log_observation(&mut last, stale));
            assert!(!should_log_observation(&mut last, disabled));
        }
        assert!(should_log_observation(
            &mut last,
            HedgingTickObservationKind::BatchIdle("no-current-signal")
        ));
        assert!(should_log_observation(&mut last, disabled));
    }

    #[test]
    fn pair_lock_contention_does_not_defeat_observation_dedup() {
        let mut last = None;
        let idle = HedgingTickObservationKind::BatchIdle("no-current-signal");
        assert!(should_log_observation(&mut last, idle));
        for _ in 0..3 {
            assert!(!should_log_observation(
                &mut last,
                HedgingTickObservationKind::PairLockBusy
            ));
            assert!(!should_log_observation(&mut last, idle));
        }
    }

    fn test_trade_logs() -> Arc<TradeTraceLog> {
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        drop(receiver);
        Arc::new(TradeTraceLog::new(crate::OperatorLogEmitter::new(
            sender,
            Arc::default(),
        )))
    }
    use std::{
        collections::HashSet,
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, Instant},
    };
    use tokio::sync::{RwLock, mpsc};

    static NEXT_DATABASE: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn tick_observation_rate_limit_key_ignores_changing_measurements() {
        let first = HedgingTickObservation::OpeningBalanceInsufficient {
            role: "long",
            available: Decimal::ONE,
            minimum_per_leg: Decimal::TEN,
        };
        let second = HedgingTickObservation::OpeningBalanceInsufficient {
            role: "long",
            available: Decimal::TWO,
            minimum_per_leg: Decimal::TEN,
        };
        assert_eq!(first.kind(), second.kind());
        assert_ne!(first.kind(), HedgingTickObservation::PendingIntent.kind());
    }

    fn test_state() -> Arc<adapter_sqlite::SqlitePersistenceAdapter> {
        let path = std::env::temp_dir().join(format!(
            "arbitern-hedging-runtime-{}-{}.sqlite3",
            std::process::id(),
            NEXT_DATABASE.fetch_add(1, Ordering::Relaxed)
        ));
        Arc::new(adapter_sqlite::SqlitePersistenceAdapter::open(path).unwrap())
    }

    async fn test_runtime_state(
        state: &adapter_sqlite::SqlitePersistenceAdapter,
        id: &str,
    ) -> SharedRuntimeHedging {
        paper_runtime_state(state.load_hedging(id).await.unwrap().unwrap())
    }

    fn paper_runtime_state(record: HedgingRecord) -> SharedRuntimeHedging {
        validate_runtime_strategy(&record).unwrap();
        Arc::new(RuntimeHedgingState {
            record: Arc::new(RwLock::new(record)),
            spread_cycle_phase: Mutex::new(None),
            ratio_ranges: Mutex::new((None, None)),
            card: Arc::default(),
            observation: Mutex::new(None),
        })
    }

    fn leg(
        venue: Venue,
        market_type: MarketType,
        instrument: &str,
        account_id: &str,
    ) -> HedgingLeg {
        HedgingLeg {
            venue,
            market_type,
            instrument: instrument.into(),
            account_id: account_id.into(),
        }
    }

    fn metadata(leg: &HedgingLeg) -> ReferenceData {
        ReferenceData::Instrument(Box::new(InstrumentMetadata {
            pair: hedging_pair(leg),
            venue: leg.venue,
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
            instrument_kind: InstrumentKind::Perpetual,
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: Some(Decimal::new(1, 1)),
            quantity_step: Some(Decimal::new(1, 3)),
            min_quantity: Some(Decimal::new(1, 3)),
            max_market_quantity: None,
            min_notional: Some(Decimal::from(5_u32)),
            status: "TRADING".into(),
            trading_status: arb_domain::InstrumentTradingStatus::Trading,
            maintenance_margin_tiers: None,
            risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
            time: 1,
            timeliness: 0,
            source: "test".into(),
        }))
    }

    fn frame(leg: &HedgingLeg, price: i64, time_ns: i64) -> MarketFrame {
        MarketFrame::new(
            hedging_pair_id(leg),
            None,
            time_ns,
            0,
            [(TickType::LastPrice, Decimal::from(price))],
        )
        .unwrap()
    }

    fn bbo_frame(leg: &HedgingLeg, price: i64, time_ns: i64) -> MarketFrame {
        MarketFrame::new(
            hedging_pair_id(leg),
            None,
            time_ns,
            0,
            [
                (TickType::BidPrice, Decimal::new(price * 10 - 1, 1)),
                (TickType::BidSize, Decimal::from(100_u32)),
                (TickType::AskPrice, Decimal::new(price * 10 + 1, 1)),
                (TickType::AskSize, Decimal::from(100_u32)),
            ],
        )
        .unwrap()
    }

    fn position(leg: &HedgingLeg, side: PositionSide) -> AccountPosition {
        AccountPosition {
            risk_metrics: Vec::new(),
            net_side: None,
            key: PositionKey {
                account: AccountScope {
                    venue: leg.venue,
                    account_id: leg.account_id.clone(),
                },
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                side,
            },
            quantity: Decimal::ZERO,
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: Some(1),
            observed_at_ns: 1,
            source: "test".into(),
        }
    }

    fn intent_order(seed: &AccountPosition, quantity: Decimal) -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: seed.key.account.venue,
            market_type: seed.key.market_type,
            instrument: seed.key.instrument.clone(),
            side: OrderSide::Buy,
            position_side: seed.key.side,
            quantity,
            limit_price: Decimal::from(100),
            time_in_force: arb_domain::TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("pending-fixture").unwrap(),
        }
    }

    #[test]
    fn single_leg_pretrade_balance_uses_the_selected_venue_after_the_cash_gate() {
        let mut long = leg(Venue::Gate, MarketType::Spot, "BTCUSDT", "long");
        let mut short = leg(Venue::Okx, MarketType::Spot, "BTC-USDT", "short");
        assert!(pretrade_balance_has_cash_long(&long));
        assert!(pretrade_balance_uses_venue(&long, &short, &long));
        assert!(!pretrade_balance_uses_venue(&long, &short, &short));
        short.venue = Venue::Bitget;
        assert!(pretrade_balance_uses_venue(&long, &short, &short));
        long.venue = Venue::GateCrossEx;
        long.market_type = MarketType::CrossExSpot;
        assert!(pretrade_balance_has_cash_long(&long));
        assert!(!pretrade_balance_uses_venue(&long, &short, &long));
        assert!(pretrade_balance_uses_venue(&long, &short, &short));
        short.market_type = MarketType::Futures;
        assert!(!pretrade_balance_uses_venue(&long, &short, &short));
        long.venue = Venue::Gate;
        short.venue = Venue::Bybit;
        assert!(pretrade_balance_uses_venue(&long, &short, &short));
        for market in [MarketType::Futures, MarketType::Stock] {
            long.market_type = market;
            assert!(!pretrade_balance_has_cash_long(&long));
        }
    }

    #[test]
    fn card_reverse_close_requires_all_switches_and_a_ready_contract_reduction() {
        for venue in [Venue::Hyperliquid, Venue::Bybit] {
            for market in [MarketType::Futures, MarketType::Spot] {
                let leg = leg(venue, market, "BTC", "fixture");
                let seed = position(&leg, PositionSide::Long);
                for mask in 0..16 {
                    let ready = mask & 1 != 0;
                    let opening = mask & 2 != 0;
                    let global_allow = mask & 4 != 0;
                    let card_disable = mask & 8 != 0;
                    let mut order = intent_order(&seed, Decimal::ONE);
                    order.reduce_only = true;
                    let decision = if ready {
                        LegPlanDecision::Ready(Box::new(crate::PlannedLeg {
                            ownership: None,
                            strategy_id: None,
                            order,
                            position_seed: seed.clone(),
                            account_seed: None,
                            signed_delta: Decimal::ONE,
                            opening,
                            quantity_step: None,
                            min_quantity: None,
                            min_notional: None,
                            instrument_kind: arb_domain::InstrumentKind::Perpetual,
                            margin_asset: "USDT".into(),
                        }))
                    } else {
                        LegPlanDecision::Blocked(PlanBlockReason::UnsupportedMarket)
                    };
                    match apply_card_reverse_close(decision, global_allow, card_disable) {
                        LegPlanDecision::Ready(plan) => {
                            assert!(ready);
                            assert_eq!(
                                plan.order.reduce_only,
                                !(!opening
                                    && venue == Venue::Hyperliquid
                                    && market == MarketType::Futures
                                    && global_allow
                                    && !card_disable)
                            );
                        }
                        LegPlanDecision::Blocked(PlanBlockReason::UnsupportedMarket) => {
                            assert!(!ready);
                        }
                        other => panic!("unexpected decision: {other:?}"),
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn spot_short_tracks_confirmed_sales_and_buybacks_instead_of_wallet_inventory() {
        for market in [MarketType::Spot, MarketType::CrossExSpot] {
            let venue = if market == MarketType::Spot {
                Venue::Binance
            } else {
                Venue::GateCrossEx
            };
            let leg = leg(venue, market, "BTCUSDT", "sold-spot");
            let accounts = AccountMirror::new(mpsc::channel(8).0);
            let mut wallet = arb_domain::AccountBalance {
                key: arb_domain::BalanceKey {
                    account: hedging_account_scope(&leg),
                    market_type: market,
                    asset: "BTC".into(),
                },
                total: Decimal::from(4),
                available: Decimal::from(4),
                source_version: Some(1),
                observed_at_ns: 1,
                source: "wallet-fixture".into(),
            };
            accounts.apply_balance_frame(wallet.clone()).await;
            let mut authority = position(&leg, PositionSide::OneWay);
            authority.quantity = wallet.total;
            accounts.apply_position_frame(authority.clone()).await;
            for (delta, side, available, expected) in [
                (
                    Decimal::ONE,
                    OrderSide::Sell,
                    Decimal::from(3),
                    Decimal::ONE,
                ),
                (
                    -Decimal::ONE,
                    OrderSide::Buy,
                    Decimal::from(4),
                    Decimal::ZERO,
                ),
            ] {
                let seed = leg_position(&accounts, &leg, PositionSide::Short, Some("BTC"))
                    .await
                    .unwrap();
                assert_eq!(
                    seed.quantity,
                    if delta > Decimal::ZERO {
                        Decimal::ZERO
                    } else {
                        Decimal::ONE
                    }
                );
                let mut order = intent_order(&seed, delta.abs());
                order.side = side;
                let token = accounts
                    .begin_order_intent(seed, delta, order.clone(), None)
                    .await
                    .unwrap();
                let ack = OrderAcknowledgement {
                    venue: leg.venue,
                    market_type: market,
                    instrument: leg.instrument.clone(),
                    client_order_id: order.client_order_id,
                    venue_order_id: "sold-spot-order".into(),
                    immediately_filled: delta.abs(),
                };
                assert_eq!(
                    accounts.spot_sold_position(&leg).await.unwrap().quantity,
                    if delta > Decimal::ZERO {
                        Decimal::ZERO
                    } else {
                        Decimal::ONE
                    },
                    "an unknown order cannot change confirmed sales"
                );
                accounts.acknowledge_order(&token, &ack).await;
                accounts.acknowledge_order(&token, &ack).await;
                wallet.total = available;
                wallet.available = available;
                wallet.source_version = wallet.source_version.map(|version| version + 1);
                accounts.apply_balance_frame(wallet.clone()).await;
                authority.quantity = available;
                authority.source_version = wallet.source_version;
                accounts.apply_position_frame(authority.clone()).await;
                assert!(
                    !accounts
                        .has_pending_position_intents(&wallet.key.account, market, "BTCUSDT")
                        .await
                );
                assert_eq!(
                    leg_position(&accounts, &leg, PositionSide::Short, Some("BTC"))
                        .await
                        .unwrap()
                        .quantity,
                    expected
                );
            }
        }
    }

    #[tokio::test]
    async fn spot_execution_seed_and_wallet_authority_share_one_intent_key() {
        let leg = leg(Venue::Binance, MarketType::Spot, "BTCUSDT", "spot-fixture");
        let accounts = AccountMirror::new(mpsc::channel(8).0);
        let wallet = arb_domain::AccountBalance {
            key: arb_domain::BalanceKey {
                account: AccountScope {
                    venue: leg.venue,
                    account_id: leg.account_id.clone(),
                },
                market_type: MarketType::Spot,
                asset: "BTC".into(),
            },
            total: Decimal::ONE,
            available: Decimal::new(7, 1),
            source_version: Some(1),
            observed_at_ns: 1,
            source: "wallet-fixture".into(),
        };
        accounts.apply_balance_frame(wallet).await;
        let seed = leg_position(&accounts, &leg, PositionSide::Long, Some("BTC"))
            .await
            .unwrap();
        assert_eq!(seed.key.side, PositionSide::OneWay);
        assert_eq!(
            seed.quantity,
            Decimal::new(7, 1),
            "execution still reads available, not total"
        );
        let token = accounts
            .begin_order_intent(
                seed.clone(),
                Decimal::new(1, 1),
                intent_order(&seed, Decimal::new(1, 1)),
                None,
            )
            .await
            .unwrap();
        accounts
            .settle_position_intent(&token, Decimal::new(1, 1), None)
            .await;
        assert!(
            accounts
                .has_pending_position_intents(&seed.key.account, MarketType::Spot, "BTCUSDT")
                .await
        );
        let mut authority = position(&leg, PositionSide::OneWay);
        authority.quantity = Decimal::new(8, 1);
        authority.source_version = Some(2);
        accounts.apply_position_frame(authority).await;
        assert!(
            !accounts
                .has_pending_position_intents(&seed.key.account, MarketType::Spot, "BTCUSDT")
                .await
        );
    }

    #[tokio::test]
    async fn net_short_cannot_be_read_as_a_balanced_long_leg() {
        let leg = leg(
            Venue::Binance,
            MarketType::UsdmFutures,
            "BTCUSDT",
            "net-fixture",
        );
        let accounts = AccountMirror::new(mpsc::channel(8).0);
        accounts
            .apply_position_frame(
                position(&leg, PositionSide::OneWay).with_net_quantity(Decimal::from(-2)),
            )
            .await;
        assert!(
            leg_position(&accounts, &leg, PositionSide::Long, None)
                .await
                .is_none()
        );
        assert_eq!(
            leg_position(&accounts, &leg, PositionSide::Short, None)
                .await
                .unwrap()
                .quantity,
            Decimal::from(2)
        );
    }

    #[derive(Debug)]
    struct PaperSubmission {
        label: &'static str,
        observed_at: Instant,
        order: SubmitOrder,
    }

    struct PaperExecutionPort {
        label: &'static str,
        submissions: mpsc::UnboundedSender<PaperSubmission>,
    }

    #[async_trait]
    impl OrderPreparationPort for PaperExecutionPort {
        async fn prepare_order(
            &self,
            _preparation: &arb_domain::PrepareOrder,
        ) -> Result<(), OrderExecutionError> {
            Ok(())
        }
    }

    #[async_trait]
    impl OrderExecutionPort for PaperExecutionPort {
        async fn submit_order(
            &self,
            order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            let _ = self.submissions.send(PaperSubmission {
                label: self.label,
                observed_at: Instant::now(),
                order: order.clone(),
            });
            Ok(OrderAcknowledgement {
                venue: order.venue,
                market_type: order.market_type,
                instrument: order.instrument,
                venue_order_id: format!("paper-{}", self.label),
                client_order_id: order.client_order_id,
                immediately_filled: Decimal::ZERO,
            })
        }
    }

    async fn register_paper_pair(
        registry: &AccountExecutionRegistry,
        long: &HedgingLeg,
        short: &HedgingLeg,
    ) {
        for leg in [long, short] {
            let port = Arc::new(PaperExecutionPort {
                label: "fixture",
                submissions: mpsc::unbounded_channel().0,
            });
            registry
                .register(
                    AccountScope {
                        venue: leg.venue,
                        account_id: leg.account_id.clone(),
                    },
                    leg.market_type,
                    AccountExecutionPorts {
                        order_latency: Arc::default(),
                        preparation: port.clone(),
                        execution: port,
                        recovery: None,
                        supervisor: None,
                        history: None,
                        health: None,
                        managed_instruments: None,
                        opening_balance_policy: OpeningBalancePolicy::CashAvailable,
                    },
                )
                .await;
        }
    }

    mod latency_benchmark;

    struct PaperMarket {
        ticks: Arc<TickStore>,
        changes: Arc<MarketChangeHub>,
        sender: mpsc::Sender<MarketFrame>,
        queue_full: AtomicU64,
    }

    impl PaperMarket {
        async fn send(&self, frame: MarketFrame) {
            match self.sender.try_send(frame) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(frame)) => {
                    self.queue_full.fetch_add(1, Ordering::Relaxed);
                    self.sender.send(frame).await.unwrap();
                }
                Err(mpsc::error::TrySendError::Closed(_)) => panic!("paper consumer closed"),
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn run_tick_to_trade_paper_sample(
        state: Option<&adapter_sqlite::SqlitePersistenceAdapter>,
        sample: usize,
        instruments: (&str, &str),
        market: Option<&PaperMarket>,
    ) -> (Duration, Duration) {
        let long = leg(Venue::Okx, MarketType::Swap, instruments.0, "paper-okx");
        let short = leg(
            Venue::Binance,
            MarketType::UsdmFutures,
            instruments.1,
            "paper-binance",
        );
        let hedging_id = format!("paper-tick-to-trade-{sample}");
        let record = HedgingRecord {
            state: StoredHedging {
                hedging: arb_domain::Hedging {
                    id: hedging_id.clone(),
                    long: long.clone(),
                    short: short.clone(),
                    scale: Decimal::ONE,
                    quantity: Decimal::ZERO,
                    status: HedgingStatus::Running,
                    strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                    params: vec![
                        Some(Decimal::from(100_u32)),
                        Some(Decimal::from(-1000)),
                        Some(Decimal::from(-2000)),
                    ],
                    position_ladder: None,
                    created_at_ns: i64::try_from(sample + 1).unwrap(),
                },
                display_name: hedging_id.clone(),
                keyword: hedging_id.clone(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings {
                mode: arb_domain::TradingMode::Boost,
                notional: Some(arb_domain::HedgingNotionalExecutionSettings {
                    max_position_notional: Decimal::from(100),
                }),
                ..HedgingExecutionSettings::default()
            },
        };
        let runtime_state = if let Some(state) = state {
            state.insert_hedging(record).await.unwrap();
            test_runtime_state(state, &hedging_id).await
        } else {
            paper_runtime_state(record)
        };

        let (ticks, changes) = if let Some(market) = market {
            (market.ticks.clone(), market.changes.clone())
        } else {
            let pair_ids = HashSet::from([hedging_pair_id(&long), hedging_pair_id(&short)]);
            let ticks = Arc::new(TickStore::new());
            ticks.reset(pair_ids.clone()).await;
            let changes = Arc::new(MarketChangeHub::new());
            changes.reset(pair_ids).await;
            (ticks, changes)
        };
        let markets = Arc::new(MarketStore::new());
        markets
            .reset(HashSet::from([hedging_pair(&long), hedging_pair(&short)]))
            .await;
        markets.apply(metadata(&long)).await;
        markets.apply(metadata(&short)).await;

        let (fact_sender, _fact_receiver) = mpsc::channel(8);
        let accounts = Arc::new(AccountMirror::new(fact_sender));
        accounts
            .apply_position_frame(position(&long, PositionSide::Long))
            .await;
        accounts
            .apply_position_frame(position(&short, PositionSide::Short))
            .await;

        let (submission_sender, mut submission_receiver) = mpsc::unbounded_channel();
        let long_port = Arc::new(PaperExecutionPort {
            label: "long",
            submissions: submission_sender.clone(),
        });
        let short_port = Arc::new(PaperExecutionPort {
            label: "short",
            submissions: submission_sender,
        });
        let execution = Arc::new(AccountExecutionRegistry::default());
        let measured = |port: Arc<dyn OrderExecutionPort>| {
            let latest = Arc::default();
            (
                crate::account_execution_registry::MeasuredOrderExecution::wrap(
                    port,
                    Arc::clone(&latest),
                ),
                latest,
            )
        };
        let (long_execution, long_latency) = measured(long_port.clone());
        let (short_execution, short_latency) = measured(short_port.clone());
        execution
            .register(
                AccountScope {
                    venue: long.venue,
                    account_id: long.account_id.clone(),
                },
                long.market_type,
                AccountExecutionPorts {
                    order_latency: long_latency,
                    preparation: long_port,
                    execution: long_execution,
                    recovery: None,
                    supervisor: None,
                    history: None,
                    health: None,
                    managed_instruments: None,
                    opening_balance_policy: OpeningBalancePolicy::ExchangeMargin,
                },
            )
            .await;
        execution
            .register(
                AccountScope {
                    venue: short.venue,
                    account_id: short.account_id.clone(),
                },
                short.market_type,
                AccountExecutionPorts {
                    order_latency: short_latency,
                    preparation: short_port,
                    execution: short_execution,
                    recovery: None,
                    supervisor: None,
                    history: None,
                    health: None,
                    managed_instruments: None,
                    opening_balance_policy: OpeningBalancePolicy::ExchangeMargin,
                },
            )
            .await;

        let locks = Arc::new(PairLockRegistry::new());
        let shutdown = CancellationToken::new();
        let worker = HedgingStrategyWorker {
            runtime_hedgings: Arc::new(RuntimeHedgingStore::new()),
            id: hedging_id.clone(),
            runtime_state,
            ticks: Arc::clone(&ticks),
            markets,
            accounts,
            changes: Arc::clone(&changes),
            execution,
            exchange_events: Arc::new(ExchangeEventHub::new()),
            locks,
            trade_logs: test_trade_logs(),
            fx: Arc::default(),
        };
        let ingestor = MarketIngestor::new(ticks, changes);
        let now_ns = unix_timestamp_ns().unwrap();
        let prime = [
            frame(&long, 100, now_ns),
            bbo_frame(&long, 100, now_ns),
            frame(&short, 100, now_ns),
        ];
        if let Some(market) = market {
            let short_pair = hedging_pair_id(&short);
            let mut primed = market.changes.subscribe(short_pair).await.unwrap();
            let before = primed.borrow_and_update().frame_version();
            for frame in prime {
                market.send(frame).await;
            }
            // Invalidate last round's short BBO before startup evaluation by updating one field.
            let incomplete = MarketFrame::new(
                short_pair,
                None,
                now_ns,
                0,
                [(TickType::BidPrice, Decimal::from(100))],
            )
            .unwrap();
            market.send(incomplete).await;
            tokio::time::timeout(
                Duration::from_secs(2),
                primed.wait_for(|update| update.frame_version() == before + 2),
            )
            .await
            .unwrap()
            .unwrap();
        } else {
            for frame in prime {
                ingestor.handle(frame).await.unwrap();
            }
        }
        let (ready, watch_ready) = tokio::sync::oneshot::channel();
        let worker_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            worker
                .run_session(&worker_shutdown, &mut WorkerBackoff::default(), Some(ready))
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), watch_ready)
            .await
            .unwrap()
            .unwrap();

        let started_at = Instant::now();
        let trigger = bbo_frame(&short, 100, now_ns);
        if let Some(market) = market {
            market.send(trigger).await;
        } else {
            ingestor.handle(trigger).await.unwrap();
        }
        let first = tokio::time::timeout(Duration::from_secs(2), submission_receiver.recv())
            .await
            .unwrap()
            .unwrap();
        let second = tokio::time::timeout(Duration::from_secs(2), submission_receiver.recv())
            .await
            .unwrap()
            .unwrap();

        let labels = HashSet::from([first.label, second.label]);
        assert_eq!(labels, HashSet::from(["long", "short"]));
        for submission in [&first, &second] {
            match submission.label {
                "long" => {
                    assert_eq!(submission.order.instrument, instruments.0);
                    assert_eq!(submission.order.side, OrderSide::Buy);
                }
                "short" => {
                    assert_eq!(submission.order.instrument, instruments.1);
                    assert_eq!(submission.order.side, OrderSide::Sell);
                }
                _ => unreachable!(),
            }
        }
        let first_trade = first
            .observed_at
            .min(second.observed_at)
            .duration_since(started_at);
        let both_trades = first
            .observed_at
            .max(second.observed_at)
            .duration_since(started_at);

        shutdown.cancel();
        task.await.unwrap().unwrap();
        if let Some(state) = state {
            state.delete_hedging(&hedging_id).await.unwrap();
        }
        (first_trade, both_trades)
    }

    fn latency_summary(samples: &mut [u128]) -> (u128, u128, u128, u128, u128, u128) {
        samples.sort_unstable();
        let last = samples.len() - 1;
        let mean = samples.iter().sum::<u128>() / samples.len() as u128;
        (
            samples[0],
            samples[last / 2],
            samples[last * 95 / 100],
            samples[last * 99 / 100],
            samples[last],
            mean,
        )
    }

    fn micros(nanoseconds: u128) -> String {
        format!("{}.{:03}us", nanoseconds / 1_000, nanoseconds % 1_000)
    }

    /// Reproducible full in-memory paper trade through Watch, ordinary signal, lock, planning and place.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "manual release tick-to-trade paper benchmark"]
    async fn benchmark_tick_to_trade_paper_pair() {
        const WARMUP_SAMPLES: usize = 10;
        const MEASURED_SAMPLES: usize = 100;

        let state = test_state();
        for sample in 0..WARMUP_SAMPLES {
            let _ = run_tick_to_trade_paper_sample(
                Some(&state),
                sample,
                ("BTC-USDT-SWAP", "BTCUSDT"),
                None,
            )
            .await;
        }
        let mut first_leg = Vec::with_capacity(MEASURED_SAMPLES);
        let mut both_legs = Vec::with_capacity(MEASURED_SAMPLES);
        for sample in WARMUP_SAMPLES..WARMUP_SAMPLES + MEASURED_SAMPLES {
            let (first, both) = run_tick_to_trade_paper_sample(
                Some(&state),
                sample,
                ("BTC-USDT-SWAP", "BTCUSDT"),
                None,
            )
            .await;
            first_leg.push(first.as_nanos());
            both_legs.push(both.as_nanos());
        }

        let first = latency_summary(&mut first_leg);
        let both = latency_summary(&mut both_legs);
        println!(
            "paper pair: OKX BTC-USDT-SWAP long + Binance BTCUSDT short; samples={MEASURED_SAMPLES}"
        );
        println!(
            "tick -> first simulated place: min={} p50={} p95={} p99={} max={} mean={}",
            micros(first.0),
            micros(first.1),
            micros(first.2),
            micros(first.3),
            micros(first.4),
            micros(first.5)
        );
        println!(
            "tick -> both simulated places: min={} p50={} p95={} p99={} max={} mean={}",
            micros(both.0),
            micros(both.1),
            micros(both.2),
            micros(both.3),
            micros(both.4),
            micros(both.5)
        );
    }

    async fn spread_cycle_fixture(
        entry_bps: Decimal,
    ) -> (
        HedgingStrategyWorker,
        Arc<RuntimeHedgingState>,
        Arc<adapter_sqlite::SqlitePersistenceAdapter>,
        HedgingLeg,
        HedgingLeg,
    ) {
        let long = leg(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "okx-main");
        let short = leg(
            Venue::Binance,
            MarketType::UsdmFutures,
            "BTCUSDT",
            "binance-main",
        );
        let state = test_state();
        state
            .insert_hedging(HedgingRecord {
                state: StoredHedging {
                    hedging: arb_domain::Hedging {
                        id: "spread-cycle".into(),
                        long: long.clone(),
                        short: short.clone(),
                        scale: Decimal::ONE,
                        quantity: Decimal::ZERO,
                        status: HedgingStatus::Running,
                        strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                        params: vec![
                            Some(Decimal::new(5, 2)),
                            Some(entry_bps),
                            Some(Decimal::ZERO),
                        ],
                        position_ladder: None,
                        created_at_ns: 1,
                    },
                    display_name: "Spread cycle".into(),
                    keyword: "spread-cycle".into(),
                    written_notional: None,
                },
                execution: HedgingExecutionSettings {
                    mode: arb_domain::TradingMode::Boost,
                    notional: Some(HedgingNotionalExecutionSettings {
                        max_position_notional: Decimal::from(100),
                    }),
                    ..HedgingExecutionSettings::default()
                },
            })
            .await
            .unwrap();
        let runtime_state = test_runtime_state(state.as_ref(), "spread-cycle").await;
        let pair_ids = HashSet::from([hedging_pair_id(&long), hedging_pair_id(&short)]);
        let ticks = Arc::new(TickStore::new());
        ticks.reset(pair_ids.clone()).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(pair_ids).await;
        let markets = Arc::new(MarketStore::new());
        markets
            .reset(HashSet::from([hedging_pair(&long), hedging_pair(&short)]))
            .await;
        markets.apply(metadata(&long)).await;
        markets.apply(metadata(&short)).await;
        let (fact_sender, _fact_receiver) = mpsc::channel(4);
        let accounts = Arc::new(AccountMirror::new(fact_sender));
        accounts
            .apply_position_frame(position(&long, PositionSide::Long))
            .await;
        accounts
            .apply_position_frame(position(&short, PositionSide::Short))
            .await;
        let worker = HedgingStrategyWorker {
            runtime_hedgings: Arc::new(RuntimeHedgingStore::new()),
            id: "spread-cycle".into(),
            runtime_state: Arc::clone(&runtime_state),
            ticks: Arc::clone(&ticks),
            markets,
            accounts: Arc::clone(&accounts),
            changes,
            execution: Arc::new(AccountExecutionRegistry::default()),
            exchange_events: Arc::new(ExchangeEventHub::new()),
            locks: Arc::new(PairLockRegistry::new()),
            trade_logs: test_trade_logs(),
            fx: Arc::default(),
        };
        (worker, runtime_state, state, long, short)
    }

    #[tokio::test]
    async fn signal_batch_requires_both_products_and_cash_before_approval() {
        let (worker, runtime_state, state, long, short) =
            spread_cycle_fixture(Decimal::from(30_u32)).await;
        let ticks = Arc::clone(&worker.ticks);
        let now_ns = unix_timestamp_ns().unwrap();
        assert!(ticks.apply(bbo_frame(&long, 100, now_ns)).await.is_some());
        assert!(ticks.apply(bbo_frame(&short, 101, now_ns)).await.is_some());

        // No target is evaluated until both exact products are initialized, even with account facts.
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();
        assert_eq!(
            runtime_state.record.read().await.state.hedging.quantity,
            Decimal::ZERO
        );
        register_paper_pair(&worker.execution, &long, &short).await;
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();
        assert_eq!(
            runtime_state.record.read().await.state.hedging.quantity,
            Decimal::ZERO
        );
        assert!(matches!(
            *runtime_state.observation.lock().await,
            Some(HedgingTickObservation::OpeningBalanceUnavailable { .. })
        ));
        assert_eq!(
            state
                .load_hedging("spread-cycle")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .quantity,
            Decimal::ZERO
        );
    }

    /// 把 fixture 的 B 腿改成 USDC 计价，并写入同一时刻的两腿盘口（A 100、B 101）。
    async fn usdc_short_leg(worker: &HedgingStrategyWorker, long: &HedgingLeg, short: &HedgingLeg) {
        let ReferenceData::Instrument(mut usdc) = metadata(short) else {
            unreachable!()
        };
        usdc.quote_asset = "USDC".into();
        usdc.settle_asset = Some("USDC".into());
        worker.markets.apply(ReferenceData::Instrument(usdc)).await;
        let now_ns = unix_timestamp_ns().unwrap();
        assert!(
            worker
                .ticks
                .apply(bbo_frame(long, 100, now_ns))
                .await
                .is_some()
        );
        assert!(
            worker
                .ticks
                .apply(bbo_frame(short, 101, now_ns))
                .await
                .is_some()
        );
    }

    #[tokio::test]
    async fn cross_stable_card_without_fx_blocks_opening() {
        let (worker, runtime_state, _state, long, short) =
            spread_cycle_fixture(Decimal::from(30_u32)).await;
        register_paper_pair(&worker.execution, &long, &short).await;
        usdc_short_leg(&worker, &long, &short).await;
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();
        assert!(matches!(
            *runtime_state.observation.lock().await,
            Some(HedgingTickObservation::BatchIdle {
                reason: "stable-fx-unavailable"
            })
        ));
    }

    #[tokio::test]
    async fn cross_stable_signal_uses_live_fx_on_the_second_leg() {
        // 原币价差约 +0.8% 高于 0.3% 入场线；USDC 按 0.99 USDT 换算后变为负值，不再开仓。
        let (worker, runtime_state, _state, long, short) =
            spread_cycle_fixture(Decimal::from(30_u32)).await;
        register_paper_pair(&worker.execution, &long, &short).await;
        usdc_short_leg(&worker, &long, &short).await;
        let rate = Decimal::new(99, 2);
        assert!(
            worker
                .fx
                .observe("USDC", &[rate, rate], unix_timestamp_ns().unwrap())
                .is_some()
        );
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();
        assert!(matches!(
            *runtime_state.observation.lock().await,
            Some(HedgingTickObservation::BatchIdle {
                reason: "no-current-signal"
            })
        ));
    }

    #[tokio::test]
    async fn manual_open_bypasses_entry_threshold_once() {
        // Entry is far above the 100/101 spread, so only the manual request may reach opening.
        let (worker, runtime_state, _state, long, short) =
            spread_cycle_fixture(Decimal::from(100_000_u32)).await;
        register_paper_pair(&worker.execution, &long, &short).await;
        let now_ns = unix_timestamp_ns().unwrap();
        assert!(
            worker
                .ticks
                .apply(bbo_frame(&long, 100, now_ns))
                .await
                .is_some()
        );
        assert!(
            worker
                .ticks
                .apply(bbo_frame(&short, 101, now_ns))
                .await
                .is_some()
        );
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();
        assert!(matches!(
            *runtime_state.observation.lock().await,
            Some(HedgingTickObservation::BatchIdle {
                reason: "no-current-signal"
            })
        ));

        runtime_state.card.lock().await.manual_open_requested_ns =
            Some(unix_timestamp_ns().unwrap());
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();
        assert!(matches!(
            *runtime_state.observation.lock().await,
            Some(HedgingTickObservation::OpeningBalanceUnavailable { .. })
        ));
        assert!(
            runtime_state
                .card
                .lock()
                .await
                .manual_open_requested_ns
                .is_none()
        );

        // An expired request is dropped instead of trading at a later price.
        runtime_state.card.lock().await.manual_open_requested_ns =
            Some(unix_timestamp_ns().unwrap() - MANUAL_OPEN_TTL_NS - 1);
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();
        assert!(matches!(
            *runtime_state.observation.lock().await,
            Some(HedgingTickObservation::BatchIdle {
                reason: "no-current-signal"
            })
        ));
    }
}
