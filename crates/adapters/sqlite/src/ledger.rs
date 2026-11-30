//! 负责不可变账本事件的追加、重放、审计、重启恢复和按卡片归属的只读订单历史；输入是账本端口请求，输出是账本结果与审计投影；不负责控制资源、Episode 或交易执行。

use super::{
    AccountScope, AppendOutcome, FillAuditTrail, LedgerEvent, LedgerReplayQuery, OrderAuditTrail,
    OwnedOrderRecord, PersistedLedgerEvent, PersistenceError, PersistencePort, RestartRecovery,
    SqlitePersistenceAdapter, hedging_order_records, insert_event, load_events, recent_events,
    recover, replay_events, storage_error, validate_audit_identity,
};
use async_trait::async_trait;
use rusqlite::{TransactionBehavior, params};

#[async_trait]
impl PersistencePort for SqlitePersistenceAdapter {
    async fn append(&self, event: LedgerEvent) -> Result<AppendOutcome, PersistenceError> {
        let mut outcomes = self.append_batch(vec![event]).await?;
        outcomes
            .pop()
            .ok_or_else(|| PersistenceError::Storage("single append returned no outcome".into()))
    }

    async fn append_batch(
        &self,
        events: Vec<LedgerEvent>,
    ) -> Result<Vec<AppendOutcome>, PersistenceError> {
        if events.is_empty() {
            return Err(PersistenceError::InvalidRequest(
                "append batch must not be empty".into(),
            ));
        }
        if events.iter().any(|event| !event.is_valid()) {
            return Err(PersistenceError::InvalidRequest(
                "ledger event contains an empty identity or invalid timestamp".into(),
            ));
        }
        self.with_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            let mut outcomes = Vec::with_capacity(events.len());
            for event in events {
                outcomes.push(insert_event(&transaction, &event)?);
            }
            transaction.commit().map_err(storage_error)?;
            Ok(outcomes)
        })
        .await
    }

    async fn replay(
        &self,
        query: &LedgerReplayQuery,
    ) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
        if !query.is_valid() {
            return Err(PersistenceError::InvalidRequest(
                "replay requires a valid account, time window and limit 1..=10000".into(),
            ));
        }
        let query = query.clone();
        self.with_connection(move |connection| replay_events(connection, &query))
            .await
    }

    async fn recent(&self, limit: u32) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
        if !(1..=10_000).contains(&limit) {
            return Err(PersistenceError::InvalidRequest(
                "recent ledger query requires limit 1..=10000".into(),
            ));
        }
        self.with_connection(move |connection| recent_events(connection, limit))
            .await
    }

    async fn audit_order(
        &self,
        account: &AccountScope,
        order_id: &str,
    ) -> Result<OrderAuditTrail, PersistenceError> {
        validate_audit_identity(account, order_id, "order")?;
        let account = account.clone();
        let order_id = order_id.to_owned();
        self.with_connection(move |connection| {
            let direct_events = load_events(
                connection,
                "venue = ?1 AND account_id = ?2 AND (order_id = ?3 OR client_order_id = ?3)",
                params![account.venue.as_str(), &account.account_id, &order_id],
            )?;
            let venue_order_id = direct_events
                .iter()
                .find_map(|event| event.event.fact.venue_order_id().map(str::to_owned));
            let client_order_id = direct_events
                .iter()
                .find_map(|event| event.event.fact.client_order_id().map(str::to_owned));
            let venue_lookup = venue_order_id.as_deref().unwrap_or(&order_id);
            let client_lookup = client_order_id.as_deref().unwrap_or(&order_id);
            let events = if venue_lookup != order_id || client_lookup != order_id {
                load_events(
                    connection,
                    "venue = ?1 AND account_id = ?2 AND (
                        order_id IN (?3, ?4, ?5) OR client_order_id IN (?3, ?4, ?5)
                    )",
                    params![
                        account.venue.as_str(),
                        &account.account_id,
                        &order_id,
                        venue_lookup,
                        client_lookup
                    ],
                )?
            } else {
                direct_events
            };
            Ok(OrderAuditTrail {
                account,
                venue_order_id,
                client_order_id,
                events,
            })
        })
        .await
    }

    async fn audit_fill(
        &self,
        account: &AccountScope,
        fill_id: &str,
    ) -> Result<FillAuditTrail, PersistenceError> {
        validate_audit_identity(account, fill_id, "fill")?;
        let account = account.clone();
        let fill_id = fill_id.to_owned();
        self.with_connection(move |connection| {
            let events = load_events(
                connection,
                "venue = ?1 AND account_id = ?2 AND fill_id = ?3",
                params![account.venue.as_str(), account.account_id, fill_id],
            )?;
            Ok(FillAuditTrail {
                account,
                fill_id,
                events,
            })
        })
        .await
    }

    async fn recover_account(
        &self,
        account: &AccountScope,
    ) -> Result<RestartRecovery, PersistenceError> {
        if account.account_id.trim().is_empty() {
            return Err(PersistenceError::InvalidRequest(
                "recovery account id must not be empty".into(),
            ));
        }
        let account = account.clone();
        self.with_connection(move |connection| recover(connection, account))
            .await
    }

    async fn hedging_orders(
        &self,
        hedging: &str,
        limit: u32,
    ) -> Result<Vec<OwnedOrderRecord>, PersistenceError> {
        if hedging.trim().is_empty() || !(1..=500).contains(&limit) {
            return Err(PersistenceError::InvalidRequest(
                "hedging order history requires a hedging id and limit 1..=500".into(),
            ));
        }
        let hedging = hedging.to_owned();
        self.with_connection(move |connection| hedging_order_records(connection, &hedging, limit))
            .await
    }
}
