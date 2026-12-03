//! 控制面健康、真实下单耗时、Store 调试、账本记录和操作日志查询。
//!
//! 本模块只读各服务快照并生成诊断协议；认证、业务资源写入和核心运行时不属于本模块。

use super::control_projection::{ControlBootstrap, RecordView};
use super::{
    ALL_OPERATOR_LOG_LEVELS, AccountControlView, AccountRuntimeSummary, ApiError, Arc, BTreeMap,
    CONTROL_RECORD_LIMIT, ControlApiState, Deserialize, HashMap, HistoricalRateType, Json,
    LedgerFact, LedgerFactKind, LedgerService, MarketKey, MarketStore, OperatorLogCursor,
    OperatorLogLevel, OperatorLogPage, OperatorLogQuery, OperatorLogRecord, PairCatalogStore,
    PersistedLedgerEvent, RawQuery, ReferenceData, Result, Serialize, State, TickStore, TickType,
    Venue, decode_arbitern_cursor, encode_arbitern_cursor, map_operator_state_error, now_rfc3339,
    parse_query_limit, raw_query_pairs, reject_unknown_query_fields, take_array_query_values,
    take_single_query_value, timestamp_ns_rfc3339,
};
use arb_engine_core::{AccountExecutionRegistry, OrderLatencyStatus};
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, header},
    response::Response,
};
use futures_util::stream;
use std::io;

pub(super) async fn health(State(state): State<ControlApiState>) -> Json<HealthView> {
    // 只有账户同步和至少一个账户级执行产品同时就绪时才报告可交易；HTTP 存活本身不
    // 代表交易就绪，且不能再保留迁移前“执行未接线”的硬编码阻塞项。
    Json(
        state
            .projection
            .health(
                state.account_runtimes.summary().await,
                state.account_execution.route_count().await,
            )
            .await,
    )
}

pub(super) async fn execution_api_latency(
    State(state): State<ControlApiState>,
) -> Result<Json<ExecutionApiLatencyResponse>, ApiError> {
    Ok(Json(
        order_latency_snapshot(&state.account_execution).await?,
    ))
}

pub(super) async fn order_latency_snapshot(
    registry: &AccountExecutionRegistry,
) -> Result<ExecutionApiLatencyResponse, ApiError> {
    let samples = registry.order_latencies().await;
    let items = EXECUTION_API_VENUES
        .into_iter()
        .map(|(venue, label)| {
            let sample = samples
                .get(&venue)
                .into_iter()
                .chain(
                    (venue == Venue::Gate)
                        .then(|| samples.get(&Venue::GateCrossEx))
                        .flatten(),
                )
                .max_by_key(|(_, sample)| sample.completed_at);
            ExecutionApiLatencyView {
                venue,
                label,
                market_type: sample.map(|(market, _)| *market),
                status: sample.map_or(OrderLatencyStatus::NoSample, |(_, sample)| sample.status),
                rtt_ms: sample.map(|(_, sample)| sample.rtt_ms),
                measured_at: sample.and_then(|(_, sample)| {
                    sample
                        .measured_at
                        .format(&time::format_description::well_known::Rfc3339)
                        .ok()
                }),
            }
        })
        .collect();
    Ok(ExecutionApiLatencyResponse {
        generated_at: now_rfc3339().map_err(ApiError::internal)?,
        source: "order_request",
        items,
        histograms: arb_engine_core::latency_snapshot(),
    })
}

pub(super) async fn bootstrap(
    State(state): State<ControlApiState>,
) -> Result<Json<ControlBootstrap>, ApiError> {
    // bootstrap 由内存投影和最近账本事实拼成：投影保证机会/目标的一致 revision，
    // 账本单独读取避免高频事实写入拖住投影锁。两者不是同一事务快照，客户端仍以 revision
    // 和 WebSocket 的 snapshot_required 规则重新同步。
    let mut bootstrap = state.projection.bootstrap().await;
    bootstrap.records = load_record_views(&state.ledger).await?;
    Ok(Json(bootstrap))
}
#[derive(Debug, Serialize)]
pub(super) struct StoreDebugSnapshot {
    pub(super) generated_at: String,
    pub(super) tick_store: TickStoreDebugView,
    pub(super) market_store: MarketStoreDebugView,
    pub(super) data_anomalies: Vec<arb_engine_core::anomaly_tracker::ProductAnomalyCounts>,
}

