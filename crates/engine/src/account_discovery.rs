//! 通过已注册的 `VenueModule` 发现账户身份、产品和钱包，并提供产品准入和钱包查询。
//!
//! 本模块统一处理发现超时、传输重试、身份回填及启用市场选择，供启动恢复和控制面使用。
//! HTTP 响应、账户持久化与私有流生命周期由调用方负责。

use std::{future::Future, time::Duration};

use arb_domain::{AccountDiscovery, AccountWalletProfile, MarketType, Venue};
use arb_ports::{
    AccountDataError,
    venue_module::{
        DiscoveryError, DiscoveryErrorKind, DiscoveryErrorMessage, VenueModule, exchange_code,
        safe_exchange_message, transport_failure_reason,
    },
};

use arb_ports::account_repository::{NewAccount, RuntimeAccount};
use arb_ports::venue_module::AccountWalletEquityKind;
use rust_decimal::Decimal;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum CredentialProfile {
    /// 交易所只需要 API Key + Secret。
    ApiKeySecret,
    /// 交易所还要求独立的 passphrase。
    ApiKeySecretPassphrase,
    /// Hyperliquid 使用钱包私钥签名，并以地址/子账户标识请求。
    Hyperliquid,
    /// Aster 与 `arbitern` 一致只接收一个 EVM API Wallet 私钥。
    Aster,
    /// Kraken Spot/Futures 需要两组独立的 Key/Secret。
    Kraken,
}

impl CredentialProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApiKeySecret => "api_key_secret",
            Self::ApiKeySecretPassphrase => "api_key_secret_passphrase",
            Self::Hyperliquid => "hyperliquid",
            Self::Aster => "aster",
            Self::Kraken => "kraken",
        }
    }
}

/// 一个可被发现、验证并装配的产品级账户路由。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct SupportedAccountRoute {
    /// 外部交易所身份。
    pub venue: Venue,
    /// 该身份下允许使用的账户产品。
    pub market_type: MarketType,
    /// 保存/发现阶段应展示的凭据形状。
    pub credential_profile: CredentialProfile,
}

macro_rules! route {
    ($venue:expr, $market_type:expr, $credentials:expr) => {
        SupportedAccountRoute {
            venue: $venue,
            market_type: $market_type,
            credential_profile: $credentials,
        }
    };
}

// 该表逐项列出支持的账户 market 注册表；协议兼容别名不进入用户产品面。
pub const SUPPORTED_ACCOUNT_ROUTES: [SupportedAccountRoute; 20] = [
    route!(
        Venue::Binance,
        MarketType::Spot,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Binance,
        MarketType::UsdmFutures,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Binance,
        MarketType::Stock,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Okx,
        MarketType::Spot,
        CredentialProfile::ApiKeySecretPassphrase
    ),
    route!(
        Venue::Okx,
        MarketType::Swap,
        CredentialProfile::ApiKeySecretPassphrase
    ),
    route!(
        Venue::Bybit,
        MarketType::Spot,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Bybit,
        MarketType::Futures,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Bitget,
        MarketType::Spot,
        CredentialProfile::ApiKeySecretPassphrase
    ),
    route!(
        Venue::Bitget,
        MarketType::Futures,
        CredentialProfile::ApiKeySecretPassphrase
    ),
    route!(
        Venue::Gate,
        MarketType::Spot,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Gate,
        MarketType::Futures,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Gate,
        MarketType::Stock,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Gate,
        MarketType::CrossExFutures,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Gate,
        MarketType::CrossExSpot,
        CredentialProfile::ApiKeySecret
    ),
    route!(
        Venue::Hyperliquid,
        MarketType::Spot,
        CredentialProfile::Hyperliquid
    ),
    route!(
        Venue::Hyperliquid,
        MarketType::Futures,
        CredentialProfile::Hyperliquid
    ),
    route!(Venue::Aster, MarketType::Futures, CredentialProfile::Aster),
    route!(Venue::Aster, MarketType::Spot, CredentialProfile::Aster),
    route!(Venue::Kraken, MarketType::Spot, CredentialProfile::Kraken),
    route!(
        Venue::Kraken,
        MarketType::Futures,
        CredentialProfile::Kraken
    ),
];

#[must_use]
pub fn supported_account_route(
    venue: Venue,
    market_type: MarketType,
) -> Option<SupportedAccountRoute> {
    // 线性查表虽小但最容易审计，避免通过字符串拼接意外落到错误产品 Adapter。
    SUPPORTED_ACCOUNT_ROUTES
        .iter()
        .copied()
        .find(|route| route.venue == venue && route.market_type == market_type)
}

