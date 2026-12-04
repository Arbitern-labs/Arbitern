//! 全账户清理回执与重启通知契约。调用方读写清理进度，并在维护成功后通知进程退出。
//! 文件格式、写入串行化和退出后的清库由各自实现与应用负责。

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ResetStatus {
    pub phase: String,
    pub message: String,
    pub results: Vec<ResetProductResult>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ResetProductResult {
    pub account: String,
    pub market: String,
    pub message: String,
    pub succeeded: bool,
}

pub trait TradingResetStatePort: Send + Sync {
    /// # Errors
    /// Returns an error if the persisted receipt cannot be read.
    fn load(&self) -> Result<ResetStatus>;

    /// # Errors
    /// Returns an error if the receipt cannot be persisted.
    fn save(&self, status: &ResetStatus) -> Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetRestart {
    Trading,
    Factory,
}

pub trait ResetRestartPort: Send + Sync {
    fn request_restart(&self, restart: ResetRestart);
}

/// Application-owned reset lifecycle and mutation admission.
#[async_trait::async_trait]
pub trait TradingResetControl: Send + Sync {
    async fn status(&self) -> ResetStatus;
    async fn start(self: Arc<Self>) -> Result<ResetStatus>;
    async fn factory_reset(&self) -> Result<Option<ResetStatus>>;
    async fn lock_mutations(&self) -> tokio::sync::MutexGuard<'_, ()>;
    async fn active(&self) -> bool;
    async fn incomplete(&self) -> bool;

    async fn blocks_card_write(&self) -> bool {
        self.active().await || self.incomplete().await
    }
}
