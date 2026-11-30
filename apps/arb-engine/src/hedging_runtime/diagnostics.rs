//! 将正常执行与人工清仓的类型化执行结果投影为控制台只读提示。
//!
//! 执行 Future 返回后保存脱敏的交易所错误并暂停自动交易；交易所资金拒绝与开仓前余额/保证金
//! 不足改为停用卡片（重新启用即恢复）。最小开仓量阻塞和真实单腿分账只投影为提示。
//! 本模块不查询交易所、不维护资金、不持久化日志，也不限制显式清仓。

use super::HedgingTickObservation;
use arb_domain::HedgingLeg;
use arb_engine_core::{LegExecutionResult, PlanBlockReason, RuntimeHedgingStore, common_lot_step};
use arb_ports::OrderExecutionError;
use rust_decimal::Decimal;
use serde::Serialize;
use std::borrow::Cow;

#[derive(Debug, Serialize)]
pub(crate) struct HedgingExecutionDiagnostic {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

/// Records definitive execution failures on the in-memory card after all leg futures return.
/// This never queries an exchange or persistence port; successful and blocked results leave an
/// earlier exchange error visible until an explicit operator action clears it.
pub(crate) async fn record_execution_errors(
    runtime: &RuntimeHedgingStore,
    id: &str,
    results: &[(&HedgingLeg, &LegExecutionResult)],
) {
    let Some(message) = format_execution_errors(results) else {
        return;
    };
    let funds = results.iter().any(|(_, result)| {
        matches!(
            result,
            LegExecutionResult::PreparationFailed(OrderExecutionError::InsufficientFunds { .. })
                | LegExecutionResult::SubmitFailed(OrderExecutionError::InsufficientFunds { .. })
        )
    });
    if funds && runtime.pause_for_funds(id, message.clone()).await {
        return;
    }
    let card = runtime.card(id).await;
    let mut card = card.lock().await;
    card.execution_error = Some(message);
    card.stopped = true;
}

/// 资金不足停用的卡片：保留原因并说明恢复方式。
pub(super) fn funds_paused_diagnostic(message: &str) -> HedgingExecutionDiagnostic {
    HedgingExecutionDiagnostic {
        code: "funds-paused",
        message: format!("{message}已停用卡片，补足资金后重新启用即可恢复。"),
    }
}

fn format_execution_errors(results: &[(&HedgingLeg, &LegExecutionResult)]) -> Option<String> {
    let errors: Vec<_> = results
        .iter()
        .filter_map(|(leg, result)| match result {
            LegExecutionResult::PreparationFailed(error)
            | LegExecutionResult::SubmitFailed(error) => {
                Some(format_leg_execution_error(leg, error))
            }
            LegExecutionResult::Noop
            | LegExecutionResult::Blocked(_)
            | LegExecutionResult::Submitted(_) => None,
        })
        .collect();
    (!errors.is_empty()).then(|| errors.join("；"))
}

fn format_leg_execution_error(leg: &HedgingLeg, error: &OrderExecutionError) -> String {
    let detail = match error {
        OrderExecutionError::InsufficientFunds { code, message }
        | OrderExecutionError::Rejected { code, message, .. } => format!(
            "{}（code {code}）",
            crate::account_runtime::account_runtime_error(message)
        ),
        _ => crate::account_runtime::account_runtime_error(&error.to_string()),
    };
    format!("{:?} {}：{detail}", leg.venue, leg.instrument)
}

impl HedgingTickObservation {
    /// Pre-trade balance/margin shortages that disable the card instead of re-evaluating every
    /// signal Tick; missing balance data stays a wait.
    pub(super) fn is_funds_shortage(self) -> bool {
        match self {
            Self::OpeningBalanceInsufficient { .. } => true,
            Self::ExecutionResult { first, second } | Self::ExecutionRecorded { first, second } => {
                [first, second].contains(&PlanBlockReason::OpeningMarginInsufficient.code())
            }
            _ => false,
        }
    }

    /// Scheduling waits do not re-evaluate an order and must not erase its minimum-size reason.
    pub(super) fn after(self, previous: Option<Self>) -> Self {
        match (previous, self) {
            (
                Some(blocked @ Self::OpeningMinimumBlocked { .. }),
                Self::PairLockBusy
                | Self::BatchIdle {
                    reason:
                        "astro-order-rate-limit" | "fr-calculation-throttle" | "mode-signal-wait",
                },
            ) => blocked,
            _ => self,
        }
    }

