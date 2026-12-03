//! 独立原单查询、LIQ/ADL 剩余腿补偿与显式只减仓命令调度器。
//!
//! 启动后每 333ms 扫描内存卡片与未决身份，达到查询年龄时查询原单；停用或移除卡片仍保留查询。
//! 普通运行卡片不会因仓位差生成补仓任务，重调回调由 Tick 卡片状态负责；显式 `ReduceOnly` 使用
//! 独立组合锁执行单腿减仓；目标零的人工全平逐腿处理并撤查旧单，不受自动卡片停单门禁。
//! 人工全平在挂单与 REST 核验后收尾，包含真实合约已归零但仍有本卡残留分账的情况。
//! 互不冲突的操作有限并发，每轮 join 后再扫描，取消时 join 所有执行。
//! prepare/place 期间不访问日志/SQLite，执行返回后一次非阻塞提交日志；判定事件在原组合锁释放后发布。
//! 卡片配置、checkpoint 和利润由独立后台循环持久化；慢写入或失败不阻塞原单查询。
//! 本模块不计算正常交易信号，不追逐普通/FR 全局目标，不产生旧版成交比例补齐。

#[cfg(test)]
use crate::CARD_ORDER_CHECK_DELAY;
use crate::trade_trace::TradeTraceLog;
use crate::{
    AccountExecutionPorts, AccountExecutionRegistry, AccountMirror, ExecutionLeg, ExecutionQuote,
    FreshBboSnapshot, HedgingLegRole, LegPlanDecision, LegPlanningInput, MarketStore,
    PairLockRegistry, PairLockToken, PlannedLeg, PositionConvergenceExecutor, RuntimeHedgingStore,
    StrategistMarketInput, TickStore, bbo_order_quantity, hedging_account_scope as leg_account,
    hedging_pair as leg_pair, minimum_order_quantity, pair_leg_lock_key as pair_lock_key, plan_leg,
};
use crate::{execution_client_order_id, unix_timestamp_ns};
use anyhow::Result;
#[cfg(test)]
use arb_domain::AccountPosition;
use arb_domain::{
    HedgingLeg, HedgingRecord, HedgingStatus, InstrumentMetadata, PositionSide, market_pair_id,
};
use futures_util::{StreamExt, stream};
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Mutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;

mod manual_close;

const REPAIR_INTERVAL: Duration = Duration::from_millis(333);
const REPAIR_CONCURRENCY: usize = 16;

#[derive(Clone)]
struct PairRepairJob {
    id: String,
    long_key: crate::PairLegLockKey,
    short_key: crate::PairLegLockKey,
    lock: PairLockToken,
    judgements: Arc<Mutex<DeferredRepairEvents>>,
}