#[derive(Debug, Serialize)]
pub(super) struct TickStoreDebugView {
    pub(super) value_count: usize,
    pub(super) market_count: usize,
    pub(super) markets: Vec<TickMarketDebugView>,
}

#[derive(Debug, Serialize)]
pub(super) struct TickMarketDebugView {
    pub(super) pair_id: String,
    pub(super) pair: Option<String>,
    pub(super) frame_version: String,
    pub(super) received_at_ns: Option<String>,
    pub(super) values: Vec<TickValueDebugView>,
}

#[derive(Debug, Serialize)]
pub(super) struct TickValueDebugView {
    pub(super) tick_type: TickType,
    pub(super) value: String,
    pub(super) time_ns: String,
    pub(super) timeliness_ns: String,
    pub(super) received_at_ns: Option<String>,
    pub(super) source_sequence: Option<String>,
    pub(super) frame_version: String,
}

#[derive(Debug, Serialize)]
pub(super) struct MarketStoreDebugView {
    pub(super) entry_count: usize,
    pub(super) entries: Vec<MarketEntryDebugView>,
}

#[derive(Debug, Serialize)]
pub(super) struct MarketEntryDebugView {
    pub(super) key: String,
    pub(super) pair: String,
    pub(super) kind: &'static str,
    pub(super) time_ns: String,
    pub(super) timeliness_ns: String,
    pub(super) received_at_ns: Option<String>,
    pub(super) source: String,
    pub(super) data: serde_json::Value,
}

pub(super) struct TickMarketDebugAccumulator {
    pair_id: String,
    pair: Option<String>,
    frame_version: u64,
    received_at_ns: Option<i64>,
    values: Vec<TickValueDebugView>,
}

pub(super) async fn debug_stores(
    State(state): State<ControlApiState>,
) -> Result<Json<StoreDebugSnapshot>, ApiError> {
    Ok(Json(
        build_store_debug_snapshot(&state.tick_store, &state.market_store, &state.pair_catalog)
            .await?,
    ))
}

