//! Market、Catalog、Opportunity 查询和动态监控的控制面 Handler。
//!
//! 接收市场查询或监控配置请求，返回目录/机会投影（含自选组合两腿的公式指标）并委托运行时更新监控；
//! 不解析交易所协议或持有订阅任务，目录与订阅生命周期由对应 Store 和运行时管理。

use super::hedgings_api::{metric_view, validate_hedging_metrics};
use super::{
    ApiError, ArbiternPairView, BTreeMap, ControlApiState, Decimal, Deserialize, FormulaLegInput,
    FormulaMetrics, FormulaRuntimeInput, HashSet, IntoResponse, Json, JsonRejection, MarketType,
    OpportunityFormulas, PairCatalogEntry, Path, Query, RawQuery, Result, Serialize, State,
    StatusCode, Venue, arbitern_formula_market_id, arbitern_pair_view, control_json,
    deserialize_arbitern_optional_decimal, normalized_decimal_json, raw_query_pairs,
    reject_unknown_query_fields, take_array_query_values, unix_timestamp_ns,
};
use arb_domain::PairMarketKind;

/// One subscribed product whose venue status no longer accepts trading.
#[derive(Debug, Serialize)]
pub(super) struct HaltedMarketView {
    venue: Venue,
    market_type: MarketType,
    instrument: String,
    /// The venue's native status, e.g. `SETTLING`.
    status: String,
}

