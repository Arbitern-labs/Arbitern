//! 操作员访问令牌和操作日志的状态端口。
//! 输入是领域令牌、日志记录和查询条件，输出是持久化查询结果；控制面认证与授权策略、API 编排和具体存储实现不属于本模块。

use arb_domain::{AccessTokenRecord, NewOperatorLogRecord, OperatorLogPage, OperatorLogQuery};
use async_trait::async_trait;
use thiserror::Error;

#[async_trait]
pub trait AccessTokenStatePort: Send + Sync {
    async fn insert_access_token(&self, token: AccessTokenRecord)
    -> Result<(), OperatorStateError>;

    async fn list_access_tokens(&self) -> Result<Vec<AccessTokenRecord>, OperatorStateError>;

    async fn find_access_token_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError>;

    async fn find_access_token_by_id(
        &self,
        id: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError>;

    async fn rename_access_token(&self, id: &str, alias: &str) -> Result<(), OperatorStateError>;

    async fn touch_access_token(
        &self,
        id: &str,
        last_used_at_ns: i64,
    ) -> Result<(), OperatorStateError>;

    async fn revoke_access_token(&self, id: &str) -> Result<(), OperatorStateError>;
}

#[async_trait]
pub trait OperatorLogStatePort: Send + Sync {
    async fn append_logs(
        &self,
        records: Vec<NewOperatorLogRecord>,
    ) -> Result<(), OperatorStateError>;

    async fn list_logs(
        &self,
        query: OperatorLogQuery,
    ) -> Result<OperatorLogPage, OperatorStateError>;

    /// 删除早于 `timestamp` 的日志；`except_events` 中的精确 event 不受本次删除影响，由调用方另设保留期。
    async fn delete_logs_before(
        &self,
        timestamp: i64,
        except_events: &[&str],
    ) -> Result<(), OperatorStateError>;
}

#[derive(Debug, Error)]
pub enum OperatorStateError {
    #[error("invalid operator-state request: {0}")]
    InvalidRequest(String),
    #[error("operator-state conflict: {0}")]
    Conflict(String),
    #[error("operator-state row not found: {0}")]
    NotFound(String),
    #[error("operator-state storage error: {0}")]
    Storage(String),
    #[error("operator-state contains invalid persisted data: {0}")]
    CorruptData(String),
}
