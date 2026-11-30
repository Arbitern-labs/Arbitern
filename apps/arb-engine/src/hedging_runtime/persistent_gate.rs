//! 识别 Tick 瞬时闸门（组合锁忙、盘口新鲜度未通过）是否已持续阻塞卡片。
//!
//! 输入是 Worker 在组合锁释放后得到的每次 Tick 观测分类与单调时钟；输出是“持续阻塞开始/结束”
//! 两种转换，由调用方用非阻塞 `tracing` 记录。连续命中同一闸门超过阈值才算开始，任何其他观测
//! 都会结束或重置计时，所以同腿正反卡逐 Tick 争锁这类交替不会记录。
//! 本模块不读取行情或账户、不参与 Tick→place 热路径，也不改变闸门本身或任何交易决策。

use super::HedgingTickObservationKind;
use std::time::{Duration, Instant};

/// 瞬时闸门连续命中超过该时长才记录为持续阻塞。
pub(super) const PERSISTENT_GATE_AFTER: Duration = Duration::from_secs(30);

/// 仅这两类瞬时闸门可能长期卡住下单而不产生其他日志。
pub(super) fn gate_outcome(kind: HedgingTickObservationKind) -> Option<&'static str> {
    match kind {
        HedgingTickObservationKind::PairLockBusy => Some("pair-lock-busy"),
        HedgingTickObservationKind::BatchIdle(reason @ "astro-book-freshness") => Some(reason),
        _ => None,
    }
}

#[derive(Debug)]
pub(super) struct PersistentGate {
    outcome: &'static str,
    since: Instant,
    logged: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum GateTransition {
    Started {
        outcome: &'static str,
        elapsed: Duration,
    },
    Ended {
        outcome: &'static str,
        elapsed: Duration,
    },
}

/// 消费一次观测：同一闸门持续满阈值记一次开始；离开已记录的闸门记一次结束。
pub(super) fn observe(
    gate: &mut Option<PersistentGate>,
    outcome: Option<&'static str>,
    now: Instant,
) -> Option<GateTransition> {
    if let (Some(current), Some(outcome)) = (gate.as_mut(), outcome)
        && current.outcome == outcome
    {
        let elapsed = now.saturating_duration_since(current.since);
        if current.logged || elapsed < PERSISTENT_GATE_AFTER {
            return None;
        }
        current.logged = true;
        return Some(GateTransition::Started { outcome, elapsed });
    }
    let ended = gate
        .take()
        .filter(|previous| previous.logged)
        .map(|previous| GateTransition::Ended {
            outcome: previous.outcome,
            elapsed: now.saturating_duration_since(previous.since),
        });
    *gate = outcome.map(|outcome| PersistentGate {
        outcome,
        since: now,
        logged: false,
    });
    ended
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_lock_contention_never_counts_as_persistent() {
        let mut gate = None;
        let start = Instant::now();
        for second in 0..120 {
            let now = start + Duration::from_secs(second);
            let outcome = (second % 2 == 0).then_some("pair-lock-busy");
            assert_eq!(observe(&mut gate, outcome, now), None);
        }
    }

    #[test]
    fn continuous_gate_logs_once_and_ends_when_cleared() {
        let mut gate = None;
        let start = Instant::now();
        let stale = Some("astro-book-freshness");
        assert_eq!(observe(&mut gate, stale, start), None);
        assert_eq!(
            observe(&mut gate, stale, start + Duration::from_secs(29)),
            None
        );
        assert_eq!(
            observe(&mut gate, stale, start + Duration::from_secs(31)),
            Some(GateTransition::Started {
                outcome: "astro-book-freshness",
                elapsed: Duration::from_secs(31),
            })
        );
        assert_eq!(
            observe(&mut gate, stale, start + Duration::from_secs(60)),
            None
        );
        assert_eq!(
            observe(&mut gate, None, start + Duration::from_secs(90)),
            Some(GateTransition::Ended {
                outcome: "astro-book-freshness",
                elapsed: Duration::from_secs(90),
            })
        );
        assert!(gate.is_none());
    }

    #[test]
    fn only_lock_busy_and_book_freshness_are_tracked() {
        assert_eq!(
            gate_outcome(HedgingTickObservationKind::PairLockBusy),
            Some("pair-lock-busy")
        );
        assert_eq!(
            gate_outcome(HedgingTickObservationKind::BatchIdle(
                "astro-book-freshness"
            )),
            Some("astro-book-freshness")
        );
        assert_eq!(
            gate_outcome(HedgingTickObservationKind::BatchIdle("no-current-signal")),
            None
        );
    }
}