/// Subscribed products that stopped trading (delisted, settling, suspended). `MarketStore` only
/// holds products used by strategies or watches, so this is exactly what cards need to flag.
pub(super) async fn list_halted_markets(
    State(state): State<ControlApiState>,
) -> Json<Vec<HaltedMarketView>> {
    let mut items = state
        .market_store
        .snapshot()
        .await
        .into_values()
        .filter_map(|event| match event.as_ref() {
            arb_domain::ReferenceData::Instrument(metadata)
                if metadata.trading_status == arb_domain::InstrumentTradingStatus::Halted =>
            {
                Some(HaltedMarketView {
                    venue: metadata.venue,
                    market_type: metadata.market_type,
                    instrument: metadata.instrument.clone(),
                    status: metadata.status.clone(),
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    items.sort_by(|left, right| left.instrument.cmp(&right.instrument));
    Json(items)
}

pub(super) async fn list_registered_markets(
    State(state): State<ControlApiState>,
) -> Json<Vec<RegisteredMarketView>> {
    Json(
        state
            .registered_markets
            .registered_bbo_markets()
            .await
            .into_iter()
            .map(|market| RegisteredMarketView {
                venue: market.venue,
                market_type: market.market_type,
                instrument: market.instrument,
            })
            .collect(),
    )
}

pub(super) async fn search_catalog(
    State(state): State<ControlApiState>,
    Query(query): Query<CatalogSearchQuery>,
) -> Json<CatalogPageView> {
    // 币对搜索是只读目录查询，不触发行情订阅；只有显式创建机会/策略时，OpportunityRuntime
    // 才会把选中的 PairCatalogEntry 加入 desired BBO 集合。
    let page = state
        .pair_catalog
        .search_filtered(
            &query.search,
            query.cursor.as_deref(),
            query.limit.unwrap_or(50).clamp(1, 100),
            query.venue,
            query.market_type,
            query.kind,
        )
        .await;
    Json(CatalogPageView {
        version: page.version,
        total: page.total,
        items: page
            .items
            .into_iter()
            .map(CatalogPageItemView::from)
            .collect(),
        cursor: page.cursor,
    })
}

/// 选品统计单次最多查询的品种数，与目录搜索分页上限一致。
const MAX_STATS_INSTRUMENTS: usize = 100;

/// 添加价差弹窗的 24h 成交量/成交额与平台持仓。只读、仅供展示，不触发行情订阅；
/// 交易所不支持或读取失败的品种不出现在结果中。
pub(super) async fn catalog_stats(
    State(state): State<ControlApiState>,
    Query(query): Query<CatalogStatsQuery>,
) -> Result<Json<Vec<arb_domain::MarketStats>>, ApiError> {
    let mut instruments = query
        .instruments
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    instruments.sort_unstable();
    instruments.dedup();
    if instruments.len() > MAX_STATS_INSTRUMENTS {
        return Err(ApiError::bad_request(
            "invalid_catalog_stats_query",
            "instruments 最多 100 个。",
        ));
    }
    Ok(Json(
        state
            .market_stats
            .stats(query.venue, query.market_type, &instruments)
            .await,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CatalogStatsQuery {
    venue: Venue,
    market_type: MarketType,
    /// 逗号分隔的交易所原生品种。
    #[serde(default)]
    instruments: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArbiternMarketSearchQuery {
    #[serde(default)]
    pub(super) search: String,
    pub(super) limit: Option<usize>,
}

impl ArbiternMarketSearchQuery {
    pub(super) fn limit(&self) -> Result<usize, ApiError> {
        let limit = self.limit.unwrap_or(20);
        if !(1..=100).contains(&limit) {
            return Err(ApiError::bad_request(
                "invalid_market_query",
                "limit 必须为 1..=100。",
            ));
        }
        Ok(limit)
    }
}

#[derive(Debug, Serialize)]
pub(super) struct ArbiternMarketSearchView {
    items: Vec<ArbiternMarketSearchItem>,
    total: usize,
}

#[derive(Debug, Serialize)]
pub(super) struct ArbiternMarketSearchItem {
    market: String,
    pair: ArbiternPairView,
}

pub(super) async fn search_markets(
    State(state): State<ControlApiState>,
    Query(query): Query<ArbiternMarketSearchQuery>,
) -> Result<Json<ArbiternMarketSearchView>, ApiError> {
    // arbitern `market.pairs` 是无游标的全市场模糊搜索：先对可用 Pair 做查询匹配和稳定排序，
    // `total` 统计截断前数量，最后才应用 1..=100 的 limit。
    let limit = query.limit()?;
    let search = query.search.trim().to_lowercase();
    let (_, entries) = state.pair_catalog.entries().await;
    let mut items = Vec::new();
    for entry in entries {
        let Some(pair) = arbitern_pair_view(&state, entry).await? else {
            continue;
        };
        if !search.is_empty()
            && !pair.id.to_lowercase().contains(&search)
            && !pair.name.to_lowercase().contains(&search)
        {
            continue;
        }
        items.push(ArbiternMarketSearchItem {
            market: pair.market.clone(),
            pair,
        });
    }
    items.sort_by(|left, right| {
        left.market
            .cmp(&right.market)
            .then_with(|| left.pair.id.cmp(&right.pair.id))
    });
    let total = items.len();
    items.truncate(limit);
    Ok(Json(ArbiternMarketSearchView { items, total }))
}

pub(super) async fn list_market_routes(
    State(state): State<ControlApiState>,
) -> Json<Vec<MarketRouteView>> {
    // 路由列表只表达目录中当前存在的 Venue/MarketType 去重组合，不代表账户权限或已订阅
    // 状态，便于监控表单在没有账户时先选择公共市场。
    Json(
        state
            .pair_catalog
            .routes()
            .await
            .into_iter()
            .map(|(venue, market_type)| MarketRouteView { venue, market_type })
            .collect(),
    )
}

#[allow(clippy::too_many_lines)]
pub(super) async fn query_opportunities(
    State(state): State<ControlApiState>,
    payload: Result<Json<OpportunityQueryRequest>, JsonRejection>,
) -> Result<Json<OpportunityQueryResponse>, ApiError> {
    // 机会查询是纯读求值：目录只提供分组元数据，实际结果仅来自当前明确订阅且仍新鲜的
    // TickStore 快照。打开页面本身不会扩大 watched 行情范围。
    let Json(request) = control_json(payload, "机会查询")?;
    if request.metrics.len() > 16 || !(1..=100).contains(&request.limit) {
        return Err(ApiError::bad_request(
            "invalid_opportunity_query",
            "metrics 最多 16 个，limit 必须为 1..=100。",
        ));
    }
    let formulas =
        OpportunityFormulas::parse(&request.metrics, &request.sort, request.filter.as_deref())
            .map_err(|error| ApiError::bad_request("invalid_formula", error.to_string()))?;
    let (_, catalog) = state.pair_catalog.entries().await;
    let search = request.search.trim().to_lowercase();
    let mut grouped = BTreeMap::<(String, String), Vec<PairCatalogEntry>>::new();
    for entry in catalog {
        let underlying = entry.group.underlying.as_str();
        if entry.group.name.is_empty()
            || (!search.is_empty()
                && !entry.name.to_lowercase().contains(&search)
                && !entry.instrument.to_lowercase().contains(&search)
                && !entry.group.name.to_lowercase().contains(&search))
            || (!request.underlyings.is_empty()
                && !request
                    .underlyings
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case(underlying)))
            || (!request.quotes.is_empty()
                && !request
                    .quotes
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case(&entry.quote_asset)))
        {
            continue;
        }
        grouped
            .entry((underlying.to_owned(), entry.group.name.clone()))
            .or_default()
            .push(entry);
    }
    grouped.retain(|_, entries| {
        entries.len() > 1
            && entries
                .iter()
                .any(|entry| entry.market_type != MarketType::Spot)
    });
    // 目录查询保持只读；只有显式保存的监控、Hedging 或静态配置才会拥有实时行情。
    let candidates = grouped.values().flatten().cloned().collect::<Vec<_>>();
    let pair_ids = candidates
        .iter()
        .map(PairCatalogEntry::pair_id)
        .collect::<HashSet<_>>();
    let snapshots = state.tick_store.market_snapshots(&pair_ids).await;
    let current_time_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    let wall_clock_ms = Decimal::from(current_time_ns / 1_000_000);
    let mut groups = Vec::new();
    for ((underlying, name), entries) in grouped {
        let mut rows = Vec::new();
        for long in &entries {
            for short in entries
                .iter()
                .filter(|short| short.market_type != MarketType::Spot)
            {
                if long.identity() == short.identity() {
                    continue;
                }
                let Some(scale) = long.group.scale_to(&short.group) else {
                    continue;
                };
                let long_snapshot = snapshots.get(&long.pair_id());
                let short_snapshot = snapshots.get(&short.pair_id());
                if long_snapshot.is_none() || short_snapshot.is_none() {
                    continue;
                }
                let Some(values) = formulas.evaluate(
                    long_snapshot,
                    short_snapshot,
                    scale,
                    current_time_ns,
                    wall_clock_ms,
                ) else {
                    continue;
                };
                let (Some(long_pair), Some(short_pair)) = (
                    arbitern_pair_view(&state, long.clone()).await?,
                    arbitern_pair_view(&state, short.clone()).await?,
                ) else {
                    continue;
                };
                rows.push(OpportunityCandidate {
                    key: format!("{}|{}", long.identity(), short.identity()),
                    sort: values.sort,
                    view: OpportunityPairView {
                        long: ArbiternOpportunityLegView {
                            market: arbitern_formula_market_id(long.venue, long.market_type)
                                .expect("catalog market has an arbitern public market id")
                                .into(),
                            pair: long_pair,
                        },
                        short: ArbiternOpportunityLegView {
                            market: arbitern_formula_market_id(short.venue, short.market_type)
                                .expect("catalog market has an arbitern public market id")
                                .into(),
                            pair: short_pair,
                        },
                        metrics: values
                            .metrics
                            .into_iter()
                            .map(|value| {
                                value.map_or(serde_json::Value::Null, normalized_decimal_json)
                            })
                            .collect(),
                    },
                });
            }
        }
        rows.sort_by(|left, right| opportunity_order(left, right, request.direction));
        let total = rows.len();
        let sort = rows.first().and_then(|row| row.sort);
        let items = rows
            .into_iter()
            .take(request.group_limit)
            .map(|row| row.view)
            .collect();
        groups.push(OpportunityCandidateGroup {
            key: format!("{underlying}:{name}"),
            sort,
            view: OpportunityGroupView {
                underlying,
                name,
                items,
                total,
            },
        });
    }
    groups.sort_by(|left, right| opportunity_group_order(left, right, request.direction));
    let total = groups.len();
    Ok(Json(OpportunityQueryResponse {
        items: groups
            .into_iter()
            .take(request.limit)
            .map(|group| group.view)
            .collect(),
        total,
    }))
}

pub(super) fn opportunity_order(
    left: &OpportunityCandidate,
    right: &OpportunityCandidate,
    direction: OpportunitySortDirection,
) -> std::cmp::Ordering {
    nullable_decimal_order(left.sort, right.sort, direction).then_with(|| left.key.cmp(&right.key))
}

pub(super) fn opportunity_group_order(
    left: &OpportunityCandidateGroup,
    right: &OpportunityCandidateGroup,
    direction: OpportunitySortDirection,
) -> std::cmp::Ordering {
    nullable_decimal_order(left.sort, right.sort, direction).then_with(|| left.key.cmp(&right.key))
}

pub(super) fn nullable_decimal_order(
    left: Option<Decimal>,
    right: Option<Decimal>,
    direction: OpportunitySortDirection,
) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => match direction {
            OpportunitySortDirection::Ascending => left.cmp(&right),
            OpportunitySortDirection::Descending => right.cmp(&left),
        },
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// 一个自选组合按 A=long、B=short 求出的公式指标，顺序与请求的 metrics 相同。
#[derive(Debug, Serialize)]
pub(super) struct OpportunityMetricsView {
    id: String,
    metrics: Vec<serde_json::Value>,
}

/// 自选（只看行情）组合的公式指标，供卡片显示资金费等与策略卡片相同的字段。
/// 只读内存投影和 `TickStore` 快照，没有仓位与参数，相关变量求值为空。
pub(super) async fn list_opportunity_metrics(
    State(state): State<ControlApiState>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Vec<OpportunityMetricsView>>, ApiError> {
    let pairs = raw_query_pairs(raw.as_deref());
    reject_unknown_query_fields(&pairs, &["metrics"])?;
    let expressions = take_array_query_values(&pairs, "metrics")?;
    validate_hedging_metrics(&expressions)?;
    let metrics = FormulaMetrics::parse(&expressions)
        .map_err(|error| ApiError::bad_request("invalid_formula", error.to_string()))?;
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    let tick_store = &state.tick_store;
    let mut items = Vec::new();
    for opportunity in state.projection.bootstrap().await.opportunities {
        let snapshot = |leg: &super::control_projection::OpportunityLegView| {
            tick_store.market_snapshot(arb_domain::market_pair_id(
                leg.venue,
                leg.market_type,
                &leg.instrument,
            ))
        };
        let (long, short) =
            tokio::join!(snapshot(&opportunity.a_leg), snapshot(&opportunity.b_leg));
        let leg = |market| FormulaLegInput {
            market,
            position_quantity: None,
            liquidation_price: None,
            account_liquidation_probability: None,
        };
        let values = metrics.evaluate(FormulaRuntimeInput {
            now_ns,
            now_ms: Decimal::from(now_ns / 1_000_000),
            scale: Decimal::ONE,
            price_fx: Decimal::ONE,
            params: &[],
            long: leg(long.as_ref()),
            short: leg(short.as_ref()),
        });
        items.push(OpportunityMetricsView {
            id: opportunity.id,
            metrics: values.into_iter().map(metric_view).collect(),
        });
    }
    Ok(Json(items))
}

pub(super) async fn create_opportunity(
    State(state): State<ControlApiState>,
    payload: Result<Json<CreateOpportunityRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    // 创建流程会在 OpportunityRuntime 内完成“目录解析 → desired 订阅 → 状态持久化 →
    // Worker/Projection 启动”；API 只负责解码和返回创建后的定义。
    let Json(request) = payload.map_err(|_| {
        ApiError::bad_request(
            "invalid_json",
            "机会请求格式无效，请检查两个市场和关键点阈值。",
        )
    })?;
    let created = state.opportunities.create(request.into()).await?;
    Ok((
        StatusCode::CREATED,
        Json(OpportunityDefinitionView::from(created)),
    ))
}

pub(super) async fn update_opportunity(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    payload: Result<Json<CreateOpportunityRequest>, JsonRejection>,
) -> Result<Json<OpportunityDefinitionView>, ApiError> {
    // 更新复用创建请求结构，但保留服务端分配的监控 ID；运行时负责持久化替换、任务
    // 切换和失败回滚，HTTP 层不模拟“先删后建”。
    let Json(request) = payload.map_err(|_| {
        ApiError::bad_request(
            "invalid_json",
            "监控更新格式无效，请检查两个市场和关键点阈值。",
        )
    })?;
    Ok(Json(
        state
            .opportunities
            .update(&id, request.into())
            .await?
            .into(),
    ))
}

pub(super) async fn delete_opportunity(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.opportunities.delete(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OpportunitySortDirection {
    Ascending,
    Descending,
}

fn default_opportunity_limit() -> usize {
    20
}

fn default_opportunity_group_limit() -> usize {
    3
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
/// 机会查询 DTO 的数字仍以十进制字符串/领域 Decimal 解析，避免 JSON 浮点精度损失。
pub(super) struct OpportunityQueryRequest {
    #[serde(default)]
    pub(super) search: String,
    #[serde(default)]
    pub(super) metrics: Vec<String>,
    pub(super) sort: String,
    #[serde(default = "default_opportunity_direction")]
    pub(super) direction: OpportunitySortDirection,
    #[serde(default)]
    pub(super) filter: Option<String>,
    #[serde(default)]
    pub(super) underlyings: Vec<String>,
    #[serde(default)]
    pub(super) quotes: Vec<String>,
    #[serde(default = "default_opportunity_limit")]
    pub(super) limit: usize,
    #[serde(default = "default_opportunity_group_limit")]
    pub(super) group_limit: usize,
}

const fn default_opportunity_direction() -> OpportunitySortDirection {
    OpportunitySortDirection::Descending
}

#[derive(Debug, Serialize)]
/// 机会查询响应按 underlying/name 分组；items 是已拥有新鲜双腿快照的可计算候选。
pub(super) struct OpportunityQueryResponse {
    pub(super) items: Vec<OpportunityGroupView>,
    pub(super) total: usize,
}

#[derive(Debug, Serialize)]
pub(super) struct OpportunityGroupView {
    pub(super) underlying: String,
    pub(super) name: String,
    pub(super) items: Vec<OpportunityPairView>,
    pub(super) total: usize,
}

#[derive(Debug, Serialize)]
pub(super) struct OpportunityPairView {
    pub(super) long: ArbiternOpportunityLegView,
    pub(super) short: ArbiternOpportunityLegView,
    pub(super) metrics: Vec<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub(super) struct ArbiternOpportunityLegView {
    pub(super) market: String,
    pub(super) pair: ArbiternPairView,
}

pub(super) struct OpportunityCandidate {
    pub(super) key: String,
    pub(super) sort: Option<Decimal>,
    pub(super) view: OpportunityPairView,
}

pub(super) struct OpportunityCandidateGroup {
    pub(super) key: String,
    pub(super) sort: Option<Decimal>,
    pub(super) view: OpportunityGroupView,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateOpportunityRequest {
    pub(super) first: CreateOpportunityLeg,
    pub(super) second: CreateOpportunityLeg,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    pub(super) key_spread_threshold_bps: Option<Decimal>,
    /// 不同标的组合的比值回归基准（加入自选时的两腿比值），只用于展示。
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    pub(super) regression_ratio: Option<Decimal>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateOpportunityLeg {
    pub(super) venue: Venue,
    pub(super) market_type: MarketType,
    pub(super) instrument: String,
}

#[derive(Debug, Clone, Serialize)]
/// 创建机会/策略时返回的稳定注册市场视图，不代表账户产品或当前行情已可用。
pub(super) struct RegisteredMarketView {
    pub(super) venue: Venue,
    pub(super) market_type: MarketType,
    pub(super) instrument: String,
}

#[derive(Debug, Clone, Serialize)]
/// 去重后的公开目录路由，仅用于初始化 Venue/MarketType 选择器。
pub(super) struct MarketRouteView {
    pub(super) venue: Venue,
    pub(super) market_type: MarketType,
}

#[derive(Default, Deserialize)]
pub(super) struct CatalogSearchQuery {
    #[serde(default)]
    pub(super) search: String,
    pub(super) cursor: Option<String>,
    pub(super) limit: Option<usize>,
    pub(super) venue: Option<Venue>,
    pub(super) market_type: Option<MarketType>,
    pub(super) kind: Option<PairMarketKind>,
}

#[derive(Serialize)]
pub(super) struct CatalogPageView {
    pub(super) version: u64,
    pub(super) total: usize,
    pub(super) items: Vec<CatalogPageItemView>,
    pub(super) cursor: Option<String>,
}

#[derive(Serialize)]
pub(super) struct CatalogPageItemView {
    #[serde(flatten)]
    pub(super) entry: PairCatalogEntry,
    pub(super) kind: PairMarketKind,
}

impl From<PairCatalogEntry> for CatalogPageItemView {
    fn from(entry: PairCatalogEntry) -> Self {
        let kind = entry.kind();
        Self { entry, kind }
    }
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[test]
    fn catalog_query_rejects_unknown_kind() {
        let uri = "/api/v1/catalog?kind=unsupported".parse().unwrap();
        assert!(Query::<CatalogSearchQuery>::try_from_uri(&uri).is_err());

        let uri = "/api/v1/catalog?kind=contract".parse().unwrap();
        let Query(query) = Query::<CatalogSearchQuery>::try_from_uri(&uri).unwrap();
        assert_eq!(query.kind, Some(PairMarketKind::Contract));
    }

    #[test]
    fn catalog_item_preserves_entry_fields_and_exposes_kind() {
        let item = CatalogPageItemView::from(PairCatalogEntry::new(
            Venue::Okx,
            MarketType::Swap,
            "BTC-USDT-SWAP",
            "BTC",
            "USDT",
        ));
        let json = serde_json::to_value(item).unwrap();
        assert_eq!(json["kind"], "contract");
        assert_eq!(json["market_type"], "swap");
        assert_eq!(json["instrument"], "BTC-USDT-SWAP");
        assert_eq!(json["base_asset"], "BTC");
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct OpportunityDefinitionView {
    pub(super) opportunity_id: String,
    pub(super) first: RegisteredMarketView,
    pub(super) second: RegisteredMarketView,
    pub(super) state: &'static str,
}

impl From<CreateOpportunityRequest> for arb_engine_core::opportunity_runtime::OpportunityRequest {
    fn from(request: CreateOpportunityRequest) -> Self {
        let leg = |market: CreateOpportunityLeg| arb_domain::PairDefinitionLeg {
            venue: market.venue,
            market_type: market.market_type,
            instrument: market.instrument,
            slippage_ticks: None,
        };
        Self {
            first: leg(request.first),
            second: leg(request.second),
            key_spread_threshold_bps: request.key_spread_threshold_bps,
            regression_ratio: request.regression_ratio,
        }
    }
}

impl From<arb_domain::PairDefinition> for OpportunityDefinitionView {
    fn from(definition: arb_domain::PairDefinition) -> Self {
        let leg = |market: arb_domain::PairDefinitionLeg| RegisteredMarketView {
            venue: market.venue,
            market_type: market.market_type,
            instrument: market.instrument,
        };
        Self {
            opportunity_id: definition.id,
            first: leg(definition.first),
            second: leg(definition.second),
            state: "starting",
        }
    }
}
