//! 保存账户前发现的产品集合、钱包模式和交易所身份。它承载验证结果，协议探测和账户存储由外层负责。

use crate::MarketType;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountWalletProfile {
    #[default]
    Standard,
    BinanceClassic,
    BinancePortfolio,
    BitgetClassic,
    BitgetUnified,
    GateClassic,
    GateUnified,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AccountDiscovery {
    pub exchange_account_id: Option<String>,
    pub markets: Vec<MarketType>,
    pub wallet_profile: AccountWalletProfile,
    /// 交易所报告的提现或资金划转能力；仅供后台状态和前端安全提示使用。
    pub funds_permission_enabled: bool,
}

impl AccountDiscovery {
    #[must_use]
    pub fn standard(markets: Vec<MarketType>) -> Self {
        Self {
            exchange_account_id: None,
            markets,
            wallet_profile: AccountWalletProfile::Standard,
            funds_permission_enabled: false,
        }
    }

    #[must_use]
    pub fn with_funds_permission(mut self, enabled: bool) -> Self {
        self.funds_permission_enabled = enabled;
        self
    }
}
