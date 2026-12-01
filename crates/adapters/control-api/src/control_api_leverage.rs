//! 按账户、市场和币对查询交易所杠杆范围，并校验控制面提交的倍数。
//! 复用产品准备端口；未运行的产品按所选合约临时只读初始化，返回脱敏模式错误；交易所请求失败时返回脱敏后的具体原因并记录一条 warn 日志；不注册路由、订阅行情、设置杠杆或下单。
//! 倍数的实际应用属于开仓 prepare，数量和持仓价值换算仍由 Engine 负责。

use super::accounts_api::arbitern_account_market_route;
use super::{
    ApiError, ArbiternLegWire, ControlApiState, HedgingLeg, Json, Query, State, StatusCode,
};
use arb_domain::{AccountScope, LeverageLimits, MarketType};
use arb_ports::OrderExecutionError;
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LeverageQuery {
    market: String,
    pair: String,
    account: String,
}

pub(super) async fn get_leverage_limits(
    State(state): State<ControlApiState>,
    Query(query): Query<LeverageQuery>,
) -> Result<Json<LeverageLimits>, ApiError> {
    let leg = HedgingLeg::try_from(ArbiternLegWire {
        market: query.market,
        pair: query.pair,
        account: query.account,
    })?;
    leverage_limits(&state, &leg).await.map(Json)
}

pub(super) async fn leverage_limits(
    state: &ControlApiState,
    leg: &HedgingLeg,
) -> Result<LeverageLimits, ApiError> {
    if !supports_leverage(leg.market_type) {
        return Err(ApiError::bad_request(
            "leverage_unsupported",
            "此市场不支持合约杠杆设置。",
        ));
    }
    if leg.account_id.trim().is_empty()
        || state
            .pair_catalog
            .get(leg.venue, leg.market_type, &leg.instrument)
            .await
            .is_none()
    {
        return Err(ApiError::bad_request(
            "invalid_leverage_leg",
            "请先选择有效的币对和执行账户。",
        ));
    }
    let wire = ArbiternLegWire::try_from(leg.clone())?;
    let account = state
        .accounts
        .list()
        .await
        .into_iter()
        .find(|account| {
            !account.disabled
                && account.exchange_account_id == leg.account_id
                && arbitern_account_market_route(&wire.market, account.venue)
                    .is_ok_and(|market| account.enabled_markets.contains(&market))
        })
        .ok_or_else(|| {
            ApiError::bad_request(
                "leverage_account_unavailable",
                "请选择已启用该市场的执行账户。",
            )
        })?;
    let limits = tokio::time::timeout(Duration::from_secs(15), async {
        let ports = if let Some(ports) = state
            .account_execution
            .resolve(
                &AccountScope {
                    venue: leg.venue,
                    account_id: leg.account_id.clone(),
                },
                leg.market_type,
            )
            .await
        {
            ports
        } else {
            // 首次创建策略时可能尚无受管行情和执行路由。复用只读初始化，不要求先交易。
            let runtime = state
                .accounts
                .runtime_account(&account.id)
                .await
                .map_err(|_| unavailable())?;
            let market = arbitern_account_market_route(&wire.market, account.venue)?;
            let route = runtime.route_with_profile(market, account.wallet_profile);
            state
                .account_factory
                .build_trading_execution(&route, std::slice::from_ref(&leg.instrument))
                .await
                .map_err(|error| {
                    ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "leverage_limits_unavailable",
                        arb_engine_core::account_runtime_error(&error.to_string()),
                    )
                })?
                .map(|ports| arb_engine_core::AccountExecutionPorts::for_account(ports, &route))
                .ok_or_else(unavailable)?
        };
        ports
            .preparation
            .leverage_limits(&leg.instrument)
            .await
            .map_err(|error| request_failed(leg, error))
    })
    .await
    .map_err(|_| {
        unavailable_with("交易所杠杆范围获取超时（15 秒），请检查本机到交易所的网络后重试。")
    })??;
    if !limits.is_valid() {
        return Err(unavailable());
    }
    Ok(limits)
}

pub(super) const fn supports_leverage(market_type: MarketType) -> bool {
    matches!(
        market_type,
        MarketType::Futures
            | MarketType::Swap
            | MarketType::UsdmFutures
            | MarketType::CrossExFutures
    )
}

fn unavailable() -> ApiError {
    unavailable_with("交易所杠杆范围获取失败，请稍后重试。")
}

fn unavailable_with(message: impl Into<String>) -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "leverage_limits_unavailable",
        message,
    )
}

/// 把准备端口的读取失败翻译成控制面错误。鉴权、网络、协议和交易所拒绝各有不同处理办法，
/// 原因脱敏后交给用户并记录日志，不再合并成同一句“稍后重试”。
fn request_failed(leg: &HedgingLeg, error: OrderExecutionError) -> ApiError {
    match error {
        OrderExecutionError::InvalidOrder(message) => {
            ApiError::bad_request("leverage_unavailable", message)
        }
        OrderExecutionError::UnsupportedMarket { detail, .. } => {
            ApiError::bad_request("leverage_unsupported", detail)
        }
        error => {
            let reason = arb_engine_core::account_runtime_error(&error.to_string());
            tracing::warn!(
                venue = ?leg.venue,
                market_type = ?leg.market_type,
                instrument = %leg.instrument,
                reason = %reason,
                "leverage limits request failed"
            );
            unavailable_with(format!("交易所杠杆范围获取失败：{reason}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leverage_query_requires_exact_account_market_and_pair() {
        let uri = "/?market=bybit-futures&pair=TESTUSDT&account=test-account"
            .parse()
            .unwrap();
        let Query(query) = Query::<LeverageQuery>::try_from_uri(&uri).unwrap();
        assert_eq!(query.pair, "TESTUSDT");
        for invalid in [
            "/?market=bybit-futures&pair=TESTUSDT",
            "/?market=bybit-futures&pair=TESTUSDT&account=test&max=100",
        ] {
            assert!(Query::<LeverageQuery>::try_from_uri(&invalid.parse().unwrap()).is_err());
        }
    }

    #[test]
    fn leverage_is_only_available_for_contract_markets() {
        assert!(supports_leverage(MarketType::Futures));
        assert!(supports_leverage(MarketType::Swap));
        assert!(supports_leverage(MarketType::UsdmFutures));
        assert!(supports_leverage(MarketType::CrossExFutures));
        assert!(!supports_leverage(MarketType::Spot));
        assert!(!supports_leverage(MarketType::CrossMargin));
        assert!(!supports_leverage(MarketType::Stock));
    }
}
