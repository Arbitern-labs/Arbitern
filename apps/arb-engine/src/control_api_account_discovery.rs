//! 通过注册表发现账户身份、产品和钱包。此处负责重试、超时与 HTTP 错误响应，交易所权限和错误码由 Adapter 解释。

use arb_ports::venue_module::{
    DiscoveryError, DiscoveryErrorKind, DiscoveryErrorMessage, VenueModule,
};

use super::{
    ACCOUNT_NETWORK_RETRY_DELAYS, ACCOUNT_VERIFY_TIMEOUT, AccountDataError, ApiError, Duration,
    Future, HashSet, MarketType, NewAccount, Result, StatusCode, Venue, supported_account_route,
};

pub(super) fn validate_supported_account_route(
    venue: Venue,
    market_type: MarketType,
) -> Result<(), ApiError> {
    if market_type == MarketType::CoinmFutures {
        return Err(ApiError::bad_request(
            "coinm_temporarily_unsupported",
            "当前版本暂不接入币本位合约。",
        ));
    }
    if supported_account_route(venue, market_type).is_some() {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "unsupported_account_route",
            "该交易所市场尚未提供账户快照适配器。",
        ))
    }
}

pub(super) fn validate_supported_account_routes(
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
        validate_supported_account_route(venue, *market_type)?;
    }
    Ok(())
}

pub(super) async fn retry_discovery_transport<T, Request, RequestFuture>(
    venue: Venue,
    stage: &'static str,
    mut request: Request,
    delays: &[Duration],
) -> Result<T, DiscoveryError>
where
    Request: FnMut() -> RequestFuture,
    RequestFuture: Future<Output = Result<T, DiscoveryError>>,
{
    // Request 闭包在每次尝试重新构造签名/请求，不能缓存可能已过期的 timestamp。仅
    // Transport 走退避，Rejected/Authentication/InvalidRequest 立即返回给上层分类。
    for (attempt, delay) in delays.iter().enumerate() {
        let result = request().await;
        let Err(DiscoveryError::Account(AccountDataError::Transport(message))) = &result else {
            return result;
        };
        tracing::warn!(
            venue = ?venue,
            stage,
            attempt = attempt + 1,
            reason = transport_failure_reason(message),
            "account verification transport failed; retrying"
        );
        tokio::time::sleep(*delay).await;
    }
    request().await
}

pub(crate) use arb_domain::AccountDiscovery;

pub(super) async fn discover_account_routes(
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let module = crate::venue_registry::venue_module(account.venue)
        .expect("every account venue must have a registry module");
    discover_registered_routes(module, account).await
}

/// v1/v2 账户升级后的单次启动发现入口。
///
/// 旧格式把用户 alias 当成交易所账户 ID；只有重新执行与 `account.add` 完全相同的
/// Venue 账户发现，才能取得权威账户 ID 和产品集合。这里把
/// HTTP 层错误收敛为不含请求签名、凭据或第三方响应体的操作员消息，供装配根记录。
pub(crate) async fn rediscover_persisted_account(
    account: &mut NewAccount,
) -> Result<AccountDiscovery, String> {
    match discover_account_routes(account).await {
        Ok(discovery) => Ok(discovery),
        Err(error) => Err(format!("{} ({})", error.message, error.code)),
    }
}

async fn discover_registered_routes(
    module: &dyn VenueModule,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let venue = module.discovery_venue();

    let credentials = account
        .secrets
        .venue_credentials(module.credential_schema());
    match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_discovery_transport(
            venue,
            "capability_discovery",
            || module.discover(&credentials),
            &ACCOUNT_NETWORK_RETRY_DELAYS,
        ),
    )
    .await
    {
        Ok(Ok(mut discovery)) => {
            if let Some(id) = discovery.exchange_account_id.take() {
                account.exchange_account_id = id;
            }
            Ok(discovery)
        }
        Ok(Err(DiscoveryError::Permission {
            code,
            message,
            exchange_account_id,
        })) => {
            account.exchange_account_id = exchange_account_id;
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                message,
            ))
        }
        Ok(Err(DiscoveryError::Account(error))) => Err(module
            .discovery_error_message(&error)
            .map_or_else(|| generic_account_error(venue, error), discovery_api_error)),
        Err(_) => Err(account_discovery_timeout(venue)),
    }
}

pub(super) fn account_discovery_timeout(venue: Venue) -> ApiError {
    ApiError::new(
        StatusCode::GATEWAY_TIMEOUT,
        "verification_timeout",
        format!(
            "{}账户身份与产品权限检查超过 15 秒，请检查网络、代理或本机时间后重试。",
            venue_label(venue)
        ),
    )
}

fn discovery_api_error(mapped: DiscoveryErrorMessage) -> ApiError {
    let status = match mapped.kind {
        DiscoveryErrorKind::Unprocessable => StatusCode::UNPROCESSABLE_ENTITY,
        DiscoveryErrorKind::Unavailable => StatusCode::BAD_GATEWAY,
        DiscoveryErrorKind::Conflict => StatusCode::CONFLICT,
        DiscoveryErrorKind::Internal => return ApiError::internal(anyhow::anyhow!(mapped.message)),
    };
    ApiError::new(status, mapped.code, mapped.message)
}

pub(super) fn map_account_discovery_error(venue: Venue, error: AccountDataError) -> ApiError {
    crate::venue_registry::venue_module(venue)
        .and_then(|module| module.account_error_message(&error))
        .map_or_else(|| generic_account_error(venue, error), discovery_api_error)
}

fn generic_account_error(venue: Venue, error: AccountDataError) -> ApiError {
    if let Some(mapped) = DiscoveryErrorMessage::clock_skew(venue_label(venue), &error) {
        return discovery_api_error(mapped);
    }
    match error {
        AccountDataError::Rejected { code, message, .. } => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "account_discovery_rejected",
            format!(
                "{}账户初始化被拒绝（{}）：{}。API Key/Secret 已进入交易所验证阶段，请检查 Key 状态、交易权限和 IP 白名单。",
                venue_label(venue),
                exchange_code(&code),
                safe_exchange_message(&message)
            ),
        ),
        AccountDataError::Authentication(_) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "account_discovery_signature_failed",
            format!(
                "{} API 签名无法生成：请确认 API Key 和 Secret 完整且没有首尾空格。",
                venue_label(venue)
            ),
        ),
        AccountDataError::Transport(message) => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "account_discovery_unavailable",
            format!(
                "{}账户能力接口已自动重试但仍失败：{}；尚未完成 API Key 与产品权限检查，请检查代理/Fake-IP 链路后重试。",
                venue_label(venue),
                transport_failure_reason(&message)
            ),
        ),
        AccountDataError::InvalidRequest(message) => ApiError::new(
            StatusCode::CONFLICT,
            "account_discovery_invalid",
            safe_exchange_message(&message),
        ),
        AccountDataError::FactConsumerUnavailable | AccountDataError::UnexpectedStreamEnd => {
            ApiError::internal(anyhow::anyhow!("unexpected account discovery state"))
        }
    }
}

const fn venue_label(venue: Venue) -> &'static str {
    match venue {
        Venue::Binance => "Binance",
        Venue::Okx => "OKX",
        Venue::Bybit => "Bybit",
        Venue::Bitget => "Bitget",
        Venue::Gate => "Gate",
        Venue::GateCrossEx => "Gate CrossEx",
        Venue::Hyperliquid => "Hyperliquid",
        Venue::Aster => "Aster",
        Venue::Kraken => "Kraken",
    }
}

pub(super) use arb_ports::venue_module::{
    exchange_code, safe_exchange_message, transport_failure_reason,
};
