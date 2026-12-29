//! 卡片执行器：在组合锁内把一份内存快照变成“目标 − 账本”的订单。
//!
//! 每次执行先由事实得出阶段（正常、减仓、异常、停止），再决定两腿各差多少，最后带限价底线提交。
//! 两腿不平时先配平：开仓线仍成立就补缺的一腿，否则减掉多出的一腿；配平与手动再平衡共用公式。
//! 上一单未查清前不发新单；强制减仓只被同一腿未查清的平仓单阻塞。
//! 信号、数量公式、账本写入、原单查询和交易所协议由相邻模块负责。

use super::diagnostics::funds_refusal;
use super::{
    AccountExecutionPorts, AccountMirror, AccountPosition, Arc, Decimal, ExchangeAlertStage,
    ExecutionLeg, ExecutionQuote, FreshPairBboSnapshot, FuturesRatioBatchInput, FuturesRatioConfig,
    HedgingLeg, HedgingLegRole, HedgingRecord, HedgingStrategyWorker, HedgingTickObservation,
    InstrumentMetadata, Judgement, LegExecutionResult, LegPlanDecision, LegPlanningInput,
    MANUAL_OPEN_TTL_NS, OpeningBalancePolicy, Ordering, PairBboSnapshotError, PairExecutionReport,
    PairMarketKind, PairNotionalBbo, PlanBlockReason, PositionBatchSignal,
    PositionBatchSignalInput, PositionConvergenceExecutor, PositionSide, QuoteFx,
    RatioQuantityRange, Result, SpreadBatchInput, StrategistMarketInput, execution_client_order_id,
    execution_failure, futures_ratio_close_batch, futures_ratio_open_batch, futures_ratio_quotes,
    hedging_account_scope, hedging_pair, hedging_pair_id, is_position_cycle_strategy, plan_leg,
    position_batch_signal_with_close_tier, record_execution_errors, spread_order_batch,
    unix_timestamp_ns, venue_execution_policy,
};
use crate::execution_helpers::{format_execution_errors, is_funds_refusal};
use crate::{
    CardPhase, CardPhaseFacts, CardRebalanceInput, CardRebalancePair, LegCompletion, PriceBand,
    PriceLine, steady_delay_ns, trade_trace::classify_operation,
};
use arb_domain::{AccountScope, CardRebalanceMode, EpisodeLeg, OrderSide};

/// A venue that refuses a reduction is asked again at this pace, not on every price.
const REFUSED_RETRY_NS: i64 = 1_000_000_000;
/// The same wait for a stopped card, where only the excess leg is at stake.
const ABNORMAL_RETRY_NS: i64 = 10_000_000_000;

// execution-contract: hot-path-begin (Tick-to-place; checked by scripts/check-execution-contract.sh)
pub(super) struct TargetExecutionContext {
    pub(super) hl_close_allow_reverse_position: bool,
    pub(super) record: HedgingRecord,
    /// 两腿原币 BBO；下单价格、数量与预算都使用原币。
    pub(super) quotes: FreshPairBboSnapshot,
    /// 只用于开平信号：B 腿价格乘以它后与 A 腿同币。
    pub(super) fx: QuoteFx,
    pub(super) long_actual: AccountPosition,
    pub(super) short_actual: AccountPosition,
    pub(super) long_metadata: Arc<InstrumentMetadata>,
    pub(super) short_metadata: Arc<InstrumentMetadata>,
    pub(super) long_ports: AccountExecutionPorts,
    pub(super) short_ports: AccountExecutionPorts,
    /// Read before the positions: an order that settles in between is then seen as unresolved,
    /// never as a missing leg.
    pub(super) unresolved: [UnresolvedOrders; 2],
    pub(super) now_ns: i64,
}

pub(super) struct TargetExecutionSize {
    pub(super) selected_notional: Decimal,
    pub(super) opening_balance_limit: Option<Decimal>,
}

pub(super) struct PlannedPairBatch {
    pub(super) first: LegPlanDecision,
    pub(super) second: LegPlanDecision,
    pub(super) long_target: Decimal,
    pub(super) short_target: Decimal,
    pub(super) size: TargetExecutionSize,
    pub(super) closing_rate: Option<Decimal>,
    /// One order that finishes an already held leg; only the venue may refuse it for funds.
    pub(super) completes_leg: bool,
}

struct PairCloseCheck<'a> {
    pub(super) record: &'a HedgingRecord,
    pub(super) quotes: &'a FreshPairBboSnapshot,
    pub(super) long_actual: &'a AccountPosition,
    pub(super) short_actual: &'a AccountPosition,
    pub(super) long_metadata: &'a InstrumentMetadata,
    pub(super) short_metadata: &'a InstrumentMetadata,
    pub(super) now_ns: i64,
}

/// Open and close readings of the current books, with the thresholds they are compared to.
#[derive(Clone, Copy)]
struct SignalMetrics {
    ratio: bool,
    open: Decimal,
    close: Decimal,
    entry: Decimal,
    exit: Decimal,
    /// Converts a native B price into A's unit and currency.
    b_unit: Decimal,
}

impl SignalMetrics {
    fn line(self, threshold: Decimal) -> Option<PriceLine> {
        if self.ratio {
            PriceLine::from_ratio(threshold)
        } else {
            PriceLine::from_spread_bps(threshold)
        }
    }
}

/// Per-leg targets and caps of one batch, indexed A then B.
#[derive(Clone, Copy)]
pub(super) struct LegTargets {
    pub(super) target: [Decimal; 2],
    pub(super) limit: [Decimal; 2],
    pub(super) band: PriceBand,
    pub(super) close_only: bool,
    /// Evening ignores `band` and takes the market price, so the difference closes in one order.
    pub(super) market: bool,
}

const fn leg_index(leg: EpisodeLeg) -> usize {
    match leg {
        EpisodeLeg::Long => 0,
        EpisodeLeg::Short => 1,
    }
}

const fn idle(reason: &'static str) -> HedgingTickObservation {
    HedgingTickObservation::BatchIdle { reason }
}

