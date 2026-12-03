//! Control-plane boundaries for self-check requests, report retention.
//! Network probes, authorization and database implementation are left to their respective layers.

use arb_domain::self_check::{Run, Settings, View};
use async_trait::async_trait;

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum SelfCheckError {
    #[error("self-check is already running")]
    Busy,
    #[error("self-check is unavailable")]
    Unavailable,
    #[error("schedule time must be HH:MM UTC")]
    InvalidSettings,
}

#[async_trait]
pub trait SelfCheckPort: Send + Sync {
    async fn view(&self) -> Result<View, SelfCheckError>;
    async fn set_settings(&self, settings: Settings) -> Result<Settings, SelfCheckError>;
    /// Admits a manual read-only run to the background worker.
    ///
    /// # Errors
    /// Returns busy if another run is admitted, or unavailable after shutdown.
    fn run_now(&self) -> Result<(), SelfCheckError>;
}

#[async_trait]
pub trait SelfCheckStatePort: Send + Sync {
    async fn self_check_settings(&self) -> anyhow::Result<Settings>;
    async fn save_self_check_settings(&self, settings: Settings) -> anyhow::Result<()>;
    async fn self_check_history(&self) -> anyhow::Result<Vec<Run>>;
    async fn save_self_check_run(&self, run: Run) -> anyhow::Result<()>;
}
