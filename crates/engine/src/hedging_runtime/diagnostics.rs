//! 将正常执行与人工清仓的类型化执行结果投影为控制台只读提示。
//!
//! 输入为内存中的 Tick 观测、卡片资金不足记录和两腿分账，输出诊断码与提示。
//! 执行拒绝记录、资金门禁和人工清仓由调用方处理。

use super::{HedgingTickObservation, executor::leg_role};
use crate::{
    FundsExcess, FundsShortage, PlanBlockReason, common_lot_step,
    execution_result_label as result_label,
};
use arb_domain::EpisodeLeg;
use rust_decimal::Decimal;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct HedgingExecutionDiagnostic {
    pub code: &'static str,
    pub message: String,
}

/// 交易所因资金不足拒单后的说明：哪一边没钱、多出的仓位处理到哪一步、怎么恢复。
pub(super) fn funds_shortage_diagnostic(shortage: &FundsShortage) -> HedgingExecutionDiagnostic {
    let excess = match shortage.excess {
        FundsExcess::Closing(leg) => {
            format!("正在平掉{}多出的仓位，", leg_label(leg_role(leg)))
        }
        FundsExcess::Closed(leg) => {
            format!("已平掉{}多出的仓位，", leg_label(leg_role(leg)))
        }
        FundsExcess::Unchecked | FundsExcess::Even => String::new(),
    };
    HedgingExecutionDiagnostic {
        code: "funds-opening-disabled",
        message: format!(
            "{}。{excess}已禁止开仓，平仓和止损照常。补足余额后，在卡片设置里取消勾选“禁开”即可恢复开仓。",
            shortage.refusal
        ),
    }
}

/// One refused leg in the operator's words, followed by the venue's own reason.
pub(super) fn funds_refusal(leg: EpisodeLeg, opening: bool, detail: &str) -> String {
    format!(
        "{}余额不足，{}被拒绝（{detail}）",
        leg_label(leg_role(leg)),
        if opening { "开仓" } else { "平仓" }
    )
}

impl HedgingTickObservation {
    /// Scheduling waits do not re-evaluate an order and must not erase its minimum-size reason.
    pub(super) fn after(self, previous: Option<Self>) -> Self {
        match (previous, self) {
            (
                Some(blocked @ Self::OpeningMinimumBlocked { .. }),
                Self::PairLockBusy
                | Self::BatchIdle {
                    reason: "card-order-rate-limit" | "fr-calculation-throttle" | "mode-signal-wait",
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
                "等待上一单的成交结果；结果查清前不会下新单。".into(),
            ),
            Self::PairLockBusy => (
                "pair-lock-busy",
                "交易组合正在执行或修复，等待组合锁释放。".into(),
            ),
            Self::StrategyParametersMissing | Self::NotionalSettingsMissing { .. } => (
                "strategy-settings-missing",
                "缺少完整的策略或金额设置，请编辑检查。".into(),
            ),
            Self::OrderSizeUnavailable => (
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
                "当前交易模式正在等待机会确认；中途掉出条件会重新计时。".into(),
            ),
            Self::BatchIdle {
                reason: "card-stop-trade",
            } => (
                "card-stop-trade",
                "卡片已停单，自动交易暂停。请核对交易所订单和持仓；仍可手动清仓。".into(),
            ),
            Self::BatchIdle {
                reason: "card-book-freshness",
            } => (
                "card-book-freshness",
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

/// Strategy card hint for a leg whose product stopped trading, with the venue's native status.
#[must_use]
pub fn halted_instrument_diagnostic(role: &str, status: &str) -> HedgingExecutionDiagnostic {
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
#[must_use]
pub fn degraded_account_diagnostic(role: &str, detail: &str) -> HedgingExecutionDiagnostic {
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
            reason: "card-order-rate-limit",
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
            reason: "card-stop-trade",
        }
        .diagnostic()
        .unwrap();
        assert_eq!(stopped.code, "card-stop-trade");
        assert_eq!(
            stopped.message,
            "卡片已停单，自动交易暂停。请核对交易所订单和持仓；仍可手动清仓。"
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
        let small = HedgingTickObservation::OpeningBlockAboveCapacity {
            minimum_quantity: Decimal::new(1, 2),
            minimum_notional: Decimal::new(195_243, 4),
            capacity_notional: Decimal::TEN,
            position_limit: Decimal::from(20),
        }
        .diagnostic()
        .unwrap();
        assert!(small.message.contains("19.5243"));
        assert!(
            serde_json::to_value(small)
                .unwrap()
                .get("message")
                .unwrap()
                .is_string()
        );
    }
}
