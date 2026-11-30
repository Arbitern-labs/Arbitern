//! 账户能力发现与各 Venue 的 `arbitern` 兼容映射。输入是账户凭据和 Verifier，输出是产品能力、钱包拓扑及稳定的应用层错误；HTTP 路由不属于本模块。

use super::{
    ACCOUNT_NETWORK_RETRY_DELAYS, ACCOUNT_VERIFY_TIMEOUT, AccountDataError, AccountVerifier,
    AccountWalletProfile, ApiError, Duration, Future, HashSet, MarketType, NewAccount, Result,
    StatusCode, Venue, supported_account_route,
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

pub(super) async fn retry_account_transport<T, Request, RequestFuture>(
    venue: Venue,
    stage: &'static str,
    request: Request,
) -> Result<T, AccountDataError>
where
    Request: FnMut() -> RequestFuture,
    RequestFuture: Future<Output = Result<T, AccountDataError>>,
{
    retry_account_transport_with_delays(venue, stage, request, &ACCOUNT_NETWORK_RETRY_DELAYS).await
}

pub(super) async fn retry_account_transport_with_delays<T, Request, RequestFuture>(
    venue: Venue,
    stage: &'static str,
    mut request: Request,
    delays: &[Duration],
) -> Result<T, AccountDataError>
where
    Request: FnMut() -> RequestFuture,
    RequestFuture: Future<Output = Result<T, AccountDataError>>,
{
    // Request 闭包在每次尝试重新构造签名/请求，不能缓存可能已过期的 timestamp。仅
    // Transport 走退避，Rejected/Authentication/InvalidRequest 立即返回给上层分类。
    for (attempt, delay) in delays.iter().enumerate() {
        match request().await {
            Err(AccountDataError::Transport(message)) => {
                tracing::warn!(
                    venue = ?venue,
                    stage,
                    attempt = attempt + 1,
                    reason = transport_failure_reason(&message),
                    "account verification transport failed; retrying"
                );
                tokio::time::sleep(*delay).await;
            }
            result => return result,
        }
    }
    request().await
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct AccountDiscovery {
    pub(crate) markets: Vec<MarketType>,
    pub(crate) wallet_profile: AccountWalletProfile,
    /// 交易所报告的提现或资金划转能力；仅供后台状态和前端安全提示使用。
    pub(crate) funds_permission_enabled: bool,
}

impl AccountDiscovery {
    fn standard(markets: Vec<MarketType>) -> Self {
        Self {
            markets,
            wallet_profile: AccountWalletProfile::Standard,
            funds_permission_enabled: false,
        }
    }

    fn with_funds_permission(mut self, enabled: bool) -> Self {
        self.funds_permission_enabled = enabled;
        self
    }
}

pub(super) async fn discover_account_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    // 能力发现决定账户表单最终启用的产品集合；各 Venue 的权限字段含义不同，故保留
    // 分 Venue 函数，不能用一个“是否可交易”布尔值替代产品级语义。
    match account.venue {
        Venue::Binance => discover_binance_routes(verifier, account).await,
        Venue::Okx => discover_okx_routes(verifier, account).await,
        Venue::Bybit => discover_bybit_routes(verifier, account).await,
        Venue::Bitget => discover_bitget_routes(verifier, account).await,
        Venue::Gate | Venue::GateCrossEx => discover_gate_routes(verifier, account).await,
        Venue::Hyperliquid => discover_hyperliquid_routes(verifier, account).await,
        Venue::Aster => discover_aster_routes(verifier, account).await,
        Venue::Kraken => discover_kraken_routes(verifier, account).await,
    }
}

/// v1/v2 账户升级后的单次启动发现入口。
///
/// 旧格式把用户 alias 当成交易所账户 ID；只有重新执行与 `account.add` 完全相同的
/// Venue `create()`/能力发现，才能取得 `arbitern` 语义下的权威账户 ID 和产品集合。这里把
/// HTTP 层错误收敛为不含请求签名、凭据或第三方响应体的操作员消息，供装配根记录。
pub(crate) async fn rediscover_persisted_account(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, String> {
    match discover_account_routes(verifier, account).await {
        Ok(discovery) => Ok(discovery),
        Err(error) => Err(format!("{} ({})", error.message, error.code)),
    }
}

pub(super) async fn discover_binance_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    // Binance 先取连接诊断；Portfolio Margin 按 arbitern 直接发现三个产品，Classic 才
    // 依据 apiRestrictions 推导 Futures/Spot，并始终保留 Stock。
    let route = account.route(MarketType::Spot);
    let diagnostics = match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_account_transport(Venue::Binance, "capability_discovery", || {
            verifier.binance_connection_diagnostics(&route)
        }),
    )
    .await
    {
        Ok(Ok(diagnostics)) => diagnostics,
        Ok(Err(error)) => return Err(map_binance_diagnostics_error(error)),
        Err(_) => return Err(account_discovery_timeout(Venue::Binance)),
    };
    account
        .exchange_account_id
        .clone_from(&diagnostics.exchange_account_id);
    let markets = binance_markets_from_diagnostics(&diagnostics);
    if markets.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "binance_no_supported_products",
            format!(
                "Binance API Key 已通过基础认证，但没有发现本工具可用的账户市场；{}",
                binance_permission_summary(&diagnostics)
            ),
        ));
    }
    Ok(AccountDiscovery {
        markets,
        wallet_profile: if diagnostics.portfolio_margin_retail_enabled {
            AccountWalletProfile::BinancePortfolio
        } else {
            AccountWalletProfile::BinanceClassic
        },
        funds_permission_enabled: diagnostics.enable_withdrawals.unwrap_or(false),
    })
}

