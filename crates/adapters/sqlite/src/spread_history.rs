//! 独立 `spread-history.sqlite3` 的 owner 映射、1 分钟双方向桶、周期代表 BBO 和关键点实现。
//!
//! 输入来自 `SpreadHistoryPort` 的明确组合与 TTL 后样本，输出按请求周期重聚合的 OHLC 和
//! 价格点及有界关键点；画线用的轻量查询（`line_only`）不解码快照，整小时周期读小时汇总表，
//! 该表随每个 1 分钟桶一起写入、升级时一次性回填；升级前的 5 分钟表仅作为 >=5 分钟查询的 legacy 来源，不能成为
//! 1 分钟数据。行情订阅、阈值越线判断、HTTP 参数与主账本 schema 不属于本模块。

use arb_domain::{
    SPREAD_HISTORY_BASE_PERIOD_NS, SpreadBboSnapshot, SpreadDirection, SpreadHistory,
    SpreadHistoryBucket, SpreadHistoryKeyPoint, SpreadHistoryOwner, SpreadHistoryPricePoint,
    SpreadHistoryQuery, SpreadHistorySample, SpreadKeyPointReason,
};
use arb_ports::{SpreadHistoryError, SpreadHistoryPort};
use async_trait::async_trait;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
    time::Duration,
};

const MIGRATION: &str = include_str!("spread_history_migration.sql");
const MAX_THRESHOLD_KEY_POINTS: usize = 200;
const MAX_EXTREMA_PER_DIRECTION: usize = 100;
const LEGACY_BUCKET_PERIOD_NS: i64 = 5 * 60 * 1_000_000_000;

#[derive(Debug, Clone)]
pub struct SqliteSpreadHistoryAdapter {
    path: Arc<PathBuf>,
}

impl SqliteSpreadHistoryAdapter {
    /// 打开独立历史库并安装 schema。
    ///
    /// # Errors
    ///
    /// 路径为空、文件无法打开或 schema 迁移失败时返回存储错误。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SpreadHistoryError> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() {
            return Err(SpreadHistoryError::InvalidRequest(
                "SQLite path must not be empty".into(),
            ));
        }
        let adapter = Self {
            path: Arc::new(path.to_path_buf()),
        };
        let connection = adapter.open_connection()?;
        connection.execute_batch(MIGRATION).map_err(storage_error)?;
        ensure_close_snapshot_column(&connection, "spread_buckets")?;
        ensure_close_snapshot_column(&connection, "spread_buckets_1m")?;
        let mut connection = connection;
        backfill_hour_rollup(&mut connection)?;
        Ok(adapter)
    }

    fn open_connection(&self) -> Result<Connection, SpreadHistoryError> {
        let connection = Connection::open(self.path.as_ref()).map_err(storage_error)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(storage_error)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(storage_error)?;
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(storage_error)?;
        connection
            .pragma_update(None, "synchronous", "NORMAL")
            .map_err(storage_error)?;
        Ok(connection)
    }

    async fn with_connection<T, F>(&self, operation: F) -> Result<T, SpreadHistoryError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, SpreadHistoryError> + Send + 'static,
    {
        let adapter = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = adapter.open_connection()?;
            operation(&mut connection)
        })
        .await
        .map_err(|error| SpreadHistoryError::Storage(format!("SQLite worker failed: {error}")))?
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSnapshot {
    first: SpreadBboSnapshot,
    second: SpreadBboSnapshot,
}

/// One stored OHLC row without BBO snapshots: the unit merged into larger periods and into the
/// hourly line rollup. Merging is defined once in [`aggregate_stats`].
#[derive(Debug, Clone)]
struct BucketStats {
    direction: SpreadDirection,
    /// `true` only for rows from the pre-1m `spread_buckets` table.
    legacy: bool,
    bucket_start_ns: i64,
    open_at_ns: i64,
    close_at_ns: i64,
    open_bps: Decimal,
    high_bps: Decimal,
    low_bps: Decimal,
    close_bps: Decimal,
    sample_count: u64,
}

#[derive(Debug)]
struct BaseBucket {
    stats: BucketStats,
    high_at_ns: i64,
    high_snapshot: PersistedSnapshot,
    low_at_ns: i64,
    low_snapshot: PersistedSnapshot,
    close_snapshot: Option<PersistedSnapshot>,
}

const ROLLUP_PERIOD_NS: i64 = 60 * 60 * 1_000_000_000;
const ROLLUP_1H: &str = "spread_buckets_1h";

#[derive(Debug)]
struct AggregatePricePoint {
    close_at_ns: i64,
    point: SpreadHistoryPricePoint,
}

fn ensure_close_snapshot_column(
    connection: &Connection,
    table: &'static str,
) -> Result<(), SpreadHistoryError> {
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(storage_error)?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    drop(statement);
    if !columns.iter().any(|column| column == "close_snapshot") {
        connection
            .execute(
                &format!("ALTER TABLE {table} ADD COLUMN close_snapshot TEXT"),
                [],
            )
            .map_err(storage_error)?;
    }
    connection
        .execute(
            &format!(
                "UPDATE {table} SET close_snapshot = CASE
                   WHEN high_at_ns >= low_at_ns THEN high_snapshot ELSE low_snapshot END
                 WHERE close_snapshot IS NULL"
            ),
            [],
        )
        .map_err(storage_error)?;
    Ok(())
}