impl HedgingStrategyWorker {
    #[allow(clippy::too_many_lines)] // Keep the final fact recheck adjacent to BBO and port resolution.
    pub(super) async fn execute_target(
        &self,
        record: HedgingRecord,
    ) -> Result<HedgingTickObservation> {
        let clock_sample = std::time::Instant::now();
        let now_ns = unix_timestamp_ns()?;
        {
            let mut card = self.runtime_state.card.lock().await;
            if card
                .started_at_ns
                .is_some_and(|started| now_ns.saturating_sub(started) < 1_200_000_000)
            {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "card-startup-warmup",
                });
            }
            if arb_domain::is_ratio_strategy(&record.state.hedging.strategy)
                && card
                    .last_calculation_ns
                    .is_some_and(|last| now_ns - last < 20_000_000)
            {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "fr-calculation-throttle",
                });
            }
            card.last_calculation_ns = Some(now_ns);
        }
        let long_pair = hedging_pair_id(&record.state.hedging.long);
        let short_pair = hedging_pair_id(&record.state.hedging.short);
        let mut quotes = match self.ticks.latest_pair_bbo(long_pair, short_pair).await {
            Ok(quotes) => quotes,
            Err(error) => {
                if let PairBboSnapshotError::Stale { pair_id, .. } = error {
                    let leg = if pair_id == long_pair {
                        Some(record.state.hedging.long.clone())
                    } else if pair_id == short_pair {
                        Some(record.state.hedging.short.clone())
                    } else {
                        None
                    };
                    if let Some(leg) = leg {
                        self.exchange_events
                            .publish_alert(leg, ExchangeAlertStage::Book, "盘口不新鲜")
                            .await;
                    }
                }
                return Ok(HedgingTickObservation::MarketDataUnavailable {
                    stage: "execution",
                    error,
                });
            }
        };
        {
            let snapshot_ns = now_ns.saturating_add(
                i64::try_from(clock_sample.elapsed().as_nanos()).unwrap_or(i64::MAX),
            );
            let timestamps = [
                quotes.first.source_at_ns / 1_000_000,
                quotes.second.source_at_ns / 1_000_000,
            ];
            let mut card = self.runtime_state.card.lock().await;
            card.books.observe(timestamps);
            let clock_offset_ms = self
                .runtime_settings
                .clock_offset_ms
                .load(Ordering::Relaxed);
            let corrected_now = now_ns / 1_000_000 + clock_offset_ms;
            let slow_venue = [
                record.state.hedging.long.venue,
                record.state.hedging.short.venue,
            ]
            .into_iter()
            .any(|venue| venue_execution_policy(venue).slow_book_freshness);
            let accepted =
                card.books
                    .accepts(timestamps, corrected_now, record.execution.mode, slow_venue);
            let source_now = snapshot_ns.saturating_add(clock_offset_ms.saturating_mul(1_000_000));
            let age = |now: i64, at| {
                now.checked_sub(at)
                    .and_then(|value| u64::try_from(value).ok())
            };
            let books = [quotes.first, quotes.second];
            crate::latency_metrics::save_freshness(crate::latency_metrics::Freshness {
                receipt: books.map(|book| age(snapshot_ns, book.received_at_ns)),
                source: books.map(|book| age(source_now, book.source_at_ns)),
                rejected: !accepted,
            });
            if !accepted {
                return Ok(HedgingTickObservation::BatchIdle {
                    reason: "card-book-freshness",
                });
            }
            // The source rule approves this calculation. Do not reintroduce receipt TTL in plan_leg.
            quotes.first.valid_until_ns = now_ns;
            quotes.second.valid_until_ns = now_ns;
        }
        let Some(long_metadata) = self
            .markets
            .instrument(&hedging_pair(&record.state.hedging.long))
            .await
        else {
            return Ok(HedgingTickObservation::MissingMetadata { role: "long" });
        };
        let Some(short_metadata) = self
            .markets
            .instrument(&hedging_pair(&record.state.hedging.short))
            .await
        else {
            return Ok(HedgingTickObservation::MissingMetadata { role: "short" });
        };
        let unresolved = self.unresolved_legs(&record.state.hedging.id).await;
        let Some(long_actual) = self
            .accounts
            .strategy_position_for_transfer_with_metadata(
                &record.state.hedging.id,
                &record.state.hedging.long,
                PositionSide::Long,
                record.execution.card_options.transfer,
                &long_metadata,
            )
            .await
        else {
            return Ok(HedgingTickObservation::MissingAccountState { role: "long" });
        };
        let Some(short_actual) = self
            .accounts
            .strategy_position_for_transfer_with_metadata(
                &record.state.hedging.id,
                &record.state.hedging.short,
                PositionSide::Short,
                record.execution.card_options.transfer,
                &short_metadata,
            )
            .await
        else {
            return Ok(HedgingTickObservation::MissingAccountState { role: "short" });
        };
        let Some(long_ports) = self
            .execution
            .resolve(&long_actual.key.account, long_actual.key.market_type)
            .await
            .filter(|ports| ports.has_initial_positions(&long_actual.key.instrument))
        else {
            return Ok(HedgingTickObservation::ExecutionPortUnavailable { role: "long" });
        };
        let Some(short_ports) = self
            .execution
            .resolve(&short_actual.key.account, short_actual.key.market_type)
            .await
            .filter(|ports| ports.has_initial_positions(&short_actual.key.instrument))
        else {
            return Ok(HedgingTickObservation::ExecutionPortUnavailable { role: "short" });
        };
        let context = TargetExecutionContext {
            hl_close_allow_reverse_position: self
                .runtime_settings
                .hl_close_allow_reverse_position
                .load(Ordering::Relaxed),
            fx: self.fx.conversion(
                &short_metadata.quote_asset,
                &long_metadata.quote_asset,
                now_ns,
            ),
            record,
            quotes,
            long_actual,
            short_actual,
            long_metadata,
            short_metadata,
            long_ports,
            short_ports,
            unresolved,
            now_ns,
        };
        self.execute_card(context).await
    }

    /// One decision per evaluation: resolve the phase, then let that phase move the legs.
    #[allow(clippy::too_many_lines)] // One table from facts to phase to action, in priority order.
    pub(super) async fn execute_card(
        &self,
        context: TargetExecutionContext,
    ) -> Result<HedgingTickObservation> {
        if self.runtime_state.card.lock().await.forced_fill {
            return Ok(idle("card-stop-trade"));
        }
        let rebalance = self.runtime_state.card.lock().await.rebalance.take();
        if let Some(mode) = rebalance {
            return self.execute_rebalance_command(context, mode).await;
        }
        let hedging = &context.record.state.hedging;
        if !is_position_cycle_strategy(&hedging.strategy) {
            return Ok(idle("strategy-not-tradable"));
        }
        let (forbid_open, force_reduce) = self.card_risk(&context).await;
        let before_start =
            context.now_ns / 1_000_000 < context.record.execution.card_options.start_time_ms;
        let phase_now = |card: &crate::CardState| {
            CardPhase::resolve(CardPhaseFacts {
                status: hedging.status,
                before_start,
                force_reduce,
                stop_loss: card.stop_loss_closing,
                stopped: card.stopped,
                single_leg: card.single_leg,
            })
        };
        let phase = {
            let mut card = self.runtime_state.card.lock().await;
            card.risk_reduction = force_reduce;
            phase_now(&card)
        };
        if phase == CardPhase::Stopped {
            let stopped = self.runtime_state.card.lock().await.stopped;
            return Ok(idle(if stopped {
                "card-stop-trade"
            } else {
                "card-disabled"
            }));
        }
        let metrics = match signal_metrics(&context) {
            Ok(metrics) => metrics,
            Err(observation) => return Ok(observation),
        };
        let flat = pair_close_is_noop(&PairCloseCheck {
            record: &context.record,
            quotes: &context.quotes,
            long_actual: &context.long_actual,
            short_actual: &context.short_actual,
            long_metadata: &context.long_metadata,
            short_metadata: &context.short_metadata,
            now_ns: context.now_ns,
        })?;
        self.latch_stop_loss(&context, metrics, flat).await;
        let phase = phase_now(&*self.runtime_state.card.lock().await);
        // An order without a result may already have filled. Only a forced reduction continues,
        // and never on a leg whose own close is still unknown.
        let unresolved = context.unresolved;
        let closing = unresolved.map(|orders| orders.closing);
        let waiting = unresolved
            .iter()
            .any(|orders| orders.opening || orders.closing);
        match phase {
            CardPhase::Stopped => Ok(idle("card-stop-trade")),
            CardPhase::Active | CardPhase::Abnormal if waiting => {
                Ok(HedgingTickObservation::PendingIntent)
            }
            CardPhase::Reducing if closing == [true; 2] => {
                Ok(HedgingTickObservation::PendingIntent)
            }
            CardPhase::Active | CardPhase::Reducing | CardPhase::Abnormal
                if self.refused_recently(phase, context.now_ns).await =>
            {
                Ok(idle("refused-order-cooldown"))
            }
            CardPhase::Abnormal => Ok(self
                .even_legs(&context, false)
                .await?
                .unwrap_or(idle("card-stop-trade"))),
            // Closing the other leg alone would leave this one naked if its order did not fill.
            CardPhase::Reducing if !force_reduce && closing != [false; 2] => {
                Ok(HedgingTickObservation::PendingIntent)
            }
            CardPhase::Reducing => {
                // One venue may refuse while the other accepts. Closing on would then turn a
                // hedged position into a naked leg, so the larger leg has to catch up first.
                // Account risk is different: that account must shrink even alone.
                if !force_reduce && !waiting {
                    self.runtime_state.card.lock().await.completion = LegCompletion::Reduce;
                    if let Some(observation) = self.even_legs(&context, false).await? {
                        return Ok(observation);
                    }
                }
                self.execute_batch(context, metrics, BatchPermit::Forced { closing }, flat)
                    .await
            }
            CardPhase::Active => {
                let single_leg = self.runtime_state.card.lock().await.single_leg;
                if !single_leg
                    && let Some(observation) = self.even_legs(&context, !forbid_open).await?
                {
                    return Ok(observation);
                }
                self.execute_batch(context, metrics, BatchPermit::Signal { forbid_open }, flat)
                    .await
            }
        }
    }

    async fn refused_recently(&self, phase: CardPhase, now_ns: i64) -> bool {
        let wait = if phase == CardPhase::Abnormal {
            ABNORMAL_RETRY_NS
        } else {
            REFUSED_RETRY_NS
        };
        let refused = self.runtime_state.card.lock().await.refused_at_ns;
        refused.is_some_and(|at| (0..wait).contains(&(now_ns - at)))
    }

    pub(super) async fn unresolved_legs(&self, id: &str) -> [UnresolvedOrders; 2] {
        let mut legs = [UnresolvedOrders::default(); 2];
        for pending in self.accounts.active_strategy_orders(id).await {
            if let Some(owner) = self
                .accounts
                .strategy_positions
                .order_owner(pending.account(), &pending.order)
                .await
            {
                let leg = &mut legs[leg_index(owner.leg)];
                leg.opening |= owner.opening;
                leg.closing |= !owner.opening;
            } else {
                // Without a known leg the order may belong to either one.
                for leg in &mut legs {
                    leg.opening = true;
                }
            }
        }
        legs
    }

    /// Crossing the stop with a position latches a zero target until flat, so one rate-limited
    /// batch per crossing cannot leave the rest open once the spread recovers.
    async fn latch_stop_loss(
        &self,
        context: &TargetExecutionContext,
        metrics: SignalMetrics,
        flat: bool,
    ) {
        let stop = context.record.execution.stop_loss;
        let crossed = stop.filter(|stop| {
            if metrics.ratio {
                metrics.close < *stop
            } else {
                metrics.close > *stop
            }
        });
        let mut card = self.runtime_state.card.lock().await;
        if let Some(limit) = crossed {
            card.disable_open = true;
            if !flat && !card.stop_loss_closing {
                card.stop_loss_closing = true;
                let triggered_at_ms = context.now_ns / 1_000_000;
                card.stop_loss_at_ms = Some(triggered_at_ms);
                if self.runtime_hedgings.publishes_events() {
                    card.tick_judgements.push(Judgement::StopLoss {
                        triggered_at_ms,
                        value: metrics.close,
                        limit,
                        unit: if metrics.ratio { "decimal" } else { "bps" },
                    });
                }
            }
        }
        if flat || stop.is_none() {
            card.stop_loss_closing = false;
        }
    }

    /// Trades exactly the difference between the legs at market. After an opening the missing leg
    /// grows; after a close, or when openings are not allowed, the larger leg shrinks. A missing
    /// quantity the venue cannot execute yet stays and is filled once a later batch enlarges it;
    /// selling the held leg instead would repeat the same opening in a loop.
    async fn even_legs(
        &self,
        context: &TargetExecutionContext,
        may_open: bool,
    ) -> Result<Option<HedgingTickObservation>> {
        let execution = &context.record.execution;
        if execution.card_options.transfer.is_some() {
            return Ok(None);
        }
        let missing = executable_imbalance(context, CardRebalanceMode::Fill);
        let excess = executable_imbalance(context, CardRebalanceMode::Reduce);
        let may_open = may_open && !execution.disable_open && context.fx.allows_opening();
        let fill = {
            let mut card = self.runtime_state.card.lock().await;
            if missing.is_none() && excess.is_none() {
                card.completion = LegCompletion::Reduce;
                card.observe_funds_excess(None);
                return Ok(None);
            }
            let fill = may_open && card.completion != LegCompletion::Reduce;
            if !fill {
                card.observe_funds_excess(excess.map(|(leg, _)| leg));
            }
            fill
        };
        let Some((leg, quantity)) = (if fill { missing } else { excess }) else {
            return Ok(None);
        };
        let hedging = &context.record.state.hedging;
        if !self
            .runtime_hedgings
            .allows_trades(&[&hedging.long, &hedging.short], context.now_ns)
            .await
        {
            return Ok(Some(idle("card-order-rate-limit")));
        }
        self.move_one_leg(context, leg, quantity, fill)
            .await
            .map(Some)
    }

    fn stop_card(&self, card: &mut crate::CardState, message: &str, reason_code: &'static str) {
        card.execution_error = Some(message.into());
        if !std::mem::replace(&mut card.stopped, true) && self.runtime_hedgings.publishes_events() {
            card.tick_judgements.push(Judgement::StopTrade {
                stopped: true,
                reason_code,
            });
        }
    }

    async fn move_one_leg(
        &self,
        context: &TargetExecutionContext,
        leg: EpisodeLeg,
        quantity: Decimal,
        increase: bool,
    ) -> Result<HedgingTickObservation> {
        let index = leg_index(leg);
        let mut target = [context.long_actual.quantity, context.short_actual.quantity];
        target[index] = if increase {
            target[index] + quantity
        } else {
            (target[index] - quantity).max(Decimal::ZERO)
        };
        let mut limit = [Decimal::ZERO; 2];
        limit[index] = quantity;
        let (first, second) = plan_order_legs(
            context,
            LegTargets {
                target,
                limit,
                band: PriceBand::FORCED,
                close_only: false,
                market: true,
            },
        )?;
        let price = leg_prices(context, increase)[index];
        self.submit_planned_batch(
            context,
            PlannedPairBatch {
                first,
                second,
                long_target: target[0],
                short_target: target[1],
                closing_rate: None,
                completes_leg: increase,
                size: TargetExecutionSize {
                    selected_notional: quantity * price,
                    opening_balance_limit: None,
                },
            },
        )
        .await
    }

    /// A command that passed its checks takes over a stopped card and its old orders. A blocked
    /// command leaves the card as the operator found it.
    async fn resume_for_command(&self, now_ns: i64) {
        let old_orders = self.accounts.active_strategy_orders(&self.id).await;
        self.accounts.supersede_strategy_orders(&old_orders).await;
        let mut card = self.runtime_state.card.lock().await;
        if std::mem::replace(&mut card.stopped, false) && self.runtime_hedgings.publishes_events() {
            card.tick_judgements.push(Judgement::StopTrade {
                stopped: false,
                reason_code: "explicit_rebalance",
            });
        }
        card.execution_error = None;
        card.single_leg = false;
        card.last_trade_ns = Some(now_ns);
    }

    /// The operator chose the direction, so no signal or steady time applies. Capacity does.
    async fn execute_rebalance_command(
        &self,
        context: TargetExecutionContext,
        mode: CardRebalanceMode,
    ) -> Result<HedgingTickObservation> {
        let Some((leg, quantity)) =
            rebalance_input(&context, mode, false).and_then(crate::plan_card_rebalance)
        else {
            self.resume_for_command(context.now_ns).await;
            return Ok(idle("rebalance-noop"));
        };
        let increase = mode == CardRebalanceMode::Fill;
        let physical_opening = increase
            != context
                .record
                .execution
                .card_options
                .transfer
                .is_some_and(|transfer| transfer.reduces(leg));
        if physical_opening {
            if !self.runtime_hedgings.allows_opening(context.now_ns).await {
                return Ok(idle("card-max-hold"));
            }
            match rebalance_capacity(&context, leg) {
                Err(observation) => return Ok(observation),
                Ok(Some(capacity)) if quantity > capacity => return Ok(idle("rebalance-capacity")),
                Ok(_) => {}
            }
        }
        let before = {
            let card = self.runtime_state.card.lock().await;
            (card.stopped, card.single_leg, card.execution_error.clone())
        };
        self.resume_for_command(context.now_ns).await;
        self.runtime_state.card.lock().await.completion = if increase {
            LegCompletion::Fill
        } else {
            LegCompletion::Reduce
        };
        let result = self
            .move_one_leg(&context, leg, quantity, physical_opening)
            .await;
        let sent = matches!(result, Ok(HedgingTickObservation::ExecutionRecorded { .. }));
        // Nothing was sent: a refused card must not resume, and a liquidation keeps its mark.
        if !sent && (before.0 || before.1) {
            let mut card = self.runtime_state.card.lock().await;
            card.completion = LegCompletion::Reduce;
            card.single_leg = before.1;
            if before.0 {
                let message = before.2.unwrap_or_else(|| "手动再平衡未能下单".into());
                self.stop_card(&mut card, &message, "rebalance_blocked");
            }
        }
        result
    }

    /// Sizes and submits one two-leg batch. The signal picks the direction and its price line;
    /// a forced batch always closes and only avoids legs with an unknown close.
    #[allow(clippy::too_many_lines)] // One coherent snapshot is sized, capped and submitted in order.
    async fn execute_batch(
        &self,
        context: TargetExecutionContext,
        metrics: SignalMetrics,
        permit: BatchPermit,
        flat: bool,
    ) -> Result<HedgingTickObservation> {
        let forced = matches!(permit, BatchPermit::Forced { .. });
        let record = &context.record;
        let hedging = &record.state.hedging;
        let ratio_mode = metrics.ratio;
        let transfer = record.execution.card_options.transfer;
        let Some(settings) = record.execution.notional else {
            return Ok(HedgingTickObservation::NotionalSettingsMissing { stage: "target" });
        };
        let a_ref = reference_price(
            &context.long_actual,
            context.quotes.first.bid_price,
            context.quotes.first.ask_price,
        );
        let b_ref = reference_price(
            &context.short_actual,
            context.quotes.second.bid_price,
            context.quotes.second.ask_price,
        );
        let Some((a_range, b_range)) = self.refresh_ranges(&context, metrics, a_ref, b_ref).await
        else {
            return Ok(HedgingTickObservation::OrderSizeUnavailable);
        };
        let urgent = forced && self.runtime_state.card.lock().await.risk_reduction;
        if !urgent
            && !self
                .runtime_hedgings
                .allows_trades(&[&hedging.long, &hedging.short], context.now_ns)
                .await
        {
            return Ok(idle("card-order-rate-limit"));
        }
        let position_reference = context
            .long_actual
            .entry_price
            .zip(context.short_actual.entry_price)
            .filter(|(a, b)| *a > Decimal::ZERO && *b > Decimal::ZERO)
            .map_or(a_range.reference_price, |(a, b)| {
                (a + b * hedging.scale) / Decimal::TWO
            });
        let closing_bbo = target_action_bbo(&context.quotes, false);
        let ratio_input = FuturesRatioBatchInput {
            bbo: closing_bbo,
            long_quantity: context.long_actual.quantity,
            short_quantity: context.short_actual.quantity,
            long_cost_price: a_ref,
            short_cost_price: b_ref,
            long_range: a_range,
            short_range: b_range,
            position_limit: settings.max_position_notional,
            reduce_notional: None,
            position_rate: if ratio_mode {
                self.runtime_hedgings
                    .closing_ratio(
                        hedging,
                        context.long_actual.quantity,
                        context.short_actual.quantity,
                    )
                    .await
            } else {
                None
            },
            value_ratio: FuturesRatioConfig::from_params(&hedging.params)
                .map_or(Decimal::ONE, |config| config.position_value_ratio),
            cold: false,
        };
        let spread_input = SpreadBatchInput {
            transfer,
            bbo: closing_bbo,
            long_quantity: context.long_actual.quantity,
            short_quantity: context.short_actual.quantity,
            scale: hedging.scale,
            long_market: instrument_market(&context.long_metadata, a_ref),
            short_market: instrument_market(&context.short_metadata, b_ref),
            position_limit: settings.max_position_notional,
            range: a_range,
            position_reference_price: position_reference,
            opening: false,
            reduce_notional: None,
            cold: false,
            long_kind: PairMarketKind::from_market_type(hedging.long.market_type),
            short_kind: PairMarketKind::from_market_type(hedging.short.market_type),
        };
        let close_quantities = |reduce_notional| {
            if ratio_mode {
                futures_ratio_close_batch(FuturesRatioBatchInput {
                    reduce_notional,
                    ..ratio_input
                })
            } else {
                spread_order_batch(&SpreadBatchInput {
                    reduce_notional,
                    ..spread_input
                })
            }
        };
        let decision = match permit {
            BatchPermit::Forced { .. } => BatchDecision {
                opening: false,
                position_limit: settings.max_position_notional,
                reduce_notional: None,
                band: PriceBand::FORCED,
                minimum_size: false,
            },
            BatchPermit::Signal { forbid_open } => {
                let (held, reserve) = crate::position_batch_amounts(
                    ratio_mode,
                    (context.long_actual.quantity, context.short_actual.quantity),
                    (a_ref, b_ref),
                    (a_range, b_range),
                );
                let close_held = if ratio_mode {
                    held
                } else {
                    crate::spread_close_amounts(
                        closing_bbo,
                        (context.long_actual.quantity, context.short_actual.quantity),
                        hedging.scale,
                    )
                    .0
                };
                let native_minimum = |metadata: &InstrumentMetadata, price| {
                    crate::minimum_order_quantity(target_order_market(metadata, price, false))
                };
                let close_minima =
                    native_minimum(&context.long_metadata, closing_bbo.long_price).zip(
                        native_minimum(&context.short_metadata, closing_bbo.short_price),
                    );
                let (signal, close_tier) = position_batch_signal_with_close_tier(
                    PositionBatchSignalInput {
                        ratio: ratio_mode,
                        open_metric: metrics.open,
                        close_metric: metrics.close,
                        entry: metrics.entry,
                        exit: metrics.exit,
                        position_limit: settings.max_position_notional,
                        held_notional: held,
                        reserve_notional: reserve,
                        close_held_notional: close_held,
                        ladder: hedging.position_ladder.as_ref(),
                    },
                    |amount| {
                        // Check the same native-rounded batch that execution will consume: FR cost
                        // corrections and ordinary ceil sizing cannot be approximated by one gate.
                        close_quantities(Some(amount))
                            .zip(close_minima)
                            .is_some_and(|((a, b), (min_a, min_b))| a >= min_a && b >= min_b)
                    },
                );
                match self
                    .approve_signal(&context, metrics, signal, close_tier, forbid_open, flat)
                    .await
                {
                    Ok(decision) => decision,
                    Err(observation) => return Ok(observation),
                }
            }
        };
        let BatchDecision {
            opening,
            position_limit: limit,
            reduce_notional,
            band,
            minimum_size,
        } = decision;
        // Cold batches use the card's minimum order notional; manual open always sizes that way.
        let cold = minimum_size
            || self
                .runtime_state
                .card
                .lock()
                .await
                .last_trade_ns
                .is_none_or(|last| context.now_ns.saturating_sub(last) > 600_000_000_000);
        let mut bbo = target_action_bbo(&context.quotes, opening);
        let mut balance_limit = None;
        if opening {
            match self
                .fit_opening_funds(&context, ratio_mode, (a_range, b_range), band, &mut bbo)
                .await
            {
                Ok(limit) => balance_limit = limit,
                Err(observation) => return Ok(observation),
            }
        }
        let first_only = |leg: EpisodeLeg| {
            record
                .execution
                .ab_first
                .is_none_or(|selected| selected == leg)
        };
        if opening && !ratio_mode && record.execution.full_to_disable_open {
            let quantity = if cold {
                a_range.minimum
            } else {
                a_range
                    .depth_quantity(bbo.long_size.min(bbo.short_size / hedging.scale))
                    .unwrap_or(a_range.minimum)
            };
            let full = [
                (EpisodeLeg::Long, context.long_actual.quantity),
                (
                    EpisodeLeg::Short,
                    context.short_actual.quantity / hedging.scale,
                ),
            ]
            .into_iter()
            .any(|(leg, held)| {
                first_only(leg)
                    && !transfer.is_some_and(|transfer| transfer.reduces(leg))
                    && (leg == EpisodeLeg::Long
                        || spread_input.short_kind == PairMarketKind::Contract)
                    && quantity > crate::card_opening_capacity(limit, position_reference, held)
            });
            if full {
                self.runtime_state.card.lock().await.disable_open = true;
            }
        }
        let closing_rate = if !opening && ratio_mode {
            ratio_input.closing_rate()
        } else {
            None
        };
        let spread_open_input = SpreadBatchInput {
            bbo,
            long_quantity: if first_only(EpisodeLeg::Long) {
                context.long_actual.quantity
            } else {
                Decimal::ZERO
            },
            short_quantity: if first_only(EpisodeLeg::Short) {
                context.short_actual.quantity
            } else {
                Decimal::ZERO
            },
            position_limit: limit,
            opening: true,
            cold,
            ..spread_input
        };
        let quantities = if !opening {
            close_quantities(reduce_notional)
        } else if ratio_mode {
            futures_ratio_open_batch(FuturesRatioBatchInput {
                bbo,
                position_limit: limit,
                cold,
                position_rate: None,
                ..ratio_input
            })
        } else {
            spread_order_batch(&spread_open_input)
        };
        let Some((qa, qb)) = quantities else {
            // A leg without its peer has no pair batch. A forced close still brings it to zero.
            if let BatchPermit::Forced { closing } = permit
                && closing == [false; 2]
                && let Some(observation) = self.even_legs(&context, false).await?
            {
                return Ok(observation);
            }
            // Explain a flat card whose per-leg limit cannot hold even one minimum block. Any
            // holding is treated as the normal full state and stays silent.
            if opening
                && !ratio_mode
                && context.long_actual.quantity.is_zero()
                && context.short_actual.quantity.is_zero()
                && let Some(capacity) = crate::spread_opening_capacity(&spread_open_input)
                && a_range.minimum > capacity
            {
                return Ok(HedgingTickObservation::OpeningBlockAboveCapacity {
                    minimum_quantity: a_range.minimum,
                    minimum_notional: a_range.minimum * position_reference,
                    capacity_notional: capacity * position_reference,
                    position_limit: limit,
                });
            }
            return Ok(idle("batch-quantity-unavailable"));
        };
        let toward = |leg, held: Decimal, quantity| {
            if opening && !transfer.is_some_and(|transfer| transfer.reduces(leg)) {
                held + quantity
            } else {
                held - quantity
            }
        };
        let target = [
            toward(EpisodeLeg::Long, context.long_actual.quantity, qa),
            toward(EpisodeLeg::Short, context.short_actual.quantity, qb),
        ];
        let (mut first, mut second) = plan_order_legs(
            &context,
            LegTargets {
                target,
                limit: [qa, qb],
                band,
                close_only: !opening,
                market: false,
            },
        )?;
        if let BatchPermit::Forced { closing } = permit {
            for (decision, unknown) in [(&mut first, closing[0]), (&mut second, closing[1])] {
                if unknown {
                    *decision = LegPlanDecision::Noop;
                }
            }
        } else if let Some(selected) = record.execution.ab_first
            && matches!(first, LegPlanDecision::Ready(_))
            && matches!(second, LegPlanDecision::Ready(_))
        {
            // The second leg is not remembered: once the first fills, the ledger shows it missing.
            match selected {
                EpisodeLeg::Long => second = LegPlanDecision::Noop,
                EpisodeLeg::Short => first = LegPlanDecision::Noop,
            }
        }
        self.runtime_state.card.lock().await.completion = if opening {
            LegCompletion::Fill
        } else {
            LegCompletion::Reduce
        };
        self.submit_planned_batch(
            &context,
            PlannedPairBatch {
                first,
                second,
                long_target: target[0],
                short_target: target[1],
                closing_rate,
                completes_leg: false,
                size: TargetExecutionSize {
                    selected_notional: if ratio_mode {
                        (qa * bbo.long_price).max(qb * bbo.short_price)
                    } else {
                        qa * bbo.long_price + qb * bbo.short_price
                    },
                    opening_balance_limit: balance_limit,
                },
            },
        )
        .await
    }

    async fn refresh_ranges(
        &self,
        context: &TargetExecutionContext,
        metrics: SignalMetrics,
        a_ref: Decimal,
        b_ref: Decimal,
    ) -> Option<(RatioQuantityRange, RatioQuantityRange)> {
        let minimum = card_minimum_notional(context);
        let maximum = context.record.execution.max_order_notional.max(minimum);
        let hedging = &context.record.state.hedging;
        let mut ranges = self.runtime_state.ratio_ranges.lock().await;
        let refreshed = if metrics.ratio {
            RatioQuantityRange::refresh(
                ranges.0,
                a_ref,
                instrument_market(&context.long_metadata, a_ref),
                minimum,
                maximum,
            )
            .zip(RatioQuantityRange::refresh(
                ranges.1,
                b_ref,
                instrument_market(&context.short_metadata, b_ref),
                minimum,
                maximum,
            ))
        } else {
            let (a, b) = (&context.quotes.first, &context.quotes.second);
            crate::spread_quantity_range(
                ranges.0,
                instrument_market(
                    &context.long_metadata,
                    (a.bid_price + a.ask_price) / Decimal::TWO,
                ),
                instrument_market(
                    &context.short_metadata,
                    (b.bid_price + b.ask_price) / Decimal::TWO,
                ),
                hedging.scale,
                PairMarketKind::from_market_type(hedging.long.market_type),
                minimum,
                maximum,
            )
            .map(|range| (range, range))
        }?;
        *ranges = (Some(refreshed.0), Some(refreshed.1));
        Some(refreshed)
    }

    /// Applies the card's switches and steady time to a raw signal, and fixes its price line.
    async fn approve_signal(
        &self,
        context: &TargetExecutionContext,
        metrics: SignalMetrics,
        signal: PositionBatchSignal,
        close_tier: Option<crate::CloseLadderSelection>,
        forbid_open: bool,
        flat: bool,
    ) -> std::result::Result<BatchDecision, HedgingTickObservation> {
        let execution = &context.record.execution;
        let hedging = &context.record.state.hedging;
        let max_position = execution
            .notional
            .map_or(Decimal::ZERO, |settings| settings.max_position_notional);
        let close_threshold = close_tier
            .as_ref()
            .and_then(|tier| tier.threshold)
            .unwrap_or(metrics.exit);
        let (manual_open, disabled_open) = {
            let mut card = self.runtime_state.card.lock().await;
            // Display-only: the card shows the close tier this evaluation actually compared.
            card.close_ladder = close_tier;
            // A manual open is consumed by the first batch evaluation; it never waits for a price.
            let manual = card
                .manual_open_requested_ns
                .take()
                .is_some_and(|requested| {
                    context.now_ns.saturating_sub(requested) <= MANUAL_OPEN_TTL_NS
                });
            (manual, card.disable_open)
        };
        let signal = if manual_open {
            PositionBatchSignal::Open {
                position_limit: max_position,
            }
        } else {
            signal
        };
        let opens = matches!(signal, PositionBatchSignal::Open { .. });
        // 跨稳定币卡片没有可信汇率时只阻止开仓；平仓仍用最后已知汇率判断。
        if opens && self.stable_fx_blocks_opening(context).await {
            self.runtime_state.card.lock().await.steady.clear();
            return Err(idle("stable-fx-unavailable"));
        }
        let allowed = match signal {
            PositionBatchSignal::Open { .. } => {
                !execution.disable_open
                    && !disabled_open
                    && !forbid_open
                    && self.runtime_hedgings.allows_opening(context.now_ns).await
            }
            PositionBatchSignal::Close { .. } => !execution.disable_close && !flat,
            PositionBatchSignal::Conflict | PositionBatchSignal::Idle => false,
        };
        let (a, b) = (&context.quotes.first, &context.quotes.second);
        let decision = match signal {
            _ if !allowed => None,
            PositionBatchSignal::Open { .. } if manual_open => {
                Some((max_position, None, PriceBand::FORCED))
            }
            PositionBatchSignal::Open { position_limit } => {
                let threshold = hedging
                    .position_ladder
                    .as_ref()
                    .and_then(|ladder| {
                        ladder
                            .open
                            .iter()
                            .find(|step| step.target_notional == position_limit)
                    })
                    .map_or(metrics.entry, |step| step.threshold);
                metrics
                    .line(threshold)
                    .and_then(|line| line.open_band(a.ask_price, b.bid_price * metrics.b_unit))
                    .map(|band| (position_limit, None, band))
            }
            PositionBatchSignal::Close { reduce_notional } => metrics
                .line(close_threshold)
                .and_then(|line| line.close_band(a.bid_price, b.ask_price * metrics.b_unit))
                .map(|band| (max_position, reduce_notional, band)),
            PositionBatchSignal::Conflict | PositionBatchSignal::Idle => None,
        };
        let Some((position_limit, reduce_notional, band)) = decision else {
            self.runtime_state.card.lock().await.steady.clear();
            return Err(idle(if signal == PositionBatchSignal::Conflict {
                "open-close-signal-conflict"
            } else {
                "no-current-signal"
            }));
        };
        if !manual_open
            && !self.runtime_state.card.lock().await.steady.ready(
                opens,
                card_steady_delay_ns(&context.record),
                context.now_ns,
            )
        {
            return Err(idle("mode-signal-wait"));
        }
        Ok(BatchDecision {
            opening: opens,
            position_limit,
            reduce_notional,
            band,
            minimum_size: manual_open,
        })
    }

    async fn stable_fx_blocks_opening(&self, context: &TargetExecutionContext) -> bool {
        let blocked = !context.fx.allows_opening();
        if self.runtime_hedgings.publishes_events() {
            let mut card = self.runtime_state.card.lock().await;
            if std::mem::replace(&mut card.event_fx_blocked, blocked) != blocked {
                let base = context.short_metadata.quote_asset.clone();
                let quote = context.long_metadata.quote_asset.clone();
                card.tick_judgements.push(if blocked {
                    Judgement::FxBlocked {
                        base,
                        quote,
                        reason_code: "stable_fx_unavailable",
                    }
                } else {
                    Judgement::FxCleared {
                        base,
                        quote,
                        reason_code: "stable_fx_available",
                    }
                });
            }
        }
        blocked
    }

    /// Shrinks the visible depth to one minimum block when cash or margin cannot carry the batch
    /// at its worst price. Cash legs return the smaller balance; whether even the minimum block
    /// fits contract margin stays the executor's single pooled admission.
    #[allow(clippy::too_many_lines)] // Both legs share one margin pool and one shrink decision.
    async fn fit_opening_funds(
        &self,
        context: &TargetExecutionContext,
        ratio_mode: bool,
        ranges: (RatioQuantityRange, RatioQuantityRange),
        band: PriceBand,
        bbo: &mut PairNotionalBbo,
    ) -> std::result::Result<Option<Decimal>, HedgingTickObservation> {
        let record = &context.record;
        let hedging = &record.state.hedging;
        let transfer = record.execution.card_options.transfer;
        let mut balance_limit: Option<Decimal> = None;
        let mut margin_pools = Vec::<(
            AccountScope,
            String,
            Decimal,
            Decimal,
            Vec<(EpisodeLeg, Decimal)>,
        )>::new();
        for (side, leg, metadata, ports, range, price, depth, leverage) in [
            (
                EpisodeLeg::Long,
                &hedging.long,
                &context.long_metadata,
                &context.long_ports,
                ranges.0,
                bbo.long_price * (Decimal::ONE + band.long),
                bbo.long_size,
                record
                    .execution
                    .long_leverage
                    .or(context.long_actual.leverage),
            ),
            (
                EpisodeLeg::Short,
                &hedging.short,
                &context.short_metadata,
                &context.short_ports,
                ranges.1,
                bbo.short_price,
                bbo.short_size,
                record
                    .execution
                    .short_leverage
                    .or(context.short_actual.leverage),
            ),
        ] {
            if record
                .execution
                .ab_first
                .is_some_and(|selected| selected != side)
                || transfer.is_some_and(|transfer| transfer.reduces(side))
            {
                continue;
            }
            let scale = if !ratio_mode && side == EpisodeLeg::Short {
                hedging.scale
            } else {
                Decimal::ONE
            };
            let minimum = range.minimum * scale;
            let candidate = if ratio_mode {
                range.depth_quantity(depth).unwrap_or(minimum)
            } else {
                ranges
                    .0
                    .depth_quantity(bbo.long_size.min(bbo.short_size / hedging.scale))
                    .map_or(minimum, |quantity| quantity * scale)
            };
            if ports.opening_balance_policy == OpeningBalancePolicy::ExchangeMargin {
                let margin_asset = metadata
                    .settle_asset
                    .as_ref()
                    .unwrap_or(&metadata.quote_asset);
                let account = hedging_account_scope(leg);
                // Unpublished or stale margin leaves sizing unchanged; the executor applies
                // the same unavailable/insufficient semantics before submission.
                let Some(metric) = crate::opening_margin_metric(
                    &self.accounts,
                    &account,
                    leg.market_type,
                    margin_asset,
                )
                .await
                else {
                    continue;
                };
                let Some((available, leverage)) =
                    crate::fresh_opening_margin(&metric, leverage, context.now_ns)
                else {
                    continue;
                };
                let currency = metric.currency.unwrap_or_default();
                let required = candidate * price / leverage;
                if let Some(pool) = margin_pools
                    .iter_mut()
                    .find(|pool| pool.0 == account && pool.1 == currency)
                {
                    pool.2 = pool.2.min(available);
                    pool.3 += required;
                    pool.4.push((side, minimum));
                } else {
                    margin_pools.push((
                        account,
                        currency,
                        available,
                        required,
                        vec![(side, minimum)],
                    ));
                }
                continue;
            }
            let role = leg_role(side);
            let Some(available) =
                leg_available_opening_balance(&self.accounts, leg, metadata, ports, role, price)
                    .await
            else {
                return Err(HedgingTickObservation::OpeningBalanceUnavailable { role });
            };
            if available < minimum * price {
                return Err(HedgingTickObservation::OpeningBalanceInsufficient {
                    role,
                    available,
                    minimum_per_leg: minimum * price,
                });
            }
            if candidate * price > available {
                shrink_depth(bbo, side, minimum);
            }
            balance_limit =
                Some(balance_limit.map_or(available, |previous| previous.min(available)));
        }
        for (_, _, available, required, legs) in margin_pools {
            if required > available {
                for (side, minimum) in legs {
                    shrink_depth(bbo, side, minimum);
                }
            }
        }
        Ok(balance_limit)
    }

    pub(super) async fn card_risk(&self, context: &TargetExecutionContext) -> (bool, bool) {
        let mut mmr = [None, None];
        let mut liq = [None, None];
        for (index, position) in [&context.long_actual, &context.short_actual]
            .into_iter()
            .enumerate()
        {
            if PairMarketKind::from_market_type(position.key.market_type)
                != PairMarketKind::Contract
            {
                continue;
            }
            if let Some(risk) = self
                .accounts
                .account_risk(&position.key.account, position.key.market_type)
                .await
            {
                mmr[index] = crate::card_maintenance_ratio(&risk.risk_metrics);
            }
            if venue_execution_policy(position.key.account.venue).reads_liquidation_distance {
                let positions = self.accounts.positions(&position.key.account).await;
                // FS reads the leg A futures liquidation position under SHORT, whereas
                // FF/FR use LONG for leg A.
                let side = if index == 0
                    && PairMarketKind::from_market_type(context.short_actual.key.market_type)
                        == PairMarketKind::Contract
                {
                    PositionSide::Long
                } else {
                    PositionSide::Short
                };
                let Some(position) = positions.iter().find(|p| {
                    p.key.market_type == position.key.market_type
                        && p.key.instrument == position.key.instrument
                        && (p.key.side == side || p.key.side == PositionSide::OneWay)
                        && p.matches_direction(side)
                }) else {
                    continue;
                };
                let metric = |kind| {
                    position
                        .risk_metrics
                        .iter()
                        .find(|m| m.kind == kind)
                        .and_then(|m| m.value)
                };
                liq[index] = metric(arb_domain::RiskMetricKind::LiquidationDistance)
                    .map(|value| value.abs())
                    .or_else(|| {
                        metric(arb_domain::RiskMetricKind::MarkPrice)
                            .zip(position.liquidation_price)
                            .filter(|(mark, price)| *mark > Decimal::ZERO && *price > Decimal::ZERO)
                            .map(|(mark, price)| ((mark - price) / mark).abs().round_dp(4))
                    });
            }
        }
        let hedging = &context.record.state.hedging;
        let spot_spot = [hedging.long.market_type, hedging.short.market_type]
            .into_iter()
            .all(|m| PairMarketKind::from_market_type(m) == PairMarketKind::Spot);
        let risk = crate::card_risk_action(&context.record.execution, mmr, liq, spot_spot);
        if self.runtime_hedgings.publishes_events() {
            let mut card = self.runtime_state.card.lock().await;
            if card.event_risk != risk {
                card.event_risk = risk;
                card.tick_judgements.push(Judgement::Risk {
                    block_open: risk.0,
                    force_reduce: risk.1,
                    reason_code: if risk.1 {
                        "force_reduce"
                    } else if risk.0 {
                        "block_open"
                    } else {
                        "risk_cleared"
                    },
                });
            }
        }
        risk
    }

    async fn stage_execution_judgements<const N: usize>(
        &self,
        results: [(arb_domain::EpisodeLeg, &LegExecutionResult); N],
        stopped: Option<Judgement>,
    ) {
        if self.runtime_hedgings.publishes_events() {
            let events = results.map(|(leg, result)| execution_failure(leg, result));
            if events.iter().any(Option::is_some) || stopped.is_some() {
                let mut card = self.runtime_state.card.lock().await;
                card.tick_judgements.extend(events.into_iter().flatten());
                card.tick_judgements.extend(stopped);
            }
        }
    }

    /// A funds refusal only forbids opening, whether a signal or the operator asked for the order.
    /// Every other refusal stops the card.
    async fn record_refusals(
        &self,
        context: &TargetExecutionContext,
        report: &PairExecutionReport,
        opening: [bool; 2],
    ) -> Option<Judgement> {
        let hedging = &context.record.state.hedging;
        let mut results = vec![
            (&hedging.long, &report.first),
            (&hedging.short, &report.second),
        ];
        let refused: Vec<_> = [EpisodeLeg::Long, EpisodeLeg::Short]
            .into_iter()
            .zip(&results)
            .zip(opening)
            .filter(|((_, (_, result)), _)| is_funds_refusal(result))
            .map(|((side, result), opening)| {
                let detail = format_execution_errors(&[*result]).unwrap_or_default();
                (opening, funds_refusal(side, opening, &detail))
            })
            .collect();
        if !refused.is_empty() {
            let reduction = refused.iter().any(|(opening, _)| !opening);
            let messages: Vec<_> = refused.into_iter().map(|(_, message)| message).collect();
            self.runtime_state
                .card
                .lock()
                .await
                .forbid_opening_for_funds(
                    messages.join("；"),
                    reduction.then(crate::strategy_positions::timestamp_ns),
                );
            results.retain(|(_, result)| !is_funds_refusal(result));
        }
        record_execution_errors(&self.runtime_hedgings, &hedging.id, &results).await
    }

    /// Prepares, places and records one approved batch. No logs or storage participate until both
    /// execution futures return. The caller already decided direction, quantity and worst price.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn submit_planned_batch(
        &self,
        context: &TargetExecutionContext,
        batch: PlannedPairBatch,
    ) -> Result<HedgingTickObservation> {
        let PlannedPairBatch {
            first,
            second,
            long_target,
            short_target,
            size,
            closing_rate,
            completes_leg,
        } = batch;
        let id = &context.record.state.hedging.id;
        let long_actual_quantity = context.long_actual.quantity;
        let short_actual_quantity = context.short_actual.quantity;
        let operation = classify_operation(
            long_actual_quantity,
            short_actual_quantity,
            long_target,
            short_target,
        );
        if matches!(first, LegPlanDecision::Ready(_)) || matches!(second, LegPlanDecision::Ready(_))
        {
            self.runtime_state
                .record
                .write()
                .await
                .state
                .hedging
                .quantity = long_target;
        }
        let called = [
            matches!(first, LegPlanDecision::Ready(_)),
            matches!(second, LegPlanDecision::Ready(_)),
        ];
        let opening = [&first, &second]
            .map(|leg| matches!(leg, LegPlanDecision::Ready(plan) if plan.opening));
        let report = PositionConvergenceExecutor::new(&self.accounts)
            .venue_decides_funds(completes_leg)
            .execute_pair(
                ExecutionLeg {
                    decision: first.with_ownership(
                        &context.record,
                        arb_domain::EpisodeLeg::Long,
                        &context.long_metadata.base_asset,
                    ),
                    leverage: context.record.execution.long_leverage,
                    preparation: context.long_ports.preparation.as_ref(),
                    execution: context.long_ports.execution.as_ref(),
                },
                ExecutionLeg {
                    decision: second.with_ownership(
                        &context.record,
                        arb_domain::EpisodeLeg::Short,
                        &context.short_metadata.base_asset,
                    ),
                    leverage: context.record.execution.short_leverage,
                    preparation: context.short_ports.preparation.as_ref(),
                    execution: context.short_ports.execution.as_ref(),
                },
            )
            .await;
        let hedging = &context.record.state.hedging;
        let stopped = self.record_refusals(context, &report, opening).await;
        self.stage_execution_judgements(
            [
                (arb_domain::EpisodeLeg::Long, &report.first),
                (arb_domain::EpisodeLeg::Short, &report.second),
            ],
            stopped,
        )
        .await;
        // FR records both limiter calls even when its value-ratio plan selects one leg. A batch
        // stopped by local checks is evaluated again every Tick and must not use up the window
        // that other cards of the venue close with.
        let ratio = arb_domain::is_ratio_strategy(&hedging.strategy);
        let called = called.map(|called| {
            called
                && (leg_result_is_recorded(&report.first) || leg_result_is_recorded(&report.second))
        });
        for (leg, invoked) in [(&hedging.long, called[0]), (&hedging.short, called[1])] {
            if invoked || (ratio && called.into_iter().any(|called| called)) {
                self.runtime_hedgings
                    .record_trades(&[leg], unix_timestamp_ns()?)
                    .await;
            }
        }
        let sent = matches!(
            report.first,
            LegExecutionResult::Submitted(_) | LegExecutionResult::SubmitFailed(_)
        ) || matches!(
            report.second,
            LegExecutionResult::Submitted(_) | LegExecutionResult::SubmitFailed(_)
        );
        if sent {
            {
                let mut card = self.runtime_state.card.lock().await;
                card.last_trade_ns = Some(context.now_ns);
                // The next batch must see the spread hold again from the start.
                card.steady.clear();
                if !card.stopped {
                    card.execution_error = None;
                }
                if card.risk_reduction {
                    card.disable_open = true;
                }
            }
            if let Some(rate) = closing_rate
                && (matches!(report.first, LegExecutionResult::Submitted(_))
                    || matches!(report.second, LegExecutionResult::Submitted(_))
                    || self
                        .accounts
                        .has_pending_position_intents(
                            &context.long_actual.key.account,
                            context.long_actual.key.market_type,
                            &context.long_actual.key.instrument,
                        )
                        .await
                    || self
                        .accounts
                        .has_pending_position_intents(
                            &context.short_actual.key.account,
                            context.short_actual.key.market_type,
                            &context.short_actual.key.instrument,
                        )
                        .await)
            {
                self.runtime_hedgings
                    .commit_closing_ratio(&context.record.state.hedging, rate)
                    .await;
            }
        }
        // 双腿 prepare/place 都已返回后才组装日志，并用一次 try_send 提交整批；此处不等待
        // 持久化层，也不会在两个订单并发提交期间格式化或发送逐条日志。
        self.trade_logs.emit_normal_result(
            id,
            operation,
            &context.record.state.hedging.long,
            &context.record.state.hedging.short,
            long_actual_quantity,
            short_actual_quantity,
            long_target,
            short_target,
            size.selected_notional,
            size.opening_balance_limit,
            &report,
        );
        self.publish_execution_alert(&context.record.state.hedging.long, &report.first)
            .await;
        self.publish_execution_alert(&context.record.state.hedging.short, &report.second)
            .await;
        let first = leg_tick_result_name(&report.first, long_target != long_actual_quantity);
        let second = leg_tick_result_name(&report.second, short_target != short_actual_quantity);
        if let Some((role, reason)) = [("long", &report.first), ("short", &report.second)]
            .into_iter()
            .find_map(|(role, result)| match result {
                LegExecutionResult::Blocked(
                    reason @ (PlanBlockReason::OpeningQuantityBelowMinimum { .. }
                    | PlanBlockReason::OpeningNotionalBelowMinimum { .. }),
                ) => Some((role, *reason)),
                _ => None,
            })
        {
            return Ok(HedgingTickObservation::OpeningMinimumBlocked { role, reason });
        }
        if leg_result_is_recorded(&report.first) || leg_result_is_recorded(&report.second) {
            Ok(HedgingTickObservation::ExecutionRecorded { first, second })
        } else {
            Ok(HedgingTickObservation::ExecutionResult { first, second })
        }
    }

    async fn publish_execution_alert(&self, leg: &HedgingLeg, result: &LegExecutionResult) {
        let (stage, reason) = match result {
            LegExecutionResult::Blocked(PlanBlockReason::StaleQuote) => {
                (ExchangeAlertStage::Book, "盘口不新鲜".to_owned())
            }
            LegExecutionResult::Blocked(PlanBlockReason::StaleAccount) => (
                ExchangeAlertStage::Prepare,
                "账户状态不新鲜，禁止扩大仓位".to_owned(),
            ),
            LegExecutionResult::PreparationFailed(error) => {
                (ExchangeAlertStage::Prepare, error.to_string())
            }
            LegExecutionResult::SubmitFailed(error) => {
                (ExchangeAlertStage::Place, error.to_string())
            }
            LegExecutionResult::Noop
            | LegExecutionResult::Blocked(_)
            | LegExecutionResult::Submitted(_) => return,
        };
        self.exchange_events
            .publish_alert(leg.clone(), stage, reason)
            .await;
    }
}

