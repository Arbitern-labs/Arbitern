//! 部署机器的资源占用（只读）：CPU、内存与数据目录所在磁盘，给控制台右下角状态栏显示。
//! CPU 来自 `/proc/stat` 两次采样之差（上次请求留下的样本在 60 秒内有效，否则当场间隔 250ms 采两次）；
//! 内存来自 `/proc/meminfo` 的 `MemTotal − MemAvailable`；磁盘用 `df -Pk` 读数据目录（`ARBITERN_CONTROL_DATA_DIR`，未设置时为 `/`）。
//! 读不到的项返回 null（例如非 Linux 开发机），不报错。

use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Usage {
    pub(crate) used_bytes: u64,
    pub(crate) total_bytes: u64,
}

#[derive(Debug, Serialize)]
pub(crate) struct HostMetricsView {
    /// 全部核心的平均占用，0–100。
    cpu_percent: Option<f64>,
    memory: Option<Usage>,
    disk: Option<Usage>,
}

/// `/proc/stat` 第一行（全部核心合计）的空闲与总 jiffies。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CpuSample {
    idle: u64,
    total: u64,
}

static LAST_CPU: Mutex<Option<(Instant, CpuSample)>> = Mutex::new(None);

pub(crate) fn parse_cpu(stat: &str) -> Option<CpuSample> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .map_while(|v| v.parse().ok())
        .collect();
    if fields.len() < 4 {
        return None;
    }
    // user nice system idle iowait irq softirq steal（guest 已计入 user，不重复加）
    let idle = fields[3] + fields.get(4).copied().unwrap_or(0);
    let total = fields.iter().take(8).sum();
    Some(CpuSample { idle, total })
}

pub(crate) fn cpu_percent(before: CpuSample, after: CpuSample) -> Option<f64> {
    let total = after.total.checked_sub(before.total)?;
    let idle = after.idle.checked_sub(before.idle)?;
    if total == 0 {
        return None;
    }
    // 千分比四舍五入后再换成百分比，保留一位小数；千分比不超过 1000，可以无损转成 f64。
    let busy = total - idle.min(total);
    let permille = u32::try_from((busy * 2000 / total).div_ceil(2)).ok()?;
    Some(f64::from(permille) / 10.0)
}

pub(crate) fn parse_meminfo(meminfo: &str) -> Option<Usage> {
    let kb = |key: &str| {
        meminfo
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|rest| {
                rest.trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
    };
    let total = kb("MemTotal:")?;
    let available = kb("MemAvailable:")?;
    Some(Usage {
        used_bytes: total.saturating_sub(available) * 1024,
        total_bytes: total * 1024,
    })
}

/// `df -Pk` 的第二行：文件系统、总 1K 块、已用、可用、使用率、挂载点。
/// 已用按「总量 − 可用」计，与 df 的使用率口径一致（含保留块）。
pub(crate) fn parse_df(output: &str) -> Option<Usage> {
    let line = output.lines().nth(1)?;
    let fields: Vec<&str> = line.split_whitespace().collect();
    let total: u64 = fields.get(1)?.parse().ok()?;
    let available: u64 = fields.get(3)?.parse().ok()?;
    if total == 0 {
        return None;
    }
    Some(Usage {
        used_bytes: total.saturating_sub(available) * 1024,
        total_bytes: total * 1024,
    })
}

async fn read_cpu() -> Option<CpuSample> {
    parse_cpu(&tokio::fs::read_to_string("/proc/stat").await.ok()?)
}

async fn cpu() -> Option<f64> {
    let now = read_cpu().await?;
    let previous = LAST_CPU
        .lock()
        .ok()
        .and_then(|guard| *guard)
        .filter(|(at, sample)| at.elapsed() < Duration::from_secs(60) && sample.total < now.total);
    let (before, after) = if let Some((_, before)) = previous {
        (before, now)
    } else {
        tokio::time::sleep(Duration::from_millis(250)).await;
        (now, read_cpu().await?)
    };
    if let Ok(mut guard) = LAST_CPU.lock() {
        *guard = Some((Instant::now(), after));
    }
    cpu_percent(before, after)
}

async fn memory() -> Option<Usage> {
    parse_meminfo(&tokio::fs::read_to_string("/proc/meminfo").await.ok()?)
}

async fn disk() -> Option<Usage> {
    let path = std::env::var("ARBITERN_CONTROL_DATA_DIR").unwrap_or_else(|_| "/".to_owned());
    let output = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new("df")
            .arg("-Pk")
            .arg(&path)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_df(&String::from_utf8_lossy(&output.stdout))
}

pub(super) async fn host_metrics() -> Json<HostMetricsView> {
    let (cpu_percent, memory, disk) = tokio::join!(cpu(), memory(), disk());
    Json(HostMetricsView {
        cpu_percent,
        memory,
        disk,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_uses_busy_share_of_the_interval() {
        let before = parse_cpu("cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 1 2 3 4\n").unwrap();
        let after = parse_cpu("cpu  150 0 150 900 0 0 0 0 0 0\n").unwrap();
        assert_eq!(
            before,
            CpuSample {
                idle: 800,
                total: 1000
            }
        );
        assert_eq!(cpu_percent(before, after), Some(50.0));
        assert_eq!(cpu_percent(after, after), None);
        assert_eq!(cpu_percent(after, before), None);
    }

    #[test]
    fn iowait_counts_as_idle() {
        let before = parse_cpu("cpu 0 0 0 0 0 0 0 0").unwrap();
        let after = parse_cpu("cpu 10 0 10 60 20 0 0 0").unwrap();
        assert_eq!(cpu_percent(before, after), Some(20.0));
    }

    #[test]
    fn memory_is_total_minus_available() {
        let info = "MemTotal:       16000000 kB\nMemFree:         1000000 kB\nMemAvailable:    4000000 kB\n";
        assert_eq!(
            parse_meminfo(info),
            Some(Usage {
                used_bytes: 12_000_000 * 1024,
                total_bytes: 16_000_000 * 1024
            })
        );
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn disk_reads_posix_df_output() {
        let out = "Filesystem     1024-blocks     Used Available Capacity Mounted on\n/dev/nvme0n1p1   100000000 60000000  35000000      64% /\n";
        assert_eq!(
            parse_df(out),
            Some(Usage {
                used_bytes: 65_000_000 * 1024,
                total_bytes: 100_000_000 * 1024
            })
        );
        assert_eq!(parse_df("header only\n"), None);
    }
}
