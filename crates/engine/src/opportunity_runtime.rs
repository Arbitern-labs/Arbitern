//! 动态机会监控的持久化恢复、订阅协调、Worker 生命周期和关闭流程。HTTP 协议与页面 DTO 不属于本模块。

use crate::{
    MarketChangeHub, PairCatalogStore, PairStrategySpec, PairStrategyState, PairStrategyWorker,
    TickStore, unix_timestamp_ns,
};
use arb_domain::{
    MarketType, PairCatalogEntry, PairDefinition, PairDefinitionKind, PairDefinitionLeg, PairId,
    Venue,
};
use arb_ports::{ControlStateError, ControlStatePort, SubscriptionCoordinator};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    sync::{Mutex, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct RegisteredBboMarket {
    pub venue: Venue,
    pub market_type: MarketType,
    pub instrument: String,
    pub pair_id: PairId,
}

pub struct OpportunityRequest {
    pub first: PairDefinitionLeg,
    pub second: PairDefinitionLeg,
    pub key_spread_threshold_bps: Option<Decimal>,
    pub regression_ratio: Option<Decimal>,
}

/// Observes each monitor for the lifetime of its state stream.
#[async_trait]
pub trait OpportunityObserver: Send + Sync {
    async fn observe(
        &self,
        definition: PairDefinition,
        state: watch::Receiver<PairStrategyState>,
        shutdown: CancellationToken,
    );
    async fn remove(&self, id: &str);
}

#[derive(Debug, thiserror::Error)]
pub enum OpportunityError {
    #[error("opportunity legs refer to the same market")]
    DuplicateLeg,
    #[error("configured opportunity is immutable")]
    ConfiguredImmutable,
    #[error("opportunity not found")]
    NotFound,
    #[error("opportunity already deleted")]
    AlreadyDeleted,
    #[error("saved opportunity {0} conflicts with startup configuration")]
    Exists(String),
    #[error("market is missing from the catalog")]
    UnknownMarket,
    #[error("first market has no watch")]
    FirstMarketNotReady,
    #[error("second market has no watch")]
    SecondMarketNotReady,
    #[error("{0}")]
    SubscriptionFailed(String),
    #[error("invalid opportunity: {0:?}")]
    Invalid(Option<String>),
    #[error("legacy pair strategy is disabled")]
    LegacyDisabled,
    #[error(transparent)]
    State(#[from] ControlStateError),
    #[error(transparent)]
    Internal(anyhow::Error),
}

/// 动态监控/策略的运行时编排器。持久化定义是事实来源，tasks 只保存每个定义的
/// Worker 与状态观察任务的句柄；订阅由统一协调器管理。
pub struct OpportunityRuntime {
    observer: Arc<dyn OpportunityObserver>,
    tick_store: Arc<TickStore>,
    market_changes: Arc<MarketChangeHub>,
    pair_catalog: Arc<PairCatalogStore>,
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    opportunity_ids: Mutex<HashSet<String>>,
    next_monitor_id: AtomicU64,
    tasks: Mutex<HashMap<String, RunningOpportunityTasks>>,
    initial_opportunity_id: Option<String>,
    fixed_strategy_shutdown: CancellationToken,
    control_state: Arc<dyn ControlStatePort>,
    shutdown: CancellationToken,
}

struct RunningOpportunityTasks {
    shutdown: CancellationToken,
    worker: JoinHandle<()>,
    observation: JoinHandle<()>,
}

impl RunningOpportunityTasks {
    async fn stop(self) {
        // 先取消子 token，再等待两个任务退出；不 detach 动态 Worker，保证删除/关停后
        // 不会继续发布迟到状态。
        self.shutdown.cancel();
        let _ = self.worker.await;
        let _ = self.observation.await;
    }

    async fn join(self) {
        let _ = self.worker.await;
        let _ = self.observation.await;
    }
}

impl OpportunityRuntime {
    /// Configures the runtime with its state stores, observer and shared shutdown signal.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        observer: Arc<dyn OpportunityObserver>,
        tick_store: Arc<TickStore>,
        market_changes: Arc<MarketChangeHub>,
        pair_catalog: Arc<PairCatalogStore>,
        subscriptions: Arc<dyn SubscriptionCoordinator>,
        initial_opportunity_id: Option<String>,
        fixed_strategy_shutdown: CancellationToken,
        control_state: Arc<dyn ControlStatePort>,
        shutdown: CancellationToken,
    ) -> Self {
        let opportunity_ids = initial_opportunity_id.iter().cloned().collect();
        Self {
            observer,
            tick_store,
            market_changes,
            pair_catalog,
            subscriptions,
            opportunity_ids: Mutex::new(opportunity_ids),
            next_monitor_id: AtomicU64::new(1),
            tasks: Mutex::new(HashMap::new()),
            initial_opportunity_id,
            fixed_strategy_shutdown,
            control_state,
            shutdown,
        }
    }

    pub async fn is_running(&self, id: &str) -> bool {
        self.tasks.lock().await.contains_key(id)
    }

    pub async fn running_count(&self) -> usize {
        self.tasks.lock().await.len()
    }

    #[must_use]
    pub fn fixed_monitor_is_cancelled(&self) -> bool {
        self.fixed_strategy_shutdown.is_cancelled()
    }

    /// Creates and starts a persisted monitor from two catalog markets.
    ///
    /// # Errors
    /// Returns validation, subscription, persistence or startup errors.
    pub async fn create(
        &self,
        request: OpportunityRequest,
    ) -> Result<PairDefinition, OpportunityError> {
        // 新建监控必须来自当前可搜索目录；定义写入成功后才启动 worker。恢复已有定义时
        // 则以持久化 identity 为准，不能因为目录首刷尚未完成或单次响应遗漏而阻断启动。
        let first = self.resolve_leg(&request.first).await?;
        let second = self.resolve_leg(&request.second).await?;
        if first.pair_id == second.pair_id {
            return Err(OpportunityError::DuplicateLeg);
        }
        let opportunity_id = self.reserve_opportunity_id().await;
        let definition = build_pair_definition(
            &opportunity_id,
            &first,
            &second,
            request.key_spread_threshold_bps,
            request.regression_ratio,
        )?;
        self.control_state
            .insert_pair_definition(definition.clone())
            .await
            .map_err(|error| OpportunityError::Internal(anyhow::anyhow!(error.to_string())))?;
        self.start_definition(&definition).await?;
        Ok(definition)
    }

    /// Updates a dynamic monitor while preserving its identity and creation time.
    ///
    /// # Errors
    /// Returns validation or persistence errors, or startup and rollback failures.
    pub async fn update(
        &self,
        id: &str,
        request: OpportunityRequest,
    ) -> Result<PairDefinition, OpportunityError> {
        // 启动配置监控由独立固定 Worker 拥有，不能在运行期转换成动态定义；普通监控则
        // 先验证新两腿，再持久化同 ID 定义，最后切换任务。启动失败时恢复旧定义/任务。
        if self.initial_opportunity_id.as_deref() == Some(id) {
            return Err(OpportunityError::ConfiguredImmutable);
        }
        let existing = self
            .control_state
            .list_pair_definitions()
            .await
            .map_err(|error| OpportunityError::Internal(anyhow::anyhow!(error.to_string())))?
            .into_iter()
            .find(|definition| {
                definition.id == id && definition.kind == PairDefinitionKind::Opportunity
            })
            .ok_or(OpportunityError::NotFound)?;

        let first = self.resolve_leg(&request.first).await?;
        let second = self.resolve_leg(&request.second).await?;
        if first.pair_id == second.pair_id {
            return Err(OpportunityError::DuplicateLeg);
        }
        let mut replacement = build_pair_definition(
            id,
            &first,
            &second,
            request.key_spread_threshold_bps,
            request.regression_ratio,
        )?;
        replacement.created_at_ns = existing.created_at_ns;
        self.control_state
            .update_pair_definition(replacement.clone())
            .await?;

        let tasks = self.tasks.lock().await.remove(id);
        if let Some(tasks) = tasks {
            tasks.stop().await;
        }
        self.observer.remove(id).await;
        if let Err(start_error) = self.start_definition(&replacement).await {
            self.control_state
                .update_pair_definition(existing.clone())
                .await
                .map_err(|rollback_error| {
                    OpportunityError::Internal(anyhow::anyhow!(
                        "monitor {id} failed to start and persistence rollback failed: {rollback_error}"
                    ))
                })?;
            self.start_definition(&existing)
                .await
                .map_err(|rollback_error| {
                    OpportunityError::Internal(anyhow::anyhow!(
                        "monitor {id} failed to start and runtime rollback failed: {rollback_error}"
                    ))
                })?;
            return Err(start_error);
        }

        Ok(replacement)
    }

    /// Restores monitor definitions and applies persisted deletion markers.
    ///
    /// # Errors
    /// Returns errors reading or retiring definitions, or starting a restored monitor.
    pub async fn restore(&self) -> Result<(), OpportunityError> {
        // tombstone 先加入 ID 保留集合，阻止已删除的启动监控复活和新 ID 重用；恢复的
        // 每条定义都独立启动，单条失败直接返回错误，避免静默显示不完整策略集合。
        let deleted_ids = self
            .control_state
            .list_deleted_pair_definition_ids()
            .await
            .map_err(|error| OpportunityError::Internal(anyhow::anyhow!(error.to_string())))?;
        {
            let mut ids = self.opportunity_ids.lock().await;
            ids.extend(deleted_ids.iter().cloned());
        }
        if let Some(initial_opportunity_id) = &self.initial_opportunity_id
            && deleted_ids.contains(initial_opportunity_id)
        {
            self.fixed_strategy_shutdown.cancel();
            self.observer.remove(initial_opportunity_id).await;
        }
        let definitions = self
            .control_state
            .list_pair_definitions()
            .await
            .map_err(|error| OpportunityError::Internal(anyhow::anyhow!(error.to_string())))?;
        for definition in definitions {
            if definition.kind == PairDefinitionKind::Strategy {
                // 升级时明确停用旧的 PairTarget/entry-exit 定义，退役
                // 第三套策略模型；交易策略只通过 Formula Strategy + Hedging 恢复。
                self.control_state
                    .delete_pair_definition(
                        &definition.id,
                        unix_timestamp_ns().map_err(OpportunityError::Internal)?,
                    )
                    .await?;
                tracing::info!(
                    definition = %definition.id,
                    "removed legacy entry/exit PairTarget strategy during arbitern migration"
                );
                continue;
            }
            if definition.first.market_type == MarketType::CoinmFutures
                || definition.second.market_type == MarketType::CoinmFutures
            {
                self.control_state
                    .delete_pair_definition(
                        &definition.id,
                        unix_timestamp_ns().map_err(OpportunityError::Internal)?,
                    )
                    .await?;
                tracing::info!(
                    definition = %definition.id,
                    "removed persisted pair definition for temporarily unsupported Coin-M market"
                );
                continue;
            }
            let mut ids = self.opportunity_ids.lock().await;
            if !ids.insert(definition.id.clone()) {
                return Err(OpportunityError::Exists(definition.id));
            }
            drop(ids);
            self.start_definition(&definition).await?;
        }
        Ok(())
    }

    /// Tombstones a monitor and stops its running tasks.
    ///
    /// # Errors
    /// Returns an error if the monitor is missing or its deletion cannot be persisted.
    pub async fn delete(&self, id: &str) -> Result<(), OpportunityError> {
        // 删除采用“持久化 tombstone → 取消动态任务 → 清除观察结果”的顺序。固定启动监控
        // 使用专门的 shutdown token，动态定义则从 tasks 表中取出并等待退出。
        let deleted_ids = self
            .control_state
            .list_deleted_pair_definition_ids()
            .await
            .map_err(|error| OpportunityError::Internal(anyhow::anyhow!(error.to_string())))?;
        if deleted_ids.iter().any(|deleted| deleted == id) {
            return Err(OpportunityError::AlreadyDeleted);
        }

        let is_initial = self.initial_opportunity_id.as_deref() == Some(id);
        if !is_initial {
            self.control_state
                .list_pair_definitions()
                .await
                .map_err(|error| OpportunityError::Internal(anyhow::anyhow!(error.to_string())))?
                .into_iter()
                .find(|definition| definition.id == id)
                .ok_or(OpportunityError::NotFound)?;
        }

        self.control_state
            .delete_pair_definition(id, unix_timestamp_ns().map_err(OpportunityError::Internal)?)
            .await?;

        if is_initial {
            self.fixed_strategy_shutdown.cancel();
        } else {
            let tasks = self.tasks.lock().await.remove(id);
            if let Some(tasks) = tasks {
                tasks.stop().await;
            }
        }
        self.observer.remove(id).await;
        Ok(())
    }

    async fn start_definition(&self, definition: &PairDefinition) -> Result<(), OpportunityError> {
        // 每条定义先取得两个行情 Watch，再启动 Worker 和状态观察任务。两者共用子取消信号，
        // 删除时先取消，再按 Worker、观察任务的顺序等待退出。
        let first = self.resolve_definition_leg(&definition.first).await?;
        let second = self.resolve_definition_leg(&definition.second).await?;
        let first_updates = self
            .market_changes
            .subscribe(first.pair_id)
            .await
            .ok_or(OpportunityError::FirstMarketNotReady)?;
        let second_updates = self
            .market_changes
            .subscribe(second.pair_id)
            .await
            .ok_or(OpportunityError::SecondMarketNotReady)?;
        let spec = build_persisted_monitor_spec(definition, &first, &second)?;
        let observed_definition = definition.clone();
        let (state_tx, state_rx) = watch::channel(PairStrategyState::WaitingForMarketData);
        let worker = PairStrategyWorker::new(
            spec,
            Arc::clone(&self.tick_store),
            first_updates,
            second_updates,
            state_tx,
        );
        let definition_shutdown = self.shutdown.child_token();
        let shutdown = definition_shutdown.clone();
        let worker_task = tokio::spawn(async move {
            if let Err(error) = worker.run(shutdown).await {
                tracing::warn!(%error, "dynamic pair strategy stopped");
            }
        });
        let observer = Arc::clone(&self.observer);
        let shutdown = definition_shutdown.clone();
        let observation_task = tokio::spawn(async move {
            observer
                .observe(observed_definition, state_rx, shutdown)
                .await;
        });
        self.tasks.lock().await.insert(
            definition.id.clone(),
            RunningOpportunityTasks {
                shutdown: definition_shutdown,
                worker: worker_task,
                observation: observation_task,
            },
        );
        Ok(())
    }

    async fn resolve_leg(
        &self,
        leg: &PairDefinitionLeg,
    ) -> Result<RegisteredBboMarket, OpportunityError> {
        let entry = self
            .pair_catalog
            .get(leg.venue, leg.market_type, &leg.instrument)
            .await
            .ok_or(OpportunityError::UnknownMarket)?;
        self.activate(entry).await
    }

    async fn resolve_definition_leg(
        &self,
        leg: &PairDefinitionLeg,
    ) -> Result<RegisteredBboMarket, OpportunityError> {
        let entry = self
            .pair_catalog
            .get(leg.venue, leg.market_type, &leg.instrument)
            .await
            .unwrap_or_else(|| {
                // PairDefinition 已持久化完整订阅 identity。目录是可恢复的发现缓存，不是
                // owner 有效性来源；缺少元数据时仍恢复 BBO watch，并等待实时行情到达。
                PairCatalogEntry::unclassified(leg.venue, leg.market_type, leg.instrument.clone())
            });
        self.activate(entry).await
    }

    async fn activate(
        &self,
        entry: PairCatalogEntry,
    ) -> Result<RegisteredBboMarket, OpportunityError> {
        // 显式创建和恢复可以扩容 desired BBO。删除后由订阅协调器按当前 owner 集合收敛。
        self.subscriptions
            .ensure_bbo(&entry)
            .await
            .map_err(|error| OpportunityError::SubscriptionFailed(error.to_string()))?;
        let pair_id = entry.pair_id();
        Ok(RegisteredBboMarket {
            venue: entry.venue,
            market_type: entry.market_type,
            instrument: entry.instrument,
            pair_id,
        })
    }

    async fn reserve_opportunity_id(&self) -> String {
        let mut ids = self.opportunity_ids.lock().await;
        let id = loop {
            let candidate = format!(
                "monitor-{}",
                self.next_monitor_id.fetch_add(1, Ordering::Relaxed)
            );
            if !ids.contains(&candidate) {
                break candidate;
            }
        };
        ids.insert(id.clone());
        id
    }

    pub async fn join(&self) {
        let tasks = std::mem::take(&mut *self.tasks.lock().await);
        for (_, task) in tasks {
            task.join().await;
        }
    }
}

fn build_pair_definition(
    opportunity_id: &str,
    first: &RegisteredBboMarket,
    second: &RegisteredBboMarket,
    key_spread_threshold_bps: Option<Decimal>,
    regression_ratio: Option<Decimal>,
) -> Result<PairDefinition, OpportunityError> {
    // 本项目保留显式 A/B 监控作为按需行情入口，但它只投影毛价差。交易策略必须使用
    // arbitern Formula Strategy + Hedging，不能在 Opportunity 中夹带另一套目标或滞回规则。
    let definition = PairDefinition {
        id: opportunity_id.to_owned(),
        kind: PairDefinitionKind::Opportunity,
        first: PairDefinitionLeg {
            venue: first.venue,
            market_type: first.market_type,
            instrument: first.instrument.clone(),
            slippage_ticks: None,
        },
        second: PairDefinitionLeg {
            venue: second.venue,
            market_type: second.market_type,
            instrument: second.instrument.clone(),
            slippage_ticks: None,
        },
        target_position: None,
        entry_threshold_bps: None,
        exit_threshold_bps: None,
        key_spread_threshold_bps,
        regression_ratio,
        created_at_ns: unix_timestamp_ns().map_err(OpportunityError::Internal)?,
    };
    if !definition.is_valid() {
        return Err(OpportunityError::Invalid(None));
    }
    Ok(definition)
}

fn build_persisted_monitor_spec(
    definition: &PairDefinition,
    first: &RegisteredBboMarket,
    second: &RegisteredBboMarket,
) -> Result<PairStrategySpec, OpportunityError> {
    if definition.kind != PairDefinitionKind::Opportunity {
        return Err(OpportunityError::LegacyDisabled);
    }
    PairStrategySpec::new(definition.id.clone(), first.pair_id, second.pair_id)
        .map_err(|error| OpportunityError::Invalid(Some(error.to_string())))
}
