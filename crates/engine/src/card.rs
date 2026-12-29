//! 策略卡片的进程内等待、异常停单、人工清仓进度和盘口样本状态。
//!
//! 控制重建共享同一状态；下单判断在 `hedging_runtime/executor.rs`。
//! 本模块不查询交易所、不提交订单，不把审计账本或 Episode 当作交易许可。

use crate::{CardBooks, SteadySignal};
use arb_domain::EpisodeLeg;

/// What the last movement of the card wanted, read when one leg is left short.
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
pub enum LegCompletion {
    /// A close, or nothing since the start: only the larger leg may shrink.
    #[default]
    Reduce,
    /// An opening or a manual fill: trade exactly the missing quantity at market until the legs match.
    Fill,
}

#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)] // Independent flags represent orthogonal card state; none is an alternative phase.
pub struct CardState {
    pub(crate) tick_judgements: Vec<crate::core_events::Judgement>,
    pub(crate) event_risk: (bool, bool),
    pub(crate) event_fx_blocked: bool,
    pub books: CardBooks,
    pub price_alert: crate::CardPriceAlertState,
    pub started_at_ns: Option<i64>,
    /// How long the current open or close signal has held without interruption.
    pub steady: SteadySignal,
    /// How to finish the last movement when it leaves the legs uneven.
    pub completion: LegCompletion,
    /// Latest definite refusal; a forced reduction waits before it tries the venue again.
    pub refused_at_ns: Option<i64>,
    /// A liquidation or ADL fill is being allocated. The missing quantity must not be bought back.
    pub forced_fill: bool,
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
    pub disable_open: bool,
    /// Stop loss fired with a position; reduce-only closing continues until flat.
    pub stop_loss_closing: bool,
    /// Latest stop-loss trigger time that had a position, shown on the spread chart.
    pub stop_loss_at_ms: Option<i64>,
    pub risk_reduction: bool,
    pub rebalance: Option<arb_domain::CardRebalanceMode>,
    /// One-shot manual open request time; the next signal batch consumes it at minimum size.
    pub manual_open_requested_ns: Option<i64>,
    pub adjustment_to_persist: Option<i64>,
    pub pause_to_persist: bool,
    /// Why a funds refusal forbade opening, shown until the operator allows opening again.
    pub funds_shortage: Option<FundsShortage>,
    /// Close ladder tier last compared by the signal Tick; read-only card display.
    pub close_ladder: Option<crate::CloseLadderSelection>,
}

/// Display-only record of a funds refusal. `CardState::disable_open` is what blocks openings.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct FundsShortage {
    /// The refused leg and the venue's own reason.
    pub refusal: String,
    pub excess: FundsExcess,
}

/// The leg that was left larger by the refusal, as the evaluations after it saw it.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum FundsExcess {
    Unchecked,
    Closing(EpisodeLeg),
    Closed(EpisodeLeg),
    Even,
}

impl CardState {
    /// The venue refused an order for lack of funds. The card keeps running, but only to reduce:
    /// opening is forbidden and the next evaluation shrinks the larger leg instead of filling.
    /// `retry_from_ns` is set when a reduction was refused, so that it is not repeated every Tick.
    pub(crate) fn forbid_opening_for_funds(&mut self, refusal: String, retry_from_ns: Option<i64>) {
        self.disable_open = true;
        self.completion = LegCompletion::Reduce;
        if retry_from_ns.is_some() {
            self.refused_at_ns = retry_from_ns;
        } else {
            // Legs handed to the operator are not evened. The refused opening just added to them.
            self.single_leg = false;
        }
        let excess = self
            .funds_shortage
            .take()
            .map_or(FundsExcess::Unchecked, |shortage| shortage.excess);
        self.funds_shortage = Some(FundsShortage { refusal, excess });
    }

    /// Follows the excess left by the refusal until it is gone; later imbalances are unrelated.
    pub(crate) fn observe_funds_excess(&mut self, larger: Option<EpisodeLeg>) {
        if let Some(shortage) = &mut self.funds_shortage {
            shortage.excess = match (shortage.excess, larger) {
                (FundsExcess::Unchecked | FundsExcess::Closing(_), Some(leg)) => {
                    FundsExcess::Closing(leg)
                }
                (FundsExcess::Unchecked, None) => FundsExcess::Even,
                (FundsExcess::Closing(leg), None) => FundsExcess::Closed(leg),
                (settled, _) => settled,
            };
        }
    }

    /// The operator allows opening again, which also ends an unfinished stop-loss close.
    pub(crate) fn allow_opening(&mut self) {
        self.disable_open = false;
        self.stop_loss_closing = false;
        self.funds_shortage = None;
    }
}
