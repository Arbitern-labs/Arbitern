//! 显式全账户清理的进程生命周期回执。
//!
//! HTTP 操作写入进度并请求全局停机；Application 等所有写入者退出后清库并重新执行程序。
//! 回执跨重启保留，未完成的操作在启动时保持策略停用；本模块不调用交易所或自行平仓。
//! 「初始化」先把回执持久写成 `factory` 阶段，再复用同一停机与重启链路；下一次进程启动时、
//! 打开任何本地状态之前删除控制数据目录中除密钥文件外的全部内容。无论是 exec 重启、
//! 停机出错退出后由容器拉起，还是被强制杀掉，清空都会在下次启动时完成。

use crate::account_store::write_private_file;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(crate) struct ResetStatus {
    pub(crate) phase: String,
    pub(crate) message: String,
    pub(crate) results: Vec<ResetProductResult>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct ResetProductResult {
    pub(crate) account: String,
    pub(crate) market: String,
    pub(crate) message: String,
    pub(crate) succeeded: bool,
}

pub(crate) struct TradingReset {
    path: PathBuf,
    status: RwLock<ResetStatus>,
    /// Serializes reset with concurrent control-plane writes; reads remain available for progress.
    pub(crate) writes: Mutex<()>,
    pub(crate) restart: AtomicBool,
    /// 初始化：重启前删除整个控制数据目录（保留密钥文件），而不只是交易状态。
    pub(crate) factory: AtomicBool,
    pub(crate) shutdown: CancellationToken,
}

impl TradingReset {
    pub(crate) fn load(directory: &Path, shutdown: CancellationToken) -> Result<Self> {
        let path = directory.join("trading-reset.json");
        let mut status: ResetStatus = if path.exists() {
            serde_json::from_slice(&std::fs::read(&path)?)?
        } else {
            ResetStatus {
                phase: "idle".into(),
                ..ResetStatus::default()
            }
        };
        if matches!(status.phase.as_str(), "running" | "restarting") {
            status.phase = "failed".into();
            status.message = "上次清理中断，策略保持停用；请重试确认交易所原单与仓位。".into();
        }
        Ok(Self {
            path,
            status: RwLock::new(status),
            writes: Mutex::new(()),
            restart: AtomicBool::new(false),
            factory: AtomicBool::new(false),
            shutdown,
        })
    }

    pub(crate) async fn status(&self) -> ResetStatus {
        self.status.read().await.clone()
    }

    pub(crate) async fn active(&self) -> bool {
        matches!(
            self.status.read().await.phase.as_str(),
            "running" | "restarting" | FACTORY_PHASE
        )
    }

    pub(crate) async fn incomplete(&self) -> bool {
        matches!(
            self.status.read().await.phase.as_str(),
            "running" | "restarting" | "failed"
        )
    }

    pub(crate) async fn save(&self, status: ResetStatus) -> Result<()> {
        let temporary = self.path.with_extension("tmp");
        write_private_file(&temporary, &serde_json::to_vec_pretty(&status)?)?;
        std::fs::rename(temporary, &self.path).context("保存清理回执失败")?;
        *self.status.write().await = status;
        Ok(())
    }

    pub(crate) async fn progress(&self, phase: &str, message: impl Into<String>) -> Result<()> {
        let mut status = self.status().await;
        status.phase = phase.into();
        status.message = message.into();
        self.save(status).await
    }

    pub(crate) fn request_restart(&self) {
        self.restart.store(true, Ordering::Release);
        self.shutdown.cancel();
    }

    pub(crate) fn request_factory_reset(&self) {
        self.factory.store(true, Ordering::Release);
        self.request_restart();
    }
}

/// 已确认、等待下次启动清空的初始化阶段。
pub(crate) const FACTORY_PHASE: &str = "factory";

/// 启动最早阶段调用：回执处于 `factory` 时清空控制数据目录（保留密钥）。
/// 返回 `None` 表示没有待执行的初始化，否则返回无法删除而被跳过的条目。
pub(crate) fn apply_pending_factory_reset(directory: &Path) -> Result<Option<Vec<String>>> {
    let marker = directory.join("trading-reset.json");
    let Ok(bytes) = std::fs::read(&marker) else {
        return Ok(None);
    };
    if !serde_json::from_slice::<ResetStatus>(&bytes)
        .is_ok_and(|status| status.phase == FACTORY_PHASE)
    {
        return Ok(None);
    }
    let skipped = wipe_control_directory(directory)?;
    // 回执最后删除：其余条目清理完后才撤销标记，删除失败时下次启动会重新清空。
    std::fs::remove_file(&marker).context("删除初始化回执失败")?;
    Ok(Some(skipped))
}

/// 密钥只由部署或首次启动生成，不属于设置与内容；保留后已注入的环境密钥与本地密钥行为一致。
const FACTORY_RESET_KEPT: [&str; 3] = ["master.key", "auth.key", "trading-reset.json"];

/// 删除控制数据目录内除密钥和回执外的全部条目：账户凭据、认证、界面偏好、交易账本和价差历史。
/// 尽力删除：没有权限的条目（例如运维用 root 留下的备份目录）记入返回值并跳过，不阻止其余清理。
/// 调用方必须保证没有写入者打开这些文件。
pub(crate) fn wipe_control_directory(directory: &Path) -> Result<Vec<String>> {
    let mut skipped = Vec::new();
    for entry in std::fs::read_dir(directory).context("读取控制数据目录失败")? {
        let entry = entry?;
        if FACTORY_RESET_KEPT
            .iter()
            .any(|kept| entry.file_name() == *kept)
        {
            continue;
        }
        let path = entry.path();
        let removed = if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(error) = removed {
            skipped.push(format!("{}（{error}）", path.display()));
        }
    }
    Ok(skipped)
}

pub(crate) async fn disable_strategies(state: &dyn arb_ports::ControlStatePort) -> Result<()> {
    for record in state.list_hedgings().await? {
        let stored = record.state;
        let hedging = stored.hedging;
        state
            .update_hedging(
                arb_domain::HedgingUpdate {
                    id: hedging.id,
                    display_name: stored.display_name,
                    long: hedging.long,
                    short: hedging.short,
                    scale: hedging.scale,
                    quantity: hedging.quantity,
                    status: arb_domain::HedgingStatus::Disabled,
                    strategy: hedging.strategy,
                    params: hedging.params,
                    position_ladder: hedging.position_ladder,
                    execution: record.execution,
                },
                stored.keyword,
            )
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn factory_wipe_keeps_only_key_files() {
        let directory =
            std::env::temp_dir().join(format!("arbitern-factory-wipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("nested")).unwrap();
        for name in [
            "master.key",
            "auth.key",
            "accounts.json",
            "auth.json",
            "ledger.sqlite3",
            "ledger.sqlite3-wal",
            "nested/x",
        ] {
            std::fs::write(directory.join(name), b"x").unwrap();
        }
        // 模拟运维以 root 留下的备份目录：当前用户不能删除其中的文件，必须跳过而不阻止其余清理。
        #[cfg(unix)]
        let locked = {
            use std::os::unix::fs::PermissionsExt;
            let locked = directory.join("backups");
            std::fs::create_dir_all(&locked).unwrap();
            std::fs::write(locked.join("old.tar"), b"x").unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
            locked
        };
        assert!(
            super::apply_pending_factory_reset(&directory)
                .unwrap()
                .is_none()
        );
        std::fs::write(
            directory.join("trading-reset.json"),
            br#"{"phase":"factory","message":"","results":[]}"#,
        )
        .unwrap();
        let skipped = super::apply_pending_factory_reset(&directory)
            .unwrap()
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(skipped.len(), 1);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::remove_dir_all(&locked).unwrap();
        }
        let mut left: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["auth.key", "master.key"]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    use super::*;

    #[tokio::test]
    async fn interrupted_reset_is_failed_without_automatic_trading_or_restart() {
        let directory = std::env::temp_dir().join(format!("reset-receipt-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let shutdown = CancellationToken::new();
        let reset = TradingReset::load(&directory, shutdown.clone()).unwrap();
        reset
            .save(ResetStatus {
                phase: "running".into(),
                message: "test".into(),
                results: vec![],
            })
            .await
            .unwrap();
        let restored = TradingReset::load(&directory, shutdown.clone()).unwrap();
        assert!(restored.incomplete().await);
        assert_eq!(restored.status().await.phase, "failed");
        assert!(!restored.restart.load(Ordering::Acquire));
        assert!(!shutdown.is_cancelled());
        restored.progress("completed", "done").await.unwrap();
        assert!(
            !TradingReset::load(&directory, shutdown)
                .unwrap()
                .incomplete()
                .await
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