pub(super) async fn leg_available_opening_balance(
    accounts: &AccountMirror,
    leg: &HedgingLeg,
    metadata: &InstrumentMetadata,
    ports: &AccountExecutionPorts,
    role: &str,
    price: Decimal,
) -> Option<Decimal> {
    let inventory_sale = role == "short"
        && PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot;
    let asset = if inventory_sale {
        metadata.base_asset.as_str()
    } else {
        metadata
            .settle_asset
            .as_deref()
            .filter(|asset| !asset.is_empty())
            .unwrap_or(metadata.quote_asset.as_str())
    };
    if asset.is_empty() {
        return None;
    }
    // Only the product adapter translates namespaced cash identity; never borrow another
    // wallet's balance as a fallback for a missing asset.
    let asset = ports
        .preparation
        .cash_balance_asset(&leg.instrument, asset)?;
    accounts
        .available_balance(&hedging_account_scope(leg), leg.market_type, asset.as_ref())
        .await
        .and_then(|available| {
            if inventory_sale {
                available.checked_mul(price)
            } else {
                Some(available)
            }
        })
}

const fn leg_execution_result_name(result: &LegExecutionResult) -> &'static str {
    match result {
        LegExecutionResult::Noop => "noop",
        // 具体拦截码进入去重分类、卡片提示与持久日志，不能再折叠成笼统的 blocked。
        LegExecutionResult::Blocked(reason) => reason.code(),
        LegExecutionResult::PreparationFailed(_) => "preparation-failed",
        LegExecutionResult::Submitted(_) => "submitted",
        LegExecutionResult::SubmitFailed(_) => "submit-failed",
    }
}

