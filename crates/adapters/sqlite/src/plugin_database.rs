//! Runs bounded, parameter-bound SQL against one plugin's private SQLite file.
//! The supervisor supplies the trusted data directory and owns process and file lifecycle.
//! Core persistence and market data are outside this adapter.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{
    Batch, Connection, ErrorCode, OpenFlags,
    config::DbConfig,
    fallible_iterator::FallibleIterator,
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
    params_from_iter,
    types::{Value as SqlValue, ValueRef},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs, io,
    path::Path,
    time::{Duration, Instant},
};

pub const FILE_NAME: &str = "plugin.sqlite3";
const MAX_DATABASE_BYTES: u32 = 16 * 1024 * 1024;
const MAX_ROWS: usize = 512;
const MAX_BYTES: usize = 48 * 1024;
const MAX_STATEMENTS: usize = 8;
const STATEMENT_TIME: Duration = Duration::from_millis(100);

/// Clears the retired database after an in-place package reinstall.
///
/// # Errors
/// Returns an I/O error if the database or its rollback journal cannot be removed.
pub fn remove(data: &Path) -> io::Result<()> {
    for name in [format!("{FILE_NAME}-journal"), FILE_NAME.to_owned()] {
        match fs::remove_file(data.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Query { statement: Sql },
    Execute { statement: Sql },
    Transaction { statements: Vec<Sql> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sql {
    sql: String,
    params: Vec<Value>,
}

impl Request {
    /// Runs one request against the fixed database path.
    ///
    /// # Errors
    /// Returns a sanitized error for rejected statements and exhausted limits.
    pub fn run(self, data: &Path) -> Result<Value> {
        self.run_inner(data).map_err(|error| {
            if let Some(error) = error.downcast_ref::<rusqlite::Error>() {
                anyhow::anyhow!(match error.sqlite_error_code() {
                    Some(ErrorCode::DiskFull) => "database size quota exceeded",
                    Some(ErrorCode::OperationInterrupted) =>
                        "database statement time limit exceeded",
                    Some(ErrorCode::AuthorizationForStatementDenied) => "database statement denied",
                    _ => "database SQL rejected",
                })
            } else {
                error
            }
        })
    }

    fn run_inner(self, data: &Path) -> Result<Value> {
        let mut conn = Connection::open_with_flags(
            data.join(FILE_NAME),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::ZERO)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY; PRAGMA page_size=4096;")?;
        let page_size: u32 = conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
        let max_pages = MAX_DATABASE_BYTES / page_size;
        let page_limit: u32 =
            conn.pragma_update_and_check(None, "max_page_count", max_pages, |row| row.get(0))?;
        ensure!(page_limit <= max_pages, "database size quota exceeded");
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, 1024 * 1024)?;
        match self {
            Self::Query { statement } => {
                conn.authorizer(Some(authorize))?;
                run_statement(&conn, statement, true)
            }
            Self::Execute { statement } => {
                conn.authorizer(Some(authorize))?;
                run_statement(&conn, statement, false)
            }
            Self::Transaction { statements } => {
                ensure!(
                    (1..=MAX_STATEMENTS).contains(&statements.len()),
                    "invalid database transaction size"
                );
                let tx = conn.transaction()?;
                tx.authorizer(Some(authorize))?;
                let results = statements
                    .into_iter()
                    .map(|sql| run_statement(&tx, sql, false))
                    .collect::<Result<Vec<_>>>();
                tx.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?;
                let results = results?;
                tx.commit()?;
                Ok(Value::Array(results))
            }
        }
    }
}

fn authorize(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Pragma {
            pragma_name,
            pragma_value: None,
        } if ["page_count", "page_size", "user_version"]
            .iter()
            .any(|name| pragma_name.eq_ignore_ascii_case(name)) =>
        {
            Authorization::Allow
        }
        AuthAction::Select
        | AuthAction::Recursive
        | AuthAction::Read { .. }
        | AuthAction::Insert { .. }
        | AuthAction::Update { .. }
        | AuthAction::Delete { .. }
        | AuthAction::CreateTable { .. }
        | AuthAction::DropTable { .. }
        | AuthAction::CreateIndex { .. }
        | AuthAction::DropIndex { .. }
        | AuthAction::CreateView { .. }
        | AuthAction::DropView { .. }
        | AuthAction::CreateTrigger { .. }
        | AuthAction::DropTrigger { .. }
        | AuthAction::AlterTable { .. }
        | AuthAction::Reindex { .. }
        | AuthAction::Analyze { .. } => Authorization::Allow,
        AuthAction::Function { function_name }
            if !function_name.eq_ignore_ascii_case("load_extension") =>
        {
            Authorization::Allow
        }
        _ => Authorization::Deny,
    }
}

fn run_statement(conn: &Connection, input: Sql, query: bool) -> Result<Value> {
    let deadline = Instant::now() + STATEMENT_TIME;
    conn.progress_handler(100, Some(move || Instant::now() >= deadline))?;
    let result = execute(conn, input, query);
    conn.progress_handler(0, None::<fn() -> bool>)?;
    result
}

fn execute(conn: &Connection, input: Sql, query: bool) -> Result<Value> {
    let mut batch = Batch::new(conn, &input.sql);
    let mut statement = batch.next()?.context("missing database statement")?;
    ensure!(batch.next()?.is_none(), "expected one database statement");
    ensure!(
        statement.readonly() == query,
        "wrong database method for statement"
    );
    let params = input
        .params
        .into_iter()
        .map(to_sql)
        .collect::<Result<Vec<_>>>()?;
    let params = params_from_iter(params.iter());
    if !query {
        return Ok(json!({"changes": statement.execute(params)?}));
    }
    let columns = statement.column_count();
    let mut rows = statement.query(params)?;
    let mut values = Vec::new();
    let mut bytes = 2;
    while let Some(row) = rows.next()? {
        ensure!(values.len() < MAX_ROWS, "database row limit exceeded");
        let mut cells = Vec::with_capacity(columns);
        for index in 0..columns {
            let cell = match row.get_ref(index)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(value) => json!(value),
                ValueRef::Real(value) => json!(value),
                ValueRef::Text(value) => {
                    json!(std::str::from_utf8(value).context("invalid database text")?)
                }
                ValueRef::Blob(_) => bail!("database results must contain scalar JSON values"),
            };
            bytes += serde_json::to_vec(&cell)?.len() + 1;
            ensure!(bytes <= MAX_BYTES, "database result byte limit exceeded");
            cells.push(cell);
        }
        bytes += 2;
        values.push(Value::Array(cells));
    }
    ensure!(bytes <= MAX_BYTES, "database result byte limit exceeded");
    Ok(Value::Array(values))
}

fn to_sql(value: Value) -> Result<SqlValue> {
    Ok(match value {
        Value::Null => SqlValue::Null,
        Value::Bool(value) => SqlValue::Integer(i64::from(value)),
        Value::Number(value) => match value.as_i64() {
            Some(value) => SqlValue::Integer(value),
            None => SqlValue::Real(value.as_f64().context("invalid database number")?),
        },
        Value::String(value) => SqlValue::Text(value),
        _ => bail!("database parameters must be scalar JSON values"),
    })
}