/// Uses the wallet family selected by the control API's discovered topology.
///
/// # Errors
/// Returns a product or request error if wallet equity cannot be read.
pub async fn wallet_equity(
    venue_module: VenueLookup,
    account: &RuntimeAccount,
    wallet_profile: AccountWalletProfile,
    kind: AccountWalletEquityKind,
) -> Result<Decimal, AccountDataError> {
    let module = venue_module(account.venue).ok_or_else(|| {
        AccountDataError::InvalidRequest(format!(
            "unsupported arbitern wallet equity route {:?}/{wallet_profile:?}/{kind:?}",
            account.venue
        ))
    })?;
    module
        .wallet_equity(
            &account
                .secrets
                .venue_credentials(module.credential_schema()),
            &account.account_id,
            wallet_profile,
            kind,
        )
        .await
}

const ACCOUNT_VERIFY_TIMEOUT: Duration = Duration::from_secs(15);
// 两次退避计入同一个发现超时。
const ACCOUNT_NETWORK_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(250), Duration::from_millis(750)];

pub type VenueLookup = fn(Venue) -> Option<&'static dyn VenueModule>;

pub enum AccountDiscoveryFailure {
    Timeout(Venue),
    Failed(DiscoveryErrorMessage),
}

impl From<DiscoveryErrorMessage> for AccountDiscoveryFailure {
    fn from(message: DiscoveryErrorMessage) -> Self {
        Self::Failed(message)
    }
}

impl AccountDiscoveryFailure {
    #[must_use]
    pub fn into_public_message(self) -> (&'static str, String) {
        match self {
            Self::Timeout(venue) => (
                "verification_timeout",
                format!(
                    "{}账户身份与产品权限检查超过 15 秒，请检查网络、代理或本机时间后重试。",
                    venue.label(),
                ),
            ),
            Self::Failed(message) if matches!(message.kind, DiscoveryErrorKind::Internal) => {
                tracing::error!(error = %message.message, "control API internal error");
                (
                    "internal_error",
                    "控制服务处理失败，请查看服务端日志。".into(),
                )
            }
            Self::Failed(message) => (message.code, message.message),
        }
    }
}

