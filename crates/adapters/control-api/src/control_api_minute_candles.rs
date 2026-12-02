//! 控制台公開歷史路由。解析本地目錄中的品種並調用共用查詢服務；快取與窗口規則由服務擁有。

use super::{
    ApiError, ControlApiState, Json, Query, State, arbitern_formula_market_route, unix_timestamp_ns,
};
use arb_domain::{MarketChannel, Subscription};
use arb_engine_core::PairCatalogStore;
use arb_history_service::HistoryService;
use arb_history_service::{CandleInterval, MinuteCandlesView};
use arb_ports::ControlMarketQuery;
use axum::extract::FromRef;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct CoreHistoryState {
    pub(super) pair_catalog: Arc<PairCatalogStore>,
    pub(super) market_queries: Arc<dyn ControlMarketQuery>,
    pub(super) history: Arc<HistoryService>,
}

impl FromRef<ControlApiState> for CoreHistoryState {
    fn from_ref(state: &ControlApiState) -> Self {
        Self {
            pair_catalog: state.pair_catalog.clone(),
            market_queries: state.market_queries.clone(),
            history: state.history.clone(),
        }
    }
}

impl CoreHistoryState {
    pub(super) async fn resolve(&self, market: &str, pair: &str) -> Result<Subscription, ApiError> {
        let (venue, market_type) = arbitern_formula_market_route(market)?;
        let entry = self
            .pair_catalog
            .get(venue, market_type, pair)
            .await
            .ok_or_else(|| ApiError::not_found("unknown_pair", "币对目录未就绪"))?;
        Ok(Subscription {
            venue,
            market_type,
            instrument: entry.instrument,
            channel: MarketChannel::BestBidAsk,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MinuteCandlesQuery {
    market: String,
    pair: String,
    from: i64,
    to: i64,
    /// `1m`（默认）或 `5m`。
    interval: Option<String>,
}

pub(super) async fn get_minute_candles(
    State(state): State<CoreHistoryState>,
    Query(query): Query<MinuteCandlesQuery>,
) -> Result<Json<MinuteCandlesView>, ApiError> {
    let interval = CandleInterval::parse(query.interval.as_deref())?;
    let window = interval.window(query.from, query.to)?;
    let subscription = state.resolve(&query.market, &query.pair).await?;
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    Ok(Json(
        state
            .history
            .candles(
                state.market_queries.as_ref(),
                &subscription,
                query.market,
                interval,
                window,
                now_ns,
            )
            .await
            .map_err(|error| {
                if error.status == 501 {
                    ApiError::new(
                        super::StatusCode::SERVICE_UNAVAILABLE,
                        "minute_candles_unavailable",
                        "该市场分钟历史暂不可用",
                    )
                } else {
                    error.into()
                }
            })?,
    ))
}