pub(super) fn binance_markets_from_diagnostics(
    diagnostics: &adapter_binance::BinanceConnectionDiagnostics,
) -> Vec<MarketType> {
    // arbitern 对 Portfolio Margin 不读取 apiRestrictions，固定发现 PAPI Futures、Spot 与
    // Stock；Classic 才用两个产品开关，且 Stock 无条件存在。
    if diagnostics.portfolio_margin_retail_enabled {
        return vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock];
    }
    let mut markets = Vec::new();
    if let Some(permissions) = diagnostics.api_permissions {
        if permissions.enable_futures {
            markets.push(MarketType::UsdmFutures);
        }
        if permissions.enable_spot_and_margin_trading {
            markets.push(MarketType::Spot);
        }
        markets.push(MarketType::Stock);
    }
    markets
}

pub(super) async fn discover_bybit_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let route = account.route(MarketType::Spot);
    let diagnostics = match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_account_transport(Venue::Bybit, "capability_discovery", || {
            verifier.bybit_connection_diagnostics(&route)
        }),
    )
    .await
    {
        Ok(Ok(diagnostics)) => diagnostics,
        Ok(Err(error)) => return Err(map_account_discovery_error(Venue::Bybit, error)),
        Err(_) => return Err(account_discovery_timeout(Venue::Bybit)),
    };
    account
        .exchange_account_id
        .clone_from(&diagnostics.exchange_account_id);
    if diagnostics.read_only {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bybit_read_only_key",
            "Bybit API Key 验证成功，但它是只读 Key。arbitern 的账户初始化要求开启 Contract/Derivatives 或 Spot 交易权限。",
        ));
    }
    let markets = bybit_markets_from_diagnostics(&diagnostics);
    if markets.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bybit_no_supported_products",
            "Bybit API Key 验证成功，但没有发现 ContractTrade、Derivatives 或 Spot 交易权限。请在 Bybit API 管理中至少启用一个需要的产品。",
        ));
    }
    Ok(AccountDiscovery::standard(markets).with_funds_permission(diagnostics.withdraw_enabled))
}

