//! Venue 和产品的构造期端口。应用提供凭据和运行依赖，工厂返回领域发现结果或独立产品端口。
//! 本模块不选择启用的账户产品，也不负责管线、监督任务或下单生命周期。

use crate::{
    AccountDataError, AccountEventStreamPort, AccountSnapshotPort, AdapterStatus,
    ExecutionHistoryPort, MarketDataAdapter, OrderExecutionPort, OrderPreparationPort,
    OrderRecoveryPort, PairCatalogPort,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, InstrumentMetadata, MarketType, Venue};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::Arc,
};
use tokio::sync::{mpsc, watch};

pub struct CredentialField {
    pub name: &'static str,
    pub secret: bool,
    pub optional: bool,
}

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

pub struct CredentialSchema {
    pub profile: CredentialProfile,
    pub fields: &'static [CredentialField],
}

impl CredentialSchema {
    const API_KEY: CredentialField = CredentialField {
        name: "api_key",
        secret: true,
        optional: false,
    };
    const API_SECRET: CredentialField = CredentialField {
        name: "api_secret",
        secret: true,
        optional: false,
    };
    const PASSPHRASE: CredentialField = CredentialField {
        name: "passphrase",
        secret: true,
        optional: false,
    };

    pub const KEY_SECRET: Self = Self {
        profile: CredentialProfile::ApiKeySecret,
        fields: &[Self::API_KEY, Self::API_SECRET],
    };
    pub const KEY_SECRET_PASSPHRASE: Self = Self {
        profile: CredentialProfile::ApiKeySecretPassphrase,
        fields: &[Self::API_KEY, Self::API_SECRET, Self::PASSPHRASE],
    };
    pub const TWO_KEY_PAIRS: Self = Self {
        profile: CredentialProfile::Kraken,
        fields: &[
            Self::API_KEY,
            Self::API_SECRET,
            CredentialField {
                name: "futures_api_key",
                secret: true,
                optional: false,
            },
            CredentialField {
                name: "futures_api_secret",
                secret: true,
                optional: false,
            },
        ],
    };
}

#[derive(Default)]
pub struct VenueCredentials(HashMap<&'static str, String>);

impl VenueCredentials {
    #[must_use]
    pub fn new(fields: impl IntoIterator<Item = (&'static str, String)>) -> Self {
        Self(fields.into_iter().collect())
    }

    #[must_use]
    pub fn get(&self, field: &str) -> Option<&str> {
        self.0.get(field).map(String::as_str)
    }
}

impl fmt::Debug for VenueCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VenueCredentials([redacted])")
    }
}

pub struct MarketDataContext {
    pub status: mpsc::Sender<AdapterStatus>,
    pub scan_instruments: Option<watch::Receiver<HashSet<String>>>,
}

pub struct AccountFactoryContext<'a> {
    pub account_id: &'a str,
    pub wallet_profile: AccountWalletProfile,
    pub metadata: &'a [InstrumentMetadata],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionPurpose {
    Trading,
    Recovery,
}

pub struct ExecutionContext<'a> {
    pub account: AccountFactoryContext<'a>,
    pub instruments: &'a [String],
    pub purpose: ExecutionPurpose,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountWalletEquityKind {
    Futures,
    Spot,
    Unified,
    Stock,
    CrossExchange,
    Shared,
    OnChain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProductCapabilities {
    pub market_data: bool,
    pub account: bool,
    pub execution: bool,
}

pub struct AccountPorts {
    pub snapshot: Arc<dyn AccountSnapshotPort>,
    pub stream: Arc<dyn AccountEventStreamPort>,
}

impl AccountPorts {
    #[must_use]
    pub fn from_adapter<T: AccountSnapshotPort + AccountEventStreamPort + 'static>(
        adapter: T,
    ) -> Self {
        let adapter = Arc::new(adapter);
        Self {
            snapshot: adapter.clone(),
            stream: adapter,
        }
    }
}

pub struct ExecutionPorts {
    pub submit: Arc<dyn OrderExecutionPort>,
    pub prepare: Arc<dyn OrderPreparationPort>,
    pub recovery: Arc<dyn OrderRecoveryPort>,
    pub history: Arc<dyn ExecutionHistoryPort>,
}

impl ExecutionPorts {
    #[must_use]
    pub fn from_adapter<T>(adapter: T) -> Self
    where
        T: OrderExecutionPort
            + OrderPreparationPort
            + OrderRecoveryPort
            + ExecutionHistoryPort
            + 'static,
    {
        let adapter = Arc::new(adapter);
        Self {
            submit: adapter.clone(),
            prepare: adapter.clone(),
            recovery: adapter.clone(),
            history: adapter,
        }
    }
}

