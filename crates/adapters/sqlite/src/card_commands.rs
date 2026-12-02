//! 保存卡片設定版本與命令回執。受理交易將設定、版本、回執和審計一併提交。
//! 再平衡的內存派送與 HTTP 重試分類由上層負責。

use crate::{
    ControlStateError, HedgingStatus, StoredHedging, control_constraint_or_storage,
    control_storage_error, ensure_active_pair_available, hedging_status_text, load_stored_hedging,
    serialize_control, validate_hedging_strategy,
};
use arb_ports::card_commands::{
    CARD_COMMAND_RETENTION_MS, CardCommand, CardCommandReceipt, CardCommandRequest,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub(crate) fn revision(connection: &Connection, id: &str) -> Result<i64, ControlStateError> {
    connection
        .query_row(
            "SELECT settings_revision FROM hedgings WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(control_storage_error)?
        .ok_or_else(|| ControlStateError::NotFound(format!("hedging {id}")))
}

pub(crate) fn require_update(changed: usize) -> Result<(), ControlStateError> {
    if changed == 1 {
        Ok(())
    } else {
        Err(ControlStateError::StaleCardSettings)
    }
}

pub(crate) fn change_status(
    connection: &Connection,
    id: &str,
    expected: i64,
    action: CardCommand,
) -> Result<StoredHedging, ControlStateError> {
    let mut stored = load_stored_hedging(connection, id)?
        .ok_or_else(|| ControlStateError::NotFound(format!("hedging {id}")))?;
    let hedging = &mut stored.hedging;
    match action {
        CardCommand::Enable {} => {
            validate_hedging_strategy(connection, &hedging.strategy, &hedging.params)?;
            ensure_active_pair_available(
                connection,
                Some(id),
                &hedging.long.storage_key(),
                &hedging.short.storage_key(),
                &hedging.strategy,
                HedgingStatus::Running,
            )?;
            hedging.status = HedgingStatus::Running;
        }
        CardCommand::Disable {} => hedging.status = HedgingStatus::Disabled,
        CardCommand::Close {} => {
            hedging.quantity = rust_decimal::Decimal::ZERO;
            hedging.status = HedgingStatus::ReduceOnly;
            stored.written_notional = None;
        }
        CardCommand::Rebalance { .. } => {}
    }
    require_update(
        connection
            .execute(
                "UPDATE hedgings SET status = ?2, payload_json = ?3, written_notional = ?4,
                 settings_revision = settings_revision + 1
                 WHERE id = ?1 AND settings_revision = ?5",
                params![
                    id,
                    hedging_status_text(hedging.status),
                    serialize_control(hedging)?,
                    stored.written_notional.map(|value| value.to_string()),
                    expected
                ],
            )
            .map_err(control_constraint_or_storage(
                "active hedging leg conflicts",
            ))?,
    )?;
    Ok(stored)
}

pub(crate) fn receipt(
    connection: &Connection,
    token_id: &str,
    key: &str,
    now_ms: i64,
) -> Result<Option<CardCommandReceipt>, ControlStateError> {
    connection
        .query_row(
            "SELECT command_id, fingerprint, revision, pending FROM card_command_receipts
             WHERE token_id = ?1 AND key = ?2 AND expires_at_ms > ?3",
            params![token_id, key, now_ms],
            |row| {
                Ok(CardCommandReceipt {
                    command_id: row.get(0)?,
                    fingerprint: row.get(1)?,
                    revision: row.get(2)?,
                    pending: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(control_storage_error)
}

pub(crate) fn accept(
    connection: &mut Connection,
    request: CardCommandRequest,
) -> Result<CardCommandReceipt, ControlStateError> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(control_storage_error)?;
    let CardCommandRequest {
        token_id,
        key,
        fingerprint,
        command_id,
        card_id,
        action,
        expected_revision,
        now_ms,
    } = request;
    if receipt(&tx, &token_id, &key, now_ms)?.is_some() {
        return Err(ControlStateError::CardCommandKeyExists);
    }
    if revision(&tx, &card_id)? != expected_revision {
        return Err(ControlStateError::StaleCardSettings);
    }
    let stored = load_stored_hedging(&tx, &card_id)?
        .ok_or_else(|| ControlStateError::NotFound(format!("hedging {card_id}")))?;
    if stored.hedging.is_manual_close() && !matches!(action, CardCommand::Close {}) {
        return Err(ControlStateError::CardClosing);
    }
    change_status(&tx, &card_id, expected_revision, action)?;
    let revision = expected_revision + 1;
    let pending = action.is_rebalance();
    tx.execute(
        "DELETE FROM card_command_receipts WHERE expires_at_ms <= ?1",
        [now_ms],
    )
    .map_err(control_storage_error)?;
    tx.execute(
        "INSERT INTO card_command_audit
         (command_id, token_id, card_id, action_json, expected_revision, revision, accepted_at_ms, result)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'accepted')",
        params![command_id, token_id, card_id, serialize_control(&action)?, expected_revision, revision, now_ms],
    )
    .map_err(control_storage_error)?;
    tx.execute(
        "INSERT INTO card_command_receipts
         (token_id, key, command_id, fingerprint, revision, pending, expires_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            token_id,
            key,
            command_id,
            fingerprint,
            revision,
            pending,
            now_ms.saturating_add(CARD_COMMAND_RETENTION_MS)
        ],
    )
    .map_err(control_storage_error)?;
    tx.commit().map_err(control_storage_error)?;
    Ok(CardCommandReceipt {
        command_id,
        fingerprint,
        revision,
        pending,
    })
}
