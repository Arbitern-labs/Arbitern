//! 保存 Hyperliquid API Wallet 与目标账户身份的凭据值对象。
//! 输入是用户注入的私钥、网络和可选账户地址；本模块不签名、不发送请求，也不持有产品生命周期。

use std::fmt;

#[derive(Clone)]
pub struct HyperliquidCredentials {
    pub(crate) private_key_hex: String,
    pub(crate) is_mainnet: bool,
    pub(crate) vault_address: Option<String>,
    pub(crate) account_address: Option<String>,
}

impl HyperliquidCredentials {
    #[must_use]
    pub fn new(private_key_hex: impl Into<String>, is_mainnet: bool) -> Self {
        Self {
            private_key_hex: private_key_hex.into(),
            is_mainnet,
            vault_address: None,
            account_address: None,
        }
    }

    #[must_use]
    pub fn with_vault_address(mut self, address: impl Into<String>) -> Self {
        self.vault_address = Some(address.into().to_ascii_lowercase());
        self
    }

    /// Sets the actual master, sub-account, or vault address used by Info queries.
    /// This must not be an API agent wallet address.
    #[must_use]
    pub fn with_account_address(mut self, address: impl Into<String>) -> Self {
        self.account_address = Some(address.into().to_ascii_lowercase());
        self
    }

    pub(crate) const fn is_mainnet(&self) -> bool {
        self.is_mainnet
    }

    pub(crate) fn private_key_hex(&self) -> &str {
        &self.private_key_hex
    }

    pub(crate) fn account_address(&self) -> Option<&str> {
        self.account_address.as_deref()
    }
}

impl fmt::Debug for HyperliquidCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HyperliquidCredentials")
            .field("private_key_hex", &"[REDACTED]")
            .field("is_mainnet", &self.is_mainnet)
            .field("vault_address", &self.vault_address)
            .field("account_address", &self.account_address)
            .finish()
    }
}
