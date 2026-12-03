//! 已批准目标差到原生单腿订单的数量裁剪和独立 prepare/place 执行。
//!
//! 输入卡片数量、方向 BBO、产品能力、交易规则及绑定 Port，输出计划与逐腿报告。
//! 普通、AB、比例改善和显式减仓复用同一执行器；开仓共用内存保证金额度与 prepare 屏障，减仓独立执行。
//! 真实开仓不足原生最小数量或名义量时阻塞对腿开仓；减仓 dust 与明确不下单的腿保留 Noop。
//! 数量不超过调用方批准的差额；报价预算市价买入的实际 base 成交由交易所事实记账。
//! 提交前登记内存身份和审计事件，回调重试保留旧身份供迟到事实归账。
//! 不负责信号、pending 次数、组合锁、后台查询、订阅或 SQLite/日志写入。

use crate::{AccountMirror, PairBalance, PairRepairMode, PairRepairTarget};
use arb_domain::{
    AccountPosition, ClientOrderId, InstrumentKind, InstrumentMetadata, OrderSide, PrepareOrder,
    SubmitOrder, TimeInForce, arbitern_market_capabilities_for_instrument,
};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderPreparationPort};
use rust_decimal::Decimal;
use thiserror::Error;

pub use arb_domain::ExecutionQuote;

#[derive(Debug, Clone)]
pub struct LegPlanningInput<'a> {
    pub role: HedgingLegRole,
    pub actual: AccountPosition,
    /// Desired non-negative magnitude for this exact directional position key.
    pub target_quantity: Decimal,
    /// Maximum absolute quantity allowed in this one order. `None` submits the remaining delta.
    pub max_order_quantity: Option<Decimal>,
    /// Aggressive IOC limit offset from the executable BBO, measured in instrument ticks.
    pub slippage_ticks: u32,
    pub quote: ExecutionQuote,
    pub metadata: &'a InstrumentMetadata,
    pub client_order_id: ClientOrderId,
    /// Blocks exposure-increasing plans while still allowing a pure reduction.
    pub close_only: bool,
    pub now_ns: i64,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum HedgingLegRole {
    Long,
    Short,
}

impl HedgingLegRole {
    const fn order_side(self, increasing: bool) -> OrderSide {
        match (self, increasing) {
            (Self::Long, true) | (Self::Short, false) => OrderSide::Buy,
            (Self::Long, false) | (Self::Short, true) => OrderSide::Sell,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlannedLeg {
    pub ownership: Option<arb_domain::OrderOwnership>,
    pub strategy_id: Option<String>,
    pub order: SubmitOrder,
    pub position_seed: AccountPosition,
    pub account_seed: Option<AccountPosition>,
    pub signed_delta: Decimal,
    pub opening: bool,
    pub quantity_step: Option<Decimal>,
    pub min_quantity: Option<Decimal>,
    pub min_notional: Option<Decimal>,
    pub instrument_kind: InstrumentKind,
    pub margin_asset: String,
}

#[derive(Debug, Clone)]
pub enum LegPlanDecision {
    Noop,
    Ready(Box<PlannedLeg>),
    Blocked(PlanBlockReason),
}

impl LegPlanDecision {
    /// Apply native market intent and explicit cash-buy budget before preparation.
    /// Adapters own wire units and Hyperliquid's IOC representation, not strategy compensation.
    #[must_use]
    pub fn into_card_market(mut self, reference_price: Decimal, role: HedgingLegRole) -> Self {
        if let Self::Ready(plan) = &mut self {
            plan.order.order_type = arb_domain::OrderType::Market;
            plan.order.limit_price = reference_price;
            let cash = arb_domain::PairMarketKind::from_market_type(plan.order.market_type)
                == arb_domain::PairMarketKind::Spot;
            if cash && plan.order.side == OrderSide::Buy {
                let policy =
                    arb_domain::product_execution_policy(plan.order.venue, plan.order.market_type);
                let multiplier = match role {
                    HedgingLegRole::Short => policy.cash_buy_quote_multiplier.short_role,
                    HedgingLegRole::Long => policy.cash_buy_quote_multiplier.other_roles,
                };
                plan.order.quote_quantity = multiplier.map(|factor| {
                    (plan.order.quantity * reference_price * factor).round_dp_with_strategy(
                        2,
                        rust_decimal::RoundingStrategy::MidpointAwayFromZero,
                    )
                });
            }
        }
        self
    }

    #[must_use]
    pub fn with_ownership(
        mut self,
        record: &arb_domain::HedgingRecord,
        leg: arb_domain::EpisodeLeg,
        base_asset: &str,
    ) -> Self {
        if let Self::Ready(plan) = &mut self {
            plan.strategy_id = Some(record.state.hedging.strategy.clone());
            plan.ownership = Some(arb_domain::OrderOwnership {
                transfer: record.execution.card_options.transfer,
                hedging: record.state.hedging.id.clone(),
                long: record.state.hedging.long.clone(),
                short: record.state.hedging.short.clone(),
                leg,
                opening: plan.opening,
                scale: record.state.hedging.scale,
                base_asset: base_asset.into(),
            });
        }
        self
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum LegNoopReason {
    AtTarget,
    NonPositiveOrderLimit,
    BelowQuantityStep,
    BelowMinimumQuantity,
    CloseOnly,
    BelowMinimumNotional,
}

impl LegNoopReason {
    const fn is_executable_dust(self) -> bool {
        matches!(
            self,
            Self::BelowQuantityStep | Self::BelowMinimumQuantity | Self::BelowMinimumNotional
        )
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Error)]
pub enum PlanBlockReason {
    #[error("account state is stale; exposure-increasing order is blocked")]
    StaleAccount,
    #[error("execution quote is stale")]
    StaleQuote,
    #[error("execution quote is invalid")]
    InvalidQuote,
    #[error("instrument metadata does not match the position")]
    MetadataMismatch,
    #[error("instrument metadata has no positive price tick")]
    MissingPriceTick,
    #[error("instrument metadata has no positive quantity step")]
    MissingQuantityStep,
    #[error("opening quantity {quantity} is below the executable minimum {minimum}")]
    OpeningQuantityBelowMinimum { quantity: Decimal, minimum: Decimal },
    #[error("opening notional {notional} is below the executable minimum {minimum}")]
    OpeningNotionalBelowMinimum { notional: Decimal, minimum: Decimal },
    #[error("market is not supported")]
    UnsupportedMarket,
    #[error("account position quantity must be non-negative")]
    NegativePositionQuantity,
    #[error("one-way net position points opposite to the configured hedging leg")]
    PositionDirectionMismatch,
    #[error("不支持旧单向合约执行；请先在交易所处理现有仓位并切换双向，然后停用再启用此账户产品")]
    HedgeModeRequired,
    #[error("target position quantity must be non-negative")]
    NegativeTargetQuantity,
    #[error("selected repair target cannot produce a directional correction")]
    InvalidRepairTarget,
    #[error("configured per-order quantity limit is below the selected leg's executable minimum")]
    OrderQuantityLimitNotExecutable,
    #[error("account position is insufficient after reserving other cards' attributed positions")]
    InsufficientAccountPosition,
    #[error("peer opening preparation failed; neither opening order was submitted")]
    PeerPreparationFailed,
    #[error(
        "cached available margin or leverage is unavailable; waiting for background account refresh"
    )]
    OpeningMarginUnavailable,
    #[error("cached available margin is insufficient for the approved opening orders")]
    OpeningMarginInsufficient,
}

impl PlanBlockReason {
    /// Stable kebab-case code for observations, card diagnostics and operator logs.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::StaleAccount => "stale-account",
            Self::StaleQuote => "stale-quote",
            Self::InvalidQuote => "invalid-quote",
            Self::MetadataMismatch => "metadata-mismatch",
            Self::MissingPriceTick => "missing-price-tick",
            Self::MissingQuantityStep => "missing-quantity-step",
            Self::OpeningQuantityBelowMinimum { .. } => "opening-quantity-below-minimum",
            Self::OpeningNotionalBelowMinimum { .. } => "opening-notional-below-minimum",
            Self::UnsupportedMarket => "unsupported-market",
            Self::NegativePositionQuantity => "negative-position-quantity",
            Self::PositionDirectionMismatch => "position-direction-mismatch",
            Self::HedgeModeRequired => "hedge-mode-required",
            Self::NegativeTargetQuantity => "negative-target-quantity",
            Self::InvalidRepairTarget => "invalid-repair-target",
            Self::OrderQuantityLimitNotExecutable => "order-quantity-limit-not-executable",
            Self::InsufficientAccountPosition => "insufficient-account-position",
            Self::PeerPreparationFailed => "peer-unavailable",
            Self::OpeningMarginUnavailable => "margin-unavailable",
            Self::OpeningMarginInsufficient => "margin-insufficient",
        }
    }
}

#[derive(Debug, Clone)]
enum DetailedLegPlanDecision {
    Noop(LegNoopReason),
    Ready(Box<PlannedLeg>),
    Blocked(PlanBlockReason),
}

#[derive(Debug, Clone)]
pub struct PairRepairLegPlanningInput<'a> {
    pub actual: AccountPosition,
    pub slippage_ticks: u32,
    /// The unselected peer need not have a quote; the selected leg still requires fresh BBO.
    pub quote: Option<ExecutionQuote>,
    pub metadata: &'a InstrumentMetadata,
    pub client_order_id: ClientOrderId,
}

#[derive(Debug, Clone)]
pub struct PairRepairPlanningInput<'a> {
    pub balance: PairBalance,
    pub scale: Decimal,
    pub mode: PairRepairMode,
    /// Caps the submitted repair order only after the full residual has been classified. A user
    /// cap must never turn an otherwise executable mismatch into dust.
    pub max_order_quantity: Option<Decimal>,
    pub close_only: bool,
    pub now_ns: i64,
    pub long: PairRepairLegPlanningInput<'a>,
    pub short: PairRepairLegPlanningInput<'a>,
}

#[derive(Debug, Clone)]
pub enum PairConvergenceDecision {
    ExactBalanced,
    ExecutableDust {
        target: PairRepairTarget,
        reason: LegNoopReason,
    },
    Repairable {
        target: PairRepairTarget,
        plan: Box<PlannedLeg>,
    },
    Blocked {
        target: PairRepairTarget,
        reason: PlanBlockReason,
    },
}

/// Converts one long-leg magnitude into non-negative directional per-leg targets.
#[must_use]
pub fn hedge_leg_targets(target: Decimal, short_multiplier: Decimal) -> (Decimal, Decimal) {
    (target, target * short_multiplier)
}

