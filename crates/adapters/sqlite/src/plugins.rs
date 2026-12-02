//! 將插件安裝狀態及首次預裝標記保存於控制資料庫。
//! 套件檔案、權限核准和進程控制由上層管理。

use super::{SqlitePersistenceAdapter, storage_error};
use anyhow::Result;
use arb_ports::plugins::{PluginRow, PluginStatePort};
use async_trait::async_trait;
use rusqlite::{OptionalExtension, params};

const INITIALIZED: &str = "bundled-plugins-initialized";

#[async_trait]
impl PluginStatePort for SqlitePersistenceAdapter {
    async fn load_plugins(&self) -> Result<Vec<PluginRow>> {
        Ok(self.with_connection(|db| {
            db.prepare("SELECT id,version,enabled,installed_at,settings_json,approval_json,token_id,source FROM plugins ORDER BY id")
                .and_then(|mut statement| {
                    statement.query_map([], |row| Ok(PluginRow {
                        id: row.get(0)?,
                        version: row.get(1)?,
                        enabled: row.get(2)?,
                        installed_at: row.get(3)?,
                        settings_json: row.get(4)?,
                        approval_json: row.get(5)?,
                        token_id: row.get(6)?,
                        bundled: row.get::<_, String>(7)? == "bundled",
                    }))?.collect()
                })
                .map_err(storage_error)
        }).await?)
    }

    async fn save_plugin(&self, row: PluginRow) -> Result<()> {
        self.with_connection(move |db| {
            db.execute(
                "INSERT INTO plugins (id, version, enabled, installed_at, settings_json, approval_json, token_id, source)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
                 ON CONFLICT(id) DO UPDATE SET version=excluded.version, enabled=excluded.enabled,
                 installed_at=excluded.installed_at, settings_json=excluded.settings_json,
                 approval_json=excluded.approval_json, token_id=excluded.token_id, source=excluded.source",
                params![row.id, row.version, row.enabled, row.installed_at, row.settings_json,
                    row.approval_json, row.token_id, if row.bundled { "bundled" } else { "uploaded" }],
            ).map_err(storage_error)?;
            Ok(())
        }).await?;
        Ok(())
    }

    async fn delete_plugin(&self, id: String) -> Result<()> {
        self.with_connection(move |db| {
            db.execute("DELETE FROM plugins WHERE id=?1", params![id])
                .map_err(storage_error)?;
            Ok(())
        })
        .await?;
        Ok(())
    }

    async fn bundled_initialized(&self) -> Result<bool> {
        Ok(self
            .with_connection(|db| {
                db.query_row(
                    "SELECT 1 FROM control_migrations WHERE id=?1",
                    [INITIALIZED],
                    |_| Ok(()),
                )
                .optional()
                .map(|row| row.is_some())
                .map_err(storage_error)
            })
            .await?)
    }

    async fn mark_bundled_initialized(&self) -> Result<()> {
        self.with_connection(|db| {
            db.execute(
                "INSERT OR IGNORE INTO control_migrations (id) VALUES (?1)",
                [INITIALIZED],
            )
            .map_err(storage_error)?;
            Ok(())
        })
        .await?;
        Ok(())
    }
}
