//! 负责操作日志的批量追加、分页查询和保留期删除；输入是脱敏日志记录与查询条件，输出是日志投影；不负责交易事实、日志格式化或热路径调度。

use super::{
    NewOperatorLogRecord, OperatorLogCursor, OperatorLogPage, OperatorLogQuery,
    OperatorLogStatePort, OperatorStateError, SqlitePersistenceAdapter, decode_operator_log_row,
    operator_storage_error, read_operator_log_row, serialize_operator,
};
use async_trait::async_trait;
use rusqlite::types::Value;
use rusqlite::{TransactionBehavior, params, params_from_iter};

#[async_trait]
impl OperatorLogStatePort for SqlitePersistenceAdapter {
    async fn append_logs(
        &self,
        records: Vec<NewOperatorLogRecord>,
    ) -> Result<(), OperatorStateError> {
        if records.is_empty()
            || records.len() > 200
            || records.iter().any(|record| !record.is_valid())
        {
            return Err(OperatorStateError::InvalidRequest(
                "log batch must contain 1..=200 valid rows".into(),
            ));
        }
        self.with_operator_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(operator_storage_error)?;
            {
                let mut statement = transaction
                    .prepare(
                        "INSERT INTO logs (timestamp, level, event, trace, message, data_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )
                    .map_err(operator_storage_error)?;
                for record in records {
                    let data_json = record.data.as_ref().map(serialize_operator).transpose()?;
                    statement
                        .execute(params![
                            record.timestamp,
                            record.level.as_str(),
                            record.event,
                            record.trace,
                            record.message,
                            data_json,
                        ])
                        .map_err(operator_storage_error)?;
                }
            }
            transaction.commit().map_err(operator_storage_error)
        })
        .await
    }

    async fn list_logs(
        &self,
        query: OperatorLogQuery,
    ) -> Result<OperatorLogPage, OperatorStateError> {
        if !query.is_valid() {
            return Err(OperatorStateError::InvalidRequest(
                "log query requires valid levels and a valid cursor".into(),
            ));
        }
        if query.levels.is_empty() {
            return Ok(OperatorLogPage {
                items: Vec::new(),
                cursor: None,
            });
        }
        self.with_operator_connection(move |connection| {
            let placeholders = std::iter::repeat_n("?", query.levels.len())
                .collect::<Vec<_>>()
                .join(", ");
            let mut sql = format!(
                "SELECT id, timestamp, level, event, trace, message, data_json FROM logs
                 WHERE level IN ({placeholders})"
            );
            let mut parameters = query
                .levels
                .iter()
                .map(|level| Value::Text(level.as_str().to_owned()))
                .collect::<Vec<_>>();
            if let Some(event) = query.event {
                sql.push_str(" AND event = ?");
                parameters.push(Value::Text(event));
            }
            if let Some(trace) = query.trace {
                sql.push_str(" AND trace = ?");
                parameters.push(Value::Text(trace));
            }
            if let Some(cursor) = query.cursor {
                sql.push_str(" AND (timestamp < ? OR (timestamp = ? AND id < ?))");
                parameters.push(Value::Integer(cursor.timestamp));
                parameters.push(Value::Integer(cursor.timestamp));
                parameters.push(Value::Integer(cursor.id));
            }
            sql.push_str(" ORDER BY timestamp DESC, id DESC LIMIT ?");
            let requested = i64::try_from(query.limit.saturating_add(1)).map_err(|_| {
                OperatorStateError::InvalidRequest("log query limit is out of range".into())
            })?;
            parameters.push(Value::Integer(requested));

            let mut statement = connection.prepare(&sql).map_err(operator_storage_error)?;
            let mut items = statement
                .query_map(params_from_iter(parameters.iter()), read_operator_log_row)
                .map_err(operator_storage_error)?
                .map(|row| {
                    row.map_err(operator_storage_error)
                        .and_then(decode_operator_log_row)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let has_more = items.len() > query.limit;
            items.truncate(query.limit);
            let cursor = (has_more && query.limit > 0).then(|| {
                let last = items
                    .last()
                    .expect("non-empty page when a next cursor exists");
                OperatorLogCursor {
                    timestamp: last.timestamp,
                    id: last.id,
                }
            });
            Ok(OperatorLogPage { items, cursor })
        })
        .await
    }

    async fn delete_logs_before(
        &self,
        timestamp: i64,
        except_events: &[&str],
    ) -> Result<(), OperatorStateError> {
        if timestamp < 0 {
            return Err(OperatorStateError::InvalidRequest(
                "log retention timestamp is invalid".into(),
            ));
        }
        let mut sql = String::from("DELETE FROM logs WHERE timestamp < ?");
        let mut parameters = vec![Value::Integer(timestamp)];
        for event in except_events {
            sql.push_str(" AND event <> ?");
            parameters.push(Value::Text((*event).to_owned()));
        }
        self.with_operator_connection(move |connection| {
            connection
                .execute(&sql, params_from_iter(parameters))
                .map(|_| ())
                .map_err(operator_storage_error)
        })
        .await
    }
}