async fn retry_discovery_transport<T, Request, RequestFuture>(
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

/// Discovers routes and updates the account identity from the response.
///
/// # Errors
/// Returns a classified discovery error or a timeout.
///
/// # Panics
/// Panics if the application has no registered module for the account venue.
pub async fn discover_account_routes(
    venue_module: VenueLookup,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, AccountDiscoveryFailure> {
    let module =
        venue_module(account.venue).expect("every account venue must have a registry module");
    discover_registered_routes(module, account).await
}

async fn discover_registered_routes(
    module: &dyn VenueModule,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, AccountDiscoveryFailure> {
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
            Err(DiscoveryErrorMessage::unprocessable(code, message).into())
        }
        Ok(Err(DiscoveryError::Account(error))) => Err(module
            .discovery_error_message(&error)
            .unwrap_or_else(|| generic_account_error(venue, error))
            .into()),
        Err(_) => Err(AccountDiscoveryFailure::Timeout(venue)),
    }
}

#[must_use]
pub fn account_error_message(
    venue_module: VenueLookup,
    venue: Venue,
    error: AccountDataError,
) -> DiscoveryErrorMessage {
    venue_module(venue)
        .and_then(|module| module.account_error_message(&error))
        .unwrap_or_else(|| generic_account_error(venue, error))
}

fn generic_account_error(venue: Venue, error: AccountDataError) -> DiscoveryErrorMessage {
    if let Some(mapped) = DiscoveryErrorMessage::clock_skew(venue.label(), &error) {
        return mapped;
    }
    match error {
        AccountDataError::Rejected { code, message, .. } => DiscoveryErrorMessage::unprocessable(
            "account_discovery_rejected",
            format!(
                "{}账户初始化被拒绝（{}）：{}。API Key/Secret 已进入交易所验证阶段，请检查 Key 状态、交易权限和 IP 白名单。",
                venue.label(),
                exchange_code(&code),
                safe_exchange_message(&message)
            ),
        ),
        AccountDataError::Authentication(_) => DiscoveryErrorMessage::unprocessable(
            "account_discovery_signature_failed",
            format!(
                "{} API 签名无法生成：请确认 API Key 和 Secret 完整且没有首尾空格。",
                venue.label()
            ),
        ),
        AccountDataError::Transport(message) => DiscoveryErrorMessage {
            kind: DiscoveryErrorKind::Unavailable,
            code: "account_discovery_unavailable",
            message: format!(
                "{}账户能力接口已自动重试但仍失败：{}；尚未完成 API Key 与产品权限检查，请检查代理/Fake-IP 链路后重试。",
                venue.label(),
                transport_failure_reason(&message)
            ),
        },
        AccountDataError::InvalidRequest(message) => DiscoveryErrorMessage {
            kind: DiscoveryErrorKind::Conflict,
            code: "account_discovery_invalid",
            message: safe_exchange_message(&message),
        },
        AccountDataError::FactConsumerUnavailable | AccountDataError::UnexpectedStreamEnd => {
            DiscoveryErrorMessage {
                kind: DiscoveryErrorKind::Internal,
                code: "internal_error",
                message: "unexpected account discovery state".into(),
            }
        }
    }
}

fn initially_enabled_account_markets(
    venue: Venue,
    requested: Vec<MarketType>,
    discovered: &[MarketType],
) -> Vec<MarketType> {
    // Hyperliquid 的 create 只发现 API Wallet 可交易的产品。没有显式选择时保持账户
    // Ready 但不启动账户快照/私有流；用户之后可在账户设置中从 availableMarkets 启用。
    if venue == Venue::Hyperliquid {
        requested
    } else {
        discovered.to_vec()
    }
}

#[must_use]
pub fn rediscovered_account_markets(
    venue: Venue,
    previous_exchange_id: &str,
    requested: Vec<MarketType>,
    discovered: &[MarketType],
) -> Vec<MarketType> {
    // 旧记录保留既有迁移语义；新失败记录首次验证成功时采用对应 Venue 的创建规则。
    if previous_exchange_id.is_empty() {
        initially_enabled_account_markets(venue, requested, discovered)
    } else {
        discovered.to_vec()
    }
}

/// Discovers the account identity and selects the initially enabled products.
///
/// # Errors
/// Returns a classified discovery error or a timeout.
///
/// # Panics
/// Panics if the application has no registered module for the account venue.
pub async fn discover_creation_routes(
    venue_module: VenueLookup,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, AccountDiscoveryFailure> {
    let requested = account.enabled_markets.clone();
    let discovery = discover_account_routes(venue_module, account).await?;
    account.enabled_markets =
        initially_enabled_account_markets(account.venue, requested, &discovery.markets);
    Ok(discovery)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    #[test]
    fn first_verification_keeps_hyperliquid_opt_in_without_changing_legacy_migration() {
        let discovered = vec![MarketType::Futures, MarketType::Spot];
        assert!(
            rediscovered_account_markets(Venue::Hyperliquid, "", Vec::new(), &discovered)
                .is_empty()
        );
        assert_eq!(
            rediscovered_account_markets(Venue::Hyperliquid, "legacy-id", Vec::new(), &discovered),
            discovered
        );
        assert_eq!(
            rediscovered_account_markets(Venue::Okx, "", Vec::new(), &[MarketType::Spot]),
            vec![MarketType::Spot]
        );
    }

    #[tokio::test]
    async fn account_verification_retries_transport_failures_within_the_request() {
        let attempts = Arc::new(AtomicU64::new(0));
        let result = retry_discovery_transport(
            Venue::Binance,
            "test",
            {
                let attempts = Arc::clone(&attempts);
                move || {
                    let attempt = attempts.fetch_add(1, Ordering::Relaxed);
                    async move {
                        if attempt < 2 {
                            Err(AccountDataError::Transport("connection reset".into()).into())
                        } else {
                            Ok(7_u8)
                        }
                    }
                }
            },
            &[Duration::ZERO, Duration::ZERO],
        )
        .await
        .unwrap();

        assert_eq!(result, 7);
        assert_eq!(attempts.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn account_verification_does_not_retry_exchange_rejections() {
        let attempts = Arc::new(AtomicU64::new(0));
        let error = retry_discovery_transport(
            Venue::Binance,
            "test",
            {
                let attempts = Arc::clone(&attempts);
                move || {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    async {
                        Err::<(), _>(
                            AccountDataError::Rejected {
                                status: 401,
                                code: "-2015".into(),
                                message: "rejected".into(),
                            }
                            .into(),
                        )
                    }
                }
            },
            &[Duration::ZERO, Duration::ZERO],
        )
        .await
        .unwrap_err();

        assert!(matches!(
            error,
            arb_ports::venue_module::DiscoveryError::Account(AccountDataError::Rejected { .. })
        ));
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn transport_failure_reasons_are_safe_and_actionable() {
        assert_eq!(
            transport_failure_reason("invalid JSON: error decoding response body for url"),
            "响应体被截断或不是交易所 JSON"
        );
        assert_eq!(
            transport_failure_reason("dns lookup failed"),
            "DNS/Fake-IP 解析失败"
        );
        assert_eq!(transport_failure_reason("request timed out"), "连接超时");
    }

    #[test]
    fn hyperliquid_discovery_does_not_auto_enable_account_products() {
        let discovered = vec![MarketType::Futures, MarketType::Spot];
        assert!(
            initially_enabled_account_markets(Venue::Hyperliquid, Vec::new(), &discovered)
                .is_empty()
        );
        assert_eq!(
            initially_enabled_account_markets(Venue::Binance, Vec::new(), &discovered),
            discovered
        );
    }
}
