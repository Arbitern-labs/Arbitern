//! 運行時共用的時間、資源 ID、可取消等待與失敗退避。
//!
//! 提供 Unix/RFC3339 時間、隨機資源 ID 和 Worker 退避，不持有任務、配置或業務狀態。

use anyhow::{Context, Result};
use std::time::{Duration, SystemTime};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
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

/// 使用系统安全随机源生成 RFC 4122 UUID v4 形状的本地资源 ID。
///
/// # Errors
/// Returns an error when system randomness is unavailable.
pub fn random_resource_id() -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).context("failed to generate control resource id")?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let encoded = hex::encode(bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &encoded[0..8],
        &encoded[8..12],
        &encoded[12..16],
        &encoded[16..20],
        &encoded[20..32]
    ))
}

/// Formats a Unix nanosecond timestamp for control-plane records.
///
/// # Errors
/// Returns an error for timestamps outside the supported format range.
pub fn timestamp_ns_rfc3339(timestamp_ns: i64) -> Result<String> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(timestamp_ns))
        .context("timestamp is out of range")?
        .format(&Rfc3339)
        .context("failed to format timestamp")
}

/// Reads and formats the current Unix time.
///
/// # Errors
/// Returns an error if the clock or timestamp is outside the supported range.
pub fn now_rfc3339() -> Result<String> {
    timestamp_ns_rfc3339(unix_timestamp_ns()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generates_uuid_v4_shaped_ids() {
        let first = random_resource_id().unwrap();
        let second = random_resource_id().unwrap();
        assert_ne!(first, second);
        assert_eq!(first.len(), 36);
        assert_eq!(&first[14..15], "4");
        assert!(matches!(&first[19..20], "8" | "9" | "a" | "b"));
    }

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