pub(super) async fn build_store_debug_snapshot(
    tick_store: &TickStore,
    market_store: &MarketStore,
    pair_catalog: &PairCatalogStore,
) -> Result<StoreDebugSnapshot, ApiError> {
    // 仅把 Store 的只读快照翻译成显式 DTO。浏览器不会获得锁、订阅句柄、私有载荷或
    // 可写能力；调试面板关闭后也不会在服务端留下额外任务。
    let (_, catalog_entries) = pair_catalog.entries().await;
    let pair_names = catalog_entries
        .into_iter()
        .map(|entry| (entry.pair_id(), entry.identity()))
        .collect::<HashMap<_, _>>();

    let tick_snapshot = tick_store.snapshot().await;
    let value_count = tick_snapshot.len();
    let mut tick_markets = BTreeMap::<u64, TickMarketDebugAccumulator>::new();
    for (key, latest) in tick_snapshot {
        let received_at_ns = latest.time_ns.checked_add(latest.timeliness_ns);
        let market =
            tick_markets
                .entry(key.pair_id.0)
                .or_insert_with(|| TickMarketDebugAccumulator {
                    pair_id: key.pair_id.0.to_string(),
                    pair: pair_names.get(&key.pair_id).cloned(),
                    frame_version: 0,
                    received_at_ns: None,
                    values: Vec::new(),
                });
        market.frame_version = market.frame_version.max(latest.frame_version);
        market.received_at_ns = match (market.received_at_ns, received_at_ns) {
            (Some(current), Some(candidate)) => Some(current.max(candidate)),
            (None, candidate) => candidate,
            (current, None) => current,
        };
        market.values.push(TickValueDebugView {
            tick_type: key.tick_type,
            value: latest.value.value().to_string(),
            time_ns: latest.time_ns.to_string(),
            timeliness_ns: latest.timeliness_ns.to_string(),
            received_at_ns: received_at_ns.map(|value| value.to_string()),
            source_sequence: latest.source_sequence.map(|value| value.to_string()),
            frame_version: latest.frame_version.to_string(),
        });
    }
    let tick_markets = tick_markets
        .into_values()
        .map(|mut market| {
            market
                .values
                .sort_by_key(|value| value.tick_type.as_index());
            TickMarketDebugView {
                pair_id: market.pair_id,
                pair: market.pair,
                frame_version: market.frame_version.to_string(),
                received_at_ns: market.received_at_ns.map(|value| value.to_string()),
                values: market.values,
            }
        })
        .collect::<Vec<_>>();

    let market_snapshot = market_store.snapshot().await;
    let entry_count = market_snapshot.len();
    let mut market_entries = market_snapshot
        .into_iter()
        .map(|(key, event)| market_entry_debug_view(&key, event.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    market_entries.sort_by(|left, right| left.key.cmp(&right.key));

    Ok(StoreDebugSnapshot {
        generated_at: now_rfc3339().map_err(ApiError::internal)?,
        data_anomalies: market_store.anomalies().counts(),
        tick_store: TickStoreDebugView {
            value_count,
            market_count: tick_markets.len(),
            markets: tick_markets,
        },
        market_store: MarketStoreDebugView {
            entry_count,
            entries: market_entries,
        },
    })
}

pub(super) fn market_entry_debug_view(
    key: &MarketKey,
    event: &ReferenceData,
) -> Result<MarketEntryDebugView, ApiError> {
    let (key, kind, time_ns, timeliness_ns) = match (key, event) {
        (MarketKey::Instrument(pair), ReferenceData::Instrument(item)) => (
            format!("instrument:{pair}"),
            "instrument",
            item.time,
            item.timeliness,
        ),
        (MarketKey::KlineSeries { pair, interval }, ReferenceData::KlineSeries(item)) => (
            format!("kline:{pair}:{interval}"),
            "kline_series",
            item.time,
            item.timeliness,
        ),
        (
            MarketKey::HistoricalRateSeries { pair, rate_type },
            ReferenceData::HistoricalRateSeries(item),
        ) => (
            format!(
                "historical_rate:{pair}:{}",
                historical_rate_type_key(*rate_type)
            ),
            "historical_rate_series",
            item.time,
            item.timeliness,
        ),
        _ => {
            return Err(ApiError::internal(anyhow::anyhow!(
                "MarketStore key and value variants diverged"
            )));
        }
    };
    let mut data = serde_json::to_value(event).map_err(|error| ApiError::internal(error.into()))?;
    stringify_json_integers(&mut data);
    Ok(MarketEntryDebugView {
        key,
        pair: event.pair().to_owned(),
        kind,
        time_ns: time_ns.to_string(),
        timeliness_ns: timeliness_ns.to_string(),
        received_at_ns: time_ns
            .checked_add(timeliness_ns)
            .map(|value| value.to_string()),
        source: event.source().to_owned(),
        data,
    })
}

pub(super) fn stringify_json_integers(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                stringify_json_integers(item);
            }
        }
        serde_json::Value::Object(fields) => {
            for field in fields.values_mut() {
                stringify_json_integers(field);
            }
        }
        serde_json::Value::Number(number) if number.is_i64() || number.is_u64() => {
            *value = serde_json::Value::String(number.to_string());
        }
        _ => {}
    }
}

