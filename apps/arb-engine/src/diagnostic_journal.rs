//! 卡片执行诊断日志：把卡片上瞬时显示的执行诊断（如某腿下单失败）持久化为可回查的操作日志。
//!
//! 后台任务每秒读取一次各卡片的内存诊断投影（与控制面卡片读取同一来源），只在诊断出现、
//! 变化或消失时通过 `tracing` 非阻塞写入 `hedging.diagnostic` 事件，`trace` 为卡片 ID，
//! 由日志运行时批量落库并单独保留 30 天。诊断出现、code 或 message 变化立即记录；诊断消失需
//! 连续缺席 10 秒才记结束，期间以相同 code+message 重新出现视为持续，避免信号贴着阈值时
//! start/end 来回刷屏。本模块不参与 Tick→place 热路径、不改变诊断本身或任何交易状态；
//! 行情暂缺与组合锁忙碌属于正常波动，不记录。

use crate::{hedging_runtime::HedgingRuntime, runtime_support::wait_or_cancel};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// 卡片执行诊断日志的精确 event；控制面按它和卡片 ID（trace）查询。
pub(crate) const DIAGNOSTIC_EVENT: &str = "hedging.diagnostic";
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
/// 诊断消失后需连续缺席的时长才记结束。
const END_AFTER_ABSENT: Duration = Duration::from_secs(10);
#[allow(clippy::cast_possible_truncation)]
const END_AFTER_ABSENT_SAMPLES: u32 =
    (END_AFTER_ABSENT.as_millis() / SAMPLE_INTERVAL.as_millis()) as u32;
/// 正常波动：组合锁忙碌与行情暂缺（卡片上也只置灰，不算错误）。
const IGNORED_CODES: [&str; 8] = [
    "pair-lock-busy",
    "missing-market",
    "missing-bbo-field",
    "mixed-frame-version",
    "invalid-bbo",
    "timestamp-overflow",
    "stale-bbo",
    "astro-book-freshness",
];