fn leg_tick_result_name(result: &LegExecutionResult, target_unreached: bool) -> &'static str {
    if target_unreached && matches!(result, LegExecutionResult::Noop) {
        // A lot/minNotional/close-only no-op is not the same as already being at target.
        // This classification is post-execution observation only, never an order decision.
        "plan-noop"
    } else {
        leg_execution_result_name(result)
    }
}

const fn leg_result_is_recorded(result: &LegExecutionResult) -> bool {
    matches!(
        result,
        LegExecutionResult::PreparationFailed(_)
            | LegExecutionResult::Submitted(_)
            | LegExecutionResult::SubmitFailed(_)
    )
}

fn target_action_bbo(quotes: &FreshPairBboSnapshot, opening: bool) -> PairNotionalBbo {
    if opening {
        PairNotionalBbo {
            long_price: quotes.first.ask_price,
            long_size: quotes.first.ask_size,
            short_price: quotes.second.bid_price,
            short_size: quotes.second.bid_size,
        }
    } else {
        PairNotionalBbo {
            long_price: quotes.first.bid_price,
            long_size: quotes.first.bid_size,
            short_price: quotes.second.ask_price,
            short_size: quotes.second.ask_size,
        }
    }
}

fn card_minimum_notional(context: &TargetExecutionContext) -> Decimal {
    context
        .record
        .execution
        .min_order_notional
        .max(context.long_metadata.min_notional.unwrap_or_default())
        .max(context.short_metadata.min_notional.unwrap_or_default())
        .max(
            venue_execution_policy(context.long_metadata.venue)
                .min_opening_notional_floor
                .max(
                    venue_execution_policy(context.short_metadata.venue).min_opening_notional_floor,
                ),
        )
}