const fn historical_rate_type_key(rate_type: HistoricalRateType) -> &'static str {
    match rate_type {
        HistoricalRateType::Funding => "funding",
        HistoricalRateType::BaseBorrow => "base-borrow",
        HistoricalRateType::QuoteBorrow => "quote-borrow",
    }
}
pub(super) async fn list_account_diagnostics(
    State(state): State<ControlApiState>,
) -> Json<Vec<AccountControlView>> {
    let accounts = state.accounts.list().await;
    let mut views = Vec::with_capacity(accounts.len());
    for account in accounts {
        let runtime = state.account_runtimes.status(&account.id).await;
        let discovery_error = state.account_runtimes.discovery_failure(&account.id).await;
        views.push(AccountControlView {
            account,
            runtime,
            discovery_error,
        });
    }
    Json(views)
}
pub(super) async fn list_records(
    State(state): State<ControlApiState>,
) -> Result<Json<Vec<RecordView>>, ApiError> {
    Ok(Json(load_record_views(&state.ledger).await?))
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct LogLevelsView {
    items: Vec<OperatorLogLevel>,
}

pub(super) async fn list_log_levels() -> Json<LogLevelsView> {
    Json(LogLevelsView {
        items: operator_levels_for_filter(std::env::var("RUST_LOG").ok().as_deref()),
    })
}

pub(super) fn operator_levels_for_filter(filter: Option<&str>) -> Vec<OperatorLogLevel> {
    // arbitern 只返回 MinimumLogLevel 实际允许产生的级别。Rust 的 EnvFilter 可含多个
    // target directive，因此取其中最详细的有效级别；无配置或无有效 directive 时与
    // main 的 `info` 回退保持一致。
    let most_verbose = filter
        .into_iter()
        .flat_map(|filter| filter.split(','))
        .filter_map(|directive| directive.rsplit('=').next())
        .filter_map(|level| match level.trim().to_ascii_lowercase().as_str() {
            "trace" => Some(5_usize),
            "debug" => Some(4),
            "info" => Some(3),
            "warn" => Some(2),
            "error" => Some(1),
            "off" => Some(0),
            _ => None,
        })
        .max()
        .unwrap_or(3);
    ALL_OPERATOR_LOG_LEVELS
        .iter()
        .copied()
        .take(match most_verbose {
            0 => 0,
            level => level + 1,
        })
        .collect()
}

#[derive(Debug, Default)]
pub(super) struct LogListQuery {
    levels: Vec<OperatorLogLevel>,
    event: Option<String>,
    trace: Option<String>,
    cursor: Option<OperatorLogCursor>,
    limit: usize,
}

impl LogListQuery {
    pub(super) fn from_raw(raw: Option<&str>) -> Result<Self, ApiError> {
        let pairs = raw_query_pairs(raw);
        reject_unknown_query_fields(&pairs, &["levels", "event", "trace", "cursor", "limit"])?;
        let filters = LogFilters::from_pairs(&pairs)?;
        let cursor = decode_arbitern_cursor::<LogCursorWire>(
            take_single_query_value(&pairs, "cursor")?,
            "Log",
        )?
        .map(OperatorLogCursor::from);
        Ok(Self {
            levels: filters.levels,
            event: filters.event,
            trace: filters.trace,
            cursor,
            limit: parse_query_limit(take_single_query_value(&pairs, "limit")?, 20)?,
        })
    }

    pub(super) fn into_domain(self) -> Result<OperatorLogQuery, ApiError> {
        let query = OperatorLogQuery {
            levels: self.levels,
            event: self.event,
            trace: self.trace,
            cursor: self.cursor,
            limit: self.limit,
        };
        if !query.is_valid() {
            return Err(ApiError::bad_request(
                "invalid_log_query",
                "日志筛选、游标或分页大小无效。",
            ));
        }
        Ok(query)
    }
}

#[derive(Debug)]
struct LogFilters {
    levels: Vec<OperatorLogLevel>,
    event: Option<String>,
    trace: Option<String>,
}

impl LogFilters {
    fn from_pairs(pairs: &[(String, String)]) -> Result<Self, ApiError> {
        let raw_levels = take_array_query_values(pairs, "levels")?;
        let levels = if raw_levels.is_empty() {
            ALL_OPERATOR_LOG_LEVELS.to_vec()
        } else {
            raw_levels
                .iter()
                .map(|level| {
                    OperatorLogLevel::parse(level).ok_or_else(|| {
                        ApiError::bad_request("invalid_log_query", format!("未知日志级别：{level}"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(Self {
            levels,
            event: take_single_query_value(pairs, "event")?,
            trace: take_single_query_value(pairs, "trace")?,
        })
    }
}

#[derive(Debug)]
pub(super) struct LogExportQuery {
    levels: Vec<OperatorLogLevel>,
    event: Option<String>,
    trace: Option<String>,
}

impl LogExportQuery {
    pub(super) fn from_raw(raw: Option<&str>) -> Result<Self, ApiError> {
        let pairs = raw_query_pairs(raw);
        reject_unknown_query_fields(&pairs, &["levels", "event", "trace"])?;
        let filters = LogFilters::from_pairs(&pairs)?;
        Ok(Self {
            levels: filters.levels,
            event: filters.event,
            trace: filters.trace,
        })
    }

    pub(super) fn into_domain(self) -> Result<OperatorLogQuery, ApiError> {
        let query = OperatorLogQuery {
            levels: self.levels,
            event: self.event,
            trace: self.trace,
            cursor: None,
            limit: 200,
        };
        if !query.is_valid() {
            return Err(ApiError::bad_request(
                "invalid_log_query",
                "日志导出筛选条件无效。",
            ));
        }
        Ok(query)
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct LogCursorWire {
    pub(super) timestamp: i64,
    pub(super) id: i64,
}

impl From<OperatorLogCursor> for LogCursorWire {
    fn from(cursor: OperatorLogCursor) -> Self {
        Self {
            timestamp: cursor.timestamp,
            id: cursor.id,
        }
    }
}

impl From<LogCursorWire> for OperatorLogCursor {
    fn from(cursor: LogCursorWire) -> Self {
        Self {
            timestamp: cursor.timestamp,
            id: cursor.id,
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct OperatorLogPageView {
    items: Vec<OperatorLogRecord>,
    cursor: Option<String>,
}

pub(super) async fn list_logs(
    State(state): State<ControlApiState>,
    RawQuery(raw): RawQuery,
) -> Result<Json<OperatorLogPageView>, ApiError> {
    // 日志读取只经过 OperatorLogStatePort；分页/级别筛选留在持久化层执行，避免把历史日志
    // 全量加载进 API 进程后再过滤。
    let page = state
        .operator_logs
        .list_logs(LogListQuery::from_raw(raw.as_deref())?.into_domain()?)
        .await
        .map_err(map_operator_state_error)?;
    Ok(Json(OperatorLogPageView {
        items: page.items,
        cursor: page
            .cursor
            .map(|cursor| encode_arbitern_cursor(&LogCursorWire::from(cursor)))
            .transpose()?,
    }))
}

struct LogExportStreamState {
    operator_logs: Arc<dyn arb_ports::OperatorLogStatePort>,
    query: OperatorLogQuery,
    pending: Option<Bytes>,
    finished: bool,
}

pub(super) async fn export_logs(
    State(state): State<ControlApiState>,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let mut query = LogExportQuery::from_raw(raw.as_deref())?.into_domain()?;
    let first_page = state
        .operator_logs
        .list_logs(query.clone())
        .await
        .map_err(map_operator_state_error)?;
    let first_chunk =
        encode_log_export_page(&first_page).map_err(|error| ApiError::internal(error.into()))?;
    query.cursor = first_page.cursor;
    let stream_state = LogExportStreamState {
        operator_logs: Arc::clone(&state.operator_logs),
        query,
        pending: Some(first_chunk),
        finished: first_page.cursor.is_none(),
    };
    let body_stream = stream::unfold(stream_state, |mut state| async move {
        if let Some(chunk) = state.pending.take() {
            return Some((Ok::<_, io::Error>(chunk), state));
        }
        if state.finished {
            return None;
        }
        match state.operator_logs.list_logs(state.query.clone()).await {
            Ok(page) => match encode_log_export_page(&page) {
                Ok(chunk) => {
                    state.query.cursor = page.cursor;
                    state.finished = page.cursor.is_none();
                    Some((Ok(chunk), state))
                }
                Err(error) => {
                    tracing::error!(%error, "event log export serialization failed");
                    state.finished = true;
                    Some((Err(io::Error::other("event log export interrupted")), state))
                }
            },
            Err(error) => {
                tracing::error!(%error, "event log export storage read failed");
                state.finished = true;
                Some((Err(io::Error::other("event log export interrupted")), state))
            }
        }
    });
    let mut response = Response::new(Body::from_stream(body_stream));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=arbitern-event-logs.ndjson"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

pub(super) fn encode_log_export_page(page: &OperatorLogPage) -> Result<Bytes, serde_json::Error> {
    let mut output = Vec::new();
    for record in &page.items {
        serde_json::to_writer(&mut output, record)?;
        output.push(b'\n');
    }
    Ok(Bytes::from(output))
}
#[derive(Serialize)]
pub(super) struct HealthView {
    pub(super) status: &'static str,
    pub(super) trading_ready: bool,
    pub(super) account_management_ready: bool,
    pub(super) account_sync_ready: bool,
    pub(super) execution_products_ready: usize,
    pub(super) account_runtimes: AccountRuntimeSummary,
    pub(super) strategy_state: String,
    pub(super) blockers: Vec<&'static str>,
}

// Eight physical exchanges; Gate also includes its CrossEx account products.
const EXECUTION_API_VENUES: [(Venue, &str); 8] = [
    (Venue::Binance, "Binance"),
    (Venue::Okx, "OKX"),
    (Venue::Bybit, "Bybit"),
    (Venue::Bitget, "Bitget"),
    (Venue::Gate, "Gate"),
    (Venue::Hyperliquid, "Hyperliquid"),
    (Venue::Aster, "Aster"),
    (Venue::Kraken, "Kraken"),
];

#[derive(Serialize)]
pub(super) struct ExecutionApiLatencyResponse {
    generated_at: String,
    source: &'static str,
    items: Vec<ExecutionApiLatencyView>,
    histograms: arb_engine_core::LatencySnapshot,
}

#[derive(Serialize)]
struct ExecutionApiLatencyView {
    venue: Venue,
    label: &'static str,
    market_type: Option<arb_domain::MarketType>,
    status: OrderLatencyStatus,
    rtt_ms: Option<u64>,
    measured_at: Option<String>,
}

pub(super) fn health_readiness(
    account_runtimes: AccountRuntimeSummary,
    execution_products_ready: usize,
) -> (bool, bool, Vec<&'static str>) {
    let account_sync_ready =
        account_runtimes.total > 0 && account_runtimes.running == account_runtimes.total;
    let mut blockers = Vec::new();
    if account_runtimes.total == 0 {
        blockers.push("no_accounts");
    } else if !account_sync_ready {
        blockers.push("account_sync_not_ready");
    }
    if execution_products_ready == 0 {
        blockers.push("execution_products_not_ready");
    }
    (
        account_sync_ready,
        account_sync_ready && execution_products_ready > 0,
        blockers,
    )
}

pub(super) async fn load_record_views(ledger: &LedgerService) -> Result<Vec<RecordView>, ApiError> {
    let events = ledger
        .recent(CONTROL_RECORD_LIMIT)
        .await
        .map_err(|error| ApiError::internal(anyhow::anyhow!(error.to_string())))?;
    events.iter().map(record_view).collect()
}

pub(super) fn record_view(persisted: &PersistedLedgerEvent) -> Result<RecordView, ApiError> {
    // 账本内部有 11 类不可变事实，列表页只把它们归并为 order/fill/fee/funding/system
    // 五类展示标签；原始 fact 仍留在 LedgerService，不能通过 summary 反向恢复全部字段。
    let kind = match persisted.event.fact.kind() {
        LedgerFactKind::OrderIntent
        | LedgerFactKind::OrderRequest
        | LedgerFactKind::ExchangeAcknowledgement
        | LedgerFactKind::OrderState => "order",
        LedgerFactKind::Fill | LedgerFactKind::ForcedFillAllocation => "fill",
        LedgerFactKind::Fee => "fee",
        LedgerFactKind::Funding | LedgerFactKind::FundingAllocation => "funding",
        LedgerFactKind::BorrowRepay
        | LedgerFactKind::Interest
        | LedgerFactKind::BalanceAdjustment
        | LedgerFactKind::PositionSnapshot
        | LedgerFactKind::StrategyPositionReset => "system",
    };
    Ok(RecordView {
        id: format!("ledger-{}", persisted.sequence),
        kind,
        summary: ledger_summary(&persisted.event.fact),
        occurred_at: timestamp_ns_rfc3339(persisted.event.occurred_at_ns)
            .map_err(ApiError::internal)?,
    })
}
fn ledger_summary(fact: &LedgerFact) -> String {
    // summary 只用于首屏人类可读摘要。signed_quantity 的正负决定买卖文案，金额/数量
    // 继续用 Decimal 的字符串格式，避免浮点舍入或丢失资产单位。
    let account = fact.account();
    let prefix = format!("{} · {}", account.venue.as_str(), account.account_id);
    match fact {
        LedgerFact::OrderIntent(value) => format!(
            "{prefix} · {} · {:?} {} @ {} · 目标订单",
            value.instrument, value.side, value.quantity, value.limit_price
        ),
        LedgerFact::OrderRequest(value) => format!(
            "{prefix} · {} · {:?} {} @ {} · 已提交",
            value.order.instrument, value.order.side, value.order.quantity, value.order.limit_price
        ),
        LedgerFact::ExchangeAcknowledgement(value) => format!(
            "{prefix} · {} · 交易所已受理 {}",
            value.acknowledgement.instrument, value.acknowledgement.venue_order_id
        ),
        LedgerFact::OrderState(value) => format!(
            "{prefix} · {} · {:?} · 成交 {}/{}",
            value.instrument, value.status, value.filled_quantity, value.requested_quantity
        ),
        LedgerFact::Fill(value) => format!(
            "{prefix} · {} · {} {} @ {}",
            value.instrument,
            if value.signed_quantity.is_sign_negative() {
                "卖出"
            } else {
                "买入"
            },
            value.signed_quantity.abs(),
            value.price
        ),
        LedgerFact::Fee(value) => {
            format!(
                "{prefix} · {} · 手续费 {} {}",
                value.instrument, value.amount, value.asset
            )
        }
        LedgerFact::Funding(value) => format!(
            "{prefix} · {} · 资金费 {} {}",
            value.instrument, value.amount, value.asset
        ),
        LedgerFact::FundingAllocation(value) => format!(
            "{prefix} · {} · 资金费分账 {} 份 · 未分配 {} {}",
            value.payment.instrument,
            value.shares.len(),
            value.unallocated_amount,
            value.payment.asset
        ),
        LedgerFact::BorrowRepay(value) => format!(
            "{prefix} · {:?} {} {}",
            value.action, value.amount, value.asset
        ),
        LedgerFact::ForcedFillAllocation(value) => format!(
            "{prefix} · {} · 强平/ADL 分账 {} 份 · 未分配 {}",
            value.fill.instrument,
            value.shares.len(),
            value.unallocated_quantity
        ),
        LedgerFact::Interest(value) => {
            format!("{prefix} · 利息 {} {}", value.amount, value.asset)
        }
        LedgerFact::BalanceAdjustment(value) => format!(
            "{prefix} · 余额调整 {} {} · {}",
            value.amount, value.asset, value.reason
        ),
        LedgerFact::StrategyPositionReset(value) => format!(
            "{prefix} · {} · 卡片 {} 账务重置",
            value.instrument, value.hedging
        ),
        LedgerFact::PositionSnapshot(value) => format!(
            "{prefix} · {} · 仓位 {}",
            value.key.instrument, value.quantity
        ),
    }
}
