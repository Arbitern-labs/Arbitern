//! 负责持久化和读取已发现的交易对目录条目；输入是目录刷新结果，输出是校验后的目录状态；不负责市场发现、交易所协议或运行时订阅。

use super::{
    PairCatalogEntry, PairCatalogStateError, PairCatalogStatePort, PersistenceError,
    SqlitePersistenceAdapter, persistence_to_pair_catalog_error, storage_error,
};
use async_trait::async_trait;
use rusqlite::{TransactionBehavior, params};

#[async_trait]
impl PairCatalogStatePort for SqlitePersistenceAdapter {
    async fn load_pair_catalog(&self) -> Result<Vec<PairCatalogEntry>, PairCatalogStateError> {
        self.with_connection(move |connection| {
            let mut statement = connection
                .prepare(
                    "SELECT identity, venue, market_type, instrument, name, payload_json
                     FROM pair_catalog_entries ORDER BY identity ASC",
                )
                .map_err(storage_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })
                .map_err(storage_error)?;
            let mut entries = Vec::new();
            for row in rows {
                let (identity, venue, market_type, instrument, name, payload_json) =
                    row.map_err(storage_error)?;
                let entry =
                    serde_json::from_str::<PairCatalogEntry>(&payload_json).map_err(|error| {
                        PersistenceError::CorruptData(format!(
                            "pair catalog {identity} cannot be decoded: {error}"
                        ))
                    })?;
                if entry.identity() != identity
                    || entry.venue.as_str() != venue
                    || entry.market_type.as_str() != market_type
                    || entry.instrument != instrument
                    || entry.name != name
                {
                    return Err(PersistenceError::CorruptData(format!(
                        "pair catalog {identity} columns do not match payload"
                    )));
                }
                entries.push(entry);
            }
            Ok(entries)
        })
        .await
        .map_err(persistence_to_pair_catalog_error)
    }

    async fn upsert_pair_catalog(
        &self,
        entries: Vec<PairCatalogEntry>,
        refreshed_at_ms: i64,
    ) -> Result<(), PairCatalogStateError> {
        if refreshed_at_ms < 0 {
            return Err(PairCatalogStateError::InvalidRequest(
                "refreshed_at_ms must not be negative".into(),
            ));
        }
        self.with_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            for entry in entries {
                if entry.instrument.trim().is_empty() || entry.name.trim().is_empty() {
                    return Err(PersistenceError::InvalidRequest(
                        "pair catalog entry requires instrument and name".into(),
                    ));
                }
                let identity = entry.identity();
                let payload_json = serde_json::to_string(&entry)
                    .map_err(|error| PersistenceError::CorruptData(error.to_string()))?;
                transaction
                    .execute(
                        "INSERT INTO pair_catalog_entries
                         (identity, venue, market_type, instrument, name, refreshed_at_ms, payload_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                         ON CONFLICT(identity) DO UPDATE SET
                           venue = excluded.venue,
                           market_type = excluded.market_type,
                           instrument = excluded.instrument,
                           name = excluded.name,
                           refreshed_at_ms = excluded.refreshed_at_ms,
                           payload_json = excluded.payload_json",
                        params![
                            identity,
                            entry.venue.as_str(),
                            entry.market_type.as_str(),
                            entry.instrument,
                            entry.name,
                            refreshed_at_ms,
                            payload_json,
                        ],
                    )
                    .map_err(storage_error)?;
            }
            transaction.commit().map_err(storage_error)?;
            Ok(())
        })
        .await
        .map_err(persistence_to_pair_catalog_error)
    }
}