/// Produces one aggressively priced IOC order from target minus account truth.
#[must_use]
pub fn plan_leg(input: LegPlanningInput<'_>) -> LegPlanDecision {
    match plan_leg_detailed(input) {
        DetailedLegPlanDecision::Noop(_) => LegPlanDecision::Noop,
        DetailedLegPlanDecision::Ready(plan) => LegPlanDecision::Ready(plan),
        DetailedLegPlanDecision::Blocked(reason) => LegPlanDecision::Blocked(reason),
    }
}

#[allow(clippy::too_many_lines)]
fn plan_leg_detailed(input: LegPlanningInput<'_>) -> DetailedLegPlanDecision {
    let metadata = input.metadata;
    let key = &input.actual.key;
    if metadata.venue != key.account.venue
        || metadata.market_type != key.market_type
        || metadata.instrument != key.instrument
    {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::MetadataMismatch);
    }
    if input.actual.quantity < Decimal::ZERO {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::NegativePositionQuantity);
    }
    let expected_side = match input.role {
        HedgingLegRole::Long => arb_domain::PositionSide::Long,
        HedgingLegRole::Short => arb_domain::PositionSide::Short,
    };
    if !input.actual.matches_direction(expected_side) {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::PositionDirectionMismatch);
    }
    if input.target_quantity < Decimal::ZERO {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::NegativeTargetQuantity);
    }
    let Some(capabilities) = arbitern_market_capabilities_for_instrument(metadata) else {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::UnsupportedMarket);
    };
    if capabilities.requires_hedge_mode
        && key.side == arb_domain::PositionSide::OneWay
        && !input.actual.quantity.is_zero()
    {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::HedgeModeRequired);
    }
    if input.now_ns > input.quote.valid_until_ns {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::StaleQuote);
    }
    if input.quote.best_bid <= Decimal::ZERO
        || input.quote.best_ask <= Decimal::ZERO
        || input.quote.best_ask < input.quote.best_bid
    {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::InvalidQuote);
    }
    let Some(price_tick) = metadata.price_tick.filter(|value| *value > Decimal::ZERO) else {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::MissingPriceTick);
    };
    let Some(quantity_step) = metadata
        .quantity_step
        .filter(|value| *value > Decimal::ZERO)
    else {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::MissingQuantityStep);
    };

    let delta = input.target_quantity - input.actual.quantity;
    if delta.is_zero() {
        return DetailedLegPlanDecision::Noop(LegNoopReason::AtTarget);
    }
    let opening = delta.is_sign_positive();
    if input.close_only && opening {
        return DetailedLegPlanDecision::Noop(LegNoopReason::CloseOnly);
    }
    let requested_quantity = match input.max_order_quantity {
        Some(maximum) if maximum > Decimal::ZERO => delta.abs().min(maximum),
        Some(_) => {
            return DetailedLegPlanDecision::Noop(LegNoopReason::NonPositiveOrderLimit);
        }
        None => delta.abs(),
    };
    let requested_quantity = metadata
        .max_market_quantity
        .map_or(requested_quantity, |cap| {
            requested_quantity.min(cap.max(Decimal::ZERO))
        });
    let quantity = floor_to_step(requested_quantity, quantity_step);
    if quantity.is_zero() {
        if opening {
            return DetailedLegPlanDecision::Blocked(
                PlanBlockReason::OpeningQuantityBelowMinimum {
                    quantity: requested_quantity,
                    minimum: quantity_step,
                },
            );
        }
        return DetailedLegPlanDecision::Noop(LegNoopReason::BelowQuantityStep);
    }
    if let Some(minimum) = metadata.min_quantity.filter(|minimum| quantity < *minimum) {
        if opening {
            return DetailedLegPlanDecision::Blocked(
                PlanBlockReason::OpeningQuantityBelowMinimum { quantity, minimum },
            );
        }
        return DetailedLegPlanDecision::Noop(LegNoopReason::BelowMinimumQuantity);
    }

    let side = input.role.order_side(opening);
    let offset = price_tick * Decimal::from(input.slippage_ticks);
    let limit_price = match side {
        OrderSide::Buy => ceil_to_step(input.quote.best_ask + offset, price_tick),
        OrderSide::Sell => floor_to_step(input.quote.best_bid - offset, price_tick),
    };
    if limit_price <= Decimal::ZERO {
        return DetailedLegPlanDecision::Blocked(PlanBlockReason::InvalidQuote);
    }
    // Exchanges commonly validate an opening minimum against the executable market value rather
    // than our slippage-expanded IOC limit. Using the aggressive limit here can let a tranche that
    // is still below minNotional at ask1/bid1 reach place and be rejected by the venue.
    let executable_price = match side {
        OrderSide::Buy => input.quote.best_ask,
        OrderSide::Sell => input.quote.best_bid,
    };
    let notional = quantity * executable_price;
    if let Some(minimum) = metadata.min_notional.filter(|minimum| notional < *minimum)
        && (opening || !capabilities.reduce_exempt_min_notional)
    {
        if opening {
            return DetailedLegPlanDecision::Blocked(
                PlanBlockReason::OpeningNotionalBelowMinimum { notional, minimum },
            );
        }
        return DetailedLegPlanDecision::Noop(LegNoopReason::BelowMinimumNotional);
    }
    let reduce_only = !opening && capabilities.open_short;
    // This delta changes a directional position magnitude, so it follows increase/decrease rather
    // than the exchange wire side. In particular, opening Short is Sell with a positive delta.
    let signed_delta = if opening { quantity } else { -quantity };
    // Delivery contracts use native one-way orders even when their market type is Futures. For
    // hedge-capable perpetuals, a flat sparse snapshot selects the desired side for the opening
    // order; the Adapter still verifies the account's initialized mode before submission.
    let position_side = if !capabilities.requires_hedge_mode {
        arb_domain::PositionSide::OneWay
    } else if input.actual.quantity.is_zero() {
        expected_side
    } else {
        key.side
    };
    DetailedLegPlanDecision::Ready(Box::new(PlannedLeg {
        ownership: None,
        strategy_id: None,
        account_seed: None,
        order: SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: key.account.venue,
            market_type: key.market_type,
            instrument: key.instrument.clone(),
            side,
            position_side,
            quantity,
            limit_price,
            time_in_force: TimeInForce::Ioc,
            reduce_only,
            client_order_id: input.client_order_id,
        },
        position_seed: AccountPosition {
            key: arb_domain::PositionKey {
                side: position_side,
                ..input.actual.key
            },
            ..input.actual
        },
        signed_delta,
        opening,
        quantity_step: metadata.quantity_step,
        min_quantity: metadata.min_quantity,
        min_notional: metadata.min_notional,
        instrument_kind: metadata.instrument_kind,
        margin_asset: metadata
            .settle_asset
            .as_ref()
            .unwrap_or(&metadata.quote_asset)
            .clone(),
    }))
}

/// Classifies one normalized pair as exactly balanced, executable dust, repairable, or blocked.
///
/// Only the target-selected repair direction is evaluated; an unexecutable fill must never turn
/// into a reduction. Classify the full residual before applying a real order's per-order cap.
#[must_use]
pub fn plan_pair_repair(input: &PairRepairPlanningInput<'_>) -> PairConvergenceDecision {
    if input.balance.is_balanced() {
        return PairConvergenceDecision::ExactBalanced;
    }
    let Some(target) = input.balance.repair_target(input.scale, input.mode) else {
        return PairConvergenceDecision::ExactBalanced;
    };
    let (role, target_quantity, selected) = match target {
        PairRepairTarget::Long(target_quantity) => {
            (HedgingLegRole::Long, target_quantity, &input.long)
        }
        PairRepairTarget::Short(target_quantity) => {
            (HedgingLegRole::Short, target_quantity, &input.short)
        }
    };
    let Some(quote) = selected.quote else {
        return PairConvergenceDecision::Blocked {
            target,
            reason: PlanBlockReason::StaleQuote,
        };
    };
    let uncapped = LegPlanningInput {
        role,
        actual: selected.actual.clone(),
        target_quantity,
        max_order_quantity: None,
        slippage_ticks: selected.slippage_ticks,
        quote,
        metadata: selected.metadata,
        client_order_id: selected.client_order_id.clone(),
        close_only: input.close_only || input.mode == PairRepairMode::ReduceMore,
        now_ns: input.now_ns,
    };
    match plan_leg_detailed(uncapped.clone()) {
        DetailedLegPlanDecision::Noop(reason) if reason.is_executable_dust() => {
            PairConvergenceDecision::ExecutableDust { target, reason }
        }
        DetailedLegPlanDecision::Noop(_) => PairConvergenceDecision::Blocked {
            target,
            reason: PlanBlockReason::InvalidRepairTarget,
        },
        DetailedLegPlanDecision::Blocked(reason) => {
            PairConvergenceDecision::Blocked { target, reason }
        }
        DetailedLegPlanDecision::Ready(plan)
            if plan.opening
                && [input.long.quote, input.short.quote]
                    .iter()
                    .any(|quote| quote.is_none_or(|quote| input.now_ns > quote.valid_until_ns)) =>
        {
            // arbitern suppresses opening if either book is stale; a healthy reduction remains usable.
            PairConvergenceDecision::Blocked {
                target,
                reason: PlanBlockReason::StaleQuote,
            }
        }
        DetailedLegPlanDecision::Ready(plan) if input.max_order_quantity.is_none() => {
            PairConvergenceDecision::Repairable { target, plan }
        }
        DetailedLegPlanDecision::Ready(_) => {
            let mut capped = uncapped;
            capped.max_order_quantity = input.max_order_quantity;
            match plan_leg_detailed(capped) {
                DetailedLegPlanDecision::Ready(plan) => {
                    PairConvergenceDecision::Repairable { target, plan }
                }
                DetailedLegPlanDecision::Blocked(reason) => {
                    PairConvergenceDecision::Blocked { target, reason }
                }
                DetailedLegPlanDecision::Noop(_) => PairConvergenceDecision::Blocked {
                    target,
                    reason: PlanBlockReason::OrderQuantityLimitNotExecutable,
                },
            }
        }
    }
}

fn floor_to_step(value: Decimal, step: Decimal) -> Decimal {
    (value / step).floor() * step
}

fn ceil_to_step(value: Decimal, step: Decimal) -> Decimal {
    (value / step).ceil() * step
}

/// Native available-margin metric for one account product and margin asset, when the account
/// adapter publishes one. An account-level USD total also covers USDT/USDC-margined products.
/// Shared by pre-submit batch sizing and the final pooled admission so both read one source.
pub async fn opening_margin_metric(
    mirror: &AccountMirror,
    account: &arb_domain::AccountScope,
    market_type: arb_domain::MarketType,
    margin_asset: &str,
) -> Option<arb_domain::RiskMetric> {
    mirror
        .account_risk(account, market_type)
        .await?
        .risk_metrics
        .into_iter()
        .find(|metric| {
            metric.kind == arb_domain::RiskMetricKind::AvailableMargin
                && metric.currency.as_deref().is_some_and(|currency| {
                    currency.eq_ignore_ascii_case(margin_asset)
                        || currency == "USD" && matches!(margin_asset, "USDT" | "USDC")
                })
        })
}

