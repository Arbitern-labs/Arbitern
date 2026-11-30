//! `tracing` 事件的非阻塞采集、批量持久化和保留期清理。
//!
//! 同步 Layer 只把结构化事件转换为统一日志记录并尝试写入有界队列；后台单消费者负责批量
//! 写入 `OperatorLogStatePort`、汇报过载丢弃、清理过期记录和退出前排空。队列丢弃与落库失败
//! 由同一消费者汇总成 `log.dropped` / `log.persist_failed` 记录写回持久表（落库失败在下一次
//! 成功写入时补记），让日志缺失本身可回查。这里不参与业务控制流，也不会让日志存储 I/O
//! 反向阻塞行情、账户或控制 API 热路径。

use crate::runtime_support::unix_timestamp_ms;
use arb_domain::{NewOperatorLogRecord, OperatorLogLevel};
use arb_ports::OperatorLogStatePort;
use serde_json::{Map, Value};
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{sync::mpsc, task::JoinHandle, time::MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tracing::{Event, Subscriber, field::Visit};
use tracing_subscriber::{Layer, layer::Context, registry::LookupSpan};

const LOG_FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
const LOG_CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_hours(1);
const LOG_RETENTION_MS: i64 = 24 * 60 * 60 * 1_000;
/// 卡片执行诊断只在出现/消失时各记一条，量很小；单独保留 30 天供事后诊断。
const DIAGNOSTIC_LOG_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
const LOG_BATCH_SIZE: usize = 200;
const LOG_QUEUE_CAPACITY: usize = 4_096;

/// 安装到 `tracing_subscriber` 的非阻塞日志采集层。
///
/// 队列满时主动丢弃新日志并累计计数，这是保护业务任务和进程内存的过载策略；
/// 丢弃计数会由后台运行时定期输出到标准错误。
#[derive(Debug, Clone)]
pub(crate) struct OperatorLogCaptureLayer {
    emitter: OperatorLogEmitter,
}

/// 业务运行时使用的非阻塞批量日志入口。
///
/// `try_emit_batch` 只尝试把整批拥有化记录放入内存队列，不等待消费者或 SQLite；队列满时
/// 整批丢弃并累计记录条数。因此交易路径可以在执行结束后只调用一次，不产生逐条写库等待。
#[derive(Debug, Clone)]
pub(crate) struct OperatorLogEmitter {
    sender: mpsc::Sender<Vec<NewOperatorLogRecord>>,
    dropped: Arc<AtomicU64>,
}

impl OperatorLogCaptureLayer {
    pub(crate) fn new() -> (
        Self,
        OperatorLogEmitter,
        mpsc::Receiver<Vec<NewOperatorLogRecord>>,
        Arc<AtomicU64>,
    ) {
        let (sender, receiver) = mpsc::channel(LOG_QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let emitter = OperatorLogEmitter {
            sender,
            dropped: Arc::clone(&dropped),
        };
        (
            Self {
                emitter: emitter.clone(),
            },
            emitter,
            receiver,
            dropped,
        )
    }
}

impl OperatorLogEmitter {
    #[must_use]
    pub(crate) fn try_emit_batch(&self, records: Vec<NewOperatorLogRecord>) -> bool {
        if records.is_empty() {
            return true;
        }
        let count = u64::try_from(records.len()).unwrap_or(u64::MAX);
        if records.len() > LOG_BATCH_SIZE || records.iter().any(|record| !record.is_valid()) {
            self.dropped.fetch_add(count, Ordering::Relaxed);
            return false;
        }
        if self.sender.try_send(records).is_err() {
            self.dropped.fetch_add(count, Ordering::Relaxed);
            false
        } else {
            true
        }
    }

    #[must_use]
    fn try_emit(&self, record: NewOperatorLogRecord) -> bool {
        self.try_emit_batch(vec![record])
    }

    #[cfg(test)]
    pub(crate) fn disconnected_for_test() -> Self {
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        Self {
            sender,
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl<S> Layer<S> for OperatorLogCaptureLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        // tracing 的字段是借用值，必须在同步回调内完成拥有化，后台任务只接收领域记录。
        let mut fields = EventFields::default();
        event.record(&mut fields);
        let metadata = event.metadata();
        let message = fields.message.unwrap_or_else(|| metadata.name().to_owned());
        fields
            .data
            .entry("target")
            .or_insert_with(|| Value::String(metadata.target().to_owned()));
        let timestamp = unix_timestamp_ms().unwrap_or(0);
        let level = match *metadata.level() {
            tracing::Level::ERROR => OperatorLogLevel::Error,
            tracing::Level::WARN => OperatorLogLevel::Warn,
            tracing::Level::INFO => OperatorLogLevel::Info,
            tracing::Level::DEBUG => OperatorLogLevel::Debug,
            tracing::Level::TRACE => OperatorLogLevel::Trace,
        };
        let _ = self.emitter.try_emit(NewOperatorLogRecord {
            timestamp,
            level,
            event: fields.event.unwrap_or_else(|| "runtime.log".into()),
            trace: fields.trace,
            message,
            data: (!fields.data.is_empty()).then_some(Value::Object(fields.data)),
        });
    }
}

#[derive(Default)]
struct EventFields {
    message: Option<String>,
    event: Option<String>,
    trace: Option<String>,
    data: Map<String, Value>,
}

impl Visit for EventFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        self.record_value(field.name(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.record_value(field.name(), value.to_owned());
    }
}

impl EventFields {
    fn record_value(&mut self, name: &str, value: String) {
        match name {
            "message" => self.message = Some(value),
            "event" => self.event = Some(value),
            "trace" => self.trace = Some(value),
            "data" => match serde_json::from_str::<Value>(&value) {
                Ok(Value::Object(data)) => self.data.extend(data),
                _ => {
                    self.data.insert(name.into(), Value::String(value));
                }
            },
            _ => {
                self.data.insert(name.into(), Value::String(value));
            }
        }
    }
}

/// 启动单消费者日志任务，负责批量写库、过载汇报、保留期清理和退出排空。
pub(crate) fn start_log_runtime(
    state: Arc<dyn OperatorLogStatePort>,
    mut receiver: mpsc::Receiver<Vec<NewOperatorLogRecord>>,
    dropped: Arc<AtomicU64>,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut pending = Vec::new();
        let mut loss = LogLoss::default();
        let mut flush = tokio::time::interval_at(
            tokio::time::Instant::now() + LOG_FLUSH_INTERVAL,
            LOG_FLUSH_INTERVAL,
        );
        flush.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut cleanup = tokio::time::interval_at(
            tokio::time::Instant::now() + LOG_CLEANUP_INTERVAL,
            LOG_CLEANUP_INTERVAL,
        );
        cleanup.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => {
                    // 先阻止主流程继续等待，再吸收已经成功入队的记录，保证正常退出时不丢尾批。
                    while let Ok(records) = receiver.try_recv() {
                        pending.extend(records);
                    }
                    report_dropped(&dropped, &mut pending);
                    flush_pending(state.as_ref(), &mut pending, &mut loss).await;
                    break;
                }
                records = receiver.recv() => {
                    if let Some(records) = records {
                        pending.extend(records);
                        if pending.len() >= LOG_BATCH_SIZE {
                            report_dropped(&dropped, &mut pending);
                            flush_pending(state.as_ref(), &mut pending, &mut loss).await;
                        }
                    }
                }
                _ = flush.tick() => {
                    report_dropped(&dropped, &mut pending);
                    flush_pending(state.as_ref(), &mut pending, &mut loss).await;
                },
                _ = cleanup.tick() => {
                    // 清理失败只影响磁盘保留期，不应终止日志消费者或业务进程。
                    let now = unix_timestamp_ms().unwrap_or(0);
                    let general = state
                        .delete_logs_before(log_retention_cutoff(now), &[crate::diagnostic_journal::DIAGNOSTIC_EVENT])
                        .await;
                    let diagnostic = state
                        .delete_logs_before(now.saturating_sub(DIAGNOSTIC_LOG_RETENTION_MS), &[])
                        .await;
                    if let Err(error) = general.and(diagnostic) {
                        eprintln!("日志清理失败：{error}");
                    }
                }
            }
        }
    })
}

