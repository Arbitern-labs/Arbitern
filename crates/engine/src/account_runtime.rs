//! 管理独立的账户产品 Supervisor、聚合状态和账户事实投影。
//! 注册时等待元数据，经注入的工厂初始化产品，首份快照就绪后才注册执行路由。
//! 停机先等待产品退出，再排空事实队列。产品选择和交易所协议由装配层和 Adapter 负责。

use crate::{
    AccountExecutionPorts, AccountExecutionRegistry, AccountMirror, AccountRuntimeStatus,
    AccountSupervisor, EpisodeProjector, ExchangeEventHub, LedgerService,
};
use anyhow::{Context, Result, ensure};
use arb_domain::{AccountFact, AccountInstrument, AccountWalletProfile, MarketType, Venue};
use arb_ports::{
    AccountPipelineFactory, AccountRuntimePorts, PersistencePort,
    account_repository::{NewAccount, RuntimeAccount},
};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::Arc,
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    sync::{RwLock, mpsc},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

// 事实队列满时让生产方背压，避免账户事件在内存中无限堆积；退出时会先排空。
const ACCOUNT_FACT_QUEUE_CAPACITY: usize = 1_024;
// 常规账户产品每 30 秒做一次 REST 全量对账；Hyperliquid 关键账户状态是 5 秒。
const DEFAULT_ACCOUNT_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(30);
const HYPERLIQUID_ACCOUNT_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(5);
const ACCOUNT_PRODUCT_RETRY_SECONDS: [u64; 6] = [1, 2, 4, 8, 16, 30];
// 衍生品账户必须等本产品的交易规则进入 MarketStore，避免用不完整的请求启动。
const MARKET_METADATA_POLL_INTERVAL: Duration = Duration::from_millis(100);
// MarketStore 的受管范围来自动态策略/监控；产品请求是静态快照，因此范围变化后重建。
const ACCOUNT_SCOPE_POLL_INTERVAL: Duration = Duration::from_secs(1);