/// A discovery failure after authentication can still establish the account identity.
#[derive(Debug)]
pub enum DiscoveryError {
    Account(AccountDataError),
    Permission {
        code: &'static str,
        message: String,
        exchange_account_id: String,
    },
}

impl From<AccountDataError> for DiscoveryError {
    fn from(error: AccountDataError) -> Self {
        Self::Account(error)
    }
}

pub enum DiscoveryErrorKind {
    Unprocessable,
    Unavailable,
    Conflict,
    Internal,
}

pub struct DiscoveryErrorMessage {
    pub kind: DiscoveryErrorKind,
    pub code: &'static str,
    pub message: String,
}

impl DiscoveryErrorMessage {
    #[must_use]
    pub fn unprocessable(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: DiscoveryErrorKind::Unprocessable,
            code,
            message: message.into(),
        }
    }

    /// Applies the shared discovery guidance for the historical receive-window rejection.
    #[must_use]
    pub fn clock_skew(venue_label: &str, error: &AccountDataError) -> Option<Self> {
        match error {
            AccountDataError::Rejected { code, message, .. } if code == "10002" => {
                Some(Self::unprocessable(
                    "exchange_clock_out_of_sync",
                    format!(
                        "{}账户初始化失败（10002）：交易所认为请求时间戳超出接收窗口。请先同步本机系统时间，再重试。交易所返回：{}",
                        venue_label,
                        safe_exchange_message(message)
                    ),
                ))
            }
            _ => None,
        }
    }
}

#[async_trait]
pub trait VenueModule: Send + Sync {
    fn venue(&self) -> Venue;
    fn discovery_venue(&self) -> Venue {
        self.venue()
    }

    fn credential_schema(&self) -> &'static CredentialSchema;
    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort>;

    /// Maps exchange-specific guidance shared by discovery and wallet queries.
    fn account_error_message(&self, _error: &AccountDataError) -> Option<DiscoveryErrorMessage> {
        None
    }

    /// Maps discovery-only diagnostics before applying shared account guidance.
    fn discovery_error_message(&self, error: &AccountDataError) -> Option<DiscoveryErrorMessage> {
        self.account_error_message(error)
    }

    fn products(&self) -> &'static [&'static dyn ProductModule];

    /// # Errors
    ///
    /// Returns a credential, transport or product-permission failure.
    async fn discover(
        &self,
        credentials: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError>;

    /// # Errors
    ///
    /// Returns the account data error from the equity query, or an invalid request for an unsupported wallet.
    async fn wallet_equity(
        &self,
        credentials: &VenueCredentials,
        account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError>;
}

#[async_trait]
pub trait ProductModule: Send + Sync {
    fn venue(&self) -> Venue;
    fn market_type(&self) -> MarketType;
    fn runtime_name(&self) -> &'static str;
    fn capabilities(&self) -> ProductCapabilities;

    /// Whether operators may select this product when registering an account.
    fn public_account_product(&self) -> bool;
    fn account_startup_without_public_metadata(&self) -> bool;

    /// Validates metadata for account scoping, including subsequent scope checks.
    ///
    /// # Errors
    ///
    /// Returns an error when the product cannot scope its account to the supplied metadata.
    fn validate_account_metadata(
        &self,
        _metadata: &[InstrumentMetadata],
    ) -> Result<(), AccountDataError> {
        Ok(())
    }

    fn market_data(&self, ctx: MarketDataContext) -> Option<Arc<dyn MarketDataAdapter>>;

    /// # Errors
    ///
    /// Returns credential or construction errors for a supported private account factory.
    async fn account(
        &self,
        credentials: &VenueCredentials,
        ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError>;

    /// # Errors
    ///
    /// Returns credential, construction or initialization errors for a supported execution factory.
    async fn execution(
        &self,
        credentials: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError>;
}

#[must_use]
pub fn exchange_code(code: &str) -> &str {
    if code.trim().is_empty() {
        "无错误码"
    } else {
        code
    }
}

#[must_use]
pub fn safe_exchange_message(message: &str) -> String {
    // 外部错误正文只用于辅助排障：去控制字符并限制长度，且不在这里拼接任何认证载荷。
    message
        .chars()
        .filter(|character| !character.is_control())
        .take(240)
        .collect()
}

#[must_use]
pub fn transport_failure_reason(message: &str) -> &'static str {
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
