//! 本地逻辑账户元数据、加密凭据和磁盘 schema 迁移。
//!
//! 本模块负责 `accounts.json` 的读取、校验和原子写回，并使用 AES-256-GCM 保存凭据；
//! 密文 AAD 绑定 schema、Venue、账户标识和稳定 ID。旧 schema 会在打开时迁移到当前
//! 格式，调用方只通过 `NewAccount`/`RuntimeAccount` 接触账户数据。这里不访问交易所、
//! 不判断凭据当前是否有效，也不启动任何账户运行时。

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, bail};
use arb_domain::{MarketType, Venue};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use tokio::sync::RwLock;

// v3 把交易所返回的账户 ID 与用户 alias 分离；升级时拒绝未知 schema。
const STORE_SCHEMA_VERSION: u32 = 3;
// AES-256-GCM 的主密钥固定为 32 字节，来源是环境变量或本地私有文件。
const MASTER_KEY_BYTES: usize = 32;
// GCM nonce 每条凭据随机生成且只存 Base64 编码，不复用同一条密文的 nonce。
const NONCE_BYTES: usize = 12;
// 生产环境可由部署平台注入；环境变量优先于磁盘上的自动生成密钥。
const MASTER_KEY_ENV: &str = "ARBITERN_CONTROL_MASTER_KEY";
// 控制数据根目录可重定位，实际账户库位于其下的 control 子目录。
const DATA_DIR_ENV: &str = "ARBITERN_CONTROL_DATA_DIR";

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub(crate) struct AccountView {
    /// 本地逻辑账户 ID，不随启用产品变更；首次验证成功时会重绑真实身份。
    pub(crate) id: String,
    /// 凭据所属交易所；同一 Venue 下的完全相同凭据不允许重复添加。
    pub(crate) venue: Venue,
    /// 保存时验证通过并允许运行时 fan-out 的产品集合。
    pub(crate) enabled_markets: Vec<MarketType>,
    /// 最近一次 `arbitern` Venue `create()` 发现的钱包产品；不随用户启停产品而改变。
    pub(crate) available_markets: Vec<MarketType>,
    /// 禁用只停止运行时，不删除密文和账户元数据。
    pub(crate) disabled: bool,
    /// 交易所 `create()` 返回的权威账户 ID；尚未验证成功时为空。
    pub(crate) exchange_account_id: String,
    /// 用户可读且全局唯一的账户别名。
    pub(crate) alias: String,
    /// API Key 末四位提示，过短的 Key 完全遮蔽；完整凭据永不进入视图。
    pub(crate) key_hint: String,
    /// 凭据保存后的身份与能力验证状态；连接可用性由运行时另行报告。
    pub(crate) verification_status: AccountVerificationStatus,
    /// 最近一次成功验证时间，未验证时为空，不代表当前连接仍然可用。
    pub(crate) verified_at: String,
    /// 最近一次权限发现是否看到提现或资金划转权限；只用于安全提示，不阻止交易。
    pub(crate) funds_permission_enabled: bool,
    /// `arbitern` Venue `create()` 返回并持久化的钱包/账户模式。
    pub(crate) wallet_profile: AccountWalletProfile,
}

impl AccountView {
    /// 已验证账户沿用交易所 ID；尚无权威身份时使用本地资源 ID 供重试和删除。
    pub(crate) fn resource_id(&self) -> &str {
        if self.exchange_account_id.is_empty() {
            &self.id
        } else {
            &self.exchange_account_id
        }
    }
}

pub(crate) use arb_domain::AccountWalletProfile;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccountVerificationStatus {
    /// 账户身份验证和产品能力发现已通过；各产品连接状态由运行时分别报告。
    Verified,
    /// 凭据已加密保存，但交易所身份和产品能力尚未验证成功。
    Unverified,
    /// 兼容升级账户尚未按 `arbitern` 的 `(exchange account ID, Venue)` 身份重新发现成功。
    PendingRediscovery,
}

#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct AccountSecrets {
    /// 主产品（以及非 Kraken 产品）的 API Key。
    pub(crate) api_key: String,
    /// 与主 API Key 配对的签名密钥。
    pub(crate) api_secret: String,
    /// OKX/Bitget 等需要的口令；其他 Venue 可为空。
    pub(crate) passphrase: Option<String>,
    /// Kraken Futures 使用独立的 API Key，其他 Venue 保留为兼容字段。
    #[serde(default)]
    pub(crate) futures_api_key: Option<String>,
    #[serde(default)]
    pub(crate) futures_api_secret: Option<String>,
}