fn account_snapshot_interval(venue: Venue, _market_type: MarketType) -> Duration {
    match venue {
        Venue::Hyperliquid => HYPERLIQUID_ACCOUNT_SNAPSHOT_INTERVAL,
        _ => DEFAULT_ACCOUNT_SNAPSHOT_INTERVAL,
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountRuntimePhase {
    /// 该产品需要的交易规则尚未准备好，运行时暂不创建交易所 Adapter。
    WaitingForMarketMetadata,
    /// Adapter 已创建，正在等待初始账户快照；此时镜像尚未被完整校准。
    Starting,
    /// 初始快照已成功，私有事件流和周期性 REST 对账均已由 Supervisor 托管。
    Running,
    /// 运行时因显式停止、取消或 Supervisor 生命周期结束而结束。
    Stopped,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub struct AccountRuntimeView {
    /// 一个逻辑账户的聚合状态；内部错误字段只供状态文案使用，不暴露给 API。
    pub phase: AccountRuntimePhase,
    /// 该账户所有产品运行时中已完成快照的最高 revision。
    pub snapshot_revision: u64,
    /// 各产品私有流尝试连接的累计次数。
    pub stream_attempts: u64,
    /// 各产品私有流接收并写入镜像的累计事件数。
    pub stream_events: u64,
    /// 最近一次成功快照的 RFC3339 时间。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_snapshot_at: Option<String>,
    /// 最近一次接收私有事件的 RFC3339 时间。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event_received_at: Option<String>,
    /// 各产品的展开状态，按产品类型排序后返回。
    pub markets: Vec<AccountMarketRuntimeView>,
    /// 最近的产品 Adapter/执行能力初始化错误只留在内存中，用于生成脱敏状态文案。
    #[serde(skip_serializing)]
    pub last_initialization_error: Option<String>,
    /// 最近的快照错误只留在内存中，用于生成脱敏状态文案。
    #[serde(skip_serializing)]
    pub last_snapshot_error: Option<String>,
    /// 最近的私有流错误只留在内存中，用于生成脱敏状态文案。
    #[serde(skip_serializing)]
    pub last_stream_error: Option<String>,
}

impl AccountRuntimeView {
    /// 第一个同步降级产品的状态说明；全部产品正常时返回 `None`。
    #[must_use]
    pub fn degraded_message(&self) -> Option<&str> {
        self.markets
            .iter()
            .find(|market| market.degraded)
            .map(|market| market.status_message.as_str())
    }

    /// 创建尚未开始等待市场元数据的初始视图。
    const fn waiting() -> Self {
        Self {
            phase: AccountRuntimePhase::WaitingForMarketMetadata,
            snapshot_revision: 0,
            stream_attempts: 0,
            stream_events: 0,
            last_snapshot_at: None,
            last_event_received_at: None,
            markets: Vec::new(),
            last_initialization_error: None,
            last_snapshot_error: None,
            last_stream_error: None,
        }
    }

    /// 创建已被装配、但还没有进入 Supervisor 的产品视图。
    const fn starting() -> Self {
        Self {
            phase: AccountRuntimePhase::Starting,
            snapshot_revision: 0,
            stream_attempts: 0,
            stream_events: 0,
            last_snapshot_at: None,
            last_event_received_at: None,
            markets: Vec::new(),
            last_initialization_error: None,
            last_snapshot_error: None,
            last_stream_error: None,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub struct AccountMarketRuntimeView {
    /// 单一 `Venue + MarketType` 管线的可观测状态，供逻辑账户聚合视图展开。
    pub market_type: MarketType,
    /// 产品管线当前阶段；聚合账户可能同时处于另一个阶段。
    pub phase: AccountRuntimePhase,
    /// 面向控制面的稳定中文说明；不承诺暴露 Adapter 原始错误。
    pub status_message: String,
    /// 管线仍在重试但最近一次 REST 快照失败：账户镜像停在上次成功快照，不能当作“已同步”展示。
    pub degraded: bool,
    pub snapshot_revision: u64,
    pub stream_attempts: u64,
    pub stream_events: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_snapshot_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event_received_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
pub struct AccountRuntimeSummary {
    /// 已登记的逻辑账户数。
    pub total: usize,
    /// 至少一个产品管线已完成初始快照的账户数。
    pub running: usize,
    /// 尚在等待元数据或初始快照的账户数。
    pub waiting: usize,
    /// 没有可运行产品或已停止的账户数。
    pub stopped: usize,
}

/// 一个逻辑账户对应的全部产品运行时；管理器本身只保存生命周期句柄。
struct RuntimeEntry {
    markets: Vec<MarketRuntimeEntry>,
}

/// 产品级生命周期句柄。取消令牌和任务句柄必须成对持有，停止时先取消再 join。
struct MarketRuntimeEntry {
    market_type: MarketType,
    status: Arc<RwLock<AccountRuntimeView>>,
    shutdown: CancellationToken,
    task: Option<JoinHandle<()>>,
}

pub struct AccountRuntimeManager {
    /// 管理账户级 fan-out，不持有交易所协议状态；协议状态由各产品 Adapter 自己拥有。
    factory: Arc<dyn AccountPipelineFactory>,
    mirror: Arc<AccountMirror>,
    execution: Arc<AccountExecutionRegistry>,
    shutdown: CancellationToken,
    runtimes: RwLock<HashMap<String, RuntimeEntry>>,
    /// 启动时 Venue 发现失败的脱敏原因；账户仍保留在库中。
    discovery_failures: RwLock<HashMap<String, String>>,
}

impl AccountRuntimeManager {
    /// 创建空管理器；真正的产品运行时只在 `register` 时按账户配置启动。
    fn new(
        factory: Arc<dyn AccountPipelineFactory>,
        mirror: Arc<AccountMirror>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            factory,
            mirror,
            execution: Arc::new(AccountExecutionRegistry::default()),
            shutdown,
            runtimes: RwLock::new(HashMap::new()),
            discovery_failures: RwLock::new(HashMap::new()),
        }
    }

    /// # Errors
    /// Returns an error when this account already has a registered runtime.
    pub async fn register(
        &self,
        store_account_id: String,
        account: NewAccount,
        wallet_profile: AccountWalletProfile,
    ) -> Result<()> {
        // 已持久化的账户能力使账户进入 Ready；先清掉旧失败，再把所有权交给运行时表。
        self.discovery_failures
            .write()
            .await
            .remove(&store_account_id);
        if !account_runtime_registration_needed(account.disabled, &account.enabled_markets) {
            // 只保存发现能力、尚未明确启用产品的账户没有账户运行时，也不参与同步健康聚合。
            return Ok(());
        }
        // 写锁覆盖“检查并插入”以及任务句柄登记，防止并发保存同一账户时重复启动。
        let mut runtimes = self.runtimes.write().await;
        ensure!(
            !runtimes.contains_key(&store_account_id),
            "account runtime already exists"
        );
        let mut market_runtimes = Vec::new();
        for market_type in account.enabled_markets.iter().copied() {
            // 每个产品使用 child token，停止单个账户时不会误取消其他账户。
            let status = Arc::new(RwLock::new(AccountRuntimeView::starting()));
            let route_shutdown = self.shutdown.child_token();
            let task = tokio::spawn(run_account_runtime(
                store_account_id.clone(),
                account.route_with_profile(market_type, wallet_profile),
                Arc::clone(&self.factory),
                Arc::clone(&self.mirror),
                Arc::clone(&self.execution),
                Arc::clone(&status),
                route_shutdown.clone(),
            ));
            market_runtimes.push(MarketRuntimeEntry {
                market_type,
                status,
                shutdown: route_shutdown,
                task: Some(task),
            });
        }
        runtimes.insert(
            store_account_id,
            RuntimeEntry {
                markets: market_runtimes,
            },
        );
        Ok(())
    }

    pub async fn record_discovery_failure(&self, store_account_id: String, reason: String) {
        self.discovery_failures
            .write()
            .await
            .insert(store_account_id, reason);
    }

    pub async fn discovery_failure(&self, store_account_id: &str) -> Option<String> {
        self.discovery_failures
            .read()
            .await
            .get(store_account_id)
            .cloned()
    }

    pub async fn status(&self, store_account_id: &str) -> Option<AccountRuntimeView> {
        // 只在持有管理器读锁时复制轻量句柄；实际状态读取在锁外完成，避免等待某条管线阻塞注册。
        let statuses = self
            .runtimes
            .read()
            .await
            .get(store_account_id)
            .map(|entry| {
                entry
                    .markets
                    .iter()
                    .map(|market| (market.market_type, Arc::clone(&market.status)))
                    .collect::<Vec<_>>()
            })?;
        Some(aggregate_status(statuses).await)
    }

    /// # Errors
    /// Returns an error if the requested account lifecycle operation fails.
    pub async fn replace(
        &self,
        store_account_id: String,
        account: NewAccount,
        wallet_profile: AccountWalletProfile,
    ) -> Result<()> {
        // 替换是先停后建的串行生命周期，保证旧私有流已退出后才使用同一账户的新配置。
        self.stop(&store_account_id).await?;
        self.register(store_account_id, account, wallet_profile)
            .await
    }

    /// # Errors
    /// Returns an error if a product task panicked.
    pub async fn stop(&self, store_account_id: &str) -> Result<()> {
        self.discovery_failures
            .write()
            .await
            .remove(store_account_id);
        let Some(mut entry) = self.runtimes.write().await.remove(store_account_id) else {
            return Ok(());
        };
        // 先广播取消，再等待所有产品任务结束；这样 Adapter 能完成自己的断线清理。
        for market in &entry.markets {
            market.shutdown.cancel();
        }
        for task in entry
            .markets
            .iter_mut()
            .filter_map(|market| market.task.take())
        {
            task.await.context("account runtime task panicked")?;
        }
        Ok(())
    }

    pub async fn summary(&self) -> AccountRuntimeSummary {
        // 聚合阶段按逻辑账户计数，而不是按产品计数；一个账户只要有一条产品管线运行即为 running。
        let ids = self
            .runtimes
            .read()
            .await
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let mut summary = AccountRuntimeSummary {
            total: ids.len(),
            running: 0,
            waiting: 0,
            stopped: 0,
        };
        for id in ids {
            let Some(status) = self.status(&id).await else {
                continue;
            };
            match status.phase {
                AccountRuntimePhase::Running => summary.running += 1,
                AccountRuntimePhase::WaitingForMarketMetadata | AccountRuntimePhase::Starting => {
                    summary.waiting += 1;
                }
                AccountRuntimePhase::Stopped => summary.stopped += 1,
            }
        }
        summary
    }

    #[must_use]
    pub fn execution_registry(&self) -> Arc<AccountExecutionRegistry> {
        Arc::clone(&self.execution)
    }

    async fn join(&self) -> Result<()> {
        // 进程退出时等待已经注册的任务；父取消令牌由上层负责触发。
        let tasks = self
            .runtimes
            .write()
            .await
            .values_mut()
            .flat_map(|entry| entry.markets.iter_mut())
            .filter_map(|market| market.task.take())
            .collect::<Vec<_>>();
        for task in tasks {
            task.await.context("account runtime task panicked")?;
        }
        Ok(())
    }
}

fn account_runtime_registration_needed(disabled: bool, enabled_markets: &[MarketType]) -> bool {
    !disabled && !enabled_markets.is_empty()
}

pub struct AccountRuntimeSystem {
    /// 账户管线管理器与事实账本消费者的共同生命周期。
    manager: Arc<AccountRuntimeManager>,
    ledger_shutdown: CancellationToken,
    ledger_task: JoinHandle<Result<()>>,
}

impl AccountRuntimeSystem {
    #[must_use]
    pub fn start(
        factory: Arc<dyn AccountPipelineFactory>,
        persistence: Arc<dyn PersistencePort>,
        episode_projector: Arc<EpisodeProjector>,
        exchange_events: Arc<ExchangeEventHub>,
        shutdown: CancellationToken,
    ) -> Self {
        // Mirror 只负责接收账户事件；账本消费者独立运行，避免 REST/WS 任务直接持久化。
        let (fact_sender, fact_receiver) = mpsc::channel(ACCOUNT_FACT_QUEUE_CAPACITY);
        let mirror = Arc::new(
            AccountMirror::new(fact_sender)
                .with_strategy_positions(episode_projector.strategy_positions()),
        );
        let projection_mirror = Arc::clone(&mirror);
        let manager = Arc::new(AccountRuntimeManager::new(
            factory,
            mirror,
            shutdown.clone(),
        ));
        let ledger_shutdown = CancellationToken::new();
        let ledger = LedgerService::new(persistence);
        let consumer_shutdown = ledger_shutdown.clone();
        let fatal_shutdown = shutdown;
        let ledger_task = tokio::spawn(async move {
            let result = run_account_fact_projection(
                ledger,
                episode_projector,
                exchange_events,
                projection_mirror,
                fact_receiver,
                consumer_shutdown,
            )
            .await;
            if let Err(error) = &result {
                // 事实消费者停摆会使账户状态失去持久化保证，因此提升为系统级 shutdown。
                tracing::error!(%error, "account fact ledger stopped unexpectedly");
                fatal_shutdown.cancel();
            }
            result
        });
        Self {
            manager,
            ledger_shutdown,
            ledger_task,
        }
    }

    #[must_use]
    pub fn manager(&self) -> Arc<AccountRuntimeManager> {
        Arc::clone(&self.manager)
    }

    #[must_use]
    pub fn mirror(&self) -> Arc<AccountMirror> {
        Arc::clone(&self.manager.mirror)
    }

    /// # Errors
    /// Returns an error if a product task panicked or the fact consumer failed.
    pub async fn join(self) -> Result<()> {
        // 上层已触发全局取消后，这里先等待私有流退出，再取消消费者让其排空入队事实。
        self.manager.join().await?;
        self.ledger_shutdown.cancel();
        self.ledger_task
            .await
            .context("account ledger task panicked")??;
        Ok(())
    }
}

async fn run_account_fact_projection(
    ledger: LedgerService,
    episode_projector: Arc<EpisodeProjector>,
    exchange_events: Arc<ExchangeEventHub>,
    mirror: Arc<AccountMirror>,
    mut receiver: mpsc::Receiver<AccountFact>,
    shutdown: CancellationToken,
) -> Result<()> {
    // 正常路径逐条消费；收到取消后关闭 receiver 并 drain，保证已接收事实不因退出丢失。
    let mut flush = tokio::time::interval(Duration::from_millis(150));
    loop {
        flush_ownership(&ledger, &episode_projector, &mirror).await?;
        let ready = mirror.strategy_positions.ready_fills().await;
        for fill in &ready {
            persist_and_project(&ledger, &episode_projector, AccountFact::Fill(fill.clone()))
                .await?;
        }
        mirror.strategy_positions.projected_fills(ready.len()).await;
        let fact = tokio::select! {
            _ = flush.tick() => continue,
            () = shutdown.cancelled() => {
                receiver.close();
                while let Some(fact) = receiver.recv().await {
                    flush_ownership(&ledger, &episode_projector, &mirror).await?;
                    persist_and_project_isolated(
                        &ledger,
                        &episode_projector,
                        &exchange_events,
                        &mirror,
                        fact,
                    )
                    .await;
                }
                flush_ownership(&ledger, &episode_projector, &mirror).await?;
                let ready = mirror.strategy_positions.ready_fills().await;
                for fill in &ready {
                    persist_and_project(&ledger, &episode_projector, AccountFact::Fill(fill.clone())).await?;
                }
                mirror.strategy_positions.projected_fills(ready.len()).await;
                return Ok(());
            }
            fact = receiver.recv() => fact,
        };
        let Some(fact) = fact else {
            return Ok(());
        };
        flush_ownership(&ledger, &episode_projector, &mirror).await?;
        persist_and_project_isolated(&ledger, &episode_projector, &exchange_events, &mirror, fact)
            .await;
    }
}

async fn flush_ownership(
    ledger: &LedgerService,
    projector: &EpisodeProjector,
    mirror: &AccountMirror,
) -> Result<()> {
    let events = mirror.strategy_positions.pending_events().await;
    for event in &events {
        ledger.record(event.clone()).await?;
        if let arb_domain::LedgerFact::ForcedFillAllocation(allocation) = &event.fact {
            projector
                .observe_forced_allocation(allocation, event.occurred_at_ns)
                .await?;
        }
        if let arb_domain::LedgerFact::StrategyPositionReset(reset) = &event.fact {
            projector
                .observe_accounting_reset(&reset.hedging, event.occurred_at_ns)
                .await?;
        }
    }
    mirror.strategy_positions.persisted(events.len()).await;
    Ok(())
}

async fn persist_and_project_isolated(
    ledger: &LedgerService,
    episode_projector: &EpisodeProjector,
    exchange_events: &ExchangeEventHub,
    mirror: &AccountMirror,
    fact: AccountFact,
) {
    // arbitern publishes every private fill to its global FillHub even when Guardian cannot assign or
    // fold it into an Episode. Keep that live stream independent from durable projection success.
    if let AccountFact::Fill(fill) = &fact {
        exchange_events.publish_fill(fill.clone()).await;
    }
    let wake_account = match &fact {
        AccountFact::Fill(fill) => Some(fill.account.clone()),
        AccountFact::Order(_) | AccountFact::Funding(_) => None,
    };
    match persist_and_project(ledger, episode_projector, fact).await {
        Ok(()) => {
            if let Some(account) = wake_account {
                // 审计完成后发布账户事实；独立扫描器消费内存中的异常成交与冻结补偿命令。
                mirror.notify_authoritative_fact(&account).await;
            }
        }
        Err(error) => {
            // arbitern Guardian isolates failures per private fill: one malformed/unassignable fact must not
            // tear down the account fact stream or unrelated account products.
            tracing::error!(%error, "account fact persistence or episode projection failed; continuing");
        }
    }
}

async fn persist_and_project(
    ledger: &LedgerService,
    episode_projector: &EpisodeProjector,
    fact: AccountFact,
) -> Result<()> {
    // 账本是事实的权威落点：只有持久化成功后才允许 Episode 投影观察该事实。
    let observed_at_ns = match &fact {
        AccountFact::Order(value) => value.observed_at_ns,
        AccountFact::Fill(value) => value.timestamp_ns,
        AccountFact::Funding(value) => value.timestamp_ns,
    };
    ledger
        .persist_account_fact(fact.clone(), observed_at_ns)
        .await?;
    if let AccountFact::Funding(funding) = &fact {
        episode_projector
            .strategy_positions()
            .allocate_funding(ledger, funding, observed_at_ns)
            .await?;
    }
    // Duplicate raw fills still repair a missing Episode projection idempotently.
    episode_projector.observe(&fact, observed_at_ns).await?;
    Ok(())
}

async fn run_account_runtime(
    store_account_id: String,
    account: RuntimeAccount,
    factory: Arc<dyn AccountPipelineFactory>,
    mirror: Arc<AccountMirror>,
    execution_registry: Arc<AccountExecutionRegistry>,
    status: Arc<RwLock<AccountRuntimeView>>,
    shutdown: CancellationToken,
) {
    // 每轮依次等待产品元数据、构造静态账户请求、检查同一受管范围的执行模式，再启动
    // Supervisor 并等首次快照注册执行端口。初始化期间范围变化立即取消旧检查并重建；运行
    // 期间先取消并 join 旧 Supervisor 后重建。全局取消传播到当前初始化/子 Supervisor，
    // 后者退出时注销路由；账户级校验/模式读取失败不发布路由，逐合约执行许可由 Port 保留。
    loop {
        status.write().await.phase = AccountRuntimePhase::WaitingForMarketMetadata;
        if !wait_for_market_metadata(factory.as_ref(), &account, &shutdown).await {
            status.write().await.phase = AccountRuntimePhase::Stopped;
            return;
        }
        status.write().await.phase = AccountRuntimePhase::Starting;
        let Some(runtime) = retry_account_product_initialization(
            &store_account_id,
            account.market_type,
            "account_runtime",
            &status,
            &shutdown,
            &ACCOUNT_PRODUCT_RETRY_SECONDS.map(Duration::from_secs),
            || factory.build_runtime(&account),
        )
        .await
        else {
            status.write().await.phase = AccountRuntimePhase::Stopped;
            return;
        };
        let current_instruments = runtime.request.instruments.clone();
        let instrument_names = current_instruments
            .iter()
            .map(|instrument| instrument.key.instrument.clone())
            .collect::<Vec<_>>();
        let managed_instruments = instrument_names.iter().cloned().collect::<HashSet<_>>();
        let execution_retry_delays = ACCOUNT_PRODUCT_RETRY_SECONDS.map(Duration::from_secs);
        let execution = tokio::select! {
            execution = retry_account_product_initialization(
                &store_account_id,
                account.market_type,
                "execution_product",
                &status,
                &shutdown,
                &execution_retry_delays,
                || factory.build_trading_execution(&account, &instrument_names),
            ) => execution,
            () = wait_for_instrument_scope_change(&store_account_id, factory.as_ref(), &account, &current_instruments) => continue,
        };
        let Some(execution) = execution else {
            status.write().await.phase = AccountRuntimePhase::Stopped;
            return;
        };
        let execution = execution.map(|ports| {
            AccountExecutionPorts::for_account(ports, &account)
                .with_managed_instruments(managed_instruments)
        });
        let supervisor_shutdown = shutdown.child_token();
        let supervisor = run_supervisor(SupervisorInput {
            store_account_id: store_account_id.clone(),
            market_type: account.market_type,
            runtime,
            execution,
            execution_registry: Arc::clone(&execution_registry),
            mirror: Arc::clone(&mirror),
            status: Arc::clone(&status),
            shutdown: supervisor_shutdown.clone(),
        });
        tokio::pin!(supervisor);
        let restart = tokio::select! {
            () = shutdown.cancelled() => false,
            () = &mut supervisor => return,
            () = wait_for_instrument_scope_change(&store_account_id, factory.as_ref(), &account, &current_instruments) => true,
        };
        supervisor_shutdown.cancel();
        supervisor.await;
        if !restart {
            status.write().await.phase = AccountRuntimePhase::Stopped;
            return;
        }
        tracing::info!(
            account_id = %store_account_id,
            market_type = account.market_type.as_str(),
            "account instrument scope changed; rebuilding product runtime"
        );
    }
}

// One scope watcher is shared by initialization and the live supervisor; its parent owns and
// drops this future on shutdown or a phase change, so it cannot leave a background task behind.
async fn wait_for_instrument_scope_change(
    store_account_id: &str,
    factory: &dyn AccountPipelineFactory,
    account: &RuntimeAccount,
    current: &[AccountInstrument],
) {
    loop {
        tokio::time::sleep(ACCOUNT_SCOPE_POLL_INTERVAL).await;
        match factory.runtime_instruments(account).await {
            Ok(instruments) if instruments != current => return,
            Ok(_) => {}
            Err(error) => tracing::warn!(
                account_id = %store_account_id,
                market_type = account.market_type.as_str(),
                %error,
                "account instrument scope refresh failed; keeping current runtime"
            ),
        }
    }
}

async fn wait_for_market_metadata(
    factory: &dyn AccountPipelineFactory,
    account: &RuntimeAccount,
    shutdown: &CancellationToken,
) -> bool {
    // 仅轮询本产品的就绪条件；取消优先于下一次轮询，避免停止时留下后台任务。
    loop {
        if factory.market_metadata_ready(account).await {
            return true;
        }
        tokio::select! {
            () = shutdown.cancelled() => return false,
            () = tokio::time::sleep(MARKET_METADATA_POLL_INTERVAL) => {}
        }
    }
}

async fn retry_account_product_initialization<T, F, Fut>(
    store_account_id: &str,
    market_type: MarketType,
    stage: &'static str,
    status: &RwLock<AccountRuntimeView>,
    shutdown: &CancellationToken,
    retry_delays: &[Duration],
    mut initialize: F,
) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, arb_ports::AccountDataError>>,
{
    debug_assert!(!retry_delays.is_empty());
    let mut retry_index = 0usize;
    loop {
        if shutdown.is_cancelled() {
            return None;
        }
        let result = tokio::select! {
            biased;
            () = shutdown.cancelled() => return None,
            result = initialize() => result,
        };
        match result {
            Ok(product) => {
                let mut view = status.write().await;
                view.phase = AccountRuntimePhase::Starting;
                view.last_initialization_error = None;
                return Some(product);
            }
            Err(error) => {
                let reason = error.to_string();
                let delay = retry_delays[retry_index];
                retry_index = (retry_index + 1).min(retry_delays.len() - 1);
                {
                    let mut view = status.write().await;
                    view.phase = AccountRuntimePhase::Starting;
                    view.last_initialization_error = Some(reason.clone());
                }
                tracing::warn!(
                    account_id = %store_account_id,
                    market_type = market_type.as_str(),
                    stage,
                    retry_after_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    reason = %account_runtime_error(&reason),
                    "account product initialization failed; retrying"
                );
                tokio::select! {
                    () = shutdown.cancelled() => return None,
                    () = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}

async fn aggregate_status(
    statuses: Vec<(MarketType, Arc<RwLock<AccountRuntimeView>>)>,
) -> AccountRuntimeView {
    if statuses.is_empty() {
        // disabled 账户没有产品任务，统一呈现为 stopped 而不是虚假的 waiting。
        let mut disabled = AccountRuntimeView::waiting();
        disabled.phase = AccountRuntimePhase::Stopped;
        return disabled;
    }
    let mut aggregate = AccountRuntimeView::waiting();
    let mut phases = Vec::with_capacity(statuses.len());
    for (market_type, status) in statuses {
        let status = status.read().await.clone();
        phases.push(status.phase);
        aggregate.snapshot_revision = aggregate.snapshot_revision.max(status.snapshot_revision);
        aggregate.stream_attempts += status.stream_attempts;
        aggregate.stream_events += status.stream_events;
        aggregate.last_snapshot_at =
            latest_timestamp(aggregate.last_snapshot_at, status.last_snapshot_at.clone());
        aggregate.last_event_received_at = latest_timestamp(
            aggregate.last_event_received_at,
            status.last_event_received_at.clone(),
        );
        aggregate.markets.push(AccountMarketRuntimeView {
            market_type,
            phase: status.phase,
            status_message: market_runtime_message(&status),
            degraded: status.phase == AccountRuntimePhase::Running
                && status.last_snapshot_error.is_some(),
            snapshot_revision: status.snapshot_revision,
            stream_attempts: status.stream_attempts,
            stream_events: status.stream_events,
            last_snapshot_at: status.last_snapshot_at,
            last_event_received_at: status.last_event_received_at,
        });
    }
    aggregate
        .markets
        .sort_by_key(|market| market.market_type.as_str());
    // 聚合优先级体现“部分可用”：Running > Starting > Stopped > Waiting。
    // 因而衍生品等待元数据不会掩盖同一逻辑账户中已经运行的 Spot 管线。
    aggregate.phase = if phases.contains(&AccountRuntimePhase::Running) {
        AccountRuntimePhase::Running
    } else if phases.contains(&AccountRuntimePhase::Starting) {
        AccountRuntimePhase::Starting
    } else if phases.contains(&AccountRuntimePhase::Stopped) {
        AccountRuntimePhase::Stopped
    } else {
        AccountRuntimePhase::WaitingForMarketMetadata
    };
    aggregate
}

fn market_runtime_message(status: &AccountRuntimeView) -> String {
    // API 只返回可操作的阶段文案；原始错误仅用于这里归一化和脱敏，不进入序列化视图。
    match status.phase {
        AccountRuntimePhase::WaitingForMarketMetadata => {
            "该衍生品市场尚无受管币对的交易规则；添加对应市场的监控后会自动启动账户同步。".into()
        }
        AccountRuntimePhase::Starting if status.last_initialization_error.is_some() => format!(
            "账户产品初始化正在重试：{}",
            account_runtime_error(
                status
                    .last_initialization_error
                    .as_deref()
                    .unwrap_or_default()
            )
        ),
        AccountRuntimePhase::Starting if status.last_snapshot_error.is_some() => format!(
            "初始账户快照正在重试：{}",
            account_runtime_error(status.last_snapshot_error.as_deref().unwrap_or_default())
        ),
        AccountRuntimePhase::Starting => "正在建立初始账户快照和私有数据流。".into(),
        AccountRuntimePhase::Running
            if status.last_snapshot_error.is_some() && status.last_stream_error.is_some() =>
        {
            format!(
                "REST 账户快照和私有数据流都在失败，账户数据停在上次成功快照，系统正在重试：{}",
                account_runtime_error(status.last_snapshot_error.as_deref().unwrap_or_default())
            )
        }
        AccountRuntimePhase::Running if status.last_snapshot_error.is_some() => {
            format!(
                "私有数据流仍在运行；REST 快照最近失败并会重试：{}",
                account_runtime_error(status.last_snapshot_error.as_deref().unwrap_or_default())
            )
        }
        AccountRuntimePhase::Running if status.last_stream_error.is_some() => {
            "REST 账户快照正常，私有数据流正在重连。".into()
        }
        AccountRuntimePhase::Running => "账户快照与私有数据流正在同步。".into(),
        AccountRuntimePhase::Stopped if status.last_initialization_error.is_some() => {
            format!(
                "账户产品初始化已停止：{}",
                account_runtime_error(
                    status
                        .last_initialization_error
                        .as_deref()
                        .unwrap_or_default()
                )
            )
        }
        AccountRuntimePhase::Stopped if status.last_snapshot_error.is_some() => {
            format!(
                "初始账户快照失败：{}",
                account_runtime_error(status.last_snapshot_error.as_deref().unwrap_or_default())
            )
        }
        AccountRuntimePhase::Stopped => "账户同步已停止。".into(),
    }
}

#[must_use]
pub fn account_runtime_error(error: &str) -> String {
    // 交易所常见错误先映射为用户可执行的检查项，其余错误截断并清理控制字符。
    let lower = error.to_ascii_lowercase();
    if error.contains("10002") || lower.contains("recv_window") {
        return "请求时间戳超出交易所接收窗口，请同步本机系统时间。".into();
    }
    if error.contains("-2008") {
        return "Binance 无法识别当前 API Key（-2008）；该 Key ID 已失效、环境不匹配或填写的不是 arbitern 正在使用的同一把 Key，尚未进入 IP 白名单和产品权限检查。".into();
    }
    if error.contains("-2015") {
        return "Binance 拒绝了当前产品接口（-2015）；请检查该 API Key 的产品权限和当前出口 IP 白名单。".into();
    }
    if error.contains("-1003") {
        return "Binance 因请求频率过高暂时封禁了当前出口 IP（-1003）；请等待交易所返回的封禁时间结束后再重试。".into();
    }
    if error.contains("10005") {
        return "Bybit 拒绝了当前产品权限（10005）；请检查 API Key 的 Contract/Derivatives/Spot 权限。".into();
    }
    redact_runtime_secrets(error)
        .chars()
        .filter(|character| !character.is_control())
        .take(180)
        .collect()
}

fn redact_runtime_secrets(error: &str) -> String {
    // Adapter 错误可能包含签名 URL；运行日志和 API 文案都不得回显密钥或签名值。
    let mut sanitized = error.to_owned();
    for parameter in ["signature", "api_key", "apikey", "secret", "passphrase"] {
        let mut search_from = 0;
        loop {
            let lower = sanitized.to_ascii_lowercase();
            let needle = format!("{parameter}=");
            let Some(offset) = lower[search_from..].find(&needle) else {
                break;
            };
            let index = search_from + offset;
            let value_start = index + needle.len();
            let value_end = sanitized[value_start..]
                .find(['&', ')', ' ', '\t', '\r', '\n'])
                .map_or(sanitized.len(), |offset| value_start + offset);
            sanitized.replace_range(value_start..value_end, "[REDACTED]");
            search_from = value_start + "[REDACTED]".len();
        }
    }
    sanitized
}

fn latest_timestamp(left: Option<String>, right: Option<String>) -> Option<String> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

struct SupervisorInput {
    store_account_id: String,
    market_type: MarketType,
    runtime: AccountRuntimePorts,
    execution: Option<AccountExecutionPorts>,
    execution_registry: Arc<AccountExecutionRegistry>,
    mirror: Arc<AccountMirror>,
    status: Arc<RwLock<AccountRuntimeView>>,
    shutdown: CancellationToken,
}

async fn run_supervisor(input: SupervisorInput) {
    // Supervisor 同时驱动初始/周期快照和私有流；本层只订阅 watch 状态并投影为 API 视图。
    let account = input.runtime.request.account.clone();
    let snapshot_interval = account_snapshot_interval(account.venue, input.market_type);
    let supervisor = Arc::new(AccountSupervisor::new(
        input.runtime.request,
        input.runtime.ports.snapshot,
        input.runtime.ports.stream,
        Arc::clone(&input.mirror),
        snapshot_interval,
    ));
    let mut supervisor_status = supervisor.subscribe_status();
    let execution = input.execution.map(|ports| {
        ports.attach_supervisor(
            Arc::clone(&supervisor),
            supervisor.subscribe_status(),
            snapshot_interval,
        )
    });
    let run = supervisor.run(input.shutdown);
    tokio::pin!(run);
    let mut execution_registered = false;
    loop {
        tokio::select! {
            result = &mut run => {
                let latest = supervisor_status.borrow().clone();
                apply_supervisor_status(&input.status, &latest).await;
                input.status.write().await.phase = AccountRuntimePhase::Stopped;
                // run 返回意味着该产品生命周期已结束，成功取消和异常退出都不再重启本任务。
                if let Err(error) = result {
                    tracing::warn!(account_id = %input.store_account_id, %error, "account runtime stopped");
                }
                if execution_registered {
                    input.execution_registry.unregister(&account, input.market_type).await;
                }
                // Both producers have ended: discard risk presentation metadata before a future
                // rebind can reuse this account/product. Positions and Intent semantics stay intact.
                input.mirror.invalidate_risk_metrics(&account, input.market_type).await;
                return;
            }
            changed = supervisor_status.changed() => {
                if changed.is_err() {
                    continue;
                }
                let latest = supervisor_status.borrow_and_update().clone();
                apply_supervisor_status(&input.status, &latest).await;
                if !execution_registered && latest.running && latest.snapshot_revision > 0
                    && let Some(execution) = execution.clone()
                {
                    input.execution_registry
                        .register(account.clone(), input.market_type, execution)
                        .await;
                    execution_registered = true;
                }
            }
        }
    }
}

async fn apply_supervisor_status(
    target: &RwLock<AccountRuntimeView>,
    source: &AccountRuntimeStatus,
) {
    // 这里刻意只复制稳定的健康指标，避免把交易所 Adapter 类型或协议细节泄露到控制面。
    let mut target = target.write().await;
    target.last_initialization_error = None;
    target.phase = if source.running && source.snapshot_revision > 0 {
        AccountRuntimePhase::Running
    } else {
        AccountRuntimePhase::Starting
    };
    target.snapshot_revision = source.snapshot_revision;
    target.stream_attempts = source.stream_attempts;
    target.stream_events = source.stream_events;
    target.last_snapshot_at = source.last_snapshot_at_ns.and_then(format_timestamp);
    target.last_event_received_at = source.last_event_received_at_ns.and_then(format_timestamp);
    target
        .last_snapshot_error
        .clone_from(&source.last_snapshot_error);
    target
        .last_stream_error
        .clone_from(&source.last_stream_error);
}

fn format_timestamp(timestamp_ns: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(timestamp_ns))
        .ok()?
        .format(&Rfc3339)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::AccountScope;
    use arb_ports::{AccountDataError, OrderExecutionError};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct EmptyInstrumentScope;

    #[async_trait::async_trait]
    impl AccountPipelineFactory for EmptyInstrumentScope {
        async fn market_metadata_ready(&self, _: &RuntimeAccount) -> bool {
            unreachable!()
        }

        async fn build_runtime(
            &self,
            _: &RuntimeAccount,
        ) -> Result<AccountRuntimePorts, AccountDataError> {
            unreachable!()
        }

        async fn runtime_instruments(
            &self,
            _: &RuntimeAccount,
        ) -> Result<Vec<AccountInstrument>, AccountDataError> {
            Ok(Vec::new())
        }

        async fn build_trading_execution(
            &self,
            _: &RuntimeAccount,
            _: &[String],
        ) -> Result<Option<arb_ports::venue_module::ExecutionPorts>, AccountDataError> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn projects_supervisor_health_without_exposing_adapter_details() {
        let target = RwLock::new(AccountRuntimeView::waiting());
        apply_supervisor_status(
            &target,
            &AccountRuntimeStatus {
                account: AccountScope {
                    venue: Venue::Binance,
                    account_id: "main".into(),
                },
                running: true,
                snapshot_revision: 2,
                stream_attempts: 3,
                stream_events: 4,
                last_snapshot_at_ns: Some(0),
                last_event_received_at_ns: None,
                last_snapshot_error: None,
                last_stream_error: Some("disconnected".into()),
            },
        )
        .await;

        let projected = target.read().await;
        assert_eq!(projected.phase, AccountRuntimePhase::Running);
        assert_eq!(projected.snapshot_revision, 2);
        assert_eq!(projected.stream_attempts, 3);
        assert_eq!(projected.stream_events, 4);
        assert_eq!(
            projected.last_snapshot_at.as_deref(),
            Some("1970-01-01T00:00:00Z")
        );
        assert_eq!(projected.last_stream_error.as_deref(), Some("disconnected"));
    }

    #[tokio::test]
    async fn remains_starting_until_the_initial_snapshot_completes() {
        let target = RwLock::new(AccountRuntimeView::waiting());
        apply_supervisor_status(
            &target,
            &AccountRuntimeStatus {
                account: AccountScope {
                    venue: Venue::Binance,
                    account_id: "main".into(),
                },
                running: true,
                snapshot_revision: 0,
                stream_attempts: 0,
                stream_events: 0,
                last_snapshot_at_ns: None,
                last_event_received_at_ns: None,
                last_snapshot_error: None,
                last_stream_error: None,
            },
        )
        .await;

        assert_eq!(target.read().await.phase, AccountRuntimePhase::Starting);
    }

    #[test]
    fn snapshot_interval_matches_arbitern_reconcile_cadence() {
        assert_eq!(
            account_snapshot_interval(Venue::Binance, MarketType::UsdmFutures),
            Duration::from_secs(30)
        );
        assert_eq!(
            account_snapshot_interval(Venue::Hyperliquid, MarketType::Futures),
            Duration::from_secs(5)
        );
    }

    #[tokio::test]
    async fn retries_account_product_initialization_until_it_succeeds() {
        let attempts = AtomicUsize::new(0);
        let status = RwLock::new(AccountRuntimeView::starting());
        let shutdown = CancellationToken::new();
        let product = retry_account_product_initialization(
            "account-1",
            MarketType::Stock,
            "execution_product",
            &status,
            &shutdown,
            &[Duration::ZERO],
            || {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt < 2 {
                        Err(AccountDataError::Transport(
                            "temporary response failure".into(),
                        ))
                    } else {
                        Ok("ready")
                    }
                }
            },
        )
        .await;

        assert_eq!(product, Some("ready"));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        let status = status.read().await;
        assert_eq!(status.phase, AccountRuntimePhase::Starting);
        assert!(status.last_initialization_error.is_none());
    }

    #[tokio::test]
    async fn initialization_retry_stays_starting_until_shutdown() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let status = Arc::new(RwLock::new(AccountRuntimeView::starting()));
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let attempts = Arc::clone(&attempts);
            let status = Arc::clone(&status);
            let shutdown = shutdown.clone();
            async move {
                retry_account_product_initialization(
                    "account-1",
                    MarketType::Futures,
                    "execution_product",
                    &status,
                    &shutdown,
                    &[Duration::from_secs(60)],
                    || {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        async {
                            Err::<(), _>(AccountDataError::InvalidRequest(
                                OrderExecutionError::require_hedge_mode(
                                    false,
                                    Venue::Bybit,
                                    "BTCUSDT",
                                )
                                .unwrap_err()
                                .to_string(),
                            ))
                        }
                    },
                )
                .await
            }
        });

        while attempts.load(Ordering::SeqCst) == 0
            || status.read().await.last_initialization_error.is_none()
        {
            tokio::task::yield_now().await;
        }
        {
            let view = status.read().await;
            assert_eq!(view.phase, AccountRuntimePhase::Starting);
            assert!(market_runtime_message(&view).contains("双向持仓"));
            assert!(market_runtime_message(&view).contains("BTCUSDT"));
        }
        shutdown.cancel();
        assert_eq!(task.await.unwrap(), None);
    }

    #[tokio::test]
    async fn shutdown_cancels_an_inflight_product_mode_check() {
        let status = RwLock::new(AccountRuntimeView::starting());
        let shutdown = CancellationToken::new();
        let started = tokio::sync::Notify::new();
        let retry_delays = [Duration::from_secs(60)];
        let initialize = retry_account_product_initialization(
            "account-1",
            MarketType::Futures,
            "execution_product",
            &status,
            &shutdown,
            &retry_delays,
            || async {
                started.notify_one();
                std::future::pending::<Result<(), AccountDataError>>().await
            },
        );
        let cancel = async {
            started.notified().await;
            shutdown.cancel();
        };
        let (product, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(initialize, cancel)
        })
        .await
        .expect("shutdown must not await the HTTP timeout");
        assert!(product.is_none());
        assert_eq!(status.read().await.phase, AccountRuntimePhase::Starting);
    }

    #[tokio::test]
    async fn removed_instrument_wakes_the_scope_watcher_during_initialization() {
        let account = RuntimeAccount {
            venue: Venue::Bybit,
            market_type: MarketType::Futures,
            account_id: "test".into(),
            wallet_profile: AccountWalletProfile::Standard,
            secrets: arb_ports::account_repository::AccountSecrets {
                api_key: "test".into(),
                api_secret: "test".into(),
                passphrase: None,
                futures_api_key: None,
                futures_api_secret: None,
            },
        };
        let old_scope = [AccountInstrument {
            key: arb_domain::AccountInstrumentKey {
                market_type: MarketType::Futures,
                instrument: "BTCUSDT".into(),
            },
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
        }];
        tokio::time::timeout(
            Duration::from_secs(3),
            wait_for_instrument_scope_change("test", &EmptyInstrumentScope, &account, &old_scope),
        )
        .await
        .expect("removing an unsupported contract must cancel the obsolete mode check");
    }

    #[test]
    fn binance_invalid_key_id_is_not_reported_as_a_product_permission_failure() {
        assert_eq!(
            account_runtime_error(
                "account endpoint rejected request (status 400, code -2008): Invalid Api-Key ID."
            ),
            "Binance 无法识别当前 API Key（-2008）；该 Key ID 已失效、环境不匹配或填写的不是 arbitern 正在使用的同一把 Key，尚未进入 IP 白名单和产品权限检查。"
        );
    }

    #[test]
    fn runtime_errors_redact_signed_url_credentials() {
        let error = "request failed for url (https://example.test/path?timestamp=1&signature=abc123&apiKey=key456&passphrase=secret-value)";
        let sanitized = account_runtime_error(error);
        assert!(!sanitized.contains("abc123"));
        assert!(!sanitized.contains("key456"));
        assert!(!sanitized.contains("secret-value"));
        assert!(sanitized.contains("signature=[REDACTED]"));
        assert!(sanitized.contains("apiKey=[REDACTED]"));
    }

    #[tokio::test]
    async fn aggregates_product_runtimes_as_one_logical_account() {
        let running = Arc::new(RwLock::new(AccountRuntimeView {
            phase: AccountRuntimePhase::Running,
            snapshot_revision: 2,
            stream_attempts: 1,
            stream_events: 4,
            last_snapshot_at: Some("2026-08-19T00:00:00Z".into()),
            last_event_received_at: None,
            markets: Vec::new(),
            last_initialization_error: None,
            last_snapshot_error: None,
            last_stream_error: None,
        }));
        let waiting = Arc::new(RwLock::new(AccountRuntimeView::waiting()));
        let view = aggregate_status(vec![
            (MarketType::Spot, running),
            (MarketType::UsdmFutures, waiting),
        ])
        .await;
        assert_eq!(view.phase, AccountRuntimePhase::Running);
        assert_eq!(view.snapshot_revision, 2);
        assert_eq!(view.stream_events, 4);
        assert_eq!(view.markets.len(), 2);
        assert_eq!(
            view.markets[0].status_message,
            "账户快照与私有数据流正在同步。"
        );
        assert_eq!(
            view.markets[1].status_message,
            "该衍生品市场尚无受管币对的交易规则；添加对应市场的监控后会自动启动账户同步。"
        );
    }

    #[tokio::test]
    async fn running_market_with_failing_snapshot_is_reported_as_degraded() {
        let failing = Arc::new(RwLock::new(AccountRuntimeView {
            phase: AccountRuntimePhase::Running,
            last_snapshot_error: Some(
                "account endpoint rejected request (status 401, code -2015): Invalid API-key"
                    .into(),
            ),
            last_stream_error: Some("private stream authentication failed".into()),
            ..AccountRuntimeView::waiting()
        }));
        let healthy = Arc::new(RwLock::new(AccountRuntimeView {
            phase: AccountRuntimePhase::Running,
            ..AccountRuntimeView::waiting()
        }));
        let view = aggregate_status(vec![
            (MarketType::Spot, healthy),
            (MarketType::UsdmFutures, failing),
        ])
        .await;
        assert_eq!(view.phase, AccountRuntimePhase::Running);
        assert!(!view.markets[0].degraded);
        assert!(view.markets[1].degraded);
        let message = view.degraded_message().expect("degraded market message");
        assert!(message.contains("-2015"), "{message}");
    }

    #[test]
    fn discovery_only_accounts_do_not_create_or_block_account_runtimes() {
        assert!(!account_runtime_registration_needed(false, &[]));
        assert!(!account_runtime_registration_needed(
            true,
            &[MarketType::Spot]
        ));
        assert!(account_runtime_registration_needed(
            false,
            &[MarketType::Spot]
        ));
    }
}
