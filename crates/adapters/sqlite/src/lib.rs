//! 使用 `SQLite` 实现不可变事实账本及控制、Episode、币对目录、通知、日志和访问令牌等持久化端口。
//! 输入是数据库无关的领域读写请求，输出持久记录与查询投影；业务策略、交易所协议和运行时调度不在本模块。

mod access_token;
mod control;
mod episode;
mod ledger;
mod notification;
mod operator_log;
mod pair_catalog;
mod reset;
mod spread_history;

pub use spread_history::SqliteSpreadHistoryAdapter;

use arb_domain::{
    AccessTokenRecord, AccountPosition, AccountScope, Adjustment, AdjustmentCursor, AdjustmentPage,
    AdjustmentQuery, AdjustmentScope, CoinNameMapping, Episode, EpisodeCursor, EpisodeEventCursor,
    EpisodeEventQuery, EpisodeFill, EpisodeFillPage, EpisodeFunding, EpisodeFundingPage,
    EpisodeLeg, EpisodePage, EpisodeQuery, EpisodeStatus, ForcedHedgingReduction, Hedging,
    HedgingCursor, HedgingExecutionSettings, HedgingLeg, HedgingPage, HedgingQuery, HedgingRecord,
    HedgingStatus, HedgingTargetUpdate, HedgingUpdate, LedgerEvent, LedgerFact, LedgerFactKind,
    MANUAL_STRATEGY_ID, MetricDefinition, NewOperatorLogRecord, Notification, NotificationConfig,
    NotificationUpdate, OperatorLogCursor, OperatorLogLevel, OperatorLogPage, OperatorLogQuery,
    OperatorLogRecord, PairCatalogEntry, PairDefinition, PairMarketKind, PersistedPairTarget,
    SPREAD_THRESHOLD_POSITION_STRATEGY_ID, StoredHedging, StrategyDefinition, StrategyListItem,
    StrategyPage, StrategyQuery, StrategySource, ThresholdDefinition, TradeFill, builtin_metrics,
    builtin_strategies, builtin_thresholds, is_builtin_metric, is_builtin_threshold,
    preserves_builtin_strategy_structure,
};
use arb_ports::{
    AccessTokenStatePort, AppendOutcome, ControlStateError, ControlStatePort, DuplicateReason,
    EpisodeStateError, EpisodeStatePort, FillAuditTrail, LedgerReplayQuery, NotificationStatePort,
    OperatorLogStatePort, OperatorStateError, OrderAuditTrail, OwnedOrderRecord,
    PairCatalogStateError, PairCatalogStatePort, PersistedLedgerEvent, PersistenceError,
    PersistencePort, RecoveredOrder, RestartRecovery,
};
#[cfg(test)]
use async_trait::async_trait;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, params, params_from_iter, types::Value,
};

type OperatorLogRow = (
    i64,
    i64,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
);
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
    time::Duration,
};

const MIGRATION: &str = include_str!("migration.sql");
const SPREAD_THRESHOLD_BPS_MIGRATION: &str = "spread-threshold-params-to-bps-v1";

/// Older Hedging rows used the operator-entered name as their immutable id. Add the mutable
/// display-name column in place and preserve the visible value by copying that id.
fn migrate_hedging_display_names(connection: &Connection) -> Result<(), PersistenceError> {
    let columns = connection
        .prepare("PRAGMA table_info(hedgings)")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(storage_error)?;
    if !columns.iter().any(|column| column == "display_name") {
        connection
            .execute(
                "ALTER TABLE hedgings ADD COLUMN display_name TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(storage_error)?;
    }
    connection
        .execute(
            "UPDATE hedgings SET display_name = id WHERE display_name = ''",
            [],
        )
        .map_err(storage_error)?;
    Ok(())
}

/// Converts persisted spread-threshold parameters from decimal ratios to basis points once.
///
/// The marker and all rewritten Hedgings commit in one transaction, so a failed startup cannot
/// leave a partly converted strategy set or cause a later startup to multiply values twice.
fn migrate_spread_threshold_params_to_bps(
    connection: &mut Connection,
) -> Result<(), PersistenceError> {
    let already_applied = connection
        .query_row(
            "SELECT 1 FROM control_migrations WHERE id = ?1",
            params![SPREAD_THRESHOLD_BPS_MIGRATION],
            |_| Ok(()),
        )
        .optional()
        .map_err(storage_error)?
        .is_some();
    if already_applied {
        return Ok(());
    }

    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let rows = transaction
        .prepare("SELECT id, payload_json FROM hedgings WHERE strategy = ?1")
        .and_then(|mut statement| {
            statement
                .query_map(params![SPREAD_THRESHOLD_POSITION_STRATEGY_ID], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(storage_error)?;
    let bps_per_ratio = rust_decimal::Decimal::from(10_000_u32);
    for (id, payload) in rows {
        let mut hedging = serde_json::from_str::<Hedging>(&payload).map_err(|error| {
            PersistenceError::CorruptData(format!("invalid hedging {id}: {error}"))
        })?;
        if hedging.strategy != SPREAD_THRESHOLD_POSITION_STRATEGY_ID {
            return Err(PersistenceError::CorruptData(format!(
                "hedging {id} strategy column does not match its payload"
            )));
        }
        for index in [1_usize, 2] {
            if let Some(value) = hedging.params.get_mut(index).and_then(Option::as_mut) {
                *value = value.checked_mul(bps_per_ratio).ok_or_else(|| {
                    PersistenceError::CorruptData(format!(
                        "hedging {id} spread cannot be converted to bps"
                    ))
                })?;
            }
        }
        let converted = serde_json::to_string(&hedging)
            .map_err(|error| PersistenceError::CorruptData(error.to_string()))?;
        transaction
            .execute(
                "UPDATE hedgings SET payload_json = ?2 WHERE id = ?1",
                params![id, converted],
            )
            .map_err(storage_error)?;
    }
    transaction
        .execute(
            "INSERT INTO control_migrations (id) VALUES (?1)",
            params![SPREAD_THRESHOLD_BPS_MIGRATION],
        )
        .map_err(storage_error)?;
    transaction.commit().map_err(storage_error)
}

/// Upgrades the pre-envelope log table without replacing or deleting existing rows.
fn migrate_operator_log_envelope(connection: &Connection) -> Result<(), PersistenceError> {
    let columns = connection
        .prepare("PRAGMA table_info(logs)")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(storage_error)?;
    let has_column = |name: &str| columns.iter().any(|column| column == name);
    if !has_column("event") {
        connection
            .execute(
                "ALTER TABLE logs ADD COLUMN event TEXT NOT NULL DEFAULT 'runtime.log'",
                [],
            )
            .map_err(storage_error)?;
    }
    if !has_column("trace") {
        connection
            .execute("ALTER TABLE logs ADD COLUMN trace TEXT", [])
            .map_err(storage_error)?;
    }
    if !has_column("data_json") {
        connection
            .execute("ALTER TABLE logs ADD COLUMN data_json TEXT", [])
            .map_err(storage_error)?;
    }
    if has_column("cause") {
        let legacy_causes = connection
            .prepare("SELECT id, cause FROM logs WHERE cause IS NOT NULL AND data_json IS NULL")
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage_error)?;
        for (id, cause) in legacy_causes {
            let data_json = serde_json::to_string(&serde_json::json!({"error": cause}))
                .map_err(storage_error)?;
            connection
                .execute(
                    "UPDATE logs SET data_json = ?2 WHERE id = ?1",
                    params![id, data_json],
                )
                .map_err(storage_error)?;
        }
    }
    connection
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS logs_trace_timestamp
                 ON logs (trace, timestamp DESC, id DESC);
             CREATE INDEX IF NOT EXISTS logs_event_timestamp
                 ON logs (event, timestamp DESC, id DESC);",
        )
        .map_err(storage_error)
}

/// `SQLite` implementation of the database-neutral immutable [`PersistencePort`].
///
/// Every operation opens a short-lived connection and runs on Tokio's blocking pool. This keeps
/// `SQLite` work off async executor threads and lets WAL coordinate readers with the single writer.
#[derive(Debug, Clone)]
pub struct SqlitePersistenceAdapter {
    path: Arc<PathBuf>,
}

impl SqlitePersistenceAdapter {
    /// Opens or creates a ledger file and applies the append-only schema.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the path cannot be opened or migrated.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PersistenceError> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() {
            return Err(PersistenceError::InvalidRequest(
                "SQLite path must not be empty".into(),
            ));
        }
        let adapter = Self {
            path: Arc::new(path.to_path_buf()),
        };
        let mut connection = adapter.open_connection()?;
        connection.execute_batch(MIGRATION).map_err(storage_error)?;
        migrate_hedging_display_names(&connection)?;
        migrate_spread_threshold_params_to_bps(&mut connection)?;
        migrate_operator_log_envelope(&connection)?;
        seed_builtin_resources(&connection)?;
        Ok(adapter)
    }

    fn open_connection(&self) -> Result<Connection, PersistenceError> {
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

    async fn with_connection<T, F>(&self, operation: F) -> Result<T, PersistenceError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, PersistenceError> + Send + 'static,
    {
        let adapter = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = adapter.open_connection()?;
            operation(&mut connection)
        })
        .await
        .map_err(|error| PersistenceError::Storage(format!("SQLite worker failed: {error}")))?
    }

    async fn with_control_connection<T, F>(&self, operation: F) -> Result<T, ControlStateError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, ControlStateError> + Send + 'static,
    {
        let adapter = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = adapter
                .open_connection()
                .map_err(persistence_to_control_error)?;
            operation(&mut connection)
        })
        .await
        .map_err(|error| ControlStateError::Storage(format!("SQLite worker failed: {error}")))?
    }

    async fn with_episode_connection<T, F>(&self, operation: F) -> Result<T, EpisodeStateError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, EpisodeStateError> + Send + 'static,
    {
        let adapter = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = adapter
                .open_connection()
                .map_err(persistence_to_episode_error)?;
            operation(&mut connection)
        })
        .await
        .map_err(|error| EpisodeStateError::Storage(format!("SQLite worker failed: {error}")))?
    }

    async fn with_operator_connection<T, F>(&self, operation: F) -> Result<T, OperatorStateError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, OperatorStateError> + Send + 'static,
    {
        let adapter = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = adapter
                .open_connection()
                .map_err(persistence_to_operator_error)?;
            operation(&mut connection)
        })
        .await
        .map_err(|error| OperatorStateError::Storage(format!("SQLite worker failed: {error}")))?
    }
}

fn seed_builtin_resources(connection: &Connection) -> Result<(), PersistenceError> {
    for mut strategy in builtin_strategies() {
        if !strategy.is_valid() {
            return Err(PersistenceError::CorruptData(format!(
                "builtin strategy {} is invalid",
                strategy.id
            )));
        }
        let existing = connection
            .query_row(
                "SELECT payload_json FROM strategies WHERE id = ?1",
                params![strategy.id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(storage_error)?
            .and_then(|payload| serde_json::from_str::<StrategyDefinition>(&payload).ok());
        if let Some(existing) = existing
            && existing.params.len() == strategy.params.len()
            && existing
                .params
                .iter()
                .all(arb_domain::FormulaParameter::is_valid)
            && existing
                .params
                .iter()
                .zip(&strategy.params)
                .all(|(previous, current)| previous.dimension == current.dimension)
        {
            for (parameter, previous) in strategy.params.iter_mut().zip(existing.params) {
                parameter.min = previous.min;
                parameter.max = previous.max;
                parameter.step = previous.step;
                parameter.default = previous.default;
            }
        }
        let payload = serde_json::to_string(&strategy)
            .map_err(|error| PersistenceError::CorruptData(error.to_string()))?;
        connection
            .execute(
                "INSERT INTO strategies (id, payload_json) VALUES (?1, ?2) \
                 ON CONFLICT(id) DO UPDATE SET payload_json = excluded.payload_json",
                params![strategy.id, payload],
            )
            .map_err(storage_error)?;
    }
    for metric in builtin_metrics() {
        if !metric.is_valid() {
            return Err(PersistenceError::CorruptData(format!(
                "builtin metric {} is invalid",
                metric.id
            )));
        }
        let payload = serde_json::to_string(&metric)
            .map_err(|error| PersistenceError::CorruptData(error.to_string()))?;
        connection
            .execute(
                "INSERT OR IGNORE INTO metrics (id, payload_json) VALUES (?1, ?2)",
                params![metric.id, payload],
            )
            .map_err(storage_error)?;
    }
    for threshold in builtin_thresholds() {
        if !threshold.is_valid() {
            return Err(PersistenceError::CorruptData(format!(
                "builtin threshold {} is invalid",
                threshold.id
            )));
        }
        let payload = serde_json::to_string(&threshold)
            .map_err(|error| PersistenceError::CorruptData(error.to_string()))?;
        connection
            .execute(
                "INSERT OR IGNORE INTO thresholds (id, payload_json) VALUES (?1, ?2)",
                params![threshold.id, payload],
            )
            .map_err(storage_error)?;
    }
    Ok(())
}

fn read_operator_log_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OperatorLogRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn decode_operator_log_row(
    (id, timestamp, level, event, trace, message, data_json): OperatorLogRow,
) -> Result<OperatorLogRecord, OperatorStateError> {
    let level = OperatorLogLevel::parse(&level).ok_or_else(|| {
        OperatorStateError::CorruptData(format!("unknown persisted log level: {level}"))
    })?;
    let data = data_json
        .as_deref()
        .map(|payload| {
            serde_json::from_str(payload).map_err(|error| {
                OperatorStateError::CorruptData(format!("invalid persisted log data: {error}"))
            })
        })
        .transpose()?;
    let record = OperatorLogRecord {
        id,
        timestamp,
        level,
        event,
        trace,
        message,
        data,
    };
    if record.is_valid() {
        Ok(record)
    } else {
        Err(OperatorStateError::CorruptData(
            "persisted log row is invalid".into(),
        ))
    }
}

type NotificationRow = (String, String, String, i64, bool);

fn read_notification_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NotificationRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn decode_notification_row(
    (id, alias, config, cooldown_ms, disabled): NotificationRow,
) -> Result<Notification, OperatorStateError> {
    let cooldown_ms = u64::try_from(cooldown_ms)
        .map_err(|_| OperatorStateError::CorruptData("notification cooldown is negative".into()))?;
    let notification = Notification {
        id,
        alias,
        config: serde_json::from_str::<NotificationConfig>(&config).map_err(|error| {
            OperatorStateError::CorruptData(format!("invalid notification config: {error}"))
        })?,
        cooldown_ms,
        disabled,
    };
    validate_persisted_notification(notification)
}

fn validate_persisted_notification(
    notification: Notification,
) -> Result<Notification, OperatorStateError> {
    if notification.is_valid() {
        Ok(notification)
    } else {
        Err(OperatorStateError::CorruptData(format!(
            "notification {} is invalid",
            notification.id
        )))
    }
}

fn decode_access_token_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AccessTokenRecord> {
    Ok(AccessTokenRecord {
        id: row.get(0)?,
        alias: row.get(1)?,
        token_hash: row.get(2)?,
        created_at_ns: row.get(3)?,
        last_used_at_ns: row.get(4)?,
    })
}

fn validate_persisted_access_token(
    token: AccessTokenRecord,
) -> Result<AccessTokenRecord, OperatorStateError> {
    if token.is_valid() {
        Ok(token)
    } else {
        Err(OperatorStateError::CorruptData(format!(
            "access token {} is invalid",
            token.id
        )))
    }
}

fn validate_operator_identity(value: &str, kind: &str) -> Result<(), OperatorStateError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        Err(OperatorStateError::InvalidRequest(format!(
            "{kind} identity is invalid"
        )))
    } else {
        Ok(())
    }
}

fn validate_operator_alias(value: &str) -> Result<(), OperatorStateError> {
    let value = value.trim();
    if value.is_empty() || value.len() > 120 || value.chars().any(char::is_control) {
        Err(OperatorStateError::InvalidRequest(
            "operator resource alias is invalid".into(),
        ))
    } else {
        Ok(())
    }
}

fn validate_token_hash(value: &str) -> Result<(), OperatorStateError> {
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(OperatorStateError::InvalidRequest(
            "access token hash is invalid".into(),
        ))
    }
}

fn serialize_operator(value: &impl Serialize) -> Result<String, OperatorStateError> {
    serde_json::to_string(value)
        .map_err(|error| OperatorStateError::InvalidRequest(error.to_string()))
}

fn operator_storage_error(error: impl std::fmt::Display) -> OperatorStateError {
    OperatorStateError::Storage(error.to_string())
}

fn operator_constraint_or_storage(
    conflict: &'static str,
) -> impl FnOnce(rusqlite::Error) -> OperatorStateError {
    move |error| {
        if is_constraint(&error) {
            OperatorStateError::Conflict(conflict.into())
        } else {
            operator_storage_error(error)
        }
    }
}

fn validate_episode_identity(value: &str) -> Result<(), EpisodeStateError> {
    if value.is_empty()
        || value.trim() != value
        || value.chars().count() > 128
        || value.chars().any(char::is_control)
    {
        Err(EpisodeStateError::InvalidRequest(
            "episode identity is invalid".into(),
        ))
    } else {
        Ok(())
    }
}

fn query_episode_page(
    connection: &Connection,
    query: &EpisodeQuery,
) -> Result<EpisodePage, EpisodeStateError> {
    let (sql, hedging) = if let Some(hedging) = &query.hedging {
        (
            "SELECT payload_json FROM episodes WHERE hedging = ?1",
            Some(hedging.as_str()),
        )
    } else {
        ("SELECT payload_json FROM episodes", None)
    };
    let mut statement = connection.prepare(sql).map_err(episode_storage_error)?;
    let payloads = if let Some(hedging) = hedging {
        statement
            .query_map(params![hedging], |row| row.get::<_, String>(0))
            .map_err(episode_storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(episode_storage_error)?
    } else {
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(episode_storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(episode_storage_error)?
    };
    let search = query.search.trim().to_lowercase();
    let mut rows = payloads
        .into_iter()
        .map(|payload| deserialize_episode::<Episode>(&payload, "episode"))
        .collect::<Result<Vec<_>, _>>()?;
    if rows.iter().any(|episode| !episode.is_valid()) {
        return Err(EpisodeStateError::CorruptData(
            "episode query encountered invalid persisted data".into(),
        ));
    }
    rows.retain(|episode| {
        (query.statuses.is_empty() || query.statuses.contains(&episode.status))
            && (search.is_empty() || episode_search_text(episode).contains(&search))
            && query.cursor.as_ref().is_none_or(|cursor| {
                episode.open_time_ns < cursor.open_time_ns
                    || (episode.open_time_ns == cursor.open_time_ns
                        && episode.id.as_str() > cursor.id.as_str())
            })
    });
    rows.sort_by(|left, right| {
        right
            .open_time_ns
            .cmp(&left.open_time_ns)
            .then_with(|| left.id.cmp(&right.id))
    });
    let has_more = rows.len() > query.limit;
    rows.truncate(query.limit);
    let cursor = (has_more && query.limit > 0).then(|| {
        let last = rows.last().expect("a page with more rows cannot be empty");
        EpisodeCursor {
            open_time_ns: last.open_time_ns,
            id: last.id.clone(),
        }
    });
    Ok(EpisodePage {
        items: rows,
        cursor,
    })
}

fn episode_search_text(episode: &Episode) -> String {
    format!(
        "{} {} {} {} {} {} {} {} {}",
        episode.hedging,
        episode.long.venue.as_str(),
        episode.long.market_type.as_str(),
        episode.long.instrument,
        episode.long.account_id,
        episode.short.venue.as_str(),
        episode.short.market_type.as_str(),
        episode.short.instrument,
        episode.short.account_id,
    )
    .to_lowercase()
}

struct EpisodeEventPageRows<T> {
    items: Vec<T>,
    cursor: Option<EpisodeEventCursor>,
}

trait EpisodeEventRecord {
    fn event_timestamp_ns(&self) -> i64;
    fn event_leg(&self) -> EpisodeLeg;
    fn cursor_tiebreaker(&self) -> &str;
}

impl EpisodeEventRecord for EpisodeFill {
    fn event_timestamp_ns(&self) -> i64 {
        self.fill.timestamp_ns
    }

    fn event_leg(&self) -> EpisodeLeg {
        self.leg
    }

    fn cursor_tiebreaker(&self) -> &str {
        &self.fill.fill_id
    }
}

impl EpisodeEventRecord for EpisodeFunding {
    fn event_timestamp_ns(&self) -> i64 {
        self.timestamp_ns
    }

    fn event_leg(&self) -> EpisodeLeg {
        self.leg
    }

    fn cursor_tiebreaker(&self) -> &str {
        &self.payment_id
    }
}

async fn query_hedging_event_page<T>(
    adapter: &SqlitePersistenceAdapter,
    table: &'static str,
    hedging: &str,
    query: EpisodeEventQuery,
    kind: &'static str,
) -> Result<EpisodeEventPageRows<T>, EpisodeStateError>
where
    T: DeserializeOwned + EpisodeEventRecord + Send + 'static,
{
    validate_episode_identity(hedging)?;
    if !query.is_valid() || !matches!(table, "episode_fills" | "episode_fundings") {
        return Err(EpisodeStateError::InvalidRequest(
            "hedging event query is invalid".into(),
        ));
    }
    let hedging = hedging.to_owned();
    adapter
        .with_episode_connection(move |connection| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT episodes.payload_json, {table}.payload_json
                     FROM {table}
                     JOIN episodes ON episodes.id = {table}.episode_id
                     WHERE episodes.hedging = ?1"
                ))
                .map_err(episode_storage_error)?;
            let payloads = statement
                .query_map(params![hedging], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(episode_storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(episode_storage_error)?;
            let mut rows = payloads
                .into_iter()
                .map(|(episode, event)| {
                    Ok((
                        deserialize_episode::<Episode>(&episode, "episode")?,
                        deserialize_episode::<T>(&event, kind)?,
                    ))
                })
                .collect::<Result<Vec<_>, EpisodeStateError>>()?;
            rows.retain(|(episode, event)| {
                query
                    .cursor
                    .as_ref()
                    .is_none_or(|cursor| event_is_after_cursor(event, episode, cursor))
            });
            rows.sort_by(|(left_episode, left), (right_episode, right)| {
                right
                    .event_timestamp_ns()
                    .cmp(&left.event_timestamp_ns())
                    .then_with(|| {
                        event_leg_identity(left, left_episode)
                            .storage_key()
                            .cmp(&event_leg_identity(right, right_episode).storage_key())
                    })
                    .then_with(|| left.cursor_tiebreaker().cmp(right.cursor_tiebreaker()))
            });
            let has_more = rows.len() > query.limit;
            rows.truncate(query.limit);
            let cursor = (has_more && query.limit > 0).then(|| {
                let (episode, last) = rows
                    .last()
                    .expect("a hedging event page with more rows cannot be empty");
                EpisodeEventCursor {
                    timestamp_ns: last.event_timestamp_ns(),
                    leg: event_leg_identity(last, episode).clone(),
                    id: last.cursor_tiebreaker().to_owned(),
                }
            });
            Ok(EpisodeEventPageRows {
                items: rows.into_iter().map(|(_, event)| event).collect(),
                cursor,
            })
        })
        .await
}

async fn query_episode_event_page<T>(
    adapter: &SqlitePersistenceAdapter,
    table: &'static str,
    episode: &str,
    query: EpisodeEventQuery,
    kind: &'static str,
) -> Result<EpisodeEventPageRows<T>, EpisodeStateError>
where
    T: DeserializeOwned + EpisodeEventRecord + Send + 'static,
{
    validate_episode_identity(episode)?;
    if !query.is_valid() || !matches!(table, "episode_fills" | "episode_fundings") {
        return Err(EpisodeStateError::InvalidRequest(
            "episode event query is invalid".into(),
        ));
    }
    let episode = episode.to_owned();
    adapter
        .with_episode_connection(move |connection| {
            let Some(episode_record) = load_episode(connection, &episode)? else {
                return Ok(EpisodeEventPageRows {
                    items: Vec::new(),
                    cursor: None,
                });
            };
            let mut statement = connection
                .prepare(&format!(
                    "SELECT payload_json FROM {table} WHERE episode_id = ?1"
                ))
                .map_err(episode_storage_error)?;
            let payloads = statement
                .query_map(params![episode], |row| row.get::<_, String>(0))
                .map_err(episode_storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(episode_storage_error)?;
            let mut rows = payloads
                .into_iter()
                .map(|payload| deserialize_episode::<T>(&payload, kind))
                .collect::<Result<Vec<_>, _>>()?;
            rows.retain(|event| {
                query
                    .cursor
                    .as_ref()
                    .is_none_or(|cursor| event_is_after_cursor(event, &episode_record, cursor))
            });
            rows.sort_by(|left, right| {
                right
                    .event_timestamp_ns()
                    .cmp(&left.event_timestamp_ns())
                    .then_with(|| {
                        event_leg_identity(left, &episode_record)
                            .storage_key()
                            .cmp(&event_leg_identity(right, &episode_record).storage_key())
                    })
                    .then_with(|| left.cursor_tiebreaker().cmp(right.cursor_tiebreaker()))
            });
            let has_more = rows.len() > query.limit;
            rows.truncate(query.limit);
            let cursor = (has_more && query.limit > 0).then(|| {
                let last = rows.last().expect("a page with more rows cannot be empty");
                EpisodeEventCursor {
                    timestamp_ns: last.event_timestamp_ns(),
                    leg: event_leg_identity(last, &episode_record).clone(),
                    id: last.cursor_tiebreaker().to_owned(),
                }
            });
            Ok(EpisodeEventPageRows {
                items: rows,
                cursor,
            })
        })
        .await
}

fn event_is_after_cursor<T: EpisodeEventRecord>(
    event: &T,
    episode: &Episode,
    cursor: &EpisodeEventCursor,
) -> bool {
    let leg = event_leg_identity(event, episode);
    event.event_timestamp_ns() < cursor.timestamp_ns
        || (event.event_timestamp_ns() == cursor.timestamp_ns
            && (leg.storage_key() > cursor.leg.storage_key()
                || (leg == &cursor.leg && event.cursor_tiebreaker() > cursor.id.as_str())))
}

fn event_leg_identity<'a, T: EpisodeEventRecord>(
    event: &T,
    episode: &'a Episode,
) -> &'a HedgingLeg {
    match event.event_leg() {
        EpisodeLeg::Long => &episode.long,
        EpisodeLeg::Short => &episode.short,
    }
}

