//! 显式开发清理的持久交易状态重置。
//!
//! 只在操作者已完成全账户清仓、应用所有写入任务已停止后调用；一个事务清空交易事实、
//! 轮次、目标和日志并停用策略，保留账户以外的策略/监控配置、目录、通知与访问令牌。
//! 它不访问交易所、不判断清仓是否完成，也不承担正常启动的数据兼容迁移。

use crate::{SqlitePersistenceAdapter, storage_error};
use arb_ports::PersistenceError;
use rusqlite::params;

impl SqlitePersistenceAdapter {
    /// Clears development trading state after all producers have been joined. Normal ledger
    /// append-only protection is restored inside the same transaction; failures roll everything back.
    ///
    /// # Errors
    /// Returns a storage error without committing a partial reset.
    pub async fn reset_trading_state(&self) -> Result<(), PersistenceError> {
        self.with_connection(|connection| {
            let transaction = connection.transaction().map_err(storage_error)?;
            // These five immutable tables can only be cleared by this explicit maintenance path.
            for table in [
                "ledger_events",
                "order_identities",
                "fill_identities",
                "adjustments",
                "hedging_forced_reductions",
            ] {
                let trigger = format!("{table}_immutable_delete");
                let restore: String = transaction
                    .query_row(
                        "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                        params![trigger],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)?;
                transaction
                    .execute_batch(&format!("DROP TRIGGER {trigger}; DELETE FROM {table};"))
                    .map_err(storage_error)?;
                transaction.execute_batch(&restore).map_err(storage_error)?;
            }
            transaction
                .execute_batch(
                    "DELETE FROM card_funding_snapshot;
                     DELETE FROM card_state;
                     DELETE FROM card_profits;
                     DELETE FROM episode_fills;
                     DELETE FROM episode_fundings;
                     DELETE FROM episodes;
                     DELETE FROM pair_targets;
                     DELETE FROM logs;
                     DELETE FROM sqlite_sequence WHERE name = 'ledger_events';
                     UPDATE hedgings SET status = 'disabled', written_notional = NULL,
                       settings_revision = settings_revision + 1,
                       payload_json = json_set(payload_json, '$.status', 'disabled', '$.quantity', '0');",
                )
                .map_err(storage_error)?;
            transaction.commit().map_err(storage_error)
        })
        .await
    }
}
