//! 卡片命令的持久化契約。定義設定版本、受理識別和回執狀態，供控制用例與儲存端口交換。
//! HTTP 頭欄位、令牌授權和交易執行由其他模塊負責。

use arb_domain::CardRebalanceMode;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum CardCommand {
    Enable {},
    Disable {},
    Close {},
    Rebalance { mode: CardRebalanceMode },
}

impl CardCommand {
    #[must_use]
    pub const fn is_rebalance(self) -> bool {
        matches!(self, Self::Rebalance { .. })
    }
}

#[derive(Clone, Debug)]
pub struct CardCommandRequest {
    pub token_id: String,
    pub key: String,
    pub fingerprint: String,
    pub command_id: String,
    pub card_id: String,
    pub action: CardCommand,
    pub expected_revision: i64,
    pub now_ms: i64,
}

#[derive(Clone, Debug)]
pub struct CardCommandReceipt {
    pub command_id: String,
    pub fingerprint: String,
    pub revision: i64,
    pub pending: bool,
}

pub const CARD_COMMAND_RETENTION_MS: i64 = 86_400_000;