#[async_trait]
impl SpreadHistoryPort for SqliteSpreadHistoryAdapter {
    async fn register_owners(
        &self,
        owners: Vec<SpreadHistoryOwner>,
    ) -> Result<(), SpreadHistoryError> {
        if owners.iter().any(|owner| !owner.is_valid()) {
            return Err(SpreadHistoryError::InvalidRequest(
                "spread-history owner is invalid".into(),
            ));
        }
        self.with_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            for owner in owners {
                let combination_key = owner.combination_key();
                let first_json = encode(&owner.first)?;
                let second_json = encode(&owner.second)?;
                transaction
                    .execute(
                        "INSERT INTO spread_combinations
                         (combination_key, first_json, second_json, scale)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(combination_key) DO NOTHING",
                        params![
                            combination_key,
                            first_json,
                            second_json,
                            owner.scale.normalize().to_string(),
                        ],
                    )
                    .map_err(storage_error)?;
                transaction
                    .execute(
                        "INSERT INTO spread_owners
                         (source, owner_id, combination_key, key_threshold_bps)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(source, owner_id, combination_key) DO UPDATE SET
                           key_threshold_bps = excluded.key_threshold_bps",
                        params![
                            owner.source.as_str(),
                            owner.owner_id,
                            combination_key,
                            owner
                                .key_threshold_bps
                                .map(|value| value.normalize().to_string()),
                        ],
                    )
                    .map_err(storage_error)?;
            }
            transaction.commit().map_err(storage_error)
        })
        .await
    }

    async fn record_samples(
        &self,
        samples: Vec<SpreadHistorySample>,
    ) -> Result<(), SpreadHistoryError> {
        if samples.is_empty() || samples.iter().any(|sample| !sample.is_valid()) {
            return Err(SpreadHistoryError::InvalidRequest(
                "spread-history sample batch is empty or invalid".into(),
            ));
        }
        self.with_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            for sample in &samples {
                record_sample_in_transaction(&transaction, sample)?;
            }
            transaction.commit().map_err(storage_error)
        })
        .await
    }

    async fn query(&self, query: SpreadHistoryQuery) -> Result<SpreadHistory, SpreadHistoryError> {
        if !query.is_valid() {
            return Err(SpreadHistoryError::InvalidRequest(
                "spread-history query range or period is invalid".into(),
            ));
        }
        self.with_connection(move |connection| query_history(connection, &query))
            .await
    }

    async fn prune_before(&self, cutoff_ns: i64) -> Result<u64, SpreadHistoryError> {
        if cutoff_ns < 0 {
            return Err(SpreadHistoryError::InvalidRequest(
                "spread-history cutoff must not be negative".into(),
            ));
        }
        self.with_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            let legacy_buckets = transaction
                .execute(
                    "DELETE FROM spread_buckets WHERE bucket_start_ns < ?1",
                    params![cutoff_ns],
                )
                .map_err(storage_error)?;
            let buckets_1m = transaction
                .execute(
                    "DELETE FROM spread_buckets_1m WHERE bucket_start_ns < ?1",
                    params![cutoff_ns],
                )
                .map_err(storage_error)?;
            let points = transaction
                .execute(
                    "DELETE FROM spread_key_points WHERE observed_at_ns < ?1",
                    params![cutoff_ns],
                )
                .map_err(storage_error)?;
            // 小时汇总按整小时整体保留：只删整个落在截止时间之前的小时。
            // 条件写成 start <= cutoff - 1h（而非 start + 1h <= cutoff），才能走时间索引。
            transaction
                .execute(
                    "DELETE FROM spread_buckets_1h WHERE bucket_start_ns <= ?1",
                    params![cutoff_ns - ROLLUP_PERIOD_NS],
                )
                .map_err(storage_error)?;
            transaction.commit().map_err(storage_error)?;
            Ok(u64::try_from(
                legacy_buckets
                    .saturating_add(buckets_1m)
                    .saturating_add(points),
            )
            .unwrap_or(u64::MAX))
        })
        .await
    }

    async fn clear(&self) -> Result<u64, SpreadHistoryError> {
        self.with_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            let legacy_buckets = transaction
                .execute("DELETE FROM spread_buckets", [])
                .map_err(storage_error)?;
            let buckets_1m = transaction
                .execute("DELETE FROM spread_buckets_1m", [])
                .map_err(storage_error)?;
            let points = transaction
                .execute("DELETE FROM spread_key_points", [])
                .map_err(storage_error)?;
            transaction
                .execute("DELETE FROM spread_buckets_1h", [])
                .map_err(storage_error)?;
            transaction.commit().map_err(storage_error)?;
            connection
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")
                .map_err(storage_error)?;
            Ok(u64::try_from(
                legacy_buckets
                    .saturating_add(buckets_1m)
                    .saturating_add(points),
            )
            .unwrap_or(u64::MAX))
        })
        .await
    }
}

fn record_sample_in_transaction(
    transaction: &Transaction<'_>,
    sample: &SpreadHistorySample,
) -> Result<(), SpreadHistoryError> {
    let exists = transaction
        .query_row(
            "SELECT 1 FROM spread_combinations WHERE combination_key = ?1",
            params![sample.combination_key],
            |_| Ok(()),
        )
        .optional()
        .map_err(storage_error)?
        .is_some();
    if !exists {
        return Err(SpreadHistoryError::InvalidRequest(
            "sample combination is not registered".into(),
        ));
    }
    let snapshot = PersistedSnapshot {
        first: sample.first.clone(),
        second: sample.second.clone(),
    };
    for direction in SpreadDirection::ALL {
        upsert_bucket(transaction, sample, direction, &snapshot)?;
        upsert_hour_bucket(transaction, sample, direction)?;
    }
    for direction in &sample.key_directions {
        transaction
            .execute(
                "INSERT OR IGNORE INTO spread_key_points
                 (combination_key, direction, observed_at_ns, spread_bps, snapshot_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    sample.combination_key,
                    direction.as_str(),
                    sample.observed_at_ns,
                    sample.spread(*direction).normalize().to_string(),
                    encode(&snapshot)?,
                ],
            )
            .map_err(storage_error)?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn upsert_bucket(
    transaction: &Transaction<'_>,
    sample: &SpreadHistorySample,
    direction: SpreadDirection,
    snapshot: &PersistedSnapshot,
) -> Result<(), SpreadHistoryError> {
    let bucket_start_ns =
        sample.observed_at_ns / SPREAD_HISTORY_BASE_PERIOD_NS * SPREAD_HISTORY_BASE_PERIOD_NS;
    let spread = sample.spread(direction);
    let existing = transaction
        .query_row(
            "SELECT open_at_ns, close_at_ns, open_bps, high_bps, low_bps, close_bps,
                    sample_count, high_at_ns, high_snapshot, low_at_ns, low_snapshot,
                    close_snapshot
             FROM spread_buckets_1m
             WHERE combination_key = ?1 AND direction = ?2 AND bucket_start_ns = ?3",
            params![sample.combination_key, direction.as_str(), bucket_start_ns],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, i64>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, Option<String>>(11)?,
                ))
            },
        )
        .optional()
        .map_err(storage_error)?;
    let snapshot_json = encode(snapshot)?;
    let Some((
        mut open_at_ns,
        mut close_at_ns,
        open_text,
        high_text,
        low_text,
        close_text,
        sample_count,
        mut high_at_ns,
        high_snapshot,
        mut low_at_ns,
        low_snapshot,
        close_snapshot,
    )) = existing
    else {
        transaction
            .execute(
                "INSERT INTO spread_buckets_1m
                 (combination_key, direction, bucket_start_ns, open_at_ns, close_at_ns,
                  open_bps, high_bps, low_bps, close_bps, sample_count,
                  high_at_ns, high_snapshot, low_at_ns, low_snapshot, close_snapshot)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?5, ?5, ?5, 1, ?4, ?6, ?4, ?6, ?6)",
                params![
                    sample.combination_key,
                    direction.as_str(),
                    bucket_start_ns,
                    sample.observed_at_ns,
                    spread.normalize().to_string(),
                    &snapshot_json,
                ],
            )
            .map_err(storage_error)?;
        return Ok(());
    };
    let mut open = decimal(&open_text, "bucket open")?;
    let mut close = decimal(&close_text, "bucket close")?;
    let mut high = decimal(&high_text, "bucket high")?;
    let mut low = decimal(&low_text, "bucket low")?;
    let mut next_high_snapshot = high_snapshot;
    let mut next_low_snapshot = low_snapshot;
    let mut next_close_snapshot = close_snapshot;
    if sample.observed_at_ns < open_at_ns {
        open_at_ns = sample.observed_at_ns;
        open = spread;
    }
    if sample.observed_at_ns >= close_at_ns {
        close_at_ns = sample.observed_at_ns;
        close = spread;
        next_close_snapshot = Some(snapshot_json.clone());
    }
    if spread > high {
        high = spread;
        high_at_ns = sample.observed_at_ns;
        next_high_snapshot.clone_from(&snapshot_json);
    }
    if spread < low {
        low = spread;
        low_at_ns = sample.observed_at_ns;
        next_low_snapshot.clone_from(&snapshot_json);
    }
    transaction
        .execute(
            "UPDATE spread_buckets_1m SET
               open_at_ns = ?4, close_at_ns = ?5, open_bps = ?6, high_bps = ?7,
               low_bps = ?8, close_bps = ?9, sample_count = ?10,
               high_at_ns = ?11, high_snapshot = ?12, low_at_ns = ?13, low_snapshot = ?14,
               close_snapshot = ?15
             WHERE combination_key = ?1 AND direction = ?2 AND bucket_start_ns = ?3",
            params![
                sample.combination_key,
                direction.as_str(),
                bucket_start_ns,
                open_at_ns,
                close_at_ns,
                open.normalize().to_string(),
                high.normalize().to_string(),
                low.normalize().to_string(),
                close.normalize().to_string(),
                sample_count.saturating_add(1),
                high_at_ns,
                next_high_snapshot,
                low_at_ns,
                next_low_snapshot,
                next_close_snapshot,
            ],
        )
        .map_err(storage_error)?;
    Ok(())
}

