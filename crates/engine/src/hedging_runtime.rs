//! 策略卡片的 Tick 执行、独立修复及价格提醒 Worker 编排。
//!
//! 启动时安装共享卡片状态并订阅两腿行情；行情变化、信号站稳到点或 333ms 兜底都会唤醒同一个 Worker。
//! 每次只取一份内存快照和组合锁，交给 `executor` 计算“目标 − 账本”并下单；这里不含下单判断。
//! prepare/place 全部返回后才批次提交日志，释放组合锁后非阻塞发布判定事件；控制重建保留卡片状态。
//! 退出或全账户维护先取消并 join Worker、查询/只减仓扫描器及阈值任务。
//! 价格提醒使用原始比值及回归基准，不消费历史显示倍率。
//! 两腿为不同 USD 稳定币时，信号、止损与提醒把 B 腿价格乘以内存汇率快照；缺汇率只阻止开仓。
//! 交易所协议、账本写入、HTTP 请求和进程生命周期由相邻模块与应用负责。

#[cfg(test)]
use crate::card_state::RuntimeHedgingState;
use crate::card_state::SharedRuntimeHedging;
use crate::execution_client_order_id;
use crate::repair_runtime::RepairCoordinator;
use crate::runtime_support::{WorkerBackoff, unix_timestamp_ns, wait_or_cancel};
use crate::trade_trace::TradeTraceLog;
use crate::{
    AccountExecutionPorts, AccountExecutionRegistry, AccountMirror, ExchangeEventHub, ExecutionLeg,
    ExecutionQuote, FormulaLegInput, FormulaRuntimeInput, FreshPairBboSnapshot,
    FuturesRatioBatchInput, HedgingLegRole, LegExecutionResult, LegPlanDecision, LegPlanningInput,
    MarketChangeHub, MarketSnapshot, MarketStore, OpeningBalancePolicy, PairBboSnapshotError,
    PairExecutionReport, PairLockRegistry, PairNotionalBbo, PlanBlockReason, PositionBatchSignal,
    PositionBatchSignalInput, PositionConvergenceExecutor, QuoteFx, RatioQuantityRange,
    RuntimeHedgingStore, SpreadBatchInput, StableFxStore, StrategistMarketInput, TickStore,
    futures_ratio_close_batch, futures_ratio_open_batch, futures_ratio_quotes,
    hedging_account_scope, hedging_pair, hedging_pair_id, hedging_quote_fx, pair_leg_lock_key,
    plan_leg, position_batch_signal_with_close_tier, spread_order_batch,
    threshold_notification::threshold_judgements,
};
use anyhow::{Context, Result, anyhow};
use arb_domain::{
    AccountPosition, ExchangeAlertStage, FuturesRatioConfig, HedgingLeg, HedgingRecord,
    HedgingStatus, InstrumentMetadata, InstrumentTradingStatus, MarketType, PairCatalogEntry,
    PairMarketKind, PositionSide, is_position_cycle_strategy, venue_execution_policy,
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

pub mod card_commands;
mod diagnostics;
mod executor;
mod persistent_gate;
use crate::{
    core_events::Judgement, execution_helpers::execution_failure, record_execution_errors,
};
use diagnostics::funds_shortage_diagnostic;
pub use diagnostics::{
    HedgingExecutionDiagnostic, degraded_account_diagnostic, halted_instrument_diagnostic,
};

const THRESHOLD_MONITOR_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
/// Every running card is evaluated at least this often, even when no price changes.
const CARD_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(333);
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

/// 为每个 Hedging 管理一条逐 Tick 策略任务，以及共享修复与提醒任务。
pub struct HedgingRuntime {
    state: Arc<dyn ControlStatePort>,
    ticks: Arc<TickStore>,
    markets: Arc<MarketStore>,
    changes: Arc<MarketChangeHub>,
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    accounts: Arc<AccountMirror>,
    execution: Arc<AccountExecutionRegistry>,
    exchange_events: Arc<ExchangeEventHub>,
    locks: Arc<PairLockRegistry>,
    repairs: Arc<RepairCoordinator>,
    trade_logs: Arc<TradeTraceLog>,
    shutdown: CancellationToken,
    lifecycle: Mutex<()>,
    reset_paused: AtomicBool,
    tasks: Mutex<HashMap<String, RunningHedging>>,
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    runtime_settings: Arc<crate::RuntimeSettings>,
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
        exchange_events: Arc<ExchangeEventHub>,
        runtime_hedgings: Arc<RuntimeHedgingStore>,
        runtime_settings: Arc<crate::RuntimeSettings>,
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
            exchange_events,
            locks,
            repairs,
            trade_logs,
            shutdown,
            lifecycle: Mutex::new(()),
            reset_paused: AtomicBool::new(false),
            tasks: Mutex::new(HashMap::new()),
            runtime_hedgings,
            runtime_settings,
            fx,
            threshold_monitor: Mutex::new(None),
        }
    }

    /// 控制面展示与下单信号共用的两腿计价币换算。
    pub async fn quote_fx(&self, long: &HedgingLeg, short: &HedgingLeg, now_ns: i64) -> QuoteFx {
        hedging_quote_fx(&self.markets, &self.fx, long, short, now_ns).await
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
        let runtime_state = self.runtime_hedgings.install_worker(id, record).await;

        // ensure_leg 已先扩容 Store allow-list 和物理管线。Worker 每次监督重启时重新取得
        // Watch，这样通知通道异常关闭不会让该 Hedging 永久停止。
        let cancel = self.shutdown.child_token();
        let worker = HedgingStrategyWorker {
            runtime_hedgings: Arc::clone(&self.runtime_hedgings),
            runtime_settings: Arc::clone(&self.runtime_settings),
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
        self.reset_paused.store(true, Ordering::Release);
        let lifecycle = self.lifecycle.lock().await;
        // 取走任务句柄后释放任务表锁。Worker 全部退出前仍持有生命周期锁。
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
        // Commands take the settings lock before syncing. Release the lifecycle lock
        // before joining the scanner and flushing settings; pause prevents new workers.
        drop(lifecycle);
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
            "risk_reduction": card.risk_reduction,
            "rebalance": card.rebalance,
            "close_ladder": card.close_ladder.as_ref().map(|tier| serde_json::json!({"index": tier.index, "threshold": tier.threshold.map(|t| t.normalize().to_string()), "unexecutable": tier.unexecutable})),
            "pending": pending.iter().map(|order| serde_json::json!({"client_order_id": order.order.client_order_id.as_str(), "age_ms": order.started_at.elapsed().as_millis()})).collect::<Vec<_>>(),
        })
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
            let card = self.runtime_hedgings.card(id).await;
            card.lock().await.completion = crate::LegCompletion::Reduce;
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
            return Some(HedgingExecutionDiagnostic {
                code: "exchange-order-error",
                message: card.funds_shortage.as_ref().map_or_else(
                    || message.clone(),
                    |shortage| format!("{message} {}", funds_shortage_diagnostic(shortage).message),
                ),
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
        if let Some(shortage) = &card.funds_shortage {
            return Some(funds_shortage_diagnostic(shortage));
        }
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
    runtime_settings: Arc<crate::RuntimeSettings>,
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
pub(crate) enum HedgingTickObservation {
    PairLockBusy,
    MissingMetadata {
        role: &'static str,
    },
    MissingAccountState {
        role: &'static str,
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
    PendingIntent,
    MarketDataUnavailable(&'static str, &'static str),
    StrategyParametersMissing,
    NotionalSettingsMissing(&'static str),
    BatchIdle(&'static str),
    ExecutionPortUnavailable(&'static str),
    InstrumentNotReady(&'static str, &'static str),
    OpeningBalanceUnavailable(&'static str),
    OpeningBalanceInsufficient,
    OrderSizeUnavailable,
    OpeningBlockAboveCapacity,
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

/// 卡片与日志使用的停止交易原因；具体交易所状态由巡检通知和卡片腿信息给出。
const INSTRUMENT_HALTED_REASON: &str =
    "合约已停止交易（下架、结算或暂停），不再按信号下单；请清仓或从自选移除该组合。";

/// 每个 Tick 都可能短暂命中、随后自然放行的闸门。它们与真实等待状态逐 Tick 交替，
/// 若参与去重会让每个 Tick 都写一条日志（线上曾达每秒 80 条），淹没成交与告警。
const TRANSIENT_IDLE_REASONS: [&str; 5] = [
    "card-startup-warmup",
    "fr-calculation-throttle",
    "card-book-freshness",
    "card-order-rate-limit",
    "refused-order-cooldown",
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
            | HedgingTickObservationKind::PendingIntent
            | HedgingTickObservationKind::MarketDataUnavailable(_, _) => {
                self.log_pair_gate_observation(observation);
            }
            HedgingTickObservationKind::StrategyParametersMissing
            | HedgingTickObservationKind::NotionalSettingsMissing(_)
            | HedgingTickObservationKind::BatchIdle(_) => {
                self.log_strategy_gate_observation(observation);
            }
            HedgingTickObservationKind::ExecutionPortUnavailable(_)
            | HedgingTickObservationKind::InstrumentNotReady(_, _)
            | HedgingTickObservationKind::OpeningBalanceUnavailable(_)
            | HedgingTickObservationKind::OpeningBalanceInsufficient
            | HedgingTickObservationKind::OrderSizeUnavailable
            | HedgingTickObservationKind::OpeningBlockAboveCapacity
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
                #[cfg(any(test, feature = "paper-bench"))]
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

    /// The 333ms fallback, or sooner when a holding signal reaches its steady time.
    async fn next_evaluation_delay(&self) -> std::time::Duration {
        let delay_ns = executor::card_steady_delay_ns(&*self.runtime_state.record.read().await);
        let due_ns = self.runtime_state.card.lock().await.steady.due_ns(delay_ns);
        let Some((due_ns, now_ns)) = due_ns.zip(unix_timestamp_ns().ok()) else {
            return CARD_POLL_INTERVAL;
        };
        u64::try_from(due_ns.saturating_sub(now_ns))
            .ok()
            .filter(|remaining| *remaining > 0)
            .map_or(CARD_POLL_INTERVAL, std::time::Duration::from_nanos)
            .min(CARD_POLL_INTERVAL)
    }

    async fn run_session(
        &self,
        shutdown: &CancellationToken,
        backoff: &mut WorkerBackoff,
        #[cfg(any(test, feature = "paper-bench"))] ready: Option<tokio::sync::oneshot::Sender<()>>,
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
        #[cfg(any(test, feature = "paper-bench"))]
        if let Some(ready) = ready {
            let _ = ready.send(());
        }
        loop {
            let wait = self.next_evaluation_delay().await;
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                // Fills, a steady signal and a missing leg do not wait for the next price.
                () = tokio::time::sleep(wait) => {
                    last_input_revision = None;
                    Box::pin(self.evaluate_tick(&mut last_input_revision, &mut tick_log)).await?;
                    continue;
                }
                changed = long_updates.changed() => {
                    changed.context("long-leg market notification closed")?;
                }
                changed = short_updates.changed() => {
                    changed.context("short-leg market notification closed")?;
                }
            }
            // 同一个 Worker 串行消费两腿 Tick 和兜底轮询，不会并发执行同一张卡片。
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
        if self.runtime_hedgings.publishes_events() {
            let judgements =
                std::mem::take(&mut self.runtime_state.card.lock().await.tick_judgements);
            self.runtime_hedgings
                .publish_judgements(&self.id, judgements);
        }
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
            let text = match &event {
                CardPriceAlertEvent::PriceChange {
                    open_change_percent,
                    close_change_percent,
                    ..
                } => format!("价格变化 A={open_change_percent:?}% B={close_change_percent:?}%"),
                CardPriceAlertEvent::Greater { label, .. } => format!("价格指标高于 {label}"),
                CardPriceAlertEvent::Less { label, .. } => format!("价格指标低于 {label}"),
            };
            let message = format!("{}: {text}", record.state.display_name);
            self.runtime_hedgings.publish_judgement_with_notification(
                &self.id,
                || crate::core_events::Judgement::PriceAlert(event),
                std::slice::from_ref(&message),
            );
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
            if let Some(metadata) = self
                .markets
                .instrument(&hedging_pair(leg))
                .await
                .filter(|metadata| metadata.trading_status == InstrumentTradingStatus::Halted)
            {
                return Ok(HedgingTickObservation::InstrumentNotReady {
                    role,
                    reason: if metadata.status == "data_anomaly" {
                        "data-anomaly"
                    } else {
                        INSTRUMENT_HALTED_REASON
                    },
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
        // Same inline snapshot future as in `evaluate_tick`: no Box per Tick.
        #[allow(clippy::large_futures)]
        self.execute_target(record).await
    }
}

/// Threshold Monitor 是独立于 Strategist/Executor 的 5 秒全局循环。
/// 一次迭代只创建一个受控 Future，不随行情 Tick 派生后台任务。
struct ThresholdMonitor {
    state: Arc<dyn ControlStatePort>,
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    ticks: Arc<TickStore>,
    markets: Arc<MarketStore>,
    accounts: Arc<AccountMirror>,
    fx: Arc<StableFxStore>,
}

impl ThresholdMonitor {
    async fn run(&self, shutdown: CancellationToken) {
        let mut backoff = WorkerBackoff::default();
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
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = &mut wait => {}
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
            let judgements = threshold_judgements(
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
            );
            let long_label = notification_leg_label(&hedging.long);
            let short_label = notification_leg_label(&hedging.short);
            for judgement in judgements {
                let message = judgement.message(&long_label, &short_label);
                self.runtime_hedgings.publish_judgement_with_notification(
                    &hedging.id,
                    || judgement.event(),
                    &message,
                );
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

#[cfg(any(test, feature = "paper-bench"))]
#[doc(hidden)]
pub mod paper_bench;

#[cfg(test)]
pub(crate) use tests::fakes::TestState as HedgingTestState;

#[cfg(test)]
mod tests {
    use super::{paper_bench::*, *};
    pub(super) mod fakes;
    mod opening_funds;
    mod workflow;
    use crate::MarketIngestor;
    use arb_domain::{
        AccountScope, HedgingExecutionSettings, HedgingNotionalExecutionSettings, HedgingRecord,
        InstrumentKind, InstrumentMetadata, MarketFrame, MarketType, OrderAcknowledgement,
        OrderSide, ReferenceData, RiskLimitSource, StoredHedging, SubmitOrder, Venue,
    };
    use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderPreparationPort};
    use async_trait::async_trait;
    use fakes::TestState;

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

    use std::{collections::HashSet, time::Duration};
    use tokio::sync::mpsc;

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

    fn test_state() -> Arc<TestState> {
        TestState::new()
    }

    async fn test_runtime_state(state: &TestState, id: &str) -> SharedRuntimeHedging {
        paper_runtime_state(state.control.load_hedging(id).await.unwrap().unwrap())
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
                    match executor::apply_card_reverse_close(decision, global_allow, card_disable) {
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
                    .begin_order_intent(seed, delta, order.clone())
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

    async fn persisted_paper_sample(
        state: &TestState,
        sample: usize,
        events: &crate::core_events::EventPublisher,
    ) -> (Duration, Duration) {
        let durations = run_tick_to_trade_paper_sample(
            |record| async move {
                let id = record.state.hedging.id.clone();
                state.control.insert_hedging(record).await.unwrap();
                test_runtime_state(state, &id).await
            },
            sample,
            ("BTC-USDT-SWAP", "BTCUSDT"),
            None,
            Some(events),
        )
        .await;
        state
            .control
            .delete_hedging(&format!("paper-tick-to-trade-{sample}"))
            .await
            .unwrap();
        durations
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
        let shutdown = CancellationToken::new();
        let (dispatcher, events, _stream) =
            crate::core_events::EventDispatcher::start(shutdown.clone()).unwrap();
        for sample in 0..WARMUP_SAMPLES {
            persisted_paper_sample(&state, sample, &events).await;
        }
        let mut first_leg = Vec::with_capacity(MEASURED_SAMPLES);
        let mut both_legs = Vec::with_capacity(MEASURED_SAMPLES);
        for sample in WARMUP_SAMPLES..WARMUP_SAMPLES + MEASURED_SAMPLES {
            let (first, both) = persisted_paper_sample(&state, sample, &events).await;
            first_leg.push(first.as_nanos());
            both_legs.push(both.as_nanos());
        }

        shutdown.cancel();
        dispatcher.join().await;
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
        Arc<TestState>,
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
            .control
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
            runtime_settings: Arc::default(),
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
                .control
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

    async fn next_test_event(
        subscription: &mut crate::core_events::EventSubscription,
    ) -> Arc<crate::core_events::CoreEvent> {
        tokio::time::timeout(Duration::from_secs(2), subscription.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn cross_stable_card_without_fx_blocks_opening() {
        let (worker, runtime_state, _state, long, short) =
            spread_cycle_fixture(Decimal::from(30_u32)).await;
        let shutdown = CancellationToken::new();
        let (dispatcher, events, stream) =
            crate::core_events::EventDispatcher::start(shutdown.clone()).unwrap();
        worker.runtime_hedgings.install_event_publisher(events);
        let mut subscription = stream.subscribe(None).unwrap();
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
        let first = next_test_event(&mut subscription).await;
        assert!(
            matches!(&first.judgement, Judgement::FxBlocked { base, quote, .. } if base == "USDC" && quote == "USDT")
        );
        usdc_short_leg(&worker, &long, &short).await;
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();

        assert!(
            worker
                .fx
                .observe("USDC", &[Decimal::ONE; 2], unix_timestamp_ns().unwrap())
                .is_some()
        );
        usdc_short_leg(&worker, &long, &short).await;
        Box::pin(worker.evaluate_tick(&mut None, &mut TickLogState::default()))
            .await
            .unwrap();
        assert!(
            matches!(&next_test_event(&mut subscription).await.judgement, Judgement::FxCleared { base, quote, .. } if base == "USDC" && quote == "USDT")
        );
        shutdown.cancel();
        dispatcher.join().await;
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
