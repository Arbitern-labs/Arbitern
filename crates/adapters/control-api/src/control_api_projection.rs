//! 控制面只读投影与 revisioned 广播状态。输入是策略状态和运行态摘要，输出是 bootstrap/read model 与有序 WebSocket 事件；HTTP Handler 不属于本模块。

use super::{
    AccountRuntimeSummary, CONTROL_EVENT_CAPACITY, CancellationToken, Decimal,
    FixedPairStrategyDescriptor, HashMap, HealthView, MarketType, PairDefinition,
    PairStrategyState, PairTradeDirection, RwLock, Serialize, StrategyMarketDescriptor, Venue,
    broadcast, health_readiness, json, timestamp_ns_rfc3339, unix_timestamp_ns, watch,
};

/// 单个监控向控制面发布机会更新的最小间隔；只影响展示刷新频率。
pub(super) const PROJECTION_PUBLISH_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(250);

// Worker 计算结果的内部缓存；读取时根据 evaluated_at_ns 重新计算 age_ms。
#[derive(Debug, Clone)]
struct OpportunityProjection {
    view: OpportunityView,
    evaluated_at_ns: i64,
}

#[derive(Debug, Clone)]
// 描述本项目显式 A/B 监控如何解释 PairStrategyState；交易策略由 HedgingRuntime 管理。
pub(super) struct ProjectionDescriptor {
    route: FixedPairStrategyDescriptor,
    key_spread_threshold_bps: Option<Decimal>,
    regression_ratio: Option<Decimal>,
}

impl ProjectionDescriptor {
    pub(super) fn monitor(route: FixedPairStrategyDescriptor) -> Self {
        Self {
            route,
            key_spread_threshold_bps: None,
            regression_ratio: None,
        }
    }

    pub(super) fn from_definition(definition: &PairDefinition) -> Self {
        Self {
            route: FixedPairStrategyDescriptor {
                opportunity_id: definition.id.clone(),
                first: StrategyMarketDescriptor {
                    venue: definition.first.venue,
                    market_type: definition.first.market_type,
                    instrument: definition.first.instrument.clone(),
                },
                second: StrategyMarketDescriptor {
                    venue: definition.second.venue,
                    market_type: definition.second.market_type,
                    instrument: definition.second.instrument.clone(),
                },
            },
            key_spread_threshold_bps: definition.key_spread_threshold_bps,
            regression_ratio: definition.regression_ratio,
        }
    }
}