type Snapshot = HashMap<String, (&'static str, String)>;

#[derive(Debug, PartialEq, Eq)]
enum Transition {
    Start {
        id: String,
        code: &'static str,
        message: String,
    },
    End {
        id: String,
        code: &'static str,
        message: String,
    },
}

/// 已记 start、尚未记 end 的诊断，以及它已连续缺席的采样次数。
struct Open {
    code: &'static str,
    message: String,
    absent: u32,
}

/// 按卡片维护已记录的诊断，把每次采样换算成去抖后的 start/end。
#[derive(Default)]
struct Journal {
    open: HashMap<String, Open>,
}

impl Journal {
    /// 消费一次采样：code 或 message 改变时先记旧诊断结束再记新诊断开始；缺席满
    /// `END_AFTER_ABSENT_SAMPLES` 次才记结束，期间以相同内容重新出现则清零缺席计数。
    fn transitions(&mut self, current: Snapshot) -> Vec<Transition> {
        let mut out = Vec::new();
        self.open.retain(|id, open| match current.get(id) {
            Some((code, message)) if *code == open.code && *message == open.message => {
                open.absent = 0;
                true
            }
            Some(_) => {
                out.push(end(id, open));
                false
            }
            None => {
                open.absent += 1;
                let keep = open.absent < END_AFTER_ABSENT_SAMPLES;
                if !keep {
                    out.push(end(id, open));
                }
                keep
            }
        });
        for (id, (code, message)) in current {
            if self.open.contains_key(&id) {
                continue;
            }
            out.push(Transition::Start {
                id: id.clone(),
                code,
                message: message.clone(),
            });
            self.open.insert(
                id,
                Open {
                    code,
                    message,
                    absent: 0,
                },
            );
        }
        out
    }
}

fn end(id: &str, open: &Open) -> Transition {
    Transition::End {
        id: id.to_owned(),
        code: open.code,
        message: open.message.clone(),
    }
}

pub(crate) struct RunningDiagnosticJournal {
    task: JoinHandle<()>,
}

impl RunningDiagnosticJournal {
    /// 启动采样任务；`shutdown` 取消后在下一次等待处退出，不再写日志。
    pub(crate) fn start(runtime: Arc<HedgingRuntime>, shutdown: CancellationToken) -> Self {
        let task = tokio::spawn(async move {
            let mut journal = Journal::default();
            while wait_or_cancel(&shutdown, SAMPLE_INTERVAL).await {
                let current: Snapshot = runtime
                    .execution_diagnostics()
                    .await
                    .into_iter()
                    .filter(|(_, d)| !IGNORED_CODES.contains(&d.code))
                    .map(|(id, d)| (id, (d.code, d.message)))
                    .collect();
                for transition in journal.transitions(current) {
                    match transition {
                        Transition::Start { id, code, message } => tracing::warn!(
                            event = DIAGNOSTIC_EVENT,
                            trace = id,
                            code,
                            state = "start",
                            "{message}"
                        ),
                        Transition::End { id, code, message } => tracing::info!(
                            event = DIAGNOSTIC_EVENT,
                            trace = id,
                            code,
                            state = "end",
                            "{message}"
                        ),
                    }
                }
            }
        });
        Self { task }
    }

    pub(crate) async fn join(self) {
        let _ = self.task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(items: &[(&str, &'static str, &str)]) -> Snapshot {
        items
            .iter()
            .map(|(id, code, message)| ((*id).to_owned(), (*code, (*message).to_owned())))
            .collect()
    }

    fn start(id: &str, code: &'static str, message: &str) -> Transition {
        Transition::Start {
            id: id.to_owned(),
            code,
            message: message.to_owned(),
        }
    }

    fn end(id: &str, code: &'static str, message: &str) -> Transition {
        Transition::End {
            id: id.to_owned(),
            code,
            message: message.to_owned(),
        }
    }

    #[test]
    fn records_appearance_and_change_immediately() {
        let mut journal = Journal::default();
        let failed = || snapshot(&[("h1", "exchange-order-error", "A 腿拒单")]);
        assert_eq!(
            journal.transitions(failed()),
            vec![start("h1", "exchange-order-error", "A 腿拒单")]
        );
        assert!(journal.transitions(failed()).is_empty());

        assert_eq!(
            journal.transitions(snapshot(&[("h1", "exchange-order-error", "B 腿拒单")])),
            vec![
                end("h1", "exchange-order-error", "A 腿拒单"),
                start("h1", "exchange-order-error", "B 腿拒单"),
            ]
        );
        assert_eq!(
            journal.transitions(snapshot(&[(
                "h1",
                "opening-balance-below-minimum",
                "B 腿拒单"
            )])),
            vec![
                end("h1", "exchange-order-error", "B 腿拒单"),
                start("h1", "opening-balance-below-minimum", "B 腿拒单"),
            ]
        );
    }

    #[test]
    fn flapping_diagnostic_stays_open_until_absent_long_enough() {
        let mut journal = Journal::default();
        let below = || snapshot(&[("h1", "opening-balance-below-minimum", "低于最小开仓")]);
        assert_eq!(journal.transitions(below()).len(), 1);
        for _ in 0..5 {
            for _ in 0..END_AFTER_ABSENT_SAMPLES - 1 {
                assert!(journal.transitions(Snapshot::new()).is_empty());
            }
            assert!(journal.transitions(below()).is_empty());
        }

        for _ in 0..END_AFTER_ABSENT_SAMPLES - 1 {
            assert!(journal.transitions(Snapshot::new()).is_empty());
        }
        assert_eq!(
            journal.transitions(Snapshot::new()),
            vec![end("h1", "opening-balance-below-minimum", "低于最小开仓")]
        );
        assert!(journal.transitions(Snapshot::new()).is_empty());
        assert_eq!(journal.transitions(below()).len(), 1);
    }
}