fn query_history(
    connection: &Connection,
    query: &SpreadHistoryQuery,
) -> Result<SpreadHistory, SpreadHistoryError> {
    let mut owner_statement = connection
        .prepare(
            "SELECT combination_key FROM spread_owners
             WHERE source = ?1 AND owner_id = ?2 ORDER BY combination_key",
        )
        .map_err(storage_error)?;
    let combination_keys = owner_statement
        .query_map(params![query.source.as_str(), query.owner_id], |row| {
            row.get(0)
        })
        .map_err(storage_error)?
        .collect::<Result<Vec<String>, _>>()
        .map_err(storage_error)?;
    if combination_keys.is_empty() {
        return Ok(SpreadHistory {
            buckets: Vec::new(),
            price_points: Vec::new(),
            key_points: Vec::new(),
        });
    }

    if query.line_only {
        return query_line(connection, query, &combination_keys);
    }
    let (mut base, mut threshold_points) =
        load_owner_history(connection, query, &combination_keys)?;
    if query.period_ns >= LEGACY_BUCKET_PERIOD_NS {
        discard_legacy_overlaps(&mut base, query.period_ns, |item| &item.stats);
    }
    let buckets = aggregate_buckets(base.iter().map(|item| &item.stats), query.period_ns);
    let price_points = aggregate_price_points(&base, query.period_ns);
    let mut key_points = Vec::new();
    let mut extrema = Vec::new();
    for bucket in &base {
        extrema.push(SpreadHistoryKeyPoint {
            direction: bucket.stats.direction,
            reason: SpreadKeyPointReason::RangeHigh,
            observed_at_ns: bucket.high_at_ns,
            spread_bps: bucket.stats.high_bps,
            first: bucket.high_snapshot.first.clone(),
            second: bucket.high_snapshot.second.clone(),
        });
        if bucket.low_at_ns != bucket.high_at_ns {
            extrema.push(SpreadHistoryKeyPoint {
                direction: bucket.stats.direction,
                reason: SpreadKeyPointReason::RangeLow,
                observed_at_ns: bucket.low_at_ns,
                spread_bps: bucket.stats.low_bps,
                first: bucket.low_snapshot.first.clone(),
                second: bucket.low_snapshot.second.clone(),
            });
        }
    }
    append_extrema(&mut key_points, &extrema);
    threshold_points.sort_by_key(|point| std::cmp::Reverse(point.observed_at_ns));
    threshold_points.truncate(MAX_THRESHOLD_KEY_POINTS);
    key_points.extend(threshold_points);
    key_points.sort_by_key(|point| point.observed_at_ns);
    Ok(SpreadHistory {
        buckets,
        price_points,
        key_points,
    })
}

fn load_owner_history(
    connection: &Connection,
    query: &SpreadHistoryQuery,
    combination_keys: &[String],
) -> Result<(Vec<BaseBucket>, Vec<SpreadHistoryKeyPoint>), SpreadHistoryError> {
    let mut base = Vec::new();
    let mut threshold_points = Vec::new();
    for (combination_key, reversed) in owner_combinations(query, combination_keys) {
        let mut combination_base = Vec::new();
        let mut combination_thresholds = Vec::new();
        // New installs and post-migration samples are always read from the true
        // 1m table.  Legacy 5m rows are deliberately loaded only for coarser
        // queries, so a 1m response can never be synthesized from old data.
        load_buckets(
            connection,
            combination_key,
            query,
            false,
            &mut combination_base,
        )?;
        if query.period_ns >= LEGACY_BUCKET_PERIOD_NS {
            load_buckets(
                connection,
                combination_key,
                query,
                true,
                &mut combination_base,
            )?;
        }
        load_threshold_points(
            connection,
            combination_key,
            query,
            &mut combination_thresholds,
        )?;
        if reversed {
            combination_base.iter_mut().for_each(reverse_base_bucket);
            combination_thresholds
                .iter_mut()
                .for_each(reverse_key_point);
        }
        base.extend(combination_base);
        threshold_points.extend(combination_thresholds);
    }
    Ok((base, threshold_points))
}

/// The owner's stored combinations to read, each flagged when it is the reverse of the current
/// A/B orientation. Unrelated historical combinations for the same stable ID are skipped.
fn owner_combinations<'a>(
    query: &SpreadHistoryQuery,
    combination_keys: &'a [String],
) -> Vec<(&'a String, bool)> {
    let requested_key = query
        .orientation
        .as_ref()
        .map(arb_domain::SpreadHistoryOrientation::combination_key);
    let reversed_key = query
        .orientation
        .as_ref()
        .map(|orientation| orientation.reversed().combination_key());
    combination_keys
        .iter()
        .filter_map(|combination_key| match (&requested_key, &reversed_key) {
            (Some(requested), _) if combination_key == requested => Some((combination_key, false)),
            (_, Some(reversed)) if combination_key == reversed => Some((combination_key, true)),
            (Some(_), Some(_)) => None,
            _ => Some((combination_key, false)),
        })
        .collect()
}

