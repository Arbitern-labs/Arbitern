//! 策略卡片的进程内等待、异常停单、人工清仓进度和盘口样本状态。
//!
//! 输入当前 pending 数量、原调用次数与时间，输出继续、等待、重调或停止；控制重建共享同一状态。
//! 本模块不查询交易所、不提交订单，不把审计账本或 Episode 当作交易许可。

use crate::{CardBooks, TradingModeState};

#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)] // Independent flags represent orthogonal card state; none is an alternative phase.
pub struct CardState {
    pub(crate) tick_judgements: Vec<crate::core_events::Judgement>,
    pub(crate) event_risk: (bool, bool),
    pub(crate) event_fx_blocked: bool,
    pub books: CardBooks,
    pub price_alert: crate::CardPriceAlertState,
    pub started_at_ns: Option<i64>,
    pub trading_mode: TradingModeState,
    pub last_trade_ns: Option<i64>,
    pub last_calculation_ns: Option<i64>,
    pub stopped: bool,
    /// Last execution failure, preserved for the operator instead of replacing it with a limit.
    pub execution_error: Option<String>,
    /// Background manual-close progress, including the exact blocked leg and execution reason.
    pub manual_close_status: Option<String>,
    /// Wait for the immutable retirement marker before persisting Disabled.
    pub manual_close_reset_at: Option<i64>,
    pub manual_close_check_at: Option<i64>,
    pub single_leg: bool,
    pub ab_pending: Option<CardAbPending>,
    pub disable_open: bool,
    /// Stop loss fired with a position; reduce-only closing continues until flat.
    pub stop_loss_closing: bool,
    /// Latest stop-loss trigger time that had a position, shown on the spread chart.
    pub stop_loss_at_ms: Option<i64>,
    pub risk_reduction: bool,
    pub risk_recovery_used: bool,
    pub rebalance: Option<arb_domain::CardRebalanceMode>,
    /// One-shot manual open request time; the next signal batch consumes it at minimum size.
    pub manual_open_requested_ns: Option<i64>,
    pub adjustment_to_persist: Option<i64>,
    pub pause_to_persist: bool,
    /// Funds shortage disabled this card; re-enabling it (not other stop causes) resumes trading.
    pub funds_paused: bool,
    /// Close ladder tier last compared by the signal Tick; read-only card display.
    pub close_ladder: Option<crate::CloseLadderSelection>,
}

/// Only the second leg of one AB call is retained, never a whole position target.
#[derive(Debug, Clone, Copy)]
pub struct CardAbPending {
    pub leg: arb_domain::EpisodeLeg,
    pub opening: bool,
    pub quantity: rust_decimal::Decimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardPendingAction {
    Continue,
    Wait,
    Retry,
    Stop,
}

impl CardState {
    /// The operator re-enabled a funds-paused card: clear that pause and its message only.
    /// Other stopTrade causes keep their own card clearing rules.
    pub fn resume_after_funds_pause(&mut self) -> bool {
        if !self.funds_paused {
            return false;
        }
        self.funds_paused = false;
        self.stopped = false;
        self.execution_error = None;
        true
    }

    /// Risk reduction gets one reset of an abnormally stopped card before applying its 12-call cap.
    pub fn recover_for_risk(&mut self, force_reduce: bool) -> bool {
        if !force_reduce || !self.stopped || self.risk_recovery_used {
            return false;
        }
        self.risk_recovery_used = true;
        self.stopped = false;
        self.single_leg = false;
        true
    }

