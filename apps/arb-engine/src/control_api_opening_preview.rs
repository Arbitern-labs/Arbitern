//! 单市场、普通逐腿限额与比值较大腿最低金额的控制面查询。
//!
//! 输入市场标识和币名，通过公共 Adapter REST 获取成交价与规则，并由 Engine 计算金额；
//! 双腿查询并发获取各腿快照。这里不读取 BBO/TTL、账户或仓位，不创建订阅、保存草稿或下单。

use super::{
    ApiError, ControlApiState, Json, Query, State, StatusCode, arbitern_formula_market_route,
};
use arb_domain::{MarketChannel, Subscription};
use arb_engine_core::{StrategistMarketInput, minimum_order_notional, minimum_pair_order_notional};
use rust_decimal::Decimal;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MinimumOrderQuery {
    market: String,
    pair: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MinimumPairOrderQuery {
    long_market: String,
    long_pair: String,
    short_market: String,
    short_pair: String,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    futures_ratio: Option<Decimal>,
}

pub(super) async fn get_minimum_order_amount(
    State(state): State<ControlApiState>,
    Query(query): Query<MinimumOrderQuery>,
) -> Result<Json<String>, ApiError> {
    let (market, _) = minimum_order_market(&state, &query.market, &query.pair).await?;
    minimum_order_notional(market)
        .map(|amount| Json(amount.normalize().to_string()))
        .ok_or_else(minimum_order_unavailable)
}

pub(super) async fn get_minimum_pair_order_amount(
    State(state): State<ControlApiState>,
    Query(query): Query<MinimumPairOrderQuery>,
) -> Result<Json<String>, ApiError> {
    if query
        .futures_ratio
        .is_some_and(|ratio| ratio <= Decimal::ZERO)
    {
        return Err(ApiError::bad_request(
            "futures_ratio_invalid",
            "持仓价值比例必须大于零。",
        ));
    }
    let ((long, long_quote), (short, short_quote)) = tokio::try_join!(
        minimum_order_market(&state, &query.long_market, &query.long_pair),
        minimum_order_market(&state, &query.short_market, &query.short_pair),
    )?;
    if arb_domain::position_amount_quote_unit(&long_quote, &short_quote).is_none() {
        return Err(ApiError::bad_request(
            "hedging_quote_asset_mismatch",
            "两腿须有相同计价币，或同为 USD 稳定币（USDT/USDC/USD/FDUSD/USD1）；开平信号按实时汇率换算，金额仍按各腿原币计。",
        ));
    }
    query
        .futures_ratio
        .map_or_else(
            || {
                minimum_pair_order_notional(
                    long,
                    short,
                    Decimal::ONE,
                    arb_domain::PairMarketKind::from_market_type(
                        arbitern_formula_market_route(&query.long_market).ok()?.1,
                    ),
                )
            },
            |ratio| arb_engine_core::minimum_futures_ratio_order_notional(long, short, ratio),
        )
        .map(|amount| Json(amount.normalize().to_string()))
        .ok_or_else(minimum_order_unavailable)
}

async fn minimum_order_market(
    state: &ControlApiState,
    market: &str,
    pair: &str,
) -> Result<(StrategistMarketInput, String), ApiError> {
    let (venue, market_type) = arbitern_formula_market_route(market)?;
    let entry = state
        .pair_catalog
        .get(venue, market_type, pair)
        .await
        .ok_or_else(|| ApiError::not_found("unknown_pair", "币对目录未就绪"))?;
    let subscription = Subscription {
        venue,
        market_type,
        instrument: entry.instrument,
        channel: MarketChannel::BestBidAsk,
    };
    let (rules, price) = state
        .market_pipelines
        .fetch_rest_snapshot(&subscription)
        .await
        .map_err(|_| minimum_order_unavailable())?;
    let market = StrategistMarketInput {
        max_quantity: rules.max_market_quantity,
        last_price: price,
        lot_size: rules.quantity_step.ok_or_else(minimum_order_unavailable)?,
        min_quantity: rules.min_quantity.unwrap_or_default(),
        min_notional: rules.min_notional.unwrap_or_default(),
    };
    Ok((market, entry.quote_asset))
}

fn minimum_order_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "minimum_order_unavailable",
        "最小金额获取失败",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_order_query_accepts_only_market_and_pair() {
        let uri = "/?market=bitget-futures&pair=TESTUSDT".parse().unwrap();
        let Query(query) = Query::<MinimumOrderQuery>::try_from_uri(&uri).unwrap();
        assert_eq!(query.market, "bitget-futures");
        assert_eq!(query.pair, "TESTUSDT");
        let invalid = "/?market=bitget-futures&pair=TESTUSDT&min_order_notional=10"
            .parse()
            .unwrap();
        assert!(Query::<MinimumOrderQuery>::try_from_uri(&invalid).is_err());
    }

    #[test]
    fn pair_minimum_query_requires_both_market_identities_without_user_prices() {
        let uri = "/?long_market=bitget-futures&long_pair=TESTUSDT&short_market=bybit-futures&short_pair=TESTUSDT"
            .parse().unwrap();
        let Query(query) = Query::<MinimumPairOrderQuery>::try_from_uri(&uri).unwrap();
        assert_eq!(query.long_market, "bitget-futures");
        assert_eq!(query.short_market, "bybit-futures");
        assert_eq!(query.long_pair, "TESTUSDT");
        assert_eq!(query.short_pair, "TESTUSDT");
        for invalid in [
            "/?long_market=bitget-futures&long_pair=TESTUSDT",
            "/?long_market=bitget-futures&long_pair=TESTUSDT&short_market=bybit-futures&short_pair=TESTUSDT&price=1",
        ] {
            assert!(
                Query::<MinimumPairOrderQuery>::try_from_uri(&invalid.parse().unwrap()).is_err()
            );
        }
    }
}