/// Fresh available margin and positive leverage; `None` means the published value is unusable.
#[must_use]
pub fn fresh_opening_margin(
    metric: &arb_domain::RiskMetric,
    leverage: Option<Decimal>,
    now_ns: i64,
) -> Option<(Decimal, Decimal)> {
    metric.value.zip(leverage).filter(|(_, leverage)| {
        *leverage > Decimal::ZERO && crate::risk_metric_is_fresh(metric, now_ns)
    })
}

pub struct ExecutionLeg<'a> {
    pub decision: LegPlanDecision,
    /// Preparation and cached initial-margin admission use leverage; it never enlarges sizing.
    pub leverage: Option<Decimal>,
    pub preparation: &'a dyn OrderPreparationPort,
    pub execution: &'a dyn OrderExecutionPort,
}

#[derive(Debug)]
pub enum LegExecutionResult {
    Noop,
    Blocked(PlanBlockReason),
    PreparationFailed(OrderExecutionError),
    Submitted(arb_domain::OrderAcknowledgement),
    SubmitFailed(OrderExecutionError),
}

impl LegExecutionResult {
    pub(crate) fn is_order_data_anomaly(&self) -> bool {
        matches!(
            self,
            Self::PreparationFailed(OrderExecutionError::DataParse(_))
                | Self::SubmitFailed(OrderExecutionError::DataParse(_))
        )
    }
}

#[derive(Debug)]
pub struct PairExecutionReport {
    pub first: LegExecutionResult,
    pub second: LegExecutionResult,
}

/// Two-phase, non-atomic pair executor.
///
/// Both normal strategy legs must be plannable before either is submitted. Opening legs complete
/// `prepare` first, then both orders are placed concurrently. Partial outcomes stay observable in
/// `AccountMirror`; the independent repair scanner discovers them without a Tick-path handoff. This
/// executor never starts another strategy tranche to hide a missing leg.
pub struct PositionConvergenceExecutor<'a> {
    mirror: &'a AccountMirror,
}

impl<'a> PositionConvergenceExecutor<'a> {
    #[must_use]
    pub const fn new(mirror: &'a AccountMirror) -> Self {
        Self { mirror }
    }

    pub async fn execute_pair(
        &self,
        first: ExecutionLeg<'_>,
        second: ExecutionLeg<'_>,
    ) -> PairExecutionReport {
        // Complete both preflights before placing either opening. Approved single-leg plans
        // remain valid, and a failed peer must never suppress an exposure-reducing order.
        let (mut first, mut second) = tokio::join!(
            self.check_account_availability(first),
            self.check_account_availability(second),
        );
        self.check_opening_margin(&mut [&mut first, &mut second])
            .await;
        let (first_prepared, second_prepared) = tokio::join!(
            prepare_decision(first.preparation, &first.decision, first.leverage),
            prepare_decision(second.preparation, &second.decision, second.leverage),
        );
        let first_failed =
            first_prepared.is_err() || matches!(first.decision, LegPlanDecision::Blocked(_));
        let second_failed =
            second_prepared.is_err() || matches!(second.decision, LegPlanDecision::Blocked(_));
        for (leg, prepared, peer_failed) in [
            (&mut first, &first_prepared, second_failed),
            (&mut second, &second_prepared, first_failed),
        ] {
            if peer_failed
                && prepared.is_ok()
                && matches!(&leg.decision, LegPlanDecision::Ready(plan) if plan.opening)
            {
                leg.decision = LegPlanDecision::Blocked(PlanBlockReason::PeerPreparationFailed);
            }
        }
        let (first, second) = tokio::join!(
            submit_after_preparation(self.mirror, first.execution, first.decision, first_prepared),
            submit_after_preparation(
                self.mirror,
                second.execution,
                second.decision,
                second_prepared
            ),
        );
        PairExecutionReport { first, second }
    }

    /// Executes one approved leg; the caller owns signal, pending and any combination lock.
    pub async fn execute_single(&self, leg: ExecutionLeg<'_>) -> LegExecutionResult {
        let mut leg = self.check_account_availability(leg).await;
        self.check_opening_margin(&mut [&mut leg]).await;
        self.execute_checked(leg).await
    }

    async fn execute_checked(&self, leg: ExecutionLeg<'_>) -> LegExecutionResult {
        let prepared = prepare_decision(leg.preparation, &leg.decision, leg.leverage).await;
        submit_after_preparation(self.mirror, leg.execution, leg.decision, prepared).await
    }

    /// Re-enters one venue submission with its original approved quantity and a new identity.
    /// `AccountMirror` keeps superseded identities for late facts without blocking the card.
    pub async fn execute_retry(
        &self,
        leg: ExecutionLeg<'_>,
        original: &crate::PositionIntentToken,
    ) -> LegExecutionResult {
        let mut leg = self.check_account_availability(leg).await;
        self.check_opening_margin(&mut [&mut leg]).await;
        if let Err(error) = prepare_decision(leg.preparation, &leg.decision, leg.leverage).await {
            return LegExecutionResult::PreparationFailed(error);
        }
        submit_decision(self.mirror, leg.execution, leg.decision, Some(original)).await
    }

