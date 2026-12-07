//! 部署机器的资源占用（只读）：CPU、内存与数据目录所在磁盘，给控制台右下角状态栏显示。
//! 读数来自 `sysinfo`（Linux 上读 `/proc/stat`、`/proc/meminfo` 与 `statvfs`）；容器里看到的是宿主机的 CPU 与内存，
//! 磁盘取挂载点包含控制目录的那块盘（Docker 部署时即挂载进来的 `/data`）。
//! 后台每分钟采一条存入持久层，只保留最近 7 天；历史接口按时间范围降采样后返回。读不到的项为 null，不报错。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arb_ports::host_metrics::{HostMetricsStatePort, HostSample, HostUsage};
use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use sysinfo::{Disks, System};
use tokio_util::sync::CancellationToken;

use super::{ApiError, ControlApiState};

/// 历史最多保留 7 天。
pub(crate) const RETENTION_MS: i64 = 7 * 24 * 3_600_000;
const SAMPLE_EVERY_MS: i64 = 60_000;
/// 状态栏每 5 秒读一次；4 秒内的读数直接复用，避免 CPU 采样间隔太短失真。
const LIVE_MAX_AGE: Duration = Duration::from_secs(4);

struct Probe {
    /// 读不到系统信息（`sysinfo` 初始化失败）时为空，对应项返回 null。
    system: Option<System>,
    disks: Option<Disks>,
    last: Option<(Instant, HostSample)>,
}

/// 采样器与历史存储；采样在阻塞线程里做，持有同一个 `System` 以便 CPU 按两次刷新之差计算。
pub(crate) struct HostMetrics {
    store: Arc<dyn HostMetricsStatePort>,
    data_dir: PathBuf,
    probe: Arc<Mutex<Probe>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or_default()
}

/// 挂载点是 `path` 前缀里最长的那块盘：容器里 `/data` 是单独挂载的宿主机磁盘，优先于根分区。
fn disk_for(disks: &Disks, path: &Path) -> Option<HostUsage> {
    disks
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .and_then(|d| usage(d.total_space(), d.available_space()))
}

/// 已用按「总量 − 可用」计，与 `df` 的使用率口径一致（含保留块）；总量为 0 视为读不到。
fn usage(total: u64, available: u64) -> Option<HostUsage> {
    (total > 0).then(|| HostUsage {
        used_bytes: total.saturating_sub(available),
        total_bytes: total,
    })
}

impl Probe {
    fn read(&mut self, data_dir: &Path) -> HostSample {
        if let Some((at, sample)) = self.last
            && at.elapsed() < LIVE_MAX_AGE
        {
            return sample;
        }
        let (cpu_percent, memory) = self.system.as_mut().map_or((None, None), |system| {
            system.refresh_cpu_usage();
            system.refresh_memory();
            let cpu = f64::from(system.global_cpu_usage());
            (
                (!system.cpus().is_empty() && cpu.is_finite())
                    .then(|| (cpu.clamp(0.0, 100.0) * 10.0).round() / 10.0),
                usage(system.total_memory(), system.available_memory()),
            )
        });
        let disk = self.disks.as_mut().and_then(|disks| {
            disks.refresh(true);
            disk_for(disks, data_dir)
        });
        let sample = HostSample {
            at_ms: now_ms(),
            cpu_percent,
            memory,
            disk,
        };
        self.last = Some((Instant::now(), sample));
        sample
    }
}

impl HostMetrics {
    pub(crate) fn new(store: Arc<dyn HostMetricsStatePort>, data_dir: PathBuf) -> Self {
        let system = System::new()
            .inspect_err(|error| tracing::warn!(%error, "host CPU and memory are unavailable"))
            .ok()
            .map(|mut system| {
                // 第一次刷新只建立 CPU 基线，之后的读数才有意义。
                system.refresh_cpu_usage();
                system
            });
        let disks = Disks::new_with_refreshed_list()
            .inspect_err(|error| tracing::warn!(%error, "host disks are unavailable"))
            .ok();
        Self {
            store,
            data_dir,
            probe: Arc::new(Mutex::new(Probe {
                system,
                disks,
                last: None,
            })),
        }
    }