impl OpportunityProjection {
    fn current_view(&self, now_ns: i64) -> OpportunityView {
        let mut view = self.view.clone();
        view.age_ms =
            u64::try_from(now_ns.saturating_sub(self.evaluated_at_ns) / 1_000_000).unwrap_or(0);
        view
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct SettingsSummary {
    indicators: usize,
    thresholds: usize,
    strategies: usize,
    statistics: usize,
    pub(super) accounts: usize,
    notifications: usize,
    tokens: usize,
}

impl SettingsSummary {
    const fn new(account_count: usize) -> Self {
        Self {
            indicators: 0,
            thresholds: 0,
            strategies: 0,
            statistics: 0,
            accounts: account_count,
            notifications: 0,
            tokens: 0,
        }
    }
}

/// `ControlProjection` 的单锁状态。revision 与 events 必须在同一写锁内递增/发布，
/// 让 bootstrap 和增量流拥有可检查的顺序关系。
struct ProjectionInner {
    revision: u64,
    opportunities: HashMap<String, OpportunityProjection>,
    settings: SettingsSummary,
    strategy_state: String,
}

// 面向 PWA 的内存 read model；客户端落后时由 stream_socket 要求重新获取 bootstrap。
pub(super) struct ControlProjection {
    inner: RwLock<ProjectionInner>,
    pub(super) events: broadcast::Sender<String>,
}

impl ControlProjection {
    pub(super) fn new(account_count: usize) -> Self {
        let (events, _) = broadcast::channel(CONTROL_EVENT_CAPACITY);
        Self {
            inner: RwLock::new(ProjectionInner {
                revision: 0,
                opportunities: HashMap::new(),
                settings: SettingsSummary::new(account_count),
                strategy_state: "waiting_for_market_data".into(),
            }),
            events,
        }
    }

    pub(super) async fn run(
        &self,
        descriptor: ProjectionDescriptor,
        mut strategy_state: watch::Receiver<PairStrategyState>,
        shutdown: CancellationToken,
    ) {
        // Watch 会合并中间状态；投影只读取最新监控状态，不写任何交易目标。
        // 每次发布后等待 PROJECTION_PUBLISH_INTERVAL：期间到达的状态由 watch 合并为最新一条，
        // 因此每个监控最多每 250ms 生成一次 revision/JSON/广播，浏览器不再随 Tick 频率重渲染。
        // 节流只发生在控制面投影任务内，交易 Worker 读取自己的 watch，不受影响。
        if shutdown.is_cancelled() {
            return;
        }
        let initial_state = strategy_state.borrow_and_update().clone();
        self.update_strategy(&descriptor, &initial_state).await;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(PROJECTION_PUBLISH_INTERVAL) => {}
            }
            tokio::select! {
                () = shutdown.cancelled() => break,
                changed = strategy_state.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let latest_state = strategy_state.borrow_and_update().clone();
                    self.update_strategy(&descriptor, &latest_state).await;
                }
            }
        }
    }

    pub(super) async fn update_strategy(
        &self,
        descriptor: &ProjectionDescriptor,
        state: &PairStrategyState,
    ) {
        // Waiting/Blocked 保留最近一次机会只改变状态；Evaluated 才生成新报价。
        let mut inner = self.inner.write().await;
        match state {
            PairStrategyState::WaitingForMarketData => {
                inner.strategy_state = "waiting_for_market_data".into();
                self.set_opportunity_status(
                    &mut inner,
                    &descriptor.route.opportunity_id,
                    OpportunityStatusView::WaitingForMarketData,
                );
            }
            PairStrategyState::Blocked(error) => {
                inner.strategy_state = format!("blocked:{error}");
                self.set_opportunity_status(
                    &mut inner,
                    &descriptor.route.opportunity_id,
                    OpportunityStatusView::Blocked,
                );
            }
            PairStrategyState::Evaluated(evaluation) => {
                inner.strategy_state = "evaluated".into();
                inner.revision = inner.revision.saturating_add(1);
                let opportunity = Self::project_evaluation(descriptor, evaluation);
                let view = opportunity.current_view(evaluation.evaluated_at_ns);
                inner
                    .opportunities
                    .insert(descriptor.route.opportunity_id.clone(), opportunity);
                let _ = self.events.send(
                    json!({
                        "type":"opportunity_upserted",
                        "revision":inner.revision,
                        "data":view
                    })
                    .to_string(),
                );
            }
        }
    }

    fn remove_opportunity(&self, inner: &mut ProjectionInner, opportunity_id: &str) {
        if inner.opportunities.remove(opportunity_id).is_some() {
            inner.revision = inner.revision.saturating_add(1);
            let _ = self.events.send(
                json!({
                    "type":"opportunity_removed",
                    "revision":inner.revision,
                    "id":opportunity_id
                })
                .to_string(),
            );
        }
    }

    fn set_opportunity_status(
        &self,
        inner: &mut ProjectionInner,
        opportunity_id: &str,
        status: OpportunityStatusView,
    ) {
        let view = {
            let Some(opportunity) = inner.opportunities.get_mut(opportunity_id) else {
                return;
            };
            if opportunity.view.status == status {
                return;
            }
            opportunity.view.status = status;
            opportunity.current_view(unix_timestamp_ns().unwrap_or(0))
        };
        inner.revision = inner.revision.saturating_add(1);
        let _ = self.events.send(
            json!({
                "type":"opportunity_upserted",
                "revision":inner.revision,
                "data":view
            })
            .to_string(),
        );
    }

    pub(super) async fn remove_monitor(&self, opportunity_id: &str) {
        let mut inner = self.inner.write().await;
        self.remove_opportunity(&mut inner, opportunity_id);
    }

    fn project_evaluation(
        descriptor: &ProjectionDescriptor,
        evaluation: &arb_engine_core::PairStrategyEvaluation,
    ) -> OpportunityProjection {
        // 引擎方向决定两腿的可执行报价：买入腿取 ask，卖出腿取 bid。DTO 的 long/short
        // 方向和 displayed price 必须保持同一语义，不能把中间价或反向 BBO 展示给下游。
        let (direction, a_price, a_size, b_price, b_size) = match evaluation.preferred_direction {
            PairTradeDirection::BuyFirstSellSecond => (
                OpportunityDirection::LongAShortB,
                evaluation.quotes.first.ask_price,
                evaluation.quotes.first.ask_size,
                evaluation.quotes.second.bid_price,
                evaluation.quotes.second.bid_size,
            ),
            PairTradeDirection::SellFirstBuySecond => (
                OpportunityDirection::ShortALongB,
                evaluation.quotes.first.bid_price,
                evaluation.quotes.first.bid_size,
                evaluation.quotes.second.ask_price,
                evaluation.quotes.second.ask_size,
            ),
        };
        let spread_bps = evaluation.preferred_gross_edge * Decimal::from(10_000_u32);
        OpportunityProjection {
            view: OpportunityView {
                id: evaluation.opportunity_id.clone(),
                symbol: format!(
                    "{} ↔ {}",
                    descriptor.route.first.instrument, descriptor.route.second.instrument
                ),
                status: OpportunityStatusView::Live,
                direction,
                a_leg: OpportunityLegView::from_executable_quote(
                    &descriptor.route.first,
                    a_price,
                    a_size,
                ),
                b_leg: OpportunityLegView::from_executable_quote(
                    &descriptor.route.second,
                    b_price,
                    b_size,
                ),
                gross_spread_bps: spread_bps.normalize().to_string(),
                key_spread_threshold_bps: descriptor
                    .key_spread_threshold_bps
                    .map(|value| value.normalize().to_string()),
                regression_ratio: descriptor
                    .regression_ratio
                    .map(|value| value.normalize().to_string()),
                age_ms: 0,
                observed_at: timestamp_ns_rfc3339(evaluation.evaluated_at_ns)
                    .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into()),
            },
            evaluated_at_ns: evaluation.evaluated_at_ns,
        }
    }

    pub(super) async fn set_account_count(&self, count: usize) {
        let mut inner = self.inner.write().await;
        if inner.settings.accounts == count {
            return;
        }
        inner.settings.accounts = count;
        inner.revision = inner.revision.saturating_add(1);
        let _ = self.events.send(
            json!({
                "type":"settings_changed",
                "revision":inner.revision,
                "data":inner.settings
            })
            .to_string(),
        );
    }

    pub(super) async fn set_operator_resource_counts(&self, notifications: usize, tokens: usize) {
        let mut inner = self.inner.write().await;
        if inner.settings.notifications == notifications && inner.settings.tokens == tokens {
            return;
        }
        inner.settings.notifications = notifications;
        inner.settings.tokens = tokens;
        inner.revision = inner.revision.saturating_add(1);
        let _ = self.events.send(
            json!({
                "type":"settings_changed",
                "revision":inner.revision,
                "data":inner.settings
            })
            .to_string(),
        );
    }

    pub(super) async fn revision(&self) -> u64 {
        self.inner.read().await.revision
    }

    pub(super) async fn bootstrap(&self) -> ControlBootstrap {
        let now_ns = unix_timestamp_ns().unwrap_or(0);
        let inner = self.inner.read().await;
        ControlBootstrap {
            revision: inner.revision,
            generated_at: timestamp_ns_rfc3339(now_ns)
                .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into()),
            opportunities: {
                let mut opportunities = inner
                    .opportunities
                    .values()
                    .map(|opportunity| opportunity.current_view(now_ns))
                    .collect::<Vec<_>>();
                opportunities.sort_by(|left, right| left.id.cmp(&right.id));
                opportunities
            },
            records: Vec::new(),
            settings: inner.settings,
        }
    }

    pub(super) async fn health(
        &self,
        account_runtimes: AccountRuntimeSummary,
        execution_products_ready: usize,
    ) -> HealthView {
        let inner = self.inner.read().await;
        let (account_sync_ready, trading_ready, blockers) =
            health_readiness(account_runtimes, execution_products_ready);
        HealthView {
            status: "ok",
            trading_ready,
            account_management_ready: true,
            account_sync_ready,
            execution_products_ready,
            account_runtimes,
            strategy_state: inner.strategy_state.clone(),
            blockers,
        }
    }
}
#[derive(Serialize)]
/// 首屏协议 DTO；这是投影和账本的组合，不是内部状态结构的直接序列化。
pub(super) struct ControlBootstrap {
    pub(super) revision: u64,
    pub(super) generated_at: String,
    pub(super) opportunities: Vec<OpportunityView>,
    pub(super) records: Vec<RecordView>,
    pub(super) settings: SettingsSummary,
}

