//! Persists self-check settings and the latest thirty sanitized reports in control tables.
//! Exchange probes and scheduling are handled by the runner.

use super::{SqlitePersistenceAdapter, storage_error};
use arb_domain::self_check::{Run, Settings};
use arb_ports::self_check::SelfCheckStatePort;
use async_trait::async_trait;
use rusqlite::OptionalExtension;

#[async_trait]
impl SelfCheckStatePort for SqlitePersistenceAdapter {
    async fn self_check_settings(&self) -> anyhow::Result<Settings> {
        Ok(self
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT payload_json FROM self_check_settings WHERE id = 1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?
                .map(|payload| serde_json::from_str(&payload).map_err(storage_error))
                .transpose()
                .map(Option::unwrap_or_default)
            })
            .await?)
    }

    async fn save_self_check_settings(&self, settings: Settings) -> anyhow::Result<()> {
        let payload = serde_json::to_string(&settings)?;
        Ok(self
            .with_connection(move |conn| {
                conn.execute(
                    "INSERT INTO self_check_settings (id, payload_json) VALUES (1, ?1)
                ON CONFLICT(id) DO UPDATE SET payload_json = excluded.payload_json",
                    [payload],
                )
                .map_err(storage_error)?;
                Ok(())
            })
            .await?)
    }

    async fn self_check_history(&self) -> anyhow::Result<Vec<Run>> {
        Ok(self
            .with_connection(|conn| {
                let mut statement = conn
                    .prepare(
                        "SELECT payload_json FROM self_check_runs ORDER BY sequence DESC LIMIT 30",
                    )
                    .map_err(storage_error)?;
                statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(storage_error)?
                    .map(|payload| {
                        serde_json::from_str(&payload.map_err(storage_error)?)
                            .map_err(storage_error)
                    })
                    .collect()
            })
            .await?)
    }

    async fn save_self_check_run(&self, run: Run) -> anyhow::Result<()> {
        let payload = serde_json::to_string(&run)?;
        Ok(self
            .with_connection(move |conn| {
                let tx = conn.transaction().map_err(storage_error)?;
                tx.execute(
                    "INSERT INTO self_check_runs (payload_json) VALUES (?1)",
                    [payload],
                )
                .map_err(storage_error)?;
                tx.execute(
                    "DELETE FROM self_check_runs WHERE sequence <= (
                SELECT sequence FROM self_check_runs ORDER BY sequence DESC LIMIT 1 OFFSET 30
            )",
                    [],
                )
                .map_err(storage_error)?;
                tx.commit().map_err(storage_error)
            })
            .await?)
    }
}
