//! 负责通知配置的持久化、更新、删除和查询；输入是通知端口请求，输出是通知配置投影；不负责通知发送、账户状态或其他控制资源。

use super::{
    Notification, NotificationStatePort, NotificationUpdate, OperatorStateError,
    SqlitePersistenceAdapter, decode_notification_row, operator_constraint_or_storage,
    operator_storage_error, read_notification_row, serialize_operator, validate_operator_identity,
};
use async_trait::async_trait;
use rusqlite::{OptionalExtension, params};

#[async_trait]
impl NotificationStatePort for SqlitePersistenceAdapter {
    async fn insert_notification(
        &self,
        notification: Notification,
    ) -> Result<(), OperatorStateError> {
        if !notification.is_valid() || notification.cooldown_ms > i64::MAX as u64 {
            return Err(OperatorStateError::InvalidRequest(
                "notification is invalid".into(),
            ));
        }
        let cooldown_ms = i64::try_from(notification.cooldown_ms).map_err(|_| {
            OperatorStateError::InvalidRequest("notification cooldown is out of range".into())
        })?;
        self.with_operator_connection(move |connection| {
            connection
                .execute(
                    "INSERT INTO notifications
                     (id, alias, config_json, cooldown_ms, disabled)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        notification.id,
                        notification.alias,
                        serialize_operator(&notification.config)?,
                        cooldown_ms,
                        notification.disabled,
                    ],
                )
                .map(|_| ())
                .map_err(operator_constraint_or_storage(
                    "notification identity or alias already exists",
                ))
        })
        .await
    }

    async fn update_notification(
        &self,
        update: NotificationUpdate,
    ) -> Result<(), OperatorStateError> {
        if !update.is_valid() || update.cooldown_ms > i64::MAX as u64 {
            return Err(OperatorStateError::InvalidRequest(
                "notification update is invalid".into(),
            ));
        }
        let cooldown_ms = i64::try_from(update.cooldown_ms).map_err(|_| {
            OperatorStateError::InvalidRequest("notification cooldown is out of range".into())
        })?;
        self.with_operator_connection(move |connection| {
            connection
                .execute(
                    "UPDATE notifications
                     SET alias = ?2, cooldown_ms = ?3, disabled = ?4 WHERE id = ?1",
                    params![update.id, update.alias, cooldown_ms, update.disabled,],
                )
                .map(|_| ())
                .map_err(operator_constraint_or_storage(
                    "notification alias already exists",
                ))
        })
        .await
    }

    async fn delete_notification(&self, id: &str) -> Result<(), OperatorStateError> {
        validate_operator_identity(id, "notification")?;
        let id = id.to_owned();
        self.with_operator_connection(move |connection| {
            connection
                .execute("DELETE FROM notifications WHERE id = ?1", params![id])
                .map(|_| ())
                .map_err(operator_storage_error)
        })
        .await
    }

    async fn load_notification(
        &self,
        id: &str,
    ) -> Result<Option<Notification>, OperatorStateError> {
        validate_operator_identity(id, "notification")?;
        let id = id.to_owned();
        self.with_operator_connection(move |connection| {
            connection
                .query_row(
                    "SELECT id, alias, config_json, cooldown_ms, disabled
                     FROM notifications WHERE id = ?1 LIMIT 1",
                    params![id],
                    read_notification_row,
                )
                .optional()
                .map_err(operator_storage_error)?
                .map(decode_notification_row)
                .transpose()
        })
        .await
    }

    async fn list_notifications(&self) -> Result<Vec<Notification>, OperatorStateError> {
        self.with_operator_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id, alias, config_json, cooldown_ms, disabled
                     FROM notifications ORDER BY rowid ASC",
                )
                .map_err(operator_storage_error)?;
            statement
                .query_map([], read_notification_row)
                .map_err(operator_storage_error)?
                .map(|row| {
                    row.map_err(operator_storage_error)
                        .and_then(decode_notification_row)
                })
                .collect()
        })
        .await
    }
}
