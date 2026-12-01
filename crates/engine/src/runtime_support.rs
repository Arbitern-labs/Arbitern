//! Worker 共用的 Unix 時鐘、可取消等待與失敗退避。
//!
//! 將系統時間、等待週期或取消訊號轉成 Worker 可用的結果，不持有任務、配置或業務狀態。

use anyhow::{Context, Result};
use std::time::{Duration, SystemTime};
use tokio_util::sync::CancellationToken;

const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

/// 读取系统时钟的 Unix 纳秒值。
///
/// # Errors
/// 系统时间早于 Unix epoch 或纳秒值超出 `i64` 时返回错误。
pub fn unix_timestamp_ns() -> Result<i64> {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_nanos();
    i64::try_from(nanos).context("system timestamp exceeds i64 nanoseconds")
}

/// 读取系统时钟的 Unix 毫秒值。
///
/// # Errors
/// 系统时间早于 Unix epoch 或毫秒值超出 `i64` 时返回错误。
pub fn unix_timestamp_ms() -> Result<i64> {
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_millis();
    i64::try_from(millis).context("system timestamp exceeds i64 milliseconds")
}

/// `arbitern` Worker 失败时按 1、2、4…30 秒退避；成功迭代后由调用方重置。
#[derive(Debug, Clone)]
pub struct WorkerBackoff {
    next: Duration,
}

impl Default for WorkerBackoff {
    fn default() -> Self {
        Self {
            next: INITIAL_RETRY_DELAY,
        }
    }
}

impl WorkerBackoff {
    pub fn failure_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = self.next.saturating_mul(2).min(MAX_RETRY_DELAY);
        delay
    }

    pub fn reset(&mut self) {
        self.next = INITIAL_RETRY_DELAY;
    }
}

/// 等待正常周期或失败退避；观察到取消时返回 `false`。
pub async fn wait_or_cancel(shutdown: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        () = shutdown.cancelled() => false,
        () = tokio::time::sleep(delay) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitern_backoff_doubles_caps_and_resets() {
        let mut backoff = WorkerBackoff::default();
        for expected in [1, 2, 4, 8, 16, 30, 30] {
            assert_eq!(backoff.failure_delay(), Duration::from_secs(expected));
        }
        backoff.reset();
        assert_eq!(backoff.failure_delay(), Duration::from_secs(1));
    }

    #[tokio::test]
    async fn cancellation_interrupts_wait() {
        let shutdown = CancellationToken::new();
        shutdown.cancel();
        assert!(!wait_or_cancel(&shutdown, Duration::from_secs(30)).await);
    }
}
