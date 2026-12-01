//! 全账户清理回执与重启通知契约。调用方读写清理进度，并在维护成功后通知进程退出。
//! 文件格式、写入串行化和退出后的清库由各自实现与应用负责。

use anyhow::Result;
use serde::{Deserialize, Serialize};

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