impl PairRepairJob {
    #[must_use]
    fn new(record: &HedgingRecord, lock: PairLockToken) -> Self {
        Self {
            id: record.state.hedging.id.clone(),
            long_key: pair_lock_key(&record.state.hedging.long),
            short_key: pair_lock_key(&record.state.hedging.short),
            lock,
            judgements: Arc::default(),
        }
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn matches(&self, record: &HedgingRecord) -> bool {
        self.long_key == pair_lock_key(&record.state.hedging.long)
            && self.short_key == pair_lock_key(&record.state.hedging.short)
    }
}

/// Repair can hold its lock across scans. A prolonged failure remains bounded, and a gap is
/// reported only once the original lock lifecycle permits publication.
#[derive(Default)]
struct DeferredRepairEvents {
    events: Vec<(i64, crate::core_events::Judgement)>,
    dropped: u64,
}

impl DeferredRepairEvents {
    fn extend(&mut self, judgements: Vec<crate::core_events::Judgement>) {
        let len = self.events.len() + judgements.len();
        if self.dropped > 0 || len > crate::core_events::CAPACITY {
            self.dropped += u64::try_from(len).unwrap();
            self.events.clear();
        } else {
            let timestamp = crate::core_events::event_time_ms();
            self.events
                .extend(judgements.into_iter().map(|event| (timestamp, event)));
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum RepairPass {
    KeepLock,
    Release,
    Finish,
}

/// One shared scheduler independently scans all active Hedgings in stable id order every 333ms.
/// It discovers repair work from runtime/account truth and never accepts work from the Tick path.
pub(crate) struct RepairCoordinator {
    ticks: Arc<TickStore>,
    markets: Arc<MarketStore>,
    accounts: Arc<AccountMirror>,
    execution: Arc<AccountExecutionRegistry>,
    locks: Arc<PairLockRegistry>,
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    trade_logs: Arc<TradeTraceLog>,
    control_state: Option<Arc<dyn arb_ports::ControlStatePort>>,
    saved_cards: Mutex<HashMap<String, arb_domain::CardCheckpoint>>,
    jobs: Mutex<HashMap<String, PairRepairJob>>,
    forced_jobs: Mutex<VecDeque<crate::CardForcedClose>>,
    shutdown: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl RepairCoordinator {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        ticks: Arc<TickStore>,
        markets: Arc<MarketStore>,
        accounts: Arc<AccountMirror>,
        execution: Arc<AccountExecutionRegistry>,
        locks: Arc<PairLockRegistry>,
        runtime_hedgings: Arc<RuntimeHedgingStore>,
        trade_logs: Arc<TradeTraceLog>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            ticks,
            markets,
            accounts,
            execution,
            locks,
            runtime_hedgings,
            trade_logs,
            control_state: None,
            saved_cards: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            forced_jobs: Mutex::new(VecDeque::new()),
            shutdown,
            task: Mutex::new(None),
        }
    }

    pub(crate) fn with_control_state(
        mut self,
        state: Arc<dyn arb_ports::ControlStatePort>,
    ) -> Self {
        self.control_state = Some(state);
        self
    }

    /// The background owner saves card cache and consumed configuration; Tick only mutates memory.
    /// Persists dirty card state through the configured control port.
    ///
    /// # Errors
    /// Returns the first persistence error.
    pub(crate) async fn persist_card_state(&self) -> Result<()> {
        let _persistence = self.runtime_hedgings.card_persistence.lock().await;
        let Some(state) = &self.control_state else {
            return Ok(());
        };
        for record in self.runtime_hedgings.snapshot().await {
            let h = &record.state.hedging;
            let card = self.runtime_hedgings.card(&h.id).await;
            let (single_leg, disable_open, stop_loss, adjustment, pause) = {
                let card = card.lock().await;
                (
                    card.single_leg,
                    card.disable_open,
                    (card.stop_loss_closing, card.stop_loss_at_ms),
                    card.adjustment_to_persist,
                    card.pause_to_persist,
                )
            };
            if pause {
                if h.status == HedgingStatus::Disabled {
                    state.pause_card(&h.id).await?;
                }
                card.lock().await.pause_to_persist = false;
            }
            if let Some(at_ms) = adjustment {
                state.apply_card_adjustment(&h.id, at_ms).await?;
                let mut card = card.lock().await;
                if card.adjustment_to_persist == Some(at_ms) {
                    card.adjustment_to_persist = None;
                }
            }
            let checkpoint = arb_domain::CardCheckpoint {
                single_leg,
                disable_open,
                position_rate: self
                    .accounts
                    .strategy_positions
                    .position_rate(&h.id, &h.long, &h.short)
                    .await,
                stop_loss_closing: stop_loss.0,
                stop_loss_at_ms: stop_loss.1,
            };
            if self.saved_cards.lock().await.get(&h.id) != Some(&checkpoint) {
                state.save_card_checkpoint(&h.id, checkpoint).await?;
                self.saved_cards
                    .lock()
                    .await
                    .insert(h.id.clone(), checkpoint);
            }
        }
        let profits = self.accounts.strategy_positions.pending_profits().await;
        for profit in &profits {
            state.insert_card_profit(profit.clone()).await?;
        }
        self.accounts
            .strategy_positions
            .profits_persisted(profits.len())
            .await;
        Ok(())
    }

    pub(crate) async fn start(self: &Arc<Self>) {
        let mut task = self.task.lock().await;
        if task.is_some() {
            return;
        }
        let coordinator = Arc::clone(self);
        // Start both background owners together; cancellation reaches both, and join waits for
        // any in-flight scan/write before the runtime performs its final persistence flush.
        *task = Some(tokio::spawn(async move {
            tokio::join!(
                coordinator.clone().run(),
                coordinator.run_card_persistence()
            );
        }));
    }

    pub(crate) async fn stop(&self) {
        self.shutdown.cancel();
        self.join().await;
    }

    pub(crate) async fn join(&self) {
        if let Some(task) = self.task.lock().await.take() {
            let _ = task.await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn job_count(&self) -> usize {
        self.jobs.lock().await.len()
    }

    async fn run(self: Arc<Self>) {
        let mut interval = tokio::time::interval(REPAIR_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // `interval` 的首个 tick 会立即完成；先消费它，确保第一次全量巡检发生在 333ms 后。
        interval.tick().await;
        loop {
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                _ = interval.tick() => {
                    if let Err(error) = self.scan_once().await {
                        tracing::warn!(target: "arb_engine::repair_runtime", %error, "independent pair repair scan failed; retrying on the next 333ms round");
                    }
                }
            }
        }
    }

    async fn run_card_persistence(&self) {
        let mut interval = tokio::time::interval(REPAIR_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                _ = interval.tick() => {
                    if let Err(error) = self.persist_card_state().await {
                        tracing::warn!(target: "arb_engine::repair_runtime", %error, "card persistence failed; retrying independently of order queries");
                    }
                }
            }
        }
    }

    /// Acquires locks in stable order, then executes independent pairs concurrently as arbitern does.
    /// The single scanner owns and joins all execution futures; persistence has a separate loop.
    /// A slow order can still delay the next round, but not every peer in this one.
    #[allow(clippy::too_many_lines)] // Keep priority, lock acquisition and joined execution phases together.
    async fn scan_once(&self) -> Result<()> {
        let (forced, stopped_cards) = self
            .accounts
            .forced_closes
            .plan_pending(
                &self.runtime_hedgings,
                &self.accounts.strategy_positions,
                unix_timestamp_ns()?,
            )
            .await;
        self.forced_jobs.lock().await.extend(forced);
        let mut records = self.runtime_hedgings.snapshot().await;
        let mut protected = HashSet::new();
        for record in &records {
            if record.state.hedging.status == HedgingStatus::ReduceOnly
                && self.needs_attention(record).await?
            {
                protected.insert(record.state.hedging.id.clone());
            }
        }
        for id in self
            .accounts
            .strategy_positions
            .settle_cards(unix_timestamp_ns()?, &protected)
            .await
        {
            self.runtime_hedgings.clear_closing_ratio(&id).await;
        }
        records.sort_by_key(|record| {
            (
                !record.state.hedging.is_manual_close(),
                record.state.hedging.id.clone(),
            )
        });
        // All futures from the previous pass have joined. Yield idle repair locks that
        // overlap a manual close, then acquire manual jobs first; never steal an in-flight lock.
        let closing_keys: HashSet<_> = records
            .iter()
            .filter(|record| record.state.hedging.is_manual_close())
            .flat_map(|record| [&record.state.hedging.long, &record.state.hedging.short])
            .map(pair_lock_key)
            .collect();
        let yielding: Vec<_> = self
            .jobs
            .lock()
            .await
            .values()
            .filter(|job| {
                closing_keys.contains(&job.long_key) || closing_keys.contains(&job.short_key)
            })
            .cloned()
            .collect();
        for job in yielding {
            self.finish(job).await;
        }
        let live_ids = records
            .iter()
            .map(|record| record.state.hedging.id.clone())
            .collect::<HashSet<_>>();
        let stale_jobs = {
            let mut jobs = self.jobs.lock().await;
            let stale_ids = jobs
                .keys()
                .filter(|id| !live_ids.contains(*id))
                .cloned()
                .collect::<Vec<_>>();
            stale_ids
                .into_iter()
                .filter_map(|id| jobs.remove(&id))
                .collect::<Vec<_>>()
        };
        for job in stale_jobs {
            self.release_job(job).await;
        }
        let covered_legs: HashSet<_> = records
            .iter()
            .flat_map(|record| [&record.state.hedging.long, &record.state.hedging.short])
            .cloned()
            .collect();
        let orphan_legs: Vec<_> = self
            .accounts
            .pending_order_legs()
            .await
            .into_iter()
            .filter(|leg| !covered_legs.contains(leg))
            .collect();
        let mut ready = Vec::new();
        for record in records {
            let job = self.inspect_job(&record).await;
            if job.is_some()
                || self
                    .leg_has_pending_intent(&record.state.hedging.long)
                    .await
                || self
                    .leg_has_pending_intent(&record.state.hedging.short)
                    .await
            {
                ready.push((record, job));
            }
        }
        stream::iter(ready)
            .map(|(record, job)| async move {
                if let Some(job) = job {
                    self.inspect_started_job(record, job).await;
                } else {
                    // The normal HTTP future may still own the pair lock. Only query/cancel the
                    // original order here; a later locked repair pass may complete a known residual.
                    self.query_pending_orders(&record).await;
                }
            })
            .buffer_unordered(REPAIR_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        // Disabled/deleted cards have no runtime record, but their original requests still need confirmation.
        stream::iter(orphan_legs)
            .map(|leg| async move {
                self.query_pending_legs(&[&leg], None).await;
            })
            .buffer_unordered(REPAIR_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        let result = self.run_forced_closes().await;
        for id in stopped_cards {
            self.runtime_hedgings.publish_judgement(&id, || {
                crate::core_events::Judgement::StopTrade {
                    stopped: true,
                    reason_code: "forced_account_close",
                }
            });
        }
        result
    }

    /// Consume finite, frozen compensation commands. A submitted chunk is never recreated from
    /// a global target; unknown outcomes remain under the existing original-ID query loop.
    async fn run_forced_closes(&self) -> Result<()> {
        let jobs: Vec<_> = self.forced_jobs.lock().await.drain(..).collect();
        for mut job in jobs {
            if self.shutdown.is_cancelled() {
                break;
            }
            let h = &job.record.state.hedging;
            if self
                .runtime_hedgings
                .current(&h.id)
                .await
                .is_some_and(|record| record.state.hedging.is_manual_close())
            {
                // Full liquidation supersedes finite compensation; never close the same share twice.
                continue;
            }
            let Some(lock) = self
                .locks
                .try_acquire(
                    format!("forced:{}", h.id),
                    pair_lock_key(&h.long),
                    pair_lock_key(&h.short),
                )
                .await
            else {
                self.forced_jobs.lock().await.push_back(job);
                continue;
            };
            let mut judgements = Vec::new();
            let result = self.execute_forced_close(&mut job, &mut judgements).await;
            self.locks.release(&lock).await;
            self.runtime_hedgings
                .publish_judgements(&job.record.state.hedging.id, judgements);
            result?;
            if job.remaining > Decimal::ZERO {
                self.forced_jobs.lock().await.push_back(job);
            }
        }
        Ok(())
    }

    async fn execute_forced_close(
        &self,
        job: &mut crate::CardForcedClose,
        judgements: &mut Vec<crate::core_events::Judgement>,
    ) -> Result<()> {
        use crate::LegExecutionResult::{PreparationFailed, SubmitFailed, Submitted};
        use arb_ports::OrderExecutionError::{DataParse, Indeterminate};

        let h = &job.record.state.hedging;
        let (leg, role, label) = if job.leg == arb_domain::EpisodeLeg::Long {
            (&h.long, HedgingLegRole::Long, "long")
        } else {
            (&h.short, HedgingLegRole::Short, "short")
        };
        // Chunks are sized from `job.remaining`, so only an order without a result may hold the
        // next chunk; a confirmed chunk awaiting account coverage must not leave the leg exposed.
        let mut unresolved = false;
        for leg in [&h.long, &h.short] {
            unresolved |= self
                .accounts
                .has_unresolved_position_intents(
                    &leg_account(leg),
                    leg.market_type,
                    &leg.instrument,
                )
                .await;
        }
        if unresolved {
            self.query_pending_orders(&job.record).await;
            return Ok(());
        }
        let now_ns = unix_timestamp_ns()?;
        let Some(metadata) = self.markets.instrument(&leg_pair(leg)).await else {
            return Ok(());
        };
        let pair = market_pair_id(leg.venue, leg.market_type, &leg.instrument);
        let (quote, _) = self.ticks.pair_bbo_results(pair, pair, now_ns).await;
        let Ok(quote) = quote else {
            return Ok(());
        };
        let price = if job.leg == arb_domain::EpisodeLeg::Long {
            quote.bid_price
        } else {
            quote.ask_price
        };
        let mut actual = job.position.clone();
        actual.quantity = job.remaining;
        let decision = plan_leg(LegPlanningInput {
            role,
            actual,
            target_quantity: Decimal::ZERO,
            max_order_quantity: Some(Decimal::from(1_000) / price),
            slippage_ticks: 0,
            quote: execution_quote(quote),
            metadata: &metadata,
            client_order_id: execution_client_order_id()?,
            close_only: true,
            now_ns,
        })
        .into_card_market(price, role);
        let plan = match &decision {
            LegPlanDecision::Ready(plan) => plan,
            LegPlanDecision::Noop => {
                job.remaining = Decimal::ZERO;
                return Ok(());
            }
            LegPlanDecision::Blocked(_) => return Ok(()),
        };
        let Some(ports) = self.ready_repair_ports(&h.id, leg, plan, now_ns).await else {
            return Ok(());
        };
        if !ports.has_initial_positions(&leg.instrument) {
            return Ok(());
        }
        let requested = plan.order.quantity;
        let result = PositionConvergenceExecutor::new(&self.accounts)
            .execute_single(ExecutionLeg {
                decision: decision.with_ownership(&job.record, job.leg, &metadata.base_asset),
                leverage: None,
                preparation: ports.preparation.as_ref(),
                execution: ports.execution.as_ref(),
            })
            .await;
        judgements.extend(crate::execution_helpers::execution_failure(
            job.leg, &result,
        ));
        self.trade_logs
            .emit_repair_result(&h.id, label, leg, &result);
        match result {
            Submitted(_) | SubmitFailed(Indeterminate { .. }) => {
                job.remaining = (job.remaining - requested).max(Decimal::ZERO);
            }
            // The venue received no order. Recompute the reduction on the next repair cycle.
            SubmitFailed(DataParse(_)) | PreparationFailed(DataParse(_)) => {}
            // Compensation consumes each command once; it does not retry a rejected
            // chunk indefinitely or convert that rejection into a new global position target.
            SubmitFailed(_) | PreparationFailed(_) => job.remaining = Decimal::ZERO,
            _ => {}
        }
        Ok(())
    }

    async fn inspect_job(&self, record: &HedgingRecord) -> Option<PairRepairJob> {
        let id = record.state.hedging.id.clone();
        let existing = self.jobs.lock().await.get(&id).cloned();
        let job = match existing {
            Some(job) if job.matches(record) => job,
            Some(job) => {
                self.finish(job).await;
                self.start_if_needed(record).await?
            }
            None => self.start_if_needed(record).await?,
        };
        Some(job)
    }

    async fn inspect_started_job(&self, record: HedgingRecord, job: PairRepairJob) {
        let id = record.state.hedging.id.clone();
        // A batch owns its original exact legs/settings across edits and worker removal.
        let Some(record) = self.runtime_hedgings.current(&id).await else {
            self.finish(job).await;
            return;
        };
        if !job.matches(&record) {
            self.finish(job).await;
            return;
        }
        let mut judgements = Vec::new();
        let result = if record.state.hedging.is_manual_close() {
            self.reduce_card_with_judgements(&record, &mut judgements)
                .await
        } else {
            let (result, ()) = tokio::join!(
                self.reduce_card_with_judgements(&record, &mut judgements),
                self.query_pending_orders(&record)
            );
            result
        };
        if !judgements.is_empty() && self.runtime_hedgings.publishes_events() {
            job.judgements.lock().await.extend(judgements);
        }
        match result {
            Ok(RepairPass::KeepLock) => {}
            Ok(RepairPass::Release) => self.finish(job).await,
            Ok(RepairPass::Finish) => {
                self.finish(job).await;
                self.trade_logs.complete_if_active(&id);
            }
            Err(error) => {
                tracing::warn!(target: "arb_engine::repair_runtime", hedging = %id, %error, "pair repair inspection failed; retaining lock until the next 333ms round");
            }
        }
    }

    async fn start_if_needed(&self, record: &HedgingRecord) -> Option<PairRepairJob> {
        match self.needs_attention(record).await {
            Ok(true) => self.try_start_job(record).await,
            Ok(false) => {
                if !self
                    .accounts
                    .has_pending_strategy_intents(&record.state.hedging.id)
                    .await
                {
                    self.trade_logs.complete_if_active(&record.state.hedging.id);
                }
                None
            }
            Err(error) => {
                tracing::warn!(target: "arb_engine::repair_runtime", hedging = %record.state.hedging.id, %error, "independent pair repair precheck failed");
                None
            }
        }
    }

    /// Automatic strategies have no autonomous global position target.
    async fn needs_attention(&self, record: &HedgingRecord) -> Result<bool> {
        let h = &record.state.hedging;
        if h.is_manual_close() {
            return Ok(true);
        }
        if h.status == HedgingStatus::Running || !h.status.is_active() {
            return Ok(false);
        }
        if self.leg_has_pending_intent(&h.long).await || self.leg_has_pending_intent(&h.short).await
        {
            return Ok(true);
        }
        for (leg, role, target) in [
            (&h.long, PositionSide::Long, h.quantity),
            (&h.short, PositionSide::Short, h.quantity * h.scale),
        ] {
            let Some(metadata) = self.markets.instrument(&leg_pair(leg)).await else {
                return Ok(true);
            };
            let Some(actual) = self
                .accounts
                .strategy_position_for_transfer_with_metadata(
                    &h.id,
                    leg,
                    role,
                    record.execution.card_options.transfer,
                    &metadata,
                )
                .await
            else {
                return Ok(true);
            };
            if actual.quantity > target {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn try_start_job(&self, record: &HedgingRecord) -> Option<PairRepairJob> {
        let hedging = &record.state.hedging;
        let lock = self
            .locks
            .try_acquire(
                format!("repair:{}", hedging.id),
                pair_lock_key(&hedging.long),
                pair_lock_key(&hedging.short),
            )
            .await?;
        let job = PairRepairJob::new(record, lock);
        self.jobs
            .lock()
            .await
            .insert(hedging.id.clone(), job.clone());
        Some(job)
    }

    /// Repeated original-order queries, independent of normal HTTP completion. The
    /// shared 333ms scanner drives these checks without adding a separate timer task.
    async fn query_pending_orders(&self, record: &HedgingRecord) {
        let hedging = &record.state.hedging;
        self.query_pending_legs(
            &[&hedging.long, &hedging.short],
            hedging.is_manual_close().then_some(hedging.id.as_str()),
        )
        .await;
    }

    async fn query_pending_legs(&self, legs: &[&HedgingLeg], closing_card: Option<&str>) {
        for leg in legs {
            let Some(ports) = self
                .execution
                .resolve(&leg_account(leg), leg.market_type)
                .await
            else {
                continue;
            };
            for pending in self
                .accounts
                .pending_orders(&leg_account(leg), leg.market_type, &leg.instrument)
                .await
            {
                if pending.resolved {
                    if self.accounts.claim_order_query(&pending.token, true).await
                        && let Some(supervisor) = &ports.supervisor
                    {
                        supervisor.request_reconcile();
                    }
                    continue;
                }
                let delay = crate::card_order_check_delay(leg.venue, leg.market_type);
                if pending.started_at.elapsed() < delay {
                    continue;
                }
                let Some(recovery) = &ports.recovery else {
                    continue;
                };
                if !self.accounts.claim_order_query(&pending.token, false).await {
                    continue;
                }
                let cancel_owned = if let Some(id) = closing_card {
                    self.accounts
                        .strategy_positions
                        .order_owner(pending.account(), &pending.order)
                        .await
                        .is_some_and(|owner| owner.hedging == id)
                } else {
                    false
                };
                // The existing scanner owns the future and cancels it on shutdown. A slow REST
                // fallback does not block another pair indefinitely.
                tokio::select! {
                    () = self.shutdown.cancelled() => return,
                    result = tokio::time::timeout(Duration::from_secs(3), async {
                        // Cancellation addresses the original card order, including a timed-out
                        // opening. A failed cancellation is not proof that the order is absent.
                        if cancel_owned
                            && let Ok(state) = recovery.cancel_order(&pending.locator).await
                            && state.status.is_terminal()
                        {
                            return Ok(state);
                        }
                        let state = recovery.query_order(&pending.locator).await?;
                        if !state.status.is_terminal() && recovery.cancel_unfilled_after_query() {
                            let _ = recovery.cancel_order(&pending.locator).await;
                            recovery.query_order(&pending.locator).await
                        } else {
                            Ok(state)
                        }
                    }) => {
                        let not_found = matches!(
                            result,
                            Ok(Err(arb_ports::OrderExecutionError::OrderNotFound { .. }))
                        );
                        let streak = self
                            .accounts
                            .note_order_lookup(&pending.token, not_found)
                            .await;
                        if let Ok(Ok(state)) = result {
                            self.accounts.confirm_order(&pending.token, &state).await;
                        } else if not_found
                            && streak >= ORDER_NOT_FOUND_CONFIRMATIONS
                            && pending.locator.venue_order_id.is_none()
                            && self.absent_from_open_orders(&ports, leg, &pending).await
                        {
                            tracing::warn!(
                                target: "arb_engine::repair_runtime",
                                client_order_id = %pending.locator.client_order_id,
                                instrument = %leg.instrument,
                                "venue repeatedly reports no such order and lists none; settling it as a zero fill"
                            );
                            self.accounts
                                .confirm_order(&pending.token, &not_found_zero_fill(&pending))
                                .await;
                        }
                    }
                }
            }
        }
    }

    /// Third corroboration for an order the venue says does not exist: its current live-order
    /// list for this instrument must not contain it either. Any listing failure keeps the order.
    async fn absent_from_open_orders(
        &self,
        ports: &AccountExecutionPorts,
        leg: &HedgingLeg,
        pending: &crate::PendingOrder,
    ) -> bool {
        let Some(recovery) = &ports.recovery else {
            return false;
        };
        let instruments = ports.managed_instruments.as_ref().map_or_else(
            || vec![leg.instrument.clone()],
            |items| items.iter().cloned().collect(),
        );
        matches!(
            tokio::time::timeout(
                Duration::from_secs(3),
                recovery.list_instrument_open_orders(&instruments, &leg.instrument),
            )
            .await,
            Ok(Ok(live)) if !live.iter().any(|locator| {
                locator.client_order_id == pending.locator.client_order_id
            })
        )
    }

    async fn ready_repair_ports(
        &self,
        _hedging: &str,
        _leg: &HedgingLeg,
        plan: &PlannedLeg,
        now_ns: i64,
    ) -> Option<AccountExecutionPorts> {
        let ports = self
            .execution
            .resolve(
                &plan.position_seed.key.account,
                plan.position_seed.key.market_type,
            )
            .await?;
        if plan.opening && !ports.allows_opening(now_ns, &plan.order.instrument) {
            return None;
        }
        Some(ports)
    }

    async fn leg_has_pending_intent(&self, leg: &HedgingLeg) -> bool {
        self.accounts
            .has_pending_position_intents(&leg_account(leg), leg.market_type, &leg.instrument)
            .await
    }

    async fn finish(&self, job: PairRepairJob) {
        let id = job.id().to_owned();
        let removed = {
            let mut jobs = self.jobs.lock().await;
            if jobs
                .get(&id)
                .is_some_and(|current| current.lock == job.lock)
            {
                jobs.remove(&id)
            } else {
                None
            }
        };
        if let Some(removed) = removed {
            self.release_job(removed).await;
        }
    }

    async fn release_job(&self, job: PairRepairJob) {
        let _ = self.locks.release(&job.lock).await;
        if let Some(publisher) = self.runtime_hedgings.event_publisher() {
            let judgements = std::mem::take(&mut *job.judgements.lock().await);
            if judgements.dropped > 0 {
                publisher.record_drops(judgements.dropped);
            }
            for (occurred_at_ms, event) in judgements.events {
                publisher.card_at(job.id(), event, occurred_at_ms);
            }
        }
    }
}

/// Consecutive "no such order" answers required before settling (contract, 2026-11-12).
const ORDER_NOT_FOUND_CONFIRMATIONS: u32 = 2;

/// The venue never accepted this request: a zero fill under the original identity.
fn not_found_zero_fill(pending: &crate::PendingOrder) -> arb_domain::OrderState {
    arb_domain::OrderState {
        locator: pending.locator.clone(),
        venue_order_id: None,
        status: arb_domain::OrderStatus::Rejected,
        requested_quantity: pending.order.quantity,
        filled_quantity: Decimal::ZERO,
        average_fill_price: None,
        source_version: None,
        observed_at_ns: unix_timestamp_ns().unwrap_or_default(),
    }
}

fn execution_quote(quote: FreshBboSnapshot) -> ExecutionQuote {
    ExecutionQuote {
        best_bid: quote.bid_price,
        best_ask: quote.ask_price,
        observed_at_ns: quote.received_at_ns,
        valid_until_ns: quote.valid_until_ns,
    }
}

fn repair_order_limit(
    quote: FreshBboSnapshot,
    plan: &PlannedLeg,
    metadata: &InstrumentMetadata,
) -> Option<Decimal> {
    let (price, size) = match plan.order.side {
        arb_domain::OrderSide::Buy => (quote.ask_price, quote.ask_size),
        arb_domain::OrderSide::Sell => (quote.bid_price, quote.bid_size),
    };
    let exempt = !plan.opening
        && arb_domain::arbitern_market_capabilities_for_instrument(metadata)
            .is_some_and(|capability| capability.reduce_exempt_min_notional);
    let minimum = minimum_order_quantity(StrategistMarketInput {
        max_quantity: metadata.max_market_quantity,
        last_price: price,
        lot_size: metadata.quantity_step?,
        min_quantity: metadata.min_quantity.unwrap_or(Decimal::ZERO),
        min_notional: if exempt {
            Decimal::ZERO
        } else {
            metadata.min_notional.unwrap_or(Decimal::ZERO)
        },
    })?;
    bbo_order_quantity(size, minimum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountExecutionPorts, OpeningBalancePolicy};
    use arb_domain::PositionKey;
    use arb_domain::{
        AccountBalance, BalanceKey, EpisodeLeg, Hedging, HedgingExecutionSettings,
        HedgingNotionalExecutionSettings, InstrumentKind, InstrumentMetadata, MarketFrame,
        MarketType, OrderAcknowledgement, OrderIntentFact, OrderOwnership, OrderSide, OrderType,
        ReferenceData, RiskLimitSource, SPREAD_THRESHOLD_POSITION_STRATEGY_ID, StoredHedging,
        SubmitOrder, TickType, TimeInForce, Venue,
    };
    use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderPreparationPort};
    use async_trait::async_trait;
    use std::{
        collections::HashSet,
        sync::atomic::{AtomicBool, AtomicU64, Ordering},
    };
    use tokio::sync::mpsc;

    fn test_trade_logs() -> (
        Arc<TradeTraceLog>,
        mpsc::Receiver<Vec<arb_domain::NewOperatorLogRecord>>,
    ) {
        let (sender, receiver) = mpsc::channel(8);
        let emitter = crate::OperatorLogEmitter::new(sender, Arc::default());
        (Arc::new(TradeTraceLog::new(emitter)), receiver)
    }

    #[derive(Default)]
    struct CapturingPort {
        orders: Mutex<Vec<SubmitOrder>>,
        reject: bool,
        /// Real venues never reuse an order id; the card ledger drops an ACK whose ids conflict.
        unique_venue_ids: bool,
        entered: Option<Arc<tokio::sync::Notify>>,
        release: Option<Arc<tokio::sync::Notify>>,
    }

    #[async_trait]
    impl OrderPreparationPort for CapturingPort {
        async fn prepare_order(
            &self,
            _preparation: &arb_domain::PrepareOrder,
        ) -> Result<(), OrderExecutionError> {
            Ok(())
        }
    }

    #[async_trait]
    impl OrderExecutionPort for CapturingPort {
        async fn submit_order(
            &self,
            order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            self.orders.lock().await.push(order.clone());
            if let Some(entered) = &self.entered {
                entered.notify_one();
            }
            if let Some(release) = &self.release {
                release.notified().await;
            }
            if self.reject {
                return Err(OrderExecutionError::insufficient_funds(
                    "fixture",
                    "Margin is insufficient.",
                ));
            }
            Ok(OrderAcknowledgement {
                venue: order.venue,
                market_type: order.market_type,
                instrument: order.instrument,
                venue_order_id: if self.unique_venue_ids {
                    order.client_order_id.to_string()
                } else {
                    "repair-order".into()
                },
                client_order_id: order.client_order_id,
                immediately_filled: order.quantity,
            })
        }
    }

    async fn register_port(
        registry: &AccountExecutionRegistry,
        leg: &HedgingLeg,
        port: Arc<CapturingPort>,
    ) {
        registry
            .register(
                leg_account(leg),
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

    fn position(leg: &HedgingLeg, side: PositionSide, quantity: Decimal) -> AccountPosition {
        AccountPosition {
            risk_metrics: Vec::new(),
            net_side: None,
            key: PositionKey {
                account: leg_account(leg),
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                side,
            },
            quantity,
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: Some(1),
            observed_at_ns: 1,
            source: "test".into(),
        }
    }

    fn metadata(leg: &HedgingLeg) -> ReferenceData {
        ReferenceData::Instrument(Box::new(InstrumentMetadata {
            pair: leg_pair(leg),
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
            quantity_step: Some(Decimal::ONE),
            min_quantity: Some(Decimal::ONE),
            max_market_quantity: None,
            min_notional: Some(Decimal::ONE),
            status: "TRADING".into(),
            trading_status: arb_domain::InstrumentTradingStatus::Trading,
            maintenance_margin_tiers: None,
            risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
            time: 1,
            timeliness: 0,
            source: "test".into(),
        }))
    }

    fn bbo(leg: &HedgingLeg, now_ns: i64) -> MarketFrame {
        bbo_at(leg, now_ns, Decimal::from(100_u32), Decimal::new(1001, 1))
    }

    fn bbo_at(leg: &HedgingLeg, now_ns: i64, best_bid: Decimal, best_ask: Decimal) -> MarketFrame {
        MarketFrame::new(
            market_pair_id(leg.venue, leg.market_type, &leg.instrument),
            None,
            now_ns,
            0,
            [
                (TickType::BidPrice, best_bid),
                (TickType::BidSize, Decimal::from(100_u32)),
                (TickType::AskPrice, best_ask),
                (TickType::AskSize, Decimal::from(100_u32)),
            ],
        )
        .unwrap()
    }

    fn repair_record(id: &str) -> HedgingRecord {
        HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: id.into(),
                    long: leg(
                        Venue::Bybit,
                        MarketType::Futures,
                        "BTCUSDT",
                        &format!("{id}-long"),
                    ),
                    short: leg(
                        Venue::Binance,
                        MarketType::UsdmFutures,
                        "BTCUSDT",
                        &format!("{id}-short"),
                    ),
                    scale: Decimal::ONE,
                    quantity: Decimal::ONE,
                    status: HedgingStatus::ReduceOnly,
                    strategy: arb_domain::FIXED_POSITION_STRATEGY_ID.into(),
                    params: Vec::new(),
                    position_ladder: None,
                    created_at_ns: 1,
                },
                display_name: id.into(),
                keyword: id.into(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings {
                notional: Some(HedgingNotionalExecutionSettings {
                    max_position_notional: Decimal::from(2_000),
                }),
                ..HedgingExecutionSettings::default()
            },
        }
    }

    async fn repair_fixture(records: &[HedgingRecord]) -> RepairCoordinator {
        let ticks = Arc::new(TickStore::new());
        let markets = Arc::new(MarketStore::new());
        let legs = records
            .iter()
            .flat_map(|record| [&record.state.hedging.long, &record.state.hedging.short])
            .collect::<Vec<_>>();
        ticks
            .reset(
                legs.iter()
                    .map(|leg| market_pair_id(leg.venue, leg.market_type, &leg.instrument))
                    .collect(),
            )
            .await;
        markets
            .reset(legs.iter().map(|leg| leg_pair(leg)).collect())
            .await;
        let accounts = Arc::new(AccountMirror::new(mpsc::channel(8).0));
        let execution = Arc::new(AccountExecutionRegistry::default());
        let runtime_hedgings = Arc::new(RuntimeHedgingStore::new());
        let now_ns = unix_timestamp_ns().unwrap();
        for leg in &legs {
            assert!(ticks.apply(bbo(leg, now_ns)).await.is_some());
            markets.apply(metadata(leg)).await;
            register_port(&execution, leg, Arc::new(CapturingPort::default())).await;
        }
        for record in records {
            accounts
                .apply_position_frame(position(
                    &record.state.hedging.long,
                    PositionSide::Long,
                    Decimal::from(2),
                ))
                .await;
            accounts
                .apply_position_frame(position(
                    &record.state.hedging.short,
                    PositionSide::Short,
                    Decimal::ONE,
                ))
                .await;
            crate::test_support::seed_owned_position(
                &accounts,
                &record.state.hedging,
                PositionSide::Long,
                Decimal::from(2),
                Decimal::from(100),
            )
            .await;
            crate::test_support::seed_owned_position(
                &accounts,
                &record.state.hedging,
                PositionSide::Short,
                Decimal::ONE,
                Decimal::from(100),
            )
            .await;
            runtime_hedgings.install(record.clone()).await;
        }
        RepairCoordinator::new(
            ticks,
            markets,
            accounts,
            execution,
            Arc::new(PairLockRegistry::new()),
            runtime_hedgings,
            test_trade_logs().0,
            CancellationToken::new(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn repair_judgements_wait_for_the_retained_combo_lock() {
        use crate::core_events::{EventDispatcher, Judgement};

        let record = repair_record("event-repair");
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let shutdown = CancellationToken::new();
        let (dispatcher, publisher, stream) = EventDispatcher::start(shutdown.clone()).unwrap();
        coordinator
            .runtime_hedgings
            .install_event_publisher(publisher);
        let mut reader = stream.subscribe(None).unwrap();
        let job = coordinator.try_start_job(&record).await.unwrap();
        job.judgements
            .lock()
            .await
            .extend(vec![Judgement::ExecutionFailed {
                leg: arb_domain::EpisodeLeg::Long,
                phase: "submit",
                reason_code: "fixture",
            }]);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), reader.next())
                .await
                .is_err()
        );
        coordinator.finish(job).await;
        let event = tokio::time::timeout(Duration::from_secs(1), reader.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(event.judgement, Judgement::ExecutionFailed { .. }));
        let released = coordinator
            .try_start_job(&record)
            .await
            .expect("repair lock is free");
        coordinator.finish(released).await;
        shutdown.cancel();
        dispatcher.join().await;
    }

    struct VerificationSnapshot {
        fail: AtomicBool,
        balances: Vec<AccountBalance>,
        positions: Vec<AccountPosition>,
    }
    #[async_trait]
    impl arb_ports::AccountSnapshotPort for VerificationSnapshot {
        async fn fetch_snapshot(
            &self,
            request: &arb_domain::AccountSnapshotRequest,
        ) -> Result<arb_domain::AccountSnapshot, arb_ports::AccountDataError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(arb_ports::AccountDataError::InvalidRequest(
                    "snapshot unavailable".into(),
                ));
            }
            Ok(arb_domain::AccountSnapshot {
                account: request.account.clone(),
                covered_positions: request.instruments.iter().map(|i| i.key.clone()).collect(),
                covered_balance_markets: request
                    .instruments
                    .iter()
                    .any(|instrument| instrument.key.market_type == MarketType::Spot)
                    .then_some(MarketType::Spot)
                    .into_iter()
                    .collect(),
                positions: self
                    .positions
                    .iter()
                    .filter(|position| {
                        position.key.account == request.account
                            && request.instruments.iter().any(|instrument| {
                                instrument.key.market_type == position.key.market_type
                                    && instrument.key.instrument == position.key.instrument
                            })
                    })
                    .cloned()
                    .collect(),
                balances: self
                    .balances
                    .iter()
                    .filter(|balance| balance.key.account == request.account)
                    .cloned()
                    .collect(),
                risks: vec![],
                observed_at_ns: unix_timestamp_ns().unwrap(),
                source: "rest-test".into(),
            })
        }
    }
    #[async_trait]
    impl arb_ports::AccountEventStreamPort for VerificationSnapshot {
        async fn run_private_stream(
            &self,
            _: arb_domain::AccountSnapshotRequest,
            _: Arc<dyn arb_ports::AccountEventSink>,
            _: CancellationToken,
        ) -> Result<(), arb_ports::AccountDataError> {
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    #[allow(clippy::too_many_lines)] // One lifecycle regression includes REST failure, durability and replay.
    async fn manual_close_retires_flat_unknown_orders_and_restarts_clean_only_after_durable_reset()
    {
        let mut record = repair_record("reset-cycle");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let snapshot = Arc::new(VerificationSnapshot {
            fail: AtomicBool::new(true),
            balances: Vec::new(),
            positions: Vec::new(),
        });
        install_manual_close_verification_ports(&coordinator, &record, snapshot.clone()).await;
        initial_card_pair(&coordinator, &record).await;
        record.state.hedging.status = HedgingStatus::ReduceOnly;
        record.state.hedging.quantity = Decimal::ZERO;
        coordinator.runtime_hedgings.install(record.clone()).await;
        let card = coordinator
            .runtime_hedgings
            .card(&record.state.hedging.id)
            .await;
        {
            let mut state = card.lock().await;
            state.stopped = true;
            state.single_leg = true;
            state.risk_reduction = true;
        }
        tokio::time::advance(Duration::from_secs(6)).await;
        coordinator.reduce_card_once(&record).await.unwrap();
        assert_eq!(
            coordinator
                .accounts
                .active_strategy_orders(&record.state.hedging.id)
                .await
                .len(),
            2
        );
        assert!(
            card.lock().await.manual_close_reset_at.is_none(),
            "failed REST is never proof of flatness"
        );
        snapshot.fail.store(false, Ordering::SeqCst);
        card.lock().await.manual_close_check_at = None;
        coordinator.reduce_card_once(&record).await.unwrap();
        assert!(
            coordinator
                .accounts
                .active_strategy_orders(&record.state.hedging.id)
                .await
                .is_empty()
        );
        assert!(card.lock().await.manual_close_reset_at.is_some());
        assert_eq!(
            coordinator
                .runtime_hedgings
                .current(&record.state.hedging.id)
                .await
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::ReduceOnly
        );
        let events = coordinator
            .accounts
            .strategy_positions
            .pending_events()
            .await;
        let restored = crate::StrategyPositions::default();
        for event in &events {
            restored.replay(event).await;
        }
        assert!(
            restored.unresolved_orders().await.is_empty(),
            "retired identities must not return on restart"
        );
        let original = events
            .iter()
            .find_map(|event| match &event.fact {
                arb_domain::LedgerFact::OrderIntent(intent) => Some(intent),
                _ => None,
            })
            .unwrap();
        let late_at = unix_timestamp_ns().unwrap() + 100_000_000;
        restored
            .replay(&arb_domain::LedgerEvent {
                event_id: "late-retired-ack".into(),
                occurred_at_ns: late_at,
                recorded_at_ns: late_at,
                source: "test".into(),
                fact: arb_domain::LedgerFact::OrderState(arb_domain::OrderStateFact {
                    account: original.account.clone(),
                    market_type: original.market_type,
                    instrument: original.instrument.clone(),
                    venue_order_id: None,
                    client_order_id: Some(original.client_order_id.as_str().into()),
                    status: arb_domain::OrderStatus::Filled,
                    requested_quantity: original.quantity,
                    filled_quantity: original.quantity,
                    average_fill_price: Some(original.limit_price),
                    cause: None,
                    reason: None,
                    source_version: None,
                }),
            })
            .await;
        assert!(
            restored
                .force_settle_card(&record.state.hedging, late_at + 1)
                .await,
            "late retired fills must not restart the opening/reset timer"
        );
        let mut next = events
            .iter()
            .find(|event| matches!(event.fact, arb_domain::LedgerFact::OrderIntent(_)))
            .unwrap()
            .clone();
        next.occurred_at_ns = unix_timestamp_ns().unwrap() + 1_000_000_000;
        if let arb_domain::LedgerFact::OrderIntent(intent) = &mut next.fact {
            intent.client_order_id = arb_domain::ClientOrderId::new("newcycle").unwrap();
            intent.intent_id = "newcycle".into();
        }
        restored.replay(&next).await;
        assert_eq!(
            restored.unresolved_orders().await.len(),
            1,
            "new cycle orders remain recoverable"
        );
        coordinator
            .accounts
            .strategy_positions
            .persisted(events.len())
            .await;
        assert_eq!(
            coordinator.reduce_card_once(&record).await.unwrap(),
            RepairPass::Finish
        );
        assert_eq!(
            coordinator
                .runtime_hedgings
                .current(&record.state.hedging.id)
                .await
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::Disabled
        );
        let state = card.lock().await;
        assert!(!state.stopped && !state.single_leg && !state.risk_reduction);
        assert!(state.execution_error.is_none() && state.manual_close_status.is_none());
        assert!(state.ab_pending.is_none() && state.rebalance.is_none());
    }

    #[derive(Default)]
    #[allow(clippy::struct_excessive_bools)] // Independent fixture switches, one per scenario.
    struct PendingPort {
        submissions: Mutex<Vec<SubmitOrder>>,
        queries: Mutex<Vec<arb_domain::OrderLocator>>,
        instrument_execution_block: AtomicBool,
        prepare_calls: AtomicU64,
        fill_on_query: bool,
        malformed_prepare: AtomicBool,
        malformed_submit: AtomicBool,
        malformed_query: AtomicBool,
        allow_cancel: bool,
        terminal_on_cancel: bool,
        cancellations: Mutex<Vec<arb_domain::OrderLocator>>,
        /// Queries get the venue's documented "no such order" answer.
        not_found_on_query: bool,
        /// The live-order list still contains every submitted order.
        lists_submitted: bool,
    }

    #[async_trait]
    impl OrderPreparationPort for PendingPort {
        fn instrument_execution_block(&self, _instrument: &str) -> Option<&'static str> {
            self.instrument_execution_block
                .load(Ordering::SeqCst)
                .then_some("fixture instrument blocked")
        }

        async fn prepare_order(
            &self,
            _: &arb_domain::PrepareOrder,
        ) -> Result<(), OrderExecutionError> {
            self.prepare_calls.fetch_add(1, Ordering::SeqCst);
            if self.malformed_prepare.load(Ordering::SeqCst) {
                return Err(OrderExecutionError::DataParse(
                    arb_domain::data_anomaly::DataParseError::missing("position_qty"),
                ));
            }
            Ok(())
        }
    }

    #[async_trait]
    impl OrderExecutionPort for PendingPort {
        async fn submit_order(
            &self,
            order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            self.submissions.lock().await.push(order);
            if self.malformed_submit.load(Ordering::SeqCst) {
                return Err(OrderExecutionError::DataParse(
                    arb_domain::data_anomaly::DataParseError::unparseable("position_qty"),
                ));
            }
            Err(OrderExecutionError::Transport("response lost".into()))
        }
    }

    #[async_trait]
    impl arb_ports::OrderRecoveryPort for PendingPort {
        async fn list_open_orders(
            &self,
            _: &[String],
        ) -> Result<Vec<arb_domain::OrderLocator>, OrderExecutionError> {
            if !self.lists_submitted {
                return Ok(vec![]);
            }
            Ok(self
                .submissions
                .lock()
                .await
                .iter()
                .map(|order| arb_domain::OrderLocator {
                    venue: order.venue,
                    market_type: order.market_type,
                    instrument: order.instrument.clone(),
                    client_order_id: order.client_order_id.clone(),
                    venue_order_id: None,
                })
                .collect())
        }
        async fn query_order(
            &self,
            locator: &arb_domain::OrderLocator,
        ) -> Result<arb_domain::OrderState, OrderExecutionError> {
            self.queries.lock().await.push(locator.clone());
            if self.malformed_query.load(Ordering::SeqCst) {
                return Err(OrderExecutionError::DataParse(
                    arb_domain::data_anomaly::DataParseError::missing("filled_quantity"),
                ));
            }
            if self.not_found_on_query {
                return Err(OrderExecutionError::order_not_found(
                    "-2013",
                    "Order does not exist.",
                ));
            }
            Ok(arb_domain::OrderState {
                locator: locator.clone(),
                venue_order_id: Some("recovered".into()),
                status: if self.fill_on_query {
                    arb_domain::OrderStatus::Filled
                } else {
                    arb_domain::OrderStatus::Open
                },
                requested_quantity: Decimal::ONE,
                filled_quantity: if self.fill_on_query {
                    Decimal::ONE
                } else {
                    Decimal::ZERO
                },
                average_fill_price: None,
                source_version: Some(2),
                observed_at_ns: 2,
            })
        }
        async fn cancel_order(
            &self,
            locator: &arb_domain::OrderLocator,
        ) -> Result<arb_domain::OrderState, OrderExecutionError> {
            assert!(self.allow_cancel, "ordinary order queries must not cancel");
            self.cancellations.lock().await.push(locator.clone());
            if self.terminal_on_cancel {
                return Ok(arb_domain::OrderState {
                    locator: locator.clone(),
                    venue_order_id: Some("cancelled".into()),
                    status: arb_domain::OrderStatus::Cancelled,
                    requested_quantity: Decimal::TWO,
                    filled_quantity: Decimal::ZERO,
                    average_fill_price: None,
                    source_version: Some(3),
                    observed_at_ns: 3,
                });
            }
            Err(OrderExecutionError::Transport(
                "cancel not confirmed".into(),
            ))
        }
    }

    async fn install_pending_port(
        coordinator: &RepairCoordinator,
        leg: &HedgingLeg,
        port: Arc<PendingPort>,
    ) {
        coordinator
            .execution
            .register(
                leg_account(leg),
                leg.market_type,
                AccountExecutionPorts {
                    order_latency: Arc::default(),
                    preparation: port.clone(),
                    execution: port.clone(),
                    recovery: Some(port),
                    supervisor: None,
                    history: None,
                    health: None,
                    managed_instruments: None,
                    opening_balance_policy: OpeningBalancePolicy::CashAvailable,
                },
            )
            .await;
    }

    async fn install_manual_close_verification_ports(
        coordinator: &RepairCoordinator,
        record: &HedgingRecord,
        snapshot: Arc<VerificationSnapshot>,
    ) {
        for leg in [&record.state.hedging.long, &record.state.hedging.short] {
            install_pending_port(
                coordinator,
                leg,
                Arc::new(PendingPort {
                    allow_cancel: true,
                    ..PendingPort::default()
                }),
            )
            .await;
            let mut ports = coordinator
                .execution
                .resolve(&leg_account(leg), leg.market_type)
                .await
                .unwrap();
            let metadata = coordinator
                .markets
                .instrument(&leg_pair(leg))
                .await
                .unwrap();
            ports.supervisor = Some(Arc::new(crate::AccountSupervisor::new(
                arb_domain::AccountSnapshotRequest {
                    account: leg_account(leg),
                    instruments: vec![arb_domain::AccountInstrument {
                        key: arb_domain::AccountInstrumentKey {
                            market_type: leg.market_type,
                            instrument: leg.instrument.clone(),
                        },
                        base_asset: metadata.base_asset.clone(),
                        quote_asset: metadata.quote_asset.clone(),
                        settle_asset: metadata.settle_asset.clone(),
                    }],
                },
                snapshot.clone(),
                snapshot.clone(),
                coordinator.accounts.clone(),
                Duration::from_secs(60),
            )));
            coordinator
                .execution
                .register(leg_account(leg), leg.market_type, ports)
                .await;
        }
    }

    async fn externally_flat_close_fixture(
        venue: Venue,
        market_type: MarketType,
        rest_quantity: Option<Decimal>,
        rest_fails: bool,
    ) -> (HedgingRecord, RepairCoordinator, Arc<PendingPort>) {
        let mut record = repair_record("external-close");
        record.state.hedging.quantity = Decimal::ZERO;
        record.state.hedging.short = leg(venue, market_type, "TESTUSDT", "external-account");
        let mut other = repair_record("external-other");
        other.state.hedging.short = record.state.hedging.short.clone();
        let coordinator = repair_fixture(&[record.clone(), other]).await;
        let h = &record.state.hedging;
        coordinator
            .accounts
            .strategy_positions
            .reset_card(
                h,
                [
                    (Decimal::ZERO, None),
                    (Decimal::new(8, 2), Some(Decimal::from(100))),
                ],
                unix_timestamp_ns().unwrap(),
            )
            .await;
        let ReferenceData::Instrument(mut instrument) = metadata(&h.short) else {
            unreachable!();
        };
        instrument.quantity_step = Some(Decimal::new(1, 2));
        instrument.min_quantity = Some(Decimal::new(1, 2));
        instrument.min_notional = Some(Decimal::from(5));
        coordinator
            .markets
            .apply(ReferenceData::Instrument(instrument))
            .await;
        for (leg, side) in [
            (&h.long, PositionSide::Long),
            (&h.short, PositionSide::Short),
        ] {
            let mut flat = position(leg, side, Decimal::ZERO);
            flat.source_version = Some(2);
            coordinator.accounts.apply_position_frame(flat).await;
        }
        let snapshot = Arc::new(VerificationSnapshot {
            fail: AtomicBool::new(rest_fails),
            balances: Vec::new(),
            positions: rest_quantity
                .into_iter()
                .map(|quantity| {
                    let mut actual = position(&h.short, PositionSide::Short, quantity);
                    actual.source_version = Some(3);
                    actual
                })
                .collect(),
        });
        install_manual_close_verification_ports(&coordinator, &record, snapshot).await;
        let mut ports = coordinator
            .execution
            .resolve(&leg_account(&h.short), market_type)
            .await
            .unwrap();
        let orders = Arc::new(PendingPort {
            allow_cancel: true,
            ..PendingPort::default()
        });
        ports.execution = orders.clone();
        ports.preparation = orders.clone();
        ports.recovery = Some(orders.clone());
        coordinator
            .execution
            .register(leg_account(&h.short), market_type, ports)
            .await;
        (record, coordinator, orders)
    }

    #[tokio::test(start_paused = true)]
    async fn manual_close_retires_externally_flat_contract_attribution_after_rest_proof() {
        for (venue, market) in [
            (Venue::Binance, MarketType::UsdmFutures),
            (Venue::Okx, MarketType::Swap),
            (Venue::Bybit, MarketType::Futures),
            (Venue::Gate, MarketType::CrossExFutures),
        ] {
            let (record, coordinator, orders) =
                externally_flat_close_fixture(venue, market, None, false).await;
            let h = &record.state.hedging;
            assert_eq!(
                coordinator.reduce_card_once(&record).await.unwrap(),
                RepairPass::Release
            );
            assert!(
                orders.submissions.lock().await.is_empty(),
                "an already-flat account must not receive another close"
            );
            assert!(
                coordinator
                    .runtime_hedgings
                    .card(&h.id)
                    .await
                    .lock()
                    .await
                    .manual_close_reset_at
                    .is_some()
            );
            let events = coordinator
                .accounts
                .strategy_positions
                .pending_events()
                .await;
            let resets = events
                .iter()
                .filter_map(|event| match &event.fact {
                    arb_domain::LedgerFact::StrategyPositionReset(reset) if reset.retire_orders => {
                        Some(reset)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(resets.len(), 2);
            assert!(
                resets
                    .iter()
                    .all(|reset| reset.hedging == h.id && reset.quantity.is_zero())
            );
            let restored = crate::StrategyPositions::default();
            for event in &events {
                restored.replay(event).await;
            }
            assert!(
                restored
                    .position(&h.id, &h.short, EpisodeLeg::Short)
                    .await
                    .quantity
                    .is_zero()
            );
            assert_eq!(
                coordinator
                    .accounts
                    .strategy_positions
                    .position("external-other", &h.short, EpisodeLeg::Short)
                    .await
                    .quantity,
                Decimal::ONE,
                "another card's attribution stays intact"
            );
            assert_eq!(
                coordinator
                    .runtime_hedgings
                    .current(&h.id)
                    .await
                    .unwrap()
                    .state
                    .hedging
                    .status,
                HedgingStatus::ReduceOnly
            );
            coordinator
                .accounts
                .strategy_positions
                .persisted(events.len())
                .await;
            assert_eq!(
                coordinator.reduce_card_once(&record).await.unwrap(),
                RepairPass::Finish
            );
            assert_eq!(
                coordinator
                    .runtime_hedgings
                    .current(&h.id)
                    .await
                    .unwrap()
                    .state
                    .hedging
                    .status,
                HedgingStatus::Disabled
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn manual_close_does_not_retire_stale_attribution_without_rest_flatness() {
        for (rest_quantity, rest_fails) in [(None, true), (Some(Decimal::new(8, 2)), false)] {
            let (record, coordinator, _) = externally_flat_close_fixture(
                Venue::Binance,
                MarketType::UsdmFutures,
                rest_quantity,
                rest_fails,
            )
            .await;
            let h = &record.state.hedging;
            coordinator.reduce_card_once(&record).await.unwrap();
            assert!(
                coordinator
                    .runtime_hedgings
                    .card(&h.id)
                    .await
                    .lock()
                    .await
                    .manual_close_reset_at
                    .is_none()
            );
            assert_eq!(
                coordinator
                    .accounts
                    .strategy_positions
                    .position(&h.id, &h.short, EpisodeLeg::Short)
                    .await
                    .quantity,
                Decimal::new(8, 2)
            );
            assert!(!coordinator.accounts.strategy_positions.pending_events().await.iter().any(|event| {
                matches!(&event.fact, arb_domain::LedgerFact::StrategyPositionReset(reset) if reset.retire_orders)
            }));
            if rest_fails {
                let state = coordinator.runtime_hedgings.card(&h.id).await;
                let state = state.lock().await;
                assert!(
                    state
                        .execution_error
                        .as_deref()
                        .is_some_and(|message| message.contains("核验失败"))
                );
                assert!(
                    state
                        .manual_close_status
                        .as_deref()
                        .is_some_and(|message| message.contains("TESTUSDT")
                            && message.contains("账户可平仓位不足"))
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn manual_close_preserves_unknown_orders_with_externally_flat_attribution() {
        let (record, coordinator, orders) =
            externally_flat_close_fixture(Venue::Binance, MarketType::UsdmFutures, None, false)
                .await;
        seed_unresolved_opening_order(&coordinator, &record, EpisodeLeg::Short).await;
        tokio::time::advance(Duration::from_secs(5)).await;
        coordinator.reduce_card_once(&record).await.unwrap();
        assert!(
            coordinator
                .runtime_hedgings
                .card(&record.state.hedging.id)
                .await
                .lock()
                .await
                .manual_close_reset_at
                .is_none()
        );
        assert_eq!(
            coordinator
                .accounts
                .active_strategy_orders(&record.state.hedging.id)
                .await
                .len(),
            1
        );
        assert!(orders.submissions.lock().await.is_empty());
    }

    async fn manual_lsk_dust_fixture(
        market_type: MarketType,
        quantity: Decimal,
        step: Decimal,
        min_quantity: Option<Decimal>,
        min_notional: Option<Decimal>,
        rest_fails: bool,
    ) -> (HedgingRecord, RepairCoordinator, Arc<VerificationSnapshot>) {
        let mut record = repair_record("lsk-dust");
        record.state.hedging.long = leg(
            Venue::Okx,
            market_type,
            if market_type == MarketType::Spot {
                "LSK-USDT"
            } else {
                "LSK-USDT-SWAP"
            },
            "lsk-account",
        );
        record.state.hedging.quantity = Decimal::ZERO;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let ReferenceData::Instrument(mut instrument) = metadata(&record.state.hedging.long) else {
            unreachable!();
        };
        instrument.base_asset = "LSK".into();
        instrument.instrument_kind = if market_type == MarketType::Spot {
            InstrumentKind::Spot
        } else {
            InstrumentKind::Perpetual
        };
        instrument.quantity_step = Some(step);
        instrument.min_quantity = min_quantity;
        instrument.min_notional = min_notional;
        coordinator
            .markets
            .apply(ReferenceData::Instrument(instrument))
            .await;
        coordinator
            .accounts
            .strategy_positions
            .reset_card(
                &record.state.hedging,
                [(quantity, Some(Decimal::from(100))), (Decimal::ZERO, None)],
                unix_timestamp_ns().unwrap(),
            )
            .await;

        let balance = (market_type == MarketType::Spot).then(|| AccountBalance {
            key: BalanceKey {
                account: leg_account(&record.state.hedging.long),
                market_type,
                asset: "LSK".into(),
            },
            total: Decimal::new(3907, 10),
            available: Decimal::new(3907, 10),
            source_version: Some(1),
            observed_at_ns: unix_timestamp_ns().unwrap(),
            source: "rest-test".into(),
        });
        let balances = balance.into_iter().collect::<Vec<_>>();
        for balance in &balances {
            coordinator
                .accounts
                .apply_balance_frame(balance.clone())
                .await;
        }
        let snapshot = Arc::new(VerificationSnapshot {
            fail: AtomicBool::new(rest_fails),
            balances,
            positions: Vec::new(),
        });
        install_manual_close_verification_ports(&coordinator, &record, snapshot.clone()).await;
        (record, coordinator, snapshot)
    }

    async fn seed_unresolved_opening_order(
        coordinator: &RepairCoordinator,
        record: &HedgingRecord,
        role: EpisodeLeg,
    ) {
        let hedging = &record.state.hedging;
        let (leg, side, position_side) = if role == EpisodeLeg::Long {
            (&hedging.long, OrderSide::Buy, PositionSide::Long)
        } else {
            (&hedging.short, OrderSide::Sell, PositionSide::Short)
        };
        let position_side = if arb_domain::PairMarketKind::from_market_type(leg.market_type)
            == arb_domain::PairMarketKind::Spot
        {
            PositionSide::OneWay
        } else {
            position_side
        };
        let account = leg_account(leg);
        let client_order_id = execution_client_order_id().unwrap();
        let intent = OrderIntentFact {
            order_type: OrderType::Limit,
            quote_quantity: None,
            account: account.clone(),
            intent_id: client_order_id.to_string(),
            strategy_id: None,
            ownership: Some(OrderOwnership {
                transfer: None,
                hedging: hedging.id.clone(),
                long: hedging.long.clone(),
                short: hedging.short.clone(),
                leg: role,
                opening: true,
                scale: hedging.scale,
                base_asset: "LSK".into(),
            }),
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            side,
            position_side,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(100),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: client_order_id.clone(),
        };
        coordinator
            .accounts
            .strategy_positions
            .register(intent, unix_timestamp_ns().unwrap())
            .await;
        let order = SubmitOrder {
            order_type: OrderType::Limit,
            quote_quantity: None,
            venue: leg.venue,
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            side,
            position_side,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(100),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: client_order_id.clone(),
        };
        let token = coordinator
            .accounts
            .begin_order_intent(
                position(leg, position_side, Decimal::ZERO),
                Decimal::ONE,
                order,
                None,
            )
            .await
            .unwrap();
        coordinator
            .accounts
            .acknowledge_order(
                &token,
                &OrderAcknowledgement {
                    venue: leg.venue,
                    market_type: leg.market_type,
                    instrument: leg.instrument.clone(),
                    venue_order_id: "still-open".into(),
                    client_order_id,
                    immediately_filled: Decimal::ZERO,
                },
            )
            .await;
    }

    #[tokio::test(start_paused = true)]
    #[allow(clippy::too_many_lines)]
    async fn manual_close_retires_sub_step_spot_dust_after_rest_proof_without_changing_balance_or_other_card()
     {
        let dust = Decimal::new(551, 10);
        let (record, coordinator, _) = manual_lsk_dust_fixture(
            MarketType::Spot,
            dust,
            Decimal::new(1, 7),
            Some(Decimal::from(10)),
            Some(Decimal::from(10)),
            false,
        )
        .await;
        let mut other = record.clone();
        other.state.hedging.id = "other-card".into();
        other.state.hedging.status = HedgingStatus::Running;
        coordinator.runtime_hedgings.install(other.clone()).await;
        let other_quantity = Decimal::new(1, 7);
        crate::test_support::seed_owned_position(
            &coordinator.accounts,
            &other.state.hedging,
            PositionSide::Long,
            other_quantity,
            Decimal::from(100),
        )
        .await;
        let account = leg_account(&record.state.hedging.long);
        let before = coordinator.accounts.balances(&account).await;
        assert_eq!(before[0].total, Decimal::new(3907, 10));

        assert_eq!(
            coordinator.reduce_card_once(&record).await.unwrap(),
            RepairPass::Release
        );
        let card = coordinator
            .runtime_hedgings
            .card(&record.state.hedging.id)
            .await;
        assert!(card.lock().await.manual_close_reset_at.is_some());
        assert_eq!(
            coordinator
                .runtime_hedgings
                .current(&record.state.hedging.id)
                .await
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::ReduceOnly,
            "the reset must be durable before the card is disabled"
        );
        let events = coordinator
            .accounts
            .strategy_positions
            .pending_events()
            .await;
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    &event.fact,
                    arb_domain::LedgerFact::StrategyPositionReset(reset)
                        if reset.retire_orders && reset.hedging == record.state.hedging.id
                ))
                .count(),
            2
        );
        let restored = crate::StrategyPositions::default();
        for event in &events {
            restored.replay(event).await;
        }
        for (account, order, _) in restored.unresolved_orders().await {
            assert_eq!(
                restored
                    .order_owner(&account, &order)
                    .await
                    .unwrap()
                    .hedging,
                other.state.hedging.id
            );
        }

        assert_eq!(
            coordinator.reduce_card_once(&record).await.unwrap(),
            RepairPass::Release
        );
        assert_eq!(
            coordinator
                .runtime_hedgings
                .current(&record.state.hedging.id)
                .await
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::ReduceOnly
        );
        coordinator
            .accounts
            .strategy_positions
            .persisted(events.len())
            .await;
        assert_eq!(
            coordinator.reduce_card_once(&record).await.unwrap(),
            RepairPass::Finish
        );
        assert_eq!(
            coordinator
                .runtime_hedgings
                .current(&record.state.hedging.id)
                .await
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::Disabled
        );
        assert_eq!(
            coordinator
                .accounts
                .balances(&account)
                .await
                .into_iter()
                .find(|balance| balance.key.asset == "LSK")
                .unwrap()
                .total,
            Decimal::new(3907, 10),
            "retiring card dust must preserve the authoritative exchange balance"
        );
        assert_eq!(
            coordinator
                .accounts
                .strategy_positions
                .position(
                    &other.state.hedging.id,
                    &other.state.hedging.long,
                    EpisodeLeg::Long,
                )
                .await
                .quantity,
            other_quantity
        );
        for (leg, side) in [
            (&record.state.hedging.long, EpisodeLeg::Long),
            (&record.state.hedging.short, EpisodeLeg::Short),
        ] {
            assert!(
                restored
                    .position(&record.state.hedging.id, leg, side)
                    .await
                    .quantity
                    .is_zero()
            );
            assert!(
                coordinator
                    .accounts
                    .strategy_positions
                    .position(&record.state.hedging.id, leg, side)
                    .await
                    .quantity
                    .is_zero()
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn manual_close_dust_requires_spot_quantity_strictly_below_step_and_successful_rest_proof()
     {
        let cases = [
            (
                MarketType::Futures,
                Decimal::new(551, 10),
                Decimal::new(1, 7),
                Some(Decimal::from(10)),
                Some(Decimal::from(10)),
                false,
            ),
            (
                MarketType::Spot,
                Decimal::new(1, 7),
                Decimal::new(1, 7),
                Some(Decimal::from(10)),
                Some(Decimal::from(10)),
                false,
            ),
            (
                MarketType::Spot,
                Decimal::new(2, 7),
                Decimal::new(1, 7),
                Some(Decimal::from(10)),
                Some(Decimal::new(1, 5)),
                false,
            ),
            (
                MarketType::Spot,
                Decimal::new(2, 7),
                Decimal::new(1, 7),
                Some(Decimal::new(1, 7)),
                Some(Decimal::ONE),
                false,
            ),
            (
                MarketType::Spot,
                Decimal::new(551, 10),
                Decimal::new(1, 7),
                Some(Decimal::from(10)),
                Some(Decimal::from(10)),
                true,
            ),
        ];
        for (market, quantity, step, min_quantity, min_notional, rest_fails) in cases {
            let (record, coordinator, _) = manual_lsk_dust_fixture(
                market,
                quantity,
                step,
                min_quantity,
                min_notional,
                rest_fails,
            )
            .await;
            assert_eq!(
                coordinator.reduce_card_once(&record).await.unwrap(),
                RepairPass::Release
            );
            assert!(
                coordinator
                    .runtime_hedgings
                    .card(&record.state.hedging.id)
                    .await
                    .lock()
                    .await
                    .manual_close_reset_at
                    .is_none(),
                "market={market:?}, quantity={quantity}, step={step}, min_quantity={min_quantity:?}, min_notional={min_notional:?}, rest_fails={rest_fails}"
            );
            assert_eq!(
                coordinator
                    .runtime_hedgings
                    .current(&record.state.hedging.id)
                    .await
                    .unwrap()
                    .state
                    .hedging
                    .status,
                HedgingStatus::ReduceOnly
            );
            if rest_fails {
                assert!(
                    coordinator
                        .runtime_hedgings
                        .card(&record.state.hedging.id)
                        .await
                        .lock()
                        .await
                        .execution_error
                        .is_some()
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn manual_close_dust_does_not_retire_an_unresolved_order() {
        let (record, coordinator, _) = manual_lsk_dust_fixture(
            MarketType::Spot,
            Decimal::new(551, 10),
            Decimal::new(1, 7),
            Some(Decimal::from(10)),
            Some(Decimal::from(10)),
            false,
        )
        .await;
        seed_unresolved_opening_order(&coordinator, &record, EpisodeLeg::Long).await;
        tokio::time::advance(Duration::from_secs(5)).await;

        assert_eq!(
            coordinator.reduce_card_once(&record).await.unwrap(),
            RepairPass::Release
        );
        assert!(
            coordinator
                .accounts
                .has_pending_strategy_intents(&record.state.hedging.id)
                .await
        );
        assert!(
            coordinator
                .accounts
                .strategy_positions
                .pending_events()
                .await
                .iter()
                .all(|event| !matches!(
                    &event.fact,
                    arb_domain::LedgerFact::StrategyPositionReset(reset)
                        if reset.retire_orders && reset.hedging == record.state.hedging.id
                ))
        );
        assert!(
            coordinator
                .runtime_hedgings
                .card(&record.state.hedging.id)
                .await
                .lock()
                .await
                .manual_close_reset_at
                .is_none()
        );
    }

    async fn initial_card_pair(coordinator: &RepairCoordinator, record: &HedgingRecord) {
        let hedging = &record.state.hedging;
        let now = unix_timestamp_ns().unwrap();
        let mut decisions = Vec::new();
        let mut ports = Vec::new();
        for (role, leg, side) in [
            (HedgingLegRole::Long, &hedging.long, PositionSide::Long),
            (HedgingLegRole::Short, &hedging.short, PositionSide::Short),
        ] {
            let seed = position(leg, side, Decimal::ZERO);
            coordinator
                .accounts
                .apply_position_frame(seed.clone())
                .await;
            crate::test_support::seed_owned_position(
                &coordinator.accounts,
                &record.state.hedging,
                side,
                Decimal::ZERO,
                Decimal::from(100),
            )
            .await;
            let metadata = coordinator
                .markets
                .instrument(&leg_pair(leg))
                .await
                .unwrap();
            decisions.push(
                plan_leg(LegPlanningInput {
                    role,
                    actual: seed,
                    target_quantity: Decimal::ONE,
                    max_order_quantity: None,
                    slippage_ticks: 5,
                    quote: ExecutionQuote {
                        best_bid: Decimal::from(100),
                        best_ask: Decimal::new(1001, 1),
                        observed_at_ns: now,
                        valid_until_ns: now + 2_000_000_000,
                    },
                    metadata: &metadata,
                    client_order_id: execution_client_order_id().unwrap(),
                    close_only: false,
                    now_ns: now,
                })
                .with_ownership(
                    record,
                    if role == HedgingLegRole::Long {
                        arb_domain::EpisodeLeg::Long
                    } else {
                        arb_domain::EpisodeLeg::Short
                    },
                    &metadata.base_asset,
                ),
            );
            ports.push(
                coordinator
                    .execution
                    .resolve(&leg_account(leg), leg.market_type)
                    .await
                    .unwrap(),
            );
        }
        let mut decisions = decisions.into_iter();
        PositionConvergenceExecutor::new(&coordinator.accounts)
            .execute_pair(
                ExecutionLeg {
                    decision: decisions.next().unwrap(),
                    leverage: None,
                    preparation: ports[0].preparation.as_ref(),
                    execution: ports[0].execution.as_ref(),
                },
                ExecutionLeg {
                    decision: decisions.next().unwrap(),
                    leverage: None,
                    preparation: ports[1].preparation.as_ref(),
                    execution: ports[1].execution.as_ref(),
                },
            )
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn manual_close_uses_terminal_cancel_even_without_a_successful_query() {
        let mut record = repair_record("manual-cancel");
        record.state.hedging.quantity = Decimal::ZERO;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let port = Arc::new(PendingPort {
            allow_cancel: true,
            terminal_on_cancel: true,
            ..PendingPort::default()
        });
        let leg = &record.state.hedging.long;
        install_pending_port(&coordinator, leg, port.clone()).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.submissions.lock().await.len(), 1);
        tokio::time::advance(Duration::from_secs(5)).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.cancellations.lock().await.len(), 1);
        assert!(port.queries.lock().await.is_empty());
        coordinator
            .ticks
            .apply(bbo(leg, unix_timestamp_ns().unwrap()))
            .await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(
            port.submissions.lock().await.len(),
            2,
            "terminal zero-fill cancellation releases the close"
        );
    }

    /// Regression (2026-11-12): the last partial close of a leg was filled, but no newer
    /// position frame covered its intent, so the leg stopped closing until the position moved.
    #[tokio::test(start_paused = true)]
    async fn manual_close_continues_after_confirmed_partial_close_without_new_position_frame() {
        let mut record = repair_record("manual");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let long = Arc::new(CapturingPort {
            unique_venue_ids: true,
            ..CapturingPort::default()
        });
        register_port(
            &coordinator.execution,
            &record.state.hedging.long,
            long.clone(),
        )
        .await;
        initial_card_pair(&coordinator, &record).await;
        let held = Decimal::from(250_u32);
        let mut confirmed = position(&record.state.hedging.long, PositionSide::Long, held);
        confirmed.source_version = Some(2);
        coordinator.accounts.apply_position_frame(confirmed).await;
        crate::test_support::seed_owned_position(
            &coordinator.accounts,
            &record.state.hedging,
            PositionSide::Long,
            held,
            Decimal::from(100),
        )
        .await;
        record.state.hedging.status = HedgingStatus::ReduceOnly;
        record.state.hedging.quantity = Decimal::ZERO;
        coordinator.runtime_hedgings.install(record.clone()).await;
        let before = long.orders.lock().await.len();
        // Book depth (100) is below the position: each pass closes one fully filled slice.
        for _ in 0..3 {
            coordinator
                .ticks
                .apply(bbo(
                    &record.state.hedging.long,
                    unix_timestamp_ns().unwrap(),
                ))
                .await;
            coordinator.scan_once().await.unwrap();
        }
        let orders = long.orders.lock().await;
        let closes = &orders[before..];
        assert_eq!(closes.len(), 3, "confirmed slices must not block the leg");
        assert!(closes.iter().all(|order| order.reduce_only));
        assert_eq!(
            closes.iter().map(|order| order.quantity).sum::<Decimal>(),
            held,
            "ledger-sized slices never exceed the card position"
        );
    }

    #[tokio::test(start_paused = true)]
    #[allow(clippy::too_many_lines)] // One lifecycle: old opening, independent close, late fill and original-order recovery.
    async fn manual_close_ignores_old_opening_and_stopped_then_closes_late_fill_once() {
        let mut record = repair_record("manual");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let long = Arc::new(CapturingPort::default());
        register_port(
            &coordinator.execution,
            &record.state.hedging.long,
            long.clone(),
        )
        .await;
        let short = Arc::new(PendingPort {
            allow_cancel: true,
            ..PendingPort::default()
        });
        install_pending_port(&coordinator, &record.state.hedging.short, short.clone()).await;
        initial_card_pair(&coordinator, &record).await;
        let mut confirmed = position(&record.state.hedging.long, PositionSide::Long, Decimal::ONE);
        confirmed.source_version = Some(2);
        coordinator.accounts.apply_position_frame(confirmed).await;
        crate::test_support::seed_owned_position(
            &coordinator.accounts,
            &record.state.hedging,
            PositionSide::Long,
            Decimal::ONE,
            Decimal::from(100),
        )
        .await;
        record.state.hedging.status = HedgingStatus::ReduceOnly;
        record.state.hedging.quantity = Decimal::ZERO;
        coordinator.runtime_hedgings.install(record.clone()).await;
        coordinator
            .runtime_hedgings
            .card("manual")
            .await
            .lock()
            .await
            .stopped = true;
        coordinator.scan_once().await.unwrap();
        let orders = long.orders.lock().await;
        assert_eq!(orders.len(), 2);
        assert!(orders[1].reduce_only);
        assert_eq!(orders[1].quantity, Decimal::ONE);
        drop(orders);
        assert_eq!(short.submissions.lock().await.len(), 1);
        assert_eq!(
            coordinator.job_count().await,
            0,
            "manual close releases each pass"
        );

        tokio::time::advance(Duration::from_secs(5)).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(short.cancellations.lock().await.len(), 1);
        let h = &record.state.hedging;
        let pending = coordinator
            .accounts
            .pending_orders(
                &leg_account(&h.short),
                h.short.market_type,
                &h.short.instrument,
            )
            .await;
        let opening = &pending[0];
        coordinator
            .accounts
            .confirm_order(
                &opening.token,
                &arb_domain::OrderState {
                    locator: opening.locator.clone(),
                    venue_order_id: Some("late-open".into()),
                    status: arb_domain::OrderStatus::Filled,
                    requested_quantity: Decimal::ONE,
                    filled_quantity: Decimal::ONE,
                    average_fill_price: Some(Decimal::from(100)),
                    source_version: Some(3),
                    observed_at_ns: unix_timestamp_ns().unwrap(),
                },
            )
            .await;
        let mut confirmed = position(&h.short, PositionSide::Short, Decimal::ONE);
        confirmed.source_version = Some(4);
        coordinator.accounts.apply_position_frame(confirmed).await;
        coordinator
            .ticks
            .apply(bbo(&h.short, unix_timestamp_ns().unwrap()))
            .await;
        coordinator.scan_once().await.unwrap();
        let orders = short.submissions.lock().await;
        assert_eq!(orders.len(), 2, "late opening fill must be closed");
        assert!(orders[1].reduce_only);
        let close_id = orders[1].client_order_id.clone();
        drop(orders);
        tokio::time::advance(Duration::from_secs(5)).await;
        coordinator
            .ticks
            .apply(bbo(&h.short, unix_timestamp_ns().unwrap()))
            .await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(
            short.submissions.lock().await.len(),
            2,
            "unknown close is never resent"
        );
        assert!(
            short
                .queries
                .lock()
                .await
                .iter()
                .any(|q| q.client_order_id == close_id)
        );
    }

    #[tokio::test(start_paused = true)]
    #[allow(clippy::too_many_lines)] // One shared-account scenario spanning ownership, locks and delayed reset.
    async fn manual_close_preserves_other_card_and_closes_healthy_leg_without_peer_book() {
        let mut record = repair_record("closing");
        record.state.hedging.quantity = Decimal::ZERO;
        let mut other = repair_record("other");
        other.state.hedging.long = record.state.hedging.long.clone();
        let coordinator = repair_fixture(&[record.clone(), other.clone()]).await;
        let leg = &record.state.hedging.long;
        arb_ports::MarketStoreWriter::reject_instrument_metadata(
            coordinator.markets.as_ref(),
            leg.venue,
            leg.market_type,
            &leg.instrument,
            arb_domain::data_anomaly::DataParseError::missing("ctVal"),
        )
        .await;
        let mut shared = position(
            &record.state.hedging.long,
            PositionSide::Long,
            Decimal::from(4),
        );
        shared.source_version = Some(2);
        coordinator.accounts.apply_position_frame(shared).await;
        assert!(
            coordinator.try_start_job(&other).await.is_some(),
            "simulate an idle overlapping repair lock"
        );
        assert_eq!(
            coordinator
                .accounts
                .strategy_positions
                .position(
                    "closing",
                    &record.state.hedging.long,
                    arb_domain::EpisodeLeg::Long
                )
                .await
                .quantity,
            Decimal::from(2),
            "initial ownership"
        );
        coordinator
            .ticks
            .reset(HashSet::from([market_pair_id(
                record.state.hedging.long.venue,
                record.state.hedging.long.market_type,
                &record.state.hedging.long.instrument,
            )]))
            .await;
        let long = Arc::new(CapturingPort::default());
        register_port(
            &coordinator.execution,
            &record.state.hedging.long,
            long.clone(),
        )
        .await;
        tokio::time::advance(Duration::from_secs(5)).await;
        coordinator
            .ticks
            .apply(bbo(
                &record.state.hedging.long,
                unix_timestamp_ns().unwrap(),
            ))
            .await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(
            long.orders.lock().await.len(),
            1,
            "{:?}",
            coordinator
                .runtime_hedgings
                .card("closing")
                .await
                .lock()
                .await
                .manual_close_status
        );
        assert_eq!(long.orders.lock().await[0].quantity, Decimal::from(2));
        assert_eq!(
            coordinator
                .accounts
                .strategy_positions
                .position(
                    "other",
                    &other.state.hedging.long,
                    arb_domain::EpisodeLeg::Long
                )
                .await
                .quantity,
            Decimal::from(2)
        );
        // Force the wall-clock settlement deadline too (Tokio's paused clock is independent).
        let protected = HashSet::from([record.state.hedging.id.clone()]);
        assert!(
            coordinator
                .accounts
                .strategy_positions
                .settle_cards(unix_timestamp_ns().unwrap() + 5_000_000_000, &protected)
                .await
                .is_empty()
        );
        assert_eq!(
            coordinator
                .accounts
                .strategy_positions
                .position(
                    "closing",
                    &record.state.hedging.short,
                    arb_domain::EpisodeLeg::Short
                )
                .await
                .quantity,
            Decimal::ONE
        );
        tokio::time::advance(Duration::from_secs(5)).await;
        coordinator
            .ticks
            .reset(HashSet::from([
                market_pair_id(
                    record.state.hedging.long.venue,
                    record.state.hedging.long.market_type,
                    &record.state.hedging.long.instrument,
                ),
                market_pair_id(
                    record.state.hedging.short.venue,
                    record.state.hedging.short.market_type,
                    &record.state.hedging.short.instrument,
                ),
            ]))
            .await;
        coordinator
            .ticks
            .apply(bbo(
                &record.state.hedging.short,
                unix_timestamp_ns().unwrap(),
            ))
            .await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(
            coordinator
                .accounts
                .strategy_positions
                .position(
                    "closing",
                    &record.state.hedging.short,
                    arb_domain::EpisodeLeg::Short
                )
                .await
                .quantity,
            Decimal::ZERO
        );
        assert_eq!(
            coordinator
                .accounts
                .strategy_positions
                .position(
                    "other",
                    &other.state.hedging.long,
                    arb_domain::EpisodeLeg::Long
                )
                .await
                .quantity,
            Decimal::from(2)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_order_is_queried_without_retrying_or_changing_identity() {
        let mut record = repair_record("card-retry");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let short = &record.state.hedging.short;
        let port = Arc::new(PendingPort::default());
        install_pending_port(&coordinator, short, port.clone()).await;

        initial_card_pair(&coordinator, &record).await;
        let mut long_fill = position(&record.state.hedging.long, PositionSide::Long, Decimal::ONE);
        long_fill.source_version = Some(2);
        coordinator.accounts.apply_position_frame(long_fill).await;
        assert_eq!(port.submissions.lock().await.len(), 1);
        assert!(
            port.queries.lock().await.is_empty(),
            "submit must not await a query"
        );
        coordinator.scan_once().await.unwrap();
        tokio::time::advance(Duration::from_millis(4700)).await;
        coordinator.scan_once().await.unwrap();
        assert!(port.queries.lock().await.is_empty());
        tokio::time::advance(Duration::from_millis(450)).await;
        coordinator.scan_once().await.unwrap();
        let original = port.submissions.lock().await[0].clone();
        assert_eq!(
            port.queries.lock().await[0].client_order_id,
            original.client_order_id
        );
        assert!(port.queries.lock().await[0].venue_order_id.is_none());
        assert_eq!(port.submissions.lock().await.len(), 1);
        tokio::time::advance(Duration::from_millis(2850)).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.submissions.lock().await.len(), 1);
        tokio::time::advance(Duration::from_secs(8)).await;
        coordinator.scan_once().await.unwrap();
        tokio::time::advance(Duration::from_secs(8)).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.submissions.lock().await.len(), 1);
        let queries = port.queries.lock().await.clone();
        assert!(!queries.is_empty());
        assert!(
            queries
                .iter()
                .all(|query| query.client_order_id == original.client_order_id)
        );
        let pending = coordinator
            .accounts
            .pending_orders(&leg_account(short), short.market_type, &short.instrument)
            .await;
        assert!(!pending[0].resolved);
        assert_eq!(coordinator.job_count().await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn crossex_first_query_and_recheck_use_the_product_delay() {
        let mut record = repair_record("crossex-query-delay");
        record.state.hedging.status = HedgingStatus::Running;
        record.state.hedging.short.venue = Venue::Gate;
        record.state.hedging.short.market_type = MarketType::CrossExFutures;
        let short = &record.state.hedging.short;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let port = Arc::new(PendingPort::default());
        install_pending_port(&coordinator, short, port.clone()).await;
        initial_card_pair(&coordinator, &record).await;
        assert_eq!(port.submissions.lock().await.len(), 1);

        for expected in 0..2 {
            tokio::time::advance(Duration::from_millis(599)).await;
            coordinator.scan_once().await.unwrap();
            assert_eq!(port.queries.lock().await.len(), expected);
            tokio::time::advance(Duration::from_millis(1)).await;
            coordinator.scan_once().await.unwrap();
            assert_eq!(port.queries.lock().await.len(), expected + 1);
        }
        assert_eq!(port.submissions.lock().await.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn card_queries_pending_submit_while_normal_pair_lock_is_still_held() {
        let mut record = repair_record("card-inflight");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let port = Arc::new(PendingPort::default());
        let short = &record.state.hedging.short;
        install_pending_port(&coordinator, short, port.clone()).await;

        let normal_lock = coordinator
            .locks
            .try_acquire(
                "normal",
                pair_lock_key(&record.state.hedging.long),
                pair_lock_key(short),
            )
            .await
            .unwrap();
        initial_card_pair(&coordinator, &record).await;
        tokio::time::advance(CARD_ORDER_CHECK_DELAY).await;
        // Simulate a blocked storage write: original-order queries must remain independent.
        let persistence = coordinator.runtime_hedgings.card_persistence.lock().await;
        tokio::time::timeout(Duration::from_millis(100), coordinator.scan_once())
            .await
            .expect("slow persistence must not delay queries")
            .unwrap();
        drop(persistence);
        assert_eq!(port.queries.lock().await.len(), 1);
        assert_eq!(port.submissions.lock().await.len(), 1);
        assert_eq!(
            coordinator.job_count().await,
            0,
            "readonly confirmation must not steal the normal lock"
        );
        tokio::time::advance(Duration::from_secs(8)).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(
            port.submissions.lock().await.len(),
            1,
            "an unresolved original must not be replaced while the pair lock is held"
        );
        assert!(coordinator.locks.release(&normal_lock).await);
    }

    #[tokio::test(start_paused = true)]
    async fn two_unresolved_legs_remain_pending_without_resubmitting_either_leg() {
        let mut record = repair_record("card-both");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let port = Arc::new(PendingPort::default());
        for leg in [&record.state.hedging.long, &record.state.hedging.short] {
            install_pending_port(&coordinator, leg, port.clone()).await;
        }

        initial_card_pair(&coordinator, &record).await;
        tokio::time::advance(Duration::from_secs(8)).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.submissions.lock().await.len(), 2);
        for leg in [&record.state.hedging.long, &record.state.hedging.short] {
            let pending = coordinator
                .accounts
                .pending_orders(&leg_account(leg), leg.market_type, &leg.instrument)
                .await;
            assert!(!pending[0].resolved);
        }
        tokio::time::advance(Duration::from_secs(30)).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.submissions.lock().await.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn card_fallback_fill_prevents_retry_and_waits_for_position_coverage() {
        let mut record = repair_record("card-confirmed");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let short = &record.state.hedging.short;
        let port = Arc::new(PendingPort {
            fill_on_query: true,
            ..PendingPort::default()
        });
        install_pending_port(&coordinator, short, port.clone()).await;

        initial_card_pair(&coordinator, &record).await;
        tokio::time::advance(CARD_ORDER_CHECK_DELAY).await;
        coordinator.scan_once().await.unwrap();
        let pending = coordinator
            .accounts
            .pending_orders(&leg_account(short), short.market_type, &short.instrument)
            .await;
        assert!(pending[0].resolved);
        tokio::time::advance(Duration::from_secs(8)).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.submissions.lock().await.len(), 1);
        assert_eq!(coordinator.job_count().await, 0);
        for (leg, side) in [
            (&record.state.hedging.long, PositionSide::Long),
            (short, PositionSide::Short),
        ] {
            let mut filled = position(leg, side, Decimal::ONE);
            filled.source_version = Some(2);
            coordinator.accounts.apply_position_frame(filled).await;
        }
        coordinator.scan_once().await.unwrap();
        assert_eq!(coordinator.job_count().await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn original_order_is_queried_after_its_card_runtime_is_removed() {
        let record = repair_record("removed-owner");
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let port = Arc::new(PendingPort::default());
        install_pending_port(&coordinator, &record.state.hedging.short, port.clone()).await;
        initial_card_pair(&coordinator, &record).await;
        let original = port.submissions.lock().await[0].client_order_id.clone();
        coordinator
            .runtime_hedgings
            .remove(&record.state.hedging.id)
            .await;
        tokio::time::advance(CARD_ORDER_CHECK_DELAY).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.queries.lock().await.len(), 1);
        assert_eq!(port.queries.lock().await[0].client_order_id, original);
        assert_eq!(port.submissions.lock().await.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn malformed_original_order_preserves_identity_and_degrades_opening() {
        let mut record = repair_record("malformed-recovery");
        let short = &mut record.state.hedging.short;
        short.venue = Venue::Bybit;
        short.market_type = MarketType::Futures;
        let short = &record.state.hedging.short;
        let account = leg_account(short);
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let snapshot = Arc::new(VerificationSnapshot {
            fail: AtomicBool::new(false),
            balances: vec![],
            positions: vec![],
        });
        install_manual_close_verification_ports(&coordinator, &record, snapshot.clone()).await;
        let supervisor = coordinator
            .execution
            .resolve(&account, short.market_type)
            .await
            .unwrap()
            .supervisor
            .unwrap();
        let mut status = supervisor.subscribe_status();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let supervisor = supervisor.clone();
            let shutdown = shutdown.clone();
            async move { supervisor.run(shutdown).await }
        });
        status
            .wait_for(|status| status.snapshot_revision > 0)
            .await
            .unwrap();

        let port = Arc::new(PendingPort {
            malformed_query: AtomicBool::new(true),
            fill_on_query: true,
            ..PendingPort::default()
        });
        install_pending_port(&coordinator, short, port.clone()).await;
        let ports = coordinator
            .execution
            .resolve(&account, short.market_type)
            .await
            .unwrap()
            .attach_supervisor(supervisor.clone(), status.clone(), Duration::from_secs(60));
        coordinator
            .execution
            .register(account.clone(), short.market_type, ports.clone())
            .await;
        let now = unix_timestamp_ns().unwrap();
        assert!(ports.allows_opening(now, &short.instrument));
        initial_card_pair(&coordinator, &record).await;
        let original = port.submissions.lock().await[0].client_order_id.clone();
        coordinator
            .runtime_hedgings
            .remove(&record.state.hedging.id)
            .await;

        snapshot.fail.store(true, Ordering::SeqCst);
        tokio::time::advance(CARD_ORDER_CHECK_DELAY).await;
        coordinator.scan_once().await.unwrap();
        assert!(!ports.allows_opening(now, &short.instrument));
        assert!(ports.has_initial_positions(&short.instrument));
        let pending = coordinator
            .accounts
            .pending_orders(&account, short.market_type, &short.instrument)
            .await;
        assert!(!pending[0].resolved);
        assert_eq!(pending[0].locator.client_order_id, original);

        port.malformed_query.store(false, Ordering::SeqCst);
        tokio::time::advance(CARD_ORDER_CHECK_DELAY).await;
        coordinator.scan_once().await.unwrap();
        assert!(!ports.allows_opening(now, &short.instrument));
        let pending = coordinator
            .accounts
            .pending_orders(&account, short.market_type, &short.instrument)
            .await;
        assert!(pending[0].resolved);
        let queries = port.queries.lock().await;
        assert_eq!(queries.len(), 2);
        assert_eq!(queries[0], queries[1]);
        assert_eq!(queries[0].client_order_id, original);
        drop(queries);
        assert_eq!(port.submissions.lock().await.len(), 1);

        snapshot.fail.store(false, Ordering::SeqCst);
        supervisor.request_reconcile();
        status
            .wait_for(|status| status.data_anomaly_since.is_none())
            .await
            .unwrap();
        assert!(ports.allows_opening(unix_timestamp_ns().unwrap(), &short.instrument));
        shutdown.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    #[allow(clippy::too_many_lines)] // Exercise both failure stages through the same repair fixture.
    async fn order_data_anomaly_blocks_opening_and_retries_reductions_on_the_next_scan() {
        // Exercise opening preflight, ordinary single-leg reductions, and explicit close.
        for explicit_close in [false, true] {
            let mut record = repair_record("order-data-anomaly");
            if explicit_close {
                record.state.hedging.quantity = Decimal::ZERO;
            }
            let long = &record.state.hedging.long;
            let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
            let snapshot = Arc::new(VerificationSnapshot {
                fail: AtomicBool::new(false),
                balances: vec![],
                positions: vec![position(long, PositionSide::Long, Decimal::from(2))],
            });
            install_manual_close_verification_ports(&coordinator, &record, snapshot.clone()).await;
            let short = &record.state.hedging.short;
            coordinator
                .execution
                .unregister(&leg_account(short), short.market_type)
                .await;
            let account = leg_account(long);
            let supervisor = coordinator
                .execution
                .resolve(&account, long.market_type)
                .await
                .unwrap()
                .supervisor
                .unwrap();
            let mut status = supervisor.subscribe_status();
            let shutdown = CancellationToken::new();
            let task = tokio::spawn({
                let supervisor = supervisor.clone();
                let shutdown = shutdown.clone();
                async move { supervisor.run(shutdown).await }
            });
            status
                .wait_for(|status| status.snapshot_revision > 0)
                .await
                .unwrap();
            let port = Arc::new(PendingPort {
                malformed_prepare: AtomicBool::new(!explicit_close),
                malformed_submit: AtomicBool::new(true),
                ..PendingPort::default()
            });
            install_pending_port(&coordinator, long, port.clone()).await;
            let ports = coordinator
                .execution
                .resolve(&account, long.market_type)
                .await
                .unwrap()
                .attach_supervisor(supervisor.clone(), status.clone(), Duration::from_secs(60));
            coordinator
                .execution
                .register(account.clone(), long.market_type, ports.clone())
                .await;
            let now = unix_timestamp_ns().unwrap();
            assert!(ports.allows_opening(now, &long.instrument));

            snapshot.fail.store(true, Ordering::SeqCst);
            if !explicit_close {
                let preparation = arb_domain::PrepareOrder {
                    order: SubmitOrder {
                        venue: long.venue,
                        market_type: long.market_type,
                        instrument: long.instrument.clone(),
                        side: OrderSide::Buy,
                        position_side: PositionSide::Long,
                        order_type: OrderType::Limit,
                        quantity: Decimal::ONE,
                        quote_quantity: None,
                        limit_price: Decimal::from(100),
                        reduce_only: false,
                        time_in_force: TimeInForce::Ioc,
                        client_order_id: execution_client_order_id().unwrap(),
                    },
                    current_quantity: Decimal::from(2),
                    leverage: None,
                    quantity_step: None,
                    min_quantity: None,
                    min_notional: None,
                };
                assert!(matches!(
                    ports.preparation.prepare_order(&preparation).await,
                    Err(OrderExecutionError::DataParse(_))
                ));
                assert!(!ports.allows_opening(now, &long.instrument));
            }
            coordinator.scan_once().await.unwrap();
            assert!(!ports.allows_opening(now, &long.instrument));
            assert!(ports.has_initial_positions(&long.instrument));
            assert_eq!(
                port.prepare_calls.load(Ordering::SeqCst),
                u64::from(!explicit_close)
            );
            assert_eq!(port.submissions.lock().await.len(), 1);
            assert!(
                !coordinator
                    .runtime_hedgings
                    .card(&record.state.hedging.id)
                    .await
                    .lock()
                    .await
                    .stopped
            );
            assert!(
                coordinator
                    .accounts
                    .pending_orders(&account, long.market_type, &long.instrument)
                    .await
                    .iter()
                    .all(|order| order.resolved)
            );

            port.malformed_submit.store(false, Ordering::SeqCst);
            tokio::time::advance(REPAIR_INTERVAL).await;
            coordinator.scan_once().await.unwrap();
            let submissions = port.submissions.lock().await;
            assert_eq!(submissions.len(), 2);
            assert!(submissions.iter().all(|order| order.reduce_only));
            drop(submissions);
            assert!(port.queries.lock().await.is_empty());
            assert!(!ports.allows_opening(now, &long.instrument));

            snapshot.fail.store(false, Ordering::SeqCst);
            supervisor.request_reconcile();
            status
                .wait_for(|status| status.data_anomaly_since.is_none())
                .await
                .unwrap();
            assert!(ports.allows_opening(unix_timestamp_ns().unwrap(), &long.instrument));
            shutdown.cancel();
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_pending_order_is_queried_without_retry() {
        let mut record = repair_record("card-blocked-pending");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let short = &record.state.hedging.short;
        let port = Arc::new(PendingPort::default());
        install_pending_port(&coordinator, short, port.clone()).await;
        initial_card_pair(&coordinator, &record).await;
        let mut long_fill = position(&record.state.hedging.long, PositionSide::Long, Decimal::ONE);
        long_fill.source_version = Some(2);
        coordinator.accounts.apply_position_frame(long_fill).await;
        port.instrument_execution_block
            .store(true, Ordering::SeqCst);

        assert_eq!(port.submissions.lock().await.len(), 1);
        assert_eq!(port.prepare_calls.load(Ordering::SeqCst), 1);
        coordinator.scan_once().await.unwrap();
        tokio::time::advance(CARD_ORDER_CHECK_DELAY).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.queries.lock().await.len(), 1);
        assert_eq!(port.submissions.lock().await.len(), 1);

        tokio::time::advance(Duration::from_secs(8)).await;
        coordinator.scan_once().await.unwrap();
        assert!(
            !port.queries.lock().await.is_empty(),
            "the blocked pending order remains queryable"
        );
        assert_eq!(
            port.submissions.lock().await.len(),
            1,
            "instrument blocking must prevent the unresolved original from being retried"
        );
        assert_eq!(port.prepare_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn blocked_instrument_skips_normal_repair_submission() {
        let mut record = repair_record("blocked-repair");
        record.state.hedging.status = HedgingStatus::Running;
        record.state.hedging.quantity = Decimal::from(40);
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let long = &record.state.hedging.long;
        let short = &record.state.hedging.short;
        coordinator
            .accounts
            .apply_position_frame(position(long, PositionSide::Long, Decimal::from(40)))
            .await;
        crate::test_support::seed_owned_position(
            &coordinator.accounts,
            &record.state.hedging,
            PositionSide::Long,
            Decimal::from(40),
            Decimal::from(100),
        )
        .await;
        let port = Arc::new(PendingPort::default());
        port.instrument_execution_block
            .store(true, Ordering::SeqCst);
        install_pending_port(&coordinator, short, port.clone()).await;

        coordinator.scan_once().await.unwrap();
        assert!(port.submissions.lock().await.is_empty());
        assert_eq!(port.prepare_calls.load(Ordering::SeqCst), 0);
        assert_eq!(coordinator.job_count().await, 0);
    }

    #[tokio::test]
    async fn position_cycle_running_imbalance_without_batch_is_not_repaired() {
        for strategy in [
            SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            arb_domain::FUTURES_RATIO_STRATEGY_ID,
        ] {
            let mut record = repair_record("running-no-batch");
            record.state.hedging.status = HedgingStatus::Running;
            record.state.hedging.strategy = strategy.into();
            let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
            let long = &record.state.hedging.long;
            let short = &record.state.hedging.short;
            let short_port = Arc::new(CapturingPort::default());
            register_port(&coordinator.execution, short, short_port.clone()).await;

            coordinator.scan_once().await.unwrap();

            assert!(short_port.orders.lock().await.is_empty());
            assert_eq!(coordinator.job_count().await, 0);
            assert!(!coordinator.locks.is_held(&pair_lock_key(long)).await);
            assert!(!coordinator.locks.is_held(&pair_lock_key(short)).await);
        }
    }

    #[tokio::test]
    async fn legacy_running_imbalance_without_batch_cannot_create_orders() {
        for strategy in [
            arb_domain::FIXED_POSITION_STRATEGY_ID,
            arb_domain::SPREAD_GRID_STRATEGY_ID,
            "custom-formula",
        ] {
            let mut record = repair_record("legacy-running-no-batch");
            record.state.hedging.status = HedgingStatus::Running;
            record.state.hedging.strategy = strategy.into();
            let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
            let long = &record.state.hedging.long;
            let long_port = Arc::new(CapturingPort::default());
            register_port(&coordinator.execution, long, long_port.clone()).await;

            coordinator.scan_once().await.unwrap();

            let orders = long_port.orders.lock().await;
            assert!(orders.is_empty());
            assert_eq!(coordinator.job_count().await, 0);
            assert!(!coordinator.locks.is_held(&pair_lock_key(long)).await);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn explicit_close_reduces_confirmed_leg_despite_unknown_peer_opening() {
        let mut record = repair_record("close-pending-peer");
        record.state.hedging.quantity = Decimal::ZERO;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let h = &record.state.hedging;
        let opening = Arc::new(PendingPort::default());
        install_pending_port(&coordinator, &h.short, opening.clone()).await;
        initial_card_pair(&coordinator, &record).await;
        let mut filled = position(&h.long, PositionSide::Long, Decimal::ONE);
        filled.source_version = Some(2);
        coordinator.accounts.apply_position_frame(filled).await;
        crate::test_support::seed_owned_position(
            &coordinator.accounts,
            h,
            PositionSide::Long,
            Decimal::ONE,
            Decimal::from(100),
        )
        .await;
        coordinator
            .runtime_hedgings
            .card(&h.id)
            .await
            .lock()
            .await
            .stopped = true;
        let closing = Arc::new(CapturingPort {
            unique_venue_ids: true,
            ..CapturingPort::default()
        });
        register_port(&coordinator.execution, &h.long, closing.clone()).await;
        coordinator.scan_once().await.unwrap();
        let orders = closing.orders.lock().await;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].quantity, Decimal::ONE);
        assert!(orders[0].reduce_only);
        assert_eq!(orders[0].side, OrderSide::Sell);
        drop(orders);
        coordinator.scan_once().await.unwrap();
        assert_eq!(
            closing.orders.lock().await.len(),
            1,
            "a confirmed close is already in the card ledger and is never duplicated"
        );
        assert_eq!(
            opening.submissions.lock().await.len(),
            1,
            "explicit close never retries the old opening"
        );
    }

    /// Contract (2026-11-12): a close the venue never accepted is settled as a zero fill only
    /// after two consecutive "no such order" answers and an absent live-order listing.
    #[tokio::test(start_paused = true)]
    async fn manual_close_settles_a_close_the_venue_reports_missing_twice() {
        for listed in [false, true] {
            let mut record = repair_record("not-found");
            record.state.hedging.quantity = Decimal::ZERO;
            let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
            let h = &record.state.hedging;
            let port = Arc::new(PendingPort {
                allow_cancel: true,
                not_found_on_query: true,
                lists_submitted: listed,
                ..PendingPort::default()
            });
            install_pending_port(&coordinator, &h.long, port.clone()).await;
            let mut held = position(&h.long, PositionSide::Long, Decimal::ONE);
            held.source_version = Some(2);
            coordinator.accounts.apply_position_frame(held).await;
            crate::test_support::seed_owned_position(
                &coordinator.accounts,
                h,
                PositionSide::Long,
                Decimal::ONE,
                Decimal::from(100),
            )
            .await;
            let mut submitted = Vec::new();
            for _ in 0..4 {
                coordinator
                    .ticks
                    .apply(bbo(&h.long, unix_timestamp_ns().unwrap()))
                    .await;
                coordinator.scan_once().await.unwrap();
                submitted.push(port.submissions.lock().await.len());
                tokio::time::advance(Duration::from_secs(5)).await;
            }
            if listed {
                assert_eq!(submitted, [1, 1, 1, 1], "a listed order is never settled");
            } else {
                // Submit, first "not found", second "not found" settles it, then a new close.
                assert_eq!(submitted, [1, 1, 1, 2]);
            }
        }
    }

    #[tokio::test]
    async fn manual_close_slice_never_strands_a_remainder_below_the_venue_minimum() {
        let mut record = repair_record("tail");
        record.state.hedging.quantity = Decimal::ZERO;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let h = &record.state.hedging;
        let ReferenceData::Instrument(mut instrument) = metadata(&h.long) else {
            unreachable!();
        };
        // Book depth is 100: a 100 slice of 140 would leave 40, below the 100 minimum.
        instrument.min_quantity = Some(Decimal::from(100_u32));
        coordinator
            .markets
            .apply(ReferenceData::Instrument(instrument))
            .await;
        let held = Decimal::from(140_u32);
        let mut confirmed = position(&h.long, PositionSide::Long, held);
        confirmed.source_version = Some(2);
        coordinator.accounts.apply_position_frame(confirmed).await;
        crate::test_support::seed_owned_position(
            &coordinator.accounts,
            h,
            PositionSide::Long,
            held,
            Decimal::from(100),
        )
        .await;
        let closing = Arc::new(CapturingPort::default());
        register_port(&coordinator.execution, &h.long, closing.clone()).await;
        coordinator.scan_once().await.unwrap();
        let orders = closing.orders.lock().await;
        assert_eq!(orders.len(), 1);
        assert!(orders[0].reduce_only);
        assert_eq!(orders[0].quantity, held);
    }

    #[tokio::test]
    async fn rejected_manual_close_does_not_starve_the_other_leg() {
        let mut record = repair_record("rejected-close");
        record.state.hedging.quantity = Decimal::ZERO;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let rejected = Arc::new(CapturingPort {
            reject: true,
            ..Default::default()
        });
        let healthy = Arc::new(CapturingPort::default());
        register_port(
            &coordinator.execution,
            &record.state.hedging.long,
            rejected.clone(),
        )
        .await;
        register_port(
            &coordinator.execution,
            &record.state.hedging.short,
            healthy.clone(),
        )
        .await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(rejected.orders.lock().await.len(), 1);
        let orders = healthy.orders.lock().await;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].side, OrderSide::Buy);
        assert!(orders[0].reduce_only);
        let card = coordinator
            .runtime_hedgings
            .card(&record.state.hedging.id)
            .await;
        assert!(
            card.lock()
                .await
                .execution_error
                .as_ref()
                .unwrap()
                .contains("Margin is insufficient.")
        );
    }

    #[tokio::test]
    async fn small_healthy_reduction_does_not_require_the_peer_product() {
        let record = repair_record("own-step");
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let long = &record.state.hedging.long;
        let short = &record.state.hedging.short;
        let ReferenceData::Instrument(mut instrument) = metadata(long) else {
            unreachable!()
        };
        instrument.quantity_step = Some(Decimal::new(1, 2));
        instrument.min_quantity = Some(Decimal::new(1, 2));
        coordinator
            .markets
            .apply(ReferenceData::Instrument(instrument))
            .await;
        coordinator
            .accounts
            .apply_position_frame(position(long, PositionSide::Long, Decimal::new(101, 2)))
            .await;
        crate::test_support::seed_owned_position(
            &coordinator.accounts,
            &record.state.hedging,
            PositionSide::Long,
            Decimal::new(101, 2),
            Decimal::from(100),
        )
        .await;
        // The peer book is genuinely stale. Its lot step is 1, versus the selected leg's 0.01.
        let stale = unix_timestamp_ns().unwrap() - 3_000_000_000;
        assert!(coordinator.ticks.apply(bbo(short, stale)).await.is_some());
        let long_port = Arc::new(CapturingPort::default());
        register_port(&coordinator.execution, long, long_port.clone()).await;
        coordinator
            .execution
            .unregister(&leg_account(short), short.market_type)
            .await;
        coordinator.scan_once().await.unwrap();
        assert!(coordinator.locks.is_held(&pair_lock_key(long)).await);
        let orders = long_port.orders.lock().await;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].quantity, Decimal::new(1, 2));
        assert_eq!(orders[0].side, OrderSide::Sell);
        assert!(orders[0].reduce_only);
        drop(orders);
        coordinator.scan_once().await.unwrap();
        assert_eq!(
            long_port.orders.lock().await.len(),
            1,
            "pending intent still prevents a duplicate repair"
        );
    }

    #[tokio::test]
    async fn slow_repair_does_not_block_an_independent_pair_in_the_same_round() {
        let first = repair_record("a-slow");
        let second = repair_record("b-fast");
        let coordinator = Arc::new(repair_fixture(&[first.clone(), second.clone()]).await);
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let slow = Arc::new(CapturingPort {
            entered: Some(entered.clone()),
            release: Some(release.clone()),
            ..CapturingPort::default()
        });
        let fast_entered = Arc::new(tokio::sync::Notify::new());
        let fast = Arc::new(CapturingPort {
            entered: Some(fast_entered.clone()),
            ..CapturingPort::default()
        });
        register_port(
            &coordinator.execution,
            &first.state.hedging.long,
            slow.clone(),
        )
        .await;
        register_port(
            &coordinator.execution,
            &second.state.hedging.long,
            fast.clone(),
        )
        .await;
        let scan = tokio::spawn({
            let coordinator = coordinator.clone();
            async move { coordinator.scan_once().await }
        });
        tokio::time::timeout(Duration::from_secs(1), entered.notified())
            .await
            .unwrap();
        let fast_started =
            tokio::time::timeout(Duration::from_secs(1), fast_entered.notified()).await;
        let was_running = !scan.is_finished();
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(1), scan)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(was_running, "the first place future was still blocked");
        assert!(
            fast_started.is_ok(),
            "the independent pair must start before the slow place returns"
        );
        assert_eq!(slow.orders.lock().await.len(), 1);
        assert_eq!(fast.orders.lock().await.len(), 1);
        assert_eq!(
            coordinator.job_count().await,
            2,
            "both locks wait for authority, not only ACKs"
        );
    }

    #[tokio::test]
    async fn selected_leg_dust_does_not_create_a_recurring_repair_job() {
        let long = leg(Venue::Bybit, MarketType::Futures, "BTCUSDT", "bybit-main");
        let short = leg(
            Venue::Binance,
            MarketType::UsdmFutures,
            "BTCUSDT",
            "binance-main",
        );
        let record = HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: "repair-dust".into(),
                    long: long.clone(),
                    short: short.clone(),
                    scale: Decimal::ONE,
                    quantity: Decimal::from(10_u32),
                    status: HedgingStatus::Running,
                    strategy: arb_domain::FIXED_POSITION_STRATEGY_ID.into(),
                    params: Vec::new(),
                    position_ladder: None,
                    created_at_ns: 1,
                },
                display_name: "Repair dust".into(),
                keyword: "repair-dust".into(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings::default(),
        };
        let now_ns = unix_timestamp_ns().unwrap();
        let ticks = Arc::new(TickStore::new());
        ticks
            .reset(HashSet::from([
                market_pair_id(long.venue, long.market_type, &long.instrument),
                market_pair_id(short.venue, short.market_type, &short.instrument),
            ]))
            .await;
        assert!(ticks.apply(bbo(&long, now_ns)).await.is_some());
        assert!(ticks.apply(bbo(&short, now_ns)).await.is_some());
        let markets = Arc::new(MarketStore::new());
        markets
            .reset(HashSet::from([leg_pair(&long), leg_pair(&short)]))
            .await;
        markets.apply(metadata(&long)).await;
        markets.apply(metadata(&short)).await;
        let (fact_sender, _fact_receiver) = mpsc::channel(8);
        let accounts = Arc::new(AccountMirror::new(fact_sender));
        accounts
            .apply_position_frame(position(&long, PositionSide::Long, Decimal::from(10_u32)))
            .await;
        accounts
            .apply_position_frame(position(&short, PositionSide::Short, Decimal::new(95, 1)))
            .await;
        let execution = Arc::new(AccountExecutionRegistry::default());
        register_port(&execution, &long, Arc::new(CapturingPort::default())).await;
        let short_port = Arc::new(CapturingPort::default());
        execution
            .register(
                leg_account(&short),
                short.market_type,
                AccountExecutionPorts {
                    order_latency: Arc::default(),
                    preparation: short_port.clone(),
                    execution: short_port.clone(),
                    recovery: None,
                    supervisor: None,
                    history: None,
                    health: None,
                    managed_instruments: None,
                    opening_balance_policy: OpeningBalancePolicy::CashAvailable,
                },
            )
            .await;
        let locks = Arc::new(PairLockRegistry::new());
        let runtime_hedgings = Arc::new(RuntimeHedgingStore::new());
        runtime_hedgings.install(record).await;
        let (trade_logs, _log_receiver) = test_trade_logs();
        let coordinator = RepairCoordinator::new(
            ticks,
            markets,
            Arc::clone(&accounts),
            execution,
            Arc::clone(&locks),
            runtime_hedgings,
            trade_logs,
            CancellationToken::new(),
        );

        coordinator.scan_once().await.unwrap();

        assert!(short_port.orders.lock().await.is_empty());
        assert_eq!(coordinator.job_count().await, 0);
        assert!(!locks.is_held(&pair_lock_key(&long)).await);
        assert!(!locks.is_held(&pair_lock_key(&short)).await);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Keeps the selected-dust batch and authority facts explicit.
    async fn selected_batch_dust_finishes_without_reversing_direction() {
        let long = leg(Venue::Bitget, MarketType::Futures, "ONGUSDT", "bitget-main");
        let short = leg(Venue::Bybit, MarketType::Futures, "ONGUSDT", "bybit-main");
        let record = HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: "repair-ong-min-notional".into(),
                    long: long.clone(),
                    short: short.clone(),
                    scale: Decimal::ONE,
                    quantity: Decimal::from(90),
                    status: HedgingStatus::Running,
                    strategy: arb_domain::SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                    params: vec![
                        Some(Decimal::from(90)),
                        Some(Decimal::new(2, 2)),
                        Some(Decimal::new(-1, 1)),
                    ],
                    position_ladder: None,
                    created_at_ns: 1,
                },
                display_name: "Repair ONG min notional".into(),
                keyword: "repair-ong-min-notional".into(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings {
                notional: Some(HedgingNotionalExecutionSettings {
                    max_position_notional: Decimal::from(100_u32),
                }),
                ..HedgingExecutionSettings::default()
            },
        };
        let now_ns = unix_timestamp_ns().unwrap();
        let ticks = Arc::new(TickStore::new());
        ticks
            .reset(HashSet::from([
                market_pair_id(long.venue, long.market_type, &long.instrument),
                market_pair_id(short.venue, short.market_type, &short.instrument),
            ]))
            .await;
        for leg in [&long, &short] {
            assert!(
                ticks
                    .apply(bbo_at(
                        leg,
                        now_ns,
                        Decimal::new(11109, 5),
                        Decimal::new(11110, 5),
                    ))
                    .await
                    .is_some()
            );
        }
        let markets = Arc::new(MarketStore::new());
        markets
            .reset(HashSet::from([leg_pair(&long), leg_pair(&short)]))
            .await;
        for leg in [&long, &short] {
            let ReferenceData::Instrument(mut instrument) = metadata(leg) else {
                unreachable!();
            };
            instrument.price_tick = Some(Decimal::new(1, 5));
            instrument.min_notional = Some(Decimal::from(5));
            markets.apply(ReferenceData::Instrument(instrument)).await;
        }
        let (fact_sender, _fact_receiver) = mpsc::channel(8);
        let accounts = Arc::new(AccountMirror::new(fact_sender));
        let mut long_position = position(&long, PositionSide::Long, Decimal::new(8999, 2));
        long_position.source_version = Some(2);
        accounts.apply_position_frame(long_position).await;
        let mut short_position = position(&short, PositionSide::Short, Decimal::from(90));
        short_position.source_version = Some(2);
        accounts.apply_position_frame(short_position).await;
        let execution = Arc::new(AccountExecutionRegistry::default());
        let long_port = Arc::new(CapturingPort::default());
        let short_port = Arc::new(CapturingPort::default());
        register_port(&execution, &long, long_port.clone()).await;
        register_port(&execution, &short, short_port.clone()).await;
        let locks = Arc::new(PairLockRegistry::new());
        let runtime_hedgings = Arc::new(RuntimeHedgingStore::new());
        runtime_hedgings.install(record.clone()).await;
        let (trade_logs, _log_receiver) = test_trade_logs();
        let coordinator = RepairCoordinator::new(
            ticks,
            markets,
            Arc::clone(&accounts),
            execution,
            Arc::clone(&locks),
            Arc::clone(&runtime_hedgings),
            trade_logs,
            CancellationToken::new(),
        );

        coordinator.scan_once().await.unwrap();

        assert!(long_port.orders.lock().await.is_empty());
        assert!(short_port.orders.lock().await.is_empty());
        assert_eq!(coordinator.job_count().await, 0);
        assert!(!locks.is_held(&pair_lock_key(&long)).await);
        assert!(!locks.is_held(&pair_lock_key(&short)).await);
    }

    fn forced_fill(
        record: &HedgingRecord,
        quantity: Decimal,
        identity: &str,
    ) -> arb_domain::TradeFill {
        let leg = &record.state.hedging.long;
        arb_domain::TradeFill {
            account: leg_account(leg),
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            fill_id: identity.into(),
            venue_order_id: format!("exchange-{identity}"),
            client_order_id: None,
            signed_quantity: -quantity,
            price: Decimal::from(90),
            fee_asset: Some("USDT".into()),
            fee: Some(-Decimal::ONE),
            liquidity: arb_domain::LiquidityRole::Taker,
            cause: arb_domain::AccountOrderCause::AutoDeleveraging,
            timestamp_ns: unix_timestamp_ns().unwrap(),
            source: "fixture-forced".into(),
        }
    }

    #[tokio::test]
    async fn manual_close_survives_forced_fill_without_duplicate_compensation() {
        let mut record = repair_record("manual-forced");
        record.state.hedging.quantity = Decimal::ZERO;
        let coordinator = repair_fixture(std::slice::from_ref(&record)).await;
        let port = Arc::new(CapturingPort::default());
        register_port(
            &coordinator.execution,
            &record.state.hedging.short,
            port.clone(),
        )
        .await;
        coordinator
            .accounts
            .forced_closes
            .observe(&forced_fill(&record, Decimal::TWO, "manual-adl"))
            .await;
        coordinator.scan_once().await.unwrap();
        assert!(
            coordinator
                .runtime_hedgings
                .current("manual-forced")
                .await
                .unwrap()
                .state
                .hedging
                .is_manual_close()
        );
        assert_eq!(
            port.orders.lock().await.len(),
            1,
            "the manual reducer owns compensation too"
        );
        assert_eq!(port.orders.lock().await[0].quantity, Decimal::ONE);
    }

    #[tokio::test]
    async fn forced_fill_pauses_card_closes_only_opposite_leg_and_deduplicates_replay() {
        let mut record = repair_record("forced");
        record.state.hedging.status = HedgingStatus::Running;
        let coordinator = repair_fixture(&[record.clone()]).await;
        let port = Arc::new(CapturingPort::default());
        register_port(
            &coordinator.execution,
            &record.state.hedging.short,
            Arc::clone(&port),
        )
        .await;
        let fill = forced_fill(&record, Decimal::TWO, "adl-1");
        coordinator.accounts.forced_closes.observe(&fill).await;
        coordinator.scan_once().await.unwrap();
        let h = &record.state.hedging;
        assert_eq!(
            coordinator
                .runtime_hedgings
                .current(&h.id)
                .await
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::Disabled
        );
        assert!(
            coordinator
                .runtime_hedgings
                .card(&h.id)
                .await
                .lock()
                .await
                .single_leg
        );
        let orders = port.orders.lock().await;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].quantity, Decimal::ONE);
        assert_eq!(orders[0].side, OrderSide::Buy);
        assert!(orders[0].reduce_only);
        assert_eq!(orders[0].order_type, arb_domain::OrderType::Market);
        drop(orders);
        let positions = &coordinator.accounts.strategy_positions;
        assert!(
            positions
                .position(&h.id, &h.long, arb_domain::EpisodeLeg::Long)
                .await
                .quantity
                .is_zero()
        );
        coordinator.accounts.forced_closes.observe(&fill).await;
        coordinator.scan_once().await.unwrap();
        assert_eq!(port.orders.lock().await.len(), 1);
        let replay = crate::StrategyPositions::default();
        for event in positions.pending_events().await {
            assert!(
                event.is_valid(),
                "invalid forced allocation event: {event:?}"
            );
            replay.replay(&event).await;
        }
        assert!(replay.has_forced_fill(&fill).await);
        assert!(
            replay
                .position(&h.id, &h.long, arb_domain::EpisodeLeg::Long)
                .await
                .quantity
                .is_zero()
        );
        assert_eq!(replay.forced_allocations().await.len(), 1);
    }

    #[tokio::test]
    async fn forced_fills_split_shared_exposure_and_reserve_unfilled_target_quantities() {
        let mut a = repair_record("a");
        a.state.hedging.status = HedgingStatus::Running;
        let mut b = repair_record("b");
        b.state.hedging.status = HedgingStatus::Running;
        b.state.hedging.long = a.state.hedging.long.clone();
        let coordinator = repair_fixture(&[a.clone(), b.clone()]).await;
        let fill = forced_fill(&a, Decimal::from(3), "shared-adl");
        coordinator.accounts.forced_closes.observe(&fill).await;
        let (jobs, _) = coordinator
            .accounts
            .forced_closes
            .plan_pending(
                &coordinator.runtime_hedgings,
                &coordinator.accounts.strategy_positions,
                unix_timestamp_ns().unwrap(),
            )
            .await;
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].remaining, Decimal::ONE);
        assert_eq!(jobs[1].remaining, Decimal::new(5, 1));
        let allocation = coordinator
            .accounts
            .strategy_positions
            .forced_allocations()
            .await
            .pop()
            .unwrap();
        assert_eq!(allocation.shares[0].quantity, Decimal::TWO);
        assert_eq!(allocation.shares[1].quantity, Decimal::ONE);
        assert!(allocation.unallocated_quantity.is_zero());
        let next = forced_fill(&b, Decimal::ONE, "shared-adl-next");
        coordinator.accounts.forced_closes.observe(&next).await;
        let (jobs, _) = coordinator
            .accounts
            .forced_closes
            .plan_pending(
                &coordinator.runtime_hedgings,
                &coordinator.accounts.strategy_positions,
                unix_timestamp_ns().unwrap(),
            )
            .await;
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            jobs[0].remaining,
            Decimal::new(5, 1),
            "previous unfilled compensation must remain reserved"
        );
    }

    #[tokio::test]
    async fn liquidation_cleans_other_cards_in_same_product_without_fabricating_their_fills() {
        let a = repair_record("liq-a");
        let mut b = repair_record("liq-b");
        b.state.hedging.long.account_id = a.state.hedging.long.account_id.clone();
        b.state.hedging.long.instrument = "ETHUSDT".into();
        let c = repair_record("liq-other-account");
        let coordinator = repair_fixture(&[a.clone(), b.clone(), c]).await;
        let mut fill = forced_fill(&a, Decimal::ONE, "liquidation");
        fill.cause = arb_domain::AccountOrderCause::Liquidation;
        coordinator.accounts.forced_closes.observe(&fill).await;
        let (jobs, _) = coordinator
            .accounts
            .forced_closes
            .plan_pending(
                &coordinator.runtime_hedgings,
                &coordinator.accounts.strategy_positions,
                unix_timestamp_ns().unwrap(),
            )
            .await;
        assert_eq!(jobs.len(), 2);
        assert!(jobs.iter().all(|job| job.remaining == Decimal::ONE));
        assert!(
            jobs.iter()
                .all(|job| job.record.state.hedging.id != "liq-other-account")
        );
        let allocation = coordinator
            .accounts
            .strategy_positions
            .forced_allocations()
            .await
            .pop()
            .unwrap();
        assert_eq!(allocation.shares.len(), 1);
        assert_eq!(allocation.shares[0].ownership.hedging, a.state.hedging.id);
        assert_eq!(
            coordinator
                .accounts
                .strategy_positions
                .position(
                    &b.state.hedging.id,
                    &b.state.hedging.long,
                    arb_domain::EpisodeLeg::Long
                )
                .await
                .quantity,
            Decimal::TWO
        );
    }
}
