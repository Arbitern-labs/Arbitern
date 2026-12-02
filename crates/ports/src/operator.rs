//! 操作员通知、访问令牌和操作日志的状态端口，以及通知渠道投递契约。
//! 输入是领域配置、令牌、日志记录和已格式化消息，输出是持久化查询结果或投递成功/错误；状态端口跨运行时保存，投递随一次调用完成。
//! 控制面认证与授权策略、API 编排、渠道 HTTP 协议和具体存储实现不属于本模块。

use arb_domain::{
    AccessTokenRecord, NewOperatorLogRecord, Notification, NotificationConfig, NotificationUpdate,
    OperatorLogPage, OperatorLogQuery,
};
use async_trait::async_trait;
use thiserror::Error;

#[async_trait]
pub trait NotificationStatePort: Send + Sync {
    async fn insert_notification(
        &self,
        notification: Notification,
    ) -> Result<(), OperatorStateError>;

    async fn update_notification(
        &self,
        update: NotificationUpdate,
    ) -> Result<(), OperatorStateError>;

    async fn delete_notification(&self, id: &str) -> Result<(), OperatorStateError>;

    async fn load_notification(&self, id: &str)
    -> Result<Option<Notification>, OperatorStateError>;

    async fn list_notifications(&self) -> Result<Vec<Notification>, OperatorStateError>;
}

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

#[async_trait]
pub trait NotificationDeliveryPort: Send + Sync {
    async fn deliver(
        &self,
        config: &NotificationConfig,
        message: &[String],
    ) -> Result<(), NotificationDeliveryError>;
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

#[derive(Debug, Error)]
pub enum NotificationDeliveryError {
    #[error("invalid notification request: {0}")]
    InvalidRequest(String),
    #[error("notification delivery failed: {0}")]
    Delivery(String),
}