    /// Admission uses the existing periodically refreshed account mirror only. Never query
    /// an exchange here. The same account/currency pool must cover both approved opening legs.
    async fn check_opening_margin(&self, legs: &mut [&mut ExecutionLeg<'_>]) {
        let mut pools = Vec::<(
            arb_domain::AccountScope,
            String,
            Decimal,
            Decimal,
            Vec<usize>,
        )>::new();
        let now = crate::strategy_positions::timestamp_ns();
        for (index, leg) in legs.iter_mut().enumerate() {
            let LegPlanDecision::Ready(plan) = &leg.decision else {
                continue;
            };
            if !plan.opening
                || arb_domain::PairMarketKind::from_market_type(plan.order.market_type)
                    == arb_domain::PairMarketKind::Spot
            {
                continue;
            }
            let account = &plan.position_seed.key.account;
            let Some(metric) = opening_margin_metric(
                self.mirror,
                account,
                plan.order.market_type,
                &plan.margin_asset,
            )
            .await
            else {
                continue;
            };
            let leverage = leg.leverage.or_else(|| {
                plan.account_seed
                    .as_ref()
                    .unwrap_or(&plan.position_seed)
                    .leverage
            });
            let Some((available, leverage)) = fresh_opening_margin(&metric, leverage, now) else {
                leg.decision = LegPlanDecision::Blocked(PlanBlockReason::OpeningMarginUnavailable);
                continue;
            };
            let required = plan.order.quantity * plan.order.limit_price / leverage;
            let currency = metric.currency.clone().expect("matched currency");
            if let Some(pool) = pools
                .iter_mut()
                .find(|pool| &pool.0 == account && pool.1 == currency)
            {
                pool.2 = pool.2.min(available);
                pool.3 += required;
                pool.4.push(index);
            } else {
                pools.push((account.clone(), currency, available, required, vec![index]));
            }
        }
        for (_, _, available, required, indices) in pools {
            if required > available {
                for index in indices {
                    legs[index].decision =
                        LegPlanDecision::Blocked(PlanBlockReason::OpeningMarginInsufficient);
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)] // Keep physical direction and card allocation checks together.
    async fn check_account_availability<'b>(&self, mut leg: ExecutionLeg<'b>) -> ExecutionLeg<'b> {
        let LegPlanDecision::Ready(plan) = &mut leg.decision else {
            return leg;
        };
        let Some(owner) = &plan.ownership else {
            return leg;
        };
        let trading_leg = match owner.leg {
            arb_domain::EpisodeLeg::Long => &owner.long,
            arb_domain::EpisodeLeg::Short => &owner.short,
        };
        let spot = arb_domain::PairMarketKind::from_market_type(trading_leg.market_type)
            == arb_domain::PairMarketKind::Spot;
        let side = owner.transfer.map_or(
            if owner.leg == arb_domain::EpisodeLeg::Long {
                arb_domain::PositionSide::Long
            } else {
                arb_domain::PositionSide::Short
            },
            arb_domain::CardTransferMode::position_side,
        );
        let account_positions = self
            .mirror
            .authoritative_positions(&plan.position_seed.key.account)
            .await;
        let account_position = account_positions
            .iter()
            .find(|position| {
                position.key.market_type == trading_leg.market_type
                    && position.key.instrument == trading_leg.instrument
                    && position.key.side == plan.order.position_side
            })
            .or_else(|| {
                account_positions.iter().find(|position| {
                    position.key.market_type == trading_leg.market_type
                        && position.key.instrument == trading_leg.instrument
                        && position.key.side == arb_domain::PositionSide::OneWay
                })
            });
        if !spot && let Some(account_position) = account_position {
            let requires_hedge = arb_domain::arbitern_market_capabilities_for_kind(
                trading_leg.venue,
                trading_leg.market_type,
                plan.instrument_kind,
            )
            .is_some_and(|capability| capability.requires_hedge_mode);
            if requires_hedge
                && account_position.key.side == arb_domain::PositionSide::OneWay
                && !account_position.quantity.is_zero()
            {
                leg.decision = LegPlanDecision::Blocked(PlanBlockReason::HedgeModeRequired);
                return leg;
            }
            if !account_position.matches_direction(side) {
                leg.decision = LegPlanDecision::Blocked(PlanBlockReason::PositionDirectionMismatch);
                return leg;
            }
        }
        let account_quantity = if !spot && !plan.opening {
            account_position
                .filter(|position| position.matches_direction(side))
                .map_or(Decimal::ZERO, |position| position.quantity)
        } else {
            self.mirror
                .account_leg_quantity(
                    trading_leg,
                    if spot {
                        arb_domain::PositionSide::Long
                    } else {
                        side
                    },
                    &owner.base_asset,
                )
                .await
        };
        let mut seed = account_position
            .cloned()
            .unwrap_or_else(|| plan.position_seed.clone());
        seed.key.side = plan.order.position_side;
        seed.quantity = account_quantity;
        plan.account_seed = Some(seed);
        if !(owner.opening || spot && owner.leg == arb_domain::EpisodeLeg::Short) {
            let allocated = self
                .mirror
                .strategy_positions
                .allocated_quantity(trading_leg, owner.leg)
                .await;
            let own = self
                .mirror
                .strategy_positions
                .position(&owner.hedging, trading_leg, owner.leg)
                .await
                .quantity;
            let available =
                (account_quantity - (allocated - own).max(Decimal::ZERO)).max(Decimal::ZERO);
            if plan.order.quantity > available {
                leg.decision =
                    LegPlanDecision::Blocked(PlanBlockReason::InsufficientAccountPosition);
            }
        }
        leg
    }
}

async fn prepare_decision(
    port: &dyn OrderPreparationPort,
    decision: &LegPlanDecision,
    leverage: Option<Decimal>,
) -> Result<(), OrderExecutionError> {
    if let LegPlanDecision::Ready(plan) = decision
        && let Some(reason) = port.instrument_execution_block(&plan.order.instrument)
    {
        return Err(OrderExecutionError::InvalidOrder(reason.into()));
    }
    match decision {
        LegPlanDecision::Ready(plan) if plan.opening => {
            let preparation = PrepareOrder {
                order: plan.order.clone(),
                current_quantity: plan
                    .account_seed
                    .as_ref()
                    .unwrap_or(&plan.position_seed)
                    .quantity,
                leverage,
                quantity_step: plan.quantity_step,
                min_quantity: plan.min_quantity,
                min_notional: plan.min_notional,
            };
            preparation
                .validate()
                .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
            port.prepare_order(&preparation).await
        }
        _ => Ok(()),
    }
}

async fn submit_after_preparation(
    mirror: &AccountMirror,
    port: &dyn OrderExecutionPort,
    decision: LegPlanDecision,
    preparation: Result<(), OrderExecutionError>,
) -> LegExecutionResult {
    match decision {
        LegPlanDecision::Noop => LegExecutionResult::Noop,
        LegPlanDecision::Blocked(reason) => LegExecutionResult::Blocked(reason),
        LegPlanDecision::Ready(_) if preparation.is_err() => {
            LegExecutionResult::PreparationFailed(preparation.unwrap_err())
        }
        decision @ LegPlanDecision::Ready(_) => submit_decision(mirror, port, decision, None).await,
    }
}

#[allow(clippy::too_many_lines)] // Keep submit outcomes and their intent settlement in one match.
async fn submit_decision(
    mirror: &AccountMirror,
    port: &dyn OrderExecutionPort,
    decision: LegPlanDecision,
    retry: Option<&crate::PositionIntentToken>,
) -> LegExecutionResult {
    let LegPlanDecision::Ready(plan) = decision else {
        return match decision {
            LegPlanDecision::Noop => LegExecutionResult::Noop,
            LegPlanDecision::Blocked(reason) => LegExecutionResult::Blocked(reason),
            LegPlanDecision::Ready(_) => unreachable!(),
        };
    };
    let plan = *plan;
    let account = plan.position_seed.key.account.clone();
    let account_delta = if plan
        .ownership
        .as_ref()
        .is_some_and(|owner| owner.leg == arb_domain::EpisodeLeg::Short)
        && arb_domain::PairMarketKind::from_market_type(plan.order.market_type)
            == arb_domain::PairMarketKind::Spot
    {
        -plan.signed_delta
    } else {
        plan.signed_delta
    };
    let Some(token) = mirror
        .begin_order_intent(
            plan.account_seed
                .clone()
                .unwrap_or_else(|| plan.position_seed.clone()),
            account_delta,
            plan.order.clone(),
            retry,
        )
        .await
    else {
        return LegExecutionResult::Noop;
    };
    if let Some(ownership) = plan.ownership {
        mirror
            .strategy_positions
            .register(
                arb_domain::OrderIntentFact {
                    order_type: plan.order.order_type,
                    quote_quantity: plan.order.quote_quantity,
                    account: plan.position_seed.key.account.clone(),
                    intent_id: plan.order.client_order_id.to_string(),
                    strategy_id: plan.strategy_id,
                    ownership: Some(ownership),
                    market_type: plan.order.market_type,
                    instrument: plan.order.instrument.clone(),
                    side: plan.order.side,
                    position_side: plan.order.position_side,
                    quantity: plan.order.quantity,
                    limit_price: plan.order.limit_price,
                    time_in_force: plan.order.time_in_force,
                    reduce_only: plan.order.reduce_only,
                    client_order_id: plan.order.client_order_id.clone(),
                },
                crate::strategy_positions::timestamp_ns(),
            )
            .await;
    }
    let request = plan.order.clone();
    crate::latency_metrics::place_started();
    match port.submit_order(request).await {
        Ok(acknowledgement) => {
            mirror.acknowledge_order(&token, &acknowledgement).await;
            LegExecutionResult::Submitted(acknowledgement)
        }
        Err(error) if error.request_not_accepted() => {
            if matches!(error, OrderExecutionError::InsufficientFunds { .. }) {
                mirror.invalidate_available_margin(&account).await;
            }
            mirror
                .strategy_positions
                .confirm(
                    arb_domain::OrderStateFact {
                        account,
                        market_type: plan.order.market_type,
                        instrument: plan.order.instrument.clone(),
                        venue_order_id: None,
                        client_order_id: Some(plan.order.client_order_id.to_string()),
                        status: arb_domain::OrderStatus::Rejected,
                        requested_quantity: plan.order.quantity,
                        filled_quantity: Decimal::ZERO,
                        average_fill_price: None,
                        cause: None,
                        reason: Some("request-not-accepted".into()),
                        source_version: None,
                    },
                    crate::strategy_positions::timestamp_ns(),
                )
                .await;
            mirror
                .settle_position_intent(&token, Decimal::ZERO, None)
                .await;
            LegExecutionResult::SubmitFailed(error)
        }
        Err(error) => {
            // Execution retains sent requests, including rejection/transport/protocol failures, for
            // asynchronous confirmation and its bounded single-leg retry policy.
            LegExecutionResult::SubmitFailed(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountScope, InstrumentKind, MarketType, OrderAcknowledgement, PositionKey, PositionSide,
        RiskLimitSource, Venue,
    };
    use arb_ports::OrderExecutionPort;
    use async_trait::async_trait;
    use tokio::sync::{Mutex, mpsc};

    fn actual(quantity: i64) -> AccountPosition {
        AccountPosition {
            risk_metrics: Vec::new(),
            net_side: None,
            key: PositionKey {
                account: AccountScope {
                    venue: Venue::Binance,
                    account_id: "main".into(),
                },
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                side: PositionSide::Long,
            },
            quantity: Decimal::new(quantity, 0),
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: Some(1),
            observed_at_ns: 1,
            source: "test".into(),
        }
    }

    fn metadata() -> InstrumentMetadata {
        InstrumentMetadata {
            pair: "binance:usdm_futures:BTCUSDT".into(),
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
            instrument_kind: InstrumentKind::Perpetual,
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: Some(Decimal::new(1, 1)),
            quantity_step: Some(Decimal::new(1, 3)),
            min_quantity: Some(Decimal::new(1, 3)),
            max_market_quantity: None,
            min_notional: Some(Decimal::ONE),
            status: "TRADING".into(),
            trading_status: arb_domain::InstrumentTradingStatus::Trading,
            maintenance_margin_tiers: None,
            risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
            time: 1,
            timeliness: 0,
            source: "test".into(),
        }
    }

    fn delivery_metadata() -> InstrumentMetadata {
        InstrumentMetadata {
            pair: "bybit:futures:BTCUSDT-30JUN27".into(),
            venue: Venue::Bybit,
            market_type: MarketType::Futures,
            instrument: "BTCUSDT-30JUN27".into(),
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
            instrument_kind: InstrumentKind::Delivery,
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: Some(Decimal::new(1, 1)),
            quantity_step: Some(Decimal::new(1, 3)),
            min_quantity: Some(Decimal::new(1, 3)),
            max_market_quantity: None,
            min_notional: Some(Decimal::ONE),
            status: "Trading".into(),
            trading_status: arb_domain::InstrumentTradingStatus::Trading,
            maintenance_margin_tiers: None,
            risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
            time: 1,
            timeliness: 0,
            source: "test".into(),
        }
    }

    fn input(quantity: i64, target: i64) -> LegPlanningInput<'static> {
        LegPlanningInput {
            role: HedgingLegRole::Long,
            actual: actual(quantity),
            target_quantity: Decimal::new(target, 0),
            max_order_quantity: None,
            slippage_ticks: 5,
            quote: ExecutionQuote {
                best_bid: Decimal::new(1000, 1),
                best_ask: Decimal::new(1001, 1),
                observed_at_ns: 1,
                valid_until_ns: 10,
            },
            metadata: Box::leak(Box::new(metadata())),
            client_order_id: ClientOrderId::new(format!("test-{quantity}-{target}")).unwrap(),
            close_only: false,
            now_ns: 2,
        }
    }

    fn card_leg() -> arb_domain::HedgingLeg {
        arb_domain::HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "main".into(),
        }
    }

    fn card_owner(id: &str, opening: bool) -> arb_domain::OrderOwnership {
        let leg = card_leg();
        arb_domain::OrderOwnership {
            transfer: None,
            hedging: id.into(),
            long: leg.clone(),
            short: leg,
            leg: arb_domain::EpisodeLeg::Long,
            opening,
            scale: Decimal::ONE,
            base_asset: "BTC".into(),
        }
    }

    async fn seed_owned_card(mirror: &AccountMirror, id: &str, quantity: Decimal) {
        let account = AccountScope {
            venue: Venue::Binance,
            account_id: "main".into(),
        };
        let client_order_id = ClientOrderId::new(format!("{id}-seed")).unwrap();
        mirror
            .strategy_positions
            .register(
                arb_domain::OrderIntentFact {
                    order_type: arb_domain::OrderType::Limit,
                    quote_quantity: None,
                    account: account.clone(),
                    intent_id: client_order_id.to_string(),
                    strategy_id: None,
                    ownership: Some(card_owner(id, true)),
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                    side: OrderSide::Buy,
                    position_side: PositionSide::Long,
                    quantity,
                    limit_price: Decimal::from(100),
                    time_in_force: TimeInForce::Ioc,
                    reduce_only: false,
                    client_order_id: client_order_id.clone(),
                },
                1,
            )
            .await;
        mirror
            .strategy_positions
            .acknowledge(
                &account,
                &OrderAcknowledgement {
                    venue: Venue::Binance,
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                    venue_order_id: format!("{id}-seed-venue"),
                    client_order_id,
                    immediately_filled: quantity,
                },
                2,
            )
            .await;
    }

    fn owned_decision(
        planning: LegPlanningInput<'static>,
        owner: arb_domain::OrderOwnership,
    ) -> LegPlanDecision {
        let decision = plan_leg(planning);
        match decision {
            LegPlanDecision::Ready(mut plan) => {
                plan.ownership = Some(owner);
                LegPlanDecision::Ready(plan)
            }
            other => other,
        }
    }

    fn pair_repair_input(
        long_quantity: Decimal,
        short_quantity: Decimal,
        mode: PairRepairMode,
        max_order_quantity: Option<Decimal>,
    ) -> PairRepairPlanningInput<'static> {
        let mut long_actual = actual(0);
        long_actual.quantity = long_quantity;
        let mut short_actual = actual(0);
        short_actual.key.side = PositionSide::Short;
        short_actual.quantity = short_quantity;
        let balance = crate::assess_pair_balance(long_quantity, short_quantity, Decimal::ONE)
            .expect("valid pair balance");
        let long_metadata = Box::leak(Box::new(metadata()));
        let short_metadata = Box::leak(Box::new(metadata()));
        PairRepairPlanningInput {
            balance,
            scale: Decimal::ONE,
            mode,
            max_order_quantity,
            close_only: mode == PairRepairMode::ReduceMore,
            now_ns: 2,
            long: PairRepairLegPlanningInput {
                actual: long_actual,
                slippage_ticks: 5,
                quote: Some(ExecutionQuote {
                    best_bid: Decimal::new(1000, 1),
                    best_ask: Decimal::new(1001, 1),
                    observed_at_ns: 1,
                    valid_until_ns: 10,
                }),
                metadata: long_metadata,
                client_order_id: ClientOrderId::new("repair-long").unwrap(),
            },
            short: PairRepairLegPlanningInput {
                actual: short_actual,
                slippage_ticks: 5,
                quote: Some(ExecutionQuote {
                    best_bid: Decimal::new(1000, 1),
                    best_ask: Decimal::new(1001, 1),
                    observed_at_ns: 1,
                    valid_until_ns: 10,
                }),
                metadata: short_metadata,
                client_order_id: ClientOrderId::new("repair-short").unwrap(),
            },
        }
    }