#[derive(Debug, Clone, Serialize)]
/// 面向页面的机会投影，保留最后一次报价并以 status 表示等待/阻塞，而非立即删除。
pub(super) struct OpportunityView {
    pub(super) id: String,
    pub(super) symbol: String,
    pub(super) status: OpportunityStatusView,
    pub(super) direction: OpportunityDirection,
    pub(super) a_leg: OpportunityLegView,
    pub(super) b_leg: OpportunityLegView,
    pub(super) gross_spread_bps: String,
    pub(super) key_spread_threshold_bps: Option<String>,
    pub(super) regression_ratio: Option<String>,
    pub(super) age_ms: u64,
    pub(super) observed_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OpportunityStatusView {
    Live,
    WaitingForMarketData,
    Blocked,
}

#[derive(Debug, Clone, Serialize)]
/// 一条腿只返回当前方向实际使用的可执行价格和数量；避免把 opposite quote 误当成交价。
pub(super) struct OpportunityLegView {
    pub(super) instrument: String,
    pub(super) venue: Venue,
    pub(super) market_type: MarketType,
    pub(super) price: String,
    pub(super) size: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OpportunityDirection {
    LongAShortB,
    ShortALongB,
}

#[derive(Debug, Clone, Serialize)]
/// 事实账本的轻量列表行；完整事实仍通过 LedgerService/专用 Episode API 查询。
pub(super) struct RecordView {
    pub(super) id: String,
    pub(super) kind: &'static str,
    pub(super) summary: String,
    pub(super) occurred_at: String,
}

impl OpportunityLegView {
    pub(super) fn from_executable_quote(
        descriptor: &StrategyMarketDescriptor,
        price: Decimal,
        size: Decimal,
    ) -> Self {
        Self {
            instrument: descriptor.instrument.clone(),
            venue: descriptor.venue,
            market_type: descriptor.market_type,
            price: price.normalize().to_string(),
            size: size.normalize().to_string(),
        }
    }
}

#[async_trait::async_trait]
impl super::OpportunityObserver for ControlProjection {
    async fn observe(
        &self,
        definition: PairDefinition,
        state: watch::Receiver<PairStrategyState>,
        shutdown: CancellationToken,
    ) {
        self.run(
            ProjectionDescriptor::from_definition(&definition),
            state,
            shutdown,
        )
        .await;
    }

    async fn remove(&self, id: &str) {
        self.remove_monitor(id).await;
    }
}
