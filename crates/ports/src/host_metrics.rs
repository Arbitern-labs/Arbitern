//! Boundary for retaining host resource samples (CPU, memory, data disk) shown in the console.
//! Sampling lives in the control API; storage and pruning live in the persistence adapter.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostUsage {
    pub used_bytes: u64,
    pub total_bytes: u64,
}

/// One sample of the host running the engine. Items that could not be read are `None`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HostSample {
    pub at_ms: i64,
    /// Average over all cores, 0–100.
    pub cpu_percent: Option<f64>,
    pub memory: Option<HostUsage>,
    pub disk: Option<HostUsage>,
}

#[async_trait]
pub trait HostMetricsStatePort: Send + Sync {
    /// Stores a sample and deletes every sample older than `keep_since_ms`.
    async fn save_host_sample(&self, sample: HostSample, keep_since_ms: i64) -> anyhow::Result<()>;
    /// Samples at or after `since_ms`, oldest first.
    async fn host_samples(&self, since_ms: i64) -> anyhow::Result<Vec<HostSample>>;
}