fn log_retention_cutoff(now_ms: i64) -> i64 {
    now_ms.saturating_sub(LOG_RETENTION_MS)
}

/// 尚未写回持久表的落库失败汇总；只由日志消费者持有。
#[derive(Debug, Default)]
struct LogLoss {
    failed: u64,
    error: Option<String>,
}

fn loss_record(event: &str, message: &str, data: Value) -> NewOperatorLogRecord {
    NewOperatorLogRecord {
        timestamp: unix_timestamp_ms().unwrap_or(0),
        level: OperatorLogLevel::Warn,
        event: event.into(),
        trace: None,
        message: message.into(),
        data: Some(data),
    }
}

/// 一次性交换丢弃计数，确保每条过载汇报只覆盖本周期新增的丢失，并随下一批写入持久表。
fn report_dropped(dropped: &AtomicU64, pending: &mut Vec<NewOperatorLogRecord>) {
    let count = dropped.swap(0, Ordering::Relaxed);
    if count > 0 {
        eprintln!("操作日志队列已满，丢弃 {count} 条日志以保护进程内存");
        pending.push(loss_record(
            "log.dropped",
            "操作日志队列已满，部分日志已丢弃",
            serde_json::json!({"count": count}),
        ));
    }
}

/// 按存储端允许的批量上限写入；写入失败会报告并丢弃该内存批次，避免无限重试占满内存。
/// 失败条数累计到 `loss`，下一次写入时以首条 `log.persist_failed` 记录补记，成功后清零。
async fn flush_pending(
    state: &dyn OperatorLogStatePort,
    pending: &mut Vec<NewOperatorLogRecord>,
    loss: &mut LogLoss,
) {
    let carried = std::mem::take(&mut loss.failed);
    if carried > 0 {
        pending.insert(
            0,
            loss_record(
                "log.persist_failed",
                "部分日志落库失败，已丢弃",
                serde_json::json!({"count": carried, "error": loss.error.take()}),
            ),
        );
    }
    let mut failed = 0_u64;
    let mut error = None;
    for (index, chunk) in pending.chunks(LOG_BATCH_SIZE).enumerate() {
        if let Err(cause) = state.append_logs(chunk.to_vec()).await {
            eprintln!("日志落库失败（{} 条）：{cause}", chunk.len());
            let carries_report = index == 0 && carried > 0;
            // 补记行本身不算新丢失；它所在批次失败时保留原累计，留待下次再补。
            failed += chunk.len() as u64 - u64::from(carries_report);
            if carries_report {
                failed += carried;
            }
            error = Some(cause.to_string().chars().take(200).collect());
        }
    }
    pending.clear();
    if failed > 0 {
        loss.failed = failed;
        loss.error = error;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{OperatorLogPage, OperatorLogQuery};
    use arb_ports::OperatorStateError;
    use async_trait::async_trait;
    use tokio::sync::Mutex;

    #[derive(Default)]
    struct State {
        records: Mutex<Vec<NewOperatorLogRecord>>,
        failures_left: AtomicU64,
    }

    #[async_trait]
    impl OperatorLogStatePort for State {
        async fn append_logs(
            &self,
            records: Vec<NewOperatorLogRecord>,
        ) -> Result<(), OperatorStateError> {
            // `try_update` 需要比 Docker 构建镜像（rust:1.91）更新的工具链，暂时保留旧名。
            #[allow(deprecated)]
            if self
                .failures_left
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
            {
                return Err(OperatorStateError::Storage("database is locked".into()));
            }
            self.records.lock().await.extend(records);
            Ok(())
        }

        async fn list_logs(
            &self,
            _query: OperatorLogQuery,
        ) -> Result<OperatorLogPage, OperatorStateError> {
            unreachable!()
        }

        async fn delete_logs_before(
            &self,
            _timestamp: i64,
            _except_events: &[&str],
        ) -> Result<(), OperatorStateError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn shutdown_drains_and_flushes_captured_rows() {
        let (_layer, emitter, receiver, dropped) = OperatorLogCaptureLayer::new();
        assert!(emitter.try_emit_batch(vec![NewOperatorLogRecord {
            timestamp: 1,
            level: OperatorLogLevel::Info,
            event: "runtime.ready".into(),
            trace: None,
            message: "ready".into(),
            data: None,
        }]));
        let state = Arc::new(State::default());
        let shutdown = CancellationToken::new();
        let task = start_log_runtime(state.clone(), receiver, dropped, shutdown.clone());
        shutdown.cancel();
        task.await.unwrap();
        assert_eq!(state.records.lock().await.len(), 1);
    }

    #[test]
    fn capture_queue_is_bounded() {
        let (_layer, emitter, _receiver, _dropped) = OperatorLogCaptureLayer::new();
        let record = NewOperatorLogRecord {
            timestamp: 1,
            level: OperatorLogLevel::Info,
            event: "runtime.ready".into(),
            trace: None,
            message: "ready".into(),
            data: None,
        };
        for _ in 0..LOG_QUEUE_CAPACITY {
            assert!(emitter.try_emit_batch(vec![record.clone()]));
        }
        assert!(!emitter.try_emit_batch(vec![record]));
    }

    #[test]
    fn business_batch_uses_one_queue_slot() {
        let (_layer, emitter, mut receiver, _dropped) = OperatorLogCaptureLayer::new();
        let records = (0..3)
            .map(|timestamp| NewOperatorLogRecord {
                timestamp,
                level: OperatorLogLevel::Info,
                event: "order.submit.ok".into(),
                trace: Some("trace-1".into()),
                message: "submitted".into(),
                data: None,
            })
            .collect::<Vec<_>>();
        assert!(emitter.try_emit_batch(records));
        assert_eq!(receiver.try_recv().unwrap().len(), 3);
        assert!(receiver.try_recv().is_err());
    }

    fn row(event: &str) -> NewOperatorLogRecord {
        NewOperatorLogRecord {
            timestamp: 1,
            level: OperatorLogLevel::Info,
            event: event.into(),
            trace: None,
            message: "row".into(),
            data: None,
        }
    }

    #[tokio::test]
    async fn persist_failure_is_recorded_on_the_next_successful_write() {
        let state = State {
            failures_left: AtomicU64::new(2),
            ..State::default()
        };
        let mut loss = LogLoss::default();
        flush_pending(&state, &mut vec![row("a"), row("b")], &mut loss).await;
        assert_eq!(loss.failed, 2);
        // The report row's own batch fails too: the original count is carried, not lost.
        flush_pending(&state, &mut vec![row("c")], &mut loss).await;
        assert_eq!(loss.failed, 3);
        flush_pending(&state, &mut vec![row("d")], &mut loss).await;
        assert_eq!(loss.failed, 0);
        let records = state.records.lock().await;
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].event, "log.persist_failed");
        assert_eq!(records[0].data.as_ref().unwrap()["count"], 3);
        assert_eq!(
            records[0].data.as_ref().unwrap()["error"],
            OperatorStateError::Storage("database is locked".into()).to_string()
        );
        assert_eq!(records[1].event, "d");
    }

    #[test]
    fn queue_drops_are_reported_as_a_persistent_row() {
        let dropped = AtomicU64::new(7);
        let mut pending = Vec::new();
        report_dropped(&dropped, &mut pending);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event, "log.dropped");
        assert_eq!(pending[0].data.as_ref().unwrap()["count"], 7);
        report_dropped(&dropped, &mut pending);
        assert_eq!(pending.len(), 1);
    }

    #[test]
    fn retention_cutoff_keeps_only_one_day() {
        const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

        assert_eq!(log_retention_cutoff(10 * DAY_MS), 9 * DAY_MS);
    }
}