    #[test]
    fn card_market_quote_budget_requires_a_cash_buy() {
        let LegPlanDecision::Ready(template) = plan_leg(input(0, 10)) else {
            panic!("expected plan");
        };
        for (venue, market, role, side, budget) in [
            (
                Venue::Gate,
                MarketType::Spot,
                HedgingLegRole::Long,
                OrderSide::Buy,
                Some(100_160),
            ),
            (
                Venue::GateCrossEx,
                MarketType::CrossExSpot,
                HedgingLegRole::Short,
                OrderSide::Buy,
                Some(99_980),
            ),
            (
                Venue::Bitget,
                MarketType::Spot,
                HedgingLegRole::Short,
                OrderSide::Buy,
                Some(100_160),
            ),
            (
                Venue::Gate,
                MarketType::Spot,
                HedgingLegRole::Long,
                OrderSide::Sell,
                None,
            ),
            (
                Venue::Gate,
                MarketType::Futures,
                HedgingLegRole::Long,
                OrderSide::Buy,
                None,
            ),
            (
                Venue::Binance,
                MarketType::Stock,
                HedgingLegRole::Long,
                OrderSide::Buy,
                None,
            ),
            (
                Venue::Binance,
                MarketType::Spot,
                HedgingLegRole::Long,
                OrderSide::Buy,
                None,
            ),
        ] {
            let mut plan = template.clone();
            plan.order.venue = venue;
            plan.order.market_type = market;
            plan.order.side = side;
            let LegPlanDecision::Ready(plan) =
                LegPlanDecision::Ready(plan).into_card_market(Decimal::from(100), role)
            else {
                panic!("expected market plan");
            };
            assert_eq!(
                plan.order.quote_quantity,
                budget.map(|n| Decimal::new(n, 2))
            );
        }
    }

    #[test]
    fn plans_target_delta_as_aggressive_ioc() {
        let LegPlanDecision::Ready(plan) = plan_leg(input(2, 5)) else {
            panic!("expected plan");
        };
        assert_eq!(plan.signed_delta, Decimal::new(3, 0));
        assert_eq!(plan.order.side, OrderSide::Buy);
        assert_eq!(plan.order.limit_price, Decimal::new(1006, 1));
        assert_eq!(plan.order.time_in_force, TimeInForce::Ioc);
    }

    #[test]
    fn delivery_opening_plan_uses_one_way_position_side() {
        let mut actual = actual(0);
        actual.key.account.venue = Venue::Bybit;
        actual.key.market_type = MarketType::Futures;
        actual.key.instrument = "BTCUSDT-30JUN27".into();
        actual.key.side = PositionSide::OneWay;
        let metadata = delivery_metadata();
        let planning = LegPlanningInput {
            role: HedgingLegRole::Long,
            actual,
            target_quantity: Decimal::ONE,
            max_order_quantity: None,
            slippage_ticks: 1,
            quote: ExecutionQuote {
                best_bid: Decimal::new(1000, 1),
                best_ask: Decimal::new(1001, 1),
                observed_at_ns: 1,
                valid_until_ns: 10,
            },
            metadata: &metadata,
            client_order_id: ClientOrderId::new("delivery-open").unwrap(),
            close_only: false,
            now_ns: 2,
        };
        let LegPlanDecision::Ready(plan) = plan_leg(planning) else {
            panic!("expected delivery opening plan");
        };
        assert_eq!(plan.order.position_side, PositionSide::OneWay);
        assert_eq!(plan.instrument_kind, InstrumentKind::Delivery);
    }

    #[test]
    fn opposite_net_position_cannot_masquerade_as_the_configured_leg() {
        let mut planning = input(2, 0);
        planning.actual.key.account.venue = Venue::Hyperliquid;
        planning.actual.key.market_type = MarketType::Futures;
        let mut instrument = metadata();
        instrument.venue = Venue::Hyperliquid;
        instrument.market_type = MarketType::Futures;
        planning.metadata = &instrument;
        planning.actual.key.side = PositionSide::OneWay;
        planning.actual = planning.actual.with_net_quantity(Decimal::from(-2));
        assert!(matches!(
            plan_leg(planning.clone()),
            LegPlanDecision::Blocked(PlanBlockReason::PositionDirectionMismatch)
        ));
        planning.role = HedgingLegRole::Short;
        let LegPlanDecision::Ready(plan) = plan_leg(planning) else {
            panic!("a real net short can be reduced as the short leg");
        };
        assert_eq!(plan.order.side, OrderSide::Buy);
        assert_eq!(plan.order.position_side, PositionSide::OneWay);
        assert!(plan.order.reduce_only);
    }

    #[test]
    fn healthy_reduction_does_not_require_the_peer_quote_but_opening_does() {
        let mut reducing = pair_repair_input(
            Decimal::from(2),
            Decimal::ONE,
            PairRepairMode::ReduceMore,
            None,
        );
        reducing.short.quote = None;
        let PairConvergenceDecision::Repairable { plan, .. } = plan_pair_repair(&reducing) else {
            panic!("healthy long reduction must not depend on the short book");
        };
        assert_eq!(plan.order.side, OrderSide::Sell);
        assert!(plan.order.reduce_only);
        reducing.long.quote = None;
        assert!(matches!(
            plan_pair_repair(&reducing),
            PairConvergenceDecision::Blocked {
                reason: PlanBlockReason::StaleQuote,
                ..
            }
        ));

        let mut opening = pair_repair_input(
            Decimal::ONE,
            Decimal::from(2),
            PairRepairMode::FillLess,
            None,
        );
        opening.short.quote = None;
        assert!(matches!(
            plan_pair_repair(&opening),
            PairConvergenceDecision::Blocked {
                reason: PlanBlockReason::StaleQuote,
                ..
            }
        ));
    }

    #[test]
    fn executor_uses_the_configured_tick_offset_for_both_sides() {
        let LegPlanDecision::Ready(plan) = plan_leg(input(2, 5)) else {
            panic!("expected plan");
        };
        assert_eq!(plan.order.limit_price, Decimal::new(1006, 1));

        let mut sell = input(5, 2);
        sell.slippage_ticks = 3;
        let LegPlanDecision::Ready(plan) = plan_leg(sell) else {
            panic!("expected plan");
        };
        assert_eq!(plan.order.limit_price, Decimal::new(997, 1));
    }

    #[test]
    fn opening_min_notional_uses_executable_bbo_instead_of_the_slippage_limit() {
        let mut opening = input(0, 45);
        opening.quote.best_bid = Decimal::new(11109, 5);
        opening.quote.best_ask = Decimal::new(11110, 5);
        let mut instrument = metadata();
        instrument.price_tick = Some(Decimal::new(1, 5));
        instrument.quantity_step = Some(Decimal::ONE);
        instrument.min_quantity = Some(Decimal::ONE);
        instrument.min_notional = Some(Decimal::from(5));
        opening.metadata = Box::leak(Box::new(instrument));

        assert!(matches!(
            plan_leg_detailed(opening),
            DetailedLegPlanDecision::Blocked(PlanBlockReason::OpeningNotionalBelowMinimum {
                notional,
                minimum,
            }) if notional == Decimal::new(49995, 4) && minimum == Decimal::from(5)
        ));
    }

    #[test]
    fn caps_each_order_without_changing_the_final_target() {
        let mut capped = input(2, 5);
        capped.max_order_quantity = Some(Decimal::new(12, 1));
        let LegPlanDecision::Ready(plan) = plan_leg(capped) else {
            panic!("expected plan");
        };
        assert_eq!(plan.order.quantity, Decimal::new(12, 1));
        assert_eq!(plan.signed_delta, Decimal::new(12, 1));
    }

    #[test]
    fn derivative_reduction_sets_reduce_only() {
        let LegPlanDecision::Ready(plan) = plan_leg(input(5, 2)) else {
            panic!("expected plan");
        };
        assert_eq!(plan.order.side, OrderSide::Sell);
        assert!(plan.order.reduce_only);
        assert!(!plan.opening);
    }

