//! 控制面账户发现的市场参数校验及 HTTP 错误映射。
//
//! 这里将共享发现结果转换为控制 API 状态码，并检查请求中的产品列表；
//! 发现重试、身份回填和启用市场选择由共享账户发现模块负责。

use arb_ports::venue_module::DiscoveryErrorKind;

use arb_engine_core::account_discovery::{AccountDiscoveryFailure, account_error_message};

use super::{
    AccountDataError, ApiError, ControlApiState, HashSet, MarketType, StatusCode,
    SupportedAccountRoute, Venue, supported_account_route,
};

pub(super) fn validate_supported_account_route(
    routes: &[SupportedAccountRoute],
    venue: Venue,
    market_type: MarketType,
) -> Result<(), ApiError> {
    if market_type == MarketType::CoinmFutures {
        return Err(ApiError::bad_request(
            "coinm_temporarily_unsupported",
            "当前版本暂不接入币本位合约。",
        ));
    }
    if supported_account_route(routes, venue, market_type).is_some() {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "unsupported_account_route",
            "该交易所市场尚未提供账户快照适配器。",
        ))
    }
}

impl ControlApiState {
    pub(super) fn validate_enabled_markets(
        &self,
        venue: Venue,
        enabled_markets: &[MarketType],
    ) -> Result<(), ApiError> {
        validate_enabled_markets(&self.account_routes, venue, enabled_markets)
    }
}

pub(super) fn validate_enabled_markets(
    routes: &[SupportedAccountRoute],
    venue: Venue,
    enabled_markets: &[MarketType],
) -> Result<(), ApiError> {
    // arbitern update 只要求数组元素唯一且属于 Venue；空数组表示保留账户但停用全部产品。
    let unique = enabled_markets.iter().copied().collect::<HashSet<_>>();
    if unique.len() != enabled_markets.len() {
        return Err(ApiError::bad_request(
            "duplicate_enabled_market",
            "账户市场不能重复。",
        ));
    }
    for market_type in enabled_markets {
        validate_supported_account_route(routes, venue, *market_type)?;
    }
    Ok(())
}

impl From<AccountDiscoveryFailure> for ApiError {
    fn from(error: AccountDiscoveryFailure) -> Self {
        let status = match &error {
            AccountDiscoveryFailure::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
            AccountDiscoveryFailure::Failed(message) => match message.kind {
                DiscoveryErrorKind::Unprocessable => StatusCode::UNPROCESSABLE_ENTITY,
                DiscoveryErrorKind::Unavailable => StatusCode::BAD_GATEWAY,
                DiscoveryErrorKind::Conflict => StatusCode::CONFLICT,
                DiscoveryErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            },
        };
        let (code, message) = error.into_public_message();
        Self::new(status, code, message)
    }
}

pub(super) fn map_account_discovery_error(
    venue_module: super::VenueLookup,
    venue: Venue,
    error: AccountDataError,
) -> ApiError {
    AccountDiscoveryFailure::from(account_error_message(venue_module, venue, error)).into()
}