fn validate_episode_seed_and_fill(
    seed: &Episode,
    fill: &EpisodeFill,
) -> Result<(), EpisodeStateError> {
    if !seed.is_valid()
        || seed.status != EpisodeStatus::Open
        || fill.event_id.trim().is_empty()
        || fill.fill.fill_id.trim().is_empty()
        || fill.fill.timestamp_ns < seed.open_time_ns
        || fill.fill.price <= rust_decimal::Decimal::ZERO
        || fill.fill.signed_quantity.is_zero()
        || (fill.leg == EpisodeLeg::Short
            && fill
                .scale
                .is_none_or(|scale| scale <= rust_decimal::Decimal::ZERO))
    {
        return Err(EpisodeStateError::InvalidRequest(
            "episode seed or fill is invalid".into(),
        ));
    }
    if !fill_matches_episode(fill, seed) {
        return Err(EpisodeStateError::InvalidRequest(
            "episode fill does not match its declared leg".into(),
        ));
    }
    Ok(())
}

fn fill_matches_episode(fill: &EpisodeFill, episode: &Episode) -> bool {
    let leg = match fill.leg {
        EpisodeLeg::Long => &episode.long,
        EpisodeLeg::Short => &episode.short,
    };
    fill.fill.account.venue == leg.venue
        && fill.fill.account.account_id == leg.account_id
        && fill.fill.market_type == leg.market_type
        && fill.fill.instrument == leg.instrument
}

fn episode_status_text(status: EpisodeStatus) -> &'static str {
    match status {
        EpisodeStatus::Open => "open",
        EpisodeStatus::Settling => "settling",
        EpisodeStatus::Closed => "closed",
    }
}

fn serialize_episode(value: &impl Serialize) -> Result<String, EpisodeStateError> {
    serde_json::to_string(value)
        .map_err(|error| EpisodeStateError::InvalidRequest(error.to_string()))
}

fn deserialize_episode<T: DeserializeOwned>(
    payload: &str,
    kind: &str,
) -> Result<T, EpisodeStateError> {
    serde_json::from_str(payload)
        .map_err(|error| EpisodeStateError::CorruptData(format!("invalid {kind}: {error}")))
}

fn insert_episode(connection: &Connection, episode: &Episode) -> Result<(), EpisodeStateError> {
    connection
        .execute(
            "INSERT INTO episodes
             (id, hedging, status, open_time_ns, close_time_ns, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                episode.id,
                episode.hedging,
                episode_status_text(episode.status),
                episode.open_time_ns,
                episode.close_time_ns,
                serialize_episode(episode)?
            ],
        )
        .map(|_| ())
        .map_err(episode_constraint_or_storage(
            "open episode already exists for hedging",
        ))
}

fn update_episode(connection: &Connection, episode: &Episode) -> Result<(), EpisodeStateError> {
    if !episode.is_valid() {
        return Err(EpisodeStateError::InvalidRequest(
            "episode update is invalid".into(),
        ));
    }
    let changed = connection
        .execute(
            "UPDATE episodes SET status = ?2, close_time_ns = ?3, payload_json = ?4 WHERE id = ?1",
            params![
                episode.id,
                episode_status_text(episode.status),
                episode.close_time_ns,
                serialize_episode(episode)?
            ],
        )
        .map_err(episode_storage_error)?;
    if changed == 0 {
        return Err(EpisodeStateError::Conflict(format!(
            "episode {} no longer exists",
            episode.id
        )));
    }
    Ok(())
}

fn load_episode(connection: &Connection, id: &str) -> Result<Option<Episode>, EpisodeStateError> {
    load_episode_query(
        connection,
        "SELECT payload_json FROM episodes WHERE id = ?1 LIMIT 1",
        id,
    )
}

fn load_open_episode(
    connection: &Connection,
    hedging: &str,
) -> Result<Option<Episode>, EpisodeStateError> {
    load_episode_query(
        connection,
        "SELECT payload_json FROM episodes WHERE hedging = ?1 AND status = 'open' LIMIT 1",
        hedging,
    )
}

fn load_episode_query(
    connection: &Connection,
    sql: &str,
    value: &str,
) -> Result<Option<Episode>, EpisodeStateError> {
    let payload = connection
        .query_row(sql, params![value], |row| row.get::<_, String>(0))
        .optional()
        .map_err(episode_storage_error)?;
    payload
        .map(|payload| {
            let episode = deserialize_episode::<Episode>(&payload, "episode")?;
            if !episode.is_valid() {
                return Err(EpisodeStateError::CorruptData(format!(
                    "episode {} is invalid",
                    episode.id
                )));
            }
            Ok(episode)
        })
        .transpose()
}

fn episode_event_exists(
    connection: &Connection,
    table: &str,
    event_id: &str,
) -> Result<bool, EpisodeStateError> {
    if !matches!(table, "episode_fills" | "episode_fundings") {
        return Err(EpisodeStateError::Storage(
            "unsupported episode event table".into(),
        ));
    }
    connection
        .query_row(
            &format!("SELECT 1 FROM {table} WHERE event_id = ?1 LIMIT 1"),
            params![event_id],
            |_| Ok(()),
        )
        .optional()
        .map(|value| value.is_some())
        .map_err(episode_storage_error)
}

async fn list_episode_events<T>(
    adapter: &SqlitePersistenceAdapter,
    table: &'static str,
    episode: &str,
    limit: u32,
    kind: &'static str,
) -> Result<Vec<T>, EpisodeStateError>
where
    T: DeserializeOwned + Send + 'static,
{
    validate_episode_identity(episode)?;
    if !(1..=10_000).contains(&limit) || !matches!(table, "episode_fills" | "episode_fundings") {
        return Err(EpisodeStateError::InvalidRequest(
            "episode event query is invalid".into(),
        ));
    }
    let episode = episode.to_owned();
    adapter
        .with_episode_connection(move |connection| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT payload_json FROM {table}
                     WHERE episode_id = ?1 ORDER BY timestamp_ns DESC, event_id DESC LIMIT ?2"
                ))
                .map_err(episode_storage_error)?;
            statement
                .query_map(params![episode, limit], |row| row.get::<_, String>(0))
                .map_err(episode_storage_error)?
                .map(|row| {
                    row.map_err(episode_storage_error)
                        .and_then(|payload| deserialize_episode(&payload, kind))
                })
                .collect()
        })
        .await
}

fn episode_storage_error(error: impl std::fmt::Display) -> EpisodeStateError {
    EpisodeStateError::Storage(error.to_string())
}

fn episode_constraint_or_storage(
    conflict: &'static str,
) -> impl FnOnce(rusqlite::Error) -> EpisodeStateError {
    move |error| {
        if is_constraint(&error) {
            EpisodeStateError::Conflict(conflict.into())
        } else {
            episode_storage_error(error)
        }
    }
}

