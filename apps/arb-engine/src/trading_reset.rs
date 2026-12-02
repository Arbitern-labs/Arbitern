//! 显式全账户清理的进程生命周期回执。
//!
//! 加载并持久化维护进度，串行化控制面写入，并通过独立通知契约请求进程退出。
//! 中断的回执在下次启动时标记失败；初始化标记在打开本地状态之前消费。
//! 交易所清理与全部写入者退出后的交易状态清除由调用方负责。

use crate::account_store::write_private_file;
use anyhow::{Context, Result};
use arb_ports::trading_reset::{
    ResetRestart, ResetRestartPort, ResetStatus, TradingResetStatePort,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

pub(crate) struct FileTradingResetState(PathBuf);

impl FileTradingResetState {
    pub(crate) fn new(directory: &Path) -> Self {
        Self(directory.join("trading-reset.json"))
    }
}

impl TradingResetStatePort for FileTradingResetState {
    fn load(&self) -> Result<ResetStatus> {
        if self.0.exists() {
            Ok(serde_json::from_slice(&std::fs::read(&self.0)?)?)
        } else {
            Ok(ResetStatus {
                phase: "idle".into(),
                ..ResetStatus::default()
            })
        }
    }

    fn save(&self, status: &ResetStatus) -> Result<()> {
        let temporary = self.0.with_extension("tmp");
        write_private_file(&temporary, &serde_json::to_vec_pretty(status)?)?;
        std::fs::rename(temporary, &self.0).context("保存清理回执失败")
    }
}

pub(crate) struct ProcessRestart {
    requested: OnceLock<ResetRestart>,
    shutdown: CancellationToken,
}

impl ProcessRestart {
    pub(crate) fn new(shutdown: CancellationToken) -> Self {
        Self {
            requested: OnceLock::new(),
            shutdown,
        }
    }

    pub(crate) fn requested(&self) -> Option<ResetRestart> {
        self.requested.get().copied()
    }
}

impl ResetRestartPort for ProcessRestart {
    fn request_restart(&self, restart: ResetRestart) {
        let _ = self.requested.set(restart);
        self.shutdown.cancel();
    }
}

pub(crate) struct TradingReset {
    persistence: Arc<dyn TradingResetStatePort>,
    restart: Arc<dyn ResetRestartPort>,
    status: RwLock<ResetStatus>,
    /// Serializes reset with concurrent control-plane writes; reads remain available for progress.
    pub(crate) writes: Mutex<()>,
}

impl TradingReset {
    pub(crate) fn load(
        persistence: Arc<dyn TradingResetStatePort>,
        restart: Arc<dyn ResetRestartPort>,
    ) -> Result<Self> {
        let mut status = persistence.load()?;
        if matches!(status.phase.as_str(), "running" | "restarting") {
            status.phase = "failed".into();
            status.message = "上次清理中断，策略保持停用；请重试确认交易所原单与仓位。".into();
        }
        Ok(Self {
            persistence,
            restart,
            status: RwLock::new(status),
            writes: Mutex::new(()),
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
        self.persistence.save(&status)?;
        *self.status.write().await = status;
        Ok(())
    }

    pub(crate) async fn progress(&self, phase: &str, message: impl Into<String>) -> Result<()> {
        let mut status = self.status().await;
        status.phase = phase.into();
        status.message = message.into();
        self.save(status).await
    }

    pub(crate) fn request_restart(&self, restart: ResetRestart) {
        self.restart.request_restart(restart);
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

    #[test]
    fn factory_reset_preserves_separate_plugin_volume() {
        let root =
            std::env::temp_dir().join(format!("arbitern-factory-plugin-{}", std::process::id()));
        let control = root.join("data");
        let plugin = root.join("var/lib/arbitern-plugins/opportunities");
        std::fs::create_dir_all(&control).unwrap();
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("marker"), b"plugin").unwrap();
        std::fs::write(control.join("ledger.sqlite3"), b"control").unwrap();
        std::fs::write(
            control.join("trading-reset.json"),
            br#"{"phase":"factory","message":"","results":[]}"#,
        )
        .unwrap();

        assert_eq!(
            super::apply_pending_factory_reset(&control).unwrap(),
            Some(vec![])
        );
        assert_eq!(std::fs::read_dir(&control).unwrap().count(), 0);
        assert_eq!(std::fs::read(plugin.join("marker")).unwrap(), b"plugin");
        std::fs::remove_dir_all(root).unwrap();
    }

    use super::*;

    #[tokio::test]
    async fn interrupted_reset_is_failed_without_automatic_trading_or_restart() {
        let directory = std::env::temp_dir().join(format!("reset-receipt-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let shutdown = CancellationToken::new();
        let persistence = Arc::new(FileTradingResetState::new(&directory));
        let restart = Arc::new(ProcessRestart::new(shutdown.clone()));
        let reset = TradingReset::load(persistence.clone(), restart.clone()).unwrap();
        reset
            .save(ResetStatus {
                phase: "running".into(),
                message: "test".into(),
                results: vec![],
            })
            .await
            .unwrap();
        let restored = TradingReset::load(persistence.clone(), restart.clone()).unwrap();
        assert!(restored.incomplete().await);
        assert_eq!(restored.status().await.phase, "failed");
        assert!(restart.requested().is_none());
        assert!(!shutdown.is_cancelled());
        restored.progress("completed", "done").await.unwrap();
        let completed = TradingReset::load(persistence, restart.clone()).unwrap();
        assert!(!completed.incomplete().await);
        assert!(!shutdown.is_cancelled());
        completed.request_restart(ResetRestart::Trading);
        assert_eq!(restart.requested(), Some(ResetRestart::Trading));
        assert!(shutdown.is_cancelled());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
