//! 正常交易、修復及清理共用的訂單身份、交易腿定位和執行結果輔助。
//!
//! 從領域交易腿取得賬戶、行情和鎖的身份，並在執行返回後更新內存診斷。
//! 交易所協議、信號計算、發單與持久化由調用方負責。

use anyhow::{Context, Result};
use arb_domain::{AccountScope, ClientOrderId, HedgingLeg, market_pair, market_pair_id};
use arb_ports::OrderExecutionError;
use std::borrow::Cow;

use crate::{LegExecutionResult, PairLegLockKey, RuntimeHedgingStore, account_runtime_error};

/// Generates an 18-character alphanumeric ID for normal, repair and cleanup execution.
/// The format fits products that require alphanumerics and limit IDs to 18 characters.
///
/// # Errors
/// Returns an error if secure randomness is unavailable or ID validation fails.
pub fn execution_client_order_id() -> Result<ClientOrderId> {
    let mut bytes = [0_u8; 11];
    getrandom::fill(&mut bytes).context("failed to generate client order id")?;
    Ok(ClientOrderId::new(base32::encode(
        base32::Alphabet::Rfc4648 { padding: false },
        &bytes,
    ))?)
}

pub fn hedging_account_scope(leg: &HedgingLeg) -> AccountScope {
    AccountScope {
        venue: leg.venue,
        account_id: leg.account_id.clone(),
    }
}

pub fn pair_leg_lock_key(leg: &HedgingLeg) -> PairLegLockKey {
    PairLegLockKey::new(
        hedging_account_scope(leg),
        leg.market_type,
        leg.instrument.clone(),
    )
}

pub fn hedging_pair(leg: &HedgingLeg) -> String {
    market_pair(leg.venue, leg.market_type, &leg.instrument)
}

pub fn hedging_pair_id(leg: &HedgingLeg) -> arb_domain::PairId {
    market_pair_id(leg.venue, leg.market_type, &leg.instrument)
}

/// Records definitive execution failures on the in-memory card after all leg futures return.
/// This never queries an exchange or persistence port; successful and blocked results leave an
/// earlier exchange error visible until an explicit operator action clears it.
pub async fn record_execution_errors(
    runtime: &RuntimeHedgingStore,
    id: &str,
    results: &[(&HedgingLeg, &LegExecutionResult)],
) -> Option<crate::core_events::Judgement> {
    let message = format_execution_errors(results)?;
    let refused = results.iter().any(|(_, result)| is_refused(result));
    if refused {
        let card = runtime.card(id).await;
        card.lock().await.refused_at_ns = Some(crate::strategy_positions::timestamp_ns());
    }
    let card = runtime.card(id).await;
    let mut card = card.lock().await;
    card.execution_error = Some(message);
    // An unknown result is not a refusal. The open order already blocks new ones until queried.
    if !refused {
        return None;
    }
    (!std::mem::replace(&mut card.stopped, true)).then_some(
        crate::core_events::Judgement::StopTrade {
            stopped: true,
            reason_code: "execution_failed",
        },
    )
}

pub(crate) const fn is_funds_refusal(result: &LegExecutionResult) -> bool {
    matches!(
        result,
        LegExecutionResult::PreparationFailed(OrderExecutionError::InsufficientFunds { .. })
            | LegExecutionResult::SubmitFailed(OrderExecutionError::InsufficientFunds { .. })
    )
}

fn is_refused(result: &LegExecutionResult) -> bool {
    match result {
        LegExecutionResult::PreparationFailed(error) => {
            !matches!(error, OrderExecutionError::DataParse(_))
        }
        LegExecutionResult::SubmitFailed(error) => !matches!(
            error,
            OrderExecutionError::DataParse(_)
                | OrderExecutionError::NotFilled { .. }
                | OrderExecutionError::Indeterminate { .. }
                | OrderExecutionError::Transport(_)
        ),
        LegExecutionResult::Noop
        | LegExecutionResult::Blocked(_)
        | LegExecutionResult::Submitted(_) => false,
    }
}

pub(crate) fn execution_failure(
    leg: arb_domain::EpisodeLeg,
    result: &LegExecutionResult,
) -> Option<crate::core_events::Judgement> {
    let (phase, error) = match result {
        LegExecutionResult::PreparationFailed(error) => ("prepare", error),
        LegExecutionResult::SubmitFailed(error) => ("submit", error),
        _ => return None,
    };
    let reason_code = match error {
        OrderExecutionError::InvalidOrder(_) => "invalid_order",
        OrderExecutionError::UnsupportedMarket { .. } => "unsupported_market",
        OrderExecutionError::Authentication(_) => "authentication",
        OrderExecutionError::Transport(_) => "transport",
        OrderExecutionError::Protocol(_) => "protocol",
        // The account supervisor publishes typed private-data anomalies from its background task.
        OrderExecutionError::DataParse(_) | OrderExecutionError::NotFilled { .. } => return None,
        OrderExecutionError::InsufficientFunds { .. } => "insufficient_funds",
        OrderExecutionError::Rejected { .. } => "rejected",
        OrderExecutionError::OrderNotFound { .. } => "order_not_found",
        OrderExecutionError::Indeterminate { .. } => "indeterminate",
    };
    Some(crate::core_events::Judgement::ExecutionFailed {
        leg,
        phase,
        reason_code,
    })
}

pub(crate) fn format_execution_errors(
    results: &[(&HedgingLeg, &LegExecutionResult)],
) -> Option<String> {
    let errors: Vec<_> = results
        .iter()
        .filter_map(|(leg, result)| match result {
            result
                if result.is_order_data_anomaly()
                    || matches!(
                        result,
                        LegExecutionResult::SubmitFailed(OrderExecutionError::NotFilled { .. })
                    ) =>
            {
                None
            }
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
        | OrderExecutionError::Rejected { code, message, .. } => {
            format!("{}（code {code}）", account_runtime_error(message))
        }
        _ => account_runtime_error(&error.to_string()),
    };
    format!("{:?} {}：{detail}", leg.venue, leg.instrument)
}

pub fn execution_result_label(result: &str) -> Cow<'static, str> {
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
}