pub(super) fn bybit_markets_from_diagnostics(
    diagnostics: &adapter_bybit::BybitConnectionDiagnostics,
) -> Vec<MarketType> {
    // arbitern 只把 query-api 的 Contract/Derivatives 映射为 Futures，把 Spot 映射为 Spot；
    // 不额外调用 spot-margin endpoint，也不从共享权限猜一个 Cross Margin 产品。
    let mut markets = Vec::new();
    if diagnostics.contract_trade || diagnostics.derivatives_trade {
        // 币本位 inverse 合约明确不在当前产品范围内，因此 Bybit 的共享合约权限只发现 linear 路由。
        markets.push(MarketType::Futures);
    }
    if diagnostics.spot_trade {
        markets.push(MarketType::Spot);
    }
    markets
}

pub(super) async fn discover_okx_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let route = account.route(MarketType::Spot);
    let diagnostics = match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_account_transport(Venue::Okx, "capability_discovery", || {
            verifier.okx_connection_diagnostics(&route)
        }),
    )
    .await
    {
        Ok(Ok(diagnostics)) => diagnostics,
        Ok(Err(error)) => return Err(map_account_discovery_error(Venue::Okx, error)),
        Err(_) => return Err(account_discovery_timeout(Venue::Okx)),
    };
    account
        .exchange_account_id
        .clone_from(&diagnostics.exchange_account_id);
    if !diagnostics.can_trade {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "okx_trade_permission_missing",
            "OKX API Key 验证成功，但 perm 中没有 trade。请开启交易权限。",
        ));
    }
    Ok(
        AccountDiscovery::standard(okx_markets_from_diagnostics(&diagnostics)?)
            .with_funds_permission(diagnostics.can_withdraw),
    )
}

pub(super) fn okx_markets_from_diagnostics(
    diagnostics: &adapter_okx::OkxConnectionDiagnostics,
) -> Result<Vec<MarketType>, ApiError> {
    match diagnostics.account_level.as_str() {
        "1" => Ok(vec![MarketType::Spot]),
        "2" | "3" | "4" => Ok(vec![MarketType::Swap, MarketType::Spot]),
        _ => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "okx_account_level_unsupported",
            format!(
                "OKX 返回了不支持的账户等级 acctLv={}；已拒绝按未知模式启用交易。",
                diagnostics.account_level
            ),
        )),
    }
}

pub(super) async fn discover_bitget_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let route = account.route(MarketType::Spot);
    let diagnostics = match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_account_transport(Venue::Bitget, "capability_discovery", || {
            verifier.bitget_connection_diagnostics(&route)
        }),
    )
    .await
    {
        Ok(Ok(diagnostics)) => diagnostics,
        Ok(Err(error)) => return Err(map_account_discovery_error(Venue::Bitget, error)),
        Err(_) => return Err(account_discovery_timeout(Venue::Bitget)),
    };
    account
        .exchange_account_id
        .clone_from(&diagnostics.exchange_account_id);
    let mut markets = Vec::new();
    if diagnostics.futures_trade {
        markets.push(MarketType::Futures);
    }
    if diagnostics.spot_trade {
        markets.push(MarketType::Spot);
    }
    if markets.is_empty() {
        let required = match diagnostics.account_mode {
            adapter_bitget::BitgetAccountMode::Classic => "coow（合约）或 stow（现货）",
            adapter_bitget::BitgetAccountMode::Unified => "uta_trade",
        };
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bitget_trade_permission_missing",
            format!("Bitget API Key 验证成功，但没有 {required} 写权限。"),
        ));
    }
    Ok(AccountDiscovery {
        markets,
        wallet_profile: match diagnostics.account_mode {
            adapter_bitget::BitgetAccountMode::Classic => AccountWalletProfile::BitgetClassic,
            adapter_bitget::BitgetAccountMode::Unified => AccountWalletProfile::BitgetUnified,
        },
        funds_permission_enabled: diagnostics.withdraw_enabled,
    })
}