fn query_hedging_page(
    connection: &Connection,
    query: &HedgingQuery,
) -> Result<HedgingPage, ControlStateError> {
    let mut clauses = Vec::<String>::new();
    let mut values = Vec::<Value>::new();
    let search = query.search.trim().to_lowercase();
    if !search.is_empty() {
        clauses.push("h.keyword LIKE ? ESCAPE '\\'".into());
        values.push(Value::Text(format!("%{}%", escape_like_pattern(&search))));
    }
    if let Some(strategy) = &query.strategy {
        clauses.push("h.strategy = ?".into());
        values.push(Value::Text(strategy.clone()));
    }
    if !query.statuses.is_empty() {
        let placeholders = std::iter::repeat_n("?", query.statuses.len())
            .collect::<Vec<_>>()
            .join(", ");
        clauses.push(format!("h.status IN ({placeholders})"));
        values.extend(
            query
                .statuses
                .iter()
                .map(|status| Value::Text(hedging_status_text(*status).into())),
        );
    }
    if let Some(cursor) = &query.cursor {
        clauses.push("(h.created_at_ns < ? OR (h.created_at_ns = ? AND h.id > ?))".into());
        values.push(Value::Integer(cursor.created_at_ns));
        values.push(Value::Integer(cursor.created_at_ns));
        values.push(Value::Text(cursor.id.clone()));
    }
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let fetch_limit = i64::try_from(query.limit.saturating_add(1)).map_err(|_| {
        ControlStateError::InvalidRequest("hedging query limit is too large".into())
    })?;
    values.push(Value::Integer(fetch_limit));
    let sql = format!(
        "SELECT h.payload_json, h.display_name, h.keyword, h.written_notional, e.payload_json
         FROM hedgings h
         JOIN hedging_execution_settings e ON e.hedging_id = h.id
         {where_clause}
         ORDER BY h.created_at_ns DESC, h.id ASC LIMIT ?"
    );
    let mut statement = connection.prepare(&sql).map_err(control_storage_error)?;
    let rows = statement
        .query_map(params_from_iter(values), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(control_storage_error)?;
    let mut records = Vec::new();
    for row in rows {
        let (payload, display_name, keyword, written_notional, execution) =
            row.map_err(control_storage_error)?;
        let record = decode_hedging_record_parts(
            &payload,
            display_name,
            keyword,
            written_notional.as_deref(),
            &execution,
        )?;
        if !record.is_valid() {
            return Err(ControlStateError::CorruptData(format!(
                "hedging {} is invalid",
                record.state.hedging.id
            )));
        }
        records.push(record);
    }
    let has_more = records.len() > query.limit;
    records.truncate(query.limit);
    let cursor = (has_more && query.limit > 0).then(|| {
        let last = records
            .last()
            .expect("a non-empty page with more rows has a final record");
        HedgingCursor {
            created_at_ns: last.state.hedging.created_at_ns,
            id: last.state.hedging.id.clone(),
        }
    });
    Ok(HedgingPage {
        items: records,
        cursor,
    })
}

fn escape_like_pattern(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn query_adjustment_page(
    connection: &Connection,
    query: &AdjustmentQuery,
) -> Result<AdjustmentPage, ControlStateError> {
    let (hedging, start_time_ns, end_time_ns) = match &query.scope {
        AdjustmentScope::Hedging(hedging) => (hedging.clone(), None, None),
        AdjustmentScope::Episode(id) => {
            let payload = connection
                .query_row(
                    "SELECT payload_json FROM episodes WHERE id = ?1 LIMIT 1",
                    params![id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(control_storage_error)?;
            let Some(payload) = payload else {
                return Ok(AdjustmentPage {
                    items: Vec::new(),
                    cursor: None,
                });
            };
            let episode = deserialize_control::<Episode>(&payload, "episode")?;
            if !episode.is_valid() {
                return Err(ControlStateError::CorruptData(format!(
                    "episode {} is invalid",
                    episode.id
                )));
            }
            let previous_close = connection
                .query_row(
                    "SELECT MAX(close_time_ns) FROM episodes
                     WHERE hedging = ?1 AND close_time_ns < ?2",
                    params![episode.hedging, episode.open_time_ns],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .map_err(control_storage_error)?;
            let end = episode.close_time_ns.or_else(current_unix_time_ns);
            (episode.hedging, previous_close, end)
        }
    };
    let mut statement = connection
        .prepare("SELECT payload_json FROM adjustments WHERE hedging = ?1")
        .map_err(control_storage_error)?;
    let payloads = statement
        .query_map(params![hedging], |row| row.get::<_, String>(0))
        .map_err(control_storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(control_storage_error)?;
    let mut rows = payloads
        .into_iter()
        .map(|payload| deserialize_control::<Adjustment>(&payload, "adjustment"))
        .collect::<Result<Vec<_>, _>>()?;
    if rows.iter().any(|adjustment| !adjustment.is_valid()) {
        return Err(ControlStateError::CorruptData(
            "adjustment query encountered invalid persisted data".into(),
        ));
    }
    rows.retain(|adjustment| {
        start_time_ns.is_none_or(|start| adjustment.timestamp_ns > start)
            && end_time_ns.is_none_or(|end| adjustment.timestamp_ns <= end)
            && query.cursor.as_ref().is_none_or(|cursor| {
                adjustment.timestamp_ns < cursor.timestamp_ns
                    || (adjustment.timestamp_ns == cursor.timestamp_ns
                        && adjustment.id.as_str() > cursor.id.as_str())
            })
    });
    rows.sort_by(|left, right| {
        right
            .timestamp_ns
            .cmp(&left.timestamp_ns)
            .then_with(|| left.id.cmp(&right.id))
    });
    let has_more = rows.len() > query.limit;
    rows.truncate(query.limit);
    let cursor = (has_more && query.limit > 0).then(|| {
        let last = rows.last().expect("a page with more rows cannot be empty");
        AdjustmentCursor {
            timestamp_ns: last.timestamp_ns,
            id: last.id.clone(),
        }
    });
    Ok(AdjustmentPage {
        items: rows,
        cursor,
    })
}

fn current_unix_time_ns() -> Option<i64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
}

fn validate_control_identity(value: &str, kind: &str) -> Result<(), ControlStateError> {
    if value.is_empty()
        || value.trim() != value
        || value.chars().count() > 128
        || value.chars().any(char::is_control)
    {
        return Err(ControlStateError::InvalidRequest(format!(
            "{kind} identity is invalid"
        )));
    }
    Ok(())
}

fn serialize_control(value: &impl Serialize) -> Result<String, ControlStateError> {
    serde_json::to_string(value)
        .map_err(|error| ControlStateError::InvalidRequest(error.to_string()))
}

fn deserialize_control<T: DeserializeOwned>(
    payload: &str,
    kind: &str,
) -> Result<T, ControlStateError> {
    serde_json::from_str(payload)
        .map_err(|error| ControlStateError::CorruptData(format!("invalid {kind}: {error}")))
}

fn resource_table(table: &str) -> Result<&str, ControlStateError> {
    if matches!(table, "strategies" | "metrics" | "thresholds") {
        Ok(table)
    } else {
        Err(ControlStateError::Storage(format!(
            "unsupported control resource table {table}"
        )))
    }
}

fn insert_json_resource(
    connection: &Connection,
    table: &str,
    id: &str,
    value: &impl Serialize,
) -> Result<(), ControlStateError> {
    let table = resource_table(table)?;
    connection
        .execute(
            &format!("INSERT INTO {table} (id, payload_json) VALUES (?1, ?2)"),
            params![id, serialize_control(value)?],
        )
        .map(|_| ())
        .map_err(control_constraint_or_storage("resource already exists"))
}

fn update_json_resource(
    connection: &Connection,
    table: &str,
    id: &str,
    value: &impl Serialize,
) -> Result<(), ControlStateError> {
    let table = resource_table(table)?;
    let changed = connection
        .execute(
            &format!("UPDATE {table} SET payload_json = ?2 WHERE id = ?1"),
            params![id, serialize_control(value)?],
        )
        .map_err(control_storage_error)?;
    if changed == 0 {
        return Err(ControlStateError::NotFound(format!("{table} {id}")));
    }
    Ok(())
}

fn delete_json_resource(
    connection: &Connection,
    table: &str,
    id: &str,
) -> Result<(), ControlStateError> {
    let table = resource_table(table)?;
    let changed = connection
        .execute(&format!("DELETE FROM {table} WHERE id = ?1"), params![id])
        .map_err(control_constraint_or_storage(
            "resource is still referenced",
        ))?;
    if changed == 0 {
        return Err(ControlStateError::NotFound(format!("{table} {id}")));
    }
    Ok(())
}

fn list_json_resources<T>(
    connection: &Connection,
    table: &str,
    kind: &str,
    validator: fn(&T) -> bool,
) -> Result<Vec<T>, ControlStateError>
where
    T: DeserializeOwned,
{
    let table = resource_table(table)?;
    let mut statement = connection
        .prepare(&format!(
            "SELECT payload_json FROM {table} ORDER BY rowid ASC"
        ))
        .map_err(control_storage_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(control_storage_error)?;
    let mut values = Vec::new();
    for row in rows {
        let payload = row.map_err(control_storage_error)?;
        let value = deserialize_control::<T>(&payload, kind)?;
        if !validator(&value) {
            return Err(ControlStateError::CorruptData(format!(
                "persisted {kind} is invalid"
            )));
        }
        values.push(value);
    }
    Ok(values)
}

fn query_strategy_page(
    connection: &Connection,
    query: &StrategyQuery,
) -> Result<StrategyPage, ControlStateError> {
    let mut clauses = Vec::<String>::new();
    let mut parameters = Vec::<Value>::new();
    if query.source != StrategySource::Any {
        let builtins = builtin_strategies();
        let placeholders = vec!["?"; builtins.len()].join(", ");
        let operator = if query.source == StrategySource::Builtin {
            "IN"
        } else {
            "NOT IN"
        };
        clauses.push(format!("s.id {operator} ({placeholders})"));
        parameters.extend(
            builtins
                .into_iter()
                .map(|strategy| Value::Text(strategy.id)),
        );
    }
    if let Some(cursor) = &query.cursor {
        clauses.push("s.id > ?".into());
        parameters.push(Value::Text(cursor.clone()));
    }
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let fetch_limit = i64::try_from(query.limit.saturating_add(1)).map_err(|_| {
        ControlStateError::InvalidRequest("strategy query limit is too large".into())
    })?;
    parameters.push(Value::Integer(fetch_limit));
    let sql = format!(
        "SELECT s.payload_json, COUNT(h.id)
         FROM strategies s
         LEFT JOIN hedgings h ON h.strategy = s.id
         {where_clause}
         GROUP BY s.id
         ORDER BY s.id ASC
         LIMIT ?"
    );
    let mut statement = connection.prepare(&sql).map_err(control_storage_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(control_storage_error)?;
    let mut items = Vec::new();
    for row in rows {
        let (payload, attached) = row.map_err(control_storage_error)?;
        let strategy = deserialize_control::<StrategyDefinition>(&payload, "strategy")?;
        if !strategy.is_valid() || attached < 0 {
            return Err(ControlStateError::CorruptData(
                "strategy query encountered invalid persisted data".into(),
            ));
        }
        items.push(StrategyListItem {
            strategy,
            attached: usize::try_from(attached).map_err(|_| {
                ControlStateError::CorruptData("strategy attachment count overflow".into())
            })?,
        });
    }
    let has_more = items.len() > query.limit;
    items.truncate(query.limit);
    let cursor = (has_more && query.limit > 0).then(|| {
        items
            .last()
            .expect("a non-empty strategy page has a final item")
            .strategy
            .id
            .clone()
    });
    Ok(StrategyPage { items, cursor })
}

fn load_json_resource<T>(
    connection: &Connection,
    table: &str,
    id: &str,
    kind: &str,
    validator: fn(&T) -> bool,
) -> Result<Option<T>, ControlStateError>
where
    T: DeserializeOwned,
{
    let table = resource_table(table)?;
    let payload = connection
        .query_row(
            &format!("SELECT payload_json FROM {table} WHERE id = ?1"),
            params![id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(control_storage_error)?;
    payload
        .map(|payload| {
            let value = deserialize_control::<T>(&payload, kind)?;
            if !validator(&value) {
                return Err(ControlStateError::CorruptData(format!(
                    "persisted {kind} {id} is invalid"
                )));
            }
            Ok(value)
        })
        .transpose()
}

fn hedging_status_text(status: HedgingStatus) -> &'static str {
    match status {
        HedgingStatus::Disabled => "disabled",
        HedgingStatus::ReduceOnly => "reduce-only",
        HedgingStatus::Running => "running",
    }
}

fn validate_hedging_strategy(
    connection: &Connection,
    strategy_id: &str,
    params: &[Option<rust_decimal::Decimal>],
) -> Result<(), ControlStateError> {
    let payload = connection
        .query_row(
            "SELECT payload_json FROM strategies WHERE id = ?1",
            params![strategy_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(control_storage_error)?
        .ok_or_else(|| ControlStateError::NotFound(format!("strategy {strategy_id}")))?;
    let strategy = deserialize_control::<StrategyDefinition>(&payload, "strategy")?;
    if !strategy.is_valid() {
        return Err(ControlStateError::CorruptData(format!(
            "strategy {} is invalid",
            strategy.id
        )));
    }
    if strategy_id == arb_domain::FUTURES_RATIO_STRATEGY_ID {
        return arb_domain::FuturesRatioConfig::from_params(params)
            .map(|_| ())
            .ok_or_else(|| {
                ControlStateError::InvalidRequest("futures ratio parameters are invalid".into())
            });
    }
    if params.len() != strategy.params.len() || params.iter().any(Option::is_none) {
        return Err(ControlStateError::InvalidRequest(format!(
            "hedging parameters do not match strategy {strategy_id}"
        )));
    }
    if strategy_id == SPREAD_THRESHOLD_POSITION_STRATEGY_ID {
        let target = params[0].expect("validated spread target");
        let entry = params[1].expect("validated spread entry");
        let exit = params[2].expect("validated spread exit");
        if target <= rust_decimal::Decimal::ZERO || exit >= entry {
            return Err(ControlStateError::InvalidRequest(
                "spread threshold strategy requires a positive target with exit spread below entry spread"
                    .into(),
            ));
        }
    }
    Ok(())
}

/// arbitern keeps Hedgings operable when a strategy resource changes shape or is removed: a shape
/// change clears incompatible parameter values, while deletion rebinds rows to the manual
/// strategy. The rows remain visible so the operator can supply the now-missing parameters.
fn rewrite_attached_hedgings(
    connection: &Connection,
    strategy_id: &str,
    replacement: Option<&str>,
    clear_params: bool,
) -> Result<(), ControlStateError> {
    let mut statement = connection
        .prepare("SELECT id, payload_json FROM hedgings WHERE strategy = ?1")
        .map_err(control_storage_error)?;
    let rows = statement
        .query_map(params![strategy_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(control_storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(control_storage_error)?;
    drop(statement);
    for (id, payload) in rows {
        let mut hedging = deserialize_control::<Hedging>(&payload, "hedging")?;
        if let Some(replacement) = replacement {
            replacement.clone_into(&mut hedging.strategy);
        }
        if clear_params {
            hedging.params.clear();
        }
        connection
            .execute(
                "UPDATE hedgings SET strategy = ?2, payload_json = ?3 WHERE id = ?1",
                params![id, hedging.strategy, serialize_control(&hedging)?],
            )
            .map_err(control_storage_error)?;
    }
    Ok(())
}

fn ensure_active_pair_available(
    connection: &Connection,
    current_id: Option<&str>,
    long_key: &str,
    short_key: &str,
    strategy: &str,
    status: HedgingStatus,
) -> Result<(), ControlStateError> {
    if !status.is_active() {
        return Ok(());
    }
    let conflict = connection
        .query_row(
            "SELECT id FROM hedgings
             WHERE status IN ('running', 'reduce-only')
               AND (?3 IS NULL OR id <> ?3)
               AND long_key = ?1 AND short_key = ?2 AND strategy = ?4
             LIMIT 1",
            params![long_key, short_key, current_id, strategy],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(control_storage_error)?;
    if let Some(conflict) = conflict {
        return Err(ControlStateError::Conflict(format!(
            "active hedging combination is already used by {conflict}"
        )));
    }
    Ok(())
}

fn load_stored_hedging(
    connection: &Connection,
    id: &str,
) -> Result<Option<StoredHedging>, ControlStateError> {
    let row = connection
        .query_row(
            "SELECT payload_json, display_name, keyword, written_notional FROM hedgings WHERE id = ?1",
            params![id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(control_storage_error)?;
    row.map(|(payload, display_name, keyword, written_notional)| {
        let hedging = deserialize_control(&payload, "hedging")?;
        let written_notional = written_notional
            .map(|value| {
                rust_decimal::Decimal::from_str(&value).map_err(|error| {
                    ControlStateError::CorruptData(format!(
                        "invalid hedging written notional: {error}"
                    ))
                })
            })
            .transpose()?;
        let stored = StoredHedging {
            hedging,
            display_name,
            keyword,
            written_notional,
        };
        if !stored.is_valid() {
            return Err(ControlStateError::CorruptData(format!(
                "hedging {id} is invalid"
            )));
        }
        Ok(stored)
    })
    .transpose()
}

fn load_hedging_record(
    connection: &Connection,
    id: &str,
) -> Result<Option<HedgingRecord>, ControlStateError> {
    let row = connection
        .query_row(
            "SELECT h.payload_json, h.display_name, h.keyword, h.written_notional, e.payload_json
             FROM hedgings h
             JOIN hedging_execution_settings e ON e.hedging_id = h.id
             WHERE h.id = ?1",
            params![id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(control_storage_error)?;
    row.map(
        |(payload, display_name, keyword, written_notional, execution)| {
            decode_hedging_record_parts(
                &payload,
                display_name,
                keyword,
                written_notional.as_deref(),
                &execution,
            )
        },
    )
    .transpose()
}

fn decode_hedging_record_parts(
    payload: &str,
    display_name: String,
    keyword: String,
    written_notional: Option<&str>,
    execution: &str,
) -> Result<HedgingRecord, ControlStateError> {
    let execution: HedgingExecutionSettings =
        deserialize_control(execution, "hedging execution settings")?;
    let written_notional = written_notional
        .map(|value| {
            rust_decimal::Decimal::from_str(value).map_err(|error| {
                ControlStateError::CorruptData(format!("invalid hedging written notional: {error}"))
            })
        })
        .transpose()?;
    Ok(HedgingRecord {
        state: StoredHedging {
            hedging: deserialize_control(payload, "hedging")?,
            display_name,
            keyword,
            written_notional,
        },
        execution,
    })
}

fn insert_adjustment(
    connection: &Connection,
    adjustment: &Adjustment,
) -> Result<(), ControlStateError> {
    connection
        .execute(
            "INSERT INTO adjustments
             (id, hedging, strategy, timestamp_ns, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                adjustment.id,
                adjustment.hedging,
                adjustment.strategy,
                adjustment.timestamp_ns,
                serialize_control(adjustment)?
            ],
        )
        .map(|_| ())
        .map_err(control_constraint_or_storage(
            "adjustment identity already exists",
        ))
}

fn control_storage_error(error: impl std::fmt::Display) -> ControlStateError {
    ControlStateError::Storage(error.to_string())
}

fn control_constraint_or_storage(
    conflict: &'static str,
) -> impl FnOnce(rusqlite::Error) -> ControlStateError {
    move |error| {
        if is_constraint(&error) {
            ControlStateError::Conflict(conflict.into())
        } else {
            control_storage_error(error)
        }
    }
}

fn insert_event(
    transaction: &Transaction<'_>,
    event: &LedgerEvent,
) -> Result<AppendOutcome, PersistenceError> {
    let payload_json = serde_json::to_string(event)
        .map_err(|error| PersistenceError::InvalidRequest(error.to_string()))?;
    let account = event.fact.account();
    let result = transaction.execute(
        "INSERT INTO ledger_events (
            event_id, kind, venue, account_id, market_type, instrument, order_id, fill_id,
            client_order_id, occurred_at_ns, recorded_at_ns, source, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            event.event_id,
            event.fact.kind().as_str(),
            account.venue.as_str(),
            account.account_id,
            event.fact.market_type().as_str(),
            event.fact.instrument(),
            event.fact.venue_order_id(),
            event.fact.fill_id(),
            event.fact.client_order_id(),
            event.occurred_at_ns,
            event.recorded_at_ns,
            event.source,
            payload_json,
        ],
    );
    match result {
        Ok(_) => {
            let sequence = transaction.last_insert_rowid();
            if let Some(order_id) = event.fact.venue_order_id() {
                transaction
                    .execute(
                        "INSERT OR IGNORE INTO order_identities
                         (venue, account_id, order_id, first_sequence) VALUES (?1, ?2, ?3, ?4)",
                        params![
                            account.venue.as_str(),
                            account.account_id,
                            order_id,
                            sequence
                        ],
                    )
                    .map_err(storage_error)?;
            }
            if let Some(fill_id) = event.fact.fill_id() {
                transaction
                    .execute(
                        "INSERT OR IGNORE INTO fill_identities
                         (venue, account_id, fill_id, first_sequence) VALUES (?1, ?2, ?3, ?4)",
                        params![
                            account.venue.as_str(),
                            account.account_id,
                            fill_id,
                            sequence
                        ],
                    )
                    .map_err(storage_error)?;
            }
            row_id_outcome(sequence)
        }
        Err(error) if is_constraint(&error) => resolve_duplicate(transaction, event),
        Err(error) => Err(storage_error(error)),
    }
}

fn row_id_outcome(row_id: i64) -> Result<AppendOutcome, PersistenceError> {
    let sequence = u64::try_from(row_id)
        .map_err(|_| PersistenceError::CorruptData("negative SQLite sequence".into()))?;
    Ok(AppendOutcome::Inserted { sequence })
}

fn resolve_duplicate(
    transaction: &Transaction<'_>,
    event: &LedgerEvent,
) -> Result<AppendOutcome, PersistenceError> {
    if let Some(existing) = find_event(transaction, "event_id = ?1", params![event.event_id])? {
        if !events_equivalent(&existing.event, event) {
            return Err(PersistenceError::Conflict(format!(
                "event id {} was reused with a different payload",
                event.event_id
            )));
        }
        return Ok(AppendOutcome::Duplicate {
            existing_sequence: existing.sequence,
            reason: DuplicateReason::EventId,
        });
    }

    let account = event.fact.account();
    if event.fact.kind() == LedgerFactKind::ExchangeAcknowledgement
        && let Some(order_id) = event.fact.venue_order_id()
        && let Some(existing) = find_event(
            transaction,
            "kind = 'exchange_acknowledgement' AND venue = ?1 AND account_id = ?2 AND market_type = ?3 AND instrument = ?4 AND order_id = ?5",
            params![
                account.venue.as_str(),
                account.account_id,
                event.fact.market_type().as_str(),
                event.fact.instrument(),
                order_id
            ],
        )?
    {
        if !facts_equivalent(&existing.event.fact, &event.fact) {
            return Err(PersistenceError::Conflict(format!(
                "order identity ({}, {}, {order_id}) has a different acknowledgement",
                account.venue.as_str(),
                account.account_id
            )));
        }
        return Ok(AppendOutcome::Duplicate {
            existing_sequence: existing.sequence,
            reason: DuplicateReason::VenueOrderId,
        });
    }

    if event.fact.kind() == LedgerFactKind::Fill
        && let Some(fill_id) = event.fact.fill_id()
        && let Some(existing) = find_event(
            transaction,
            "kind = 'fill' AND venue = ?1 AND account_id = ?2 AND market_type = ?3
             AND instrument = ?4 AND fill_id = ?5",
            params![
                account.venue.as_str(),
                account.account_id,
                event.fact.market_type().as_str(),
                event.fact.instrument(),
                fill_id
            ],
        )?
    {
        if !facts_equivalent(&existing.event.fact, &event.fact) {
            return Err(PersistenceError::Conflict(format!(
                "fill identity ({}, {}, {fill_id}) has a different payload",
                account.venue.as_str(),
                account.account_id
            )));
        }
        return Ok(AppendOutcome::Duplicate {
            existing_sequence: existing.sequence,
            reason: DuplicateReason::VenueFillId,
        });
    }

    Err(PersistenceError::Conflict(format!(
        "unresolved uniqueness conflict for event {}",
        event.event_id
    )))
}

fn find_event<P>(
    connection: &Connection,
    predicate: &str,
    parameters: P,
) -> Result<Option<PersistedLedgerEvent>, PersistenceError>
where
    P: rusqlite::Params,
{
    let sql = format!("SELECT sequence, payload_json FROM ledger_events WHERE {predicate} LIMIT 1");
    connection
        .query_row(&sql, parameters, decode_row)
        .optional()
        .map_err(storage_error)
}

fn events_equivalent(left: &LedgerEvent, right: &LedgerEvent) -> bool {
    if left.event_id != right.event_id {
        return false;
    }
    match (&left.fact, &right.fact) {
        (LedgerFact::Fill(left_fill), LedgerFact::Fill(right_fill)) => {
            fills_equivalent(left_fill, right_fill)
        }
        (LedgerFact::Fee(left_fee), LedgerFact::Fee(right_fee)) => {
            left_fee == right_fee
                && left.occurred_at_ns.abs_diff(right.occurred_at_ns) <= 1_000_000_000
        }
        _ => {
            left.occurred_at_ns == right.occurred_at_ns && facts_equivalent(&left.fact, &right.fact)
        }
    }
}

fn facts_equivalent(left: &LedgerFact, right: &LedgerFact) -> bool {
    match (left, right) {
        (LedgerFact::Fill(left), LedgerFact::Fill(right)) => fills_equivalent(left, right),
        (LedgerFact::Funding(left), LedgerFact::Funding(right)) => {
            let mut left = left.clone();
            let mut right = right.clone();
            left.source.clear();
            right.source.clear();
            left == right
        }
        (LedgerFact::PositionSnapshot(left), LedgerFact::PositionSnapshot(right)) => {
            let mut left = left.clone();
            let mut right = right.clone();
            left.source.clear();
            right.source.clear();
            left == right
        }
        _ => left == right,
    }
}

/// Compares the stable execution identity shared by private-stream and REST-history fills.
///
/// Binance history may omit `client_order_id` and may report the trade timestamp a short time
/// apart from the private event envelope. Native product, instrument, fill id, side/quantity,
/// price and fee fields remain strict so a genuinely different execution still fails loudly.
/// An unknown liquidity role carries no contradictory fact: several REST histories omit it.
/// Two explicitly different roles still conflict, and the stored event is never overwritten.
fn fills_equivalent(left: &TradeFill, right: &TradeFill) -> bool {
    let client_orders_match = left.client_order_id == right.client_order_id
        || left.client_order_id.is_none()
        || right.client_order_id.is_none();
    left.account == right.account
        && left.market_type == right.market_type
        && left.instrument == right.instrument
        && left.fill_id == right.fill_id
        && left.venue_order_id == right.venue_order_id
        && client_orders_match
        && left.signed_quantity == right.signed_quantity
        && left.price == right.price
        && left.fee_asset == right.fee_asset
        && left.fee == right.fee
        && (left.liquidity == right.liquidity
            || left.liquidity == arb_domain::LiquidityRole::Unknown
            || right.liquidity == arb_domain::LiquidityRole::Unknown)
        && left.cause == right.cause
        && left.timestamp_ns.abs_diff(right.timestamp_ns) <= 1_000_000_000
}

fn replay_events(
    connection: &Connection,
    query: &LedgerReplayQuery,
) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
    let mut sql = String::from(
        "SELECT sequence, payload_json FROM ledger_events
         WHERE venue = ? AND account_id = ? AND occurred_at_ns >= ? AND occurred_at_ns < ?
           AND sequence > ?",
    );
    let mut values = vec![
        Value::Text(query.account.venue.as_str().into()),
        Value::Text(query.account.account_id.clone()),
        Value::Integer(query.window.start_ns),
        Value::Integer(query.window.end_ns),
        Value::Integer(
            i64::try_from(query.after_sequence.unwrap_or(0)).map_err(|_| {
                PersistenceError::InvalidRequest("sequence exceeds SQLite range".into())
            })?,
        ),
    ];
    if !query.kinds.is_empty() {
        sql.push_str(" AND kind IN (");
        for (index, kind) in query.kinds.iter().enumerate() {
            if index > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(Value::Text(kind.as_str().into()));
        }
        sql.push(')');
    }
    sql.push_str(" ORDER BY sequence ASC LIMIT ?");
    values.push(Value::Integer(i64::from(query.limit)));

    let mut statement = connection.prepare(&sql).map_err(storage_error)?;
    let rows = statement
        .query_map(params_from_iter(values), decode_row)
        .map_err(storage_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
}

fn recent_events(
    connection: &Connection,
    limit: u32,
) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
    let mut statement = connection
        .prepare(
            "SELECT sequence, payload_json FROM ledger_events
             ORDER BY sequence DESC LIMIT ?1",
        )
        .map_err(storage_error)?;
    let rows = statement
        .query_map(params![limit], decode_row)
        .map_err(storage_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
}

/// 一张卡片最近的订单意图（按 ownership.hedging 归属，新的在前）与各自最新的交易所状态；只读展示用。
/// 状态既按原始 client ID 关联，也经同一产品的下单 ACK 按原生订单号关联：部分交易所回报只带
/// 改写后的客户端 ID（如 Hyperliquid 的 cloid 哈希），只按 client ID 关联会把已成交订单显示成未确认。
fn hedging_order_records(
    connection: &Connection,
    hedging: &str,
    limit: u32,
) -> Result<Vec<OwnedOrderRecord>, PersistenceError> {
    let mut statement = connection
        .prepare(
            "SELECT sequence, payload_json FROM ledger_events
             WHERE kind = 'order_intent'
               AND json_extract(payload_json, '$.fact.data.ownership.hedging') = ?1
             ORDER BY sequence DESC LIMIT ?2",
        )
        .map_err(storage_error)?;
    let intents = statement
        .query_map(params![hedging, limit], decode_row)
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    let mut latest = connection
        .prepare(
            "SELECT sequence, payload_json FROM ledger_events
             WHERE kind = 'order_state' AND venue = ?1 AND account_id = ?2
               AND (client_order_id = ?3 OR order_id = (
                   SELECT order_id FROM ledger_events
                   WHERE kind = 'exchange_acknowledgement' AND venue = ?1 AND account_id = ?2
                     AND client_order_id = ?3 AND market_type = ?4 AND instrument = ?5
               ))
             ORDER BY sequence DESC LIMIT 1",
        )
        .map_err(storage_error)?;
    intents
        .into_iter()
        .map(|intent| {
            let LedgerFact::OrderIntent(fact) = &intent.event.fact else {
                return Ok(OwnedOrderRecord {
                    intent,
                    latest_state: None,
                });
            };
            let state = latest
                .query_map(
                    params![
                        fact.account.venue.as_str(),
                        &fact.account.account_id,
                        fact.client_order_id.as_str(),
                        fact.market_type.as_str(),
                        &fact.instrument
                    ],
                    decode_row,
                )
                .map_err(storage_error)?
                .next()
                .transpose()
                .map_err(storage_error)?
                .and_then(|row| match row.event.fact {
                    LedgerFact::OrderState(state) => Some(state),
                    _ => None,
                });
            Ok(OwnedOrderRecord {
                intent,
                latest_state: state,
            })
        })
        .collect()
}

fn load_events<P>(
    connection: &Connection,
    predicate: &str,
    parameters: P,
) -> Result<Vec<PersistedLedgerEvent>, PersistenceError>
where
    P: rusqlite::Params,
{
    let sql = format!(
        "SELECT sequence, payload_json FROM ledger_events WHERE {predicate} ORDER BY sequence ASC"
    );
    let mut statement = connection.prepare(&sql).map_err(storage_error)?;
    let rows = statement
        .query_map(parameters, decode_row)
        .map_err(storage_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
}

fn decode_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PersistedLedgerEvent> {
    let sequence = row.get::<_, i64>(0)?;
    let payload = row.get::<_, String>(1)?;
    let event = serde_json::from_str::<LedgerEvent>(&payload).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let sequence = u64::try_from(sequence).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Integer,
            Box::new(error),
        )
    })?;
    Ok(PersistedLedgerEvent { sequence, event })
}

fn recover(
    connection: &Connection,
    account: AccountScope,
) -> Result<RestartRecovery, PersistenceError> {
    let through_sequence = connection
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM ledger_events WHERE venue = ?1 AND account_id = ?2",
            params![account.venue.as_str(), account.account_id],
            |row| row.get::<_, i64>(0),
        )
        .map_err(storage_error)
        .and_then(|value| {
            u64::try_from(value)
                .map_err(|_| PersistenceError::CorruptData("negative SQLite sequence".into()))
        })?;

    let order_events = load_events(
        connection,
        "venue = ?1 AND account_id = ?2 AND kind IN (
            'order_intent', 'order_request', 'exchange_acknowledgement', 'order_state'
        )",
        params![account.venue.as_str(), account.account_id],
    )?;
    let mut orders: BTreeMap<String, RecoveredOrder> = BTreeMap::new();
    for event in order_events {
        let Some(client_order_id) = event.event.fact.client_order_id().map(str::to_owned) else {
            return Err(PersistenceError::CorruptData(format!(
                "order event {} has no client order id",
                event.event.event_id
            )));
        };
        let recovered = orders
            .entry(client_order_id.clone())
            .or_insert_with(|| RecoveredOrder {
                client_order_id,
                venue_order_id: None,
                latest_state: None,
                events: Vec::new(),
            });
        if let Some(order_id) = event.event.fact.venue_order_id() {
            recovered.venue_order_id = Some(order_id.to_owned());
        }
        if let LedgerFact::OrderState(value) = &event.event.fact {
            recovered.latest_state = Some(value.clone());
        }
        recovered.events.push(event);
    }
    let unresolved_orders = orders
        .into_values()
        .filter(|order| {
            order
                .latest_state
                .as_ref()
                .is_none_or(|state| !state.status.is_terminal())
        })
        .collect();

    let position_events = load_events(
        connection,
        "venue = ?1 AND account_id = ?2 AND kind = 'position_snapshot'",
        params![account.venue.as_str(), account.account_id],
    )?;
    let mut latest: HashMap<String, (u64, AccountPosition)> = HashMap::new();
    for event in position_events {
        let LedgerFact::PositionSnapshot(position) = event.event.fact else {
            continue;
        };
        let key = serde_json::to_string(&position.key)
            .map_err(|error| PersistenceError::CorruptData(error.to_string()))?;
        let replace = latest
            .get(&key)
            .is_none_or(|(sequence, _)| event.sequence > *sequence);
        if replace {
            latest.insert(key, (event.sequence, position));
        }
    }
    let mut latest_positions: Vec<_> = latest.into_values().map(|(_, value)| value).collect();
    latest_positions.sort_by(|left, right| {
        left.key
            .market_type
            .as_str()
            .cmp(right.key.market_type.as_str())
            .then_with(|| left.key.instrument.cmp(&right.key.instrument))
            .then_with(|| format!("{:?}", left.key.side).cmp(&format!("{:?}", right.key.side)))
    });

    Ok(RestartRecovery {
        account,
        through_sequence,
        unresolved_orders,
        latest_positions,
    })
}

fn validate_audit_identity(
    account: &AccountScope,
    identity: &str,
    kind: &str,
) -> Result<(), PersistenceError> {
    if account.account_id.trim().is_empty() || identity.trim().is_empty() {
        return Err(PersistenceError::InvalidRequest(format!(
            "{kind} audit requires non-empty account and identity"
        )));
    }
    Ok(())
}

fn is_constraint(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == ErrorCode::ConstraintViolation
    )
}

fn storage_error(error: impl std::fmt::Display) -> PersistenceError {
    PersistenceError::Storage(error.to_string())
}

fn persistence_to_control_error(error: PersistenceError) -> ControlStateError {
    match error {
        PersistenceError::InvalidRequest(message) => ControlStateError::InvalidRequest(message),
        PersistenceError::Conflict(message) => ControlStateError::Conflict(message),
        PersistenceError::Storage(message) => ControlStateError::Storage(message),
        PersistenceError::CorruptData(message) => ControlStateError::CorruptData(message),
    }
}

fn persistence_to_episode_error(error: PersistenceError) -> EpisodeStateError {
    match error {
        PersistenceError::InvalidRequest(message) => EpisodeStateError::InvalidRequest(message),
        PersistenceError::Conflict(message) => EpisodeStateError::Conflict(message),
        PersistenceError::Storage(message) => EpisodeStateError::Storage(message),
        PersistenceError::CorruptData(message) => EpisodeStateError::CorruptData(message),
    }
}

fn persistence_to_operator_error(error: PersistenceError) -> OperatorStateError {
    match error {
        PersistenceError::InvalidRequest(message) => OperatorStateError::InvalidRequest(message),
        PersistenceError::Conflict(message) => OperatorStateError::Conflict(message),
        PersistenceError::Storage(message) => OperatorStateError::Storage(message),
        PersistenceError::CorruptData(message) => OperatorStateError::CorruptData(message),
    }
}

fn persistence_to_pair_catalog_error(error: PersistenceError) -> PairCatalogStateError {
    match error {
        PersistenceError::Storage(message) | PersistenceError::Conflict(message) => {
            PairCatalogStateError::Storage(message)
        }
        PersistenceError::CorruptData(message) => PairCatalogStateError::CorruptData(message),
        PersistenceError::InvalidRequest(message) => PairCatalogStateError::InvalidRequest(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountFact, AccountOrderCause, AccountPosition, Adjustment, BalanceAdjustmentFact,
        BorrowRepayAction, BorrowRepayFact, ClientOrderId, CoinNameMapping, Episode, EpisodeFill,
        EpisodeFunding, EpisodeLeg, EpisodeStatus, ExchangeAcknowledgementFact,
        ExecutionHistoryPage, ExecutionHistoryQuery, FeeFact, ForcedHedgingReduction,
        FundingPayment, Hedging, HedgingExecutionSettings, HedgingLeg,
        HedgingNotionalExecutionSettings, HedgingRecord, HedgingStatus, HedgingTargetUpdate,
        HedgingUpdate, HistoryWindow, InterestFact, LedgerFact, LiquidityRole, MANUAL_STRATEGY_ID,
        MarketType, Notification, NotificationConfig, NotificationUpdate, OrderAcknowledgement,
        OrderIntentFact, OrderOwnership, OrderSide, OrderStateFact, OrderStatus,
        PairDefinitionKind, PairDefinitionLeg, PairMarketKind, PairTargetDirection,
        PersistedPairTarget, PositionKey, PositionLadder, PositionLadderStep, PositionSide,
        SPREAD_THRESHOLD_POSITION_STRATEGY_ID, StoredHedging, SubmitOrder, TimeInForce, TradeFill,
        Venue, manual_strategy,
    };
    use arb_engine_core::{LedgerService, StrategyPositions};
    use arb_ports::{
        AccountDataError, DuplicateReason, ExecutionHistoryPort, ExecutionHistoryResolverPort,
    };
    use rust_decimal::Decimal;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DATABASE: AtomicU64 = AtomicU64::new(1);

    struct TestDatabase {
        path: PathBuf,
    }

    impl TestDatabase {
        fn new() -> Self {
            let id = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "arbitern-ledger-{}-{id}.sqlite3",
                std::process::id()
            ));
            Self { path }
        }

        fn adapter(&self) -> SqlitePersistenceAdapter {
            SqlitePersistenceAdapter::open(&self.path).unwrap()
        }
    }

    impl Drop for TestDatabase {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", self.path.display()));
            }
        }
    }

    fn account() -> AccountScope {
        AccountScope {
            venue: Venue::Binance,
            account_id: "main".into(),
        }
    }

    fn coin_name_mapping(
        id: &str,
        venue: Venue,
        kind: PairMarketKind,
        original_name: &str,
        unified_name: &str,
    ) -> CoinNameMapping {
        CoinNameMapping {
            id: id.into(),
            venue,
            kind,
            original_name: original_name.into(),
            unified_name: unified_name.into(),
        }
    }

    fn order() -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::new(2, 0),
            limit_price: Decimal::new(100, 0),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("client-1").unwrap(),
        }
    }

    fn event(event_id: &str, occurred_at_ns: i64, fact: LedgerFact) -> LedgerEvent {
        LedgerEvent {
            event_id: event_id.into(),
            occurred_at_ns,
            recorded_at_ns: occurred_at_ns + 1,
            source: "test".into(),
            fact,
        }
    }

    fn acknowledgement_fact() -> LedgerFact {
        LedgerFact::ExchangeAcknowledgement(ExchangeAcknowledgementFact {
            account: account(),
            acknowledgement: OrderAcknowledgement {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                venue_order_id: "order-1".into(),
                client_order_id: ClientOrderId::new("client-1").unwrap(),
                immediately_filled: Decimal::ZERO,
            },
        })
    }

    fn order_state(status: OrderStatus) -> LedgerFact {
        LedgerFact::OrderState(OrderStateFact {
            account: account(),
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("order-1".into()),
            client_order_id: Some("client-1".into()),
            status,
            requested_quantity: Decimal::new(2, 0),
            filled_quantity: if status == OrderStatus::Filled {
                Decimal::new(2, 0)
            } else {
                Decimal::ZERO
            },
            average_fill_price: None,
            cause: None,
            reason: None,
            source_version: None,
        })
    }

    fn fill(price: i64) -> TradeFill {
        TradeFill {
            account: account(),
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            fill_id: "fill-1".into(),
            venue_order_id: "order-1".into(),
            client_order_id: Some("client-1".into()),
            signed_quantity: Decimal::ONE,
            price: Decimal::new(price, 0),
            fee_asset: Some("USDT".into()),
            fee: Some(Decimal::new(-1, 1)),
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::Regular,
            timestamp_ns: 50,
            source: "test fill".into(),
        }
    }

    fn position(quantity: i64, observed_at_ns: i64) -> AccountPosition {
        AccountPosition {
            risk_metrics: Vec::new(),
            net_side: None,
            key: PositionKey {
                account: account(),
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                side: PositionSide::OneWay,
            },
            quantity: Decimal::new(quantity, 0),
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: None,
            observed_at_ns,
            source: "test snapshot".into(),
        }
    }

    fn hedging_record(id: &str, status: HedgingStatus) -> HedgingRecord {
        HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: id.into(),
                    long: HedgingLeg {
                        venue: Venue::Okx,
                        market_type: MarketType::Swap,
                        instrument: "BTC-USDT-SWAP".into(),
                        account_id: "okx-main".into(),
                    },
                    short: HedgingLeg {
                        venue: Venue::Binance,
                        market_type: MarketType::UsdmFutures,
                        instrument: "BTCUSDT".into(),
                        account_id: "binance-main".into(),
                    },
                    scale: Decimal::ONE,
                    quantity: Decimal::ZERO,
                    status,
                    strategy: MANUAL_STRATEGY_ID.into(),
                    params: vec![Some(Decimal::from(100_u32))],
                    position_ladder: None,
                    created_at_ns: 1,
                },
                display_name: id.into(),
                keyword: "btc|btc-usdt-swap|btcusdt".into(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings::default(),
        }
    }

    #[tokio::test]
    async fn astro_global_settings_funding_snapshot_and_pause_survive_reopen() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let record = hedging_record("astro-global", HedgingStatus::Running);
        adapter.insert_hedging(record).await.unwrap();
        let settings = arb_domain::AstroGlobalSettings {
            max_hold: Decimal::from(1234),
            mmr_force_reduce: Decimal::from(90),
            ..Default::default()
        };
        adapter.save_astro_settings(settings).await.unwrap();
        let snapshot = arb_domain::AstroFundingSnapshot {
            timestamp_ns: 123,
            cards: Vec::new(),
        };
        adapter
            .save_astro_funding_snapshot(Some(snapshot.clone()))
            .await
            .unwrap();
        adapter.pause_astro_card("astro-global").await.unwrap();
        let reopened = database.adapter();
        assert_eq!(
            reopened.load_astro_settings().await.unwrap(),
            Some(settings)
        );
        assert_eq!(
            reopened.load_astro_funding_snapshot().await.unwrap(),
            Some(snapshot)
        );
        assert_eq!(
            reopened
                .load_hedging("astro-global")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::Disabled
        );
        reopened.save_astro_funding_snapshot(None).await.unwrap();
        assert!(
            reopened
                .load_astro_funding_snapshot()
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn astro_checkpoint_adjustment_and_manual_profit_survive_reopen() {
        use arb_domain::{AstroCardCheckpoint, AstroProfit, AstroScheduledAdjustment};
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut record = hedging_record("astro-controls", HedgingStatus::Disabled);
        record.execution.card_options.adjustment = Some(AstroScheduledAdjustment {
            at_ms: 100,
            max_order_notional: Some(Decimal::from(120)),
            ..Default::default()
        });
        adapter.insert_hedging(record).await.unwrap();
        let cache = AstroCardCheckpoint {
            single_leg: true,
            disable_open: true,
            position_rate: Some(Decimal::TWO),
            ..AstroCardCheckpoint::default()
        };
        adapter
            .save_astro_checkpoint("astro-controls", cache)
            .await
            .unwrap();
        adapter
            .apply_astro_adjustment("astro-controls", 99)
            .await
            .unwrap();
        assert_eq!(
            adapter
                .load_hedging("astro-controls")
                .await
                .unwrap()
                .unwrap()
                .execution
                .max_order_notional,
            Decimal::from(100)
        );
        adapter
            .apply_astro_adjustment("astro-controls", 100)
            .await
            .unwrap();
        adapter
            .apply_astro_adjustment("astro-controls", 100)
            .await
            .unwrap();
        let profit = AstroProfit {
            id: "manual-1".into(),
            hedging: "astro-controls".into(),
            amount: Decimal::new(-125, 2),
            remark: "correction".into(),
            created_at_ms: 110,
            kind: arb_domain::AstroProfitKind::MANUAL,
            start_ts_ms: None,
            manual: true,
        };
        adapter.insert_astro_profit(profit.clone()).await.unwrap();
        adapter.insert_astro_profit(profit.clone()).await.unwrap();
        drop(adapter);
        let adapter = database.adapter();
        assert_eq!(
            adapter
                .load_astro_checkpoint("astro-controls")
                .await
                .unwrap(),
            Some(cache)
        );
        let record = adapter
            .load_hedging("astro-controls")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.execution.max_order_notional, Decimal::from(120));
        assert!(record.execution.card_options.adjustment.unwrap().done);
        assert_eq!(
            adapter.list_astro_profits("astro-controls").await.unwrap(),
            vec![profit]
        );
        adapter
            .delete_astro_profit("other-card", "manual-1")
            .await
            .unwrap();
        assert_eq!(
            adapter
                .list_astro_profits("astro-controls")
                .await
                .unwrap()
                .len(),
            1
        );
        adapter
            .delete_astro_profit("astro-controls", "manual-1")
            .await
            .unwrap();
        assert!(
            adapter
                .list_astro_profits("astro-controls")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn persists_coin_name_mappings_with_scoped_uniqueness() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let first = coin_name_mapping(
            "skhynix-hyper",
            Venue::Hyperliquid,
            PairMarketKind::Contract,
            "SKHX",
            "SKHYNIX",
        );
        adapter
            .insert_coin_name_mapping(first.clone())
            .await
            .unwrap();
        drop(adapter);
        let adapter = database.adapter();
        assert_eq!(
            adapter.list_coin_name_mappings().await.unwrap(),
            vec![first.clone()]
        );

        let duplicate_source = coin_name_mapping(
            "skhynix-hyper-duplicate-source",
            Venue::Hyperliquid,
            PairMarketKind::Contract,
            "skhx",
            "SKHYNIX2",
        );
        assert!(matches!(
            adapter.insert_coin_name_mapping(duplicate_source).await,
            Err(ControlStateError::Conflict(_))
        ));

        let duplicate_unified = coin_name_mapping(
            "skhynix-hyper-duplicate-unified",
            Venue::Hyperliquid,
            PairMarketKind::Contract,
            "OTHER",
            "SKHYNIX",
        );
        assert!(matches!(
            adapter.insert_coin_name_mapping(duplicate_unified).await,
            Err(ControlStateError::Conflict(_))
        ));

        adapter
            .insert_coin_name_mapping(coin_name_mapping(
                "skhynix-binance",
                Venue::Binance,
                PairMarketKind::Contract,
                "SKHX",
                "SKHYNIX",
            ))
            .await
            .unwrap();
        adapter
            .insert_coin_name_mapping(coin_name_mapping(
                "skhynix-hyper-spot",
                Venue::Hyperliquid,
                PairMarketKind::Spot,
                "SKHX",
                "SKHYNIX",
            ))
            .await
            .unwrap();

        for invalid in [
            coin_name_mapping(
                "invalid-kind",
                Venue::Hyperliquid,
                PairMarketKind::Margin,
                "SKHX",
                "SKHYNIX",
            ),
            coin_name_mapping(
                "invalid-original",
                Venue::Hyperliquid,
                PairMarketKind::Contract,
                "SK HX",
                "SKHYNIX2",
            ),
            coin_name_mapping(
                "invalid-unified",
                Venue::Hyperliquid,
                PairMarketKind::Contract,
                "OTHER2",
                "skhynix",
            ),
        ] {
            assert!(matches!(
                adapter.insert_coin_name_mapping(invalid).await,
                Err(ControlStateError::InvalidRequest(_))
            ));
        }

        adapter
            .delete_coin_name_mapping("skhynix-hyper")
            .await
            .unwrap();
        assert_eq!(adapter.list_coin_name_mappings().await.unwrap().len(), 2);
        assert!(matches!(
            adapter.delete_coin_name_mapping("skhynix-hyper").await,
            Err(ControlStateError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn hedging_orders_return_owned_intents_with_latest_state() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let leg = |instrument: &str| HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: instrument.into(),
            account_id: account().account_id,
        };
        let intent = |hedging: &str, client: &str| {
            LedgerFact::OrderIntent(OrderIntentFact {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                account: account(),
                intent_id: client.into(),
                strategy_id: None,
                ownership: Some(OrderOwnership {
                    transfer: None,
                    hedging: hedging.into(),
                    long: leg("ETHUSDT"),
                    short: leg("BTCUSDT"),
                    leg: EpisodeLeg::Short,
                    opening: true,
                    scale: Decimal::ONE,
                    base_asset: "BTC".into(),
                }),
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                side: OrderSide::Sell,
                position_side: PositionSide::OneWay,
                quantity: Decimal::new(2, 0),
                limit_price: Decimal::new(100, 0),
                time_in_force: TimeInForce::Ioc,
                reduce_only: false,
                client_order_id: ClientOrderId::new(client).unwrap(),
            })
        };
        adapter
            .append_batch(vec![
                event("intent-1", 1, intent("card-a", "client-1")),
                event("intent-other", 2, intent("card-b", "client-2")),
                event("open", 3, order_state(OrderStatus::Open)),
                event("filled", 4, order_state(OrderStatus::Filled)),
            ])
            .await
            .unwrap();

        let orders = adapter.hedging_orders("card-a", 10).await.unwrap();
        assert_eq!(
            orders.len(),
            1,
            "only intents owned by the requested card are returned"
        );
        assert_eq!(
            orders[0].latest_state.as_ref().map(|state| state.status),
            Some(OrderStatus::Filled),
            "the newest state for the same client order id wins"
        );
        assert!(
            adapter.hedging_orders("card-b", 10).await.unwrap()[0]
                .latest_state
                .is_none()
        );
        assert!(adapter.hedging_orders("", 10).await.is_err());

        // Hyperliquid 回报只带 cloid 哈希：经同产品 ACK 的原生订单号仍应找到状态。
        let LedgerFact::ExchangeAcknowledgement(mut ack) = acknowledgement_fact() else {
            unreachable!()
        };
        ack.acknowledgement.venue_order_id = "order-2".into();
        ack.acknowledgement.client_order_id = ClientOrderId::new("client-2").unwrap();
        let LedgerFact::OrderState(mut rewritten) = order_state(OrderStatus::Filled) else {
            unreachable!()
        };
        rewritten.venue_order_id = Some("order-2".into());
        rewritten.client_order_id = Some("0xhashed".into());
        adapter
            .append_batch(vec![
                event("ack-2", 5, LedgerFact::ExchangeAcknowledgement(ack)),
                event("filled-2", 6, LedgerFact::OrderState(rewritten)),
            ])
            .await
            .unwrap();
        let state = adapter.hedging_orders("card-b", 10).await.unwrap()[0]
            .latest_state
            .clone()
            .expect("state linked through the acknowledged venue order id");
        assert_eq!(state.status, OrderStatus::Filled);
        assert_eq!(state.venue_order_id.as_deref(), Some("order-2"));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn round_trips_every_fact_kind_in_sequence_order() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let facts = vec![
            LedgerFact::OrderIntent(OrderIntentFact {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                account: account(),
                intent_id: "intent-1".into(),
                strategy_id: Some("carry".into()),
                ownership: None,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                side: OrderSide::Buy,
                position_side: PositionSide::OneWay,
                quantity: Decimal::ONE,
                limit_price: Decimal::new(100, 0),
                time_in_force: TimeInForce::Ioc,
                reduce_only: false,
                client_order_id: ClientOrderId::new("client-1").unwrap(),
            }),
            LedgerFact::OrderRequest(arb_domain::OrderRequestFact {
                account: account(),
                request_id: "request-1".into(),
                attempt: 1,
                order: order(),
            }),
            acknowledgement_fact(),
            order_state(OrderStatus::Open),
            LedgerFact::Fill(fill(100)),
            LedgerFact::Fee(FeeFact {
                account: account(),
                fee_id: "fee-1".into(),
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                venue_order_id: Some("order-1".into()),
                fill_id: Some("fill-1".into()),
                asset: "USDT".into(),
                amount: Decimal::new(-1, 1),
            }),
            LedgerFact::Funding(arb_domain::FundingPayment {
                account: account(),
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                payment_id: "funding-1".into(),
                asset: "USDT".into(),
                amount: Decimal::new(2, 1),
                timestamp_ns: 60,
                source: "test funding".into(),
            }),
            LedgerFact::BorrowRepay(BorrowRepayFact {
                account: account(),
                transaction_id: "borrow-1".into(),
                market_type: MarketType::CrossMargin,
                asset: "BTC".into(),
                action: BorrowRepayAction::Borrow,
                amount: Decimal::ONE,
            }),
            LedgerFact::Interest(InterestFact {
                account: account(),
                interest_id: "interest-1".into(),
                market_type: MarketType::CrossMargin,
                asset: "BTC".into(),
                amount: Decimal::new(-1, 3),
            }),
            LedgerFact::BalanceAdjustment(BalanceAdjustmentFact {
                account: account(),
                adjustment_id: "adjustment-1".into(),
                market_type: MarketType::Spot,
                asset: "USDT".into(),
                amount: Decimal::new(5, 0),
                reason: "manual correction".into(),
            }),
            LedgerFact::PositionSnapshot(position(2, 70)),
        ];
        let events: Vec<_> = facts
            .into_iter()
            .enumerate()
            .map(|(index, fact)| {
                event(
                    &format!("event-{index}"),
                    10 + i64::try_from(index).unwrap(),
                    fact,
                )
            })
            .collect();
        let outcomes = adapter.append_batch(events).await.unwrap();
        assert_eq!(outcomes.len(), 11);
        assert!(
            outcomes
                .iter()
                .all(|outcome| matches!(outcome, AppendOutcome::Inserted { .. }))
        );

        let replayed = adapter
            .replay(&LedgerReplayQuery {
                account: account(),
                window: HistoryWindow {
                    start_ns: 0,
                    end_ns: 100,
                },
                kinds: Vec::new(),
                after_sequence: None,
                limit: 100,
            })
            .await
            .unwrap();
        assert_eq!(replayed.len(), 11);
        assert!(
            replayed
                .windows(2)
                .all(|pair| pair[0].sequence < pair[1].sequence)
        );
    }

    #[tokio::test]
    async fn natural_order_and_fill_keys_deduplicate_and_reject_conflicts() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        adapter
            .append(event("ack-1", 10, acknowledgement_fact()))
            .await
            .unwrap();
        assert!(matches!(
            adapter
                .append(event("ack-2", 11, acknowledgement_fact()))
                .await
                .unwrap(),
            AppendOutcome::Duplicate {
                reason: DuplicateReason::VenueOrderId,
                ..
            }
        ));
        let mut conflicting_ack = acknowledgement_fact();
        let LedgerFact::ExchangeAcknowledgement(value) = &mut conflicting_ack else {
            unreachable!()
        };
        value.acknowledgement.immediately_filled = Decimal::ONE;
        assert!(matches!(
            adapter.append(event("ack-3", 12, conflicting_ack)).await,
            Err(PersistenceError::Conflict(_))
        ));

        adapter
            .append(event("fill-1", 20, LedgerFact::Fill(fill(100))))
            .await
            .unwrap();
        assert!(matches!(
            adapter
                .append(event("fill-2", 21, LedgerFact::Fill(fill(100))))
                .await
                .unwrap(),
            AppendOutcome::Duplicate {
                reason: DuplicateReason::VenueFillId,
                ..
            }
        ));
        let mut history_fill = fill(100);
        history_fill.source = "REST history".into();
        assert!(matches!(
            adapter
                .append(event("fill-4", 23, LedgerFact::Fill(history_fill)))
                .await
                .unwrap(),
            AppendOutcome::Duplicate {
                reason: DuplicateReason::VenueFillId,
                ..
            }
        ));
        assert!(matches!(
            adapter
                .append(event("fill-3", 22, LedgerFact::Fill(fill(101))))
                .await,
            Err(PersistenceError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn acknowledgement_identity_is_scoped_by_venue_account_product_and_order() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let base = acknowledgement_fact();
        adapter
            .append(event("ack-scope-base", 10, base.clone()))
            .await
            .unwrap();

        let mut different_product = base.clone();
        let LedgerFact::ExchangeAcknowledgement(value) = &mut different_product else {
            unreachable!();
        };
        value.acknowledgement.market_type = MarketType::Spot;
        adapter
            .append(event("ack-scope-spot", 11, different_product))
            .await
            .unwrap();

        let mut different_instrument = base.clone();
        let LedgerFact::ExchangeAcknowledgement(value) = &mut different_instrument else {
            unreachable!();
        };
        value.acknowledgement.instrument = "ETHUSDT".into();
        adapter
            .append(event("ack-scope-eth", 12, different_instrument))
            .await
            .unwrap();

        let mut different_account = base.clone();
        let LedgerFact::ExchangeAcknowledgement(value) = &mut different_account else {
            unreachable!();
        };
        value.account.account_id = "other".into();
        adapter
            .append(event("ack-scope-account", 13, different_account))
            .await
            .unwrap();

        let mut different_venue = base.clone();
        let LedgerFact::ExchangeAcknowledgement(value) = &mut different_venue else {
            unreachable!();
        };
        value.account.venue = Venue::Okx;
        value.acknowledgement.venue = Venue::Okx;
        adapter
            .append(event("ack-scope-venue", 14, different_venue))
            .await
            .unwrap();

        assert!(matches!(
            adapter
                .append(event("ack-scope-repeat", 15, base.clone()))
                .await
                .unwrap(),
            AppendOutcome::Duplicate {
                reason: DuplicateReason::VenueOrderId,
                ..
            }
        ));

        let mut conflicting = base;
        let LedgerFact::ExchangeAcknowledgement(value) = &mut conflicting else {
            unreachable!();
        };
        value.acknowledgement.immediately_filled = Decimal::ONE;
        assert!(matches!(
            adapter
                .append(event("ack-scope-conflict", 16, conflicting))
                .await,
            Err(PersistenceError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn fill_history_without_liquidity_deduplicates_but_conflicting_facts_do_not() {
        use arb_domain::LiquidityRole;

        for (stored_role, incoming_role) in [
            (LiquidityRole::Taker, LiquidityRole::Unknown),
            (LiquidityRole::Unknown, LiquidityRole::Maker),
        ] {
            let database = TestDatabase::new();
            let adapter = database.adapter();
            let mut stored = fill(100);
            stored.liquidity = stored_role;
            adapter
                .append(event("fill-role", 100, LedgerFact::Fill(stored.clone())))
                .await
                .unwrap();
            let mut history = stored.clone();
            history.liquidity = incoming_role;
            history.source = "REST history".into();
            for id in ["fill-role", "history-role"] {
                assert!(matches!(
                    adapter
                        .append(event(id, 100, LedgerFact::Fill(history.clone())))
                        .await
                        .unwrap(),
                    AppendOutcome::Duplicate { .. }
                ));
            }
            history.price += Decimal::ONE;
            assert!(matches!(
                adapter
                    .append(event("fill-role", 100, LedgerFact::Fill(history)))
                    .await,
                Err(PersistenceError::Conflict(_))
            ));
        }
        let mut maker = fill(100);
        maker.liquidity = LiquidityRole::Maker;
        let mut taker = maker.clone();
        taker.liquidity = LiquidityRole::Taker;
        assert!(!fills_equivalent(&maker, &taker));
        taker.liquidity = LiquidityRole::Unknown;
        taker.fee = Some(Decimal::new(-99, 2));
        assert!(!fills_equivalent(&maker, &taker));
    }

    #[tokio::test]
    async fn fill_fee_deduplication_tolerates_private_and_history_event_time_skew() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let fee = FeeFact {
            account: account(),
            fee_id: "fill:fill-1:USDT".into(),
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("order-1".into()),
            fill_id: Some("fill-1".into()),
            asset: "USDT".into(),
            amount: Decimal::new(-1, 1),
        };
        adapter
            .append(event("fee-1", 1_000_000_000, LedgerFact::Fee(fee.clone())))
            .await
            .unwrap();

        assert!(matches!(
            adapter
                .append(event("fee-1", 1_500_000_000, LedgerFact::Fee(fee.clone())))
                .await
                .unwrap(),
            AppendOutcome::Duplicate {
                reason: DuplicateReason::EventId,
                ..
            }
        ));

        let mut conflicting = fee;
        conflicting.amount = Decimal::new(-2, 1);
        assert!(matches!(
            adapter
                .append(event("fee-1", 1_500_000_000, LedgerFact::Fee(conflicting)))
                .await,
            Err(PersistenceError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn reopens_for_recovery_and_audits_orders_and_fills() {
        let database = TestDatabase::new();
        {
            let adapter = database.adapter();
            adapter
                .append_batch(vec![
                    event(
                        "intent",
                        1,
                        LedgerFact::OrderIntent(OrderIntentFact {
                            order_type: arb_domain::OrderType::Limit,
                            quote_quantity: None,
                            account: account(),
                            intent_id: "intent-1".into(),
                            strategy_id: Some("carry".into()),
                            ownership: None,
                            market_type: MarketType::UsdmFutures,
                            instrument: "BTCUSDT".into(),
                            side: OrderSide::Buy,
                            position_side: PositionSide::OneWay,
                            quantity: Decimal::ONE,
                            limit_price: Decimal::new(100, 0),
                            time_in_force: TimeInForce::Ioc,
                            reduce_only: false,
                            client_order_id: ClientOrderId::new("client-1").unwrap(),
                        }),
                    ),
                    event(
                        "request",
                        2,
                        LedgerFact::OrderRequest(arb_domain::OrderRequestFact {
                            account: account(),
                            request_id: "request-1".into(),
                            attempt: 1,
                            order: order(),
                        }),
                    ),
                    event("ack", 10, acknowledgement_fact()),
                    event("open", 20, order_state(OrderStatus::Open)),
                    event("fill", 30, LedgerFact::Fill(fill(100))),
                    event(
                        "fee",
                        31,
                        LedgerFact::Fee(FeeFact {
                            account: account(),
                            fee_id: "fee-1".into(),
                            market_type: MarketType::UsdmFutures,
                            instrument: "BTCUSDT".into(),
                            venue_order_id: Some("order-1".into()),
                            fill_id: Some("fill-1".into()),
                            asset: "USDT".into(),
                            amount: Decimal::new(-1, 1),
                        }),
                    ),
                    event(
                        "position",
                        40,
                        LedgerFact::PositionSnapshot(position(2, 40)),
                    ),
                ])
                .await
                .unwrap();
        }

        let reopened = database.adapter();
        let recovery = reopened.recover_account(&account()).await.unwrap();
        assert_eq!(recovery.unresolved_orders.len(), 1);
        assert_eq!(recovery.latest_positions[0].quantity, Decimal::new(2, 0));

        let order_audit = reopened.audit_order(&account(), "order-1").await.unwrap();
        assert_eq!(order_audit.events.len(), 6);
        let client_audit = reopened.audit_order(&account(), "client-1").await.unwrap();
        assert_eq!(client_audit.events.len(), 6);
        let fill_audit = reopened.audit_fill(&account(), "fill-1").await.unwrap();
        assert_eq!(fill_audit.events.len(), 2);

        reopened
            .append(event("filled", 50, order_state(OrderStatus::Filled)))
            .await
            .unwrap();
        assert!(
            reopened
                .recover_account(&account())
                .await
                .unwrap()
                .unresolved_orders
                .is_empty()
        );
    }

    #[test]
    fn database_triggers_reject_update_and_delete() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut connection = adapter.open_connection().unwrap();
        let transaction = connection.transaction().unwrap();
        insert_event(&transaction, &event("ack", 10, acknowledgement_fact())).unwrap();
        transaction.commit().unwrap();
        assert!(
            connection
                .execute(
                    "UPDATE ledger_events SET source = 'changed' WHERE event_id = 'ack'",
                    [],
                )
                .is_err()
        );
        assert!(
            connection
                .execute("DELETE FROM ledger_events WHERE event_id = 'ack'", [])
                .is_err()
        );
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn reset_trading_state_clears_runtime_rows_and_preserves_configuration() {
        let database = TestDatabase::new();
        let adapter = database.adapter();

        let mut hedging = hedging_record("reset-hedging", HedgingStatus::Running);
        hedging.state.hedging.quantity = Decimal::new(3, 0);
        hedging.execution.long_slippage_ticks = 7;
        adapter.insert_hedging(hedging.clone()).await.unwrap();
        assert!(
            adapter
                .write_hedging_target(HedgingTargetUpdate {
                    hedging: hedging.state.hedging.id.clone(),
                    expected_strategy: MANUAL_STRATEGY_ID.into(),
                    written_notional: Decimal::new(300, 0),
                    quantity: Decimal::new(3, 0),
                    adjustment: Adjustment {
                        id: "reset-adjustment".into(),
                        hedging: hedging.state.hedging.id.clone(),
                        strategy: Some(MANUAL_STRATEGY_ID.into()),
                        expression: "#0".into(),
                        notional: Decimal::new(300, 0),
                        quantity: Decimal::new(3, 0),
                        timestamp_ns: 20,
                    },
                })
                .await
                .unwrap()
        );
        assert!(
            adapter
                .apply_forced_hedging_reduction(ForcedHedgingReduction {
                    event_id: "reset-forced-reduction".into(),
                    hedging: hedging.state.hedging.id.clone(),
                    target_quantity: Decimal::new(3, 0),
                    quantity: Decimal::ONE,
                    timestamp_ns: 30,
                })
                .await
                .unwrap()
                .is_some()
        );

        adapter
            .append(event("reset-ack", 10, acknowledgement_fact()))
            .await
            .unwrap();
        adapter
            .append(event("reset-fill", 11, LedgerFact::Fill(fill(100))))
            .await
            .unwrap();

        let seed = episode_seed("reset-episode", &hedging.state.hedging.id);
        adapter
            .record_episode_fill(
                seed,
                episode_fill(
                    "reset-episode-fill",
                    "reset-episode",
                    EpisodeLeg::Long,
                    Decimal::ONE,
                ),
            )
            .await
            .unwrap();
        adapter
            .record_episode_funding(EpisodeFunding {
                revision: 0,
                event_id: "reset-episode-funding".into(),
                episode: "reset-episode".into(),
                leg: EpisodeLeg::Long,
                payment_id: "reset-payment".into(),
                asset: "USDT".into(),
                amount: Decimal::new(2, 1),
                amount_quote: Some(Decimal::new(2, 1)),
                timestamp_ns: 1_200,
            })
            .await
            .unwrap();

        let pair_definition = PairDefinition {
            id: "reset-pair".into(),
            kind: PairDefinitionKind::Strategy,
            first: PairDefinitionLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                slippage_ticks: Some(1),
            },
            second: PairDefinitionLeg {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                slippage_ticks: Some(1),
            },
            target_position: Some(Decimal::ONE),
            entry_threshold_bps: Some(Decimal::from(10_u32)),
            exit_threshold_bps: Some(Decimal::ZERO),
            key_spread_threshold_bps: None,
            regression_ratio: None,
            created_at_ns: 1,
        };
        adapter
            .insert_pair_definition(pair_definition)
            .await
            .unwrap();
        adapter
            .upsert_pair_target(PersistedPairTarget {
                definition_id: "reset-pair".into(),
                revision: 1,
                direction: Some(PairTargetDirection::LongFirstShortSecond),
                first_quantity: Decimal::ONE,
                second_quantity: Decimal::ONE,
                updated_at_ns: 2,
            })
            .await
            .unwrap();

        let catalog_entry =
            PairCatalogEntry::new(Venue::Binance, MarketType::Spot, "BTCUSDT", "BTC", "USDT");
        adapter
            .upsert_pair_catalog(vec![catalog_entry.clone()], 100)
            .await
            .unwrap();
        let notification = Notification {
            id: "reset-notification".into(),
            alias: "reset notification".into(),
            config: NotificationConfig::Lark {
                webhook_url: "https://example.invalid/reset".into(),
            },
            cooldown_ms: 1_000,
            disabled: false,
        };
        adapter
            .insert_notification(notification.clone())
            .await
            .unwrap();
        let token = AccessTokenRecord {
            id: "reset-token".into(),
            alias: "reset token".into(),
            token_hash: "b".repeat(64),
            created_at_ns: 1,
            last_used_at_ns: None,
        };
        adapter.insert_access_token(token.clone()).await.unwrap();
        adapter
            .append_logs(vec![NewOperatorLogRecord {
                timestamp: 1,
                level: OperatorLogLevel::Info,
                event: "reset.test".into(),
                trace: Some("reset-trace".into()),
                message: "runtime state".into(),
                data: None,
            }])
            .await
            .unwrap();

        adapter.reset_trading_state().await.unwrap();

        let connection = adapter.open_connection().unwrap();
        for table in [
            "ledger_events",
            "order_identities",
            "fill_identities",
            "adjustments",
            "hedging_forced_reductions",
            "episode_fills",
            "episode_fundings",
            "episodes",
            "pair_targets",
            "logs",
        ] {
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "{table} should be empty after reset");
        }
        let sequence: Option<i64> = connection
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'ledger_events'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(sequence, None);
        for trigger in [
            "ledger_events_immutable_delete",
            "order_identities_immutable_delete",
            "fill_identities_immutable_delete",
            "adjustments_immutable_delete",
            "hedging_forced_reductions_immutable_delete",
        ] {
            let exists: bool = connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name = ?1)",
                    params![trigger],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "{trigger} should be restored");
        }
        drop(connection);

        let restored = adapter
            .load_hedging("reset-hedging")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.state.hedging.status, HedgingStatus::Disabled);
        assert_eq!(restored.state.hedging.quantity, Decimal::ZERO);
        assert_eq!(restored.state.written_notional, None);
        assert_eq!(restored.execution, hedging.execution);
        assert!(
            adapter
                .load_strategy(MANUAL_STRATEGY_ID)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            adapter.load_pair_catalog().await.unwrap(),
            vec![catalog_entry]
        );
        assert_eq!(
            adapter.load_notification(&notification.id).await.unwrap(),
            Some(notification)
        );
        assert_eq!(adapter.list_access_tokens().await.unwrap(), vec![token]);

        adapter
            .append(event("reset-after", 100, acknowledgement_fact()))
            .await
            .unwrap();
        let connection = adapter.open_connection().unwrap();
        assert!(connection.execute("DELETE FROM ledger_events", []).is_err());
    }

    #[tokio::test]
    async fn reset_trading_state_rolls_back_when_late_cleanup_fails() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        adapter
            .append(event("rollback-ack", 10, acknowledgement_fact()))
            .await
            .unwrap();
        adapter
            .insert_hedging(hedging_record("rollback-hedging", HedgingStatus::Running))
            .await
            .unwrap();

        let connection = adapter.open_connection().unwrap();
        connection
            .execute(
                "UPDATE hedgings SET payload_json = '{' WHERE id = 'rollback-hedging'",
                [],
            )
            .unwrap();
        drop(connection);

        assert!(adapter.reset_trading_state().await.is_err());

        let connection = adapter.open_connection().unwrap();
        let ledger_rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM ledger_events", [], |row| row.get(0))
            .unwrap();
        assert_eq!(ledger_rows, 1);
        let malformed_payload: String = connection
            .query_row(
                "SELECT payload_json FROM hedgings WHERE id = 'rollback-hedging'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(malformed_payload, "{");
        for trigger in [
            "ledger_events_immutable_delete",
            "order_identities_immutable_delete",
            "fill_identities_immutable_delete",
            "adjustments_immutable_delete",
            "hedging_forced_reductions_immutable_delete",
        ] {
            let exists: bool = connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name = ?1)",
                    params![trigger],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "{trigger} should survive rollback");
        }
    }

    struct History;

    #[async_trait]
    impl ExecutionHistoryPort for History {
        async fn fetch_fills(
            &self,
            query: &ExecutionHistoryQuery,
        ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
            Ok(ExecutionHistoryPage {
                items: vec![fill(100)],
                next_cursor: query.cursor.is_none().then(|| "next".into()),
            })
        }

        async fn fetch_fundings(
            &self,
            _query: &ExecutionHistoryQuery,
        ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
            Ok(ExecutionHistoryPage {
                items: vec![FundingPayment {
                    account: account(),
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                    payment_id: "funding-history-1".into(),
                    asset: "USDT".into(),
                    amount: Decimal::new(3, 1),
                    timestamp_ns: 60,
                    source: "history".into(),
                }],
                next_cursor: None,
            })
        }
    }

    #[tokio::test]
    async fn history_backfill_pages_and_deduplicates_fill_fee_and_funding() {
        let database = TestDatabase::new();
        let persistence: Arc<dyn PersistencePort> = Arc::new(database.adapter());
        let service = LedgerService::new(persistence);
        let report = service
            .backfill_execution_history(
                &History,
                ExecutionHistoryQuery {
                    account: account(),
                    market_type: MarketType::UsdmFutures,
                    instrument: Some("BTCUSDT".into()),
                    window: HistoryWindow {
                        start_ns: 1,
                        end_ns: 100,
                    },
                    cursor: None,
                    limit: 100,
                },
            )
            .await
            .unwrap();
        assert_eq!(report.fill_pages, 2);
        assert_eq!(report.funding_pages, 1);
        assert_eq!(report.fills_seen, 2);
        assert_eq!(report.fundings_seen, 1);
        assert_eq!(report.inserted_events, 3);
        assert_eq!(report.duplicate_events, 2);
    }

    #[derive(Clone, Default)]
    struct DelayedFundingHistory(Arc<tokio::sync::Mutex<Vec<FundingPayment>>>);

    #[async_trait]
    impl ExecutionHistoryResolverPort for DelayedFundingHistory {
        async fn resolve_history(
            &self,
            _: &AccountScope,
            _: MarketType,
        ) -> Option<Arc<dyn ExecutionHistoryPort>> {
            Some(Arc::new(self.clone()))
        }
    }

    #[async_trait]
    impl ExecutionHistoryPort for DelayedFundingHistory {
        async fn fetch_fills(
            &self,
            _: &ExecutionHistoryQuery,
        ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
            panic!("funding reconciliation must not fetch fills")
        }

        async fn fetch_fundings(
            &self,
            query: &ExecutionHistoryQuery,
        ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
            assert!(query.cursor.is_none());
            Ok(ExecutionHistoryPage {
                items: self
                    .0
                    .lock()
                    .await
                    .iter()
                    .filter(|funding| {
                        funding.account == query.account
                            && funding.market_type == query.market_type
                            && Some(funding.instrument.as_str()) == query.instrument.as_deref()
                            && funding.timestamp_ns >= query.window.start_ns
                            && funding.timestamp_ns < query.window.end_ns
                    })
                    .cloned()
                    .collect(),
                next_cursor: None,
            })
        }
    }

    fn owned_intent(
        seed: &Episode,
        hedging: &str,
        episode_leg: EpisodeLeg,
        client_order_id: &str,
        quantity: Decimal,
    ) -> OrderIntentFact {
        let leg = match episode_leg {
            EpisodeLeg::Long => &seed.long,
            EpisodeLeg::Short => &seed.short,
        };
        let side = match episode_leg {
            EpisodeLeg::Long => OrderSide::Buy,
            EpisodeLeg::Short => OrderSide::Sell,
        };
        OrderIntentFact {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            account: AccountScope {
                venue: leg.venue,
                account_id: leg.account_id.clone(),
            },
            intent_id: client_order_id.into(),
            strategy_id: None,
            ownership: Some(OrderOwnership {
                transfer: None,
                hedging: hedging.into(),
                long: seed.long.clone(),
                short: seed.short.clone(),
                leg: episode_leg,
                opening: true,
                scale: Decimal::ONE,
                base_asset: "USDT".into(),
            }),
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            side,
            position_side: match episode_leg {
                EpisodeLeg::Long => PositionSide::Long,
                EpisodeLeg::Short => PositionSide::Short,
            },
            quantity,
            limit_price: Decimal::new(100, 0),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new(client_order_id).unwrap(),
        }
    }

    fn owned_position(
        leg: &HedgingLeg,
        episode_leg: EpisodeLeg,
        quantity: Decimal,
        observed_at_ns: i64,
    ) -> AccountPosition {
        AccountPosition {
            risk_metrics: Vec::new(),
            net_side: None,
            key: PositionKey {
                account: AccountScope {
                    venue: leg.venue,
                    account_id: leg.account_id.clone(),
                },
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                side: match episode_leg {
                    EpisodeLeg::Long => PositionSide::Long,
                    EpisodeLeg::Short => PositionSide::Short,
                },
            },
            quantity,
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: None,
            observed_at_ns,
            source: "test account snapshot".into(),
        }
    }

    async fn persist_owned_order_and_fill(
        ledger: &LedgerService,
        intent: OrderIntentFact,
        fill_id: &str,
        timestamp_ns: i64,
        signed_quantity: Decimal,
    ) {
        let account = intent.account.clone();
        let fill = TradeFill {
            account,
            market_type: intent.market_type,
            instrument: intent.instrument.clone(),
            fill_id: fill_id.into(),
            venue_order_id: format!("venue-{fill_id}"),
            client_order_id: Some(intent.client_order_id.to_string()),
            signed_quantity,
            price: Decimal::new(100, 0),
            fee_asset: None,
            fee: None,
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::Regular,
            timestamp_ns,
            source: "owned test fill".into(),
        };
        ledger
            .record(event(
                &format!("intent-{}", intent.client_order_id),
                timestamp_ns.saturating_sub(1),
                LedgerFact::OrderIntent(intent),
            ))
            .await
            .unwrap();
        ledger
            .persist_account_fact(AccountFact::Fill(fill), timestamp_ns)
            .await
            .unwrap();
    }

    async fn persist_owned_position(
        ledger: &LedgerService,
        position: AccountPosition,
        event_id: &str,
    ) {
        ledger
            .record(event(
                event_id,
                position.observed_at_ns,
                LedgerFact::PositionSnapshot(position),
            ))
            .await
            .unwrap();
    }

    async fn restore_strategy_account(
        ledger: &LedgerService,
        positions: &StrategyPositions,
        account: AccountScope,
    ) {
        let mut cursor = None;
        loop {
            let events = ledger
                .replay(&arb_ports::LedgerReplayQuery {
                    account: account.clone(),
                    window: HistoryWindow {
                        start_ns: 0,
                        end_ns: i64::MAX,
                    },
                    kinds: vec![
                        arb_domain::LedgerFactKind::OrderIntent,
                        arb_domain::LedgerFactKind::ExchangeAcknowledgement,
                        arb_domain::LedgerFactKind::OrderState,
                        arb_domain::LedgerFactKind::Fill,
                        arb_domain::LedgerFactKind::PositionSnapshot,
                        arb_domain::LedgerFactKind::FundingAllocation,
                    ],
                    after_sequence: cursor,
                    limit: 1_000,
                })
                .await
                .unwrap();
            if events.is_empty() {
                break;
            }
            for persisted in &events {
                positions.replay(&persisted.event).await;
            }
            cursor = events.last().map(|persisted| persisted.sequence);
        }
    }

    #[tokio::test]
    async fn settlement_skips_episodes_of_deleted_cards() {
        use arb_engine_core::{
            EpisodeReconciler, EpisodeReconciliationAction, PairCatalogStore, TickStore,
        };

        struct NoHistory;
        #[async_trait]
        impl ExecutionHistoryResolverPort for NoHistory {
            async fn resolve_history(
                &self,
                _: &AccountScope,
                _: MarketType,
            ) -> Option<Arc<dyn ExecutionHistoryPort>> {
                None
            }
        }

        let database = TestDatabase::new();
        let adapter = Arc::new(database.adapter());
        let seed = episode_seed("deleted-card-episode", "deleted-card");
        adapter
            .record_episode_fill(
                seed.clone(),
                episode_fill(
                    "deleted-card-fill",
                    &seed.id,
                    EpisodeLeg::Long,
                    Decimal::ONE,
                ),
            )
            .await
            .unwrap();
        adapter
            .begin_episode_settling(&seed.id, 2_000)
            .await
            .unwrap();
        let reconciler = EpisodeReconciler::new(
            adapter.clone(),
            adapter.clone(),
            Arc::new(NoHistory),
            LedgerService::new(adapter.clone()),
            Arc::new(PairCatalogStore::new()),
            Arc::new(TickStore::new()),
        );
        // A round that went flat just before deletion still attempts its settlement.
        assert!(matches!(
            reconciler
                .settlement_iteration(60_000_000_000)
                .await
                .unwrap()
                .as_slice(),
            [EpisodeReconciliationAction::Blocked { .. }]
        ));
        // Past the short window the deleted card's round is left alone.
        assert!(
            reconciler
                .settlement_iteration(700_000_000_000)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            adapter.get_episode(&seed.id).await.unwrap().unwrap().status,
            EpisodeStatus::Settling
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Verify the complete funding allocation and replay lifecycle.
    async fn open_funding_retries_empty_history_within_hour_and_counts_each_payment_once() {
        use arb_engine_core::{
            EpisodeReconciler, EpisodeReconciliationAction, PairCatalogStore, TickStore,
        };

        let database = TestDatabase::new();
        let adapter = Arc::new(database.adapter());
        let seed = episode_seed("delayed-funding", "funding-pair");
        adapter
            .insert_hedging(hedging_record("funding-pair", HedgingStatus::Running))
            .await
            .unwrap();
        adapter
            .record_episode_fill(
                seed.clone(),
                episode_fill("opening-fill", &seed.id, EpisodeLeg::Long, Decimal::ONE),
            )
            .await
            .unwrap();
        let catalog = Arc::new(PairCatalogStore::new());
        catalog
            .seed([&seed.long, &seed.short].map(|leg| {
                PairCatalogEntry::new(leg.venue, leg.market_type, &leg.instrument, "BTC", "USDT")
            }))
            .await;
        let history = Arc::new(DelayedFundingHistory::default());
        let ledger = LedgerService::new(adapter.clone());
        let positions = Arc::new(StrategyPositions::default());
        for (episode_leg, leg, signed_quantity, fill_id, position_id) in [
            (
                EpisodeLeg::Long,
                &seed.long,
                Decimal::ONE,
                "owned-delayed-long-fill",
                "owned-delayed-long-position",
            ),
            (
                EpisodeLeg::Short,
                &seed.short,
                -Decimal::ONE,
                "owned-delayed-short-fill",
                "owned-delayed-short-position",
            ),
        ] {
            let intent = owned_intent(
                &seed,
                &seed.hedging,
                episode_leg,
                &format!("owned-delayed-{episode_leg:?}"),
                Decimal::ONE,
            );
            persist_owned_order_and_fill(&ledger, intent, fill_id, 1_100, signed_quantity).await;
            persist_owned_position(
                &ledger,
                owned_position(leg, episode_leg, Decimal::ONE, 1_200),
                position_id,
            )
            .await;
            restore_strategy_account(
                &ledger,
                &positions,
                AccountScope {
                    venue: leg.venue,
                    account_id: leg.account_id.clone(),
                },
            )
            .await;
        }
        let reconciler = EpisodeReconciler::new(
            adapter.clone(),
            adapter.clone(),
            history.clone(),
            ledger.clone(),
            catalog,
            Arc::new(TickStore::new()),
        )
        .with_strategy_positions(Arc::clone(&positions));
        // The exchange initially reports no bill; both legs post it later in the same hour.
        assert!(
            reconciler
                .funding_iteration(2_000_000_000)
                .await
                .unwrap()
                .is_empty()
        );
        *history.0.lock().await = [&seed.long, &seed.short]
            .map(|leg| FundingPayment {
                account: AccountScope {
                    venue: leg.venue,
                    account_id: leg.account_id.clone(),
                },
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                payment_id: "settlement-1".into(),
                asset: "USDT".into(),
                amount: Decimal::new(1, 2),
                timestamp_ns: 5_000_000_000,
                source: "REST history".into(),
            })
            .to_vec();
        assert_eq!(
            reconciler.funding_iteration(62_000_000_000).await.unwrap(),
            vec![EpisodeReconciliationAction::FundingApplied {
                episode: seed.id.clone(),
                events: 2,
            }]
        );
        assert!(
            reconciler
                .funding_iteration(122_000_000_000)
                .await
                .unwrap()
                .is_empty()
        );
        let reopened = database.adapter();
        let episode = reopened.get_episode(&seed.id).await.unwrap().unwrap();
        assert_eq!(episode.long_funding, Some(Decimal::new(1, 2)));
        assert_eq!(episode.short_funding, Some(Decimal::new(1, 2)));
        assert_eq!(
            reopened
                .list_episode_fundings(&seed.id, 10)
                .await
                .unwrap()
                .len(),
            2
        );
        let recent = ledger.recent(10).await.unwrap();
        assert_eq!(
            recent
                .iter()
                .filter(|event| matches!(&event.event.fact, LedgerFact::Funding(_)))
                .count(),
            2
        );
        assert_eq!(
            recent
                .iter()
                .filter(|event| matches!(&event.event.fact, LedgerFact::FundingAllocation(_)))
                .count(),
            2
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Cover bill revision, episode state, and restart replay together.
    async fn late_funding_ownership_revision_updates_all_episode_states_after_restart() {
        use arb_engine_core::{
            EpisodeProjector, EpisodeReconciler, PairCatalogStore, RuntimeHedgingStore, TickStore,
        };

        for (status_name, expected_status) in [
            ("open", EpisodeStatus::Open),
            ("settling", EpisodeStatus::Settling),
            ("closed", EpisodeStatus::Closed),
        ] {
            for payment_amount in [Decimal::new(646, 1), Decimal::new(-646, 1)] {
                let sign = if payment_amount.is_sign_positive() {
                    Decimal::ONE
                } else {
                    -Decimal::ONE
                };
                let sign_name = if sign.is_sign_positive() {
                    "positive"
                } else {
                    "negative"
                };
                let episode_id = format!("funding-revision-{status_name}-{sign_name}");
                let hedging = format!("funding-pair-{status_name}-{sign_name}");
                let database = TestDatabase::new();
                let adapter = Arc::new(database.adapter());
                let seed = episode_seed(&episode_id, &hedging);
                adapter
                    .insert_hedging(hedging_record(&hedging, HedgingStatus::Running))
                    .await
                    .unwrap();

                for (event_id, leg, quantity) in [
                    ("funding-episode-long", EpisodeLeg::Long, Decimal::ONE),
                    ("funding-episode-short", EpisodeLeg::Short, -Decimal::ONE),
                ] {
                    adapter
                        .record_episode_fill(
                            seed.clone(),
                            episode_fill(event_id, &seed.id, leg, quantity),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                }

                let ledger = LedgerService::new(adapter.clone());
                persist_owned_order_and_fill(
                    &ledger,
                    owned_intent(
                        &seed,
                        &hedging,
                        EpisodeLeg::Short,
                        "funding-owned-initial",
                        Decimal::new(166, 1),
                    ),
                    "funding-fill-initial",
                    1_100,
                    -Decimal::new(166, 1),
                )
                .await;
                ledger
                    .record(event(
                        "funding-state-initial",
                        1_101,
                        LedgerFact::OrderState(OrderStateFact {
                            account: AccountScope {
                                venue: seed.short.venue,
                                account_id: seed.short.account_id.clone(),
                            },
                            market_type: seed.short.market_type,
                            instrument: seed.short.instrument.clone(),
                            venue_order_id: Some("venue-funding-fill-initial".into()),
                            client_order_id: Some("funding-owned-initial".into()),
                            status: OrderStatus::Filled,
                            requested_quantity: Decimal::new(166, 1),
                            filled_quantity: Decimal::new(166, 1),
                            average_fill_price: Some(Decimal::new(100, 0)),
                            cause: Some(AccountOrderCause::Regular),
                            reason: None,
                            source_version: None,
                        }),
                    ))
                    .await
                    .unwrap();
                persist_owned_position(
                    &ledger,
                    owned_position(&seed.short, EpisodeLeg::Short, Decimal::new(646, 1), 1_150),
                    "funding-position-before-late-fill",
                )
                .await;

                let funding = FundingPayment {
                    account: AccountScope {
                        venue: seed.short.venue,
                        account_id: seed.short.account_id.clone(),
                    },
                    market_type: seed.short.market_type,
                    instrument: seed.short.instrument.clone(),
                    payment_id: format!("funding-payment-{status_name}-{sign_name}"),
                    asset: "USDT".into(),
                    amount: payment_amount,
                    timestamp_ns: 1_200,
                    source: "REST history".into(),
                };
                let history = Arc::new(DelayedFundingHistory::default());
                *history.0.lock().await = vec![funding.clone()];
                let catalog = Arc::new(PairCatalogStore::new());
                catalog
                    .seed([PairCatalogEntry::new(
                        seed.short.venue,
                        seed.short.market_type,
                        &seed.short.instrument,
                        "BTC",
                        "USDT",
                    )])
                    .await;

                let runtime = Arc::new(RuntimeHedgingStore::new());
                restore_strategy_account(&ledger, &runtime.positions, funding.account.clone())
                    .await;
                let projector = Arc::new(EpisodeProjector::new(
                    adapter.clone(),
                    adapter.clone(),
                    catalog.clone(),
                    Arc::new(TickStore::new()),
                    Arc::clone(&runtime),
                ));
                let reconciler = EpisodeReconciler::new(
                    adapter.clone(),
                    adapter.clone(),
                    history.clone(),
                    ledger.clone(),
                    catalog.clone(),
                    Arc::new(TickStore::new()),
                )
                .with_projector(Arc::clone(&projector));
                reconciler.funding_iteration(1_500).await.unwrap();

                let original = ledger.recent(100).await.unwrap();
                let allocations: Vec<_> = original
                    .iter()
                    .filter_map(|event| match &event.event.fact {
                        LedgerFact::FundingAllocation(allocation)
                            if allocation.payment.payment_id == funding.payment_id =>
                        {
                            Some(allocation)
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(allocations.len(), 1);
                assert_eq!(allocations[0].revision, 0);
                assert_eq!(allocations[0].shares.len(), 1);
                assert_eq!(allocations[0].shares[0].amount, sign * Decimal::new(166, 1));
                assert_eq!(allocations[0].unallocated_amount, sign * Decimal::from(48));
                let initial_funding = adapter.list_episode_fundings(&seed.id, 10).await.unwrap();
                assert_eq!(initial_funding.len(), 1);
                assert_eq!(initial_funding[0].revision, 0);
                assert_eq!(initial_funding[0].amount, sign * Decimal::new(166, 1));

                let mut duplicate = funding.clone();
                duplicate.source = "private stream".into();
                let duplicate_outcome = ledger
                    .persist_account_fact(AccountFact::Funding(duplicate), 1_510)
                    .await
                    .unwrap();
                assert!(matches!(
                    duplicate_outcome.first(),
                    Some(AppendOutcome::Duplicate { .. })
                ));

                if expected_status != EpisodeStatus::Open {
                    adapter
                        .begin_episode_settling(&seed.id, 2_000)
                        .await
                        .unwrap()
                        .unwrap();
                }
                if expected_status == EpisodeStatus::Closed {
                    adapter
                        .close_episode(&seed.id, Decimal::new(101, 0), Decimal::new(99, 0))
                        .await
                        .unwrap()
                        .unwrap();
                }

                persist_owned_order_and_fill(
                    &ledger,
                    owned_intent(
                        &seed,
                        &hedging,
                        EpisodeLeg::Short,
                        "funding-owned-late",
                        Decimal::from(48),
                    ),
                    "funding-fill-late",
                    1_160,
                    -Decimal::from(48),
                )
                .await;
                ledger
                    .record(event(
                        "funding-state-late",
                        1_161,
                        LedgerFact::OrderState(OrderStateFact {
                            account: funding.account.clone(),
                            market_type: seed.short.market_type,
                            instrument: seed.short.instrument.clone(),
                            venue_order_id: Some("venue-funding-fill-late".into()),
                            client_order_id: Some("funding-owned-late".into()),
                            status: OrderStatus::Filled,
                            requested_quantity: Decimal::from(48),
                            filled_quantity: Decimal::from(48),
                            average_fill_price: Some(Decimal::new(100, 0)),
                            cause: Some(AccountOrderCause::Regular),
                            reason: None,
                            source_version: None,
                        }),
                    ))
                    .await
                    .unwrap();
                drop(reconciler);
                drop(projector);
                drop(runtime);
                drop(ledger);
                drop(adapter);

                // The next process replays the old allocation plus the late, bill-time fill.
                let adapter = Arc::new(database.adapter());
                let ledger = LedgerService::new(adapter.clone());
                let runtime = Arc::new(RuntimeHedgingStore::new());
                restore_strategy_account(&ledger, &runtime.positions, funding.account.clone())
                    .await;
                let projector = Arc::new(EpisodeProjector::new(
                    adapter.clone(),
                    adapter.clone(),
                    catalog.clone(),
                    Arc::new(TickStore::new()),
                    Arc::clone(&runtime),
                ));
                let reconciler = EpisodeReconciler::new(
                    adapter.clone(),
                    adapter.clone(),
                    history.clone(),
                    ledger.clone(),
                    catalog.clone(),
                    Arc::new(TickStore::new()),
                )
                .with_projector(Arc::clone(&projector));
                reconciler.funding_iteration(1_700).await.unwrap();
                drop(reconciler);
                drop(projector);
                drop(runtime);
                drop(ledger);
                drop(adapter);

                // A second restart must keep revision 1 and the single upserted episode row.
                let adapter = Arc::new(database.adapter());
                let ledger = LedgerService::new(adapter.clone());
                let runtime = Arc::new(RuntimeHedgingStore::new());
                restore_strategy_account(&ledger, &runtime.positions, funding.account.clone())
                    .await;
                let projector = Arc::new(EpisodeProjector::new(
                    adapter.clone(),
                    adapter.clone(),
                    catalog.clone(),
                    Arc::new(TickStore::new()),
                    Arc::clone(&runtime),
                ));
                let reconciler = EpisodeReconciler::new(
                    adapter.clone(),
                    adapter.clone(),
                    history,
                    ledger.clone(),
                    catalog,
                    Arc::new(TickStore::new()),
                )
                .with_projector(Arc::clone(&projector));
                reconciler.funding_iteration(2_000).await.unwrap();

                let episode = adapter.get_episode(&seed.id).await.unwrap().unwrap();
                assert_eq!(episode.status, expected_status);
                assert_eq!(episode.short_funding, Some(payment_amount));
                let episode_fundings = adapter.list_episode_fundings(&seed.id, 10).await.unwrap();
                assert_eq!(episode_fundings.len(), 1);
                assert_eq!(episode_fundings[0].revision, 1);
                assert_eq!(episode_fundings[0].amount, payment_amount);

                let recent = ledger.recent(100).await.unwrap();
                let native_fundings: Vec<_> = recent
                    .iter()
                    .filter_map(|event| match &event.event.fact {
                        LedgerFact::Funding(payment)
                            if payment.payment_id == funding.payment_id =>
                        {
                            Some(payment)
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(native_fundings.len(), 1);
                assert_eq!(native_fundings[0].source, "REST history");
                let mut allocations: Vec<_> = recent
                    .iter()
                    .filter_map(|event| match &event.event.fact {
                        LedgerFact::FundingAllocation(allocation)
                            if allocation.payment.payment_id == funding.payment_id =>
                        {
                            Some(allocation)
                        }
                        _ => None,
                    })
                    .collect();
                allocations.sort_by_key(|allocation| allocation.revision);
                assert_eq!(allocations.len(), 2);
                assert_eq!(allocations[0].revision, 0);
                assert_eq!(allocations[0].payment.amount, payment_amount);
                assert_eq!(allocations[0].shares[0].amount, sign * Decimal::new(166, 1));
                assert_eq!(allocations[0].unallocated_amount, sign * Decimal::from(48));
                assert_eq!(allocations[1].revision, 1);
                assert_eq!(allocations[1].payment.amount, payment_amount);
                assert_eq!(allocations[1].shares[0].amount, payment_amount);
                assert_eq!(allocations[1].unallocated_amount, Decimal::ZERO);
            }
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Verify the complete funding allocation and replay lifecycle.
    async fn funding_stream_and_history_count_once_in_ledger_and_profit_after_reopen() {
        use arb_engine_core::{
            EpisodeObservation, EpisodeProjector, PairCatalogStore, RuntimeHedgingStore, TickStore,
        };

        for sources in [
            ["private stream", "REST history"],
            ["REST history", "private stream"],
        ] {
            let database = TestDatabase::new();
            let adapter = Arc::new(database.adapter());
            let mut record = hedging_record("funding-pair", HedgingStatus::Running);
            record.state.hedging.short.venue = Venue::Bybit;
            record.state.hedging.short.market_type = MarketType::Futures;
            let mut seed = episode_seed("funding-episode", "funding-pair");
            seed.short.clone_from(&record.state.hedging.short);
            adapter.insert_hedging(record).await.unwrap();
            adapter
                .record_episode_fill(
                    seed.clone(),
                    episode_fill("opening-fill", &seed.id, EpisodeLeg::Long, Decimal::ONE),
                )
                .await
                .unwrap();
            let ledger = LedgerService::new(adapter.clone());
            for (episode_leg, leg, signed_quantity, fill_id, position_id) in [
                (
                    EpisodeLeg::Long,
                    &seed.long,
                    Decimal::ONE,
                    "owned-stream-long-fill",
                    "owned-stream-long-position",
                ),
                (
                    EpisodeLeg::Short,
                    &seed.short,
                    -Decimal::ONE,
                    "owned-stream-short-fill",
                    "owned-stream-short-position",
                ),
            ] {
                let intent = owned_intent(
                    &seed,
                    &seed.hedging,
                    episode_leg,
                    &format!("owned-stream-{episode_leg:?}"),
                    Decimal::ONE,
                );
                persist_owned_order_and_fill(&ledger, intent, fill_id, 1_100, signed_quantity)
                    .await;
                persist_owned_position(
                    &ledger,
                    owned_position(leg, episode_leg, Decimal::ONE, 1_150),
                    position_id,
                )
                .await;
            }
            drop(adapter);
            let catalog = Arc::new(PairCatalogStore::new());
            catalog
                .seed([PairCatalogEntry::new(
                    Venue::Bybit,
                    MarketType::Futures,
                    "BTCUSDT",
                    "BTC",
                    "USDT",
                )])
                .await;

            for (index, source) in [sources[0], sources[1], sources[0]].into_iter().enumerate() {
                // Reopen both projections: idempotency must survive process-local state loss.
                let adapter = Arc::new(database.adapter());
                let ledger = LedgerService::new(adapter.clone());
                let runtime = Arc::new(RuntimeHedgingStore::new());
                restore_strategy_account(
                    &ledger,
                    &runtime.positions,
                    AccountScope {
                        venue: seed.long.venue,
                        account_id: seed.long.account_id.clone(),
                    },
                )
                .await;
                restore_strategy_account(
                    &ledger,
                    &runtime.positions,
                    AccountScope {
                        venue: seed.short.venue,
                        account_id: seed.short.account_id.clone(),
                    },
                )
                .await;
                let projector = EpisodeProjector::new(
                    adapter.clone(),
                    adapter.clone(),
                    catalog.clone(),
                    Arc::new(TickStore::new()),
                    Arc::clone(&runtime),
                );
                let funding = FundingPayment {
                    account: AccountScope {
                        venue: Venue::Bybit,
                        account_id: seed.short.account_id.clone(),
                    },
                    market_type: MarketType::Futures,
                    instrument: "BTCUSDT".into(),
                    payment_id: "funding-execution-1".into(),
                    asset: "USDT".into(),
                    amount: Decimal::new(-25, 2),
                    timestamp_ns: 1_200,
                    source: source.into(),
                };
                let fact = arb_domain::AccountFact::Funding(funding.clone());
                let outcomes = ledger
                    .persist_account_fact(fact.clone(), 2_000)
                    .await
                    .unwrap();
                assert_eq!(
                    matches!(outcomes[0], AppendOutcome::Inserted { .. }),
                    index == 0
                );
                assert!(
                    runtime
                        .positions
                        .allocate_funding(&ledger, &funding, 2_000)
                        .await
                        .unwrap()
                        .is_some()
                );
                assert_eq!(
                    projector.observe(&fact, 2_000).await.unwrap(),
                    if index == 0 {
                        EpisodeObservation::Applied
                    } else {
                        EpisodeObservation::DuplicateOrReplay
                    }
                );
                let fundings = adapter.list_episode_fundings(&seed.id, 10).await.unwrap();
                assert_eq!(fundings.len(), 1);
                assert_eq!(
                    adapter
                        .latest_episode("funding-pair")
                        .await
                        .unwrap()
                        .unwrap()
                        .short_funding,
                    Some(Decimal::new(-25, 2))
                );
                let recent = ledger.recent(10).await.unwrap();
                assert_eq!(
                    recent
                        .iter()
                        .filter(|event| matches!(&event.event.fact, LedgerFact::Funding(_)))
                        .count(),
                    1
                );
                assert_eq!(
                    recent
                        .iter()
                        .filter(|event| {
                            matches!(&event.event.fact, LedgerFact::FundingAllocation(_))
                        })
                        .count(),
                    1
                );

                let conflicting = arb_domain::AccountFact::Funding(FundingPayment {
                    amount: Decimal::new(-50, 2),
                    ..funding
                });
                assert!(
                    ledger
                        .persist_account_fact(conflicting, 2_000)
                        .await
                        .is_err()
                );
            }
        }
    }

    #[tokio::test]
    async fn global_funding_watermark_is_scoped_to_the_exact_account_leg() {
        let database = TestDatabase::new();
        let persistence: Arc<dyn PersistencePort> = Arc::new(database.adapter());
        let service = LedgerService::new(persistence);
        for (payment_id, instrument, timestamp_ns) in [
            ("btc-older", "BTCUSDT", 60),
            ("btc-newer", "BTCUSDT", 80),
            ("other-leg", "ETHUSDT", 90),
        ] {
            service
                .persist_account_fact(
                    arb_domain::AccountFact::Funding(FundingPayment {
                        account: account(),
                        market_type: MarketType::UsdmFutures,
                        instrument: instrument.into(),
                        payment_id: payment_id.into(),
                        asset: "USDT".into(),
                        amount: Decimal::ONE,
                        timestamp_ns,
                        source: "test".into(),
                    }),
                    timestamp_ns,
                )
                .await
                .unwrap();
        }

        assert_eq!(
            service
                .latest_funding_timestamp(&account(), MarketType::UsdmFutures, "BTCUSDT", 100,)
                .await
                .unwrap(),
            Some(80)
        );
        assert_eq!(
            service
                .latest_funding_timestamp(&account(), MarketType::UsdmFutures, "BTCUSDT", 70,)
                .await
                .unwrap(),
            Some(60)
        );
    }

    #[tokio::test]
    async fn persists_updates_and_rejects_duplicate_pair_identity() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let definition = PairDefinition {
            id: "btc-basis".into(),
            kind: PairDefinitionKind::Strategy,
            first: PairDefinitionLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                slippage_ticks: Some(5),
            },
            second: PairDefinitionLeg {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                slippage_ticks: Some(7),
            },
            target_position: Some(Decimal::new(125, 2)),
            entry_threshold_bps: Some(Decimal::new(10, 0)),
            exit_threshold_bps: Some(Decimal::ZERO),
            key_spread_threshold_bps: None,
            regression_ratio: None,
            created_at_ns: 1,
        };

        adapter
            .insert_pair_definition(definition.clone())
            .await
            .unwrap();
        assert_eq!(
            adapter.list_pair_definitions().await.unwrap(),
            vec![definition.clone()]
        );
        let mut updated = definition.clone();
        updated.second.instrument = "ETHUSDT".into();
        adapter
            .update_pair_definition(updated.clone())
            .await
            .unwrap();
        assert_eq!(
            adapter.list_pair_definitions().await.unwrap(),
            vec![updated]
        );
        assert!(matches!(
            adapter.insert_pair_definition(definition).await,
            Err(ControlStateError::Conflict(_))
        ));

        let target = PersistedPairTarget {
            definition_id: "btc-basis".into(),
            revision: 1,
            direction: Some(PairTargetDirection::LongFirstShortSecond),
            first_quantity: Decimal::new(125, 2),
            second_quantity: Decimal::new(125, 2),
            updated_at_ns: 2,
        };
        adapter.upsert_pair_target(target.clone()).await.unwrap();
        assert_eq!(
            adapter.load_pair_target("btc-basis").await.unwrap(),
            Some(target.clone())
        );
        let mut conflicting = target;
        conflicting.first_quantity = Decimal::ONE;
        assert!(matches!(
            adapter.upsert_pair_target(conflicting).await,
            Err(ControlStateError::Conflict(_))
        ));

        adapter
            .delete_pair_definition("btc-basis", 3)
            .await
            .unwrap();
        assert!(adapter.list_pair_definitions().await.unwrap().is_empty());
        assert_eq!(adapter.load_pair_target("btc-basis").await.unwrap(), None);
        assert_eq!(
            adapter.list_deleted_pair_definition_ids().await.unwrap(),
            vec!["btc-basis"]
        );
    }

    #[tokio::test]
    async fn seeds_builtin_strategies_and_protects_them_from_deletion() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let strategies = adapter.list_strategies().await.unwrap();
        assert_eq!(strategies, builtin_strategies());
        assert!(matches!(
            adapter.delete_strategy(MANUAL_STRATEGY_ID).await,
            Err(ControlStateError::Conflict(_))
        ));
        assert!(matches!(
            adapter
                .delete_strategy(SPREAD_THRESHOLD_POSITION_STRATEGY_ID)
                .await,
            Err(ControlStateError::Conflict(_))
        ));
        assert_eq!(adapter.list_metrics().await.unwrap(), builtin_metrics());
        assert_eq!(
            adapter.list_thresholds().await.unwrap(),
            builtin_thresholds()
        );
        assert!(matches!(
            adapter.delete_metric("open_spread").await,
            Err(ControlStateError::Conflict(_))
        ));
        assert!(matches!(
            adapter.delete_threshold("max_book_spread").await,
            Err(ControlStateError::Conflict(_))
        ));

        let mut custom = manual_strategy();
        custom.id = "custom-manual".into();
        custom.name = "Custom manual".into();
        adapter.insert_strategy(custom.clone()).await.unwrap();
        custom.note = "updated".into();
        assert!(!adapter.update_strategy(custom.clone()).await.unwrap());
        assert!(adapter.list_strategies().await.unwrap().contains(&custom));
        adapter.delete_strategy(&custom.id).await.unwrap();
        assert!(!adapter.list_strategies().await.unwrap().contains(&custom));
    }

    #[tokio::test]
    async fn builtin_strategy_only_allows_arbitern_numeric_parameter_updates() {
        let database = TestDatabase::new();
        let adapter = database.adapter();

        let mut strategy = manual_strategy();
        strategy.params[0].default = Some(Decimal::from(25_u32));
        strategy.params[0].step = Some(Decimal::from(5_u32));
        assert!(!adapter.update_strategy(strategy.clone()).await.unwrap());
        assert_eq!(
            adapter.load_strategy(MANUAL_STRATEGY_ID).await.unwrap(),
            Some(strategy.clone())
        );

        strategy.name = "renamed builtin".into();
        strategy.note = "updated note".into();
        strategy.expression = "#0 * 2".into();
        strategy.params[0].label = "renamed parameter".into();
        assert!(matches!(
            adapter.update_strategy(strategy).await,
            Err(ControlStateError::Conflict(_))
        ));

        let mut metric = builtin_metrics()
            .into_iter()
            .find(|metric| metric.id == "open_spread")
            .unwrap();
        metric.short = "开差".into();
        metric.expression = "1".into();
        metric.dimension.step = Some(Decimal::new(5, 4));
        adapter.update_metric(metric.clone()).await.unwrap();
        assert!(adapter.list_metrics().await.unwrap().contains(&metric));

        let mut threshold = builtin_thresholds()
            .into_iter()
            .find(|threshold| threshold.id == "net_deviation_warn")
            .unwrap();
        threshold.param.as_mut().unwrap().step = Some(Decimal::new(2, 4));
        threshold.notify = Some(Decimal::new(2, 3));
        threshold.param.as_mut().unwrap().label = "renamed".into();
        threshold.expression = "#0 > 0".into();
        adapter.update_threshold(threshold.clone()).await.unwrap();
        assert!(
            adapter
                .list_thresholds()
                .await
                .unwrap()
                .contains(&threshold)
        );

        assert!(matches!(
            adapter.delete_strategy(MANUAL_STRATEGY_ID).await,
            Err(ControlStateError::Conflict(_))
        ));
        assert!(matches!(
            adapter.delete_metric("open_spread").await,
            Err(ControlStateError::Conflict(_))
        ));
        assert!(matches!(
            adapter.delete_threshold("net_deviation_warn").await,
            Err(ControlStateError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn futures_ratio_persists_optional_regression_and_is_a_protected_builtin() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut record = hedging_record("ratio-persist", HedgingStatus::Disabled);
        record.state.hedging.strategy = arb_domain::FUTURES_RATIO_STRATEGY_ID.into();
        record.state.hedging.params = arb_domain::FuturesRatioConfig {
            entry_ratio: rust_decimal::Decimal::new(1, 8),
            exit_ratio: rust_decimal::Decimal::new(2, 8),
            position_value_ratio: rust_decimal::Decimal::TWO,
            regression_ratio: None,
        }
        .params(rust_decimal::Decimal::from(500));
        adapter.insert_hedging(record.clone()).await.unwrap();
        let reopened = database.adapter();
        assert_eq!(
            reopened.load_hedging("ratio-persist").await.unwrap(),
            Some(record.clone())
        );
        assert!(matches!(
            reopened
                .delete_strategy(arb_domain::FUTURES_RATIO_STRATEGY_ID)
                .await,
            Err(ControlStateError::Conflict(_))
        ));
        record.state.hedging.id = "invalid-ratio".into();
        record.state.hedging.params[2] = record.state.hedging.params[1];
        assert!(matches!(
            adapter.insert_hedging(record).await,
            Err(ControlStateError::InvalidRequest(_))
        ));
    }

    #[tokio::test]
    async fn strategy_shape_change_and_delete_rewrite_attached_hedgings_like_arbitern() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut custom = manual_strategy();
        custom.id = "custom-attached".into();
        custom.name = "Attached".into();
        adapter.insert_strategy(custom.clone()).await.unwrap();
        let mut record = hedging_record("attached-hedging", HedgingStatus::Running);
        record.state.hedging.strategy.clone_from(&custom.id);
        adapter.insert_hedging(record).await.unwrap();

        let custom_page = adapter
            .query_strategies(StrategyQuery {
                source: StrategySource::Custom,
                cursor: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(custom_page.items.len(), 1);
        assert_eq!(custom_page.items[0].strategy.id, custom.id);
        assert_eq!(custom_page.items[0].attached, 1);

        let builtin_page = adapter
            .query_strategies(StrategyQuery {
                source: StrategySource::Builtin,
                cursor: None,
                limit: 1,
            })
            .await
            .unwrap();
        let first_builtin = builtin_strategies()
            .into_iter()
            .map(|strategy| strategy.id)
            .min()
            .unwrap();
        assert_eq!(builtin_page.items[0].strategy.id, first_builtin);
        assert_eq!(builtin_page.cursor.as_deref(), Some(first_builtin.as_str()));

        custom.params[0].dimension = arb_domain::FormulaDimension::Decimal;
        assert!(adapter.update_strategy(custom.clone()).await.unwrap());
        assert!(
            adapter
                .load_hedging("attached-hedging")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .params
                .is_empty()
        );

        adapter.delete_strategy(&custom.id).await.unwrap();
        let rebound = adapter
            .load_hedging("attached-hedging")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rebound.state.hedging.strategy, MANUAL_STRATEGY_ID);
        assert!(rebound.state.hedging.params.is_empty());
    }

    #[tokio::test]
    async fn every_hedging_status_requires_each_strategy_parameter_like_arbitern() {
        let database = TestDatabase::new();
        let adapter = database.adapter();

        let mut disabled = hedging_record("disabled-missing-param", HedgingStatus::Disabled);
        disabled.state.hedging.params = vec![None];
        assert!(matches!(
            adapter.insert_hedging(disabled).await,
            Err(ControlStateError::InvalidRequest(_))
        ));

        let existing = hedging_record("disabled-update-param", HedgingStatus::Disabled);
        adapter.insert_hedging(existing.clone()).await.unwrap();
        assert!(matches!(
            adapter
                .update_hedging(
                    HedgingUpdate {
                        id: existing.state.hedging.id,
                        display_name: existing.state.display_name,
                        long: existing.state.hedging.long,
                        short: existing.state.hedging.short,
                        scale: existing.state.hedging.scale,
                        quantity: existing.state.hedging.quantity,
                        status: HedgingStatus::Disabled,
                        strategy: existing.state.hedging.strategy,
                        params: vec![None],
                        position_ladder: None,
                        execution: existing.execution,
                    },
                    existing.state.keyword,
                )
                .await,
            Err(ControlStateError::InvalidRequest(_))
        ));
    }

    #[tokio::test]
    async fn hedging_write_does_not_apply_strategy_ui_bounds_like_arbitern() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut record = hedging_record("parameter-outside-ui-range", HedgingStatus::Running);
        record.state.hedging.params = vec![Some(-Decimal::ONE)];
        adapter.insert_hedging(record.clone()).await.unwrap();
        assert_eq!(
            adapter
                .load_hedging("parameter-outside-ui-range")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .params,
            record.state.hedging.params
        );
    }

    #[tokio::test]
    async fn spread_threshold_hedging_enforces_target_and_hysteresis_relationship() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut record = hedging_record("valid-spread-threshold", HedgingStatus::Disabled);
        record.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
        record.state.hedging.params = vec![
            Some(Decimal::ONE),
            Some(Decimal::from(-5_i32)),
            Some(Decimal::from(-10_i32)),
        ];
        adapter.insert_hedging(record.clone()).await.unwrap();
        assert_eq!(
            adapter
                .load_hedging("valid-spread-threshold")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .params,
            record.state.hedging.params
        );

        let zero_entry_params = vec![
            Some(Decimal::ONE),
            Some(Decimal::ZERO),
            Some(Decimal::from(-1_i32)),
        ];
        adapter
            .update_hedging(
                HedgingUpdate {
                    id: record.state.hedging.id.clone(),
                    display_name: record.state.display_name.clone(),
                    long: record.state.hedging.long.clone(),
                    short: record.state.hedging.short.clone(),
                    scale: record.state.hedging.scale,
                    quantity: record.state.hedging.quantity,
                    status: record.state.hedging.status,
                    strategy: record.state.hedging.strategy.clone(),
                    params: zero_entry_params.clone(),
                    position_ladder: None,
                    execution: record.execution,
                },
                record.state.keyword.clone(),
            )
            .await
            .unwrap();
        drop(adapter);

        let reopened = database.adapter();
        assert_eq!(
            reopened
                .load_hedging("valid-spread-threshold")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .params,
            zero_entry_params
        );

        for (id, params) in [
            (
                "zero-target-spread-threshold",
                vec![
                    Some(Decimal::ZERO),
                    Some(Decimal::ZERO),
                    Some(Decimal::new(-1, 3)),
                ],
            ),
            (
                "exit-above-entry-spread-threshold",
                vec![
                    Some(Decimal::ONE),
                    Some(Decimal::from(-5_i32)),
                    Some(Decimal::from(-5_i32)),
                ],
            ),
        ] {
            let mut rejected = hedging_record(id, HedgingStatus::Disabled);
            rejected.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
            rejected.state.hedging.params = params;
            assert!(matches!(
                reopened.insert_hedging(rejected).await,
                Err(ControlStateError::InvalidRequest(_))
            ));
        }
    }

    #[test]
    fn migrates_legacy_hedging_ids_into_display_names() {
        let database = TestDatabase::new();
        let connection = Connection::open(&database.path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE hedgings (
                    id TEXT PRIMARY KEY,
                    long_key TEXT NOT NULL,
                    short_key TEXT NOT NULL,
                    keyword TEXT NOT NULL,
                    status TEXT NOT NULL,
                    strategy TEXT NOT NULL,
                    created_at_ns INTEGER NOT NULL,
                    written_notional TEXT,
                    payload_json TEXT NOT NULL
                );
                INSERT INTO hedgings (
                    id, long_key, short_key, keyword, status, strategy, created_at_ns,
                    written_notional, payload_json
                ) VALUES (
                    '旧策略名称', 'long', 'short', 'legacy', 'disabled', 'none', 1, NULL, '{}'
                );",
            )
            .unwrap();
        drop(connection);

        let adapter = database.adapter();
        drop(adapter);
        let connection = Connection::open(&database.path).unwrap();
        let display_name = connection
            .query_row(
                "SELECT display_name FROM hedgings WHERE id = '旧策略名称'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap();
        assert_eq!(display_name, "旧策略名称");
    }

    #[tokio::test]
    async fn migrates_spread_threshold_ratios_to_bps_exactly_once() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut record = hedging_record("legacy-spread-threshold", HedgingStatus::Disabled);
        record.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
        record.state.hedging.params = vec![
            Some(Decimal::ONE),
            Some(Decimal::new(5, 3)),
            Some(Decimal::new(-1, 3)),
        ];
        adapter.insert_hedging(record).await.unwrap();
        drop(adapter);

        let connection = Connection::open(&database.path).unwrap();
        connection
            .execute(
                "DELETE FROM control_migrations WHERE id = ?1",
                params![SPREAD_THRESHOLD_BPS_MIGRATION],
            )
            .unwrap();
        drop(connection);

        let migrated = database.adapter();
        let params = migrated
            .load_hedging("legacy-spread-threshold")
            .await
            .unwrap()
            .unwrap()
            .state
            .hedging
            .params;
        assert_eq!(
            params,
            vec![
                Some(Decimal::ONE),
                Some(Decimal::from(50_u32)),
                Some(Decimal::from(-10_i32)),
            ]
        );
        drop(migrated);

        let reopened = database.adapter();
        assert_eq!(
            reopened
                .load_hedging("legacy-spread-threshold")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .params,
            params
        );
    }

    #[tokio::test]
    async fn active_hedgings_allow_shared_legs_but_reject_duplicate_combinations() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let first = hedging_record("btc-one", HedgingStatus::Running);
        adapter.insert_hedging(first.clone()).await.unwrap();
        assert_eq!(
            adapter.load_hedging("btc-one").await.unwrap(),
            Some(first.clone())
        );

        let mut conflicting = hedging_record("btc-two", HedgingStatus::ReduceOnly);
        conflicting.state.hedging.short = HedgingLeg {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "ETH-USDT-SWAP".into(),
            account_id: "okx-main".into(),
        };
        conflicting.state.keyword = "btc|eth|btcusdt|eth-usdt-swap".into();
        adapter.insert_hedging(conflicting).await.unwrap();
        let duplicate = hedging_record("btc-duplicate", HedgingStatus::ReduceOnly);
        assert!(matches!(
            adapter.insert_hedging(duplicate).await,
            Err(ControlStateError::Conflict(_))
        ));

        let mut cross_role = hedging_record("btc-cross-role", HedgingStatus::ReduceOnly);
        cross_role.state.hedging.long = first.state.hedging.short.clone();
        cross_role.state.hedging.short = HedgingLeg {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "ETH-USDT-SWAP".into(),
            account_id: "okx-main".into(),
        };
        cross_role.state.keyword = "btc|eth|btcusdt|eth-usdt-swap".into();
        adapter.insert_hedging(cross_role).await.unwrap();

        let mut disabled = hedging_record("btc-disabled", HedgingStatus::Disabled);
        disabled.state.hedging.long = first.state.hedging.long.clone();
        disabled.state.hedging.short = first.state.hedging.short.clone();
        disabled.state.keyword = "btc|eth|btcusdt|eth-usdt-swap".into();
        adapter.insert_hedging(disabled.clone()).await.unwrap();
        // A stale opening configuration and an already active duplicate must not reject a
        // manual close. It changes only the close target/status, preserving all configuration.
        disabled.state.hedging.params = vec![None];
        Connection::open(&database.path)
            .unwrap()
            .execute(
                "UPDATE hedgings SET payload_json = ?1 WHERE id = ?2",
                params![
                    serde_json::to_string(&disabled.state.hedging).unwrap(),
                    disabled.state.hedging.id
                ],
            )
            .unwrap();
        let closed = adapter.close_hedging("btc-disabled").await.unwrap();
        assert_eq!(closed.hedging.status, HedgingStatus::ReduceOnly);
        assert_eq!(closed.hedging.quantity, Decimal::ZERO);
        assert_eq!(closed.hedging.params, vec![None]);
        assert_eq!(closed.hedging.long, disabled.state.hedging.long);
        assert_eq!(
            adapter
                .load_hedging("btc-disabled")
                .await
                .unwrap()
                .unwrap()
                .execution,
            disabled.execution
        );
    }

    #[tokio::test]
    async fn hedging_query_matches_arbitern_filters_escaping_and_composite_cursor() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        for (id, created_at_ns, keyword) in [
            ("hedging-b", 20, "btc_literal"),
            ("hedging-a", 20, "btc%literal"),
            ("hedging-c", 10, "eth"),
        ] {
            let mut record = hedging_record(id, HedgingStatus::Disabled);
            record.state.hedging.created_at_ns = created_at_ns;
            record.state.keyword = keyword.into();
            adapter.insert_hedging(record).await.unwrap();
        }

        let first = adapter
            .query_hedgings(HedgingQuery {
                search: "%".into(),
                strategy: Some(MANUAL_STRATEGY_ID.into()),
                statuses: vec![HedgingStatus::Disabled],
                cursor: None,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(first.items[0].state.hedging.id, "hedging-a");
        assert_eq!(first.cursor, None);

        let page = adapter
            .query_hedgings(HedgingQuery {
                search: "btc".into(),
                strategy: None,
                statuses: vec![HedgingStatus::Disabled],
                cursor: None,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(page.items[0].state.hedging.id, "hedging-a");
        assert_eq!(
            page.cursor,
            Some(HedgingCursor {
                created_at_ns: 20,
                id: "hedging-a".into(),
            })
        );
        let second = adapter
            .query_hedgings(HedgingQuery {
                search: "btc".into(),
                strategy: None,
                statuses: vec![HedgingStatus::Disabled],
                cursor: page.cursor,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(second.items[0].state.hedging.id, "hedging-b");
        assert_eq!(second.cursor, None);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn hedging_update_can_swap_legs_and_resets_written_notional() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut inserted = hedging_record("btc-update", HedgingStatus::Running);
        inserted.execution = HedgingExecutionSettings {
            notional: Some(HedgingNotionalExecutionSettings {
                max_position_notional: Decimal::from(200_u32),
            }),
            long_slippage_ticks: 7,
            short_slippage_ticks: 7,
            ..HedgingExecutionSettings::default()
        };
        adapter.insert_hedging(inserted.clone()).await.unwrap();
        let adjustment = Adjustment {
            id: "adjustment-before-update".into(),
            hedging: "btc-update".into(),
            strategy: Some(MANUAL_STRATEGY_ID.into()),
            expression: "#0".into(),
            notional: Decimal::from(100_u32),
            quantity: Decimal::new(1, 3),
            timestamp_ns: 2,
        };
        assert!(
            adapter
                .write_hedging_target(HedgingTargetUpdate {
                    hedging: "btc-update".into(),
                    expected_strategy: MANUAL_STRATEGY_ID.into(),
                    written_notional: Decimal::from(100_u32),
                    quantity: Decimal::new(1, 3),
                    adjustment,
                })
                .await
                .unwrap()
        );
        let renamed = adapter
            .rename_hedging("btc-update", "BTC renamed".into(), "btc|renamed".into())
            .await
            .unwrap();
        assert_eq!(renamed.hedging.id, "btc-update");
        assert_eq!(renamed.display_name, "BTC renamed");
        assert_eq!(renamed.written_notional, Some(Decimal::from(100_u32)));

        let updated = adapter
            .update_hedging(
                HedgingUpdate {
                    id: "btc-update".into(),
                    display_name: "BTC updated".into(),
                    long: inserted.state.hedging.short.clone(),
                    short: inserted.state.hedging.long.clone(),
                    scale: Decimal::new(2, 0),
                    quantity: Decimal::new(3, 3),
                    status: HedgingStatus::ReduceOnly,
                    strategy: MANUAL_STRATEGY_ID.into(),
                    params: vec![Some(Decimal::from(80_u32))],
                    position_ladder: None,
                    execution: HedgingExecutionSettings {
                        notional: Some(HedgingNotionalExecutionSettings {
                            max_position_notional: Decimal::from(300_u32),
                        }),
                        long_slippage_ticks: 9,
                        short_slippage_ticks: 9,
                        ..HedgingExecutionSettings::default()
                    },
                },
                "btc|updated".into(),
            )
            .await
            .unwrap();
        assert_eq!(updated.display_name, "BTC updated");
        assert_eq!(updated.written_notional, None);
        let record = adapter.load_hedging("btc-update").await.unwrap().unwrap();
        assert_eq!(record.state.hedging.quantity, Decimal::new(3, 3));
        assert_eq!(record.state.hedging.scale, Decimal::new(2, 0));
        assert_eq!(record.state.hedging.long, inserted.state.hedging.short);
        assert_eq!(record.state.hedging.short, inserted.state.hedging.long);
        assert_eq!(record.state.display_name, "BTC updated");
        assert_eq!(record.state.written_notional, None);
        let renamed = adapter
            .query_hedgings(HedgingQuery {
                search: "updated".into(),
                strategy: None,
                statuses: Vec::new(),
                cursor: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(renamed.items.len(), 1);
        assert_eq!(renamed.items[0].state.hedging.id, "btc-update");
        assert_eq!(
            record.execution,
            HedgingExecutionSettings {
                notional: Some(HedgingNotionalExecutionSettings {
                    max_position_notional: Decimal::from(300_u32),
                }),
                long_slippage_ticks: 9,
                short_slippage_ticks: 9,
                ..HedgingExecutionSettings::default()
            }
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // One persistent record across insert, update, reopen, and clear.
    async fn hedging_round_trips_amount_execution_settings_and_position_ladder() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut record = hedging_record("btc-amount", HedgingStatus::Running);
        let notional = HedgingNotionalExecutionSettings {
            max_position_notional: Decimal::from(2_000_u32),
        };
        let ladder = PositionLadder {
            open: vec![PositionLadderStep {
                threshold: Decimal::new(123_456_789_012_345_678, 18),
                target_notional: Decimal::new(1_000_000_000_000_000_001, 18),
            }],
            close: vec![PositionLadderStep {
                threshold: Decimal::new(45_678_901_234_567_890, 18),
                target_notional: Decimal::new(999_999_999_999_999_999, 18),
            }],
        };
        record.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
        record.state.hedging.params = vec![
            Some(notional.max_position_notional),
            Some(Decimal::from(100_u32)),
            Some(Decimal::from(80_u32)),
        ];
        record.state.hedging.position_ladder = Some(ladder.clone());
        record.execution = HedgingExecutionSettings {
            min_order_notional: Decimal::new(1234, 2),
            max_order_notional: Decimal::new(3456, 2),
            mode: arb_domain::TradingMode::Slow,
            notional: Some(notional),
            long_slippage_ticks: 5,
            short_slippage_ticks: 5,
            long_leverage: Some(Decimal::ONE),
            short_leverage: Some(Decimal::from(10)),
            ..HedgingExecutionSettings::default()
        };
        adapter.insert_hedging(record).await.unwrap();

        let loaded = adapter.load_hedging("btc-amount").await.unwrap().unwrap();
        assert_eq!(loaded.execution.mode, arb_domain::TradingMode::Slow);
        assert_eq!(loaded.execution.min_order_notional, Decimal::new(1234, 2));
        assert_eq!(loaded.execution.max_order_notional, Decimal::new(3456, 2));
        assert_eq!(loaded.execution.notional, Some(notional));
        assert_eq!(loaded.execution.long_leverage, Some(Decimal::ONE));
        assert_eq!(loaded.execution.short_leverage, Some(Decimal::from(10)));
        assert_eq!(loaded.state.hedging.position_ladder, Some(ladder.clone()));

        let replacement = PositionLadder {
            open: vec![PositionLadderStep {
                threshold: Decimal::new(223_456_789_012_345_678, 18),
                target_notional: Decimal::new(1_500_000_000_000_000_001, 18),
            }],
            close: Vec::new(),
        };
        adapter
            .update_hedging(
                HedgingUpdate {
                    id: loaded.state.hedging.id.clone(),
                    display_name: "BTC amount updated".into(),
                    long: loaded.state.hedging.long.clone(),
                    short: loaded.state.hedging.short.clone(),
                    scale: loaded.state.hedging.scale,
                    quantity: loaded.state.hedging.quantity,
                    status: loaded.state.hedging.status,
                    strategy: loaded.state.hedging.strategy.clone(),
                    params: loaded.state.hedging.params.clone(),
                    position_ladder: Some(replacement.clone()),
                    execution: loaded.execution,
                },
                "btc|amount|updated".into(),
            )
            .await
            .unwrap();
        assert_eq!(
            adapter
                .load_hedging("btc-amount")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .position_ladder,
            Some(replacement.clone())
        );

        drop(adapter);
        let reopened = database.adapter();
        let reopened_record = reopened.load_hedging("btc-amount").await.unwrap().unwrap();
        assert_eq!(
            reopened_record.state.hedging.position_ladder,
            Some(replacement)
        );

        reopened
            .update_hedging(
                HedgingUpdate {
                    id: reopened_record.state.hedging.id.clone(),
                    display_name: reopened_record.state.display_name.clone(),
                    long: reopened_record.state.hedging.long.clone(),
                    short: reopened_record.state.hedging.short.clone(),
                    scale: reopened_record.state.hedging.scale,
                    quantity: reopened_record.state.hedging.quantity,
                    status: reopened_record.state.hedging.status,
                    strategy: reopened_record.state.hedging.strategy.clone(),
                    params: reopened_record.state.hedging.params.clone(),
                    position_ladder: None,
                    execution: reopened_record.execution,
                },
                "btc|amount|updated".into(),
            )
            .await
            .unwrap();
        assert_eq!(
            reopened
                .load_hedging("btc-amount")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .position_ladder,
            None
        );
    }

    #[tokio::test]
    async fn target_write_and_adjustment_are_atomic_and_adjustment_survives_hedging_delete() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        adapter
            .insert_hedging(hedging_record("btc-target", HedgingStatus::Running))
            .await
            .unwrap();
        let adjustment = Adjustment {
            id: "adjustment-one".into(),
            hedging: "btc-target".into(),
            strategy: Some(MANUAL_STRATEGY_ID.into()),
            expression: "#0".into(),
            notional: Decimal::from(100_u32),
            quantity: Decimal::new(1, 3),
            timestamp_ns: 2,
        };
        assert!(
            adapter
                .write_hedging_target(HedgingTargetUpdate {
                    hedging: "btc-target".into(),
                    expected_strategy: MANUAL_STRATEGY_ID.into(),
                    written_notional: Decimal::from(100_u32),
                    quantity: Decimal::new(1, 3),
                    adjustment: adjustment.clone(),
                })
                .await
                .unwrap()
        );
        assert_eq!(
            adapter
                .load_hedging("btc-target")
                .await
                .unwrap()
                .unwrap()
                .state
                .written_notional,
            Some(Decimal::from(100_u32))
        );
        assert_eq!(
            adapter
                .list_adjustments(Some("btc-target"), 10)
                .await
                .unwrap(),
            vec![adjustment.clone()]
        );

        adapter
            .update_hedging(
                HedgingUpdate {
                    id: "btc-target".into(),
                    display_name: "BTC target".into(),
                    long: hedging_record("target-legs", HedgingStatus::Disabled)
                        .state
                        .hedging
                        .long,
                    short: hedging_record("target-legs", HedgingStatus::Disabled)
                        .state
                        .hedging
                        .short,
                    scale: Decimal::ONE,
                    quantity: Decimal::ONE,
                    status: HedgingStatus::ReduceOnly,
                    strategy: MANUAL_STRATEGY_ID.into(),
                    params: vec![Some(Decimal::from(100_u32))],
                    position_ladder: None,
                    execution: HedgingExecutionSettings::default(),
                },
                "btc|target".into(),
            )
            .await
            .unwrap();
        let mut rejected = adjustment.clone();
        rejected.id = "adjustment-two".into();
        rejected.notional = Decimal::from(120_u32);
        rejected.quantity = Decimal::new(12, 4);
        assert!(
            !adapter
                .write_hedging_target(HedgingTargetUpdate {
                    hedging: "btc-target".into(),
                    expected_strategy: MANUAL_STRATEGY_ID.into(),
                    written_notional: Decimal::from(120_u32),
                    quantity: Decimal::new(12, 4),
                    adjustment: rejected,
                })
                .await
                .unwrap()
        );
        assert_eq!(adapter.list_adjustments(None, 10).await.unwrap().len(), 1);

        adapter.delete_hedging("btc-target").await.unwrap();
        adapter.delete_hedging("btc-target").await.unwrap();
        assert!(adapter.load_hedging("btc-target").await.unwrap().is_none());
        assert_eq!(
            adapter.list_adjustments(None, 10).await.unwrap(),
            vec![adjustment]
        );
        let connection = adapter.open_connection().unwrap();
        assert!(
            connection
                .execute("DELETE FROM adjustments WHERE id = 'adjustment-one'", [],)
                .is_err()
        );
    }

    #[tokio::test]
    async fn adjustments_use_arbitern_timestamp_and_id_cursor_order() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        adapter
            .insert_hedging(hedging_record("cursor-target", HedgingStatus::Running))
            .await
            .unwrap();
        for (id, notional) in [
            ("adjustment-b", Decimal::from(100_u32)),
            ("adjustment-a", Decimal::from(120_u32)),
        ] {
            adapter
                .write_hedging_target(HedgingTargetUpdate {
                    hedging: "cursor-target".into(),
                    expected_strategy: MANUAL_STRATEGY_ID.into(),
                    written_notional: notional,
                    quantity: Decimal::ONE,
                    adjustment: Adjustment {
                        id: id.into(),
                        hedging: "cursor-target".into(),
                        strategy: Some(MANUAL_STRATEGY_ID.into()),
                        expression: "#0".into(),
                        notional,
                        quantity: Decimal::ONE,
                        timestamp_ns: 2,
                    },
                })
                .await
                .unwrap();
        }

        let first = adapter
            .query_adjustments(AdjustmentQuery {
                scope: AdjustmentScope::Hedging("cursor-target".into()),
                cursor: None,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(first.items[0].id, "adjustment-a");
        let second = adapter
            .query_adjustments(AdjustmentQuery {
                scope: AdjustmentScope::Hedging("cursor-target".into()),
                cursor: first.cursor,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(second.items[0].id, "adjustment-b");
        assert!(second.cursor.is_none());
    }

    #[tokio::test]
    async fn forced_reduction_uses_runtime_target_is_idempotent_and_enters_reduce_only() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let mut record = hedging_record("forced-reduction", HedgingStatus::Running);
        record.state.hedging.quantity = Decimal::new(5, 0);
        adapter.insert_hedging(record).await.unwrap();
        assert!(
            adapter
                .write_hedging_target(HedgingTargetUpdate {
                    hedging: "forced-reduction".into(),
                    expected_strategy: MANUAL_STRATEGY_ID.into(),
                    written_notional: Decimal::new(1_000, 0),
                    quantity: Decimal::new(5, 0),
                    adjustment: Adjustment {
                        id: "forced-seed-adjustment".into(),
                        hedging: "forced-reduction".into(),
                        strategy: Some(MANUAL_STRATEGY_ID.into()),
                        expression: "#0".into(),
                        notional: Decimal::new(1_000, 0),
                        quantity: Decimal::new(5, 0),
                        timestamp_ns: 2,
                    },
                })
                .await
                .unwrap()
        );
        let reduction = ForcedHedgingReduction {
            event_id: "forced-event-one".into(),
            hedging: "forced-reduction".into(),
            // Runtime Formula target may be newer than the control-row quantity.
            target_quantity: Decimal::new(7, 0),
            quantity: Decimal::new(2, 0),
            timestamp_ns: 10,
        };

        let updated = adapter
            .apply_forced_hedging_reduction(reduction.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.hedging.quantity, Decimal::new(5, 0));
        assert_eq!(updated.hedging.status, HedgingStatus::ReduceOnly);
        assert_eq!(updated.written_notional, None);
        assert!(
            adapter
                .apply_forced_hedging_reduction(reduction)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            adapter
                .load_hedging("forced-reduction")
                .await
                .unwrap()
                .unwrap()
                .state
                .hedging
                .quantity,
            Decimal::new(5, 0)
        );

        adapter.delete_hedging("forced-reduction").await.unwrap();
        let mut grid_record = hedging_record("forced-grid", HedgingStatus::Running);
        grid_record.state.hedging.quantity = Decimal::new(10_000_000_000_009, 13);
        adapter.insert_hedging(grid_record).await.unwrap();
        let grid_updated = adapter
            .apply_forced_hedging_reduction(ForcedHedgingReduction {
                event_id: "forced-grid-event".into(),
                hedging: "forced-grid".into(),
                target_quantity: Decimal::new(10_000_000_000_009, 13),
                quantity: Decimal::new(666_666_666_667, 12),
                timestamp_ns: 11,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            grid_updated.hedging.quantity,
            Decimal::new(333_333_333_333, 12)
        );
    }

    #[tokio::test]
    async fn legacy_pair_definition_is_not_relabelled_as_a_arbitern_hedging() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let definition = hedging_record("legacy-source", HedgingStatus::Running);
        let definition = PairDefinition {
            id: definition.state.hedging.id,
            kind: PairDefinitionKind::Strategy,
            first: PairDefinitionLeg {
                venue: definition.state.hedging.long.venue,
                market_type: definition.state.hedging.long.market_type,
                instrument: definition.state.hedging.long.instrument,
                slippage_ticks: Some(5),
            },
            second: PairDefinitionLeg {
                venue: definition.state.hedging.short.venue,
                market_type: definition.state.hedging.short.market_type,
                instrument: definition.state.hedging.short.instrument,
                slippage_ticks: Some(5),
            },
            target_position: Some(Decimal::ONE),
            entry_threshold_bps: Some(Decimal::from(10_u32)),
            exit_threshold_bps: Some(Decimal::ZERO),
            key_spread_threshold_bps: None,
            regression_ratio: None,
            created_at_ns: 1,
        };
        adapter.insert_pair_definition(definition).await.unwrap();
        assert!(adapter.list_hedgings().await.unwrap().is_empty());
    }

    fn episode_seed(id: &str, hedging: &str) -> Episode {
        Episode::open(
            id.into(),
            hedging.into(),
            HedgingLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                account_id: "okx-main".into(),
            },
            HedgingLeg {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                account_id: "binance-main".into(),
            },
            1_000,
        )
    }

    fn episode_fill(
        event_id: &str,
        episode: &str,
        leg: EpisodeLeg,
        quantity: Decimal,
    ) -> EpisodeFill {
        let (venue, account_id, market_type, instrument) = match leg {
            EpisodeLeg::Long => (Venue::Okx, "okx-main", MarketType::Swap, "BTC-USDT-SWAP"),
            EpisodeLeg::Short => (
                Venue::Binance,
                "binance-main",
                MarketType::UsdmFutures,
                "BTCUSDT",
            ),
        };
        EpisodeFill {
            event_id: event_id.into(),
            episode: episode.into(),
            leg,
            fill: TradeFill {
                account: AccountScope {
                    venue,
                    account_id: account_id.into(),
                },
                market_type,
                instrument: instrument.into(),
                fill_id: format!("native-{event_id}"),
                venue_order_id: format!("order-{event_id}"),
                client_order_id: None,
                signed_quantity: quantity,
                price: Decimal::new(100, 0),
                fee_asset: Some("USDT".into()),
                fee: Some(Decimal::new(-1, 1)),
                liquidity: LiquidityRole::Taker,
                cause: AccountOrderCause::Regular,
                timestamp_ns: 1_100,
                source: "test".into(),
            },
            scale: Some(Decimal::new(2, 0)),
            fee_quote: Some(Decimal::new(-1, 1)),
            base_fee: Decimal::ZERO,
            reason: arb_domain::AccountOrderCause::Regular,
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn assert_episode_read_models(adapter: &SqlitePersistenceAdapter) {
        assert_eq!(
            adapter
                .list_episode_fills("episode-one", 10)
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            adapter
                .list_episode_fundings("episode-one", 10)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            adapter
                .list_episodes(None, &[EpisodeStatus::Open], 10)
                .await
                .unwrap()
                .len(),
            1
        );

        let episode_page = adapter
            .query_episodes(EpisodeQuery {
                search: "btcusdt".into(),
                statuses: vec![EpisodeStatus::Open],
                hedging: None,
                cursor: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(episode_page.items.len(), 1);
        assert!(episode_page.cursor.is_none());

        let first_fill_page = adapter
            .query_episode_fills(
                "episode-one",
                EpisodeEventQuery {
                    cursor: None,
                    limit: 1,
                },
            )
            .await
            .unwrap();
        assert_eq!(first_fill_page.items[0].leg, EpisodeLeg::Short);
        assert_eq!(
            first_fill_page
                .cursor
                .as_ref()
                .map(|cursor| cursor.id.as_str()),
            Some("native-fill-short")
        );
        let second_fill_page = adapter
            .query_episode_fills(
                "episode-one",
                EpisodeEventQuery {
                    cursor: first_fill_page.cursor,
                    limit: 1,
                },
            )
            .await
            .unwrap();
        assert_eq!(second_fill_page.items[0].leg, EpisodeLeg::Long);
        assert!(second_fill_page.cursor.is_none());

        let funding_page = adapter
            .query_episode_fundings(
                "episode-one",
                EpisodeEventQuery {
                    cursor: None,
                    limit: 20,
                },
            )
            .await
            .unwrap();
        assert_eq!(funding_page.items.len(), 1);
        assert!(funding_page.cursor.is_none());

        let hedging_fills = adapter
            .query_hedging_fills(
                "hedging-one",
                EpisodeEventQuery {
                    cursor: None,
                    limit: 20,
                },
            )
            .await
            .unwrap();
        assert_eq!(hedging_fills.items.len(), 2);
        let hedging_fundings = adapter
            .query_hedging_fundings(
                "hedging-one",
                EpisodeEventQuery {
                    cursor: None,
                    limit: 20,
                },
            )
            .await
            .unwrap();
        assert_eq!(hedging_fundings.items.len(), 1);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn episode_projection_is_idempotent_queryable_and_stateful() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let seed = episode_seed("episode-one", "hedging-one");
        let long = episode_fill("fill-long", &seed.id, EpisodeLeg::Long, Decimal::ONE);

        let opened = adapter
            .record_episode_fill(seed.clone(), long.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(opened.status, EpisodeStatus::Open);
        assert_eq!(opened.long_count, 1);
        assert!(
            adapter
                .record_episode_fill(seed.clone(), long)
                .await
                .unwrap()
                .is_none()
        );

        let short = episode_fill(
            "fill-short",
            &seed.id,
            EpisodeLeg::Short,
            Decimal::new(-2, 0),
        );
        let two_legs = adapter
            .record_episode_fill(seed, short)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(two_legs.long_count, 1);
        assert_eq!(two_legs.short_count, 1);

        let funded = adapter
            .record_episode_funding(EpisodeFunding {
                revision: 0,
                event_id: "funding-one".into(),
                episode: "episode-one".into(),
                leg: EpisodeLeg::Short,
                payment_id: "payment-one".into(),
                asset: "USDT".into(),
                amount: Decimal::new(-5, 1),
                amount_quote: Some(Decimal::new(-5, 1)),
                timestamp_ns: 1_200,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(funded.short_funding, Some(Decimal::new(-5, 1)));

        assert_episode_read_models(&adapter).await;

        let settling = adapter
            .begin_episode_settling("episode-one", 2_000)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settling.status, EpisodeStatus::Settling);
        let history_fill = episode_fill(
            "history-fill-long",
            "episode-one",
            EpisodeLeg::Long,
            Decimal::new(3, 0),
        );
        let history_funding = EpisodeFunding {
            revision: 0,
            event_id: "history-funding-long".into(),
            episode: "episode-one".into(),
            leg: EpisodeLeg::Long,
            payment_id: "history-payment-long".into(),
            asset: "USDT".into(),
            amount: Decimal::new(2, 1),
            amount_quote: None,
            timestamp_ns: 1_300,
        };
        for _ in 0..2 {
            adapter
                .append_settling_history(
                    "episode-one",
                    vec![history_fill.clone()],
                    vec![history_funding.clone()],
                )
                .await
                .unwrap();
        }
        let settling = adapter.get_episode("episode-one").await.unwrap().unwrap();
        assert_eq!(settling.status, EpisodeStatus::Settling);
        assert_eq!(settling.long_count, 1);
        assert_eq!(settling.short_count, 1);
        assert_eq!(
            adapter
                .query_episode_fills(
                    "episode-one",
                    EpisodeEventQuery {
                        cursor: None,
                        limit: 20,
                    },
                )
                .await
                .unwrap()
                .items
                .len(),
            3
        );
        assert_eq!(
            adapter
                .query_episode_fundings(
                    "episode-one",
                    EpisodeEventQuery {
                        cursor: None,
                        limit: 20,
                    },
                )
                .await
                .unwrap()
                .items
                .len(),
            2
        );
        let closed = adapter
            .close_episode("episode-one", Decimal::new(101, 0), Decimal::new(99, 0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(closed.status, EpisodeStatus::Closed);
        assert_eq!(closed.close_time_ns, Some(2_000));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // One two-round timeline verifies replay and current facts together.
    async fn late_previous_episode_events_do_not_enter_a_new_open_episode() {
        let database = TestDatabase::new();
        let adapter = database.adapter();

        let previous = episode_seed("episode-previous", "hedging-late-events");
        adapter
            .record_episode_fill(
                previous.clone(),
                episode_fill(
                    "previous-fill",
                    &previous.id,
                    EpisodeLeg::Long,
                    Decimal::ONE,
                ),
            )
            .await
            .unwrap();
        adapter
            .begin_episode_settling(&previous.id, 2_000)
            .await
            .unwrap();
        adapter
            .close_episode(&previous.id, Decimal::new(101, 0), Decimal::new(99, 0))
            .await
            .unwrap();

        let mut current = episode_seed("episode-current", "hedging-late-events");
        current.open_time_ns = 3_100;
        let mut current_fill =
            episode_fill("current-fill", &current.id, EpisodeLeg::Long, Decimal::ONE);
        current_fill.fill.timestamp_ns = 3_100;
        let current = adapter
            .record_episode_fill(current, current_fill)
            .await
            .unwrap()
            .unwrap();

        let mut earlier_current_seed = episode_seed("earlier-current-seed", "hedging-late-events");
        earlier_current_seed.open_time_ns = 3_050;
        let mut earlier_current_fill = episode_fill(
            "earlier-current-fill",
            &earlier_current_seed.id,
            EpisodeLeg::Short,
            Decimal::new(-1, 0),
        );
        earlier_current_fill.fill.timestamp_ns = 3_050;
        adapter
            .record_episode_fill(earlier_current_seed, earlier_current_fill)
            .await
            .unwrap()
            .unwrap();

        let mut previous_fill = episode_fill(
            "late-previous-fill",
            "late-previous-seed",
            EpisodeLeg::Long,
            Decimal::new(2, 0),
        );
        previous_fill.fill.timestamp_ns = 1_900;
        let mut previous_seed = episode_seed("late-previous-seed", "hedging-late-events");
        previous_seed.open_time_ns = 1_900;
        assert!(
            adapter
                .record_episode_fill(previous_seed, previous_fill)
                .await
                .unwrap()
                .is_none()
        );

        assert!(
            adapter
                .record_episode_funding(EpisodeFunding {
                    revision: 0,
                    event_id: "late-previous-funding".into(),
                    episode: current.id.clone(),
                    leg: EpisodeLeg::Long,
                    payment_id: "late-previous-payment".into(),
                    asset: "USDT".into(),
                    amount: Decimal::ONE,
                    amount_quote: Some(Decimal::ONE),
                    timestamp_ns: 1_900,
                })
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            adapter
                .record_episode_funding(EpisodeFunding {
                    revision: 0,
                    event_id: "current-funding".into(),
                    episode: current.id.clone(),
                    leg: EpisodeLeg::Long,
                    payment_id: "current-payment".into(),
                    asset: "USDT".into(),
                    amount: Decimal::new(2, 0),
                    amount_quote: Some(Decimal::new(2, 0)),
                    timestamp_ns: 3_200,
                })
                .await
                .unwrap()
                .is_some()
        );

        let current = adapter.get_episode(&current.id).await.unwrap().unwrap();
        assert_eq!(current.long_count, 1);
        assert_eq!(current.short_count, 1);
        assert_eq!(current.long_funding, Some(Decimal::new(2, 0)));
        assert_eq!(
            adapter
                .list_episode_fills(&current.id, 10)
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            adapter
                .list_episode_fundings(&current.id, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn count_episodes_counts_all_states_for_exact_hedging() {
        let database = TestDatabase::new();
        let adapter = database.adapter();

        assert_eq!(adapter.count_episodes("hedging-count").await.unwrap(), 0);

        let settling = episode_seed("episode-count-settling", "hedging-count");
        adapter
            .record_episode_fill(
                settling.clone(),
                episode_fill(
                    "count-settling-fill",
                    &settling.id,
                    EpisodeLeg::Long,
                    Decimal::ONE,
                ),
            )
            .await
            .unwrap();
        adapter
            .begin_episode_settling(&settling.id, 1_000)
            .await
            .unwrap();

        let closed = episode_seed("episode-count-closed", "hedging-count");
        adapter
            .record_episode_fill(
                closed.clone(),
                episode_fill(
                    "count-closed-fill",
                    &closed.id,
                    EpisodeLeg::Long,
                    Decimal::ONE,
                ),
            )
            .await
            .unwrap();
        adapter
            .begin_episode_settling(&closed.id, 1_000)
            .await
            .unwrap();
        adapter
            .close_episode(&closed.id, Decimal::new(101, 0), Decimal::new(99, 0))
            .await
            .unwrap();

        let open = episode_seed("episode-count-open", "hedging-count");
        adapter
            .record_episode_fill(
                open.clone(),
                episode_fill("count-open-fill", &open.id, EpisodeLeg::Long, Decimal::ONE),
            )
            .await
            .unwrap();

        let other = episode_seed("episode-count-other", "hedging-other");
        adapter
            .record_episode_fill(
                other.clone(),
                episode_fill(
                    "count-other-fill",
                    &other.id,
                    EpisodeLeg::Long,
                    Decimal::ONE,
                ),
            )
            .await
            .unwrap();

        assert_eq!(adapter.count_episodes("hedging-count").await.unwrap(), 3);
        assert_eq!(adapter.count_episodes("hedging-other").await.unwrap(), 1);
        assert_eq!(adapter.count_episodes("missing").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn empty_episode_delete_does_not_remove_a_filled_episode() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let filled = episode_seed("episode-filled", "hedging-filled");
        adapter
            .record_episode_fill(
                filled.clone(),
                episode_fill("filled-event", &filled.id, EpisodeLeg::Long, Decimal::ONE),
            )
            .await
            .unwrap();
        assert!(!adapter.delete_empty_episode(&filled.id).await.unwrap());
        assert!(adapter.get_episode(&filled.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn episode_finalization_atomically_replaces_projected_history() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let seed = episode_seed("episode-final", "hedging-final");
        let old_fill = episode_fill("old-fill", &seed.id, EpisodeLeg::Long, Decimal::ONE);
        adapter
            .record_episode_fill(seed.clone(), old_fill)
            .await
            .unwrap();
        adapter
            .record_episode_funding(EpisodeFunding {
                revision: 0,
                event_id: "old-funding".into(),
                episode: seed.id.clone(),
                leg: EpisodeLeg::Long,
                payment_id: "old-payment".into(),
                asset: "USDT".into(),
                amount: Decimal::ONE,
                amount_quote: Some(Decimal::ONE),
                timestamp_ns: 1_200,
            })
            .await
            .unwrap();
        adapter
            .begin_episode_settling(&seed.id, 2_000)
            .await
            .unwrap();

        let new_fill = episode_fill(
            "authoritative-fill",
            &seed.id,
            EpisodeLeg::Long,
            Decimal::new(2, 0),
        );
        let mut rebuilt = seed;
        rebuilt.begin_settling(2_000);
        rebuilt.apply_fill(&new_fill);
        rebuilt.close(Decimal::new(101, 0), Decimal::ONE);
        let closed = adapter
            .finalize_episode(rebuilt, vec![new_fill], Vec::new())
            .await
            .unwrap()
            .unwrap();

        assert_eq!(closed.status, EpisodeStatus::Closed);
        assert_eq!(closed.long_open_quantity, Decimal::new(2, 0));
        let fills = adapter
            .list_episode_fills("episode-final", 10)
            .await
            .unwrap();
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].event_id, "authoritative-fill");
        assert!(
            adapter
                .list_episode_fundings("episode-final", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn episode_finalization_does_not_replace_a_newer_funding_revision() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let seed = episode_seed(
            "episode-final-funding-revision",
            "hedging-final-funding-revision",
        );
        let old_fill = episode_fill(
            "revision-old-fill",
            &seed.id,
            EpisodeLeg::Long,
            Decimal::ONE,
        );
        adapter
            .record_episode_fill(seed.clone(), old_fill)
            .await
            .unwrap();
        let original = EpisodeFunding {
            revision: 0,
            event_id: "revision-funding".into(),
            episode: seed.id.clone(),
            leg: EpisodeLeg::Long,
            payment_id: "revision-payment".into(),
            asset: "USDT".into(),
            amount: Decimal::ONE,
            amount_quote: Some(Decimal::ONE),
            timestamp_ns: 1_200,
        };
        adapter
            .record_episode_funding(original.clone())
            .await
            .unwrap()
            .unwrap();
        adapter
            .begin_episode_settling(&seed.id, 2_000)
            .await
            .unwrap()
            .unwrap();
        let latest = EpisodeFunding {
            revision: 1,
            amount: Decimal::new(2, 0),
            amount_quote: Some(Decimal::new(2, 0)),
            ..original.clone()
        };
        adapter
            .record_episode_funding(latest.clone())
            .await
            .unwrap()
            .unwrap();

        let authoritative_fill = episode_fill(
            "revision-authoritative-fill",
            &seed.id,
            EpisodeLeg::Long,
            Decimal::new(2, 0),
        );
        let mut stale = Episode::open(
            seed.id.clone(),
            seed.hedging.clone(),
            seed.long.clone(),
            seed.short.clone(),
            seed.open_time_ns,
        );
        stale.begin_settling(2_000);
        stale.apply_fill(&authoritative_fill);
        stale.apply_funding(&original);
        stale.close(Decimal::new(101, 0), Decimal::ONE);
        assert!(
            adapter
                .finalize_episode(stale, vec![authoritative_fill.clone()], vec![original])
                .await
                .unwrap()
                .is_none()
        );
        let settling = adapter.get_episode(&seed.id).await.unwrap().unwrap();
        assert_eq!(settling.status, EpisodeStatus::Settling);
        assert_eq!(settling.long_funding, Some(Decimal::new(2, 0)));
        let saved = adapter.list_episode_fundings(&seed.id, 10).await.unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].revision, 1);

        let mut rebuilt = Episode::open(
            seed.id.clone(),
            seed.hedging.clone(),
            seed.long.clone(),
            seed.short.clone(),
            seed.open_time_ns,
        );
        rebuilt.begin_settling(2_000);
        rebuilt.apply_fill(&authoritative_fill);
        rebuilt.apply_funding(&latest);
        rebuilt.close(Decimal::new(101, 0), Decimal::ONE);
        let closed = adapter
            .finalize_episode(rebuilt, vec![authoritative_fill], vec![latest])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(closed.status, EpisodeStatus::Closed);
        assert_eq!(closed.long_funding, Some(Decimal::new(2, 0)));
        let saved = adapter.list_episode_fundings(&seed.id, 10).await.unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].revision, 1);
    }

    #[tokio::test]
    async fn recent_ledger_query_returns_newest_first() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        adapter
            .append(event("first", 1, order_state(OrderStatus::Pending)))
            .await
            .unwrap();
        adapter
            .append(event("second", 2, order_state(OrderStatus::Open)))
            .await
            .unwrap();

        let recent = adapter.recent(2).await.unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].event.event_id, "second");
        assert_eq!(recent[1].event.event_id, "first");
    }

    #[tokio::test]
    async fn notification_update_preserves_secret_config_and_alias_is_unique() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let notification = Notification {
            id: "notification-one".into(),
            alias: "值班".into(),
            config: NotificationConfig::Lark {
                webhook_url: "https://open.feishu.cn/open-apis/bot/v2/hook/demo".into(),
            },
            cooldown_ms: 60_000,
            disabled: false,
        };
        adapter
            .insert_notification(notification.clone())
            .await
            .unwrap();
        adapter
            .update_notification(NotificationUpdate {
                id: notification.id.clone(),
                alias: "夜班".into(),
                cooldown_ms: 30_000,
                disabled: true,
            })
            .await
            .unwrap();

        let updated = adapter
            .load_notification(&notification.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.alias, "夜班");
        assert_eq!(updated.config, notification.config);
        assert!(updated.disabled);

        let mut conflict = notification;
        conflict.id = "notification-two".into();
        conflict.alias = "夜班".into();
        assert!(matches!(
            adapter.insert_notification(conflict).await,
            Err(OperatorStateError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn access_tokens_store_only_hash_and_support_arbitern_lifecycle() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let token = AccessTokenRecord {
            id: "token-one".into(),
            alias: "agent".into(),
            token_hash: "a".repeat(64),
            created_at_ns: 1_000,
            last_used_at_ns: None,
        };
        adapter.insert_access_token(token.clone()).await.unwrap();
        assert_eq!(
            adapter
                .find_access_token_by_hash(&token.token_hash)
                .await
                .unwrap(),
            Some(token.clone())
        );

        adapter
            .rename_access_token(&token.id, "renamed-agent")
            .await
            .unwrap();
        adapter
            .touch_access_token(&token.id, 61_000_000_000)
            .await
            .unwrap();
        let listed = adapter.list_access_tokens().await.unwrap();
        assert_eq!(listed[0].alias, "renamed-agent");
        assert_eq!(listed[0].last_used_at_ns, Some(61_000_000_000));

        adapter.revoke_access_token(&token.id).await.unwrap();
        assert!(adapter.list_access_tokens().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn logs_are_batched_filtered_cursor_paginated_and_retained() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        adapter
            .append_logs(vec![
                NewOperatorLogRecord {
                    timestamp: 1_000,
                    level: OperatorLogLevel::Info,
                    event: "runtime.ready".into(),
                    trace: None,
                    message: "first".into(),
                    data: None,
                },
                NewOperatorLogRecord {
                    timestamp: 2_000,
                    level: OperatorLogLevel::Warn,
                    event: "account.stream.retry".into(),
                    trace: Some("trace-1".into()),
                    message: "second".into(),
                    data: Some(serde_json::json!({"error": "timeout"})),
                },
                NewOperatorLogRecord {
                    timestamp: 2_000,
                    level: OperatorLogLevel::Error,
                    event: "order.submit.failed".into(),
                    trace: Some("trace-1".into()),
                    message: "third".into(),
                    data: None,
                },
            ])
            .await
            .unwrap();

        let traced = adapter
            .list_logs(OperatorLogQuery {
                levels: vec![OperatorLogLevel::Warn],
                event: Some("account.stream.retry".into()),
                trace: Some("trace-1".into()),
                cursor: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(traced.items.len(), 1);
        assert_eq!(
            traced.items[0].data,
            Some(serde_json::json!({"error": "timeout"}))
        );

        let first = adapter
            .list_logs(OperatorLogQuery {
                levels: vec![OperatorLogLevel::Info, OperatorLogLevel::Warn],
                event: None,
                trace: None,
                cursor: None,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(first.items[0].message, "second");
        let second = adapter
            .list_logs(OperatorLogQuery {
                levels: vec![OperatorLogLevel::Info, OperatorLogLevel::Warn],
                event: None,
                trace: None,
                cursor: first.cursor,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(second.items[0].message, "first");
        assert_eq!(second.cursor, None);

        adapter.delete_logs_before(2_000, &[]).await.unwrap();
        let retained = adapter
            .list_logs(OperatorLogQuery {
                levels: vec![
                    OperatorLogLevel::Error,
                    OperatorLogLevel::Warn,
                    OperatorLogLevel::Info,
                ],
                event: None,
                trace: None,
                cursor: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(retained.items.len(), 2);
        assert!(retained.items.iter().all(|row| row.timestamp == 2_000));
    }

    #[tokio::test]
    async fn legacy_log_table_is_upgraded_without_losing_cause() {
        let database = TestDatabase::new();
        let connection = Connection::open(&database.path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE logs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    timestamp INTEGER NOT NULL,
                    level TEXT NOT NULL,
                    message TEXT NOT NULL,
                    cause TEXT
                );
                INSERT INTO logs (timestamp, level, message, cause)
                VALUES (1000, 'warn', 'legacy retry', 'timeout');",
            )
            .unwrap();
        drop(connection);

        let adapter = database.adapter();
        let page = adapter
            .list_logs(OperatorLogQuery {
                levels: vec![OperatorLogLevel::Warn],
                event: Some("runtime.log".into()),
                trace: None,
                cursor: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].message, "legacy retry");
        assert_eq!(
            page.items[0].data,
            Some(serde_json::json!({"error": "timeout"}))
        );
    }

    #[tokio::test]
    async fn pair_catalog_cache_reopens_and_never_deletes_omitted_rows() {
        let database = TestDatabase::new();
        let adapter = database.adapter();
        let btc = PairCatalogEntry::new(Venue::Binance, MarketType::Spot, "BTCUSDT", "BTC", "USDT");
        let eth = PairCatalogEntry::new(Venue::Binance, MarketType::Spot, "ETHUSDT", "ETH", "USDT");
        adapter
            .upsert_pair_catalog(vec![btc.clone(), eth.clone()], 1_000)
            .await
            .unwrap();

        let mut renamed = btc;
        renamed.name = "Bitcoin/USDT".into();
        adapter
            .upsert_pair_catalog(vec![renamed.clone()], 2_000)
            .await
            .unwrap();

        let reopened = database.adapter();
        let loaded = reopened.load_pair_catalog().await.unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains(&renamed));
        assert!(loaded.contains(&eth));
    }
}