/// Chart-only history: OHLC buckets read without BBO snapshots. Hour-multiple periods come from
/// the hourly rollup; shorter periods from the 1m table (plus legacy 5m rows for >= 5m).
fn query_line(
    connection: &Connection,
    query: &SpreadHistoryQuery,
    combination_keys: &[String],
) -> Result<SpreadHistory, SpreadHistoryError> {
    let hourly = query.period_ns % ROLLUP_PERIOD_NS == 0;
    let mut stats = Vec::new();
    for (combination_key, reversed) in owner_combinations(query, combination_keys) {
        let start = stats.len();
        if hourly {
            load_stats(
                connection,
                ROLLUP_1H,
                ROLLUP_PERIOD_NS,
                false,
                combination_key,
                query.from_ns,
                query.to_ns,
                &mut stats,
            )?;
        } else {
            load_stats(
                connection,
                "spread_buckets_1m",
                SPREAD_HISTORY_BASE_PERIOD_NS,
                false,
                combination_key,
                query.from_ns,
                query.to_ns,
                &mut stats,
            )?;
            if query.period_ns >= LEGACY_BUCKET_PERIOD_NS {
                load_stats(
                    connection,
                    "spread_buckets",
                    LEGACY_BUCKET_PERIOD_NS,
                    true,
                    combination_key,
                    query.from_ns,
                    query.to_ns,
                    &mut stats,
                )?;
            }
        }
        if reversed {
            stats[start..]
                .iter_mut()
                .for_each(|item| item.direction = reverse_direction(item.direction));
        }
    }
    if !hourly && query.period_ns >= LEGACY_BUCKET_PERIOD_NS {
        discard_legacy_overlaps(&mut stats, query.period_ns, |item| item);
    }
    Ok(SpreadHistory {
        buckets: aggregate_buckets(stats.iter(), query.period_ns),
        price_points: Vec::new(),
        key_points: Vec::new(),
    })
}

/// Loads OHLC rows overlapping `[from_ns, to_ns)` without decoding any snapshot column.
#[allow(clippy::too_many_arguments)]
fn load_stats(
    connection: &Connection,
    table: &str,
    bucket_period_ns: i64,
    legacy: bool,
    combination_key: &str,
    from_ns: i64,
    to_ns: i64,
    target: &mut Vec<BucketStats>,
) -> Result<(), SpreadHistoryError> {
    let sql = format!(
        "SELECT direction, bucket_start_ns, open_at_ns, close_at_ns,
                open_bps, high_bps, low_bps, close_bps, sample_count
         FROM {table}
         WHERE combination_key = ?1 AND bucket_start_ns < ?3 AND bucket_start_ns + ?4 > ?2
         ORDER BY bucket_start_ns, direction"
    );
    let mut statement = connection.prepare(&sql).map_err(storage_error)?;
    let rows = statement
        .query_map(
            params![combination_key, from_ns, to_ns, bucket_period_ns],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            },
        )
        .map_err(storage_error)?;
    for row in rows {
        let (direction, bucket_start_ns, open_at_ns, close_at_ns, open, high, low, close, count) =
            row.map_err(storage_error)?;
        target.push(BucketStats {
            direction: parse_direction(&direction)?,
            legacy,
            bucket_start_ns,
            open_at_ns,
            close_at_ns,
            open_bps: decimal(&open, "bucket open")?,
            high_bps: decimal(&high, "bucket high")?,
            low_bps: decimal(&low, "bucket low")?,
            close_bps: decimal(&close, "bucket close")?,
            sample_count: u64::try_from(count).map_err(|_| {
                SpreadHistoryError::CorruptData("bucket sample_count is invalid".into())
            })?,
        });
    }
    Ok(())
}

/// One-time hourly rollup backfill from the existing 1m and legacy 5m rows. Hours that have fresh
/// 1m rows ignore legacy rows, matching the coarse-query overlap rule.
fn backfill_hour_rollup(connection: &mut Connection) -> Result<(), SpreadHistoryError> {
    let done = connection
        .query_row(
            "SELECT 1 FROM spread_rollups WHERE name = ?1",
            params![ROLLUP_1H],
            |_| Ok(()),
        )
        .optional()
        .map_err(storage_error)?
        .is_some();
    if done {
        return Ok(());
    }
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    transaction
        .execute("DELETE FROM spread_buckets_1h", [])
        .map_err(storage_error)?;
    let keys = {
        let mut statement = transaction
            .prepare("SELECT combination_key FROM spread_combinations ORDER BY combination_key")
            .map_err(storage_error)?;
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_error)?
    };
    for key in keys {
        let mut stats = Vec::new();
        load_stats(
            &transaction,
            "spread_buckets_1m",
            SPREAD_HISTORY_BASE_PERIOD_NS,
            false,
            &key,
            0,
            i64::MAX,
            &mut stats,
        )?;
        load_stats(
            &transaction,
            "spread_buckets",
            LEGACY_BUCKET_PERIOD_NS,
            true,
            &key,
            0,
            i64::MAX,
            &mut stats,
        )?;
        discard_legacy_overlaps(&mut stats, ROLLUP_PERIOD_NS, |item| item);
        for hour in aggregate_stats(stats.iter(), ROLLUP_PERIOD_NS) {
            write_hour_stats(&transaction, &key, &hour, false)?;
        }
    }
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
        });
    transaction
        .execute(
            "INSERT INTO spread_rollups (name, completed_at_ns) VALUES (?1, ?2)",
            params![ROLLUP_1H, now_ns],
        )
        .map_err(storage_error)?;
    transaction.commit().map_err(storage_error)
}

