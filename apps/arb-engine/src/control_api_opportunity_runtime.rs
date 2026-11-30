//! 动态机会监控的持久化恢复、订阅协调、Worker 生命周期和关闭流程。HTTP 协议与页面 DTO 不属于本模块。

use super::{
    ApiError, Arc, AtomicU64, CancellationToken, ControlProjection, ControlStatePort,
    CreateOpportunityLeg, CreateOpportunityRequest, Decimal, HashMap, HashSet, JoinHandle,
    MarketChangeHub, MarketConfigSnapshot, MarketType, Mutex, OpportunityDefinitionView, Ordering,
    PairCatalogEntry, PairCatalogStore, PairDefinition, PairDefinitionKind, PairDefinitionLeg,
    PairStrategySpec, PairStrategyState, PairStrategyWorker, ProjectionDescriptor,
    RegisteredBboMarket, RegisteredMarketView, Result, SubscriptionRegistry, TickStore,
    map_control_state_error, unix_timestamp_ns, watch,
};

/// 动态监控/策略的运行时编排器。持久化定义是事实来源，tasks 只保存每个定义的
/// Worker 与 Projection 句柄；订阅由统一 Registry 管理，避免 API 入口复制行情生命周期。
pub(super) struct OpportunityRuntime {
    projection: Arc<ControlProjection>,
    pub(super) tick_store: Arc<TickStore>,
    market_changes: Arc<MarketChangeHub>,
    market_config: Arc<MarketConfigSnapshot>,
    pair_catalog: Arc<PairCatalogStore>,
    subscriptions: Arc<SubscriptionRegistry>,
    opportunity_ids: Mutex<HashSet<String>>,
    next_monitor_id: AtomicU64,
    pub(super) tasks: Mutex<HashMap<String, RunningOpportunityTasks>>,
    initial_opportunity_id: Option<String>,
    pub(super) fixed_strategy_shutdown: CancellationToken,
    control_state: Arc<dyn ControlStatePort>,
    shutdown: CancellationToken,
}

pub(super) struct RunningOpportunityTasks {
    shutdown: CancellationToken,
    worker: JoinHandle<()>,
    projection: JoinHandle<()>,
}

impl RunningOpportunityTasks {
    async fn stop(self) {
        // 先取消子 token，再等待两个任务退出；不 detach 动态 Worker，保证删除/关停后
        // 不会继续向 projection 写入迟到状态。
        self.shutdown.cancel();
        let _ = self.worker.await;
        let _ = self.projection.await;
    }

    pub(super) async fn join(self) {
        let _ = self.worker.await;
        let _ = self.projection.await;
    }
}