    #[tokio::test]
    async fn hedge_capable_contract_plans_preserve_each_side_for_opening_and_repair_reduction() {
        for (venue, market_type) in [
            (Venue::Binance, MarketType::UsdmFutures),
            (Venue::Aster, MarketType::Futures),
            (Venue::Bybit, MarketType::Futures),
            (Venue::Bitget, MarketType::Futures),
            (Venue::Gate, MarketType::Futures),
            (Venue::GateCrossEx, MarketType::Futures),
            (Venue::Okx, MarketType::Swap),
        ] {
            for (role, position_side) in [
                (HedgingLegRole::Long, PositionSide::Long),
                (HedgingLegRole::Short, PositionSide::Short),
            ] {
                for (quantity, target) in [(0, 2), (2, 0)] {
                    let mut planning = input(quantity, target);
                    planning.role = role;
                    planning.actual.key.account.venue = venue;
                    planning.actual.key.market_type = market_type;
                    planning.actual.key.side = if quantity == 0 {
                        PositionSide::OneWay
                    } else {
                        position_side
                    };
                    let mut instrument = metadata();
                    instrument.venue = venue;
                    instrument.market_type = market_type;
                    planning.metadata = &instrument;
                    let LegPlanDecision::Ready(plan) = plan_leg(planning) else {
                        panic!("expected hedge plan for {venue:?} {position_side:?}");
                    };
                    assert_eq!(plan.order.position_side, position_side);
                    assert_eq!(plan.position_seed.key.side, position_side);
                    assert_eq!(plan.order.reduce_only, target < quantity);
                    arb_ports::OrderExecutionError::require_hedge_order(&plan.order).unwrap();
                    let (sender, _receiver) = mpsc::channel(8);
                    let mirror = AccountMirror::new(sender);
                    let mut fact = plan.position_seed.clone();
                    let key = fact.key.clone();
                    let token = mirror
                        .begin_order_intent(plan.position_seed, plan.signed_delta, plan.order, None)
                        .await
                        .unwrap();
                    mirror
                        .settle_position_intent(&token, plan.signed_delta, Some(2))
                        .await;
                    assert!(
                        mirror
                            .has_pending_position_intents(
                                &key.account,
                                market_type,
                                &key.instrument
                            )
                            .await
                    );
                    fact.quantity = Decimal::from(target);
                    fact.source_version = Some(2);
                    fact.observed_at_ns = 2;
                    mirror.apply_position_frame(fact).await;
                    assert!(
                        !mirror
                            .has_pending_position_intents(
                                &key.account,
                                market_type,
                                &key.instrument
                            )
                            .await
                    );
                }
            }
        }
    }

    #[test]
    fn existing_one_way_exposure_blocks_hedge_planning_before_pair_submission() {
        for target in [0, 3] {
            let mut planning = input(2, target);
            planning.actual.key.side = PositionSide::OneWay;
            planning.actual = planning.actual.with_net_quantity(Decimal::from(2));
            assert!(matches!(
                plan_leg(planning),
                LegPlanDecision::Blocked(PlanBlockReason::HedgeModeRequired)
            ));
        }
    }

    #[test]
    fn flat_net_only_and_cash_products_keep_one_way_intent() {
        for (venue, market_type) in [
            (Venue::Hyperliquid, MarketType::Futures),
            (Venue::Kraken, MarketType::Futures),
            (Venue::Bitget, MarketType::Spot),
        ] {
            let mut planning = input(0, 2);
            planning.actual.key.account.venue = venue;
            planning.actual.key.market_type = market_type;
            planning.actual.key.side = PositionSide::OneWay;
            let mut instrument = metadata();
            instrument.venue = venue;
            instrument.market_type = market_type;
            planning.metadata = &instrument;
            let LegPlanDecision::Ready(plan) = plan_leg(planning) else {
                panic!("expected opening plan");
            };
            assert_eq!(plan.order.position_side, PositionSide::OneWay);
            assert_eq!(plan.position_seed.key.side, PositionSide::OneWay);
        }
    }

    #[test]
    fn short_leg_sell_is_opening_and_buy_is_reducing() {
        let mut opening = input(0, 2);
        opening.role = HedgingLegRole::Short;
        opening.actual.key.side = PositionSide::Short;
        let LegPlanDecision::Ready(opening) = plan_leg(opening) else {
            panic!("expected short opening plan");
        };
        assert_eq!(opening.order.side, OrderSide::Sell);
        assert_eq!(opening.signed_delta, Decimal::from(2));
        assert!(opening.opening);
        assert!(!opening.order.reduce_only);

        let mut reducing = input(2, 0);
        reducing.role = HedgingLegRole::Short;
        reducing.actual.key.side = PositionSide::Short;
        let LegPlanDecision::Ready(reducing) = plan_leg(reducing) else {
            panic!("expected short reduction plan");
        };
        assert_eq!(reducing.order.side, OrderSide::Buy);
        assert_eq!(reducing.signed_delta, -Decimal::from(2));
        assert!(!reducing.opening);
        assert!(reducing.order.reduce_only);
    }

    #[test]
    fn reduce_only_discards_an_opening_plan() {
        let mut planning = input(2, 5);
        planning.close_only = true;
        assert!(matches!(plan_leg(planning), LegPlanDecision::Noop));
    }

    #[test]
    fn min_notional_reduction_exemption_matches_arbitern_product_capability() {
        let mut binance = input(1, 0);
        binance.actual.quantity = Decimal::new(5, 3);
        let LegPlanDecision::Ready(plan) = plan_leg(binance) else {
            panic!("arbitern reduce-exempt product should be executable below minNotional");
        };
        assert_eq!(plan.order.quantity, Decimal::new(5, 3));

        let mut hyperliquid = input(1, 0);
        hyperliquid.actual.quantity = Decimal::new(5, 3);
        hyperliquid.actual.key.account.venue = Venue::Hyperliquid;
        hyperliquid.actual.key.market_type = MarketType::Futures;
        let mut hyperliquid_metadata = metadata();
        hyperliquid_metadata.venue = Venue::Hyperliquid;
        hyperliquid_metadata.market_type = MarketType::Futures;
        hyperliquid.metadata = Box::leak(Box::new(hyperliquid_metadata));
        assert!(matches!(plan_leg(hyperliquid), LegPlanDecision::Noop));
    }

    #[test]
    fn pair_repair_uses_only_the_selected_legs_quantity_step() {
        let mut input = pair_repair_input(
            Decimal::new(1004, 3),
            Decimal::ONE,
            PairRepairMode::ReduceMore,
            None,
        );
        let mut coarse_short_metadata = metadata();
        coarse_short_metadata.quantity_step = Some(Decimal::new(1, 2));
        input.short.metadata = Box::leak(Box::new(coarse_short_metadata));
        let PairConvergenceDecision::Repairable { target, plan } = plan_pair_repair(&input) else {
            panic!("selected long leg should be repairable");
        };
        assert_eq!(target, PairRepairTarget::Long(Decimal::ONE));
        assert_eq!(plan.order.quantity, Decimal::new(4, 3));
    }

    #[test]
    fn pair_repair_marks_only_exchange_filter_noops_as_dust() {
        let step_dust = pair_repair_input(
            Decimal::new(4, 4),
            Decimal::ZERO,
            PairRepairMode::ReduceMore,
            None,
        );
        assert!(matches!(
            plan_pair_repair(&step_dust),
            PairConvergenceDecision::ExecutableDust {
                reason: LegNoopReason::BelowQuantityStep,
                ..
            }
        ));

        let mut notional_dust = pair_repair_input(
            Decimal::new(5, 3),
            Decimal::ZERO,
            PairRepairMode::FillLess,
            None,
        );
        notional_dust.long.actual.key.account.venue = Venue::Hyperliquid;
        notional_dust.long.actual.key.market_type = MarketType::Futures;
        notional_dust.short.actual.key.account.venue = Venue::Hyperliquid;
        notional_dust.short.actual.key.market_type = MarketType::Futures;
        let mut long_metadata = metadata();
        long_metadata.venue = Venue::Hyperliquid;
        long_metadata.market_type = MarketType::Futures;
        notional_dust.long.metadata = Box::leak(Box::new(long_metadata));
        let mut short_metadata = metadata();
        short_metadata.venue = Venue::Hyperliquid;
        short_metadata.market_type = MarketType::Futures;
        notional_dust.short.metadata = Box::leak(Box::new(short_metadata));
        assert!(matches!(
            plan_pair_repair(&notional_dust),
            PairConvergenceDecision::Blocked {
                reason: PlanBlockReason::OpeningNotionalBelowMinimum { .. },
                ..
            }
        ));
        notional_dust.mode = PairRepairMode::ReduceMore;
        assert!(matches!(
            plan_pair_repair(&notional_dust),
            PairConvergenceDecision::ExecutableDust {
                reason: LegNoopReason::BelowMinimumNotional,
                ..
            }
        ));
    }

    #[test]
    fn repair_preserves_fill_direction_below_min_notional_until_target_requires_reduction() {
        let mut input = pair_repair_input(
            Decimal::from(45),
            Decimal::from(90),
            PairRepairMode::FillLess,
            Some(Decimal::from(45)),
        );
        for leg in [&mut input.long, &mut input.short] {
            let quote = leg.quote.as_mut().unwrap();
            quote.best_bid = Decimal::new(11109, 5);
            quote.best_ask = Decimal::new(11110, 5);
            let mut instrument = metadata();
            instrument.price_tick = Some(Decimal::new(1, 5));
            instrument.quantity_step = Some(Decimal::ONE);
            instrument.min_quantity = Some(Decimal::ONE);
            instrument.min_notional = Some(Decimal::from(5));
            leg.metadata = Box::leak(Box::new(instrument));
        }

        assert!(matches!(
            plan_pair_repair(&input),
            PairConvergenceDecision::Blocked {
                target: PairRepairTarget::Long(_),
                reason: PlanBlockReason::OpeningNotionalBelowMinimum { .. },
            }
        ));

        input.mode = PairRepairMode::ReduceMore;
        let PairConvergenceDecision::Repairable { target, plan } = plan_pair_repair(&input) else {
            panic!("an explicit reduction must still be executable below opening minNotional");
        };
        assert_eq!(target, PairRepairTarget::Short(Decimal::from(45)));
        assert_eq!(plan.order.side, OrderSide::Buy);
        assert_eq!(plan.order.quantity, Decimal::from(45));
        assert!(plan.order.reduce_only);
        assert!(!plan.opening);
    }

    #[test]
    fn sub_step_nonzero_target_does_not_submit_full_step_but_zero_target_closes() {
        for (role, side) in [
            (HedgingLegRole::Long, PositionSide::Long),
            (HedgingLegRole::Short, PositionSide::Short),
        ] {
            let mut residual = input(0, 0);
            residual.role = role;
            residual.actual.key.side = side;
            residual.actual.quantity = Decimal::new(1, 2);
            residual.target_quantity = Decimal::new(97_244_552, 10);
            let mut residual_metadata = metadata();
            residual_metadata.quantity_step = Some(Decimal::new(1, 2));
            residual_metadata.min_quantity = Some(Decimal::new(1, 2));
            residual.metadata = Box::leak(Box::new(residual_metadata));

            assert!(matches!(plan_leg(residual.clone()), LegPlanDecision::Noop));

            residual.target_quantity = Decimal::ZERO;
            let LegPlanDecision::Ready(plan) = plan_leg(residual) else {
                panic!("a zero target must still close a valid step-sized position");
            };
            assert_eq!(plan.order.quantity, Decimal::new(1, 2));
            assert!(!plan.opening);
        }
    }