    async fn read(&self) -> Option<HostSample> {
        let probe = Arc::clone(&self.probe);
        let dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || probe.lock().ok().map(|mut p| p.read(&dir)))
            .await
            .ok()
            .flatten()
    }

    /// 每分钟采一条并删掉 7 天前的样本；写入失败只记日志，下一分钟再试。
    pub(crate) fn spawn_sampler(self: Arc<Self>, shutdown: CancellationToken) {
        tokio::spawn(async move {
            // 与构造时的 CPU 基线隔开一点，第一条就有有效的 CPU 读数。
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    _ = tick.tick() => {}
                }
                let Some(sample) = self.read().await else {
                    continue;
                };
                if let Err(error) = self
                    .store
                    .save_host_sample(sample, sample.at_ms - RETENTION_MS)
                    .await
                {
                    tracing::warn!(%error, "could not store a host metrics sample");
                }
            }
        });
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct HostMetricsView {
    /// 全部核心的平均占用，0–100。
    cpu_percent: Option<f64>,
    memory: Option<HostUsage>,
    disk: Option<HostUsage>,
}

pub(super) async fn host_metrics(State(state): State<ControlApiState>) -> Json<HostMetricsView> {
    let sample = state.host_metrics.read().await;
    Json(HostMetricsView {
        cpu_percent: sample.and_then(|s| s.cpu_percent),
        memory: sample.and_then(|s| s.memory),
        disk: sample.and_then(|s| s.disk),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum Range {
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "24h")]
    Day,
    #[serde(rename = "7d")]
    Week,
}

impl Range {
    /// 时间跨度与降采样步长：1 小时、24 小时用原始的每分钟一点，7 天每 10 分钟一点（约 1000 点）。
    const fn span_and_step_ms(self) -> (i64, i64) {
        match self {
            Self::Hour => (3_600_000, SAMPLE_EVERY_MS),
            Self::Day => (86_400_000, SAMPLE_EVERY_MS),
            Self::Week => (RETENTION_MS, 600_000),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct HistoryQuery {
    range: Range,
}

#[derive(Debug, Serialize)]
pub(crate) struct HistoryView {
    range: Range,
    step_ms: i64,
    points: Vec<HostSample>,
}

/// 把样本按 `step_ms` 分桶：CPU 与内存已用取桶内平均（只算读到的值）；总量与磁盘取桶内最后一条。
pub(crate) fn downsample(samples: &[HostSample], step_ms: i64) -> Vec<HostSample> {
    let mut out = Vec::new();
    for group in samples.chunk_by(|a, b| a.at_ms.div_euclid(step_ms) == b.at_ms.div_euclid(step_ms))
    {
        let last = group[group.len() - 1];
        let cpu: Vec<f64> = group.iter().filter_map(|s| s.cpu_percent).collect();
        let mem: Vec<u64> = group
            .iter()
            .filter_map(|s| s.memory.map(|m| m.used_bytes))
            .collect();
        out.push(HostSample {
            at_ms: group[0].at_ms.div_euclid(step_ms) * step_ms,
            cpu_percent: mean_f64(&cpu).map(|v| (v * 10.0).round() / 10.0),
            memory: last.memory.map(|m| HostUsage {
                used_bytes: mean_u64(&mem).unwrap_or(m.used_bytes),
                total_bytes: m.total_bytes,
            }),
            disk: last.disk,
        });
    }
    out
}

fn mean_f64(values: &[f64]) -> Option<f64> {
    let n = u32::try_from(values.len()).ok().filter(|n| *n > 0)?;
    Some(values.iter().sum::<f64>() / f64::from(n))
}

fn mean_u64(values: &[u64]) -> Option<u64> {
    let n = u128::try_from(values.len()).ok().filter(|n| *n > 0)?;
    u64::try_from(values.iter().map(|v| u128::from(*v)).sum::<u128>() / n).ok()
}

pub(super) async fn host_metrics_history(
    State(state): State<ControlApiState>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<HistoryView>, ApiError> {
    let (span, step) = query.range.span_and_step_ms();
    let samples = state
        .host_metrics
        .store
        .host_samples(now_ms() - span)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(HistoryView {
        range: query.range,
        step_ms: step,
        points: if step > SAMPLE_EVERY_MS {
            downsample(&samples, step)
        } else {
            samples
        },
    }))
}

/// 测试用的内存存储，与 SQLite 实现同样按保留窗口删旧样本。
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub(crate) struct MemoryHostMetrics(Mutex<Vec<HostSample>>);

#[cfg(any(test, feature = "test-support"))]
#[async_trait::async_trait]
impl HostMetricsStatePort for MemoryHostMetrics {
    async fn save_host_sample(&self, sample: HostSample, keep_since_ms: i64) -> anyhow::Result<()> {
        let mut rows = self.0.lock().expect("host metrics lock");
        rows.retain(|s| s.at_ms >= keep_since_ms && s.at_ms != sample.at_ms);
        rows.push(sample);
        rows.sort_by_key(|s| s.at_ms);
        Ok(())
    }

    async fn host_samples(&self, since_ms: i64) -> anyhow::Result<Vec<HostSample>> {
        Ok(self
            .0
            .lock()
            .expect("host metrics lock")
            .iter()
            .filter(|s| s.at_ms >= since_ms)
            .copied()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at_ms: i64, cpu: Option<f64>, mem_used: u64) -> HostSample {
        HostSample {
            at_ms,
            cpu_percent: cpu,
            memory: Some(HostUsage {
                used_bytes: mem_used,
                total_bytes: 100,
            }),
            disk: Some(HostUsage {
                used_bytes: 7,
                total_bytes: 10,
            }),
        }
    }

    #[test]
    fn downsample_averages_cpu_and_memory_per_bucket() {
        let rows = [
            sample(0, Some(10.0), 20),
            sample(60_000, None, 40),
            sample(120_000, Some(30.0), 60),
            sample(600_000, Some(50.0), 80),
        ];
        let out = downsample(&rows, 600_000);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].at_ms, 0);
        assert_eq!(out[0].cpu_percent, Some(20.0));
        assert_eq!(
            out[0].memory,
            Some(HostUsage {
                used_bytes: 40,
                total_bytes: 100
            })
        );
        assert_eq!(out[1].at_ms, 600_000);
        assert_eq!(out[1].cpu_percent, Some(50.0));
        assert!(downsample(&[], 600_000).is_empty());
    }

    #[test]
    fn usage_treats_zero_total_as_unreadable() {
        assert_eq!(usage(0, 0), None);
        assert_eq!(
            usage(100, 35),
            Some(HostUsage {
                used_bytes: 65,
                total_bytes: 100
            })
        );
        assert_eq!(
            usage(100, 150),
            Some(HostUsage {
                used_bytes: 0,
                total_bytes: 100
            })
        );
    }

    #[tokio::test]
    async fn live_read_returns_host_memory_on_linux() {
        let metrics =
            HostMetrics::new(Arc::new(MemoryHostMetrics::default()), std::env::temp_dir());
        tokio::time::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL).await;
        let sample = metrics.read().await.expect("sample");
        if cfg!(target_os = "linux") {
            let memory = sample.memory.expect("memory");
            assert!(memory.total_bytes > 0 && memory.used_bytes <= memory.total_bytes);
            assert!(
                sample
                    .cpu_percent
                    .is_some_and(|c| (0.0..=100.0).contains(&c))
            );
        }
    }
}