/// Inserts or replaces one hourly rollup row.
fn write_hour_stats(
    connection: &Connection,
    combination_key: &str,
    hour: &BucketStats,
    replace: bool,
) -> Result<(), SpreadHistoryError> {
    let verb = if replace {
        "INSERT OR REPLACE"
    } else {
        "INSERT"
    };
    connection
        .execute(
            &format!(
                "{verb} INTO spread_buckets_1h
                 (combination_key, direction, bucket_start_ns, open_at_ns, close_at_ns,
                  open_bps, high_bps, low_bps, close_bps, sample_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
            ),
            params![
                combination_key,
                hour.direction.as_str(),
                hour.bucket_start_ns,
                hour.open_at_ns,
                hour.close_at_ns,
                hour.open_bps.normalize().to_string(),
                hour.high_bps.normalize().to_string(),
                hour.low_bps.normalize().to_string(),
                hour.close_bps.normalize().to_string(),
                i64::try_from(hour.sample_count).unwrap_or(i64::MAX),
            ],
        )
        .map_err(storage_error)?;
    Ok(())
}

/// Folds one live sample into its hourly rollup row with the shared merge rule.
fn upsert_hour_bucket(
    transaction: &Transaction<'_>,
    sample: &SpreadHistorySample,
    direction: SpreadDirection,
) -> Result<(), SpreadHistoryError> {
    let hour_start = sample.observed_at_ns / ROLLUP_PERIOD_NS * ROLLUP_PERIOD_NS;
    let spread = sample.spread(direction);
    let point = BucketStats {
        direction,
        legacy: false,
        bucket_start_ns: hour_start,
        open_at_ns: sample.observed_at_ns,
        close_at_ns: sample.observed_at_ns,
        open_bps: spread,
        high_bps: spread,
        low_bps: spread,
        close_bps: spread,
        sample_count: 1,
    };
    let mut current = Vec::new();
    load_stats(
        transaction,
        ROLLUP_1H,
        ROLLUP_PERIOD_NS,
        false,
        &sample.combination_key,
        hour_start,
        hour_start + 1,
        &mut current,
    )?;
    current.retain(|item| item.direction == direction && item.bucket_start_ns == hour_start);
    current.push(point);
    if let Some(hour) = aggregate_stats(current.iter(), ROLLUP_PERIOD_NS)
        .into_iter()
        .next()
    {
        write_hour_stats(transaction, &sample.combination_key, &hour, true)?;
    }
    Ok(())
}

fn append_extrema(key_points: &mut Vec<SpreadHistoryKeyPoint>, extrema: &[SpreadHistoryKeyPoint]) {
    for direction in SpreadDirection::ALL {
        let mut highs = extrema
            .iter()
            .filter(|point| {
                point.direction == direction && point.reason == SpreadKeyPointReason::RangeHigh
            })
            .cloned()
            .collect::<Vec<_>>();
        highs.sort_by_key(|point| std::cmp::Reverse(point.spread_bps));
        highs.truncate(MAX_EXTREMA_PER_DIRECTION);
        key_points.extend(highs);

        let mut lows = extrema
            .iter()
            .filter(|point| {
                point.direction == direction && point.reason == SpreadKeyPointReason::RangeLow
            })
            .cloned()
            .collect::<Vec<_>>();
        lows.sort_by_key(|left| left.spread_bps);
        lows.truncate(MAX_EXTREMA_PER_DIRECTION);
        key_points.extend(lows);
    }
}

fn reverse_base_bucket(bucket: &mut BaseBucket) {
    bucket.stats.direction = reverse_direction(bucket.stats.direction);
    reverse_snapshot(&mut bucket.high_snapshot);
    reverse_snapshot(&mut bucket.low_snapshot);
    if let Some(snapshot) = bucket.close_snapshot.as_mut() {
        reverse_snapshot(snapshot);
    }
}

fn reverse_key_point(point: &mut SpreadHistoryKeyPoint) {
    point.direction = reverse_direction(point.direction);
    std::mem::swap(&mut point.first, &mut point.second);
}

fn reverse_snapshot(snapshot: &mut PersistedSnapshot) {
    std::mem::swap(&mut snapshot.first, &mut snapshot.second);
}

const fn reverse_direction(direction: SpreadDirection) -> SpreadDirection {
    match direction {
        SpreadDirection::SellFirstBuySecond => SpreadDirection::BuyFirstSellSecond,
        SpreadDirection::BuyFirstSellSecond => SpreadDirection::SellFirstBuySecond,
    }
}

fn load_buckets(
    connection: &Connection,
    combination_key: &str,
    query: &SpreadHistoryQuery,
    legacy: bool,
    target: &mut Vec<BaseBucket>,
) -> Result<(), SpreadHistoryError> {
    let table = if legacy {
        "spread_buckets"
    } else {
        "spread_buckets_1m"
    };
    let bucket_period_ns = if legacy {
        LEGACY_BUCKET_PERIOD_NS
    } else {
        SPREAD_HISTORY_BASE_PERIOD_NS
    };
    let statement_sql = format!(
        "SELECT direction, bucket_start_ns, open_at_ns, close_at_ns,
                open_bps, high_bps, low_bps, close_bps, sample_count,
                high_at_ns, high_snapshot, low_at_ns, low_snapshot, close_snapshot
         FROM {table}
         WHERE combination_key = ?1 AND bucket_start_ns < ?3
           AND bucket_start_ns + ?4 > ?2
         ORDER BY bucket_start_ns, direction"
    );
    let mut statement = connection.prepare(&statement_sql).map_err(storage_error)?;
    let rows = statement
        .query_map(
            params![
                combination_key,
                query.from_ns,
                query.to_ns,
                bucket_period_ns,
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, i64>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, i64>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, Option<String>>(13)?,
                ))
            },
        )
        .map_err(storage_error)?;
    for row in rows {
        let (
            direction,
            bucket_start_ns,
            open_at_ns,
            close_at_ns,
            open,
            high,
            low,
            close,
            sample_count,
            high_at_ns,
            high_snapshot,
            low_at_ns,
            low_snapshot,
            close_snapshot,
        ) = row.map_err(storage_error)?;
        let sample_count = u64::try_from(sample_count).map_err(|_| {
            SpreadHistoryError::CorruptData("bucket sample_count is invalid".into())
        })?;
        target.push(BaseBucket {
            stats: BucketStats {
                direction: parse_direction(&direction)?,
                legacy,
                bucket_start_ns,
                open_at_ns,
                close_at_ns,
                open_bps: decimal(&open, "bucket open")?,
                high_bps: decimal(&high, "bucket high")?,
                low_bps: decimal(&low, "bucket low")?,
                close_bps: decimal(&close, "bucket close")?,
                sample_count,
            },
            high_at_ns,
            high_snapshot: decode(&high_snapshot, "bucket high snapshot")?,
            low_at_ns,
            low_snapshot: decode(&low_snapshot, "bucket low snapshot")?,
            close_snapshot: close_snapshot
                .map(|snapshot| decode(&snapshot, "bucket close snapshot"))
                .transpose()?,
        });
    }
    Ok(())
}

/// Avoid counting the legacy 5m row twice when new 1m rows already cover the
/// same requested aggregate bucket.  This can happen only around upgrade time;
/// older buckets remain available for coarser windows with no new data.
fn discard_legacy_overlaps<T>(
    base: &mut Vec<T>,
    period_ns: i64,
    stats: impl Fn(&T) -> &BucketStats,
) {
    let fresh_buckets = base
        .iter()
        .map(&stats)
        .filter(|item| !item.legacy)
        .map(|item| (item.bucket_start_ns / period_ns * period_ns, item.direction))
        .collect::<HashSet<_>>();
    base.retain(|item| {
        let item = stats(item);
        !item.legacy
            || !fresh_buckets
                .contains(&(item.bucket_start_ns / period_ns * period_ns, item.direction))
    });
}