impl OpportunityRuntime {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        projection: Arc<ControlProjection>,
        tick_store: Arc<TickStore>,
        market_changes: Arc<MarketChangeHub>,
        market_config: Arc<MarketConfigSnapshot>,
        pair_catalog: Arc<PairCatalogStore>,
        subscriptions: Arc<SubscriptionRegistry>,
        initial_opportunity_id: Option<String>,
        fixed_strategy_shutdown: CancellationToken,
        control_state: Arc<dyn ControlStatePort>,
        shutdown: CancellationToken,
    ) -> Self {
        let opportunity_ids = initial_opportunity_id.iter().cloned().collect();
        Self {
            projection,
            tick_store,
            market_changes,
            market_config,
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

    pub(super) async fn market_views(&self) -> Vec<RegisteredMarketView> {
        self.market_config
            .registered_bbo_markets()
            .await
            .into_iter()
            .map(|market| RegisteredMarketView {
                venue: market.venue,
                market_type: market.market_type,
                instrument: market.instrument,
            })
            .collect()
    }

    pub(super) async fn create(
        &self,
        request: CreateOpportunityRequest,
    ) -> Result<OpportunityDefinitionView, ApiError> {
        // 新建监控必须来自当前可搜索目录；定义写入成功后才启动 worker。恢复已有定义时
        // 则以持久化 identity 为准，不能因为目录首刷尚未完成或单次响应遗漏而阻断启动。
        let first = self.resolve_leg(&request.first).await?;
        let second = self.resolve_leg(&request.second).await?;
        if first.pair_id == second.pair_id {
            return Err(ApiError::bad_request(
                "duplicate_opportunity_leg",
                "机会的两个市场不能相同。",
            ));
        }
        let opportunity_id = self.reserve_opportunity_id().await?;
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
            .map_err(|error| ApiError::internal(anyhow::anyhow!(error.to_string())))?;
        self.start_definition(&definition).await?;
        Ok(OpportunityDefinitionView {
            opportunity_id,
            first: RegisteredMarketView {
                venue: first.venue,
                market_type: first.market_type,
                instrument: first.instrument.clone(),
            },
            second: RegisteredMarketView {
                venue: second.venue,
                market_type: second.market_type,
                instrument: second.instrument.clone(),
            },
            state: "starting",
        })
    }

    pub(super) async fn update(
        &self,
        id: &str,
        request: CreateOpportunityRequest,
    ) -> Result<OpportunityDefinitionView, ApiError> {
        // 启动配置监控由独立固定 Worker 拥有，不能在运行期转换成动态定义；普通监控则
        // 先验证新两腿，再持久化同 ID 定义，最后切换任务。启动失败时恢复旧定义/任务。
        if self.initial_opportunity_id.as_deref() == Some(id) {
            return Err(ApiError::conflict(
                "configured_opportunity_immutable",
                "启动配置中的固定监控不能在线编辑，请修改 strategy.json 后重启。",
            ));
        }
        let existing = self
            .control_state
            .list_pair_definitions()
            .await
            .map_err(|error| ApiError::internal(anyhow::anyhow!(error.to_string())))?
            .into_iter()
            .find(|definition| {
                definition.id == id && definition.kind == PairDefinitionKind::Opportunity
            })
            .ok_or_else(|| ApiError::not_found("opportunity_not_found", "没有找到这个监控。"))?;

        let first = self.resolve_leg(&request.first).await?;
        let second = self.resolve_leg(&request.second).await?;
        if first.pair_id == second.pair_id {
            return Err(ApiError::bad_request(
                "duplicate_opportunity_leg",
                "机会的两个市场不能相同。",
            ));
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
            .await
            .map_err(map_control_state_error)?;

        let tasks = self.tasks.lock().await.remove(id);
        if let Some(tasks) = tasks {
            tasks.stop().await;
        }
        self.projection.remove_monitor(id).await;
        if let Err(start_error) = self.start_definition(&replacement).await {
            self.control_state
                .update_pair_definition(existing.clone())
                .await
                .map_err(|rollback_error| {
                    ApiError::internal(anyhow::anyhow!(
                        "monitor {id} failed to start and persistence rollback failed: {rollback_error}"
                    ))
                })?;
            self.start_definition(&existing)
                .await
                .map_err(|rollback_error| {
                    ApiError::internal(anyhow::anyhow!(
                        "monitor {id} failed to start and runtime rollback failed: {}",
                        rollback_error.message
                    ))
                })?;
            return Err(start_error);
        }

        Ok(OpportunityDefinitionView {
            opportunity_id: id.to_owned(),
            first: RegisteredMarketView {
                venue: first.venue,
                market_type: first.market_type,
                instrument: first.instrument,
            },
            second: RegisteredMarketView {
                venue: second.venue,
                market_type: second.market_type,
                instrument: second.instrument,
            },
            state: "starting",
        })
    }

    pub(super) async fn restore(&self) -> Result<(), ApiError> {
        // tombstone 先加入 ID 保留集合，阻止已删除的启动监控复活和新 ID 重用；恢复的
        // 每条定义都独立启动，单条失败直接返回错误，避免静默显示不完整策略集合。
        let deleted_ids = self
            .control_state
            .list_deleted_pair_definition_ids()
            .await
            .map_err(|error| ApiError::internal(anyhow::anyhow!(error.to_string())))?;
        {
            let mut ids = self.opportunity_ids.lock().await;
            ids.extend(deleted_ids.iter().cloned());
        }
        if let Some(initial_opportunity_id) = &self.initial_opportunity_id
            && deleted_ids.contains(initial_opportunity_id)
        {
            self.fixed_strategy_shutdown.cancel();
            self.projection.remove_monitor(initial_opportunity_id).await;
        }
        let definitions = self
            .control_state
            .list_pair_definitions()
            .await
            .map_err(|error| ApiError::internal(anyhow::anyhow!(error.to_string())))?;
        for definition in definitions {
            if definition.kind == PairDefinitionKind::Strategy {
                // arbitern 0.0.80 没有持久化 PairTarget/entry-exit 规则。升级时明确停用旧的
                // 第三套策略模型；交易策略只通过 Formula Strategy + Hedging 恢复。
                self.control_state
                    .delete_pair_definition(
                        &definition.id,
                        unix_timestamp_ns().map_err(ApiError::internal)?,
                    )
                    .await
                    .map_err(map_control_state_error)?;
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
                        unix_timestamp_ns().map_err(ApiError::internal)?,
                    )
                    .await
                    .map_err(map_control_state_error)?;
                tracing::info!(
                    definition = %definition.id,
                    "removed persisted pair definition for temporarily unsupported Coin-M market"
                );
                continue;
            }
            let mut ids = self.opportunity_ids.lock().await;
            if !ids.insert(definition.id.clone()) {
                return Err(ApiError::conflict(
                    "opportunity_exists",
                    format!("保存的机会 {} 与启动配置重名。", definition.id),
                ));
            }
            drop(ids);
            self.start_definition(&definition).await?;
        }
        Ok(())
    }

    pub(super) async fn delete(&self, id: &str) -> Result<(), ApiError> {
        // 删除采用“持久化 tombstone → 取消动态任务 → 移除投影”的顺序。固定启动监控
        // 使用专门的 shutdown token，动态定义则从 tasks 表中取出并等待退出。
        let deleted_ids = self
            .control_state
            .list_deleted_pair_definition_ids()
            .await
            .map_err(|error| ApiError::internal(anyhow::anyhow!(error.to_string())))?;
        if deleted_ids.iter().any(|deleted| deleted == id) {
            return Err(ApiError::not_found(
                "opportunity_not_found",
                "这个监控已经删除。",
            ));
        }

        let is_initial = self.initial_opportunity_id.as_deref() == Some(id);
        if !is_initial {
            self.control_state
                .list_pair_definitions()
                .await
                .map_err(|error| ApiError::internal(anyhow::anyhow!(error.to_string())))?
                .into_iter()
                .find(|definition| definition.id == id)
                .ok_or_else(|| {
                    ApiError::not_found("opportunity_not_found", "没有找到这个监控。")
                })?;
        }

        self.control_state
            .delete_pair_definition(id, unix_timestamp_ns().map_err(ApiError::internal)?)
            .await
            .map_err(map_control_state_error)?;

        if is_initial {
            self.fixed_strategy_shutdown.cancel();
        } else {
            let tasks = self.tasks.lock().await.remove(id);
            if let Some(tasks) = tasks {
                tasks.stop().await;
            }
        }
        self.projection.remove_monitor(id).await;
        Ok(())
    }

    async fn start_definition(&self, definition: &PairDefinition) -> Result<(), ApiError> {
        // 一个监控定义对应一个 PairStrategyWorker 和一个 Projection task；Worker 只消费
        // 两腿 MarketChangeHub/watch，Projection 只负责行情监控的面向页面降采样。
        let first = self.resolve_definition_leg(&definition.first).await?;
        let second = self.resolve_definition_leg(&definition.second).await?;
        let first_updates = self
            .market_changes
            .subscribe(first.pair_id)
            .await
            .ok_or_else(|| {
                ApiError::conflict("market_not_ready", "第一个市场尚未注册行情通知。")
            })?;
        let second_updates = self
            .market_changes
            .subscribe(second.pair_id)
            .await
            .ok_or_else(|| {
                ApiError::conflict("market_not_ready", "第二个市场尚未注册行情通知。")
            })?;
        let spec = build_persisted_monitor_spec(definition, &first, &second)?;
        let descriptor = ProjectionDescriptor::from_definition(definition);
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
        let projection = Arc::clone(&self.projection);
        let shutdown = definition_shutdown.clone();
        let projection_task = tokio::spawn(async move {
            projection.run(descriptor, state_rx, shutdown).await;
        });
        self.tasks.lock().await.insert(
            definition.id.clone(),
            RunningOpportunityTasks {
                shutdown: definition_shutdown,
                worker: worker_task,
                projection: projection_task,
            },
        );
        Ok(())
    }

    async fn resolve_leg(
        &self,
        leg: &CreateOpportunityLeg,
    ) -> Result<RegisteredBboMarket, ApiError> {
        let entry = self
            .pair_catalog
            .get(leg.venue, leg.market_type, &leg.instrument)
            .await
            .ok_or_else(|| {
                ApiError::bad_request(
                    "unknown_market",
                    "所选市场不在交易所币对目录中，请重新搜索。",
                )
            })?;
        self.activate(entry).await
    }

    async fn resolve_definition_leg(
        &self,
        leg: &PairDefinitionLeg,
    ) -> Result<RegisteredBboMarket, ApiError> {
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

    async fn activate(&self, entry: PairCatalogEntry) -> Result<RegisteredBboMarket, ApiError> {
        // desired BBO 订阅只在显式创建/恢复监控时扩容；这里不负责退订，当前 Registry
        // Registry 按完整 owner 集合协调；删除 Worker 后，下一轮会移除本定义的订阅所有权。
        self.subscriptions
            .ensure_bbo(&entry)
            .await
            .map_err(|error| {
                ApiError::conflict(
                    "market_subscription_failed",
                    format!("无法启动所选市场行情：{error}"),
                )
            })?;
        let pair_id = entry.pair_id();
        Ok(RegisteredBboMarket {
            venue: entry.venue,
            market_type: entry.market_type,
            instrument: entry.instrument,
            pair_id,
        })
    }

    async fn reserve_opportunity_id(&self) -> Result<String, ApiError> {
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
        Ok(id)
    }

    pub(super) async fn join(&self) {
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
) -> Result<PairDefinition, ApiError> {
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
        created_at_ns: unix_timestamp_ns().map_err(ApiError::internal)?,
    };
    if !definition.is_valid() {
        return Err(ApiError::bad_request(
            "invalid_opportunity",
            "机会或策略定义无效。",
        ));
    }
    Ok(definition)
}

fn build_persisted_monitor_spec(
    definition: &PairDefinition,
    first: &RegisteredBboMarket,
    second: &RegisteredBboMarket,
) -> Result<PairStrategySpec, ApiError> {
    if definition.kind != PairDefinitionKind::Opportunity {
        return Err(ApiError::conflict(
            "legacy_pair_strategy_disabled",
            "旧版进入/退出阈值策略已停用，请使用 arbitern Strategy 与 Hedging。",
        ));
    }
    PairStrategySpec::new(definition.id.clone(), first.pair_id, second.pair_id)
        .map_err(|error| ApiError::bad_request("invalid_opportunity", error.to_string()))
}