impl AccountSecrets {
    pub(crate) fn venue_credentials(
        &self,
        schema: &arb_ports::venue_module::CredentialSchema,
    ) -> arb_ports::venue_module::VenueCredentials {
        arb_ports::venue_module::VenueCredentials::new(schema.fields.iter().filter_map(|field| {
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
    pub(crate) fn validate(&self, venue: Venue) -> Result<()> {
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
pub(crate) struct NewAccount {
    pub(crate) venue: Venue,
    pub(crate) enabled_markets: Vec<MarketType>,
    pub(crate) disabled: bool,
    /// 交易所发现阶段返回；未验证记录允许为空。
    pub(crate) exchange_account_id: String,
    /// 用户输入的显示名称，与交易所账户 ID 分离。
    pub(crate) alias: String,
    pub(crate) secrets: AccountSecrets,
}

/// 账户库 ID 与解密后的运行时配置；仅在启动装配边界短暂携带明文。
pub(crate) struct StoredRuntimeAccount {
    pub(crate) id: String,
    pub(crate) account: NewAccount,
    /// 保存或显式刷新时发现的稳定账户模式；运行时不得再次从交易所猜测。
    pub(crate) wallet_profile: AccountWalletProfile,
    /// false 表示新账户验证失败或旧 schema 待重新发现；发现成功后立即改写为 true。
    pub(crate) identity_verified: bool,
}

impl NewAccount {
    /// 只校验账户身份和凭据；用于发现/验证阶段尚未决定启用产品时。
    pub(crate) fn validate_identity(&self) -> Result<()> {
        validate_alias(&self.alias)?;
        self.secrets.validate(self.venue)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.validate_identity()?;
        validate_exchange_account_id(&self.exchange_account_id)?;
        validate_enabled_markets(&self.enabled_markets)?;
        Ok(())
    }

    pub(crate) fn route(&self, market_type: MarketType) -> RuntimeAccount {
        self.route_with_profile(market_type, AccountWalletProfile::Standard)
    }

    /// Creates one immutable product route using the persisted account mode.
    pub(crate) fn route_with_profile(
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

pub(crate) const fn runtime_product_identity(
    venue: Venue,
    market_type: MarketType,
) -> (Venue, MarketType) {
    match (venue, market_type) {
        (Venue::Gate, MarketType::CrossExFutures) => (Venue::GateCrossEx, MarketType::Futures),
        (Venue::Gate, MarketType::CrossExSpot) => (Venue::GateCrossEx, MarketType::Spot),
        route => route,
    }
}

#[derive(Clone)]
pub(crate) struct RuntimeAccount {
    /// 交给单个产品 Adapter 的最小账户上下文；不含其他产品的启用列表。
    pub(crate) venue: Venue,
    pub(crate) market_type: MarketType,
    pub(crate) account_id: String,
    /// 保存或显式刷新时发现的稳定账户模式；只读产品装配直接使用该值。
    pub(crate) wallet_profile: AccountWalletProfile,
    pub(crate) secrets: AccountSecrets,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// v3 的磁盘包络；凭据仍只存在每条 `StoredAccount` 的密文字段。
struct AccountStoreFile {
    schema_version: u32,
    accounts: Vec<StoredAccount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// 稳定 ID 和公开元数据用于索引；`nonce`/`ciphertext` 是唯一的凭据载荷。
struct StoredAccount {
    id: String,
    venue: Venue,
    enabled_markets: Vec<MarketType>,
    #[serde(default)]
    available_markets: Vec<MarketType>,
    disabled: bool,
    exchange_account_id: String,
    alias: String,
    /// 新账户验证失败为 false；兼容旧 v3 文件时缺少字段也视为待重新发现身份。
    #[serde(default)]
    identity_verified: bool,
    key_hint: String,
    verified_at: String,
    /// 兼容旧 v3：缺少该字段表示尚未观察到资金操作权限。
    #[serde(default)]
    funds_permission_enabled: bool,
    #[serde(default)]
    wallet_profile: AccountWalletProfile,
    nonce: String,
    ciphertext: String,
}

impl StoredAccount {
    fn view(&self) -> AccountView {
        AccountView {
            id: self.id.clone(),
            venue: self.venue,
            enabled_markets: self.enabled_markets.clone(),
            available_markets: self.available_markets.clone(),
            disabled: self.disabled,
            exchange_account_id: self.exchange_account_id.clone(),
            alias: self.alias.clone(),
            key_hint: self.key_hint.clone(),
            verification_status: if self.identity_verified {
                AccountVerificationStatus::Verified
            } else if self.exchange_account_id.is_empty() {
                AccountVerificationStatus::Unverified
            } else {
                AccountVerificationStatus::PendingRediscovery
            },
            verified_at: self.verified_at.clone(),
            funds_permission_enabled: self.funds_permission_enabled,
            wallet_profile: self.wallet_profile,
        }
    }

    fn aad(&self) -> String {
        // AAD 不加密但会参与 GCM 认证，绑定密文所属的公开身份。
        account_aad(self.venue, &self.exchange_account_id, &self.id)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
/// v2 把用户别名同时当作交易所账户 ID；读取后会立即升级为 v3。
struct LegacyV2AccountStoreFile {
    schema_version: u32,
    accounts: Vec<LegacyV2StoredAccount>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LegacyV2StoredAccount {
    id: String,
    venue: Venue,
    enabled_markets: Vec<MarketType>,
    disabled: bool,
    account_id: String,
    key_hint: String,
    verified_at: String,
    nonce: String,
    ciphertext: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
/// v1 仅用于一次性读取，打开后立即迁移为 v2，不再写回旧格式。
struct LegacyAccountStoreFile {
    schema_version: u32,
    accounts: Vec<LegacyStoredAccount>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
/// v1 的一行代表一个产品；迁移时按 Venue + `account_id` 合并。
struct LegacyStoredAccount {
    id: String,
    venue: Venue,
    market_type: MarketType,
    account_id: String,
    key_hint: String,
    verified_at: String,
    nonce: String,
    ciphertext: String,
}

/// 进程内账户元数据缓存；`RwLock` 让读多写少的控制 API 不阻塞运行时读取。
pub(crate) struct AccountStore {
    directory: PathBuf,
    store_path: PathBuf,
    master_key: [u8; MASTER_KEY_BYTES],
    accounts: RwLock<Vec<StoredAccount>>,
}

impl AccountStore {
    /// 按配置解析私有目录和主密钥，然后打开/迁移账户库。
    ///
    /// 启动时会先验证所有密文可解密，再移除已暂不支持的币本位产品；任一
    /// 记录损坏都使打开失败，避免带着部分账户继续运行。
    pub(crate) fn load() -> Result<Self> {
        let directory = control_data_directory()?;
        prepare_private_directory(&directory)?;
        let master_key = load_or_create_master_key(&directory)?;
        Self::open(directory, master_key)
    }

    fn open(directory: PathBuf, master_key: [u8; MASTER_KEY_BYTES]) -> Result<Self> {
        // 先读取 schema 再反序列化，确保未知版本不会被宽松地当作当前格式。
        prepare_private_directory(&directory)?;
        let store_path = directory.join("accounts.json");
        let (mut accounts, migrated) = if store_path.exists() {
            let bytes = fs::read(&store_path)
                .with_context(|| format!("failed to read {}", store_path.display()))?;
            let raw_file = serde_json::from_slice::<serde_json::Value>(&bytes)
                .with_context(|| format!("invalid account store {}", store_path.display()))?;
            let schema_version = raw_file
                .get("schema_version")
                .and_then(serde_json::Value::as_u64)
                .context("account store schema_version is missing or invalid")?;
            match schema_version {
                3 => {
                    let raw_accounts = raw_file
                        .get("accounts")
                        .and_then(serde_json::Value::as_array)
                        .context("account store accounts is missing or invalid")?;
                    let requires_discovery_refresh = raw_accounts.iter().any(|account| {
                        account.get("identity_verified").is_none()
                            || account.get("wallet_profile").is_none()
                            || account.get("available_markets").is_none()
                    });
                    let mut file: AccountStoreFile =
                        serde_json::from_slice(&bytes).with_context(|| {
                            format!("invalid account store {}", store_path.display())
                        })?;
                    for (raw, account) in raw_accounts.iter().zip(&mut file.accounts) {
                        if raw.get("wallet_profile").is_none()
                            || raw.get("available_markets").is_none()
                        {
                            // 旧 v3 没有保存 arbitern 钱包拓扑，必须在启动时重新执行 Venue
                            // create()，不能从 enabledMarkets 猜测账户模式或产品能力。
                            account.identity_verified = false;
                        }
                    }
                    (file.accounts, requires_discovery_refresh)
                }
                2 => {
                    let file: LegacyV2AccountStoreFile = serde_json::from_slice(&bytes)
                        .with_context(|| {
                            format!("invalid v2 account store {}", store_path.display())
                        })?;
                    if file.schema_version != 2 {
                        bail!("invalid v2 account store schema");
                    }
                    (migrate_v2_accounts(&master_key, file.accounts)?, true)
                }
                1 => {
                    // v1 的每产品行必须先用旧 AAD 解密，之后才能安全地按逻辑账户合并。
                    let file: LegacyAccountStoreFile = serde_json::from_slice(&bytes)
                        .with_context(|| {
                            format!("invalid legacy account store {}", store_path.display())
                        })?;
                    if file.schema_version != 1 {
                        bail!("invalid legacy account store schema");
                    }
                    (migrate_legacy_accounts(&master_key, file.accounts)?, true)
                }
                version => bail!(
                    "unsupported account store schema {version}; expected {STORE_SCHEMA_VERSION}"
                ),
            }
        } else {
            (Vec::new(), false)
        };

        for account in &accounts {
            // 即使本次没有迁移，也在启动时做完整认证检查，尽早发现主密钥或文件篡改。
            decrypt_payload(
                &master_key,
                &account.nonce,
                &account.ciphertext,
                &account.aad(),
            )
            .with_context(|| format!("cannot decrypt stored account {}", account.id))?;
        }
        let removed_unsupported = remove_temporarily_unsupported_markets(&mut accounts);
        let store = Self {
            directory,
            store_path,
            master_key,
            accounts: RwLock::new(accounts),
        };
        if migrated || removed_unsupported {
            // 迁移、兼容补字段和能力收缩都立即落成 v3，避免下一次启动重复解释旧状态。
            let accounts = store
                .accounts
                .try_read()
                .expect("newly opened account store is not locked");
            store.persist(&accounts)?;
        }
        Ok(store)
    }

    pub(crate) async fn list(&self) -> Vec<AccountView> {
        // 返回公开视图；这里不会解密，因此列举账户不会把凭据带出存储边界。
        self.accounts
            .read()
            .await
            .iter()
            .map(StoredAccount::view)
            .collect()
    }

    pub(crate) async fn len(&self) -> usize {
        // 统计逻辑账户，不按启用产品拆分。
        self.accounts.read().await.len()
    }

    pub(crate) async fn runtime_accounts(&self) -> Result<Vec<StoredRuntimeAccount>> {
        // 启动装配专用的明文出口；调用方应立即把结果交给 verifier/manager。
        let accounts = self.accounts.read().await;
        accounts
            .iter()
            .map(|stored| {
                Ok(StoredRuntimeAccount {
                    id: stored.id.clone(),
                    wallet_profile: stored.wallet_profile,
                    identity_verified: stored.identity_verified,
                    account: NewAccount {
                        venue: stored.venue,
                        enabled_markets: stored.enabled_markets.clone(),
                        disabled: stored.disabled,
                        exchange_account_id: stored.exchange_account_id.clone(),
                        alias: stored.alias.clone(),
                        secrets: self.decrypt(stored)?,
                    },
                })
            })
            .collect()
    }

    pub(crate) fn ledger_path(&self) -> PathBuf {
        // 不可变账户事实账本与可变账户配置共用 control 目录但使用独立文件。
        self.directory.join("ledger.sqlite3")
    }

    pub(crate) fn control_directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn spread_history_path(&self) -> PathBuf {
        // 高频派生历史与控制账本分库，清理/VACUUM 不锁住账户事实和控制资源。
        self.directory.join("spread-history.sqlite3")
    }

    #[cfg(test)]
    pub(crate) async fn add_verified(
        &self,
        account: NewAccount,
        verified_at: String,
        wallet_profile: AccountWalletProfile,
        funds_permission_enabled: bool,
    ) -> Result<AccountView> {
        let available_markets = account.enabled_markets.clone();
        self.add_verified_with_available(
            account,
            available_markets,
            verified_at,
            wallet_profile,
            funds_permission_enabled,
        )
        .await
    }

    pub(crate) async fn add_verified_with_available(
        &self,
        account: NewAccount,
        available_markets: Vec<MarketType>,
        verified_at: String,
        wallet_profile: AccountWalletProfile,
        funds_permission_enabled: bool,
    ) -> Result<AccountView> {
        self.add_with_verification(
            account,
            available_markets,
            verified_at,
            wallet_profile,
            funds_permission_enabled,
            true,
        )
        .await
    }

    pub(crate) async fn add_unverified(&self, mut account: NewAccount) -> Result<AccountView> {
        // 失败发现可能已修改部分身份字段；没有完整成功的结果就不保存为权威身份或能力。
        account.exchange_account_id.clear();
        account.enabled_markets.clear();
        self.add_with_verification(
            account,
            Vec::new(),
            String::new(),
            AccountWalletProfile::Standard,
            false,
            false,
        )
        .await
    }

    async fn add_with_verification(
        &self,
        account: NewAccount,
        available_markets: Vec<MarketType>,
        verified_at: String,
        wallet_profile: AccountWalletProfile,
        funds_permission_enabled: bool,
        identity_verified: bool,
    ) -> Result<AccountView> {
        // 先验证并加密，再在写锁内检查 arbitern 的 (exchange id, venue) 主键、全局 alias
        // 唯一约束。arbitern 不对 credential 建唯一索引；冲突只看 alias 或 (id, venue)。
        let id = if identity_verified {
            account.validate()?;
            stable_account_id(account.venue, &account.exchange_account_id)
        } else {
            account.validate_identity()?;
            let mut random_id = [0_u8; 16];
            getrandom::fill(&mut random_id).context("failed to generate unverified account ID")?;
            format!("acct_{}", hex::encode(random_id))
        };
        validate_enabled_markets(&available_markets)?;
        let key_hint = credential_key_hint(account.venue, &account.secrets);
        let aad = account_aad(account.venue, &account.exchange_account_id, &id);
        let (nonce, ciphertext) = self.encrypt(&account.secrets, &aad)?;

        let mut accounts = self.accounts.write().await;
        if accounts.iter().any(|stored| {
            identity_verified
                && stored.venue == account.venue
                && stored.exchange_account_id == account.exchange_account_id
        }) {
            bail!("account already exists");
        }
        if accounts.iter().any(|stored| stored.alias == account.alias) {
            bail!("account alias already exists");
        }
        let enabled_markets = normalized_markets(account.enabled_markets);
        let available_markets = normalized_markets(available_markets);
        if enabled_markets
            .iter()
            .any(|market| !available_markets.contains(market))
        {
            bail!("enabled_markets must be a subset of available_markets");
        }
        let stored = StoredAccount {
            id,
            venue: account.venue,
            enabled_markets,
            available_markets,
            disabled: account.disabled,
            exchange_account_id: account.exchange_account_id,
            alias: account.alias,
            identity_verified,
            key_hint,
            verified_at,
            funds_permission_enabled,
            wallet_profile,
            nonce,
            ciphertext,
        };
        accounts.push(stored.clone());
        if let Err(error) = self.persist(&accounts) {
            // 磁盘写失败时回滚内存向量，保持“内存与磁盘一致”的事务语义。
            accounts.pop();
            return Err(error);
        }
        Ok(stored.view())
    }

    pub(crate) async fn update_verified(
        &self,
        id: &str,
        alias: String,
        enabled_markets: Vec<MarketType>,
        disabled: bool,
    ) -> Result<AccountView> {
        // arbitern update 可改 alias、disabled 与 enabledMarkets；交易所 ID、凭据和 AAD
        // 身份保持不变。
        validate_alias(&alias)?;
        validate_enabled_markets(&enabled_markets)?;
        let mut accounts = self.accounts.write().await;
        let index = accounts
            .iter()
            .position(|stored| stored.id == id)
            .context("account does not exist")?;
        if !accounts[index].identity_verified {
            bail!("account identity rediscovery is pending");
        }
        if accounts
            .iter()
            .enumerate()
            .any(|(other, stored)| other != index && stored.alias == alias)
        {
            bail!("account alias already exists");
        }
        let previous = accounts[index].clone();
        accounts[index].alias = alias;
        accounts[index].enabled_markets = normalized_markets(enabled_markets);
        accounts[index].disabled = disabled;
        if let Err(error) = self.persist(&accounts) {
            // 持久化失败不得留下仅存在内存中的启用/禁用状态。
            accounts[index] = previous;
            return Err(error);
        }
        Ok(accounts[index].view())
    }

    pub(crate) async fn refresh_discovery(
        &self,
        id: &str,
        exchange_account_id: &str,
        available_markets: Vec<MarketType>,
        wallet_profile: AccountWalletProfile,
        verified_at: String,
        funds_permission_enabled: bool,
    ) -> Result<AccountView> {
        validate_exchange_account_id(exchange_account_id)?;
        validate_enabled_markets(&available_markets)?;
        let mut accounts = self.accounts.write().await;
        let index = accounts
            .iter()
            .position(|stored| stored.id == id)
            .context("account does not exist")?;
        if accounts[index].exchange_account_id != exchange_account_id {
            bail!("exchange account identity changed during arbitern discovery");
        }
        let previous = accounts[index].clone();
        let available_markets = normalized_markets(available_markets);
        // 权限被撤销的产品必须同时退出 enabled 集合；新发现产品保持未启用，等待用户确认。
        accounts[index]
            .enabled_markets
            .retain(|market| available_markets.contains(market));
        accounts[index].available_markets = available_markets;
        accounts[index].wallet_profile = wallet_profile;
        accounts[index].identity_verified = true;
        accounts[index].verified_at = verified_at;
        accounts[index].funds_permission_enabled = funds_permission_enabled;
        if let Err(error) = self.persist(&accounts) {
            accounts[index] = previous;
            return Err(error);
        }
        Ok(accounts[index].view())
    }

    pub(crate) async fn remove(&self, id: &str) -> Result<AccountView> {
        // 删除账户会连同密文元数据一起移除；调用方应先停止对应运行时。
        let mut accounts = self.accounts.write().await;
        let index = accounts
            .iter()
            .position(|stored| stored.id == id)
            .context("account does not exist")?;
        let removed = accounts.remove(index);
        if let Err(error) = self.persist(&accounts) {
            // 原子性要求同样适用于删除：写盘失败时恢复原位置。
            accounts.insert(index, removed);
            return Err(error);
        }
        Ok(removed.view())
    }

    pub(crate) async fn runtime_account(&self, id: &str) -> Result<NewAccount> {
        // 单账户明文读取用于 PUT 后重建产品管线，读取锁期间不会修改账户。
        let accounts = self.accounts.read().await;
        let stored = accounts
            .iter()
            .find(|stored| stored.id == id)
            .context("account does not exist")?;
        Ok(NewAccount {
            venue: stored.venue,
            enabled_markets: stored.enabled_markets.clone(),
            disabled: stored.disabled,
            exchange_account_id: stored.exchange_account_id.clone(),
            alias: stored.alias.clone(),
            secrets: self.decrypt(stored)?,
        })
    }

    pub(crate) async fn replace_discovered_identity(
        &self,
        old_id: &str,
        account: NewAccount,
        available_markets: Vec<MarketType>,
        verified_at: String,
        wallet_profile: AccountWalletProfile,
        funds_permission_enabled: bool,
    ) -> Result<Option<AccountView>> {
        account.validate()?;
        validate_enabled_markets(&available_markets)?;
        if account
            .enabled_markets
            .iter()
            .any(|market| !available_markets.contains(market))
        {
            bail!("enabled_markets must be a subset of available_markets");
        }
        let mut accounts = self.accounts.write().await;
        let index = accounts
            .iter()
            .position(|stored| stored.id == old_id)
            .context("account does not exist")?;
        if accounts.iter().enumerate().any(|(other, stored)| {
            other != index
                && stored.venue == account.venue
                && stored.exchange_account_id == account.exchange_account_id
        }) {
            // arbitern 的 accounts 主键是 `(exchange account ID, Venue)`。兼容升级若发现旧行
            // 指向已保存账户，只保留为待人工清理的迁移记录，不启动第二份账户运行时。
            return Ok(None);
        }
        if accounts
            .iter()
            .enumerate()
            .any(|(other, stored)| other != index && stored.alias == account.alias)
        {
            bail!("account alias already exists");
        }
        let previous = accounts[index].clone();
        let id = stable_account_id(account.venue, &account.exchange_account_id);
        let aad = account_aad(account.venue, &account.exchange_account_id, &id);
        let (nonce, ciphertext) = self.encrypt(&account.secrets, &aad)?;
        accounts[index] = StoredAccount {
            id,
            venue: account.venue,
            enabled_markets: normalized_markets(account.enabled_markets),
            available_markets: normalized_markets(available_markets),
            disabled: account.disabled,
            exchange_account_id: account.exchange_account_id,
            alias: account.alias,
            identity_verified: true,
            key_hint: credential_key_hint(account.venue, &account.secrets),
            verified_at,
            funds_permission_enabled,
            wallet_profile,
            nonce,
            ciphertext,
        };
        if let Err(error) = self.persist(&accounts) {
            accounts[index] = previous;
            return Err(error);
        }
        Ok(Some(accounts[index].view()))
    }

    #[cfg(test)]
    async fn credentials(&self, id: &str) -> Result<AccountSecrets> {
        let accounts = self.accounts.read().await;
        let account = accounts
            .iter()
            .find(|account| account.id == id)
            .context("account does not exist")?;
        self.decrypt(account)
    }

    fn encrypt(&self, secrets: &AccountSecrets, aad: &str) -> Result<(String, String)> {
        // 只有本层调用加密原语；上层不接触 nonce 或密文编码细节。
        encrypt_payload(&self.master_key, secrets, aad)
    }

    fn decrypt(&self, account: &StoredAccount) -> Result<AccountSecrets> {
        // 通过记录自己的 AAD 解密，任何公开身份被篡改都会在认证阶段失败。
        decrypt_payload(
            &self.master_key,
            &account.nonce,
            &account.ciphertext,
            &account.aad(),
        )
    }

    fn persist(&self, accounts: &[StoredAccount]) -> Result<()> {
        // 先写同目录临时文件并同步，再 rename 替换目标；控制文件始终保持完整 JSON。
        let payload = serde_json::to_vec_pretty(&AccountStoreFile {
            schema_version: STORE_SCHEMA_VERSION,
            accounts: accounts.to_vec(),
        })
        .context("failed to encode account store")?;
        let temporary_path = self.directory.join("accounts.json.tmp");
        write_private_file(&temporary_path, &payload)?;
        fs::rename(&temporary_path, &self.store_path).with_context(|| {
            format!(
                "failed to replace account store {}",
                self.store_path.display()
            )
        })?;
        set_private_file_permissions(&self.store_path)?;
        Ok(())
    }
}

fn encrypt_payload(
    master_key: &[u8; MASTER_KEY_BYTES],
    secrets: &AccountSecrets,
    aad: &str,
) -> Result<(String, String)> {
    // 明文只在序列化和加密的短窗口内存在；调用方负责保管主密钥，本函数不落盘明文。
    let cipher = Aes256Gcm::new_from_slice(master_key)
        .map_err(|_| anyhow::anyhow!("invalid account-store master key"))?;
    let mut nonce = [0_u8; NONCE_BYTES];
    getrandom::fill(&mut nonce).context("failed to generate credential nonce")?;
    let mut plaintext = serde_json::to_vec(secrets).context("failed to encode credentials")?;
    let result = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("failed to encrypt account credentials"));
    plaintext.fill(0);
    let ciphertext = result?;
    Ok((
        BASE64_STANDARD.encode(nonce),
        BASE64_STANDARD.encode(ciphertext),
    ))
}

fn decrypt_payload(
    master_key: &[u8; MASTER_KEY_BYTES],
    nonce: &str,
    ciphertext: &str,
    aad: &str,
) -> Result<AccountSecrets> {
    // Base64 只是存储编码，不提供安全性；真正的完整性与身份校验由 GCM/AAD 完成。
    let cipher = Aes256Gcm::new_from_slice(master_key)
        .map_err(|_| anyhow::anyhow!("invalid account-store master key"))?;
    let nonce = BASE64_STANDARD
        .decode(nonce)
        .context("invalid stored credential nonce")?;
    if nonce.len() != NONCE_BYTES {
        bail!("invalid stored credential nonce length");
    }
    let ciphertext = BASE64_STANDARD
        .decode(ciphertext)
        .context("invalid stored credential ciphertext")?;
    let mut plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &ciphertext,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("stored credentials failed authentication"))?;
    let decoded = serde_json::from_slice(&plaintext).context("invalid credential payload")?;
    plaintext.fill(0);
    Ok(decoded)
}

pub(crate) fn control_data_directory() -> Result<PathBuf> {
    // 优先使用部署注入目录，其次遵循 XDG，最后回退到用户数据目录；不把凭据写入仓库。
    if let Some(value) = env::var_os(DATA_DIR_ENV) {
        if value.is_empty() {
            bail!("{DATA_DIR_ENV} must not be empty");
        }
        return Ok(PathBuf::from(value).join("control"));
    }
    if let Some(value) = env::var_os("XDG_DATA_HOME") {
        return Ok(PathBuf::from(value).join("arbitern/control"));
    }
    let home = env::var_os("HOME").context("HOME is required to resolve control data directory")?;
    Ok(PathBuf::from(home).join(".local/share/arbitern/control"))
}

fn load_or_create_master_key(directory: &Path) -> Result<[u8; MASTER_KEY_BYTES]> {
    // 环境变量适合平台秘密管理；没有注入值时才在受限目录生成并复用本地密钥。
    if let Ok(value) = env::var(MASTER_KEY_ENV) {
        return decode_master_key(&value).context("invalid ARBITERN_CONTROL_MASTER_KEY");
    }
    let path = directory.join("master.key");
    if path.exists() {
        let value = fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        return decode_master_key(value.trim())
            .with_context(|| format!("invalid master key {}", path.display()));
    }

    let mut key = [0_u8; MASTER_KEY_BYTES];
    getrandom::fill(&mut key).context("failed to generate account-store master key")?;
    write_private_file(&path, BASE64_STANDARD.encode(key).as_bytes())?;
    Ok(key)
}

fn decode_master_key(value: &str) -> Result<[u8; MASTER_KEY_BYTES]> {
    // 固定长度检查避免 AES-GCM 在更深层才报告难以定位的密钥配置错误。
    let bytes = BASE64_STANDARD.decode(value).context("key is not base64")?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("key must decode to 32 bytes"))
}

fn prepare_private_directory(path: &Path) -> Result<()> {
    // 目录权限是加密之外的第二道边界：同机其他用户不应读取账户库或主密钥。
    fs::create_dir_all(path)
        .with_context(|| format!("failed to create control data directory {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).with_context(|| {
            format!("failed to secure control data directory {}", path.display())
        })?;
    }
    Ok(())
}

pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    // 新文件直接以 0600 创建，并 sync 后再返回；已有文件随后也会重新收紧权限。
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("failed to open private file {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("failed to write private file {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to sync private file {}", path.display()))?;
    set_private_file_permissions(path)
}

fn set_private_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to secure private file {}", path.display()))?;
    }
    Ok(())
}

fn validate_alias(value: &str) -> Result<()> {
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

fn validate_exchange_account_id(value: &str) -> Result<()> {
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

fn stable_account_id(venue: Venue, exchange_account_id: &str) -> String {
    // REST 资源 ID 只用于本地引用；真实唯一性遵循 arbitern 的 (exchange id, venue)。
    let mut hasher = Sha256::new();
    hasher.update(venue.as_str());
    hasher.update(b"\0");
    hasher.update(exchange_account_id.as_bytes());
    let digest = hasher.finalize();
    format!("acct_{}", hex::encode(&digest[..10]))
}

fn account_aad(venue: Venue, exchange_account_id: &str, stable_id: &str) -> String {
    // AAD 的版本前缀使未来 schema 变更不能误解密旧身份布局。
    format!(
        "v{STORE_SCHEMA_VERSION}\0{}\0{exchange_account_id}\0{stable_id}",
        venue.as_str()
    )
}

fn v2_account_aad(account: &LegacyV2StoredAccount) -> String {
    format!(
        "v2\0{}\0{}\0{}",
        account.venue.as_str(),
        account.account_id,
        account.id
    )
}

fn legacy_account_aad(account: &LegacyStoredAccount) -> String {
    // v1 密文必须使用原始“产品行身份”认证，不能直接套用 v2 AAD。
    format!(
        "v1\0{}\0{}\0{}\0{}",
        account.venue.as_str(),
        account.market_type.as_str(),
        account.account_id,
        account.id
    )
}

fn normalized_markets(mut markets: Vec<MarketType>) -> Vec<MarketType> {
    // 磁盘和 API 输出保持确定性顺序，同时消除迁移产生的重复产品。
    markets.sort_by_key(|market| market.as_str());
    markets.dedup();
    markets
}

fn validate_enabled_markets(markets: &[MarketType]) -> Result<()> {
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

fn remove_temporarily_unsupported_markets(accounts: &mut [StoredAccount]) -> bool {
    // 启动迁移只保留受支持的账户产品；协议兼容别名和 Coin-M 不属于用户
    // enabledMarkets，不能继续以“已同步”出现在账户设置中。
    let mut changed = false;
    for account in accounts.iter_mut() {
        let previous_market_count = account.enabled_markets.len();
        let previous_available_count = account.available_markets.len();
        account
            .enabled_markets
            .retain(|market| arbitern_account_market(account.venue, *market));
        account
            .available_markets
            .retain(|market| arbitern_account_market(account.venue, *market));
        changed |= account.enabled_markets.len() != previous_market_count
            || account.available_markets.len() != previous_available_count;
    }
    changed
}

const fn arbitern_account_market(venue: Venue, market: MarketType) -> bool {
    match venue {
        Venue::Binance => matches!(
            market,
            MarketType::UsdmFutures | MarketType::Spot | MarketType::Stock
        ),
        Venue::Okx => matches!(market, MarketType::Swap | MarketType::Spot),
        Venue::Bybit | Venue::Bitget | Venue::Hyperliquid | Venue::Kraken | Venue::Aster => {
            matches!(market, MarketType::Futures | MarketType::Spot)
        }
        Venue::Gate => matches!(
            market,
            MarketType::Futures
                | MarketType::Spot
                | MarketType::Stock
                | MarketType::CrossExFutures
                | MarketType::CrossExSpot
        ),
        Venue::GateCrossEx => false,
    }
}

fn migrate_legacy_accounts(
    master_key: &[u8; MASTER_KEY_BYTES],
    legacy: Vec<LegacyStoredAccount>,
) -> Result<Vec<StoredAccount>> {
    // 先逐行认证解密，再按 Venue + account_id 合并；同一逻辑账户出现不同密钥必须失败。
    let mut grouped = Vec::<(
        Venue,
        String,
        Vec<MarketType>,
        String,
        String,
        AccountSecrets,
    )>::new();
    for stored in legacy {
        let secrets = decrypt_payload(
            master_key,
            &stored.nonce,
            &stored.ciphertext,
            &legacy_account_aad(&stored),
        )
        .with_context(|| format!("cannot decrypt legacy account {}", stored.id))?;
        let (migrated_venue, market_type) =
            migrate_legacy_gate_product(stored.venue, stored.market_type);
        if let Some(existing) = grouped.iter_mut().find(|(venue, account_id, ..)| {
            *venue == migrated_venue && *account_id == stored.account_id
        }) {
            // 旧格式允许同一凭据跨多个产品重复出现，但不允许借产品行掩盖凭据冲突。
            if existing.5 != secrets {
                bail!(
                    "legacy account {} has conflicting credentials across enabled markets",
                    stored.account_id
                );
            }
            existing.2.push(market_type);
            if stored.verified_at > existing.4 {
                existing.4 = stored.verified_at;
            }
        } else {
            grouped.push((
                migrated_venue,
                stored.account_id,
                vec![market_type],
                stored.key_hint,
                stored.verified_at,
                secrets,
            ));
        }
    }
    grouped
        .into_iter()
        .map(
            |(venue, account_id, markets, key_hint, verified_at, secrets)| {
                // 迁移后的新密文重新绑定 v2 稳定 ID/AAD，旧 nonce 不会继续复用。
                let exchange_account_id = account_id.clone();
                let id = stable_account_id(venue, &exchange_account_id);
                let aad = account_aad(venue, &exchange_account_id, &id);
                let (nonce, ciphertext) = encrypt_payload(master_key, &secrets, &aad)?;
                Ok(StoredAccount {
                    id,
                    venue,
                    enabled_markets: normalized_markets(markets.clone()),
                    available_markets: normalized_markets(markets),
                    disabled: false,
                    exchange_account_id,
                    alias: account_id,
                    identity_verified: false,
                    key_hint,
                    verified_at,
                    funds_permission_enabled: false,
                    wallet_profile: AccountWalletProfile::Standard,
                    nonce,
                    ciphertext,
                })
            },
        )
        .collect()
}

fn migrate_legacy_gate_product(venue: Venue, market: MarketType) -> (Venue, MarketType) {
    if venue != Venue::GateCrossEx {
        return (venue, market);
    }
    let market = match market {
        MarketType::Futures | MarketType::UsdmFutures | MarketType::Swap => {
            MarketType::CrossExFutures
        }
        MarketType::Spot | MarketType::CrossMargin => MarketType::CrossExSpot,
        other => other,
    };
    (Venue::Gate, market)
}

fn migrate_v2_accounts(
    master_key: &[u8; MASTER_KEY_BYTES],
    legacy: Vec<LegacyV2StoredAccount>,
) -> Result<Vec<StoredAccount>> {
    struct MigratedV2Account {
        venue: Venue,
        alias: String,
        markets: Vec<MarketType>,
        disabled: bool,
        key_hint: String,
        verified_at: String,
        secrets: AccountSecrets,
        alias_from_standard_gate: bool,
    }

    let mut grouped = Vec::<MigratedV2Account>::new();
    for stored in legacy {
        let secrets = decrypt_payload(
            master_key,
            &stored.nonce,
            &stored.ciphertext,
            &v2_account_aad(&stored),
        )
        .with_context(|| format!("cannot decrypt v2 account {}", stored.id))?;
        let alias_from_standard_gate = stored.venue == Venue::Gate;
        let (venue, markets) = migrate_v2_gate_route(stored.venue, stored.enabled_markets);
        if let Some(existing) = grouped
            .iter_mut()
            .find(|existing| existing.venue == venue && existing.secrets == secrets)
        {
            // 旧 Rust UI 曾把 Gate 与 Gate CrossEx 保存成两个账户；现在账户发现
            // 只返回一个逻辑账户和五个产品，因此相同凭据必须在迁移时合并。标准 Gate
            // 账户的 alias 优先，避免把历史 CrossEx 专用名称意外展示成主账户名。
            existing.markets.extend(markets);
            existing.disabled &= stored.disabled;
            if stored.verified_at > existing.verified_at {
                existing.verified_at = stored.verified_at;
            }
            if alias_from_standard_gate && !existing.alias_from_standard_gate {
                existing.alias = stored.account_id;
                existing.key_hint = stored.key_hint;
                existing.alias_from_standard_gate = true;
            }
        } else {
            grouped.push(MigratedV2Account {
                venue,
                alias: stored.account_id,
                markets,
                disabled: stored.disabled,
                key_hint: stored.key_hint,
                verified_at: stored.verified_at,
                secrets,
                alias_from_standard_gate,
            });
        }
    }

    grouped
        .into_iter()
        .map(|account| {
            // v2 没有交易所 UID；先用 alias 作为加密过渡标识并标记未验证。装配根会在
            // 首次启动执行同一 Venue 的 arbitern create/发现，再用真实 UID 重绑 AAD。
            let exchange_account_id = account.alias.clone();
            let id = stable_account_id(account.venue, &exchange_account_id);
            let aad = account_aad(account.venue, &exchange_account_id, &id);
            let (nonce, ciphertext) = encrypt_payload(master_key, &account.secrets, &aad)?;
            Ok(StoredAccount {
                id,
                venue: account.venue,
                enabled_markets: normalized_markets(account.markets.clone()),
                available_markets: normalized_markets(account.markets),
                disabled: account.disabled,
                exchange_account_id,
                alias: account.alias,
                identity_verified: false,
                key_hint: account.key_hint,
                verified_at: account.verified_at,
                funds_permission_enabled: false,
                wallet_profile: AccountWalletProfile::Standard,
                nonce,
                ciphertext,
            })
        })
        .collect()
}

fn migrate_v2_gate_route(venue: Venue, markets: Vec<MarketType>) -> (Venue, Vec<MarketType>) {
    if venue != Venue::GateCrossEx {
        return (venue, markets);
    }
    let markets = markets
        .into_iter()
        .filter_map(|market| match market {
            MarketType::Futures | MarketType::UsdmFutures | MarketType::Swap => {
                Some(MarketType::CrossExFutures)
            }
            MarketType::Spot | MarketType::CrossMargin => Some(MarketType::CrossExSpot),
            MarketType::CoinmFutures | MarketType::Stock | MarketType::Options => None,
            MarketType::CrossExFutures | MarketType::CrossExSpot => Some(market),
        })
        .collect();
    (Venue::Gate, markets)
}

fn key_hint(api_key: &str) -> String {
    // 只保留末四位用于人工识别；空/过短值也不会泄露完整凭据。
    let characters: Vec<char> = api_key.chars().collect();
    if characters.len() <= 4 {
        return "••••".into();
    }
    let start = characters.len().saturating_sub(4);
    format!("••••{}", characters[start..].iter().collect::<String>())
}

fn credential_key_hint(venue: Venue, secrets: &AccountSecrets) -> String {
    if matches!(venue, Venue::Hyperliquid | Venue::Aster) {
        key_hint(&secrets.api_secret)
    } else {
        key_hint(&secrets.api_key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_directory(name: &str) -> PathBuf {
        let mut suffix = [0_u8; 8];
        getrandom::fill(&mut suffix).unwrap();
        env::temp_dir().join(format!("arbitern-{name}-{}", hex::encode(suffix)))
    }

    fn account() -> NewAccount {
        NewAccount {
            venue: Venue::Binance,
            enabled_markets: vec![MarketType::Spot, MarketType::UsdmFutures],
            disabled: false,
            exchange_account_id: "exchange-42".into(),
            alias: "main".into(),
            secrets: AccountSecrets {
                api_key: "public-key-1234".into(),
                api_secret: "private-secret-value".into(),
                passphrase: None,
                futures_api_key: None,
                futures_api_secret: None,
            },
        }
    }

    #[tokio::test]
    async fn unverified_accounts_keep_encrypted_credentials_without_claiming_identity_or_markets() {
        let directory = test_directory("unverified-accounts");
        let key = [7_u8; MASTER_KEY_BYTES];
        let store = AccountStore::open(directory.clone(), key).unwrap();
        let mut input = account();
        input.venue = Venue::Okx;
        input.secrets.api_key = "bad".into();
        input.secrets.passphrase = Some("invalid-fixture-passphrase".into());
        let first = store.add_unverified(input.clone()).await.unwrap();
        assert_eq!(
            first.verification_status,
            AccountVerificationStatus::Unverified
        );
        assert!(first.exchange_account_id.is_empty());
        assert_eq!(first.resource_id(), first.id);
        assert!(first.verified_at.is_empty());
        assert!(first.enabled_markets.is_empty());
        assert!(first.available_markets.is_empty());
        assert_eq!(first.key_hint, "••••");
        assert!(store.add_unverified(input.clone()).await.is_err());
        input.alias = "another-unverified-account".into();
        let second = store.add_unverified(input.clone()).await.unwrap();
        assert_ne!(first.id, second.id);

        let saved = fs::read_to_string(directory.join("accounts.json")).unwrap();
        assert!(!saved.contains(&input.secrets.api_secret));
        assert!(!saved.contains(input.secrets.passphrase.as_deref().unwrap()));
        let reopened = AccountStore::open(directory.clone(), key).unwrap();
        assert_eq!(reopened.list().await, vec![first.clone(), second.clone()]);
        assert_eq!(
            reopened.credentials(&first.id).await.unwrap().api_key,
            "bad"
        );
        assert!(
            reopened
                .runtime_accounts()
                .await
                .unwrap()
                .iter()
                .all(|account| !account.identity_verified)
        );
        reopened.remove(&second.id).await.unwrap();
        assert_eq!(reopened.len().await, 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn verifying_a_saved_account_rebinds_encryption_and_preserves_enabled_market_selection() {
        let directory = test_directory("verify-saved-account");
        let key = [8_u8; MASTER_KEY_BYTES];
        let store = AccountStore::open(directory.clone(), key).unwrap();
        let mut input = account();
        input.venue = Venue::Hyperliquid;
        let pending = store.add_unverified(input.clone()).await.unwrap();
        input.enabled_markets.clear();
        let verified = store
            .replace_discovered_identity(
                &pending.id,
                input.clone(),
                vec![MarketType::Futures, MarketType::Spot],
                "2026-10-12T00:00:00Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap()
            .unwrap();
        assert_ne!(verified.id, pending.id);
        assert_eq!(
            verified.verification_status,
            AccountVerificationStatus::Verified
        );
        assert_eq!(verified.resource_id(), input.exchange_account_id);
        assert!(verified.enabled_markets.is_empty());
        assert_eq!(
            verified.available_markets,
            vec![MarketType::Futures, MarketType::Spot]
        );
        assert!(store.runtime_account(&pending.id).await.is_err());
        let reopened = AccountStore::open(directory.clone(), key).unwrap();
        let credentials = reopened.credentials(&verified.id).await.unwrap();
        assert!(credentials == input.secrets);

        input.alias = "duplicate-unverified".into();
        let duplicate = reopened.add_unverified(input.clone()).await.unwrap();
        let conflict = reopened
            .replace_discovered_identity(
                &duplicate.id,
                input,
                vec![MarketType::Futures, MarketType::Spot],
                "2026-10-12T00:00:01Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        assert!(conflict.is_none());
        assert_eq!(reopened.list().await, vec![verified, duplicate]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn hyperliquid_may_resolve_the_owner_after_initial_input_validation() {
        let account = NewAccount {
            venue: Venue::Hyperliquid,
            enabled_markets: Vec::new(),
            disabled: false,
            exchange_account_id: String::new(),
            alias: "main".into(),
            secrets: AccountSecrets {
                api_key: String::new(),
                api_secret: "0000000000000000000000000000000000000000000000000000000000000001"
                    .into(),
                passphrase: None,
                futures_api_key: None,
                futures_api_secret: None,
            },
        };
        account.validate_identity().unwrap();
        assert!(account.validate().is_err());
    }

    #[test]
    fn aster_accepts_only_the_wallet_private_key_before_discovery() {
        let account = NewAccount {
            venue: Venue::Aster,
            enabled_markets: Vec::new(),
            disabled: false,
            exchange_account_id: String::new(),
            alias: "aster-main".into(),
            secrets: AccountSecrets {
                api_key: String::new(),
                api_secret: format!("0x{:064x}", 1),
                passphrase: None,
                futures_api_key: None,
                futures_api_secret: None,
            },
        };
        account.validate_identity().unwrap();
        assert!(account.validate().is_err());
    }

    #[tokio::test]
    async fn persists_only_authenticated_ciphertext_and_reloads() {
        let directory = test_directory("account-store");
        let key = [7_u8; MASTER_KEY_BYTES];
        let store = AccountStore::open(directory.clone(), key).unwrap();
        let view = store
            .add_verified(
                account(),
                "2026-08-19T00:00:00Z".into(),
                AccountWalletProfile::BinancePortfolio,
                false,
            )
            .await
            .unwrap();

        let encoded = fs::read_to_string(directory.join("accounts.json")).unwrap();
        assert!(!encoded.contains("private-secret-value"));
        assert!(!encoded.contains("public-key-1234"));
        assert_eq!(view.key_hint, "••••1234");

        let reopened = AccountStore::open(directory.clone(), key).unwrap();
        assert_eq!(
            reopened.list().await[0].wallet_profile,
            AccountWalletProfile::BinancePortfolio
        );
        let secrets = reopened.credentials(&view.id).await.unwrap();
        assert_eq!(secrets.api_key, "public-key-1234");
        assert_eq!(secrets.api_secret, "private-secret-value");
        let runtime_accounts = reopened.runtime_accounts().await.unwrap();
        assert_eq!(runtime_accounts.len(), 1);
        assert_eq!(runtime_accounts[0].id, view.id);
        assert_eq!(
            runtime_accounts[0].account.exchange_account_id,
            "exchange-42"
        );
        assert_eq!(runtime_accounts[0].account.alias, "main");
        assert_eq!(
            runtime_accounts[0].account.enabled_markets,
            vec![MarketType::Spot, MarketType::UsdmFutures]
        );
        assert_eq!(
            runtime_accounts[0].account.secrets.api_key,
            "public-key-1234"
        );
        assert_eq!(reopened.ledger_path(), directory.join("ledger.sqlite3"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn persists_discovered_hyperliquid_products_without_enabling_them() {
        let directory = test_directory("hyperliquid-discovery-only");
        let store = AccountStore::open(directory.clone(), [15_u8; MASTER_KEY_BYTES]).unwrap();
        let mut hyperliquid = account();
        hyperliquid.venue = Venue::Hyperliquid;
        hyperliquid.enabled_markets.clear();
        hyperliquid.exchange_account_id = "0x0000000000000000000000000000000000000001".into();
        hyperliquid.secrets.api_key = hyperliquid.exchange_account_id.clone();
        hyperliquid.secrets.api_secret =
            "0000000000000000000000000000000000000000000000000000000000000001".into();

        let view = store
            .add_verified_with_available(
                hyperliquid,
                vec![MarketType::Futures, MarketType::Spot],
                "2026-08-28T00:00:00Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();

        assert!(view.enabled_markets.is_empty());
        assert_eq!(
            view.available_markets,
            vec![MarketType::Futures, MarketType::Spot]
        );
        assert!(
            store.runtime_accounts().await.unwrap()[0]
                .account
                .enabled_markets
                .is_empty()
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn normalizes_v3_accounts_missing_identity_verification() {
        let directory = test_directory("account-v3-identity-compatibility");
        let key = [3_u8; MASTER_KEY_BYTES];
        let store = AccountStore::open(directory.clone(), key).unwrap();
        store
            .add_verified(
                account(),
                "2026-08-19T00:00:00Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();

        let store_path = directory.join("accounts.json");
        let mut raw_file: serde_json::Value =
            serde_json::from_slice(&fs::read(&store_path).unwrap()).unwrap();
        raw_file["accounts"].as_array_mut().unwrap()[0]
            .as_object_mut()
            .unwrap()
            .remove("identity_verified");
        write_private_file(&store_path, &serde_json::to_vec_pretty(&raw_file).unwrap()).unwrap();

        let reopened = AccountStore::open(directory.clone(), key).unwrap();
        let runtime_accounts = reopened.runtime_accounts().await.unwrap();
        assert_eq!(runtime_accounts.len(), 1);
        assert!(!runtime_accounts[0].identity_verified);

        let normalized: serde_json::Value =
            serde_json::from_slice(&fs::read(&store_path).unwrap()).unwrap();
        assert_eq!(normalized["accounts"][0]["identity_verified"], false);
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn arbitern_identity_collision_stays_pending_and_does_not_replace_existing_account() {
        let directory = test_directory("account-v3-identity-collision");
        let key = [2_u8; MASTER_KEY_BYTES];
        let store = AccountStore::open(directory.clone(), key).unwrap();
        store
            .add_verified(
                account(),
                "2026-08-19T00:00:00Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        let mut pending = account();
        pending.exchange_account_id = "legacy-placeholder".into();
        pending.alias = "legacy-alias".into();
        pending.secrets.api_key = "another-public-key".into();
        pending.secrets.api_secret = "another-private-secret".into();
        let pending_view = store
            .add_verified(
                pending.clone(),
                "2026-08-19T00:00:01Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        store.accounts.write().await[1].identity_verified = false;

        pending.exchange_account_id = "exchange-42".into();
        let replaced = store
            .replace_discovered_identity(
                &pending_view.id,
                pending,
                vec![MarketType::Spot, MarketType::UsdmFutures],
                "2026-08-19T00:00:02Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        assert!(replaced.is_none());

        let views = store.list().await;
        assert_eq!(views.len(), 2);
        assert_eq!(
            views[1].verification_status,
            AccountVerificationStatus::PendingRediscovery
        );
        let runtimes = store.runtime_accounts().await.unwrap();
        assert!(!runtimes[1].identity_verified);
        assert_eq!(
            runtimes[1].account.exchange_account_id,
            "legacy-placeholder"
        );
        let update_error = store
            .update_verified(
                &pending_view.id,
                "still-pending".into(),
                vec![MarketType::Spot],
                false,
            )
            .await
            .unwrap_err();
        assert!(update_error.to_string().contains("rediscovery is pending"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn rejects_duplicate_public_identity() {
        let directory = test_directory("account-duplicate");
        let store = AccountStore::open(directory.clone(), [9_u8; MASTER_KEY_BYTES]).unwrap();
        store
            .add_verified(
                account(),
                "2026-08-19T00:00:00Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        let error = store
            .add_verified(
                account(),
                "2026-08-19T00:00:01Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("already exists"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn arbitern_allows_the_same_credentials_for_another_discovered_identity() {
        let directory = test_directory("account-credential-duplicate");
        let store = AccountStore::open(directory.clone(), [8_u8; MASTER_KEY_BYTES]).unwrap();
        store
            .add_verified(
                account(),
                "2026-08-19T00:00:00Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        let mut duplicate = account();
        duplicate.exchange_account_id = "exchange-43".into();
        duplicate.alias = "secondary-alias".into();

        let second = store
            .add_verified(
                duplicate,
                "2026-08-19T00:00:01Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        assert_eq!(second.exchange_account_id, "exchange-43");
        assert_eq!(store.len().await, 2);
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn updates_enabled_markets_and_removes_a_logical_account() {
        let directory = test_directory("account-update");
        let store = AccountStore::open(directory.clone(), [4_u8; MASTER_KEY_BYTES]).unwrap();
        let created = store
            .add_verified(
                account(),
                "2026-08-19T00:00:00Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        let updated = store
            .update_verified(&created.id, "renamed".into(), vec![MarketType::Stock], true)
            .await
            .unwrap();
        assert_eq!(updated.enabled_markets, vec![MarketType::Stock]);
        assert_eq!(
            updated.available_markets,
            vec![MarketType::Spot, MarketType::UsdmFutures]
        );
        assert_eq!(updated.alias, "renamed");
        assert!(updated.disabled);
        assert_eq!(updated.verified_at, "2026-08-19T00:00:00Z");
        let secrets = store.runtime_account(&created.id).await.unwrap().secrets;
        assert_eq!(secrets.api_key, account().secrets.api_key);
        assert_eq!(secrets.api_secret, account().secrets.api_secret);
        assert_eq!(store.remove(&created.id).await.unwrap().id, created.id);
        assert_eq!(store.len().await, 0);
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn explicit_discovery_refresh_persists_capabilities_and_disables_revoked_products() {
        let directory = test_directory("account-discovery-refresh");
        let store = AccountStore::open(directory.clone(), [14_u8; MASTER_KEY_BYTES]).unwrap();
        let created = store
            .add_verified(
                account(),
                "2026-08-19T00:00:00Z".into(),
                AccountWalletProfile::Standard,
                false,
            )
            .await
            .unwrap();
        store
            .update_verified(&created.id, "main".into(), vec![MarketType::Spot], false)
            .await
            .unwrap();

        let refreshed = store
            .refresh_discovery(
                &created.id,
                &created.exchange_account_id,
                vec![MarketType::Stock, MarketType::UsdmFutures],
                AccountWalletProfile::BinancePortfolio,
                "2026-08-23T00:00:00Z".into(),
                true,
            )
            .await
            .unwrap();

        assert!(refreshed.enabled_markets.is_empty());
        assert_eq!(
            refreshed.available_markets,
            vec![MarketType::Stock, MarketType::UsdmFutures]
        );
        assert_eq!(
            refreshed.wallet_profile,
            AccountWalletProfile::BinancePortfolio
        );
        assert_eq!(refreshed.verified_at, "2026-08-23T00:00:00Z");
        assert!(refreshed.funds_permission_enabled);
        drop(store);
        let reopened = AccountStore::open(directory.clone(), [14_u8; MASTER_KEY_BYTES]).unwrap();
        let reopened_view = &reopened.list().await[0];
        assert!(reopened_view.enabled_markets.is_empty());
        assert_eq!(
            reopened_view.available_markets,
            vec![MarketType::Stock, MarketType::UsdmFutures]
        );
        assert_eq!(
            reopened_view.wallet_profile,
            AccountWalletProfile::BinancePortfolio
        );
        assert!(reopened_view.funds_permission_enabled);
        assert_eq!(
            reopened.runtime_accounts().await.unwrap()[0].wallet_profile,
            AccountWalletProfile::BinancePortfolio
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn removes_temporarily_unsupported_coinm_markets_from_stored_accounts() {
        let mut accounts = vec![
            StoredAccount {
                id: "mixed".into(),
                venue: Venue::Bybit,
                enabled_markets: vec![MarketType::CoinmFutures, MarketType::Spot],
                available_markets: vec![MarketType::CoinmFutures, MarketType::Spot],
                disabled: false,
                exchange_account_id: "mixed-id".into(),
                alias: "mixed".into(),
                identity_verified: true,
                key_hint: "••••test".into(),
                verified_at: "2026-08-21T00:00:00Z".into(),
                funds_permission_enabled: false,
                wallet_profile: AccountWalletProfile::Standard,
                nonce: String::new(),
                ciphertext: String::new(),
            },
            StoredAccount {
                id: "coinm-only".into(),
                venue: Venue::Binance,
                enabled_markets: vec![MarketType::CoinmFutures],
                available_markets: vec![MarketType::CoinmFutures],
                disabled: false,
                exchange_account_id: "coinm-only-id".into(),
                alias: "coinm-only".into(),
                identity_verified: true,
                key_hint: "••••test".into(),
                verified_at: "2026-08-21T00:00:00Z".into(),
                funds_permission_enabled: false,
                wallet_profile: AccountWalletProfile::Standard,
                nonce: String::new(),
                ciphertext: String::new(),
            },
        ];

        assert!(remove_temporarily_unsupported_markets(&mut accounts));
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].enabled_markets, vec![MarketType::Spot]);
        assert!(accounts[1].enabled_markets.is_empty());
        assert!(accounts[1].available_markets.is_empty());
    }

    #[test]
    fn arbitern_allows_an_account_with_no_enabled_products() {
        assert!(validate_enabled_markets(&[]).is_ok());
    }

    #[tokio::test]
    async fn migrates_market_scoped_v1_rows_into_one_logical_account() {
        let directory = test_directory("account-v1-migration");
        prepare_private_directory(&directory).unwrap();
        let key = [5_u8; MASTER_KEY_BYTES];
        let source = account();
        let mut rows = Vec::new();
        for market_type in [MarketType::Spot, MarketType::UsdmFutures] {
            let id = {
                let mut hasher = Sha256::new();
                hasher.update(source.venue.as_str());
                hasher.update(b"\0");
                hasher.update(market_type.as_str());
                hasher.update(b"\0");
                hasher.update(source.alias.as_bytes());
                format!("acct_{}", hex::encode(&hasher.finalize()[..10]))
            };
            let mut row = LegacyStoredAccount {
                id,
                venue: source.venue,
                market_type,
                account_id: source.alias.clone(),
                key_hint: key_hint(&source.secrets.api_key),
                verified_at: "2026-08-19T00:00:00Z".into(),
                nonce: String::new(),
                ciphertext: String::new(),
            };
            let encrypted =
                encrypt_payload(&key, &source.secrets, &legacy_account_aad(&row)).unwrap();
            row.nonce = encrypted.0;
            row.ciphertext = encrypted.1;
            rows.push(row);
        }
        write_private_file(
            &directory.join("accounts.json"),
            &serde_json::to_vec_pretty(&LegacyAccountStoreFile {
                schema_version: 1,
                accounts: rows,
            })
            .unwrap(),
        )
        .unwrap();

        let store = AccountStore::open(directory.clone(), key).unwrap();
        let accounts = store.list().await;
        assert_eq!(accounts.len(), 1);
        assert_eq!(
            accounts[0].enabled_markets,
            vec![MarketType::Spot, MarketType::UsdmFutures]
        );
        let encoded = fs::read_to_string(directory.join("accounts.json")).unwrap();
        assert!(encoded.contains("\"schema_version\": 3"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn v2_migration_merges_gate_and_crossex_with_the_same_credentials() {
        let directory = test_directory("account-v2-gate-migration");
        prepare_private_directory(&directory).unwrap();
        let key = [6_u8; MASTER_KEY_BYTES];
        let secrets = account().secrets;
        let mut rows = Vec::new();
        for (id, venue, account_id, enabled_markets) in [
            (
                "gate-standard",
                Venue::Gate,
                "gate-main",
                vec![MarketType::Futures, MarketType::Spot],
            ),
            (
                "gate-cross",
                Venue::GateCrossEx,
                "gate-cross",
                vec![MarketType::Futures, MarketType::Spot],
            ),
        ] {
            let mut row = LegacyV2StoredAccount {
                id: id.into(),
                venue,
                enabled_markets,
                disabled: false,
                account_id: account_id.into(),
                key_hint: key_hint(&secrets.api_key),
                verified_at: "2026-08-20T00:00:00Z".into(),
                nonce: String::new(),
                ciphertext: String::new(),
            };
            let encrypted = encrypt_payload(&key, &secrets, &v2_account_aad(&row)).unwrap();
            row.nonce = encrypted.0;
            row.ciphertext = encrypted.1;
            rows.push(row);
        }
        write_private_file(
            &directory.join("accounts.json"),
            &serde_json::to_vec_pretty(&LegacyV2AccountStoreFile {
                schema_version: 2,
                accounts: rows,
            })
            .unwrap(),
        )
        .unwrap();

        let store = AccountStore::open(directory.clone(), key).unwrap();
        let accounts = store.list().await;
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].venue, Venue::Gate);
        assert_eq!(accounts[0].alias, "gate-main");
        assert_eq!(
            accounts[0].enabled_markets,
            vec![
                MarketType::CrossExFutures,
                MarketType::CrossExSpot,
                MarketType::Futures,
                MarketType::Spot,
            ]
        );
        let runtime = store.runtime_accounts().await.unwrap();
        assert!(!runtime[0].identity_verified);
        assert_eq!(runtime[0].account.exchange_account_id, "gate-main");
        assert!(
            fs::read_to_string(directory.join("accounts.json"))
                .unwrap()
                .contains("\"schema_version\": 3")
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rejects_wrong_key_when_reopening() {
        let directory = test_directory("account-key");
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let store = AccountStore::open(directory.clone(), [1_u8; MASTER_KEY_BYTES]).unwrap();
            store
                .add_verified(
                    account(),
                    "2026-08-19T00:00:00Z".into(),
                    AccountWalletProfile::Standard,
                    false,
                )
                .await
                .unwrap();
        });
        let error = AccountStore::open(directory.clone(), [2_u8; MASTER_KEY_BYTES])
            .err()
            .expect("wrong key must fail");
        assert!(error.to_string().contains("cannot decrypt stored account"));
        fs::remove_dir_all(directory).unwrap();
    }
}