    /// Pending timeout is strict >8000ms; two remaining descriptors stop,
    /// ordinary limit 2 includes the original call; risk reduction supplies limit 12.
    pub fn pending_action(
        &mut self,
        pending_count: usize,
        attempts: u32,
        attempt_limit: u32,
        now_ns: i64,
    ) -> CardPendingAction {
        if pending_count == 0 {
            return CardPendingAction::Continue;
        }
        if self.stopped {
            return CardPendingAction::Stop;
        }
        if self
            .last_trade_ns
            .is_none_or(|last| now_ns.saturating_sub(last) <= 8_000_000_000)
        {
            return CardPendingAction::Wait;
        }
        if pending_count >= 2 || attempts >= attempt_limit {
            self.stopped = true;
            self.single_leg = true;
            return CardPendingAction::Stop;
        }
        self.last_trade_ns = Some(now_ns);
        CardPendingAction::Retry
    }
}

/// SF/SS preTradeRebalance works in A units and leaves venue/permission checks to the caller.
#[must_use]
pub fn card_pretrade_rebalance(
    positions: [rust_decimal::Decimal; 2],
    minimum: rust_decimal::Decimal,
    step: rust_decimal::Decimal,
    prices: [rust_decimal::Decimal; 2],
    opening: bool,
) -> Option<(arb_domain::EpisodeLeg, rust_decimal::Decimal)> {
    use rust_decimal::Decimal;
    if minimum <= Decimal::ZERO
        || step <= Decimal::ZERO
        || positions.iter().any(|q| *q < Decimal::ZERO)
    {
        return None;
    }
    let diff = positions[0] - positions[1];
    let quantity = diff.abs();
    if quantity < step {
        return None;
    }
    let long = (diff < Decimal::ZERO) == opening;
    let price = prices[usize::from(!long)];
    if price <= Decimal::ZERO || quantity * price < Decimal::from(8) {
        return None;
    }
    let quantity = if quantity >= minimum {
        minimum
    } else {
        (quantity / step).floor() * step
    };
    (quantity >= step && quantity * price >= Decimal::new(1011, 2)).then_some((
        if long {
            arb_domain::EpisodeLeg::Long
        } else {
            arb_domain::EpisodeLeg::Short
        },
        quantity,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_recovery_can_clear_a_stopped_card_only_once() {
        let mut card = CardState {
            stopped: true,
            single_leg: true,
            ..Default::default()
        };
        assert!(!card.recover_for_risk(false));
        assert!(card.recover_for_risk(true));
        assert!(!card.stopped && !card.single_leg);
        card.stopped = true;
        assert!(!card.recover_for_risk(true));
    }

    #[test]
    fn pretrade_rebalance_selects_missing_or_excess_leg_and_enforces_value_floor() {
        use arb_domain::EpisodeLeg::{Long, Short};
        use rust_decimal::Decimal as D;
        assert_eq!(
            card_pretrade_rebalance(
                [D::from(2), D::ONE],
                D::ONE,
                D::new(1, 1),
                [D::from(20); 2],
                true
            ),
            Some((Short, D::ONE))
        );
        assert_eq!(
            card_pretrade_rebalance(
                [D::from(2), D::ONE],
                D::ONE,
                D::new(1, 1),
                [D::from(20); 2],
                false
            ),
            Some((Long, D::ONE))
        );
        assert!(
            card_pretrade_rebalance(
                [D::from(2), D::ONE],
                D::ONE,
                D::new(1, 1),
                [D::TEN; 2],
                false
            )
            .is_none()
        );
    }

    #[test]
    fn late_confirmation_does_not_restart_a_stopped_pending_order() {
        let mut card = CardState {
            last_trade_ns: Some(0),
            ..Default::default()
        };
        assert_eq!(
            card.pending_action(2, 1, 2, 9_000_000_000),
            CardPendingAction::Stop
        );
        assert_eq!(
            card.pending_action(1, 1, 2, 10_000_000_000),
            CardPendingAction::Stop
        );
        assert_eq!(card.last_trade_ns, Some(0));
        assert!(card.recover_for_risk(true));
        assert_eq!(
            card.pending_action(1, 1, 12, 10_000_000_000),
            CardPendingAction::Retry
        );
    }

    #[test]
    fn pending_timeout_and_original_inclusive_limit_match_card() {
        let mut card = CardState {
            last_trade_ns: Some(0),
            ..Default::default()
        };
        assert_eq!(
            card.pending_action(1, 1, 2, 8_000_000_000),
            CardPendingAction::Wait
        );
        assert_eq!(
            card.pending_action(1, 1, 2, 8_000_000_001),
            CardPendingAction::Retry
        );
        assert_eq!(
            card.pending_action(1, 2, 2, 16_000_000_002),
            CardPendingAction::Stop
        );
        assert!(card.single_leg);
        let mut card = CardState {
            last_trade_ns: Some(0),
            ..Default::default()
        };
        assert_eq!(
            card.pending_action(2, 1, 2, 8_000_000_001),
            CardPendingAction::Stop
        );
        let mut card = CardState::default();
        assert_eq!(card.pending_action(0, 0, 2, 0), CardPendingAction::Continue);
    }
}
