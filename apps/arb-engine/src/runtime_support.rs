//! 应用运行时共享的无业务状态基础工具。
//!
//! 本模块统一提供 Unix/RFC3339 时间转换、随机资源 ID、可取消等待和 1–30 秒 Worker 退避，
//! 避免各运行时复制溢出检查与重试规则。它不得持有任务或 Store，不得读取配置，也不得加入
//! 任何策略、账户或交易所协议分支。

use anyhow::{Context, Result};
use arb_domain::ClientOrderId;
use std::time::{Duration, SystemTime};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio_util::sync::CancellationToken;

const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

/// 使用系统安全随机源生成 RFC 4122 UUID v4 形状的本地资源 ID。
pub(crate) fn random_resource_id() -> Result<String> {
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

/// Generates an 18-character alphanumeric ID for normal, repair and cleanup execution.
/// OKX requires alphanumerics; Kraken Spot free-text IDs allow at most 18 characters.
pub(crate) fn execution_client_order_id() -> Result<ClientOrderId> {
    let mut bytes = [0_u8; 11];
    getrandom::fill(&mut bytes).context("failed to generate client order id")?;
    Ok(ClientOrderId::new(base32::encode(
        base32::Alphabet::Rfc4648 { padding: false },
        &bytes,
    ))?)
}

pub(crate) fn unix_timestamp_ns() -> Result<i64> {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_nanos();
    i64::try_from(nanos).context("system timestamp exceeds i64 nanoseconds")
}

pub(crate) fn unix_timestamp_ms() -> Result<i64> {
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_millis();
    i64::try_from(millis).context("system timestamp exceeds i64 milliseconds")
}

pub(crate) fn timestamp_ns_rfc3339(timestamp_ns: i64) -> Result<String> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(timestamp_ns))
        .context("timestamp is out of range")?
        .format(&Rfc3339)
        .context("failed to format timestamp")
}

pub(crate) fn now_rfc3339() -> Result<String> {
    timestamp_ns_rfc3339(unix_timestamp_ns()?)
}

/// `arbitern` Worker 失败时按 1、2、4…30 秒退避；成功迭代后由调用方重置。
#[derive(Debug, Clone)]
pub(crate) struct WorkerBackoff {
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
    pub(crate) fn failure_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = self.next.saturating_mul(2).min(MAX_RETRY_DELAY);
        delay
    }

    pub(crate) fn reset(&mut self) {
        self.next = INITIAL_RETRY_DELAY;
    }
}

/// 等待正常周期或失败退避；取消优先并返回 `false`。
pub(crate) async fn wait_or_cancel(shutdown: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        () = shutdown.cancelled() => false,
        () = tokio::time::sleep(delay) => true,
    }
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