fn target_order_market(
    metadata: &InstrumentMetadata,
    price: Decimal,
    opening: bool,
) -> StrategistMarketInput {
    let exempt = !opening
        && arb_domain::arbitern_market_capabilities_for_instrument(metadata)
            .is_some_and(|capability| capability.reduce_exempt_min_notional);
    StrategistMarketInput {
        max_quantity: metadata.max_market_quantity,
        last_price: price,
        lot_size: metadata.quantity_step.unwrap_or(Decimal::ZERO),
        min_quantity: metadata.min_quantity.unwrap_or(Decimal::ZERO),
        min_notional: if exempt {
            Decimal::ZERO
        } else {
            metadata.min_notional.unwrap_or(Decimal::ZERO)
        },
    }
}

pub(super) fn apply_card_reverse_close(
    mut decision: LegPlanDecision,
    hl_close_allow_reverse_position: bool,
    disable_hl_reverse_close: bool,
) -> LegPlanDecision {
    if let LegPlanDecision::Ready(plan) = &mut decision
        && !plan.opening
        && venue_execution_policy(plan.order.venue).close_may_reverse_contract_position
        && PairMarketKind::from_market_type(plan.order.market_type) == PairMarketKind::Contract
        && hl_close_allow_reverse_position
        && !disable_hl_reverse_close
    {
        plan.order.reduce_only = false;
    }
    decision
}

