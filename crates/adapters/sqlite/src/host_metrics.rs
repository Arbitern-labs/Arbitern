//! Persists host resource samples for the console status bar and prunes them past the retention window.

use super::{SqlitePersistenceAdapter, storage_error};
use arb_ports::host_metrics::{HostMetricsStatePort, HostSample, HostUsage};
use async_trait::async_trait;

fn usage(used: Option<i64>, total: Option<i64>) -> Option<HostUsage> {
    Some(HostUsage {
        used_bytes: u64::try_from(used?).ok()?,
        total_bytes: u64::try_from(total?).ok()?,
    })
}

fn split(value: Option<HostUsage>) -> (Option<i64>, Option<i64>) {
    value.map_or((None, None), |u| {
        (
            i64::try_from(u.used_bytes).ok(),
            i64::try_from(u.total_bytes).ok(),
        )
    })
}

#[async_trait]
impl HostMetricsStatePort for SqlitePersistenceAdapter {
    async fn save_host_sample(&self, sample: HostSample, keep_since_ms: i64) -> anyhow::Result<()> {
        let (mem_used, mem_total) = split(sample.memory);
        let (disk_used, disk_total) = split(sample.disk);
        Ok(self
            .with_connection(move |conn| {
                let tx = conn.transaction().map_err(storage_error)?;
                tx.execute(
                    "INSERT OR REPLACE INTO host_metrics
                        (at_ms, cpu_percent, mem_used, mem_total, disk_used, disk_total)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    rusqlite::params![
                        sample.at_ms,
                        sample.cpu_percent,
                        mem_used,
                        mem_total,
                        disk_used,
                        disk_total
                    ],
                )
                .map_err(storage_error)?;
                tx.execute("DELETE FROM host_metrics WHERE at_ms < ?1", [keep_since_ms])
                    .map_err(storage_error)?;
                tx.commit().map_err(storage_error)
            })
            .await?)
    }

    async fn host_samples(&self, since_ms: i64) -> anyhow::Result<Vec<HostSample>> {
        Ok(self
            .with_connection(move |conn| {
                let mut statement = conn
                    .prepare(
                        "SELECT at_ms, cpu_percent, mem_used, mem_total, disk_used, disk_total
                         FROM host_metrics WHERE at_ms >= ?1 ORDER BY at_ms",
                    )
                    .map_err(storage_error)?;
                statement
                    .query_map([since_ms], |row| {
                        Ok(HostSample {
                            at_ms: row.get(0)?,
                            cpu_percent: row.get(1)?,
                            memory: usage(row.get(2)?, row.get(3)?),
                            disk: usage(row.get(4)?, row.get(5)?),
                        })
                    })
                    .map_err(storage_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(storage_error)
            })
            .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_round_trips_and_rejects_partial_values() {
        let u = HostUsage {
            used_bytes: 5,
            total_bytes: 10,
        };
        let (used, total) = split(Some(u));
        assert_eq!(usage(used, total), Some(u));
        assert_eq!(usage(Some(5), None), None);
        assert_eq!(usage(Some(-1), Some(10)), None);
    }
}