    #[allow(clippy::too_many_lines)] // Keep the stable public codes and their Chinese text together.
    pub(super) fn diagnostic(self) -> Option<HedgingExecutionDiagnostic> {
        let (code, message) = match self {
            Self::OpeningBalanceUnavailable { role } => (
                "opening-balance-unavailable",
                format!(
                    "{} 缺少结算/计价币可用余额，暂不提交本次订单。",
                    leg_label(role)
                ),
            ),
            Self::OpeningBalanceInsufficient {
                role,
                available,
                minimum_per_leg,
            } => (
                "opening-balance-below-minimum",
                format!(
                    "{} 可用余额 {}，低于本批每腿最低金额 {}，暂不提交本次订单。",
                    leg_label(role),
                    available.normalize(),
                    minimum_per_leg.normalize()
                ),
            ),
            Self::OrderQuantityZero {
                selected_notional,
                common_step,
                minimum_opening_notional,
            } => {
                let minimum = minimum_opening_notional.map_or_else(String::new, |value| {
                    format!(
                        "；按当前价格与交易规则，双腿最低开仓金额 {}",
                        value.normalize()
                    )
                });
                (
                    "order-quantity-rounded-to-zero",
                    format!(
                        "本轮没有可提交数量（本批可用金额 {}，共同步长 {}）{}。请检查市场最小下单要求、可用余额与剩余仓位额度。",
                        selected_notional.normalize(),
                        common_step.normalize(),
                        minimum
                    ),
                )
            }
            Self::OpeningBlockAboveCapacity {
                minimum_quantity,
                minimum_notional,
                capacity_notional,
                position_limit,
            } => (
                "opening-block-above-capacity",
                format!(
                    "最小开仓块 {}（约 {} 计价币，含交易所最小数量、minNotional 与共同步长）超过规模上限 {} 可容纳的 {} 计价币，未下单。请调高规模上限。",
                    minimum_quantity.normalize(),
                    minimum_notional.round_dp(4).normalize(),
                    position_limit.normalize(),
                    capacity_notional.round_dp(4).normalize()
                ),
            ),
            Self::OpeningAmountBelowMinimum {
                selected_notional,
                minimum_pair_notional,
            } => (
                "opening-amount-below-minimum",
                format!(
                    "本批两腿金额 {}，低于双腿最低开仓金额 {}（含最小数量、minNotional 和共同步长），未下单。",
                    selected_notional.normalize(),
                    minimum_pair_notional.normalize()
                ),
            ),
            Self::OpeningMinimumBlocked { role, reason } => {
                let detail = match reason {
                    PlanBlockReason::OpeningNotionalBelowMinimum { notional, minimum } => format!(
                        "预计开仓金额 {} 计价币，低于交易所最低 {} 计价币",
                        notional.normalize(),
                        minimum.normalize()
                    ),
                    PlanBlockReason::OpeningQuantityBelowMinimum { quantity, minimum } => format!(
                        "预计开仓数量 {}，低于交易所最低可执行数量 {}",
                        quantity.normalize(),
                        minimum.normalize()
                    ),
                    _ => reason.to_string(),
                };
                (
                    "opening-leg-below-minimum",
                    format!(
                        "{} {detail}，本次开仓未提交。请检查每笔金额、阶梯增量及剩余仓位额度。",
                        leg_label(role)
                    ),
                )
            }
            Self::InstrumentNotReady { role, reason } => (
                "instrument-not-ready",
                format!("{} {reason}", leg_label(role)),
            ),
            Self::MissingAccountState { role } | Self::ExecutionPortUnavailable { role } => (
                "account-not-ready",
                format!(
                    "{} 账户产品尚未就绪或仓位方向不匹配，暂不提交订单。",
                    leg_label(role)
                ),
            ),
            Self::MissingMetadata { role } => (
                "metadata-unavailable",
                format!("{} 缺少交易规则，等待产品数据。", leg_label(role)),
            ),
            Self::MarketDataUnavailable { error, .. } => (
                super::pair_bbo_error_name(error),
                "两腿盘口缺失、无效或已超过有效期，等待有效行情。".into(),
            ),
            Self::PendingIntent => (
                "pending-intent",
                "等待未决订单回报；超时后按卡片恢复规则处理。".into(),
            ),
            Self::PairLockBusy => (
                "pair-lock-busy",
                "交易组合正在执行或修复，等待组合锁释放。".into(),
            ),
            Self::InvalidBalance { .. } => (
                "pair-not-converged",
                "两腿仓位尚未配平或方向不匹配，暂不提交正常双腿订单。".into(),
            ),
            Self::StrategyParametersMissing | Self::NotionalSettingsMissing { .. } => (
                "strategy-settings-missing",
                "缺少完整的策略或金额设置，请编辑检查。".into(),
            ),
            Self::CommonLotStepUnavailable { .. } | Self::OrderSizeUnavailable => (
                "order-size-unavailable",
                "交易规则或金额无法换算为有效下单数量，请检查策略配置。".into(),
            ),
            Self::ExecutionResult { first, second } | Self::ExecutionRecorded { first, second }
                if !matches!(
                    (first, second),
                    ("submitted" | "noop", "submitted" | "noop")
                ) =>
            {
                (
                    "pair-execution-incomplete",
                    format!(
                        "本轮订单未全部提交：A {}，B {}。请查看交易日志或账户状态。",
                        result_label(first),
                        result_label(second)
                    ),
                )
            }
            Self::BatchIdle {
                reason: "mode-signal-wait",
            } => (
                "mode-signal-wait",
                "当前交易模式正在等待机会确认；仅在后续行情变化时重新判断。".into(),
            ),
            Self::BatchIdle {
                reason: "astro-stop-trade" | "stock-unknown-no-resubmit",
            } => (
                "astro-stop-trade",
                "订单结果尚未确认，自动交易已暂停。请核对交易所订单和持仓；仍可手动清仓。".into(),
            ),
            Self::BatchIdle {
                reason: "astro-book-freshness",
            } => (
                "astro-book-freshness",
                "盘口源时间、两腿时差或更新间隔未通过准入，等待有效行情。".into(),
            ),
            Self::BatchIdle {
                reason: "invalid-fr-value-ratio-requires-edit",
            } => (
                "invalid-fr-value-ratio-requires-edit",
                "旧版期汇价值比例尚未迁移；请先清仓，空仓后编辑保存。".into(),
            ),
            Self::BatchIdle {
                reason: "stable-fx-unavailable",
            } => (
                "stable-fx-unavailable",
                "两腿计价币不同，但缺少可用的稳定币汇率，暂停开仓；平仓不受影响。".into(),
            ),
            Self::BatchIdle {
                reason: "open-close-signal-conflict",
            } => (
                "open-close-signal-conflict",
                "当前开仓和平仓条件同时成立，未提交订单，请检查阶梯阈值。".into(),
            ),
            Self::BatchIdle { .. }
            | Self::ExecutionResult { .. }
            | Self::ExecutionRecorded { .. } => return None,
        };
        Some(HedgingExecutionDiagnostic { code, message })
    }
}

/// Uses confirmed card attribution only; sub-lot dust is not an executable single leg.
pub(super) fn single_leg_position_diagnostic(
    long: Decimal,
    short: Decimal,
    scale: Decimal,
    long_step: Decimal,
    short_step: Decimal,
) -> Option<HedgingExecutionDiagnostic> {
    let step = common_lot_step(long_step, short_step, scale)?;
    ((long >= step && short.is_zero()) || (short >= step * scale && long.is_zero())).then(|| {
        HedgingExecutionDiagnostic {
            code: "single-leg-position",
            message: format!(
                "单腿持仓：A 数量 {}，B 数量 {}。请核对订单和持仓；可使用一键清仓处理本卡片仓位。",
                long.normalize(),
                short.normalize()
            ),
        }
    })
}

/// Card hint for a leg whose product stopped trading, with the venue's native status.
pub(crate) fn halted_instrument_diagnostic(role: &str, status: &str) -> HedgingExecutionDiagnostic {
    HedgingExecutionDiagnostic {
        code: "instrument-halted",
        message: format!(
            "{} {}交易所状态：{status}。",
            leg_label(role),
            super::INSTRUMENT_HALTED_REASON
        ),
    }
}

/// 腿所在账户同步降级时的卡片诊断；`detail` 已是脱敏后的账户运行时说明。
pub(crate) fn degraded_account_diagnostic(role: &str, detail: &str) -> HedgingExecutionDiagnostic {
    HedgingExecutionDiagnostic {
        code: "account-sync-degraded",
        message: format!(
            "{} 账户同步异常：{detail} 仓位与余额可能已过期，下单判断（含可平仓位）暂不可靠。",
            leg_label(role)
        ),
    }
}

fn leg_label(role: &str) -> &'static str {
    if role == "long" {
        "A 做多腿"
    } else {
        "B 做空腿"
    }
}

