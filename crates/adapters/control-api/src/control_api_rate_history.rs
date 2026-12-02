//! 控制台公開歷史路由。解析本地目錄中的品種並調用共用查詢服務；快取與窗口規則由服務擁有。

use super::{ApiError, CoreHistoryState, Json, Query, State, unix_timestamp_ns};
use arb_history_service::{HistoryService, HistoryWindow, RateHistoryKindView, RateHistoryView};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RateHistoryQuery {
    market: String,
    pair: String,
    kind: RateHistoryKindView,
    from: i64,
    to: i64,
}

pub(super) async fn get_rate_history(
    State(state): State<CoreHistoryState>,
    Query(query): Query<RateHistoryQuery>,
) -> Result<Json<RateHistoryView>, ApiError> {
    let window = HistoryWindow::daily(query.from, query.to)?;
    let subscription = state.resolve(&query.market, &query.pair).await?;
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    Ok(Json(
        HistoryService::rates(
            state.market_queries.as_ref(),
            &subscription,
            query.market,
            query.kind,
            window,
            now_ns,
        )
        .await?,
    ))
}
