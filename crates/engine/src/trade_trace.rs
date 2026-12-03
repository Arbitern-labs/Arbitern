//! 正常单/双腿、超时重调与显式减仓的最小 Trace 信封及非阻塞批量提交。
//!
//! 本模块只在一次下单执行返回后把结果组装成内存记录，并用一次 `try_send` 交给日志后台任务；
//! 它不在 prepare/place 期间格式化或持久化日志，不等待队列/SQLite，也不改变订单与策略决策。

use crate::{LegExecutionResult, PairExecutionReport};
use crate::{OperatorLogEmitter, unix_timestamp_ms};
use arb_domain::{HedgingLeg, NewOperatorLogRecord, OperatorLogLevel};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicU64, Ordering},
    },
};

static TRACE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum TradeOperation {
    Open,
    Close,
    Adjust,
    Recover,
}

impl TradeOperation {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Close => "close",
            Self::Adjust => "adjust",
            Self::Recover => "recover",
        }
    }

    fn completed_event(self) -> &'static str {
        match self {
            Self::Open => "trade.open.completed",
            Self::Close => "trade.close.completed",
            Self::Adjust => "trade.adjust.completed",
            Self::Recover => "trade.recover.completed",
        }
    }

    fn converged_event(self) -> &'static str {
        match self {
            Self::Open => "trade.open.converged",
            Self::Close => "trade.close.converged",
            Self::Adjust => "trade.adjust.converged",
            Self::Recover => "trade.recover.converged",
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveTrace {
    id: String,
    operation: TradeOperation,
    repair_used: bool,
}

/// 共享同一 Hedging 的正常执行与后续独立补仓 Trace；所有访问都使用 `try_lock`，绝不等待。
#[derive(Debug, Clone)]
pub(crate) struct TradeTraceLog {
    emitter: OperatorLogEmitter,
    active: Arc<Mutex<HashMap<String, ActiveTrace>>>,
}

impl TradeTraceLog {
    #[must_use]
    pub(crate) fn new(emitter: OperatorLogEmitter) -> Self {
        Self {
            emitter,
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Builds and submits exactly one batch after both normal execution futures have returned.
    #[allow(clippy::too_many_arguments)] // One immutable result envelope spans both legs and quantities.
    pub(crate) fn emit_normal_result(
        &self,
        hedging: &str,
        operation: TradeOperation,
        long_leg: &HedgingLeg,
        short_leg: &HedgingLeg,
        long_actual: Decimal,
        short_actual: Decimal,
        long_target: Decimal,
        short_target: Decimal,
        selected_notional: Decimal,
        opening_balance_limit: Option<Decimal>,
        report: &PairExecutionReport,
    ) {
        // Noop/blocked-only evaluations can occur on every Tick. They are intentionally omitted
        // until a state-change/rate-limit owner exists, so the direct business emitter cannot
        // bypass the tracing filter and recreate high-frequency diagnostic spam.
        if !result_is_execution_outcome(&report.first)
            && !result_is_execution_outcome(&report.second)
        {
            return;
        }
        let submitted = result_submitted(&report.first) || result_submitted(&report.second);
        let trace = self.normal_trace(hedging, operation, submitted);
        let timestamp = unix_timestamp_ms().unwrap_or(0);
        let mut records = Vec::with_capacity(3);
        append_leg_result(
            &mut records,
            timestamp,
            &trace.id,
            hedging,
            "normal",
            "long",
            long_leg,
            &report.first,
        );
        append_leg_result(
            &mut records,
            timestamp,
            &trace.id,
            hedging,
            "normal",
            "short",
            short_leg,
            &report.second,
        );
        records.push(record(
            timestamp,
            pair_level(report),
            trace.operation.completed_event(),
            &trace.id,
            "双腿执行本轮已返回",
            json!({
                "hedging": hedging,
                "operation": trace.operation.as_str(),
                "long_actual": long_actual.to_string(),
                "short_actual": short_actual.to_string(),
                "long_target": long_target.to_string(),
                "short_target": short_target.to_string(),
                "selected_notional": selected_notional.to_string(),
                "opening_balance_limit": opening_balance_limit.map(|value| value.to_string()),
                "long_result": result_name(&report.first),
                "short_result": result_name(&report.second),
            }),
        ));
        let _ = self.emitter.try_emit_batch(records);
    }

    /// Builds and submits exactly one batch after the single repair execution future has returned.
    pub(crate) fn emit_repair_result(
        &self,
        hedging: &str,
        role: &'static str,
        leg: &HedgingLeg,
        result: &LegExecutionResult,
    ) {
        if result.is_order_data_anomaly() {
            return;
        }
        let trace = self.active_or_recovery(hedging);
        let timestamp = unix_timestamp_ms().unwrap_or(0);
        let mut records = Vec::with_capacity(1);
        append_leg_result(
            &mut records,
            timestamp,
            &trace.id,
            hedging,
            "repair",
            role,
            leg,
            result,
        );
        let _ = self.emitter.try_emit_batch(records);
    }

    /// Emits one terminal row when authoritative account truth confirms convergence.
    pub(crate) fn complete_if_active(&self, hedging: &str) {
        let Some(trace) = self.try_take(hedging) else {
            return;
        };
        let timestamp = unix_timestamp_ms().unwrap_or(0);
        let _ = self.emitter.try_emit_batch(vec![record(
            timestamp,
            OperatorLogLevel::Info,
            trace.operation.converged_event(),
            &trace.id,
            "权威账户事实已确认本批交易收尾",
            json!({
                "hedging": hedging,
                "operation": trace.operation.as_str(),
                "repair": trace.repair_used,
            }),
        )]);
    }

    fn normal_trace(
        &self,
        hedging: &str,
        operation: TradeOperation,
        remember: bool,
    ) -> ActiveTrace {
        let create = || ActiveTrace {
            id: next_trace_id(),
            operation,
            repair_used: false,
        };
        if !remember {
            return create();
        }
        match self.active.try_lock() {
            Ok(mut active) => normal_trace_entry(&mut active, hedging, operation, create),
            Err(TryLockError::Poisoned(error)) => {
                normal_trace_entry(&mut error.into_inner(), hedging, operation, create)
            }
            Err(TryLockError::WouldBlock) => create(),
        }
    }

    fn active_or_recovery(&self, hedging: &str) -> ActiveTrace {
        let recovery = || ActiveTrace {
            id: next_trace_id(),
            operation: TradeOperation::Recover,
            repair_used: true,
        };
        match self.active.try_lock() {
            Ok(mut active) => repair_trace_entry(&mut active, hedging, recovery),
            Err(TryLockError::Poisoned(error)) => {
                repair_trace_entry(&mut error.into_inner(), hedging, recovery)
            }
            Err(TryLockError::WouldBlock) => recovery(),
        }
    }

    fn try_take(&self, hedging: &str) -> Option<ActiveTrace> {
        match self.active.try_lock() {
            Ok(mut active) => active.remove(hedging),
            Err(TryLockError::Poisoned(error)) => error.into_inner().remove(hedging),
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

fn normal_trace_entry(
    active: &mut HashMap<String, ActiveTrace>,
    hedging: &str,
    operation: TradeOperation,
    create: impl FnOnce() -> ActiveTrace,
) -> ActiveTrace {
    if let Some(trace) = active.get(hedging)
        && (trace.operation == operation || operation == TradeOperation::Adjust)
    {
        return trace.clone();
    }
    let trace = create();
    active.insert(hedging.to_owned(), trace.clone());
    trace
}

fn repair_trace_entry(
    active: &mut HashMap<String, ActiveTrace>,
    hedging: &str,
    recovery: impl FnOnce() -> ActiveTrace,
) -> ActiveTrace {
    let trace = active.entry(hedging.to_owned()).or_insert_with(recovery);
    trace.repair_used = true;
    trace.clone()
}

#[must_use]
pub(crate) fn classify_operation(
    long_actual: Decimal,
    short_actual: Decimal,
    long_target: Decimal,
    short_target: Decimal,
) -> TradeOperation {
    let actual_is_zero = long_actual.is_zero() && short_actual.is_zero();
    let target_is_zero = long_target.is_zero() && short_target.is_zero();
    if actual_is_zero && !target_is_zero {
        TradeOperation::Open
    } else if !actual_is_zero && target_is_zero {
        TradeOperation::Close
    } else {
        TradeOperation::Adjust
    }
}

fn next_trace_id() -> String {
    let timestamp = unix_timestamp_ms().unwrap_or(0);
    let sequence = TRACE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("t{timestamp:x}{sequence:x}")
}

#[allow(clippy::too_many_arguments)]
fn append_leg_result(
    records: &mut Vec<NewOperatorLogRecord>,
    timestamp: i64,
    trace: &str,
    hedging: &str,
    phase: &'static str,
    role: &'static str,
    leg: &HedgingLeg,
    result: &LegExecutionResult,
) {
    if result.is_order_data_anomaly() {
        return;
    }
    let (level, event, message, detail) = match result {
        LegExecutionResult::Submitted(acknowledgement) => (
            OperatorLogLevel::Info,
            "order.submit.ok",
            "订单提交已被交易所接受",
            json!({
                "venue_order_id": acknowledgement.venue_order_id,
                "client_order_id": acknowledgement.client_order_id.as_str(),
                "immediately_filled": acknowledgement.immediately_filled.to_string(),
            }),
        ),
        LegExecutionResult::PreparationFailed(error) => (
            OperatorLogLevel::Warn,
            "order.prepare.failed",
            "订单准备失败",
            json!({"error": error.to_string()}),
        ),
        LegExecutionResult::SubmitFailed(error) => (
            OperatorLogLevel::Warn,
            "order.submit.failed",
            "订单提交失败",
            json!({"error": error.to_string()}),
        ),
        LegExecutionResult::Blocked(reason) => (
            OperatorLogLevel::Debug,
            "order.plan.blocked",
            "订单计划被阻止",
            json!({"reason": reason.to_string()}),
        ),
        LegExecutionResult::Noop => return,
    };
    let mut data = json!({
        "hedging": hedging,
        "phase": phase,
        "role": role,
        "venue": leg.venue,
        "market_type": leg.market_type,
        "instrument": leg.instrument,
        "account_id": leg.account_id,
    });
    if let (Value::Object(data), Value::Object(detail)) = (&mut data, detail) {
        data.extend(detail);
    }
    records.push(record(timestamp, level, event, trace, message, data));
}

fn record(
    timestamp: i64,
    level: OperatorLogLevel,
    event: &str,
    trace: &str,
    message: &str,
    data: Value,
) -> NewOperatorLogRecord {
    NewOperatorLogRecord {
        timestamp,
        level,
        event: event.into(),
        trace: Some(trace.into()),
        message: message.into(),
        data: Some(data),
    }
}

fn result_submitted(result: &LegExecutionResult) -> bool {
    matches!(result, LegExecutionResult::Submitted(_))
}

fn result_is_execution_outcome(result: &LegExecutionResult) -> bool {
    !result.is_order_data_anomaly()
        && matches!(
            result,
            LegExecutionResult::PreparationFailed(_)
                | LegExecutionResult::Submitted(_)
                | LegExecutionResult::SubmitFailed(_)
        )
}

fn pair_level(report: &PairExecutionReport) -> OperatorLogLevel {
    if matches!(
        report.first,
        LegExecutionResult::PreparationFailed(_) | LegExecutionResult::SubmitFailed(_)
    ) || matches!(
        report.second,
        LegExecutionResult::PreparationFailed(_) | LegExecutionResult::SubmitFailed(_)
    ) {
        OperatorLogLevel::Warn
    } else if result_submitted(&report.first) || result_submitted(&report.second) {
        OperatorLogLevel::Info
    } else {
        OperatorLogLevel::Debug
    }
}

fn result_name(result: &LegExecutionResult) -> &'static str {
    match result {
        LegExecutionResult::Noop => "noop",
        LegExecutionResult::Blocked(_) => "blocked",
        LegExecutionResult::PreparationFailed(_) => "prepare_failed",
        LegExecutionResult::Submitted(_) => "submitted",
        LegExecutionResult::SubmitFailed(_) => "submit_failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{ClientOrderId, MarketType, OrderAcknowledgement, Venue};

    fn leg(venue: Venue, account_id: &str) -> HedgingLeg {
        HedgingLeg {
            venue,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: account_id.into(),
        }
    }

    fn submitted(venue: Venue, order_id: &str) -> LegExecutionResult {
        LegExecutionResult::Submitted(OrderAcknowledgement {
            venue,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            venue_order_id: order_id.into(),
            client_order_id: ClientOrderId::new(format!("client-{order_id}")).unwrap(),
            immediately_filled: Decimal::ONE,
        })
    }

    #[test]
    fn operation_classification_keeps_open_close_and_adjust_distinct() {
        assert_eq!(
            classify_operation(Decimal::ZERO, Decimal::ZERO, Decimal::ONE, Decimal::ONE),
            TradeOperation::Open
        );
        assert_eq!(
            classify_operation(Decimal::ONE, Decimal::ONE, Decimal::ZERO, Decimal::ZERO),
            TradeOperation::Close
        );
        assert_eq!(
            classify_operation(
                Decimal::ONE,
                Decimal::ONE,
                Decimal::from(2),
                Decimal::from(2)
            ),
            TradeOperation::Adjust
        );
    }

    #[test]
    fn order_data_anomaly_does_not_enqueue_execution_logs() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let logs = TradeTraceLog::new(OperatorLogEmitter::new(sender, Arc::default()));
        let long = leg(Venue::Bybit, "fixture");
        let short = leg(Venue::Binance, "other");
        let error = || {
            arb_ports::OrderExecutionError::DataParse(
                arb_domain::data_anomaly::DataParseError::missing("position_qty"),
            )
        };
        logs.emit_repair_result(
            "fixture",
            "long",
            &long,
            &LegExecutionResult::SubmitFailed(error()),
        );
        let report = PairExecutionReport {
            first: LegExecutionResult::PreparationFailed(error()),
            second: LegExecutionResult::Noop,
        };
        logs.emit_normal_result(
            "fixture",
            TradeOperation::Open,
            &long,
            &short,
            Decimal::ZERO,
            Decimal::ZERO,
            Decimal::ONE,
            Decimal::ONE,
            Decimal::from(100),
            None,
            &report,
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn normal_pair_is_enqueued_once_and_reuses_trace_for_followup_tranche() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let emitter = OperatorLogEmitter::new(sender, Arc::default());
        let logs = TradeTraceLog::new(emitter);
        let long = leg(Venue::Bybit, "bybit-main");
        let short = leg(Venue::Binance, "binance-main");
        let report = PairExecutionReport {
            first: submitted(Venue::Bybit, "long-1"),
            second: submitted(Venue::Binance, "short-1"),
        };
        logs.emit_normal_result(
            "btc-pair",
            TradeOperation::Open,
            &long,
            &short,
            Decimal::ZERO,
            Decimal::ZERO,
            Decimal::from(2),
            Decimal::from(2),
            Decimal::from(20),
            Some(Decimal::from(30)),
            &report,
        );
        let first = receiver.try_recv().unwrap();
        assert_eq!(first.len(), 3);
        assert!(first.iter().all(|row| row.trace == first[0].trace));
        assert!(receiver.try_recv().is_err());

        logs.emit_normal_result(
            "btc-pair",
            TradeOperation::Adjust,
            &long,
            &short,
            Decimal::ONE,
            Decimal::ONE,
            Decimal::from(2),
            Decimal::from(2),
            Decimal::from(20),
            Some(Decimal::from(30)),
            &report,
        );
        let second = receiver.try_recv().unwrap();
        assert_eq!(second[0].trace, first[0].trace);
        assert_eq!(second.last().unwrap().event, "trade.open.completed");
    }
}