fn gate_stale_account_opening(
    decision: LegPlanDecision,
    ports: &AccountExecutionPorts,
    now_ns: i64,
) -> LegPlanDecision {
    match decision {
        LegPlanDecision::Ready(plan)
            if plan.opening && !ports.allows_opening(now_ns, &plan.order.instrument) =>
        {
            LegPlanDecision::Blocked(PlanBlockReason::StaleAccount)
        }
        decision => decision,
    }
}

/// A cycle is flat only when neither leg can produce a legal close-to-zero order under that
/// product's own quantity, min-notional and reduce capability rules. Opening minima must not end a
/// close phase early because several venues exempt reductions from minNotional.
fn pair_close_is_noop(input: &PairCloseCheck<'_>) -> Result<bool> {
    let long = plan_leg(LegPlanningInput {
        role: HedgingLegRole::Long,
        actual: input.long_actual.clone(),
        target_quantity: Decimal::ZERO,
        max_order_quantity: None,
        slippage_ticks: input.record.execution.long_slippage_ticks,
        quote: ExecutionQuote {
            best_bid: input.quotes.first.bid_price,
            best_ask: input.quotes.first.ask_price,
            observed_at_ns: input.quotes.first.received_at_ns,
            valid_until_ns: input.quotes.first.valid_until_ns,
        },
        metadata: input.long_metadata,
        client_order_id: execution_client_order_id()?,
        close_only: true,
        now_ns: input.now_ns,
    });
    let short = plan_leg(LegPlanningInput {
        role: HedgingLegRole::Short,
        actual: input.short_actual.clone(),
        target_quantity: Decimal::ZERO,
        max_order_quantity: None,
        slippage_ticks: input.record.execution.short_slippage_ticks,
        quote: ExecutionQuote {
            best_bid: input.quotes.second.bid_price,
            best_ask: input.quotes.second.ask_price,
            observed_at_ns: input.quotes.second.received_at_ns,
            valid_until_ns: input.quotes.second.valid_until_ns,
        },
        metadata: input.short_metadata,
        client_order_id: execution_client_order_id()?,
        close_only: true,
        now_ns: input.now_ns,
    });
    Ok(matches!(long, crate::LegPlanDecision::Noop)
        && matches!(short, crate::LegPlanDecision::Noop))
}

