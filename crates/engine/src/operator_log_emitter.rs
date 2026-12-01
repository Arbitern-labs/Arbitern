//! 有界內存日誌隊列的同步批次發送端。
//!
//! 接收已組裝的領域記錄，驗證並嘗試一次投遞，失敗時累計丟棄數。
//! 日誌採集、持久化、保留和退出排空由應用後臺負責。

use arb_domain::NewOperatorLogRecord;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::mpsc;

pub const LOG_BATCH_SIZE: usize = 200;

/// 业务运行时使用的非阻塞批量日志入口。
///
/// `try_emit_batch` 只尝试把整批拥有化记录放入内存队列，不等待消费者或 SQLite；队列满时
/// 整批丢弃并累计记录条数。因此交易路径可以在执行结束后只调用一次，不产生逐条写库等待。
#[derive(Debug, Clone)]
pub struct OperatorLogEmitter {
    sender: mpsc::Sender<Vec<NewOperatorLogRecord>>,
    dropped: Arc<AtomicU64>,
}

impl OperatorLogEmitter {
    #[must_use]
    pub const fn new(
        sender: mpsc::Sender<Vec<NewOperatorLogRecord>>,
        dropped: Arc<AtomicU64>,
    ) -> Self {
        Self { sender, dropped }
    }

    #[must_use]
    pub fn try_emit_batch(&self, records: Vec<NewOperatorLogRecord>) -> bool {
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
}