fn load_threshold_points(
    connection: &Connection,
    combination_key: &str,
    query: &SpreadHistoryQuery,
    target: &mut Vec<SpreadHistoryKeyPoint>,
) -> Result<(), SpreadHistoryError> {
    let mut statement = connection
        .prepare(
            "SELECT direction, observed_at_ns, spread_bps, snapshot_json
             FROM spread_key_points
             WHERE combination_key = ?1 AND observed_at_ns >= ?2 AND observed_at_ns < ?3
             ORDER BY observed_at_ns",
        )
        .map_err(storage_error)?;
    let rows = statement
        .query_map(
            params![combination_key, query.from_ns, query.to_ns],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .map_err(storage_error)?;
    for row in rows {
        let (direction, observed_at_ns, spread, snapshot) = row.map_err(storage_error)?;
        let snapshot = decode::<PersistedSnapshot>(&snapshot, "threshold snapshot")?;
        target.push(SpreadHistoryKeyPoint {
            direction: parse_direction(&direction)?,
            reason: SpreadKeyPointReason::ThresholdCrossing,
            observed_at_ns,
            spread_bps: decimal(&spread, "threshold spread")?,
            first: snapshot.first,
            second: snapshot.second,
        });
    }
    Ok(())
}

/// The single merge rule for OHLC rows: earliest open, latest close, max high, min low, summed
/// sample count, per (period start, direction).
fn aggregate_stats<'a>(
    items: impl IntoIterator<Item = &'a BucketStats>,
    period_ns: i64,
) -> Vec<BucketStats> {
    let mut aggregated = BTreeMap::<(i64, &'static str), BucketStats>::new();
    for item in items {
        let bucket_start_ns = item.bucket_start_ns / period_ns * period_ns;
        let key = (bucket_start_ns, item.direction.as_str());
        match aggregated.get_mut(&key) {
            Some(current) => {
                if item.open_at_ns < current.open_at_ns {
                    current.open_at_ns = item.open_at_ns;
                    current.open_bps = item.open_bps;
                }
                if item.close_at_ns >= current.close_at_ns {
                    current.close_at_ns = item.close_at_ns;
                    current.close_bps = item.close_bps;
                }
                current.high_bps = current.high_bps.max(item.high_bps);
                current.low_bps = current.low_bps.min(item.low_bps);
                current.sample_count = current.sample_count.saturating_add(item.sample_count);
                current.legacy &= item.legacy;
            }
            None => {
                aggregated.insert(
                    key,
                    BucketStats {
                        bucket_start_ns,
                        ..item.clone()
                    },
                );
            }
        }
    }
    aggregated.into_values().collect()
}

fn aggregate_buckets<'a>(
    items: impl IntoIterator<Item = &'a BucketStats>,
    period_ns: i64,
) -> Vec<SpreadHistoryBucket> {
    aggregate_stats(items, period_ns)
        .into_iter()
        .map(|item| SpreadHistoryBucket {
            direction: item.direction,
            bucket_start_ns: item.bucket_start_ns,
            open_bps: item.open_bps,
            high_bps: item.high_bps,
            low_bps: item.low_bps,
            close_bps: item.close_bps,
            sample_count: item.sample_count,
        })
        .collect()
}

fn aggregate_price_points(base: &[BaseBucket], period_ns: i64) -> Vec<SpreadHistoryPricePoint> {
    let mut aggregated = BTreeMap::<i64, AggregatePricePoint>::new();
    for item in base {
        let Some(snapshot) = &item.close_snapshot else {
            continue;
        };
        let bucket_start_ns = item.stats.bucket_start_ns / period_ns * period_ns;
        let candidate = AggregatePricePoint {
            close_at_ns: item.stats.close_at_ns,
            point: SpreadHistoryPricePoint {
                bucket_start_ns,
                first: snapshot.first.clone(),
                second: snapshot.second.clone(),
            },
        };
        match aggregated.get_mut(&bucket_start_ns) {
            Some(current) if candidate.close_at_ns >= current.close_at_ns => *current = candidate,
            None => {
                aggregated.insert(bucket_start_ns, candidate);
            }
            Some(_) => {}
        }
    }
    aggregated.into_values().map(|item| item.point).collect()
}

fn parse_direction(value: &str) -> Result<SpreadDirection, SpreadHistoryError> {
    match value {
        "sell_first_buy_second" => Ok(SpreadDirection::SellFirstBuySecond),
        "buy_first_sell_second" => Ok(SpreadDirection::BuyFirstSellSecond),
        _ => Err(SpreadHistoryError::CorruptData(format!(
            "unknown spread direction {value}"
        ))),
    }
}

fn decimal(value: &str, field: &str) -> Result<Decimal, SpreadHistoryError> {
    Decimal::from_str(value).map_err(|error| {
        SpreadHistoryError::CorruptData(format!("{field} is not a decimal: {error}"))
    })
}

fn encode<T: Serialize>(value: &T) -> Result<String, SpreadHistoryError> {
    serde_json::to_string(value).map_err(|error| SpreadHistoryError::CorruptData(error.to_string()))
}

fn decode<T: for<'de> Deserialize<'de>>(value: &str, field: &str) -> Result<T, SpreadHistoryError> {
    serde_json::from_str(value).map_err(|error| {
        SpreadHistoryError::CorruptData(format!("{field} cannot be decoded: {error}"))
    })
}