pub(crate) fn result_label(result: &str) -> Cow<'static, str> {
    Cow::Borrowed(match result {
        "submitted" => "已提交",
        "preparation-failed" => "下单准备失败",
        "submit-failed" => "提交失败或结果待确认",
        "margin-insufficient" => "可用保证金不足，未开仓",
        "margin-unavailable" => "可用保证金尚未更新，暂不开仓",
        "peer-unavailable" => "另一腿无法开仓，本腿也未开仓",
        "insufficient-account-position" => "账户可平仓位不足，本卡片分账待核验",
        "position-direction-mismatch" => "账户仓位方向与本腿不匹配",
        "hedge-mode-required" => "账户持仓模式不支持本腿，请核对交易所账户模式",
        "stale-quote" => "盘口已过期，等待有效盘口",
        "plan-noop" => "目标未达成，本批受最小数量/金额或只减仓限制",
        "noop" => "无需下单",
        // 其余均为 PlanBlockReason::code()，保留具体拦截码便于对照交易日志。
        code => return Cow::Owned(format!("未通过执行检查（{code}）")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_minimum_reports_leg_amount_and_single_leg_survives_without_an_error() {
        let blocked = HedgingTickObservation::OpeningMinimumBlocked {
            role: "short",
            reason: PlanBlockReason::OpeningNotionalBelowMinimum {
                notional: Decimal::new(4_924_672, 6),
                minimum: Decimal::from(5),
            },
        };
        let waiting = HedgingTickObservation::BatchIdle {
            reason: "astro-order-rate-limit",
        };
        let diagnostic = waiting.after(Some(blocked)).diagnostic().unwrap();
        assert!(
            HedgingTickObservation::ExecutionRecorded {
                first: "submitted",
                second: "submitted"
            }
            .after(Some(blocked))
            .diagnostic()
            .is_none()
        );
        assert_eq!(diagnostic.code, "opening-leg-below-minimum");
        assert!(
            diagnostic
                .message
                .contains("B 做空腿 预计开仓金额 4.924672 计价币")
        );
        assert!(diagnostic.message.contains("交易所最低 5 计价币"));
        let warn = |a, b| {
            single_leg_position_diagnostic(
                a,
                b,
                Decimal::ONE,
                Decimal::new(1, 7),
                Decimal::new(1, 1),
            )
        };
        let holding = Decimal::new(1_277_198, 5);
        assert_eq!(
            warn(holding, Decimal::ZERO).unwrap().code,
            "single-leg-position"
        );
        assert!(warn(Decimal::ZERO, holding).is_some());
        assert!(warn(holding, Decimal::new(128, 1)).is_none());
        assert!(warn(Decimal::new(3, 7), Decimal::ZERO).is_none());
        assert!(warn(Decimal::ZERO, Decimal::ZERO).is_none());
    }

    #[test]
    fn stopped_card_is_visible_and_valid_single_leg_submission_is_not_an_error() {
        let stopped = HedgingTickObservation::BatchIdle {
            reason: "astro-stop-trade",
        }
        .diagnostic()
        .unwrap();
        assert_eq!(stopped.code, "astro-stop-trade");
        assert_eq!(
            stopped.message,
            "订单结果尚未确认，自动交易已暂停。请核对交易所订单和持仓；仍可手动清仓。"
        );
        assert!(!stopped.message.contains("恢复次数"));
        assert!(!stopped.message.contains("未决订单数量"));
        assert!(
            HedgingTickObservation::ExecutionRecorded {
                first: "submitted",
                second: "noop"
            }
            .diagnostic()
            .is_none()
        );
    }

    #[test]
    fn formats_native_rejection_details_for_each_failed_leg_and_redacts_queries() {
        let long = HedgingLeg {
            venue: arb_domain::Venue::Binance,
            market_type: arb_domain::MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "fixture".into(),
        };
        let short = HedgingLeg {
            venue: arb_domain::Venue::Okx,
            market_type: arb_domain::MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            account_id: "fixture".into(),
        };
        let insufficient = LegExecutionResult::SubmitFailed(
            OrderExecutionError::insufficient_funds("-2019", "Margin is insufficient"),
        );
        let rejected = LegExecutionResult::PreparationFailed(OrderExecutionError::Rejected {
            status: 400,
            code: "51008".into(),
            message: "Order failed: signature=private-value&api_key=another-secret".into(),
        });
        let message =
            format_execution_errors(&[(&long, &insufficient), (&short, &rejected)]).unwrap();
        assert!(message.contains("Binance BTCUSDT：Margin is insufficient（code -2019）"));
        assert!(message.contains("Okx BTC-USDT-SWAP"));
        assert!(message.contains("code 51008"));
        assert!(message.contains("signature=[REDACTED]"));
        assert!(message.contains("api_key=[REDACTED]"));
        assert!(!message.contains("private-value"));
        assert!(!message.contains("another-secret"));
    }

    #[tokio::test]
    async fn records_failures_on_the_card_and_does_not_clear_them_on_noop() {
        let runtime = RuntimeHedgingStore::default();
        let leg = HedgingLeg {
            venue: arb_domain::Venue::Binance,
            market_type: arb_domain::MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "fixture".into(),
        };
        let failed = LegExecutionResult::SubmitFailed(OrderExecutionError::insufficient_funds(
            "-2019",
            "Margin is insufficient",
        ));
        record_execution_errors(&runtime, "fixture", &[(&leg, &failed)]).await;

        let card = runtime.card("fixture").await;
        {
            let mut card = card.lock().await;
            assert!(card.stopped);
            assert!(
                card.execution_error
                    .as_deref()
                    .is_some_and(|message| message.contains("code -2019"))
            );
            card.stopped = false;
        }

        let noop = LegExecutionResult::Noop;
        record_execution_errors(&runtime, "fixture", &[(&leg, &noop)]).await;
        let card = card.lock().await;
        assert!(!card.stopped);
        assert!(
            card.execution_error
                .as_deref()
                .is_some_and(|message| message.contains("code -2019"))
        );
    }

    #[test]
    fn diagnostics_clear_for_balanced_idle_or_submitted_pairs() {
        assert!(
            HedgingTickObservation::ExecutionResult {
                first: "noop",
                second: "noop"
            }
            .diagnostic()
            .is_none()
        );
        assert!(
            HedgingTickObservation::ExecutionRecorded {
                first: "submitted",
                second: "submitted"
            }
            .diagnostic()
            .is_none()
        );
        let failure = HedgingTickObservation::ExecutionRecorded {
            first: "preparation-failed",
            second: "submitted",
        }
        .diagnostic()
        .unwrap();
        assert_eq!(failure.code, "pair-execution-incomplete");
        assert!(failure.message.contains("下单准备失败"));
    }

    #[test]
    fn contract_mode_diagnostic_is_distinct_from_account_readiness() {
        let diagnostic = HedgingTickObservation::InstrumentNotReady {
            role: "short",
            reason: "合约为单向持仓，禁止下单。",
        }
        .diagnostic()
        .unwrap();
        assert_eq!(diagnostic.code, "instrument-not-ready");
        assert_eq!(diagnostic.message, "B 做空腿 合约为单向持仓，禁止下单。");
        assert_ne!(
            diagnostic.code,
            HedgingTickObservation::ExecutionPortUnavailable { role: "short" }
                .diagnostic()
                .unwrap()
                .code
        );
    }

    #[test]
    fn diagnostics_distinguish_missing_cash_zero_cash_and_zero_lot() {
        let missing = HedgingTickObservation::OpeningBalanceUnavailable { role: "short" }
            .diagnostic()
            .unwrap();
        assert!(missing.message.contains("B 做空腿 缺少"));
        let empty = HedgingTickObservation::OpeningBalanceInsufficient {
            role: "long",
            available: Decimal::ZERO,
            minimum_per_leg: Decimal::from(5),
        }
        .diagnostic()
        .unwrap();
        assert_ne!(missing.code, empty.code);
        assert!(empty.message.contains("A 做多腿 可用余额 0"));
        let small = HedgingTickObservation::OrderQuantityZero {
            selected_notional: Decimal::from(20),
            common_step: Decimal::new(1, 2),
            minimum_opening_notional: Some(Decimal::new(390_486, 4)),
        }
        .diagnostic()
        .unwrap();
        assert!(small.message.contains("39.0486"));
        assert!(small.message.contains("市场最小下单要求"));
        assert!(
            serde_json::to_value(small)
                .unwrap()
                .get("message")
                .unwrap()
                .is_string()
        );
    }
}