pub(super) async fn discover_gate_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let route = account.route(MarketType::Spot);
    let diagnostics = match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_account_transport(Venue::Gate, "capability_discovery", || {
            verifier.gate_connection_diagnostics(&route)
        }),
    )
    .await
    {
        Ok(Ok(diagnostics)) => diagnostics,
        Ok(Err(error)) => return Err(map_account_discovery_error(Venue::Gate, error)),
        Err(_) => return Err(account_discovery_timeout(Venue::Gate)),
    };
    account
        .exchange_account_id
        .clone_from(&diagnostics.exchange_account_id);
    let markets = gate_markets_from_diagnostics(&diagnostics);
    if markets.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "gate_trade_permission_missing",
            "Gate 没有发现可访问的 Spot、Futures、Stock 或 CrossEx 账户产品。",
        ));
    }
    Ok(AccountDiscovery {
        markets,
        wallet_profile: if diagnostics.unified_account {
            AccountWalletProfile::GateUnified
        } else {
            AccountWalletProfile::GateClassic
        },
        funds_permission_enabled: false,
    })
}

pub(super) fn gate_markets_from_diagnostics(
    diagnostics: &adapter_gate::GateConnectionDiagnostics,
) -> Vec<MarketType> {
    let mut markets = Vec::new();
    if diagnostics.futures_trade {
        markets.push(MarketType::Futures);
    }
    if diagnostics.spot_trade {
        markets.push(MarketType::Spot);
    }
    if diagnostics.stock_trade {
        markets.push(MarketType::Stock);
    }
    if diagnostics.cross_exchange_enabled {
        markets.push(MarketType::CrossExFutures);
        markets.push(MarketType::CrossExSpot);
    }
    markets
}

pub(super) async fn discover_hyperliquid_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let route = account.route(MarketType::Spot);
    match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_account_transport(Venue::Hyperliquid, "capability_discovery", || {
            verifier.hyperliquid_connection_diagnostics(&route)
        }),
    )
    .await
    {
        Ok(Ok(diagnostics)) => {
            account
                .exchange_account_id
                .clone_from(&diagnostics.exchange_account_id);
            Ok(AccountDiscovery::standard(vec![
                MarketType::Futures,
                MarketType::Spot,
            ]))
        }
        Ok(Err(error)) => Err(map_account_discovery_error(Venue::Hyperliquid, error)),
        Err(_) => Err(account_discovery_timeout(Venue::Hyperliquid)),
    }
}

pub(super) async fn discover_kraken_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let route = account.route(MarketType::Spot);
    match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_account_transport(Venue::Kraken, "capability_discovery", || {
            verifier.kraken_connection_diagnostics(&route)
        }),
    )
    .await
    {
        Ok(Ok(diagnostics)) => {
            account.exchange_account_id = diagnostics.exchange_account_id;
            Ok(AccountDiscovery::standard(vec![
                MarketType::Futures,
                MarketType::Spot,
            ]))
        }
        Ok(Err(error)) => Err(map_account_discovery_error(Venue::Kraken, error)),
        Err(_) => Err(account_discovery_timeout(Venue::Kraken)),
    }
}