#[allow(clippy::needless_pass_by_value)]
fn storage_error(error: rusqlite::Error) -> SpreadHistoryError {
    SpreadHistoryError::Storage(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{MarketType, SpreadHistoryLeg, SpreadHistorySource, Venue};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DATABASE: AtomicU64 = AtomicU64::new(1);

    struct TestDatabase(PathBuf);

    impl TestDatabase {
        fn new() -> Self {
            let id = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!(
                "arbitern-spread-history-{}-{id}.sqlite3",
                std::process::id()
            )))
        }

        fn adapter(&self) -> SqliteSpreadHistoryAdapter {
            SqliteSpreadHistoryAdapter::open(&self.0).unwrap()
        }
    }

    impl Drop for TestDatabase {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
            }
        }
    }

    fn owner() -> SpreadHistoryOwner {
        SpreadHistoryOwner {
            source: SpreadHistorySource::Opportunity,
            owner_id: "monitor-1".into(),
            first: SpreadHistoryLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
            },
            second: SpreadHistoryLeg {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
            },
            scale: Decimal::ONE,
            key_threshold_bps: Some(Decimal::from(20)),
        }
    }

    fn bbo(price: i64, time_ns: i64) -> SpreadBboSnapshot {
        SpreadBboSnapshot {
            bid_price: Decimal::from(price),
            bid_size: Decimal::ONE,
            ask_price: Decimal::from(price + 1),
            ask_size: Decimal::ONE,
            source_at_ns: time_ns - 1,
            received_at_ns: time_ns,
            source_sequence: Some(1),
        }
    }

    fn sample(owner: &SpreadHistoryOwner, time_ns: i64, spread: i64) -> SpreadHistorySample {
        SpreadHistorySample {
            combination_key: owner.combination_key(),
            observed_at_ns: time_ns,
            first: bbo(100, time_ns),
            second: bbo(99, time_ns),
            sell_first_buy_second_bps: Decimal::from(spread),
            buy_first_sell_second_bps: Decimal::from(-spread),
            key_directions: vec![SpreadDirection::SellFirstBuySecond],
        }
    }

    #[tokio::test]
    async fn shares_registered_owner_history_and_reaggregates_base_buckets() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let owner = owner();
        adapter.register_owners(vec![owner.clone()]).await.unwrap();
        let mut later = sample(&owner, 360_000_000_000, 30);
        later.first = bbo(105, later.observed_at_ns);
        later.second = bbo(104, later.observed_at_ns);
        adapter
            .record_samples(vec![sample(&owner, 60_000_000_000, 10), later])
            .await
            .unwrap();
        let history = adapter
            .query(SpreadHistoryQuery {
                source: SpreadHistorySource::Opportunity,
                owner_id: owner.owner_id.clone(),
                orientation: None,
                from_ns: 1,
                to_ns: 900_000_000_000,
                period_ns: 15 * 60 * 1_000_000_000,
                line_only: false,
            })
            .await
            .unwrap();
        assert_eq!(history.buckets.len(), 2);
        assert!(
            history
                .buckets
                .iter()
                .all(|bucket| bucket.sample_count == 2)
        );
        assert_eq!(history.price_points.len(), 1);
        assert_eq!(history.price_points[0].first.bid_price, Decimal::from(105));
        assert_eq!(history.price_points[0].second.bid_price, Decimal::from(104));
        assert!(
            history
                .key_points
                .iter()
                .any(|point| point.reason == SpreadKeyPointReason::ThresholdCrossing)
        );
    }

    fn line_query(
        owner: &SpreadHistoryOwner,
        period_ns: i64,
        line_only: bool,
    ) -> SpreadHistoryQuery {
        SpreadHistoryQuery {
            source: SpreadHistorySource::Opportunity,
            owner_id: owner.owner_id.clone(),
            orientation: None,
            from_ns: 1,
            to_ns: 30 * 24 * 3_600_000_000_000,
            period_ns,
            line_only,
        }
    }

    #[tokio::test]
    async fn line_query_matches_full_buckets_and_survives_hour_rollup_backfill() {
        const HOUR: i64 = 3_600_000_000_000;
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let owner = owner();
        adapter.register_owners(vec![owner.clone()]).await.unwrap();
        // 三个小时里各几笔，跨 4 小时周期边界，含同一分钟内的多笔与乱序写入。
        let samples = [
            (HOUR + 60_000_000_000, 10),
            (HOUR + 61_000_000_000, 40),
            (HOUR + 30 * 60_000_000_000, -5),
            (2 * HOUR + 120_000_000_000, 22),
            (2 * HOUR + 59 * 60_000_000_000, 7),
            (5 * HOUR + 1_000_000_000, 3),
            (HOUR + 10_000_000_000, 15),
        ];
        adapter
            .record_samples(
                samples
                    .iter()
                    .map(|&(t, spread)| sample(&owner, t, spread))
                    .collect(),
            )
            .await
            .unwrap();
        for period in [HOUR, 4 * HOUR, 24 * HOUR, 15 * 60_000_000_000] {
            let full = adapter
                .query(line_query(&owner, period, false))
                .await
                .unwrap();
            let line = adapter
                .query(line_query(&owner, period, true))
                .await
                .unwrap();
            assert_eq!(line.buckets, full.buckets, "period {period}");
            assert!(line.price_points.is_empty() && line.key_points.is_empty());
        }

        // 去掉小时汇总与完成标记后重新打开：一次性回填得到同样的结果。
        let connection = Connection::open(&database.0).unwrap();
        connection
            .execute_batch("DELETE FROM spread_buckets_1h; DELETE FROM spread_rollups;")
            .unwrap();
        drop(connection);
        let reopened = database.adapter();
        for period in [HOUR, 4 * HOUR] {
            let full = reopened
                .query(line_query(&owner, period, false))
                .await
                .unwrap();
            let line = reopened
                .query(line_query(&owner, period, true))
                .await
                .unwrap();
            assert_eq!(line.buckets, full.buckets, "backfilled period {period}");
        }
    }

    #[tokio::test]
    async fn records_samples_when_source_clock_is_ahead_of_receive_time() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let owner = owner();
        adapter.register_owners(vec![owner.clone()]).await.unwrap();

        let ordinary = sample(&owner, 60_000_000_000, 10);
        let mut source_clock_ahead = sample(&owner, 120_000_000_000, 20);
        source_clock_ahead.first.source_at_ns =
            source_clock_ahead.first.received_at_ns + 24_000_000;
        adapter
            .record_samples(vec![ordinary, source_clock_ahead.clone()])
            .await
            .unwrap();

        let history = adapter
            .query(SpreadHistoryQuery {
                source: SpreadHistorySource::Opportunity,
                owner_id: owner.owner_id,
                orientation: None,
                from_ns: 1,
                to_ns: 180_000_000_000,
                period_ns: SPREAD_HISTORY_BASE_PERIOD_NS,
                line_only: false,
            })
            .await
            .unwrap();
        assert_eq!(history.buckets.len(), 4);
        assert_eq!(history.price_points.len(), 2);

        let point = history
            .price_points
            .iter()
            .find(|point| point.bucket_start_ns == 120_000_000_000)
            .unwrap();
        assert_eq!(point.first, source_clock_ahead.first);
        assert_eq!(point.second, source_clock_ahead.second);

        let bucket = history
            .buckets
            .iter()
            .find(|bucket| {
                bucket.bucket_start_ns == 120_000_000_000
                    && bucket.direction == SpreadDirection::SellFirstBuySecond
            })
            .unwrap();
        assert_eq!(bucket.close_bps, Decimal::from(20));
        let key_point = history
            .key_points
            .iter()
            .find(|point| {
                point.observed_at_ns == 120_000_000_000
                    && point.reason == SpreadKeyPointReason::ThresholdCrossing
            })
            .unwrap();
        assert_eq!(key_point.spread_bps, Decimal::from(20));
        assert_eq!(key_point.first, source_clock_ahead.first);
    }

    #[tokio::test]
    async fn normalizes_reverse_order_history_to_the_current_owner_legs() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let original = owner();
        adapter
            .register_owners(vec![original.clone()])
            .await
            .unwrap();
        adapter
            .record_sample(sample(&original, 60_000_000_000, 10))
            .await
            .unwrap();

        let mut reversed = original.clone();
        std::mem::swap(&mut reversed.first, &mut reversed.second);
        adapter
            .register_owners(vec![reversed.clone()])
            .await
            .unwrap();
        adapter
            .record_sample(sample(&reversed, 120_000_000_000, 20))
            .await
            .unwrap();

        let mut unrelated = reversed.clone();
        unrelated.second.instrument = "ETH-USDT-SWAP".into();
        adapter
            .register_owners(vec![unrelated.clone()])
            .await
            .unwrap();
        adapter
            .record_sample(sample(&unrelated, 180_000_000_000, 999))
            .await
            .unwrap();

        let history = adapter
            .query(SpreadHistoryQuery {
                source: SpreadHistorySource::Opportunity,
                owner_id: original.owner_id,
                orientation: Some(reversed.orientation()),
                from_ns: 1,
                to_ns: 240_000_000_000,
                period_ns: SPREAD_HISTORY_BASE_PERIOD_NS,
                line_only: false,
            })
            .await
            .unwrap();

        assert_eq!(history.buckets.len(), 4);
        assert!(
            history
                .buckets
                .iter()
                .all(|bucket| bucket.close_bps.abs() < Decimal::from(999))
        );
        let old_buy_first = history
            .buckets
            .iter()
            .find(|bucket| {
                bucket.bucket_start_ns == 60_000_000_000
                    && bucket.direction == SpreadDirection::BuyFirstSellSecond
            })
            .unwrap();
        assert_eq!(old_buy_first.close_bps, Decimal::from(10));
        assert_eq!(history.price_points[0].first.bid_price, Decimal::from(99));
        assert_eq!(history.price_points[0].second.bid_price, Decimal::from(100));
        assert!(history.key_points.iter().any(|point| {
            point.observed_at_ns == 60_000_000_000
                && point.direction == SpreadDirection::BuyFirstSellSecond
                && point.first.bid_price == Decimal::from(99)
                && point.second.bid_price == Decimal::from(100)
        }));
    }

    #[tokio::test]
    async fn persists_real_one_minute_buckets_and_does_not_backfill_them_from_legacy() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let owner = owner();
        adapter.register_owners(vec![owner.clone()]).await.unwrap();
        adapter
            .record_samples(vec![
                sample(&owner, 60_000_000_000, 10),
                sample(&owner, 360_000_000_000, 30),
            ])
            .await
            .unwrap();

        let history = adapter
            .query(SpreadHistoryQuery {
                source: SpreadHistorySource::Opportunity,
                owner_id: owner.owner_id.clone(),
                orientation: None,
                from_ns: 1,
                to_ns: 900_000_000_000,
                period_ns: SPREAD_HISTORY_BASE_PERIOD_NS,
                line_only: false,
            })
            .await
            .unwrap();

        assert_eq!(history.buckets.len(), 4);
        assert_eq!(history.price_points.len(), 2);
        assert!(
            history
                .buckets
                .iter()
                .all(|bucket| bucket.sample_count == 1)
        );
    }

    #[tokio::test]
    async fn keeps_pre_migration_five_minute_rows_for_coarser_queries_only() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let owner = owner();
        adapter.register_owners(vec![owner.clone()]).await.unwrap();

        let snapshot = encode(&PersistedSnapshot {
            first: bbo(100, 60_000_000_000),
            second: bbo(99, 60_000_000_000),
        })
        .unwrap();
        let connection = Connection::open(&database.0).unwrap();
        for direction in SpreadDirection::ALL {
            connection
                .execute(
                    "INSERT INTO spread_buckets
                     (combination_key, direction, bucket_start_ns, open_at_ns, close_at_ns,
                      open_bps, high_bps, low_bps, close_bps, sample_count,
                      high_at_ns, high_snapshot, low_at_ns, low_snapshot)
                     VALUES (?1, ?2, 0, ?3, ?3, ?4, ?4, ?4, ?4, 1, ?3, ?5, ?3, ?5)",
                    params![
                        owner.combination_key(),
                        direction.as_str(),
                        60_000_000_000_i64,
                        Decimal::from(10_i64).normalize().to_string(),
                        snapshot.clone(),
                    ],
                )
                .unwrap();
        }
        drop(connection);

        let one_minute = adapter
            .query(SpreadHistoryQuery {
                source: SpreadHistorySource::Opportunity,
                owner_id: owner.owner_id.clone(),
                orientation: None,
                from_ns: 1,
                to_ns: 900_000_000_000,
                period_ns: SPREAD_HISTORY_BASE_PERIOD_NS,
                line_only: false,
            })
            .await
            .unwrap();
        assert!(one_minute.buckets.is_empty());
        assert!(one_minute.price_points.is_empty());

        let five_minute = adapter
            .query(SpreadHistoryQuery {
                source: SpreadHistorySource::Opportunity,
                owner_id: owner.owner_id,
                orientation: None,
                from_ns: 1,
                to_ns: 900_000_000_000,
                period_ns: LEGACY_BUCKET_PERIOD_NS,
                line_only: false,
            })
            .await
            .unwrap();
        assert_eq!(five_minute.buckets.len(), 2);
        assert!(five_minute.price_points.is_empty());
        assert!(
            five_minute
                .buckets
                .iter()
                .all(|bucket| bucket.sample_count == 1)
        );
    }

    #[tokio::test]
    async fn clear_removes_samples_but_keeps_owner_mapping() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let owner = owner();
        adapter.register_owners(vec![owner.clone()]).await.unwrap();
        adapter
            .record_sample(sample(&owner, 60_000_000_000, 10))
            .await
            .unwrap();
        assert!(adapter.clear().await.unwrap() >= 3);
        let history = adapter
            .query(SpreadHistoryQuery {
                source: SpreadHistorySource::Opportunity,
                owner_id: owner.owner_id.clone(),
                orientation: None,
                from_ns: 1,
                to_ns: 900_000_000_000,
                period_ns: SPREAD_HISTORY_BASE_PERIOD_NS,
                line_only: false,
            })
            .await
            .unwrap();
        assert!(history.buckets.is_empty());
        adapter
            .record_sample(sample(&owner, 60_000_000_000, 10))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn prune_removes_only_expired_rows_through_time_indexes() {
        const HOUR: i64 = 3_600_000_000_000;
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let owner = owner();
        adapter.register_owners(vec![owner.clone()]).await.unwrap();
        adapter
            .record_samples(vec![
                sample(&owner, HOUR + 60_000_000_000, 10),
                sample(&owner, 3 * HOUR + 60_000_000_000, 30),
            ])
            .await
            .unwrap();

        // 截止 2h：1h 起的小时桶恰好整小时结束于截止点，应删除；3h 起的全部保留。
        adapter.prune_before(2 * HOUR).await.unwrap();

        let connection = adapter.open_connection().unwrap();
        let count = |sql: &str| -> i64 { connection.query_row(sql, [], |row| row.get(0)).unwrap() };
        for table in ["spread_buckets_1m", "spread_buckets_1h"] {
            assert_eq!(
                count(&format!(
                    "SELECT COUNT(*) FROM {table} WHERE bucket_start_ns < {}",
                    2 * HOUR
                )),
                0
            );
            assert!(
                count(&format!(
                    "SELECT COUNT(*) FROM {table} WHERE bucket_start_ns >= {}",
                    3 * HOUR
                )) > 0
            );
        }
        assert_eq!(
            count(&format!(
                "SELECT COUNT(*) FROM spread_key_points WHERE observed_at_ns < {}",
                2 * HOUR
            )),
            0
        );

        for (table, column) in [
            ("spread_buckets", "bucket_start_ns"),
            ("spread_buckets_1m", "bucket_start_ns"),
            ("spread_key_points", "observed_at_ns"),
            ("spread_buckets_1h", "bucket_start_ns"),
        ] {
            let detail: String = connection
                .query_row(
                    &format!("EXPLAIN QUERY PLAN DELETE FROM {table} WHERE {column} < 1"),
                    [],
                    |row| row.get(3),
                )
                .unwrap();
            assert!(
                detail.contains(&format!("{table}_prune")),
                "{table}: {detail}"
            );
        }
    }

    #[test]
    fn adds_and_backfills_close_snapshot_on_an_existing_bucket_table() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE spread_buckets_1m (
                   high_at_ns INTEGER NOT NULL,
                   high_snapshot TEXT NOT NULL,
                   low_at_ns INTEGER NOT NULL,
                   low_snapshot TEXT NOT NULL
                 );
                 INSERT INTO spread_buckets_1m
                   (high_at_ns, high_snapshot, low_at_ns, low_snapshot)
                 VALUES (20, 'high', 10, 'low');",
            )
            .unwrap();

        ensure_close_snapshot_column(&connection, "spread_buckets_1m").unwrap();

        let snapshot: String = connection
            .query_row("SELECT close_snapshot FROM spread_buckets_1m", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(snapshot, "high");
    }
}
