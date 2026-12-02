//! 插件卷內的事件消費狀態。以交易持久化篩選游標及去重窗口，與通知渠道及 Core 賬本分開。

use std::{path::Path, sync::Mutex};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

pub(crate) struct Progress(Mutex<Connection>);

impl Progress {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS filters (key TEXT PRIMARY KEY, cursor TEXT, gaps INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS seen (id TEXT NOT NULL UNIQUE);",
        )?;
        Ok(Self(Mutex::new(db)))
    }

    pub(crate) fn load(&self, key: &str) -> Result<(Option<String>, i64)> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                "SELECT cursor, gaps FROM filters WHERE key = ?1",
                [key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or_default())
    }

    pub(crate) fn seen(&self, id: &str) -> Result<bool> {
        Ok(self.0.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM seen WHERE id = ?1)",
            [id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn commit(&self, key: &str, cursor: &str, ids: &[String]) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO filters (key, cursor) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET cursor = excluded.cursor",
            params![key, cursor],
        )?;
        for id in ids {
            tx.execute("INSERT OR IGNORE INTO seen (id) VALUES (?1)", [id])?;
        }
        // Core can replay 4096 events. Keep two such windows, including after reconnect.
        if !ids.is_empty() {
            tx.execute(
                "DELETE FROM seen WHERE rowid <= (SELECT max(rowid) - 8192 FROM seen)",
                [],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn gap(&self, key: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO filters (key, gaps) VALUES (?1, 1)
             ON CONFLICT(key) DO UPDATE SET cursor = NULL, gaps = gaps + 1",
            [key],
        )?;
        Ok(())
    }
}