pub(super) async fn discover_aster_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let route = account.route(MarketType::Futures);
    match tokio::time::timeout(
        ACCOUNT_VERIFY_TIMEOUT,
        retry_account_transport(Venue::Aster, "capability_discovery", || {
            verifier.aster_connection_diagnostics(&route)
        }),
    )
    .await
    {
        Ok(Ok(diagnostics)) => {
            account.exchange_account_id = diagnostics.exchange_account_id;
            Ok(AccountDiscovery::standard(vec![
                MarketType::Futures,
                MarketType::Spot,
            ]))
        }
        Ok(Err(error)) => Err(map_account_discovery_error(Venue::Aster, error)),
        Err(_) => Err(account_discovery_timeout(Venue::Aster)),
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

pub(super) fn map_binance_diagnostics_error(error: AccountDataError) -> ApiError {
    // Binance 基础诊断阶段无法可靠区分 Key、Secret、出口 IP 和读取权限，只有交易所
    // 明确的 -2008 等边界被单独命名；网络错误保留安全分类，不回传签名 URL/原文。
    match error {
        AccountDataError::Rejected { code, message, .. } if code == "-2008" => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "binance_api_key_unknown",
            format!(
                "Binance 无法识别这个 API Key（-2008）：{}。请确认填写的是 arbitern 正在使用的同一把生产环境 Key；此时尚未进入 IP 白名单和产品权限检查。",
                safe_exchange_message(&message)
            ),
        ),
        AccountDataError::Rejected { code, message, .. } => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "binance_credentials_or_ip_rejected",
            format!(
                "Binance 基础验证失败（{}）：{}。Binance 在这个阶段不会区分 API Key/Secret 错误、当前出口 IP 不在白名单或读取权限不足，请依次核对这三项。",
                exchange_code(&code),
                safe_exchange_message(&message)
            ),
        ),
        AccountDataError::Authentication(_) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "binance_signature_failed",
            "Binance API 签名无法生成：请确认 API Key 和 Secret 完整且没有首尾空格。",
        ),
        AccountDataError::Transport(message) => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "binance_diagnostics_unavailable",
            format!(
                "Binance 基础验证接口已自动重试但仍失败：{}；尚未检查 API Key、IP 白名单和权限，请检查代理/Fake-IP 链路后重试。",
                transport_failure_reason(&message)
            ),
        ),
        AccountDataError::InvalidRequest(message) => ApiError::new(
            StatusCode::CONFLICT,
            "binance_diagnostics_invalid",
            safe_exchange_message(&message),
        ),
        AccountDataError::FactConsumerUnavailable | AccountDataError::UnexpectedStreamEnd => {
            ApiError::internal(anyhow::anyhow!(
                "unexpected Binance connection diagnostics state"
            ))
        }
    }
}

// 能力发现错误按 HTTP 可行动性分层；外部消息会清理控制字符并截断后才返回。
#[expect(
    clippy::too_many_lines,
    reason = "按 Venue 集中映射发现错误，保持控制 API 的错误语义可审计"
)]
pub(super) fn map_account_discovery_error(venue: Venue, error: AccountDataError) -> ApiError {
    match error {
        AccountDataError::Rejected { code, message, .. } if venue == Venue::Aster => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "aster_wallet_rejected",
            format!(
                "Aster API Wallet 验证被拒绝（{}）：{}。请确认填写的是 arbitern 使用的同一个 API Wallet 私钥，并确认该钱包仍被交易账户授权。",
                exchange_code(&code),
                safe_exchange_message(&message)
            ),
        ),
        AccountDataError::Rejected { code, message, .. }
            if venue == Venue::Kraken && code == "kraken_spot" =>
        {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "kraken_spot_credentials_rejected",
                format!(
                    "Kraken 现货 API Key/Secret 验证失败：{}。请检查现货 Key 的 Query Funds 权限和 IP 限制。",
                    safe_exchange_message(&message)
                ),
            )
        }
        AccountDataError::Rejected { code, message, .. }
            if venue == Venue::Kraken && code == "kraken_futures" =>
        {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "kraken_futures_credentials_rejected",
                format!(
                    "Kraken Futures API Key/Secret 验证失败：{}。请检查期货 Key 的 General API Full Access/只读账户历史权限和 IP 限制。",
                    safe_exchange_message(&message)
                ),
            )
        }
        AccountDataError::Rejected { code, message, .. }
            if venue == Venue::Hyperliquid && code.starts_with("hyperliquid_") =>
        {
            let guidance = match code.as_str() {
                "hyperliquid_account_mismatch" => {
                    "账户地址不是该私钥对应的主账户，也不是该主账户的子账户；不要填写 API Wallet 地址。"
                }
                "hyperliquid_agent_expired" => {
                    "API Wallet 授权已经过期，请在 Hyperliquid 重新生成并授权新的 API Wallet。"
                }
                "hyperliquid_unapproved_key" => {
                    "私钥派生地址不是有效的已授权 API Wallet，且该直签地址没有可用账户余额。"
                }
                "hyperliquid_invalid_signer_role" => {
                    "填写的私钥属于子账户或 vault；请使用主账户授权的 API Wallet 私钥。"
                }
                "hyperliquid_role_data_missing" => {
                    "交易所返回的 API Wallet owner 信息不完整，请确认 Wallet 仍在 API 页面中有效。"
                }
                _ => "请核对主账户/子账户地址与 API Wallet 私钥的归属关系。",
            };
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "hyperliquid_wallet_relationship_invalid",
                format!(
                    "Hyperliquid API Wallet 与账户关系检查失败（{}）：{}。{}",
                    exchange_code(&code),
                    safe_exchange_message(&message),
                    guidance
                ),
            )
        }
        AccountDataError::Rejected { code, .. } if venue == Venue::Okx && code == "50112" => {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "exchange_timestamp_invalid",
                "OKX 请求时间戳格式无效（50112）：OK-ACCESS-TIMESTAMP 必须为 UTC 毫秒格式。这是客户端认证请求格式问题，请更新并重启后端后重试。",
            )
        }
        AccountDataError::Rejected { code, message, .. } if code == "10002" => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "exchange_clock_out_of_sync",
            format!(
                "{}账户初始化失败（10002）：交易所认为请求时间戳超出接收窗口。请先同步本机系统时间，再重试。交易所返回：{}",
                venue_label(venue),
                safe_exchange_message(&message)
            ),
        ),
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
        AccountDataError::Authentication(_) if venue == Venue::Aster => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "aster_private_key_invalid",
            "Aster API Wallet 私钥无法解析或签名：必须是 0x 开头的 32 字节 secp256k1 私钥，且不能包含空格。",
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