fn spread_threshold_parameters(
    hedging: &arb_domain::Hedging,
) -> Option<(Decimal, Decimal, Decimal)> {
    let max_quantity = hedging.params.first().copied().flatten()?;
    let entry_spread_bps = hedging.params.get(1).copied().flatten()?;
    let exit_spread_bps = hedging.params.get(2).copied().flatten()?;
    Some((max_quantity, entry_spread_bps, exit_spread_bps))
}

/// Orders of one leg whose result the venue has not established yet.
#[derive(Clone, Copy, Default)]
pub(super) struct UnresolvedOrders {
    opening: bool,
    closing: bool,
}

#[derive(Clone, Copy)]
enum BatchPermit {
    Signal { forbid_open: bool },
    Forced { closing: [bool; 2] },
}

struct BatchDecision {
    opening: bool,
    position_limit: Decimal,
    reduce_notional: Option<Decimal>,
    band: PriceBand,
    minimum_size: bool,
}

pub(super) const fn leg_role(leg: EpisodeLeg) -> &'static str {
    match leg {
        EpisodeLeg::Long => "long",
        EpisodeLeg::Short => "short",
    }
}

fn shrink_depth(bbo: &mut PairNotionalBbo, leg: EpisodeLeg, minimum: Decimal) {
    match leg {
        EpisodeLeg::Long => bbo.long_size = minimum,
        EpisodeLeg::Short => bbo.short_size = minimum,
    }
}

fn leg_prices(context: &TargetExecutionContext, opening: bool) -> [Decimal; 2] {
    let bbo = target_action_bbo(&context.quotes, opening);
    [bbo.long_price, bbo.short_price]
}

fn reference_price(position: &AccountPosition, bid: Decimal, ask: Decimal) -> Decimal {
    position
        .entry_price
        .filter(|price| *price > Decimal::ZERO)
        .unwrap_or((bid + ask) / Decimal::TWO)
}

fn instrument_market(metadata: &InstrumentMetadata, price: Decimal) -> StrategistMarketInput {
    StrategistMarketInput {
        max_quantity: metadata.max_market_quantity,
        last_price: price,
        lot_size: metadata.quantity_step.unwrap_or_default(),
        min_quantity: metadata.min_quantity.unwrap_or_default(),
        min_notional: metadata.min_notional.unwrap_or_default(),
    }
}

pub(super) fn card_steady_delay_ns(record: &HedgingRecord) -> i64 {
    let hedging = &record.state.hedging;
    let sf_ff_or_ss = !arb_domain::is_ratio_strategy(&hedging.strategy)
        && (PairMarketKind::from_market_type(hedging.short.market_type)
            == PairMarketKind::Contract
            || PairMarketKind::from_market_type(hedging.long.market_type) == PairMarketKind::Spot);
    steady_delay_ns(record.execution.mode, sf_ff_or_ss)
}

fn signal_metrics(
    context: &TargetExecutionContext,
) -> std::result::Result<SignalMetrics, HedgingTickObservation> {
    let hedging = &context.record.state.hedging;
    let (a, b) = (&context.quotes.first, &context.quotes.second);
    if arb_domain::is_ratio_strategy(&hedging.strategy) {
        let config = FuturesRatioConfig::from_params(&hedging.params)
            .ok_or(HedgingTickObservation::StrategyParametersMissing)?;
        let b_unit = context.fx.rate;
        let quotes = futures_ratio_quotes(
            a.bid_price,
            a.ask_price,
            b.bid_price * b_unit,
            b.ask_price * b_unit,
            config.regression_ratio,
        )
        .ok_or(HedgingTickObservation::OrderSizeUnavailable)?;
        return Ok(SignalMetrics {
            ratio: true,
            open: quotes.open_ratio,
            close: quotes.close_ratio,
            entry: config.entry_ratio,
            exit: config.exit_ratio,
            b_unit,
        });
    }
    let (_, entry, exit) = spread_threshold_parameters(hedging)
        .ok_or(HedgingTickObservation::StrategyParametersMissing)?;
    let b_unit = hedging.scale * context.fx.rate;
    let (Some(open), Some(close)) = (
        crate::symmetric_spread_bps(b.bid_price * b_unit, a.ask_price),
        crate::symmetric_spread_bps(b.ask_price * b_unit, a.bid_price),
    ) else {
        return Err(HedgingTickObservation::OrderSizeUnavailable);
    };
    Ok(SignalMetrics {
        ratio: false,
        open,
        close,
        entry,
        exit,
        b_unit,
    })
}

