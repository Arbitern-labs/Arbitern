//! 逻辑账户资料的出站契约及其输入、公开视图和运行时凭据快照。
//! 调用方读取账户、写入验证结果，并按需取得明文凭据用于运行时装配。
//! 文件位置、加密、交易所发现和账户任务生命周期由实现及调用方负责。

use anyhow::{Context, Result, bail};
use arb_domain::{AccountWalletProfile, MarketType, Venue};
use serde::{Deserialize, Serialize};

#[async_trait::async_trait]
pub trait AccountRepositoryPort: Send + Sync {
    async fn list(&self) -> Vec<AccountView>;

    async fn account_count(&self) -> usize;

    async fn runtime_accounts(&self) -> Result<Vec<StoredRuntimeAccount>>;

    async fn add_verified_with_available(
        &self,
        account: NewAccount,
        available_markets: Vec<MarketType>,
        verified_at: String,
        wallet_profile: AccountWalletProfile,
        funds_permission_enabled: bool,
    ) -> Result<AccountView>;

    async fn add_unverified(&self, account: NewAccount) -> Result<AccountView>;

    async fn update_verified(
        &self,
        id: &str,
        alias: String,
        enabled_markets: Vec<MarketType>,
        disabled: bool,
    ) -> Result<AccountView>;

    async fn refresh_discovery(
        &self,
        id: &str,
        exchange_account_id: &str,
        available_markets: Vec<MarketType>,
        wallet_profile: AccountWalletProfile,
        verified_at: String,
        funds_permission_enabled: bool,
    ) -> Result<AccountView>;

    async fn remove(&self, id: &str) -> Result<AccountView>;

    async fn runtime_account(&self, id: &str) -> Result<NewAccount>;