pub(super) fn binance_permission_summary(
    diagnostics: &adapter_binance::BinanceConnectionDiagnostics,
) -> String {
    let markets = binance_markets_from_diagnostics(diagnostics);
    format!(
        "当前检测：统一账户{}、现货{}、股票{}、U 本位交易{}、提现{}",
        check_mark(diagnostics.portfolio_margin_retail_enabled),
        check_mark(markets.contains(&MarketType::Spot)),
        check_mark(markets.contains(&MarketType::Stock)),
        check_mark(markets.contains(&MarketType::UsdmFutures)),
        optional_check_mark(diagnostics.enable_withdrawals),
    )
}

const fn optional_check_mark(enabled: Option<bool>) -> &'static str {
    match enabled {
        Some(enabled) => check_mark(enabled),
        None => "未检查",
    }
}

const fn check_mark(enabled: bool) -> &'static str {
    if enabled { "✓" } else { "✗" }
}

pub(super) fn exchange_code(code: &str) -> &str {
    if code.trim().is_empty() {
        "无错误码"
    } else {
        code
    }
}

pub(super) fn safe_exchange_message(message: &str) -> String {
    // 外部错误正文只用于辅助排障：去控制字符并限制长度，且不在这里拼接任何认证载荷。
    message
        .chars()
        .filter(|character| !character.is_control())
        .take(240)
        .collect()
}

pub(super) fn transport_failure_reason(message: &str) -> &'static str {
    // 只返回可行动的粗粒度网络类别，避免错误响应泄露代理地址、请求 URL 或响应正文。
    let normalized = message.to_ascii_lowercase();
    if normalized.contains("timed out") || normalized.contains("timeout") {
        "连接超时"
    } else if normalized.contains("connection reset")
        || normalized.contains("connection closed")
        || normalized.contains("broken pipe")
    {
        "连接被代理或上游重置"
    } else if normalized.contains("invalid json")
        || normalized.contains("decoding response")
        || normalized.contains("response body")
        || normalized.contains("body error")
    {
        "响应体被截断或不是交易所 JSON"
    } else if normalized.contains("dns")
        || normalized.contains("resolve")
        || normalized.contains("name or service")
    {
        "DNS/Fake-IP 解析失败"
    } else if normalized.contains("tls")
        || normalized.contains("certificate")
        || normalized.contains("handshake")
    {
        "TLS 握手失败"
    } else {
        "网络连接未完成"
    }
}