fn rebalance_input(
    context: &TargetExecutionContext,
    mode: CardRebalanceMode,
    exact: bool,
) -> Option<CardRebalanceInput> {
    let hedging = &context.record.state.hedging;
    let a_kind = PairMarketKind::from_market_type(hedging.long.market_type);
    let b_kind = PairMarketKind::from_market_type(hedging.short.market_type);
    let ratio = arb_domain::is_ratio_strategy(&hedging.strategy);
    let pair = match (a_kind, b_kind, ratio) {
        (PairMarketKind::Spot, PairMarketKind::Contract, true) => CardRebalancePair::Sr,
        (PairMarketKind::Contract, PairMarketKind::Contract, true) => CardRebalancePair::Fr,
        (PairMarketKind::Spot, PairMarketKind::Contract, false) => CardRebalancePair::Sf,
        (PairMarketKind::Contract, PairMarketKind::Contract, false) => CardRebalancePair::Ff,
        (PairMarketKind::Contract, PairMarketKind::Spot, false) => CardRebalancePair::Fs,
        _ => CardRebalancePair::Ss,
    };
    let prices = [
        reference_price(
            &context.long_actual,
            context.quotes.first.bid_price,
            context.quotes.first.ask_price,
        ),
        reference_price(
            &context.short_actual,
            context.quotes.second.bid_price,
            context.quotes.second.ask_price,
        ),
    ];
    let metadata = [&context.long_metadata, &context.short_metadata];
    let mut minimum = metadata.map(|m| m.min_quantity.unwrap_or_default());
    if ratio {
        let min_notional = card_minimum_notional(context);
        let max_notional = context
            .record
            .execution
            .max_order_notional
            .max(min_notional);
        for index in 0..2 {
            minimum[index] = RatioQuantityRange::refresh(
                None,
                prices[index],
                instrument_market(metadata[index], prices[index]),
                min_notional,
                max_notional,
            )?
            .minimum;
        }
    }
    let value_ratio = FuturesRatioConfig::from_params(&hedging.params)
        .filter(|_| ratio)
        .map_or(Decimal::ONE, |config| config.position_value_ratio);
    Some(CardRebalanceInput {
        pair,
        mode,
        a_kind,
        b_kind,
        custom_ratio: value_ratio != Decimal::ONE,
        value_ratio,
        scale: hedging.scale,
        quantities: [context.long_actual.quantity, context.short_actual.quantity],
        prices,
        order_prices: leg_prices(context, mode == CardRebalanceMode::Fill),
        max_notional: Some(context.record.execution.max_order_notional),
        minimum,
        step: metadata.map(|m| m.quantity_step.unwrap_or_default()),
        exact,
    })
}

/// The leg and quantity that would even the card, when the venue can execute that order.
fn executable_imbalance(
    context: &TargetExecutionContext,
    mode: CardRebalanceMode,
) -> Option<(EpisodeLeg, Decimal)> {
    let input = rebalance_input(context, mode, true)?;
    // The card's own minimum order size does not decide whether an excess can be sold, and an
    // excess is worth what it cost, not what it trades at.
    let mut planned = CardRebalanceInput {
        minimum: [Decimal::ZERO; 2],
        ..input
    };
    if mode == CardRebalanceMode::Reduce {
        planned.order_prices = input.prices;
    }
    let (leg, mut quantity) = crate::plan_card_rebalance(planned)?;
    let index = leg_index(leg);
    if mode == CardRebalanceMode::Reduce && input.quantities[1 - index].is_zero() {
        quantity = input.quantities[index];
    }
    if arb_domain::is_ratio_strategy(&context.record.state.hedging.strategy) {
        // Ratio legs are matched by cost and rounded to their own lots, so a held pair is only
        // uneven beyond that rounding. A custom ratio corrects itself in whole minimum blocks.
        // With an unknown cost a price move would look like an imbalance.
        let actual = [&context.long_actual, &context.short_actual];
        if actual.iter().all(|leg| !leg.quantity.is_zero()) {
            let unit = if input.custom_ratio {
                input.minimum
            } else {
                input.step
            };
            let noise = (unit[0] * input.prices[0]).max(unit[1] * input.prices[1]);
            if actual.iter().any(|leg| leg.entry_price.is_none())
                || quantity * planned.order_prices[index] <= noise
            {
                return None;
            }
        }
    }
    let metadata = [&context.long_metadata, &context.short_metadata][index];
    let opening = mode == CardRebalanceMode::Fill;
    let minimum = crate::minimum_order_quantity(target_order_market(
        metadata,
        leg_prices(context, opening)[index],
        opening,
    ))?;
    (quantity >= minimum).then_some((leg, quantity))
}

/// Remaining native quantity the operator may add to `leg`. FS's spot leg is bounded by
/// inventory instead of a holding ceiling.
fn rebalance_capacity(
    context: &TargetExecutionContext,
    leg: EpisodeLeg,
) -> std::result::Result<Option<Decimal>, HedgingTickObservation> {
    let hedging = &context.record.state.hedging;
    let a_kind = PairMarketKind::from_market_type(hedging.long.market_type);
    let b_kind = PairMarketKind::from_market_type(hedging.short.market_type);
    let ratio = arb_domain::is_ratio_strategy(&hedging.strategy);
    if leg == EpisodeLeg::Short
        && !ratio
        && a_kind == PairMarketKind::Contract
        && b_kind == PairMarketKind::Spot
    {
        return Ok(None);
    }
    let Some(settings) = context.record.execution.notional else {
        return Err(HedgingTickObservation::NotionalSettingsMissing { stage: "rebalance" });
    };
    let (a, b) = (&context.quotes.first, &context.quotes.second);
    let a_ref = reference_price(&context.long_actual, a.bid_price, a.ask_price);
    let b_ref = reference_price(&context.short_actual, b.bid_price, b.ask_price);
    let (reference, held, unit) = if ratio {
        let value_ratio = FuturesRatioConfig::from_params(&hedging.params)
            .map_or(Decimal::ONE, |config| config.position_value_ratio);
        match leg {
            EpisodeLeg::Long => (
                a_ref / value_ratio.min(Decimal::ONE),
                context.long_actual.quantity,
                Decimal::ONE,
            ),
            EpisodeLeg::Short => (
                b_ref / (Decimal::ONE / value_ratio).min(Decimal::ONE),
                context.short_actual.quantity,
                Decimal::ONE,
            ),
        }
    } else {
        let reference = context
            .long_actual
            .entry_price
            .zip(context.short_actual.entry_price)
            .filter(|(a, b)| *a > Decimal::ZERO && *b > Decimal::ZERO)
            .map_or_else(
                || {
                    if a_kind == PairMarketKind::Spot {
                        (a.bid_price + a.ask_price) / Decimal::TWO
                    } else {
                        (b.bid_price + b.ask_price) * hedging.scale / Decimal::TWO
                    }
                },
                |(a, b)| (a + b * hedging.scale) / Decimal::TWO,
            );
        match leg {
            EpisodeLeg::Long => (reference, context.long_actual.quantity, Decimal::ONE),
            EpisodeLeg::Short => (
                reference,
                context.short_actual.quantity / hedging.scale,
                hedging.scale,
            ),
        }
    };
    Ok(Some(
        crate::card_opening_capacity(settings.max_position_notional, reference, held) * unit,
    ))
}

pub(super) fn plan_order_legs(
    context: &TargetExecutionContext,
    legs: LegTargets,
) -> Result<(LegPlanDecision, LegPlanDecision)> {
    let execution = &context.record.execution;
    let plan = |index: usize, room: Decimal| -> Result<LegPlanDecision> {
        let (actual, quote, metadata, ports, role) = if index == 0 {
            (
                &context.long_actual,
                context.quotes.first,
                &context.long_metadata,
                &context.long_ports,
                HedgingLegRole::Long,
            )
        } else {
            (
                &context.short_actual,
                context.quotes.second,
                &context.short_metadata,
                &context.short_ports,
                HedgingLegRole::Short,
            )
        };
        let role = match execution.card_options.transfer {
            Some(arb_domain::CardTransferMode::ShortAToB) => HedgingLegRole::Short,
            Some(arb_domain::CardTransferMode::LongBToA) => HedgingLegRole::Long,
            None => role,
        };
        let mut decision = gate_stale_account_opening(
            plan_leg(LegPlanningInput {
                role,
                actual: actual.clone(),
                target_quantity: legs.target[index],
                max_order_quantity: Some(legs.limit[index]),
                slippage_ticks: 0,
                quote: ExecutionQuote {
                    best_bid: quote.bid_price,
                    best_ask: quote.ask_price,
                    observed_at_ns: quote.received_at_ns,
                    valid_until_ns: quote.valid_until_ns,
                },
                metadata,
                client_order_id: execution_client_order_id()?,
                close_only: legs.close_only,
                now_ns: context.now_ns,
            }),
            ports,
            context.now_ns,
        );
        if let LegPlanDecision::Ready(plan) = &mut decision
            && let Some(tick) = metadata.price_tick
        {
            let best = match plan.order.side {
                OrderSide::Buy => quote.ask_price,
                OrderSide::Sell => quote.bid_price,
            };
            plan.order.limit_price = PriceBand::limit(room, plan.order.side, best, tick);
        }
        if legs.market {
            let best = match &decision {
                LegPlanDecision::Ready(plan) if plan.order.side == OrderSide::Buy => {
                    quote.ask_price
                }
                _ => quote.bid_price,
            };
            decision = decision.into_card_market(best, role);
        }
        Ok(apply_card_reverse_close(
            decision,
            context.hl_close_allow_reverse_position,
            execution.card_options.disable_hl_reverse_close,
        ))
    };
    Ok((plan(0, legs.band.long)?, plan(1, legs.band.short)?))
}

// execution-contract: hot-path-end