    async fn replace_discovered_identity(
        &self,
        old_id: &str,
        account: NewAccount,
        available_markets: Vec<MarketType>,
        verified_at: String,
        wallet_profile: AccountWalletProfile,
        funds_permission_enabled: bool,
    ) -> Result<Option<AccountView>>;
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub struct AccountView {
    /// 本地逻辑账户 ID，不随启用产品变更；首次验证成功时会重绑真实身份。
    pub id: String,
    /// 凭据所属交易所；已验证账户按 Venue 和交易所账户 ID 唯一。
    pub venue: Venue,
    /// 保存时验证通过并允许运行时 fan-out 的产品集合。
    pub enabled_markets: Vec<MarketType>,
    /// 最近一次 `arbitern` Venue `create()` 发现的钱包产品；不随用户启停产品而改变。
    pub available_markets: Vec<MarketType>,
    /// 禁用只停止运行时，不删除密文和账户元数据。
    pub disabled: bool,
    /// 交易所 `create()` 返回的权威账户 ID；尚未验证成功时为空。
    pub exchange_account_id: String,
    /// 用户可读且全局唯一的账户别名。
    pub alias: String,
    /// API Key 末四位提示，过短的 Key 完全遮蔽；完整凭据永不进入视图。
    pub key_hint: String,
    /// 凭据保存后的身份与能力验证状态；连接可用性由运行时另行报告。
    pub verification_status: AccountVerificationStatus,
    /// 最近一次成功验证时间，未验证时为空，不代表当前连接仍然可用。
    pub verified_at: String,
    /// 最近一次权限发现是否看到提现或资金划转权限；只用于安全提示，不阻止交易。
    pub funds_permission_enabled: bool,
    /// `arbitern` Venue `create()` 返回并持久化的钱包/账户模式。
    pub wallet_profile: AccountWalletProfile,
}

impl AccountView {
    /// 已验证账户沿用交易所 ID；尚无权威身份时使用本地资源 ID 供重试和删除。
    #[must_use]
    pub fn resource_id(&self) -> &str {
        if self.exchange_account_id.is_empty() {
            &self.id
        } else {
            &self.exchange_account_id
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountVerificationStatus {
    /// 账户身份验证和产品能力发现已通过；各产品连接状态由运行时分别报告。
    Verified,
    /// 凭据已加密保存，但交易所身份和产品能力尚未验证成功。
    Unverified,
    /// 兼容升级账户尚未按 `arbitern` 的 `(exchange account ID, Venue)` 身份重新发现成功。
    PendingRediscovery,
}

#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AccountSecrets {
    /// 主产品（以及非 Kraken 产品）的 API Key。
    pub api_key: String,
    /// 与主 API Key 配对的签名密钥。
    pub api_secret: String,
    /// OKX/Bitget 等需要的口令；其他 Venue 可为空。
    pub passphrase: Option<String>,
    /// Kraken Futures 使用独立的 API Key，其他 Venue 保留为兼容字段。
    #[serde(default)]
    pub futures_api_key: Option<String>,
    #[serde(default)]
    pub futures_api_secret: Option<String>,
}

impl AccountSecrets {
    #[must_use]
    pub fn venue_credentials(
        &self,
        schema: &crate::venue_module::CredentialSchema,
    ) -> crate::venue_module::VenueCredentials {
        crate::venue_module::VenueCredentials::new(schema.fields.iter().filter_map(|field| {
            let value = match field.name {
                "api_key" => Some(self.api_key.as_str()),
                "api_secret" | "api_private_key" => Some(self.api_secret.as_str()),
                "subaccount" => Some(self.api_key.as_str()).filter(|value| !value.is_empty()),
                "passphrase" => self.passphrase.as_deref(),
                "futures_api_key" => self.futures_api_key.as_deref(),
                "futures_api_secret" => self.futures_api_secret.as_deref(),
                _ => None,
            };
            value.map(|value| (field.name, value.to_owned()))
        }))
    }

    /// 校验凭据长度和 Venue 特定必填项，不判断密钥格式或进行网络验证。
    ///
    /// 这是进入持久化和 Adapter 构造前的边界检查；真实权限、账户模式与
    /// 产品覆盖由 `AccountVerifier` 的账户能力发现阶段确认。
    ///
    /// # Errors
    /// 凭据缺少必填字段或超出长度上限时返回错误。
    pub fn validate(&self, venue: Venue) -> Result<()> {
        if matches!(venue, Venue::Hyperliquid | Venue::Aster) && self.api_key.is_empty() {
            // arbitern 通过 API Wallet 解析主账户，因此持久化前该字段可以为空；能力发现会把它
            // 替换成解析出的 owner，或用户明确选择的子账户地址。
        } else {
            validate_secret("api_key", &self.api_key, 512)?;
        }
        validate_secret("api_secret", &self.api_secret, 4_096)?;
        if venue == Venue::Okx {
            let passphrase = self
                .passphrase
                .as_deref()
                .context("passphrase is required for OKX")?;
            validate_secret("passphrase", passphrase, 512)?;
        } else if let Some(passphrase) = self.passphrase.as_deref() {
            validate_secret("passphrase", passphrase, 512)?;
        }
        if venue == Venue::Kraken {
            // Kraken Spot 与 Futures 是两套凭据，不能把主 API Key 复用于期货端点。
            validate_secret(
                "futures_api_key",
                self.futures_api_key
                    .as_deref()
                    .context("futures_api_key is required for Kraken")?,
                512,
            )?;
            validate_secret(
                "futures_api_secret",
                self.futures_api_secret
                    .as_deref()
                    .context("futures_api_secret is required for Kraken")?,
                4_096,
            )?;
        } else {
            if let Some(value) = self.futures_api_key.as_deref() {
                validate_secret("futures_api_key", value, 512)?;
            }
            if let Some(value) = self.futures_api_secret.as_deref() {
                validate_secret("futures_api_secret", value, 4_096)?;
            }
        }
        Ok(())
    }
}

/// 尚未写入账户库的逻辑账户；交易所身份与产品能力可以尚未发现成功。
#[derive(Clone)]
pub struct NewAccount {
    pub venue: Venue,
    pub enabled_markets: Vec<MarketType>,
    pub disabled: bool,
    /// 交易所发现阶段返回；未验证记录允许为空。
    pub exchange_account_id: String,
    /// 用户输入的显示名称，与交易所账户 ID 分离。
    pub alias: String,
    pub secrets: AccountSecrets,
}

/// 账户库 ID 与解密后的运行时配置；用于启动恢复和显式维护。
pub struct StoredRuntimeAccount {
    pub id: String,
    pub account: NewAccount,
    /// 保存或显式刷新时发现的稳定账户模式；运行时不得再次从交易所猜测。
    pub wallet_profile: AccountWalletProfile,
    /// false 表示新账户验证失败或旧 schema 待重新发现；发现成功后立即改写为 true。
    pub identity_verified: bool,
}

impl NewAccount {
    /// 只校验账户身份和凭据；用于发现/验证阶段尚未决定启用产品时。
    ///
    /// # Errors
    /// 别名或凭据不符合账户要求时返回错误。
    pub fn validate_identity(&self) -> Result<()> {
        validate_alias(&self.alias)?;
        self.secrets.validate(self.venue)
    }

    /// 校验可持久化的已验证账户。
    ///
    /// # Errors
    /// 账户身份、凭据或启用市场不符合要求时返回错误。
    pub fn validate(&self) -> Result<()> {
        self.validate_identity()?;
        validate_exchange_account_id(&self.exchange_account_id)?;
        validate_enabled_markets(&self.enabled_markets)?;
        Ok(())
    }

    #[must_use]
    pub fn route(&self, market_type: MarketType) -> RuntimeAccount {
        self.route_with_profile(market_type, AccountWalletProfile::Standard)
    }

    /// Creates one immutable product route using the persisted account mode.
    #[must_use]
    pub fn route_with_profile(
        &self,
        market_type: MarketType,
        wallet_profile: AccountWalletProfile,
    ) -> RuntimeAccount {
        // 每个产品拿到自己的不可变路由快照，避免运行中共享可变配置。
        let (venue, market_type) = runtime_product_identity(self.venue, market_type);
        RuntimeAccount {
            venue,
            market_type,
            account_id: self.exchange_account_id.clone(),
            wallet_profile,
            secrets: self.secrets.clone(),
        }
    }
}

const GATE_CROSSEX_FUTURES: (Venue, MarketType) = (Venue::Gate, MarketType::CrossExFutures);
const GATE_CROSSEX_SPOT: (Venue, MarketType) = (Venue::Gate, MarketType::CrossExSpot);
const CROSSEX_FUTURES: (Venue, MarketType) = (Venue::GateCrossEx, MarketType::Futures);
const CROSSEX_SPOT: (Venue, MarketType) = (Venue::GateCrossEx, MarketType::Spot);

#[must_use]
pub const fn runtime_product_identity(
    venue: Venue,
    market_type: MarketType,
) -> (Venue, MarketType) {
    match (venue, market_type) {
        GATE_CROSSEX_FUTURES => CROSSEX_FUTURES,
        GATE_CROSSEX_SPOT => CROSSEX_SPOT,
        route => route,
    }
}

#[must_use]
pub const fn public_account_product_identity(
    venue: Venue,
    market_type: MarketType,
) -> (Venue, MarketType) {
    match (venue, market_type) {
        CROSSEX_FUTURES => GATE_CROSSEX_FUTURES,
        CROSSEX_SPOT => GATE_CROSSEX_SPOT,
        route => route,
    }
}

#[derive(Clone)]
pub struct RuntimeAccount {
    /// 交给单个产品 Adapter 的最小账户上下文；不含其他产品的启用列表。
    pub venue: Venue,
    pub market_type: MarketType,
    pub account_id: String,
    /// 保存或显式刷新时发现的稳定账户模式；只读产品装配直接使用该值。
    pub wallet_profile: AccountWalletProfile,
    pub secrets: AccountSecrets,
}

/// # Errors
/// 别名为空、前后有空格或超过长度限制时返回错误。
pub fn validate_alias(value: &str) -> Result<()> {
    // arbitern alias 全局唯一；拒绝隐式裁剪或不可预测的超长输入。
    if value.trim().is_empty() {
        bail!("alias must not be blank");
    }
    if value.trim() != value {
        bail!("alias must not have leading or trailing whitespace");
    }
    if value.chars().count() > 64 {
        bail!("alias must not exceed 64 characters");
    }
    Ok(())
}

/// # Errors
/// 交易所账户 ID 为空、前后有空格或超过长度限制时返回错误。
pub fn validate_exchange_account_id(value: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("exchange_account_id must not be blank");
    }
    if value.trim() != value {
        bail!("exchange_account_id must not have leading or trailing whitespace");
    }
    if value.chars().count() > 512 {
        bail!("exchange_account_id must not exceed 512 characters");
    }
    Ok(())
}

fn validate_secret(field: &str, value: &str, maximum: usize) -> Result<()> {
    // 长度上限既防止误传大载荷，也限制日志/API 层潜在的资源放大。
    if value.is_empty() {
        bail!("{field} must not be empty");
    }
    if value.len() > maximum {
        bail!("{field} is too long");
    }
    Ok(())
}

#[must_use]
pub fn normalized_markets(mut markets: Vec<MarketType>) -> Vec<MarketType> {
    // 磁盘和 API 输出保持确定性顺序，同时消除迁移产生的重复产品。
    markets.sort_by_key(|market| market.as_str());
    markets.dedup();
    markets
}

/// # Errors
/// 市场列表包含重复项或当前禁用的产品时返回错误。
pub fn validate_enabled_markets(markets: &[MarketType]) -> Result<()> {
    // arbitern 允许唯一的 enabledMarkets 空数组：账户身份/钱包仍为 Ready，只是不启动产品。
    // Coin-M 留在领域枚举中仅用于兼容旧数据，当前明确禁用。
    if normalized_markets(markets.to_vec()).len() != markets.len() {
        bail!("enabled_markets must not contain duplicates");
    }
    if markets.contains(&MarketType::CoinmFutures) {
        bail!("coinm_futures is temporarily unsupported");
    }
    Ok(())
}
