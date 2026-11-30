//! 按市场、币对与时间窗口查询交易所公开的溢价指数或已结算资金费率历史，供价差图副图回填。
//! HTTP 毫秒参数沿用分钟 K 线的窗口校验（单次最多 24 小时），经公共行情 Port 按需读取，输出升序、去重的点；
//! 不创建订阅、不写库，也不参与策略、账户或下单。没有原生公开接口的市场返回 501，不用标记价/指数价推算。

use super::minute_candles_api::minute_window;
use super::{
    ApiError, ControlApiState, Json, Query, State, StatusCode, arbitern_formula_market_route,
    unix_timestamp_ns,
};
use arb_domain::{HistoricalRatePoint, MarketChannel, Subscription};
use arb_ports::{RateHistoryKind, RateHistoryUnsupported};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RateHistoryKindView {
    Premium,
    Funding,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RateHistoryQuery {
    market: String,
    pair: String,
    kind: RateHistoryKindView,
    from: i64,
    to: i64,
}

#[derive(Debug, Serialize)]
pub(super) struct RateHistoryView {
    market: String,
    pair: String,
    kind: RateHistoryKindView,
    from: i64,
    to: i64,
    points: Vec<RatePointView>,
}

#[derive(Debug, Serialize)]
struct RatePointView {
    timestamp: i64,
    value: String,
}

pub(super) async fn get_rate_history(
    State(state): State<ControlApiState>,
    Query(query): Query<RateHistoryQuery>,
) -> Result<Json<RateHistoryView>, ApiError> {
    let (from_ns, to_ns) = minute_window(query.from, query.to)?;
    let (venue, market_type) = arbitern_formula_market_route(&query.market)?;
    let entry = state
        .pair_catalog
        .get(venue, market_type, &query.pair)
        .await
        .ok_or_else(|| ApiError::not_found("unknown_pair", "币对目录未就绪"))?;
    let subscription = Subscription {
        venue,
        market_type,
        instrument: entry.instrument,
        channel: MarketChannel::BestBidAsk,
    };
    let kind = match query.kind {
        RateHistoryKindView::Premium => RateHistoryKind::PremiumIndex,
        RateHistoryKindView::Funding => RateHistoryKind::SettledFunding,
    };
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    let points = state
        .market_pipelines
        .fetch_rate_history(&subscription, kind, from_ns, to_ns)
        .await
        .map_err(|error| {
            if error.downcast_ref::<RateHistoryUnsupported>().is_some() {
                ApiError::new(
                    StatusCode::NOT_IMPLEMENTED,
                    "rate_history_unsupported",
                    "该市场没有公开的历史数据",
                )
            } else {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "rate_history_unavailable",
                    "该市场历史暂不可用",
                )
            }
        })?;
    Ok(Json(RateHistoryView {
        market: query.market,
        pair: subscription.instrument,
        kind: query.kind,
        from: query.from,
        to: query.to,
        points: window_points(points, from_ns, to_ns, now_ns),
    }))
}

/// Keeps points in `[from, to)` that are not in the future, ordered by time, one per timestamp.
fn window_points(
    mut points: Vec<HistoricalRatePoint>,
    from_ns: i64,
    to_ns: i64,
    now_ns: i64,
) -> Vec<RatePointView> {
    points.retain(|point| point.time >= from_ns && point.time < to_ns && point.time <= now_ns);
    points.sort_by_key(|point| point.time);
    points.dedup_by_key(|point| point.time);
    points
        .into_iter()
        .map(|point| RatePointView {
            timestamp: point.time / 1_000_000,
            value: point.value.normalize().to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn rate_history_keeps_ordered_unique_past_points_in_window() {
        let point = |ms: i64, value: i64| HistoricalRatePoint {
            time: ms * 1_000_000,
            value: Decimal::new(value, 6),
        };
        let views = window_points(
            vec![
                point(3_000, 3),
                point(1_000, -1),
                point(2_000, 2),
                point(1_000, 9),
                point(0, 0),
                point(5_000, 5),
            ],
            1_000_000_000,
            6_000_000_000,
            3_000_000_000,
        );
        let got: Vec<_> = views
            .iter()
            .map(|view| (view.timestamp, view.value.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (1_000, "-0.000001"),
                (2_000, "0.000002"),
                (3_000, "0.000003")
            ]
        );
    }
}