    #[test]
    fn user_order_cap_cannot_reclassify_an_executable_residual_as_dust() {
        let input = pair_repair_input(
            Decimal::new(4, 3),
            Decimal::ZERO,
            PairRepairMode::ReduceMore,
            Some(Decimal::new(5, 4)),
        );
        assert!(matches!(
            plan_pair_repair(&input),
            PairConvergenceDecision::Blocked {
                reason: PlanBlockReason::OrderQuantityLimitNotExecutable,
                ..
            }
        ));
    }

    struct MockPort {
        prepared: Mutex<usize>,
        submitted: Mutex<usize>,
        fail_prepare: bool,
        block_instrument: bool,
    }

    #[async_trait]
    impl OrderPreparationPort for MockPort {
        fn instrument_execution_block(&self, _instrument: &str) -> Option<&'static str> {
            self.block_instrument.then_some("contract mode not ready")
        }

        async fn prepare_order(
            &self,
            _preparation: &PrepareOrder,
        ) -> Result<(), OrderExecutionError> {
            *self.prepared.lock().await += 1;
            if self.fail_prepare {
                Err(OrderExecutionError::InvalidOrder("prepare failed".into()))
            } else {
                Ok(())
            }
        }
    }

    #[async_trait]
    impl OrderExecutionPort for MockPort {
        async fn submit_order(
            &self,
            order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            *self.submitted.lock().await += 1;
            Ok(OrderAcknowledgement {
                venue: order.venue,
                market_type: order.market_type,
                instrument: order.instrument,
                venue_order_id: "1".into(),
                client_order_id: order.client_order_id,
                immediately_filled: Decimal::ZERO,
            })
        }
    }

    struct IndeterminatePort;

    #[async_trait]
    impl OrderPreparationPort for IndeterminatePort {
        async fn prepare_order(
            &self,
            _preparation: &PrepareOrder,
        ) -> Result<(), OrderExecutionError> {
            Ok(())
        }
    }

    #[async_trait]
    impl OrderExecutionPort for IndeterminatePort {
        async fn submit_order(
            &self,
            order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            Err(OrderExecutionError::indeterminate(
                &order,
                "accepted state is unknown",
            ))
        }
    }

    struct ImmediateFillPort;

    #[async_trait]
    impl OrderPreparationPort for ImmediateFillPort {
        async fn prepare_order(
            &self,
            _preparation: &PrepareOrder,
        ) -> Result<(), OrderExecutionError> {
            Ok(())
        }
    }

    #[async_trait]
    impl OrderExecutionPort for ImmediateFillPort {
        async fn submit_order(
            &self,
            order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            Ok(OrderAcknowledgement {
                venue: order.venue,
                market_type: order.market_type,
                instrument: order.instrument,
                venue_order_id: "filled".into(),
                client_order_id: order.client_order_id,
                immediately_filled: order.quantity,
            })
        }
    }

    #[tokio::test]
    async fn prepares_only_opening_legs_before_concurrent_submission() {
        let (sender, _receiver) = mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let first = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: false,
            block_instrument: false,
        };
        let second = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: false,
            block_instrument: false,
        };
        let report = PositionConvergenceExecutor::new(&mirror)
            .execute_pair(
                ExecutionLeg {
                    decision: plan_leg(input(2, 5)),
                    leverage: Some(Decimal::ONE),
                    preparation: &first,
                    execution: &first,
                },
                ExecutionLeg {
                    decision: plan_leg(input(5, 2)),
                    leverage: Some(Decimal::from(10)),
                    preparation: &second,
                    execution: &second,
                },
            )
            .await;
        assert!(matches!(report.first, LegExecutionResult::Submitted(_)));
        assert!(matches!(report.second, LegExecutionResult::Submitted(_)));
        assert_eq!(*first.prepared.lock().await, 1);
        assert_eq!(*second.prepared.lock().await, 0);
        assert_eq!(*first.submitted.lock().await, 1);
        assert_eq!(*second.submitted.lock().await, 1);
    }

    #[tokio::test]
    async fn either_opening_below_native_minimum_blocks_both_orders_but_not_reductions() {
        for blocked_role in [HedgingLegRole::Long, HedgingLegRole::Short] {
            for (step, minimum, notional) in [
                (Decimal::from(20), Decimal::ONE, None),
                (Decimal::new(1, 1), Decimal::from(13), None),
                (Decimal::new(1, 1), Decimal::ONE, Some(Decimal::from(5))),
            ] {
                let inputs = [
                    (HedgingLegRole::Long, PositionSide::Long),
                    (HedgingLegRole::Short, PositionSide::Short),
                ]
                .map(|(role, side)| {
                    let mut planning = input(0, 0);
                    planning.role = role;
                    planning.actual.key.side = side;
                    planning.target_quantity = Decimal::new(128, 1);
                    planning.quote.best_bid = Decimal::new(38474, 5);
                    planning.quote.best_ask = Decimal::new(38475, 5);
                    let mut instrument = metadata();
                    (instrument.venue, instrument.market_type) = if role == blocked_role {
                        (Venue::Bybit, MarketType::Futures)
                    } else {
                        (Venue::Okx, MarketType::Swap)
                    };
                    instrument.price_tick = Some(Decimal::new(1, 5));
                    instrument.quantity_step = Some(Decimal::new(1, 1));
                    instrument.min_quantity = Some(Decimal::ONE);
                    instrument.min_notional = None;
                    if role == blocked_role {
                        instrument.quantity_step = Some(step);
                        instrument.min_quantity = Some(minimum);
                        instrument.min_notional = notional;
                    }
                    planning.actual.key.account.venue = instrument.venue;
                    planning.actual.key.market_type = instrument.market_type;
                    planning.metadata = Box::leak(Box::new(instrument));
                    planning
                });
                let expected = notional.map_or(
                    PlanBlockReason::OpeningQuantityBelowMinimum {
                        quantity: Decimal::new(128, 1),
                        minimum: step.max(minimum),
                    },
                    |minimum| PlanBlockReason::OpeningNotionalBelowMinimum {
                        notional: Decimal::new(128, 1)
                            * if blocked_role == HedgingLegRole::Long {
                                inputs[0].quote.best_ask
                            } else {
                                inputs[1].quote.best_bid
                            },
                        minimum,
                    },
                );
                let ports = [(); 2].map(|()| MockPort {
                    prepared: Mutex::new(0),
                    submitted: Mutex::new(0),
                    fail_prepare: false,
                    block_instrument: false,
                });
                let execution_leg = |decision, index: usize| ExecutionLeg {
                    decision,
                    leverage: None,
                    preparation: &ports[index],
                    execution: &ports[index],
                };
                let mirror = AccountMirror::new(mpsc::channel(8).0);
                let executor = PositionConvergenceExecutor::new(&mirror);
                let [long, short] = inputs.clone().map(plan_leg);
                let report = executor
                    .execute_pair(execution_leg(long, 0), execution_leg(short, 1))
                    .await;
                let (blocked, peer) = if blocked_role == HedgingLegRole::Long {
                    (report.first, report.second)
                } else {
                    (report.second, report.first)
                };
                assert!(
                    matches!(blocked, LegExecutionResult::Blocked(reason) if reason == expected)
                );
                assert!(matches!(
                    peer,
                    LegExecutionResult::Blocked(PlanBlockReason::PeerPreparationFailed)
                ));
                for port in &ports {
                    assert_eq!(*port.submitted.lock().await, 0);
                }
                if notional.is_some() {
                    for (index, mut planning) in inputs.into_iter().enumerate() {
                        planning.actual.quantity = planning.target_quantity;
                        planning.target_quantity = Decimal::ZERO;
                        let result = executor
                            .execute_single(execution_leg(plan_leg(planning), index))
                            .await;
                        assert!(matches!(result, LegExecutionResult::Submitted(_)));
                        assert_eq!(*ports[index].submitted.lock().await, 1);
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn pair_close_excludes_another_card_before_submitting() {
        for (account_quantity, insufficient) in [(4, true), (5, false)] {
            let (sender, _receiver) = mpsc::channel(8);
            let mirror = AccountMirror::new(sender);
            seed_owned_card(&mirror, "card-a", Decimal::from(2)).await;
            seed_owned_card(&mirror, "card-b", Decimal::from(3)).await;
            let mut account_position = actual(account_quantity);
            account_position.source_version = Some(2);
            mirror.apply_position_frame(account_position).await;

            let mut first_input = input(2, 0);
            first_input.client_order_id = ClientOrderId::new("card-a-close").unwrap();
            let mut second_input = input(3, 0);
            second_input.client_order_id = ClientOrderId::new("card-b-close").unwrap();
            let first = owned_decision(first_input, card_owner("card-a", false));
            let second = owned_decision(second_input, card_owner("card-b", false));
            let first_port = MockPort {
                prepared: Mutex::new(0),
                submitted: Mutex::new(0),
                fail_prepare: false,
                block_instrument: false,
            };
            let second_port = MockPort {
                prepared: Mutex::new(0),
                submitted: Mutex::new(0),
                fail_prepare: false,
                block_instrument: false,
            };
            let report = PositionConvergenceExecutor::new(&mirror)
                .execute_pair(
                    ExecutionLeg {
                        decision: first,
                        leverage: None,
                        preparation: &first_port,
                        execution: &first_port,
                    },
                    ExecutionLeg {
                        decision: second,
                        leverage: None,
                        preparation: &second_port,
                        execution: &second_port,
                    },
                )
                .await;

            if insufficient {
                assert!(matches!(
                    report.first,
                    LegExecutionResult::Blocked(PlanBlockReason::InsufficientAccountPosition)
                ));
                assert_eq!(*first_port.submitted.lock().await, 0);
                assert_eq!(*second_port.submitted.lock().await, 0);
            } else {
                assert!(matches!(report.first, LegExecutionResult::Submitted(_)));
                assert!(matches!(report.second, LegExecutionResult::Submitted(_)));
                assert_eq!(*first_port.submitted.lock().await, 1);
                assert_eq!(*second_port.submitted.lock().await, 1);
                let pending = mirror
                    .pending_orders(
                        &AccountScope {
                            venue: Venue::Binance,
                            account_id: "main".into(),
                        },
                        MarketType::UsdmFutures,
                        "BTCUSDT",
                    )
                    .await;
                let first_order = pending
                    .iter()
                    .find(|pending| pending.order.client_order_id.as_str() == "card-a-close")
                    .expect("card A order remains the original submitted identity");
                assert_eq!(first_order.order.quantity, Decimal::from(2));
            }
        }
    }

    #[tokio::test]
    async fn blocked_contract_suppresses_peer_opening_but_never_peer_closing() {
        for target in [0, 5] {
            let (sender, _receiver) = mpsc::channel(8);
            let mirror = AccountMirror::new(sender);
            let ready = MockPort {
                prepared: Mutex::new(0),
                submitted: Mutex::new(0),
                fail_prepare: false,
                block_instrument: false,
            };
            let blocked = MockPort {
                prepared: Mutex::new(0),
                submitted: Mutex::new(0),
                fail_prepare: false,
                block_instrument: true,
            };
            let executor = PositionConvergenceExecutor::new(&mirror);
            let report = executor
                .execute_pair(
                    ExecutionLeg {
                        decision: plan_leg(input(2, target)),
                        leverage: None,
                        preparation: &ready,
                        execution: &ready,
                    },
                    ExecutionLeg {
                        decision: plan_leg(input(2, target)),
                        leverage: None,
                        preparation: &blocked,
                        execution: &blocked,
                    },
                )
                .await;
            if target > 2 {
                assert!(matches!(
                    report.first,
                    LegExecutionResult::Blocked(PlanBlockReason::PeerPreparationFailed)
                ));
            } else {
                assert!(matches!(report.first, LegExecutionResult::Submitted(_)));
            }
            assert!(matches!(
                report.second,
                LegExecutionResult::PreparationFailed(_)
            ));
            let single = executor
                .execute_single(ExecutionLeg {
                    decision: plan_leg(input(2, target)),
                    leverage: None,
                    preparation: &blocked,
                    execution: &blocked,
                })
                .await;
            assert!(matches!(single, LegExecutionResult::PreparationFailed(_)));
            assert_eq!(*ready.submitted.lock().await, usize::from(target < 2));
            assert_eq!(*blocked.prepared.lock().await, 0);
            assert_eq!(*blocked.submitted.lock().await, 0);
        }
    }

    #[tokio::test]
    async fn cached_margin_covers_the_whole_pair_and_never_blocks_reductions() {
        let mirror = AccountMirror::new(mpsc::channel(8).0);
        let port = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: false,
            block_instrument: false,
        };
        let now = crate::strategy_positions::timestamp_ns();
        mirror
            .apply_risk_frame(arb_domain::AccountRisk {
                account: actual(0).key.account,
                market_type: MarketType::UsdmFutures,
                liquidation_probability: None,
                risk_metrics: vec![arb_domain::RiskMetric::available_margin(
                    Some(Decimal::from(150)),
                    "USDT",
                    now,
                    "periodic account refresh",
                )],
                source_version: None,
                observed_at_ns: now,
                source: "test".into(),
            })
            .await;
        let executor = PositionConvergenceExecutor::new(&mirror);
        let report = executor
            .execute_pair(
                ExecutionLeg {
                    decision: plan_leg(input(0, 1)),
                    leverage: Some(Decimal::ONE),
                    preparation: &port,
                    execution: &port,
                },
                ExecutionLeg {
                    decision: plan_leg(input(0, 1)),
                    leverage: Some(Decimal::ONE),
                    preparation: &port,
                    execution: &port,
                },
            )
            .await;
        assert!(matches!(
            report.first,
            LegExecutionResult::Blocked(PlanBlockReason::OpeningMarginInsufficient)
        ));
        assert!(matches!(
            report.second,
            LegExecutionResult::Blocked(PlanBlockReason::OpeningMarginInsufficient)
        ));
        assert_eq!(
            *port.prepared.lock().await,
            0,
            "known insufficiency performs no venue preparation"
        );
        assert_eq!(*port.submitted.lock().await, 0);
        mirror
            .invalidate_available_margin(&actual(0).key.account)
            .await;
        let report = executor
            .execute_pair(
                ExecutionLeg {
                    decision: plan_leg(input(0, 1)),
                    leverage: Some(Decimal::ONE),
                    preparation: &port,
                    execution: &port,
                },
                ExecutionLeg {
                    decision: plan_leg(input(1, 0)),
                    leverage: None,
                    preparation: &port,
                    execution: &port,
                },
            )
            .await;
        assert!(matches!(
            report.first,
            LegExecutionResult::Blocked(PlanBlockReason::OpeningMarginUnavailable)
        ));
        assert!(matches!(report.second, LegExecutionResult::Submitted(_)));
        assert_eq!(*port.prepared.lock().await, 0);
        assert_eq!(*port.submitted.lock().await, 1);
    }

    #[tokio::test]
    async fn failed_opening_prepare_suppresses_peer_opening() {
        let mirror = AccountMirror::new(mpsc::channel(8).0);
        let ready = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: false,
            block_instrument: false,
        };
        let rejected = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: true,
            block_instrument: false,
        };
        let report = PositionConvergenceExecutor::new(&mirror)
            .execute_pair(
                ExecutionLeg {
                    decision: plan_leg(input(0, 1)),
                    leverage: None,
                    preparation: &ready,
                    execution: &ready,
                },
                ExecutionLeg {
                    decision: plan_leg(input(0, 1)),
                    leverage: None,
                    preparation: &rejected,
                    execution: &rejected,
                },
            )
            .await;
        assert!(matches!(
            report.first,
            LegExecutionResult::Blocked(PlanBlockReason::PeerPreparationFailed)
        ));
        assert!(matches!(
            report.second,
            LegExecutionResult::PreparationFailed(_)
        ));
        assert_eq!(*ready.submitted.lock().await, 0);
        assert_eq!(*rejected.submitted.lock().await, 0);
    }

    #[tokio::test]
    async fn failed_opening_prepare_does_not_suppress_peer() {
        let (sender, _receiver) = mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let opening = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: true,
            block_instrument: false,
        };
        let closing = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: false,
            block_instrument: false,
        };
        let report = PositionConvergenceExecutor::new(&mirror)
            .execute_pair(
                ExecutionLeg {
                    decision: plan_leg(input(2, 5)),
                    leverage: Some(Decimal::ONE),
                    preparation: &opening,
                    execution: &opening,
                },
                ExecutionLeg {
                    decision: plan_leg(input(5, 2)),
                    leverage: Some(Decimal::ONE),
                    preparation: &closing,
                    execution: &closing,
                },
            )
            .await;
        assert!(matches!(
            report.first,
            LegExecutionResult::PreparationFailed(_)
        ));
        assert!(matches!(report.second, LegExecutionResult::Submitted(_)));
        assert_eq!(*opening.submitted.lock().await, 0);
        assert_eq!(*closing.prepared.lock().await, 0);
        assert_eq!(*closing.submitted.lock().await, 1);
    }

    #[tokio::test]
    async fn one_ready_leg_is_submitted_for_card_single_leg_paths() {
        let (sender, _receiver) = mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let first = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: false,
            block_instrument: false,
        };
        let second = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: false,
            block_instrument: false,
        };
        let report = PositionConvergenceExecutor::new(&mirror)
            .execute_pair(
                ExecutionLeg {
                    decision: plan_leg(input(2, 5)),
                    leverage: Some(Decimal::ONE),
                    preparation: &first,
                    execution: &first,
                },
                ExecutionLeg {
                    decision: plan_leg(input(2, 2)),
                    leverage: Some(Decimal::ONE),
                    preparation: &second,
                    execution: &second,
                },
            )
            .await;
        assert!(matches!(report.first, LegExecutionResult::Submitted(_)));
        assert!(matches!(report.second, LegExecutionResult::Noop));
        assert_eq!(*first.submitted.lock().await, 1);
        assert_eq!(*second.submitted.lock().await, 0);
    }

    struct FundsRejectedPort;

    #[async_trait]
    impl OrderExecutionPort for FundsRejectedPort {
        async fn submit_order(
            &self,
            _order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            Err(OrderExecutionError::insufficient_funds(
                "fixture",
                "insufficient margin",
            ))
        }
    }

    #[tokio::test]
    async fn definitive_funds_refusal_finishes_original_and_keeps_zero_position() {
        let mirror = AccountMirror::new(mpsc::channel(8).0);
        mirror.apply_position_frame(actual(0)).await;
        let mut decision = plan_leg(input(0, 1));
        if let LegPlanDecision::Ready(plan) = &mut decision {
            plan.ownership = Some(card_owner("funds-refused", true));
        }
        let prepare = MockPort {
            prepared: Mutex::new(0),
            submitted: Mutex::new(0),
            fail_prepare: false,
            block_instrument: false,
        };
        let result = PositionConvergenceExecutor::new(&mirror)
            .execute_single(ExecutionLeg {
                decision,
                leverage: None,
                preparation: &prepare,
                execution: &FundsRejectedPort,
            })
            .await;
        assert!(matches!(
            result,
            LegExecutionResult::SubmitFailed(OrderExecutionError::InsufficientFunds { .. })
        ));
        assert!(
            mirror
                .pending_orders(&actual(0).key.account, MarketType::UsdmFutures, "BTCUSDT")
                .await
                .is_empty()
        );
        assert!(
            mirror
                .strategy_positions
                .unresolved_orders()
                .await
                .is_empty()
        );
        assert_eq!(
            mirror
                .strategy_positions
                .position("funds-refused", &card_leg(), arb_domain::EpisodeLeg::Long)
                .await
                .quantity,
            Decimal::ZERO
        );
    }

    #[tokio::test]
    async fn indeterminate_submission_keeps_intent_until_authoritative_reconciliation() {
        let (sender, _receiver) = mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let account = actual(0).key.account;
        let result = PositionConvergenceExecutor::new(&mirror)
            .execute_single(ExecutionLeg {
                decision: plan_leg(input(0, 1)),
                leverage: None,
                preparation: &IndeterminatePort,
                execution: &IndeterminatePort,
            })
            .await;

        assert!(matches!(
            result,
            LegExecutionResult::SubmitFailed(OrderExecutionError::Indeterminate { .. })
        ));
        assert!(
            mirror
                .has_pending_position_intents(&account, MarketType::UsdmFutures, "BTCUSDT")
                .await
        );
    }

    #[tokio::test]
    async fn immediate_short_fill_increases_positive_position_magnitude() {
        let (sender, _receiver) = mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let mut planning = input(0, 2);
        planning.role = HedgingLegRole::Short;
        planning.actual.key.side = PositionSide::Short;
        let key = planning.actual.key.clone();

        let result = PositionConvergenceExecutor::new(&mirror)
            .execute_single(ExecutionLeg {
                decision: plan_leg(planning),
                leverage: Some(Decimal::ONE),
                preparation: &ImmediateFillPort,
                execution: &ImmediateFillPort,
            })
            .await;

        assert!(matches!(result, LegExecutionResult::Submitted(_)));
        assert_eq!(
            mirror.position(&key).await.unwrap().quantity,
            Decimal::from(2)
        );
    }
}
