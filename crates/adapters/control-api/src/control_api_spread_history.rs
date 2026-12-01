//! Spread History 的查询与清理 API DTO/Handler。历史采集与持久化由 SpreadHistoryRuntime/Port 负责。
//!
//! 查询周期从真实持久化的 1 分钟基础桶开始；返回同周期两腿代表 BBO 与价差 OHLC，更大
//! 周期由存储适配器聚合。API 不回填或伪造升级前缺少的 1 分钟数据。`view=line` 是画线用的
//! 轻量查询：只返回 OHLC 桶，长周期由存储的小时汇总回答。

use super::{
    ApiError, ControlApiState, Deserialize, Json, PairDefinitionKind, Query, Result,
    SPREAD_HISTORY_RETENTION_NS, Serialize, SpreadBboSnapshot, SpreadDirection, SpreadHistoryError,
    SpreadHistoryLeg, SpreadHistoryOrientation, SpreadHistoryQuery, SpreadHistorySource,
    SpreadKeyPointReason, State, map_control_state_error, normalized_decimal, unix_timestamp_ns,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SpreadHistoryHttpQuery {
    source: SpreadHistorySource,
    id: String,
    period: String,
    from: Option<i64>,
    to: Option<i64>,
    /// `view=line` 只返回画线用的 OHLC 桶，不带两腿代表价与关键点，长周期从小时汇总读取。
    view: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct SpreadHistoryView {
    source: SpreadHistorySource,
    id: String,
    period: String,
    from: i64,
    to: i64,
    buckets: Vec<SpreadHistoryBucketView>,
    price_points: Vec<SpreadHistoryPricePointView>,
    key_points: Vec<SpreadHistoryKeyPointView>,
}

#[derive(Debug, Serialize)]
pub(super) struct SpreadHistoryBucketView {
    direction: SpreadDirection,
    timestamp: i64,
    open_bps: String,
    high_bps: String,
    low_bps: String,
    close_bps: String,
    sample_count: u64,
}

#[derive(Debug, Serialize)]
pub(super) struct SpreadHistoryKeyPointView {
    direction: SpreadDirection,
    reason: SpreadKeyPointReason,
    timestamp: i64,
    spread_bps: String,
    first: SpreadBboView,
    second: SpreadBboView,
    skew_ms: i64,
}

#[derive(Debug, Serialize)]
pub(super) struct SpreadHistoryPricePointView {
    timestamp: i64,
    first: SpreadBboView,
    second: SpreadBboView,
}

#[derive(Debug, Serialize)]
pub(super) struct SpreadBboView {
    bid_price: String,
    bid_size: String,
    ask_price: String,
    ask_size: String,
    source_timestamp: i64,
    received_timestamp: i64,
}

impl From<SpreadBboSnapshot> for SpreadBboView {
    fn from(snapshot: SpreadBboSnapshot) -> Self {
        Self {
            bid_price: normalized_decimal(snapshot.bid_price),
            bid_size: normalized_decimal(snapshot.bid_size),
            ask_price: normalized_decimal(snapshot.ask_price),
            ask_size: normalized_decimal(snapshot.ask_size),
            source_timestamp: snapshot.source_at_ns / 1_000_000,
            received_timestamp: snapshot.received_at_ns / 1_000_000,
        }
    }
}

pub(super) async fn get_spread_history(
    State(state): State<ControlApiState>,
    Query(query): Query<SpreadHistoryHttpQuery>,
) -> Result<Json<SpreadHistoryView>, ApiError> {
    let (period, period_ns) = spread_history_period(&query.period)?;
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    let to_ns = query
        .to
        .map(milliseconds_to_nanoseconds)
        .transpose()?
        .unwrap_or(now_ns);
    let from_ns = query
        .from
        .map(milliseconds_to_nanoseconds)
        .transpose()?
        .unwrap_or_else(|| to_ns.saturating_sub(SPREAD_HISTORY_RETENTION_NS).max(0));
    let line_only = match query.view.as_deref() {
        None | Some("full") => false,
        Some("line") => true,
        Some(_) => {
            return Err(ApiError::bad_request(
                "invalid_spread_history_query",
                "view 只能是 line 或 full。",
            ));
        }
    };
    let orientation = current_spread_history_orientation(&state, query.source, &query.id).await?;
    let history = state
        .spread_history
        .query(SpreadHistoryQuery {
            source: query.source,
            owner_id: query.id.clone(),
            orientation,
            from_ns,
            to_ns,
            period_ns,
            line_only,
        })
        .await
        .map_err(map_spread_history_error)?;
    Ok(Json(SpreadHistoryView {
        source: query.source,
        id: query.id,
        period: period.into(),
        from: from_ns / 1_000_000,
        to: to_ns / 1_000_000,
        buckets: history
            .buckets
            .into_iter()
            .map(|bucket| SpreadHistoryBucketView {
                direction: bucket.direction,
                timestamp: bucket.bucket_start_ns / 1_000_000,
                open_bps: normalized_decimal(bucket.open_bps),
                high_bps: normalized_decimal(bucket.high_bps),
                low_bps: normalized_decimal(bucket.low_bps),
                close_bps: normalized_decimal(bucket.close_bps),
                sample_count: bucket.sample_count,
            })
            .collect(),
        price_points: history
            .price_points
            .into_iter()
            .map(|point| SpreadHistoryPricePointView {
                timestamp: point.bucket_start_ns / 1_000_000,
                first: point.first.into(),
                second: point.second.into(),
            })
            .collect(),
        key_points: history
            .key_points
            .into_iter()
            .map(|point| {
                let skew_ms = point
                    .first
                    .received_at_ns
                    .abs_diff(point.second.received_at_ns)
                    / 1_000_000;
                SpreadHistoryKeyPointView {
                    direction: point.direction,
                    reason: point.reason,
                    timestamp: point.observed_at_ns / 1_000_000,
                    spread_bps: normalized_decimal(point.spread_bps),
                    first: point.first.into(),
                    second: point.second.into(),
                    skew_ms: i64::try_from(skew_ms).unwrap_or(i64::MAX),
                }
            })
            .collect(),
    }))
}

async fn current_spread_history_orientation(
    state: &ControlApiState,
    source: SpreadHistorySource,
    owner_id: &str,
) -> Result<Option<SpreadHistoryOrientation>, ApiError> {
    match source {
        SpreadHistorySource::Hedging => Ok(state
            .control_state
            .load_hedging(owner_id)
            .await
            .map_err(map_control_state_error)?
            .map(|record| SpreadHistoryOrientation {
                first: history_leg(&record.state.hedging.long),
                second: history_leg(&record.state.hedging.short),
                scale: record.state.hedging.scale,
            })),
        SpreadHistorySource::Opportunity => Ok(state
            .control_state
            .list_pair_definitions()
            .await
            .map_err(map_control_state_error)?
            .into_iter()
            .find(|definition| {
                definition.id == owner_id && definition.kind == PairDefinitionKind::Opportunity
            })
            .map(|definition| SpreadHistoryOrientation {
                first: SpreadHistoryLeg {
                    venue: definition.first.venue,
                    market_type: definition.first.market_type,
                    instrument: definition.first.instrument,
                },
                second: SpreadHistoryLeg {
                    venue: definition.second.venue,
                    market_type: definition.second.market_type,
                    instrument: definition.second.instrument,
                },
                scale: rust_decimal::Decimal::ONE,
            })),
    }
}

fn history_leg(leg: &super::HedgingLeg) -> SpreadHistoryLeg {
    SpreadHistoryLeg {
        venue: leg.venue,
        market_type: leg.market_type,
        instrument: leg.instrument.clone(),
    }
}

#[derive(Debug, Serialize)]
pub(super) struct SpreadHistoryClearView {
    removed: u64,
}

pub(super) async fn clear_spread_history(
    State(state): State<ControlApiState>,
) -> Result<Json<SpreadHistoryClearView>, ApiError> {
    let removed = state
        .spread_history
        .clear()
        .await
        .map_err(map_spread_history_error)?;
    Ok(Json(SpreadHistoryClearView { removed }))
}

pub(super) fn spread_history_period(value: &str) -> Result<(&'static str, i64), ApiError> {
    const MINUTE_NS: i64 = 60 * 1_000_000_000;
    const HOUR_NS: i64 = 60 * MINUTE_NS;
    match value {
        "1m" => Ok(("1m", MINUTE_NS)),
        "5m" => Ok(("5m", 5 * MINUTE_NS)),
        "15m" => Ok(("15m", 15 * MINUTE_NS)),
        "30m" => Ok(("30m", 30 * MINUTE_NS)),
        "1h" => Ok(("1h", HOUR_NS)),
        "4h" => Ok(("4h", 4 * HOUR_NS)),
        "12h" => Ok(("12h", 12 * HOUR_NS)),
        "24h" | "1d" => Ok(("1d", 24 * HOUR_NS)),
        _ => Err(ApiError::bad_request(
            "invalid_spread_history_period",
            "period 只支持 1m、5m、15m、30m、1h、4h、12h、24h/1d。",
        )),
    }
}

pub(super) fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, ApiError> {
    if value < 0 {
        return Err(ApiError::bad_request(
            "invalid_spread_history_window",
            "历史时间不能为负数。",
        ));
    }
    value
        .checked_mul(1_000_000)
        .ok_or_else(|| ApiError::bad_request("invalid_spread_history_window", "历史时间超出范围。"))
}

pub(super) fn map_spread_history_error(error: SpreadHistoryError) -> ApiError {
    match error {
        SpreadHistoryError::InvalidRequest(message) => {
            ApiError::bad_request("invalid_spread_history_query", message)
        }
        SpreadHistoryError::Storage(_) | SpreadHistoryError::CorruptData(_) => {
            ApiError::internal(anyhow::anyhow!(error.to_string()))
        }
    }
}
