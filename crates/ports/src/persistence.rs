//! 不可变账本事实的追加、去重、回放、审计和重启恢复契约。
//! 输入是带账户范围的领域事实或有界回放查询，输出是序号/幂等结果、审计轨迹、恢复快照和按卡片归属的只读订单历史；批量追加要求原子完成。
//! 账本事实的业务生成与解释、交易所协议、数据库 schema 和执行监督策略不属于本模块。

use arb_domain::{
    AccountPosition, AccountScope, HistoryWindow, LedgerEvent, LedgerFactKind, OrderStateFact,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateReason {
    EventId,
    VenueOrderId,
    VenueFillId,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum AppendOutcome {
    Inserted {
        sequence: u64,
    },
    Duplicate {
        existing_sequence: u64,
        reason: DuplicateReason,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct PersistedLedgerEvent {
    pub sequence: u64,
    pub event: LedgerEvent,
}

/// Bounded, inclusive-exclusive replay request for one account.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct LedgerReplayQuery {
    pub account: AccountScope,
    pub window: HistoryWindow,
    /// Empty means all fact kinds.
    pub kinds: Vec<LedgerFactKind>,
    pub after_sequence: Option<u64>,
    pub limit: u32,
}

impl LedgerReplayQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.window.is_valid()
            && (1..=10_000).contains(&self.limit)
            && !self.account.account_id.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct OrderAuditTrail {
    pub account: AccountScope,
    pub venue_order_id: Option<String>,
    pub client_order_id: Option<String>,
    pub events: Vec<PersistedLedgerEvent>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct FillAuditTrail {
    pub account: AccountScope,
    pub fill_id: String,
    pub events: Vec<PersistedLedgerEvent>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RecoveredOrder {
    pub client_order_id: String,
    pub venue_order_id: Option<String>,
    pub latest_state: Option<OrderStateFact>,
    pub events: Vec<PersistedLedgerEvent>,
}

/// One card-attributed order for read-only history: the persisted intent (with ownership) and the
/// newest exchange state for the same client order id, if any arrived.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct OwnedOrderRecord {
    pub intent: PersistedLedgerEvent,
    pub latest_state: Option<OrderStateFact>,
}

/// Minimal durable state needed to restart execution supervision without treating memory as truth.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RestartRecovery {
    pub account: AccountScope,
    pub through_sequence: u64,
    pub unresolved_orders: Vec<RecoveredOrder>,
    pub latest_positions: Vec<AccountPosition>,
}

/// Database-neutral immutable fact store. `SQLite` and `PostgreSQL` adapters implement the same
/// port.
#[async_trait]
pub trait PersistencePort: Send + Sync {
    async fn append(&self, event: LedgerEvent) -> Result<AppendOutcome, PersistenceError>;

    /// Appends one atomic batch. A duplicate is a successful idempotent outcome, while any other
    /// failure rolls the complete batch back.
    async fn append_batch(
        &self,
        events: Vec<LedgerEvent>,
    ) -> Result<Vec<AppendOutcome>, PersistenceError>;

    async fn replay(
        &self,
        query: &LedgerReplayQuery,
    ) -> Result<Vec<PersistedLedgerEvent>, PersistenceError>;

    /// Loads the newest immutable facts across all locally managed accounts.
    async fn recent(&self, limit: u32) -> Result<Vec<PersistedLedgerEvent>, PersistenceError>;

    async fn audit_order(
        &self,
        account: &AccountScope,
        order_id: &str,
    ) -> Result<OrderAuditTrail, PersistenceError>;

    async fn audit_fill(
        &self,
        account: &AccountScope,
        fill_id: &str,
    ) -> Result<FillAuditTrail, PersistenceError>;

    async fn recover_account(
        &self,
        account: &AccountScope,
    ) -> Result<RestartRecovery, PersistenceError>;

    /// Newest order intents attributed to one card (`ownership.hedging`), newest first, each with
    /// its latest exchange state. Read-only display query; never used by execution decisions.
    async fn hedging_orders(
        &self,
        hedging: &str,
        limit: u32,
    ) -> Result<Vec<OwnedOrderRecord>, PersistenceError>;
}

#[derive(Debug, Error)]
pub enum PersistenceError {
    #[error("invalid persistence request: {0}")]
    InvalidRequest(String),
    #[error("immutable ledger conflict: {0}")]
    Conflict(String),
    #[error("ledger storage error: {0}")]
    Storage(String),
    #[error("ledger contains invalid persisted data: {0}")]
    CorruptData(String),
}
