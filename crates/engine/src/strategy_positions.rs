//! 按原始订单身份归属的卡片仓位内存投影。
//!
//! 发单前接收不可变归属，累计 ACK/订单量与幂等成交共用一个数量口径；输出卡片数量、开仓均价
//! 和 Astro 数量、收益摘要；明确的强平/ADL 分配只投影真实成交。账户快照不覆盖分账。
//! 后台写入暂存事实并持久分配真实资金费，启动回放；执行相关方法仅访问内存。
//! 本模块不查询账户、不下单，也不决定策略信号或补偿数量。

use arb_domain::{
    AccountFact, AccountPosition, AccountScope, EpisodeLeg, ExchangeAcknowledgementFact,
    HedgingLeg, LedgerEvent, LedgerFact, MarketType, OrderAcknowledgement, OrderIntentFact,
    OrderOwnership, OrderSide, OrderStateFact, PositionKey, PositionSide, TradeFill,
};
use rust_decimal::Decimal;
use sha2::Digest;
use std::collections::{HashMap, HashSet, VecDeque};
use tokio::sync::{Mutex, RwLock};

type OrderKey = (AccountScope, MarketType, String, String);
type HoldingKey = (String, HedgingLeg, EpisodeLeg);
type PositionRateKey = (String, HedgingLeg, HedgingLeg);

struct OwnedOrder {
    intent: OrderIntentFact,
    external: bool,
    timestamp_ns: i64,
    cumulative: Decimal,
    terminal: bool,
    average: Option<Decimal>,
    fills: HashMap<String, TradeFill>,
}

#[derive(Default)]
struct State {
    forced_fills: HashMap<OrderKey, arb_domain::ForcedFillAllocationFact>,
    orders: HashMap<OrderKey, OwnedOrder>,
    venue_ids: HashMap<OrderKey, OrderKey>,
    holdings: HashMap<HoldingKey, (Decimal, Option<Decimal>, i64)>,
    position_rates: HashMap<PositionRateKey, Decimal>,
    reset_cutoffs: HashMap<HoldingKey, i64>,
    retired_orders: HashMap<HoldingKey, i64>,
    reset_seeds: HashMap<HoldingKey, (Decimal, Option<Decimal>)>,
    pending_profits: VecDeque<arb_domain::AstroProfit>,
    fee_quotes: HashMap<OrderKey, Decimal>,
    open_times: HashMap<String, i64>,
    profit_due: HashMap<String, (i64, OrderOwnership)>,
    pending: VecDeque<LedgerEvent>,
    sequence: u64,
    account_history: HashMap<PositionKey, Vec<AccountPosition>>,
    funding_allocations: HashMap<OrderKey, arb_domain::FundingAllocationFact>,
    unmatched_fills: HashMap<OrderKey, HashMap<String, TradeFill>>,
    ready_fills: VecDeque<TradeFill>,
}

#[derive(Default)]
pub struct StrategyPositions {
    state: RwLock<State>,
    pub(crate) funding_lock: Mutex<()>,
}

fn key(account: &AccountScope, market: MarketType, instrument: &str, id: &str) -> OrderKey {
    (account.clone(), market, instrument.into(), id.into())
}

fn holding(owner: &OrderOwnership) -> HoldingKey {
    (
        owner.hedging.clone(),
        match owner.leg {
            EpisodeLeg::Long => owner.long.clone(),
            EpisodeLeg::Short => owner.short.clone(),
        },
        owner.leg,
    )
}

impl StrategyPositions {
    /// Freeze attribution of an external LIQ/ADL fill without inventing a submitted order.
    /// The original fill and this allocation are independently auditable, and replay is idempotent.
    pub async fn allocate_forced_fill(
        &self,
        allocation: arb_domain::ForcedFillAllocationFact,
    ) -> bool {
        let mut state = self.state.write().await;
        let now_ns = allocation.fill.timestamp_ns;
        let fact = LedgerFact::ForcedFillAllocation(allocation);
        if !(LedgerEvent {
            event_id: "forced-validation".into(),
            occurred_at_ns: now_ns,
            recorded_at_ns: now_ns,
            source: "forced-close".into(),
            fact: fact.clone(),
        })
        .is_valid()
        {
            return false;
        }
        if !apply(&mut state, &fact, now_ns) {
            return false;
        }
        enqueue(&mut state, fact, now_ns);
        true
    }

    pub async fn has_forced_fill(&self, fill: &TradeFill) -> bool {
        self.state.read().await.forced_fills.contains_key(&key(
            &fill.account,
            fill.market_type,
            &fill.instrument,
            &fill.fill_id,
        ))
    }

    pub async fn forced_allocations(&self) -> Vec<arb_domain::ForcedFillAllocationFact> {
        self.state
            .read()
            .await
            .forced_fills
            .values()
            .cloned()
            .collect()
    }

    /// One delayed Astro bookkeeping callback, independent of account convergence and Episode.
    /// A newer opening within 2.5 seconds cancels this callback, as in calculateAndRecordProfit.
    /// Explicit closes retain ownership until the caller confirms no residual or pending order.
    pub async fn settle_astro_cards(
        &self,
        now_ns: i64,
        closing_cards: &HashSet<String>,
    ) -> Vec<String> {
        let mut state = self.state.write().await;
        let due: Vec<_> = state
            .profit_due
            .iter()
            .filter(|(_, (due, _))| *due <= now_ns)
            .map(|(id, (_, owner))| (id.clone(), owner.clone()))
            .collect();
        let mut reset = Vec::new();
        for (id, owner) in due {
            if closing_cards.contains(&id) {
                continue;
            }
            if state
                .open_times
                .get(&id)
                .is_some_and(|open| now_ns.saturating_sub(*open) < 2_500_000_000)
            {
                state.profit_due.remove(&id);
                continue;
            }
            // Keep the delayed callback alive until all authoritative prices and fees arrive.
            // A normal reset would advance reset_cutoffs and make those late facts invisible.
            let Some(profit) = card_profit(&state, &id, [&owner.long, &owner.short], now_ns) else {
                clear_card_memory(&mut state, &id, [&owner.long, &owner.short], now_ns);
                continue;
            };
            state.profit_due.remove(&id);
            state.pending_profits.push_back(profit);
            reset_card(
                &mut state,
                &id,
                [&owner.long, &owner.short],
                [(Decimal::ZERO, None); 2],
                now_ns,
                false,
            );
            reset.push(id);
        }
        reset
    }

    /// End a verified manual liquidation without fabricating order terminal states.
    /// Manual close protects the card from the delayed settlement, so record its card profit
    /// here before the immutable reset, which also keeps old recovery identities from returning.
    pub async fn finish_liquidation(&self, h: &arb_domain::Hedging, now_ns: i64) {
        let mut state = self.state.write().await;
        state.profit_due.remove(&h.id);
        if let Some(profit) = card_profit(&state, &h.id, [&h.long, &h.short], now_ns) {
            state.pending_profits.push_back(profit);
        }
        reset_card(
            &mut state,
            &h.id,
            [&h.long, &h.short],
            [(Decimal::ZERO, None); 2],
            now_ns,
            true,
        );
    }

    /// Manual bookkeeping correction: emitted facts are resets, never fabricated exchange fills.
    pub async fn reset_card(
        &self,
        hedging: &arb_domain::Hedging,
        values: [(Decimal, Option<Decimal>); 2],
        now_ns: i64,
    ) {
        let mut state = self.state.write().await;
        reset_card(
            &mut state,
            &hedging.id,
            [&hedging.long, &hedging.short],
            values,
            now_ns,
            false,
        );
        if values.iter().any(|(quantity, _)| *quantity > Decimal::ZERO) {
            state.open_times.insert(hedging.id.clone(), now_ns);
        }
        if values[0].0 > Decimal::ZERO && values[1].0 > Decimal::ZERO {
            state.position_rates.insert(
                (
                    hedging.id.clone(),
                    hedging.long.clone(),
                    hedging.short.clone(),
                ),
                values[0].0 / values[1].0,
            );
        }
    }

    /// Explicit force-calc still respects the source's 2.5-second post-open guard.
    pub async fn force_settle_card(&self, hedging: &arb_domain::Hedging, now_ns: i64) -> bool {
        let mut state = self.state.write().await;
        if state
            .open_times
            .get(&hedging.id)
            .is_some_and(|last| now_ns.saturating_sub(*last) < 2_500_000_000)
        {
            return false;
        }
        if let Some(profit) =
            card_profit(&state, &hedging.id, [&hedging.long, &hedging.short], now_ns)
        {
            state.pending_profits.push_back(profit);
        }
        reset_card(
            &mut state,
            &hedging.id,
            [&hedging.long, &hedging.short],
            [(Decimal::ZERO, None); 2],
            now_ns,
            false,
        );
        true
    }

    /// Returns the Astro card's cumulative opening/closing averages and display profit.
    ///
    /// This is a read-only projection of attributed order facts. Transfers never contribute to
    /// `realized_profit`; incomplete prices or fees leave that field unknown instead of inventing
    /// a zero. The caller owns persistence and presentation of the returned value.
    pub async fn astro_card_profit_summary(
        &self,
        hedging: &arb_domain::Hedging,
    ) -> arb_domain::AstroCardProfitSummary {
        let state = self.state.read().await;
        card_profit_summary(&state, &hedging.id, [&hedging.long, &hedging.short])
    }

    /// Reuse the shared execution-fee conversion used by the audit Episode projection.
    pub async fn record_fill_fee(&self, fill: &TradeFill, fee_quote: Option<Decimal>) {
        if let Some(fee) = fee_quote {
            self.state
                .write()
                .await
                .fee_quotes
                .entry(key(
                    &fill.account,
                    fill.market_type,
                    &fill.instrument,
                    &fill.fill_id,
                ))
                .or_insert(fee);
        }
    }

    pub async fn pending_profits(&self) -> Vec<arb_domain::AstroProfit> {
        self.state
            .read()
            .await
            .pending_profits
            .iter()
            .cloned()
            .collect()
    }

    pub async fn profits_persisted(&self, count: usize) {
        let mut state = self.state.write().await;
        let count = count.min(state.pending_profits.len());
        state.pending_profits.drain(..count);
    }

    pub async fn attributed_fills(&self) -> Vec<TradeFill> {
        let mut fills: Vec<_> = self
            .state
            .read()
            .await
            .orders
            .values()
            .filter(|order| !order.external)
            .flat_map(|order| order.fills.values().cloned())
            .collect();
        fills.sort_by(|a, b| (a.timestamp_ns, &a.fill_id).cmp(&(b.timestamp_ns, &b.fill_id)));
        fills
    }

    pub async fn missing_fill_windows(&self) -> Vec<(HedgingLeg, i64)> {
        let state = self.state.read().await;
        let mut scopes: HashMap<HedgingLeg, i64> = HashMap::new();
        for order in state.orders.values().filter(|order| {
            (!order.terminal && !order_retired(&state, order))
                || order.cumulative
                    > order
                        .fills
                        .values()
                        .map(|fill| fill.signed_quantity.abs())
                        .sum()
        }) {
            let leg = HedgingLeg {
                venue: order.intent.account.venue,
                market_type: order.intent.market_type,
                instrument: order.intent.instrument.clone(),
                account_id: order.intent.account.account_id.clone(),
            };
            scopes
                .entry(leg)
                .and_modify(|start| *start = (*start).min(order.timestamp_ns))
                .or_insert(order.timestamp_ns);
        }
        scopes
            .into_iter()
            .map(|(leg, start)| (leg, start.saturating_sub(5_000_000_000)))
            .collect()
    }
    pub async fn unresolved_orders(
        &self,
    ) -> Vec<(AccountScope, arb_domain::SubmitOrder, Option<String>)> {
        let state = self.state.read().await;
        state
            .orders
            .iter()
            .filter(|(_, order)| !order.terminal && !order_retired(&state, order))
            .map(|(order_key, order)| {
                let intent = &order.intent;
                let venue_id = state
                    .venue_ids
                    .iter()
                    .find(|(_, client_key)| *client_key == order_key)
                    .map(|(venue_key, _)| venue_key.3.clone());
                (
                    intent.account.clone(),
                    arb_domain::SubmitOrder {
                        order_type: intent.order_type,
                        quote_quantity: intent.quote_quantity,
                        venue: intent.account.venue,
                        market_type: intent.market_type,
                        instrument: intent.instrument.clone(),
                        side: intent.side,
                        position_side: intent.position_side,
                        quantity: intent.quantity,
                        limit_price: intent.limit_price,
                        time_in_force: intent.time_in_force,
                        reduce_only: intent.reduce_only,
                        client_order_id: intent.client_order_id.clone(),
                    },
                    venue_id,
                )
            })
            .collect()
    }
    /// Background-only allocation revisions. Late attribution appends a new complete share set.
    /// The mutex serializes private/history consumers;
    /// there is no database access in registration, execution confirmation or position reads.
    ///
    /// # Errors
    /// Returns a ledger error if loading or persisting the immutable allocation fails.
    pub async fn allocate_funding(
        &self,
        ledger: &crate::LedgerService,
        payment: &arb_domain::FundingPayment,
        now_ns: i64,
    ) -> Result<Option<arb_domain::FundingAllocationFact>, crate::LedgerServiceError> {
        let _guard = self.funding_lock.lock().await;
        let mut previous = self.funding_allocation(payment).await;
        if previous.is_none() {
            let mut cursor = None;
            loop {
                let events = ledger
                    .replay(&arb_ports::LedgerReplayQuery {
                        account: payment.account.clone(),
                        window: arb_domain::HistoryWindow {
                            start_ns: payment.timestamp_ns,
                            end_ns: payment.timestamp_ns.saturating_add(1),
                        },
                        kinds: vec![arb_domain::LedgerFactKind::FundingAllocation],
                        after_sequence: cursor,
                        limit: 1000,
                    })
                    .await?;
                if events.is_empty() {
                    break;
                }
                for event in &events {
                    if let LedgerFact::FundingAllocation(allocation) = &event.event.fact
                        && allocation.payment.market_type == payment.market_type
                        && allocation.payment.instrument == payment.instrument
                        && allocation.payment.payment_id == payment.payment_id
                    {
                        self.replay(&event.event).await;
                    }
                }
                cursor = events.last().map(|event| event.sequence);
            }
            previous = self.funding_allocation(payment).await;
        }
        let Some(mut allocation) = self.propose_funding_allocation(payment).await else {
            return Ok(previous);
        };
        if let Some(previous) = previous {
            // Arrival source does not change a bill. Preserve the original immutable payment;
            // only its derived ownership shares are revised when more facts become available.
            allocation.payment = previous.payment.clone();
            allocation.revision = previous.revision;
            for share in &previous.shares {
                if !allocation
                    .shares
                    .iter()
                    .any(|next| next.hedging == share.hedging && next.leg == share.leg)
                {
                    allocation.shares.push(arb_domain::FundingShare {
                        amount: Decimal::ZERO,
                        ..share.clone()
                    });
                }
            }
            allocation.shares.sort_by(|a, b| a.hedging.cmp(&b.hedging));
            if allocation == previous {
                return Ok(Some(previous));
            }
            allocation.revision = previous.revision.checked_add(1).ok_or_else(|| {
                crate::LedgerServiceError::InvalidFact(
                    "funding allocation revision overflow".into(),
                )
            })?;
        }
        let identity = format!(
            "{:?}:{}:{}:{}",
            payment.account,
            payment.market_type.as_str(),
            payment.instrument,
            payment.payment_id
        );
        let original_id = format!("funding-allocation:{:x}", sha2::Sha256::digest(identity));
        let event = LedgerEvent {
            event_id: if allocation.revision == 0 {
                original_id
            } else {
                format!("{original_id}:revision:{}", allocation.revision)
            },
            occurred_at_ns: payment.timestamp_ns,
            recorded_at_ns: now_ns,
            source: "strategy-funding-allocation".into(),
            fact: LedgerFact::FundingAllocation(allocation.clone()),
        };
        ledger.record(event.clone()).await?;
        self.replay(&event).await;
        Ok(Some(allocation))
    }
    /// Keep quantity-change checkpoints for bill-time reconciliation, without copying wallet totals
    /// into card holdings. Repeated risk/price-only updates need no new immutable quantity fact.
    pub async fn observe_position(&self, position: &AccountPosition) {
        let mut state = self.state.write().await;
        if state
            .account_history
            .get(&position.key)
            .and_then(|history| history.last())
            .is_some_and(|last| {
                last.quantity == position.quantity && last.net_side == position.net_side
            })
        {
            return;
        }
        let fact = LedgerFact::PositionSnapshot(position.clone());
        if apply(&mut state, &fact, position.observed_at_ns) {
            enqueue(&mut state, fact, position.observed_at_ns);
        }
    }

    pub async fn funding_allocation(
        &self,
        payment: &arb_domain::FundingPayment,
    ) -> Option<arb_domain::FundingAllocationFact> {
        self.state
            .read()
            .await
            .funding_allocations
            .get(&key(
                &payment.account,
                payment.market_type,
                &payment.instrument,
                &payment.payment_id,
            ))
            .cloned()
    }

    /// Saved payments for background repair, including bills from already closed episodes.
    pub async fn allocated_funding_payments(&self) -> Vec<arb_domain::FundingPayment> {
        self.state
            .read()
            .await
            .funding_allocations
            .values()
            .map(|allocation| allocation.payment.clone())
            .collect()
    }

    /// Native bills have no portable hedge-side field. Allocate only a single known direction;
    /// mixed directions or an unexplained deficit remain unallocated, never guessed.
    #[allow(clippy::too_many_lines)] // Keep bill-time account, ownership and conservation checks together.
    pub async fn propose_funding_allocation(
        &self,
        payment: &arb_domain::FundingPayment,
    ) -> Option<arb_domain::FundingAllocationFact> {
        let state = self.state.read().await;
        let account_positions: Vec<_> = state
            .account_history
            .iter()
            .filter(|(key, _)| {
                key.account == payment.account
                    && key.market_type == payment.market_type
                    && key.instrument == payment.instrument
            })
            .filter_map(|(_, history)| {
                history
                    .iter()
                    .rev()
                    .find(|position| position.observed_at_ns <= payment.timestamp_ns)
            })
            .filter(|position| !position.quantity.is_zero())
            .collect();
        // Do not allocate a bill while known executions are still awaiting raw trade history.
        if state.orders.values().any(|order| {
            order.intent.account == payment.account
                && order.intent.market_type == payment.market_type
                && order.intent.instrument == payment.instrument
                && order.timestamp_ns <= payment.timestamp_ns
                && (if order.terminal {
                    order.cumulative
                } else {
                    order.intent.quantity
                }) > order
                    .fills
                    .values()
                    .map(|fill| fill.signed_quantity.abs())
                    .sum()
        }) {
            return None;
        }
        let first = *account_positions.first()?;
        let direction = position_direction(first)?;
        if account_positions
            .iter()
            .any(|position| position_direction(position) != Some(direction))
        {
            return None;
        }
        let account_quantity: Decimal = account_positions
            .iter()
            .map(|position| position.quantity)
            .sum();
        let side = if direction == OrderSide::Buy {
            EpisodeLeg::Long
        } else {
            EpisodeLeg::Short
        };
        let mut weights: HashMap<(String, EpisodeLeg), Decimal> = HashMap::new();
        for order in state.orders.values().filter(|order| {
            order.intent.account == payment.account
                && order.intent.market_type == payment.market_type
                && order.intent.instrument == payment.instrument
        }) {
            let owner = order.intent.ownership.as_ref()?;
            for fill in order
                .fills
                .values()
                .filter(|fill| fill.timestamp_ns <= payment.timestamp_ns)
            {
                *weights
                    .entry((owner.hedging.clone(), owner.leg))
                    .or_default() += fill.signed_quantity;
            }
        }
        weights.retain(|_, quantity| !quantity.is_zero());
        if weights.iter().any(|((_, leg), quantity)| {
            *leg != side || quantity.is_sign_positive() != (side == EpisodeLeg::Long)
        }) {
            return None;
        }
        let allocated: Decimal = weights.values().map(Decimal::abs).sum();
        if allocated > account_quantity || account_quantity <= Decimal::ZERO {
            return None;
        }
        let mut weights: Vec<_> = weights.into_iter().collect();
        weights.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        let mut remainder = payment.amount;
        let count = weights.len();
        let shares = weights
            .into_iter()
            .enumerate()
            .map(|(index, ((hedging, leg), quantity))| {
                let amount = if index + 1 == count && allocated == account_quantity {
                    remainder
                } else {
                    payment.amount * quantity.abs() / account_quantity
                };
                remainder -= amount;
                arb_domain::FundingShare {
                    hedging,
                    leg,
                    amount,
                }
            })
            .collect();
        Some(arb_domain::FundingAllocationFact {
            revision: 0,
            payment: payment.clone(),
            shares,
            unallocated_amount: remainder,
        })
    }
    /// Only memory is touched here; the account fact consumer owns persistence.
    pub async fn register(&self, intent: OrderIntentFact, now_ns: i64) {
        if intent.ownership.is_none() {
            return;
        }
        let mut state = self.state.write().await;
        let order_key = key(
            &intent.account,
            intent.market_type,
            &intent.instrument,
            intent.client_order_id.as_str(),
        );
        if state.orders.contains_key(&order_key) {
            return;
        }
        enqueue(&mut state, LedgerFact::OrderIntent(intent.clone()), now_ns);
        state.orders.insert(
            order_key,
            OwnedOrder {
                external: false,
                intent,
                timestamp_ns: now_ns,
                cumulative: Decimal::ZERO,
                terminal: false,
                average: None,
                fills: HashMap::new(),
            },
        );
    }

    pub async fn acknowledge(
        &self,
        account: &AccountScope,
        ack: &OrderAcknowledgement,
        now_ns: i64,
    ) {
        let mut state = self.state.write().await;
        let fact = LedgerFact::ExchangeAcknowledgement(ExchangeAcknowledgementFact {
            account: account.clone(),
            acknowledgement: ack.clone(),
        });
        if apply(&mut state, &fact, now_ns) {
            enqueue(&mut state, fact, now_ns);
        }
    }

    pub async fn confirm(&self, order: OrderStateFact, now_ns: i64) {
        let mut state = self.state.write().await;
        let fact = LedgerFact::OrderState(order);
        if apply(&mut state, &fact, now_ns) {
            enqueue(&mut state, fact, now_ns);
        }
    }

    pub async fn observe(&self, fact: &AccountFact) {
        let mut state = self.state.write().await;
        match fact {
            AccountFact::Fill(fill) => {
                apply(
                    &mut state,
                    &LedgerFact::Fill(fill.clone()),
                    fill.timestamp_ns,
                );
            }
            AccountFact::Order(order) => {
                apply(
                    &mut state,
                    &LedgerFact::OrderState(OrderStateFact::from_account_update(order.clone())),
                    order.observed_at_ns,
                );
            }
            AccountFact::Funding(_) => {}
        }
    }

    pub async fn replay(&self, event: &LedgerEvent) {
        apply(
            &mut *self.state.write().await,
            &event.fact,
            event.occurred_at_ns,
        );
    }

    pub async fn pending_events(&self) -> Vec<LedgerEvent> {
        self.state.read().await.pending.iter().cloned().collect()
    }

    pub async fn persisted(&self, count: usize) {
        self.state.write().await.pending.drain(..count);
    }

    pub async fn fill_owner(&self, fill: &TradeFill) -> Option<OrderOwnership> {
        let state = self.state.read().await;
        let order_key = resolve(
            &state,
            &fill.account,
            fill.market_type,
            &fill.instrument,
            fill.client_order_id.as_deref(),
            Some(&fill.venue_order_id),
        )?;
        state.orders.get(&order_key)?.intent.ownership.clone()
    }

    pub async fn order_strategy_id(
        &self,
        account: &AccountScope,
        order: &arb_domain::SubmitOrder,
    ) -> Option<String> {
        self.state
            .read()
            .await
            .orders
            .get(&key(
                account,
                order.market_type,
                &order.instrument,
                order.client_order_id.as_str(),
            ))?
            .intent
            .strategy_id
            .clone()
    }

    pub async fn order_owner(
        &self,
        account: &AccountScope,
        order: &arb_domain::SubmitOrder,
    ) -> Option<OrderOwnership> {
        self.state
            .read()
            .await
            .orders
            .get(&key(
                account,
                order.market_type,
                &order.instrument,
                order.client_order_id.as_str(),
            ))?
            .intent
            .ownership
            .clone()
    }

    pub async fn ready_fills(&self) -> Vec<TradeFill> {
        self.state
            .read()
            .await
            .ready_fills
            .iter()
            .cloned()
            .collect()
    }

    pub async fn projected_fills(&self, count: usize) {
        self.state.write().await.ready_fills.drain(..count);
    }

    pub async fn allocated_quantity(&self, leg: &HedgingLeg, side: EpisodeLeg) -> Decimal {
        self.state
            .read()
            .await
            .holdings
            .iter()
            .filter(|((_, stored_leg, stored_side), _)| stored_leg == leg && *stored_side == side)
            .map(|(_, (quantity, _, _))| match side {
                EpisodeLeg::Long => *quantity,
                EpisodeLeg::Short => -*quantity,
            })
            .sum()
    }

    /// Returns Astro's last opening-derived long/short quantity ratio for this card.
    pub async fn position_rate(
        &self,
        id: &str,
        long: &HedgingLeg,
        short: &HedgingLeg,
    ) -> Option<Decimal> {
        self.state
            .read()
            .await
            .position_rates
            .get(&(id.into(), long.clone(), short.clone()))
            .copied()
    }

    pub async fn restore_position_rate(
        &self,
        id: &str,
        long: &HedgingLeg,
        short: &HedgingLeg,
        rate: Decimal,
    ) {
        if rate > Decimal::ZERO {
            self.state
                .write()
                .await
                .position_rates
                .insert((id.into(), long.clone(), short.clone()), rate);
        }
    }

    pub async fn has_orders(&self, id: &str) -> bool {
        self.state.read().await.orders.values().any(|order| {
            order
                .intent
                .ownership
                .as_ref()
                .is_some_and(|owner| owner.hedging == id)
        })
    }

    /// A synchronized account with no attributed fills owns zero, regardless of its total position.
    pub async fn position(&self, id: &str, leg: &HedgingLeg, side: EpisodeLeg) -> AccountPosition {
        let state = self.state.read().await;
        let (signed, entry_price, timestamp) = state
            .holdings
            .get(&(id.into(), leg.clone(), side))
            .copied()
            .unwrap_or((Decimal::ZERO, Some(Decimal::ZERO), 0));
        let quantity = match side {
            EpisodeLeg::Long => signed,
            EpisodeLeg::Short => -signed,
        }
        .max(Decimal::ZERO);
        AccountPosition {
            key: PositionKey {
                account: AccountScope {
                    venue: leg.venue,
                    account_id: leg.account_id.clone(),
                },
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                side: match side {
                    EpisodeLeg::Long => PositionSide::Long,
                    EpisodeLeg::Short => PositionSide::Short,
                },
            },
            quantity,
            net_side: None,
            entry_price: if signed.is_zero() { None } else { entry_price },
            liquidation_price: None,
            leverage: None,
            risk_metrics: Vec::new(),
            source_version: None,
            observed_at_ns: timestamp,
            source: "strategy-order-ledger".into(),
        }
    }
}

fn order_retired(state: &State, order: &OwnedOrder) -> bool {
    let Some(owner) = &order.intent.ownership else {
        return false;
    };
    let leg = if owner.leg == EpisodeLeg::Long {
        &owner.long
    } else {
        &owner.short
    };
    state
        .retired_orders
        .get(&(owner.hedging.clone(), leg.clone(), owner.leg))
        .is_some_and(|cutoff| order.timestamp_ns <= *cutoff)
}

fn reset_card(
    state: &mut State,
    id: &str,
    legs: [&HedgingLeg; 2],
    values: [(Decimal, Option<Decimal>); 2],
    now_ns: i64,
    retire_orders: bool,
) {
    for ((leg, side), (quantity, price)) in legs
        .into_iter()
        .zip([EpisodeLeg::Long, EpisodeLeg::Short])
        .zip(values)
    {
        let fact = LedgerFact::StrategyPositionReset(arb_domain::StrategyPositionResetFact {
            retire_orders,
            account: AccountScope {
                venue: leg.venue,
                account_id: leg.account_id.clone(),
            },
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            hedging: id.into(),
            leg: side,
            quantity,
            price,
        });
        apply(state, &fact, now_ns);
        enqueue(state, fact, now_ns);
    }
}

fn clear_card_memory(state: &mut State, id: &str, legs: [&HedgingLeg; 2], now_ns: i64) {
    for (leg, side) in legs.into_iter().zip([EpisodeLeg::Long, EpisodeLeg::Short]) {
        state.holdings.insert(
            (id.into(), leg.clone(), side),
            (Decimal::ZERO, None, now_ns),
        );
    }
}

#[derive(Clone, Copy, Default)]
struct CardLegAccounting {
    ordered_open_quantity: Decimal,
    open_quantity: Decimal,
    open_notional: Decimal,
    close_quantity: Decimal,
    close_notional: Decimal,
    open_price_known: bool,
    close_price_known: bool,
}

#[derive(Default)]
struct CardAccounting {
    legs: [CardLegAccounting; 2],
    all_fees: Option<Decimal>,
    close_fees: Option<Decimal>,
    first_opening_ns: Option<i64>,
    strategy_id: Option<String>,
    has_transfer: bool,
}

/// Rebuilds the card's cumulative averages and fee conversions from the same order facts used by
/// final settlement. This keeps display statistics and persisted profit on one accounting source.
fn card_accounting(state: &State, id: &str, legs: [&HedgingLeg; 2]) -> CardAccounting {
    let mut accounting = CardAccounting {
        all_fees: Some(Decimal::ZERO),
        close_fees: Some(Decimal::ZERO),
        ..CardAccounting::default()
    };
    for (index, (leg, side)) in legs
        .into_iter()
        .zip([EpisodeLeg::Long, EpisodeLeg::Short])
        .enumerate()
    {
        let holding_key = (id.to_owned(), leg.clone(), side);
        let (seed, seed_price) = state
            .reset_seeds
            .get(&holding_key)
            .copied()
            .unwrap_or_default();
        let leg_accounting = &mut accounting.legs[index];
        leg_accounting.ordered_open_quantity = seed;
        leg_accounting.open_quantity = seed;
        leg_accounting.open_notional = seed * seed_price.unwrap_or_default();
        leg_accounting.open_price_known = seed.is_zero() || seed_price.is_some();
        leg_accounting.close_price_known = true;

        for order in state.orders.values().filter(|order| {
            order
                .intent
                .ownership
                .as_ref()
                .is_some_and(|owner| holding(owner) == holding_key)
                && state
                    .reset_cutoffs
                    .get(&holding_key)
                    .is_none_or(|cutoff| order.timestamp_ns > *cutoff)
        }) {
            let Some(owner) = order.intent.ownership.as_ref() else {
                continue;
            };
            if owner.transfer.is_some() {
                accounting.has_transfer = true;
                continue;
            }
            if accounting.strategy_id.is_none() {
                accounting.strategy_id.clone_from(&order.intent.strategy_id);
            }
            let (quantity, price) = filled_amount(order);
            if owner.opening {
                // Astro aMaxPos/bMaxPos sum opening rows without a status filter. Keep this
                // display total separate from confirmed quantities used by averages and PnL.
                accounting.legs[index].ordered_open_quantity += if order.terminal {
                    quantity
                } else {
                    order.intent.quantity
                };
            }
            if owner.opening && order.terminal && quantity > Decimal::ZERO {
                accounting.first_opening_ns = Some(
                    accounting
                        .first_opening_ns
                        .map_or(order.timestamp_ns, |value| value.min(order.timestamp_ns)),
                );
            }
            if quantity.is_zero() {
                continue;
            }
            let target = &mut accounting.legs[index];
            if owner.opening {
                target.open_quantity += quantity;
                if let Some(price) = price {
                    target.open_notional += quantity * price;
                } else {
                    target.open_price_known = false;
                }
            } else {
                target.close_quantity += quantity;
                if let Some(price) = price {
                    target.close_notional += quantity * price;
                } else {
                    target.close_price_known = false;
                }
            }
            for fill in order.fills.values() {
                let Some(fee) = fill.fee else {
                    continue;
                };
                let converted = convert_fill_fee(state, owner, fill).and_then(|value| {
                    // Preserve the historical rule: an unknown nonzero fee blocks final profit.
                    (!value.is_zero() || fee.is_zero()).then_some(value)
                });
                accounting.all_fees = accounting.all_fees.zip(converted).map(|(a, b)| a + b);
                if !owner.opening {
                    accounting.close_fees =
                        accounting.close_fees.zip(converted).map(|(a, b)| a + b);
                }
            }
        }
    }
    accounting
}

fn convert_fill_fee(state: &State, owner: &OrderOwnership, fill: &TradeFill) -> Option<Decimal> {
    let fee = fill.fee?;
    // Native adapters report signed cash flows. Base fees use their fill price; stable quote fees
    // are already quote amounts.
    if let Some(quote) = state.fee_quotes.get(&key(
        &fill.account,
        fill.market_type,
        &fill.instrument,
        &fill.fill_id,
    )) {
        let allocation = state.forced_fills.get(&key(
            &fill.account,
            fill.market_type,
            &fill.instrument,
            &fill.fill_id,
        ));
        Some(allocation.map_or(*quote, |allocation| {
            *quote * fill.signed_quantity.abs() / allocation.fill.signed_quantity.abs()
        }))
    } else if fill
        .fee_asset
        .as_ref()
        .is_some_and(|asset| asset.eq_ignore_ascii_case(&owner.base_asset))
    {
        Some(fee * fill.price)
    } else if fill
        .fee_asset
        .as_ref()
        .is_none_or(|asset| matches!(asset.as_str(), "USDT" | "USDC" | "USD"))
        || fee.is_zero()
    {
        Some(fee)
    } else {
        None
    }
}

fn average(quantity: Decimal, notional: Decimal, known: bool) -> Option<Decimal> {
    (known && quantity > Decimal::ZERO).then(|| notional / quantity)
}

fn display_realized_profit(accounting: &CardAccounting) -> Option<Decimal> {
    if accounting.has_transfer {
        return None;
    }
    let long = accounting.legs[0];
    let short = accounting.legs[1];
    let long_open = average(
        long.open_quantity,
        long.open_notional,
        long.open_price_known,
    )?;
    let short_open = average(
        short.open_quantity,
        short.open_notional,
        short.open_price_known,
    )?;
    let long_close = average(
        long.close_quantity,
        long.close_notional,
        long.close_price_known,
    )?;
    let short_close = average(
        short.close_quantity,
        short.close_notional,
        short.close_price_known,
    )?;
    let close_fees = accounting.close_fees?;
    let value = (long_close - long_open) * long.close_quantity
        + (short_open - short_close) * short.close_quantity
        + Decimal::TWO * close_fees;
    Some(
        if value >= Decimal::from(10) || value <= Decimal::from(-10) {
            value.trunc()
        } else {
            value.round_dp(1)
        },
    )
}

fn card_profit_summary(
    state: &State,
    id: &str,
    legs: [&HedgingLeg; 2],
) -> arb_domain::AstroCardProfitSummary {
    let accounting = card_accounting(state, id, legs);
    arb_domain::AstroCardProfitSummary {
        long_open_average: average(
            accounting.legs[0].open_quantity,
            accounting.legs[0].open_notional,
            accounting.legs[0].open_price_known,
        ),
        short_open_average: average(
            accounting.legs[1].open_quantity,
            accounting.legs[1].open_notional,
            accounting.legs[1].open_price_known,
        ),
        long_close_average: average(
            accounting.legs[0].close_quantity,
            accounting.legs[0].close_notional,
            accounting.legs[0].close_price_known,
        ),
        short_close_average: average(
            accounting.legs[1].close_quantity,
            accounting.legs[1].close_notional,
            accounting.legs[1].close_price_known,
        ),
        long_open_quantity: accounting.legs[0].ordered_open_quantity,
        short_open_quantity: accounting.legs[1].ordered_open_quantity,
        realized_profit: display_realized_profit(&accounting),
    }
}

/// Source card `PnL` uses cumulative opening/closing averages, not the Episode remaining basis.
fn card_profit(
    state: &State,
    id: &str,
    legs: [&HedgingLeg; 2],
    now_ns: i64,
) -> Option<arb_domain::AstroProfit> {
    let accounting = card_accounting(state, id, legs);
    if accounting.has_transfer || accounting.all_fees.is_none() {
        return None;
    }
    let long = accounting.legs[0];
    let short = accounting.legs[1];
    let long_open = average(
        long.open_quantity,
        long.open_notional,
        long.open_price_known,
    )?;
    let short_open = average(
        short.open_quantity,
        short.open_notional,
        short.open_price_known,
    )?;
    let long_close = average(
        long.close_quantity,
        long.close_notional,
        long.close_price_known,
    )?;
    let short_close = average(
        short.close_quantity,
        short.close_notional,
        short.close_price_known,
    )?;
    let amount = (long_close - long_open) * long.close_quantity
        + (short_open - short_close) * short.close_quantity
        + accounting.all_fees?;
    Some(arb_domain::AstroProfit {
        id: format!("astro:{id}:{now_ns}"),
        hedging: id.into(),
        amount,
        remark: "卡片成交结算".into(),
        created_at_ms: now_ns / 1_000_000,
        kind: arb_domain::AstroProfitKind::from_legs(
            legs[0],
            legs[1],
            accounting.strategy_id.as_deref(),
        ),
        start_ts_ms: accounting.first_opening_ns.map(|value| value / 1_000_000),
        manual: false,
    })
}

fn filled_amount(order: &OwnedOrder) -> (Decimal, Option<Decimal>) {
    let filled: Decimal = order
        .fills
        .values()
        .map(|fill| fill.signed_quantity.abs())
        .sum();
    let effective = order.cumulative.max(filled);
    let price = if filled >= effective && !filled.is_zero() {
        Some(
            order
                .fills
                .values()
                .map(|fill| fill.signed_quantity.abs() * fill.price)
                .sum::<Decimal>()
                / filled,
        )
    } else {
        order.average
    };
    (effective, price)
}

fn enqueue(state: &mut State, fact: LedgerFact, now_ns: i64) {
    state.sequence += 1;
    state.pending.push_back(LedgerEvent {
        event_id: format!(
            "ownership:{}:{}:{}:{}",
            fact.account().venue.as_str(),
            fact.client_order_id().unwrap_or_default(),
            now_ns,
            state.sequence
        ),
        occurred_at_ns: now_ns,
        recorded_at_ns: now_ns,
        source: "strategy-ownership".into(),
        fact,
    });
}

fn resolve(
    state: &State,
    account: &AccountScope,
    market: MarketType,
    instrument: &str,
    client: Option<&str>,
    venue: Option<&str>,
) -> Option<OrderKey> {
    let by_client = client
        .map(|id| key(account, market, instrument, id))
        .filter(|key| state.orders.contains_key(key));
    let by_venue = venue
        .and_then(|id| state.venue_ids.get(&key(account, market, instrument, id)))
        .cloned();
    match (by_client, by_venue) {
        (Some(a), Some(b)) if a != b => None,
        (Some(a), _) | (_, Some(a)) => Some(a),
        _ => None,
    }
}

#[allow(clippy::too_many_lines)] // One identity resolution path for ACK, private state and history fills.
fn apply(state: &mut State, fact: &LedgerFact, now_ns: i64) -> bool {
    if let LedgerFact::ForcedFillAllocation(allocation) = fact {
        let fill = &allocation.fill;
        let identity = key(
            &fill.account,
            fill.market_type,
            &fill.instrument,
            &fill.fill_id,
        );
        if state.forced_fills.contains_key(&identity) {
            return false;
        }
        state.forced_fills.insert(identity, allocation.clone());
        // A known close already passed through apply(Fill). External closes instead get a
        // bookkeeping row in this private projection; no OrderIntent/Request is written or sent.
        if resolve(
            state,
            &fill.account,
            fill.market_type,
            &fill.instrument,
            fill.client_order_id.as_deref(),
            Some(&fill.venue_order_id),
        )
        .is_none()
        {
            for share in &allocation.shares {
                let owner = &share.ownership;
                let identity = format!(
                    "{}:{}:{}:{}:{}",
                    fill.account.venue.as_str(),
                    fill.account.account_id,
                    fill.instrument,
                    fill.fill_id,
                    owner.hedging
                );
                let digest = sha2::Sha256::digest(identity.as_bytes());
                let id = format!("external{digest:x}")[..32].to_owned();
                let attributed = allocation.attributed_fill(share);
                state.orders.insert(
                    key(&fill.account, fill.market_type, &fill.instrument, &id),
                    OwnedOrder {
                        external: true,
                        intent: OrderIntentFact {
                            account: fill.account.clone(),
                            intent_id: id.clone(),
                            strategy_id: None,
                            ownership: Some(owner.clone()),
                            market_type: fill.market_type,
                            instrument: fill.instrument.clone(),
                            side: if fill.signed_quantity.is_sign_negative() {
                                OrderSide::Sell
                            } else {
                                OrderSide::Buy
                            },
                            position_side: if owner.leg == EpisodeLeg::Long {
                                PositionSide::Long
                            } else {
                                PositionSide::Short
                            },
                            quantity: share.quantity,
                            limit_price: fill.price,
                            time_in_force: arb_domain::TimeInForce::Ioc,
                            reduce_only: true,
                            client_order_id: arb_domain::ClientOrderId::new(id)
                                .expect("hashed bookkeeping identity"),
                            order_type: arb_domain::OrderType::Limit,
                            quote_quantity: None,
                        },
                        timestamp_ns: fill.timestamp_ns,
                        cumulative: share.quantity,
                        terminal: true,
                        average: Some(fill.price),
                        fills: HashMap::from([(fill.fill_id.clone(), attributed)]),
                    },
                );
                rebuild(state, owner);
            }
        }
        return true;
    }
    if let LedgerFact::StrategyPositionReset(reset) = fact {
        let key = (
            reset.hedging.clone(),
            HedgingLeg {
                venue: reset.account.venue,
                account_id: reset.account.account_id.clone(),
                market_type: reset.market_type,
                instrument: reset.instrument.clone(),
            },
            reset.leg,
        );
        if state
            .reset_cutoffs
            .get(&key)
            .is_some_and(|cutoff| *cutoff > now_ns)
        {
            return false;
        }
        if reset.retire_orders {
            state.retired_orders.insert(key.clone(), now_ns);
            state.position_rates.retain(|key, _| key.0 != reset.hedging);
        }
        state.reset_cutoffs.insert(key.clone(), now_ns);
        state
            .reset_seeds
            .insert(key.clone(), (reset.quantity, reset.price));
        let signed = if reset.leg == EpisodeLeg::Long {
            reset.quantity
        } else {
            -reset.quantity
        };
        state.holdings.insert(key, (signed, reset.price, now_ns));
        state.profit_due.remove(&reset.hedging);
        return true;
    }
    if let LedgerFact::PositionSnapshot(position) = fact {
        let history = state
            .account_history
            .entry(position.key.clone())
            .or_default();
        if history
            .last()
            .is_some_and(|last| last.observed_at_ns > position.observed_at_ns)
        {
            return false;
        }
        history.push(position.clone());
        return true;
    }
    if let LedgerFact::FundingAllocation(allocation) = fact {
        let payment = &allocation.payment;
        state
            .funding_allocations
            .entry(key(
                &payment.account,
                payment.market_type,
                &payment.instrument,
                &payment.payment_id,
            ))
            .and_modify(|current| {
                if allocation.revision > current.revision {
                    *current = allocation.clone();
                }
            })
            .or_insert_with(|| allocation.clone());
        return true;
    }
    if let LedgerFact::OrderIntent(intent) = fact {
        if intent.ownership.is_none() {
            return false;
        }
        let order_key = key(
            &intent.account,
            intent.market_type,
            &intent.instrument,
            intent.client_order_id.as_str(),
        );
        state.orders.entry(order_key).or_insert_with(|| OwnedOrder {
            external: false,
            intent: intent.clone(),
            timestamp_ns: now_ns,
            cumulative: Decimal::ZERO,
            terminal: false,
            average: None,
            fills: HashMap::new(),
        });
        return true;
    }
    let (account, market, instrument, client, venue, cumulative, average) = match fact {
        LedgerFact::ExchangeAcknowledgement(value) => {
            let ack = &value.acknowledgement;
            (
                &value.account,
                ack.market_type,
                ack.instrument.as_str(),
                Some(ack.client_order_id.as_str()),
                Some(ack.venue_order_id.as_str()),
                Some(ack.immediately_filled),
                None,
            )
        }
        LedgerFact::OrderState(value) => (
            &value.account,
            value.market_type,
            value.instrument.as_str(),
            value.client_order_id.as_deref(),
            value.venue_order_id.as_deref(),
            Some(value.filled_quantity),
            value.average_fill_price,
        ),
        LedgerFact::Fill(value) => (
            &value.account,
            value.market_type,
            value.instrument.as_str(),
            value.client_order_id.as_deref(),
            Some(value.venue_order_id.as_str()),
            None,
            None,
        ),
        _ => return false,
    };
    let Some(order_key) = resolve(state, account, market, instrument, client, venue) else {
        if let LedgerFact::Fill(fill) = fact
            && state.orders.keys().any(|order_key| {
                &order_key.0 == account
                    && order_key.1 == market
                    && order_key.2 == instrument
                    && !state.orders[order_key].terminal
                    && !state.venue_ids.values().any(|known| known == order_key)
            })
        {
            state
                .unmatched_fills
                .entry(key(account, market, instrument, &fill.venue_order_id))
                .or_default()
                .entry(fill.fill_id.clone())
                .or_insert_with(|| fill.clone());
        }
        return false;
    };
    let order = state.orders.get_mut(&order_key).expect("resolved order");
    let previous_fill = order.cumulative.max(
        order
            .fills
            .values()
            .map(|fill| fill.signed_quantity.abs())
            .sum(),
    );
    if let Some(quantity) = cumulative {
        if !order.intent.order_type.accepts_filled_quantity(
            order.intent.quantity,
            order.intent.quote_quantity,
            quantity,
        ) {
            return false;
        }
        if quantity > order.cumulative {
            order.cumulative = quantity;
            order.average = average;
        } else if quantity == order.cumulative && average.is_some() {
            order.average = average;
        }
    }
    if let LedgerFact::OrderState(order_state) = fact {
        order.terminal |= order_state.status.is_terminal();
    }
    if matches!(fact, LedgerFact::ExchangeAcknowledgement(_))
        && order.cumulative >= order.intent.quantity
    {
        order.terminal = true;
    }
    if let LedgerFact::Fill(fill) = fact {
        let expected_positive = order.intent.side == OrderSide::Buy;
        if fill.signed_quantity.is_sign_positive() != expected_positive
            || fill.price <= Decimal::ZERO
        {
            return false;
        }
        order
            .fills
            .entry(fill.fill_id.clone())
            .or_insert_with(|| fill.clone());
    }
    let new_fill = order.cumulative.max(
        order
            .fills
            .values()
            .map(|fill| fill.signed_quantity.abs())
            .sum(),
    );
    let progressed = new_fill > previous_fill;
    let owner = order
        .intent
        .ownership
        .as_ref()
        .expect("owned order")
        .clone();
    // Retired facts still enrich the audit, but cannot restart the new card's callbacks.
    let progressed = progressed
        && state
            .retired_orders
            .get(&holding(&owner))
            .is_none_or(|cutoff| order.timestamp_ns > *cutoff);
    if let Some(venue) = venue.filter(|id| !id.is_empty()) {
        let venue_key = key(account, market, instrument, venue);
        state.venue_ids.insert(venue_key.clone(), order_key);
        if let Some(fills) = state.unmatched_fills.remove(&venue_key) {
            for fill in fills.into_values() {
                apply(state, &LedgerFact::Fill(fill.clone()), fill.timestamp_ns);
                state.ready_fills.push_back(fill);
            }
        }
    }
    rebuild(state, &owner);
    if owner.opening && progressed {
        update_position_rate(state, &owner);
    }
    if progressed {
        if owner.opening {
            state.open_times.insert(owner.hedging.clone(), now_ns);
        } else if owner.transfer.is_none() {
            let fs = arb_domain::PairMarketKind::from_market_type(owner.long.market_type)
                == arb_domain::PairMarketKind::Contract
                && arb_domain::PairMarketKind::from_market_type(owner.short.market_type)
                    == arb_domain::PairMarketKind::Spot;
            let one_zero = [
                (&owner.long, EpisodeLeg::Long),
                (&owner.short, EpisodeLeg::Short),
            ]
            .into_iter()
            .any(|(leg, side)| {
                state
                    .holdings
                    .get(&(owner.hedging.clone(), leg.clone(), side))
                    .is_none_or(|(q, _, _)| q.is_zero())
            });
            if (owner.leg == EpisodeLeg::Short || fs) && one_zero {
                state.profit_due.insert(
                    owner.hedging.clone(),
                    (now_ns.saturating_add(2_500_000_000), owner),
                );
            }
        }
    }
    true
}

#[allow(clippy::too_many_lines)] // Reuse Domain accounting for one ordered holding projection.
fn rebuild(state: &mut State, owner: &OrderOwnership) {
    let holding_key = holding(owner);
    // ponytail: replay this card's orders on factual updates; add incremental checkpoints only if
    // long-lived cards make this measurable. Tick reads the cached result in constant time.
    let mut orders: Vec<_> = state
        .orders
        .values()
        .filter(|order| {
            order
                .intent
                .ownership
                .as_ref()
                .is_some_and(|value| holding(value) == holding_key)
                && state
                    .reset_cutoffs
                    .get(&holding_key)
                    .is_none_or(|cutoff| order.timestamp_ns > *cutoff)
        })
        .collect();
    orders.sort_by(|a, b| {
        (a.timestamp_ns, a.intent.client_order_id.as_str())
            .cmp(&(b.timestamp_ns, b.intent.client_order_id.as_str()))
    });
    let mut projection = arb_domain::Episode::open(
        "memory-position".into(),
        owner.hedging.clone(),
        owner.long.clone(),
        owner.short.clone(),
        0,
    );
    let (seed_quantity, seed_price) = state
        .reset_seeds
        .get(&holding_key)
        .copied()
        .unwrap_or_default();
    match owner.leg {
        EpisodeLeg::Long => {
            projection.long_open_quantity = seed_quantity;
            projection.long_basis_notional = seed_price.map(|price| seed_quantity * price);
        }
        EpisodeLeg::Short => {
            projection.short_open_quantity = seed_quantity;
            projection.short_basis_notional = seed_price.map(|price| -seed_quantity * price);
        }
    }
    let mut timestamp = state.reset_cutoffs.get(&holding_key).copied().unwrap_or(0);
    let mut opening_quantity = seed_quantity;
    let mut opening_notional = seed_quantity * seed_price.unwrap_or_default();
    let mut opening_price_known = seed_quantity.is_zero() || seed_price.is_some();
    for order in orders {
        let (effective, price) = filled_amount(order);
        // Card A/B accounting follows its logical opening flag, independently of a transfer's
        // physical long/short side. The immutable order and fill keep the actual wire direction.
        let order_owner = order.intent.ownership.as_ref().expect("owned order");
        let signed = if order_owner.opening == (order_owner.leg == EpisodeLeg::Long) {
            effective
        } else {
            -effective
        };
        let fee: Decimal = order
            .fills
            .values()
            .filter(|fill| {
                fill.fee_asset
                    .as_ref()
                    .is_some_and(|asset| asset.eq_ignore_ascii_case(&owner.base_asset))
            })
            .filter_map(|fill| fill.fee)
            .sum();
        if order
            .intent
            .ownership
            .as_ref()
            .is_some_and(|value| value.opening)
            && !effective.is_zero()
        {
            if let Some(price) = price {
                opening_quantity += effective;
                opening_notional += effective * price;
            } else {
                opening_price_known = false;
            }
        }
        if !effective.is_zero() {
            // This temporary aggregate is never persisted as a fill. Reuse Domain accounting for
            // owned cost/quantity so live display, restart and Episode PnL follow one rule.
            projection.apply_fill(&arb_domain::EpisodeFill {
                event_id: String::new(),
                episode: projection.id.clone(),
                leg: owner.leg,
                fill: TradeFill {
                    account: order.intent.account.clone(),
                    market_type: order.intent.market_type,
                    instrument: order.intent.instrument.clone(),
                    fill_id: String::new(),
                    venue_order_id: String::new(),
                    client_order_id: Some(order.intent.client_order_id.to_string()),
                    signed_quantity: signed,
                    price: price.unwrap_or(Decimal::ZERO),
                    fee_asset: None,
                    fee: None,
                    liquidity: arb_domain::LiquidityRole::Unknown,
                    cause: arb_domain::AccountOrderCause::Regular,
                    timestamp_ns: order.timestamp_ns,
                    source: "memory-position".into(),
                },
                scale: Some(owner.scale),
                fee_quote: None,
                base_fee: fee,
                reason: arb_domain::AccountOrderCause::Regular,
            });
            if price.is_none()
                && order
                    .intent
                    .ownership
                    .as_ref()
                    .is_some_and(|owner| owner.opening)
            {
                projection.set_leg_basis(owner.leg, None);
            }
        }
        if projection.leg_signed_quantity(owner.leg).is_zero() {
            projection.set_leg_basis(owner.leg, Some(Decimal::ZERO));
        }
        timestamp = timestamp.max(order.timestamp_ns);
    }
    state.holdings.insert(
        holding_key,
        (
            projection.leg_signed_quantity(owner.leg),
            if opening_price_known && !opening_quantity.is_zero() {
                Some(opening_notional / opening_quantity)
            } else {
                None
            },
            timestamp,
        ),
    );
}

fn update_position_rate(state: &mut State, owner: &OrderOwnership) {
    let long = state
        .holdings
        .get(&(owner.hedging.clone(), owner.long.clone(), EpisodeLeg::Long))
        .map(|(quantity, _, _)| (*quantity).max(Decimal::ZERO));
    let short = state
        .holdings
        .get(&(
            owner.hedging.clone(),
            owner.short.clone(),
            EpisodeLeg::Short,
        ))
        .map(|(quantity, _, _)| (-*quantity).max(Decimal::ZERO));
    if let (Some(long), Some(short)) = (long, short)
        && long > Decimal::ZERO
        && short > Decimal::ZERO
    {
        state.position_rates.insert(
            (
                owner.hedging.clone(),
                owner.long.clone(),
                owner.short.clone(),
            ),
            long / short,
        );
    }
}

pub(crate) fn timestamp_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| {
            i64::try_from(value.as_nanos()).unwrap_or(i64::MAX)
        })
}

fn position_direction(position: &AccountPosition) -> Option<OrderSide> {
    match position.key.side {
        PositionSide::Long => Some(OrderSide::Buy),
        PositionSide::Short => Some(OrderSide::Sell),
        PositionSide::OneWay => position.net_side,
    }
}

#[cfg(test)]
mod tests {
    //! Astro 卡片结算回归：验证 FS 双腿清零、reset 回放隔离和短窗口重开。

    use super::{CardAccounting, CardLegAccounting, StrategyPositions, display_realized_profit};
    use arb_domain::{
        AccountFact, AccountOrderCause, AccountScope, ClientOrderId, EpisodeLeg, HedgingLeg,
        LedgerEvent, LedgerFact, LiquidityRole, MarketType, OrderIntentFact, OrderOwnership,
        OrderSide, OrderStateFact, OrderStatus, PositionSide, TimeInForce, TradeFill, Venue,
    };
    use rust_decimal::Decimal;
    use std::{collections::HashSet, str::FromStr};

    fn decimal(value: &str) -> Decimal {
        Decimal::from_str(value).expect("valid test decimal")
    }

    fn account(id: &str) -> AccountScope {
        AccountScope {
            venue: Venue::Binance,
            account_id: id.into(),
        }
    }

    fn leg(account_id: &str, market_type: MarketType) -> HedgingLeg {
        HedgingLeg {
            venue: Venue::Binance,
            market_type,
            instrument: "BTCUSDT".into(),
            account_id: account_id.into(),
        }
    }

    fn owner(side: EpisodeLeg, opening: bool) -> OrderOwnership {
        OrderOwnership {
            transfer: None,
            hedging: "fs-card".into(),
            long: leg("contract", MarketType::UsdmFutures),
            short: leg("spot", MarketType::Spot),
            leg: side,
            opening,
            scale: Decimal::ONE,
            base_asset: "BTC".into(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn intent(
        id: &str,
        owner: OrderOwnership,
        account_id: &str,
        market_type: MarketType,
        side: OrderSide,
        quantity: &str,
    ) -> OrderIntentFact {
        OrderIntentFact {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            account: account(account_id),
            intent_id: id.into(),
            strategy_id: None,
            ownership: Some(owner),
            market_type,
            instrument: "BTCUSDT".into(),
            side,
            position_side: PositionSide::Long,
            quantity: decimal(quantity),
            limit_price: decimal("100"),
            time_in_force: TimeInForce::Ioc,
            reduce_only: side == OrderSide::Sell,
            client_order_id: ClientOrderId::new(id).expect("valid test client id"),
        }
    }

    fn filled_state(
        id: &str,
        account_id: &str,
        market_type: MarketType,
        venue_order_id: &str,
        quantity: &str,
    ) -> OrderStateFact {
        filled_state_at_price(id, account_id, market_type, venue_order_id, quantity, "100")
    }

    fn filled_state_at_price(
        id: &str,
        account_id: &str,
        market_type: MarketType,
        venue_order_id: &str,
        quantity: &str,
        price: &str,
    ) -> OrderStateFact {
        OrderStateFact {
            account: account(account_id),
            market_type,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some(venue_order_id.into()),
            client_order_id: Some(id.into()),
            status: OrderStatus::Filled,
            requested_quantity: decimal(quantity),
            filled_quantity: decimal(quantity),
            average_fill_price: Some(decimal(price)),
            cause: Some(arb_domain::AccountOrderCause::Regular),
            reason: None,
            source_version: Some(1),
        }
    }

    fn settlement_card() -> arb_domain::Hedging {
        let ownership = owner(EpisodeLeg::Long, true);
        arb_domain::Hedging {
            id: ownership.hedging,
            long: ownership.long,
            short: ownership.short,
            scale: Decimal::ONE,
            quantity: Decimal::ZERO,
            status: arb_domain::HedgingStatus::Running,
            strategy: arb_domain::FUTURES_RATIO_STRATEGY_ID.into(),
            params: vec![],
            position_ladder: None,
            created_at_ns: 0,
        }
    }

    async fn seed_settlement(missing_price: bool) -> (StrategyPositions, OrderStateFact) {
        let positions = StrategyPositions::default();
        let mut last_order = None;
        for (id, which, opening, timestamp, price) in [
            (
                "open-long",
                EpisodeLeg::Long,
                true,
                100_000_000_i64,
                Some("100"),
            ),
            (
                "open-short",
                EpisodeLeg::Short,
                true,
                200_000_000,
                Some("100"),
            ),
            (
                "close-long",
                EpisodeLeg::Long,
                false,
                4_000_000_000,
                Some("110"),
            ),
            (
                "close-short",
                EpisodeLeg::Short,
                false,
                4_000_000_100,
                (!missing_price).then_some("90"),
            ),
        ] {
            let account_id = if which == EpisodeLeg::Long {
                "contract"
            } else {
                "spot"
            };
            let market_type = if which == EpisodeLeg::Long {
                MarketType::UsdmFutures
            } else {
                MarketType::Spot
            };
            let side = if opening == (which == EpisodeLeg::Long) {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            };
            positions
                .register(
                    intent(
                        id,
                        owner(which, opening),
                        account_id,
                        market_type,
                        side,
                        "1",
                    ),
                    timestamp,
                )
                .await;
            let mut state = filled_state_at_price(
                id,
                account_id,
                market_type,
                &format!("venue-{id}"),
                "1",
                price.unwrap_or("100"),
            );
            state.average_fill_price = price.map(decimal);
            positions
                .confirm(
                    state.clone(),
                    timestamp + if opening { 1_000_000 } else { 1 },
                )
                .await;
            last_order = Some(state);
        }
        (positions, last_order.expect("settlement close order"))
    }

    #[tokio::test]
    async fn manual_reset_then_close_and_force_calc_preserves_audit_and_realizes_card_profit() {
        let positions = StrategyPositions::default();
        let ownership = owner(EpisodeLeg::Long, true);
        let h = arb_domain::Hedging {
            id: ownership.hedging.clone(),
            long: ownership.long.clone(),
            short: ownership.short.clone(),
            scale: Decimal::ONE,
            quantity: Decimal::ZERO,
            status: arb_domain::HedgingStatus::Disabled,
            strategy: arb_domain::SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
            params: vec![],
            position_ladder: None,
            created_at_ns: 0,
        };
        positions
            .reset_card(&h, [(decimal("2"), Some(decimal("100"))); 2], 10)
            .await;
        assert!(!positions.force_settle_card(&h, 11).await);
        for (id, side, account, market, direction, price) in [
            (
                "close-a",
                EpisodeLeg::Long,
                "contract",
                MarketType::UsdmFutures,
                OrderSide::Sell,
                "110",
            ),
            (
                "close-b",
                EpisodeLeg::Short,
                "spot",
                MarketType::Spot,
                OrderSide::Buy,
                "90",
            ),
        ] {
            positions
                .register(
                    intent(id, owner(side, false), account, market, direction, "2"),
                    20,
                )
                .await;
            positions
                .confirm(
                    filled_state_at_price(id, account, market, id, "2", price),
                    21,
                )
                .await;
        }
        assert!(positions.force_settle_card(&h, 3_000_000_000).await);
        let profits = positions.pending_profits().await;
        assert_eq!(profits.len(), 1);
        assert_eq!(profits[0].amount, decimal("40"));
        assert_eq!(
            positions
                .position(&h.id, &h.long, EpisodeLeg::Long)
                .await
                .quantity,
            Decimal::ZERO
        );
        assert_eq!(
            positions
                .position(&h.id, &h.short, EpisodeLeg::Short)
                .await
                .quantity,
            Decimal::ZERO
        );
        assert!(
            positions.has_orders(&h.id).await,
            "audit order facts survive settlement"
        );
        assert!(positions.force_settle_card(&h, 4_000_000_000).await);
        assert_eq!(
            positions.pending_profits().await.len(),
            1,
            "empty card cannot duplicate profit"
        );
    }

    #[tokio::test]
    async fn entry_price_uses_cumulative_opening_trades_after_partial_close_and_reopen() {
        let positions = StrategyPositions::default();
        positions
            .register(
                intent(
                    "open-10",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "10",
                ),
                1,
            )
            .await;
        positions
            .confirm(
                filled_state_at_price(
                    "open-10",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-open-10",
                    "10",
                    "100",
                ),
                2,
            )
            .await;
        positions
            .register(
                intent(
                    "close-5",
                    owner(EpisodeLeg::Long, false),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Sell,
                    "5",
                ),
                3,
            )
            .await;
        positions
            .confirm(
                filled_state_at_price(
                    "close-5",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-close-5",
                    "5",
                    "150",
                ),
                4,
            )
            .await;
        positions
            .register(
                intent(
                    "reopen-5",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "5",
                ),
                5,
            )
            .await;
        positions
            .confirm(
                filled_state_at_price(
                    "reopen-5",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-reopen-5",
                    "5",
                    "200",
                ),
                6,
            )
            .await;

        let position = positions
            .position(
                "fs-card",
                &leg("contract", MarketType::UsdmFutures),
                EpisodeLeg::Long,
            )
            .await;
        assert_eq!(position.quantity, decimal("10"));
        assert_eq!(position.entry_price, Some(decimal("2000") / decimal("15")));
    }

    #[tokio::test]
    async fn unknown_opening_price_keeps_cached_entry_unknown_until_reconciled() {
        let positions = StrategyPositions::default();
        positions
            .register(
                intent(
                    "unknown-open",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "10",
                ),
                1,
            )
            .await;
        let mut unknown = filled_state_at_price(
            "unknown-open",
            "contract",
            MarketType::UsdmFutures,
            "venue-unknown-open",
            "10",
            "100",
        );
        unknown.average_fill_price = None;
        positions.confirm(unknown, 2).await;
        positions
            .register(
                intent(
                    "known-reopen",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "5",
                ),
                3,
            )
            .await;
        positions
            .confirm(
                filled_state_at_price(
                    "known-reopen",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-known-reopen",
                    "5",
                    "200",
                ),
                4,
            )
            .await;
        assert_eq!(
            positions
                .position(
                    "fs-card",
                    &leg("contract", MarketType::UsdmFutures),
                    EpisodeLeg::Long,
                )
                .await
                .entry_price,
            None
        );

        positions
            .confirm(
                filled_state_at_price(
                    "unknown-open",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-unknown-open",
                    "10",
                    "100",
                ),
                5,
            )
            .await;
        assert_eq!(
            positions
                .position(
                    "fs-card",
                    &leg("contract", MarketType::UsdmFutures),
                    EpisodeLeg::Long,
                )
                .await
                .entry_price,
            Some(decimal("2000") / decimal("15"))
        );
    }

    #[tokio::test]
    async fn late_close_price_keeps_auto_settlement_due_through_replay() {
        let now = 6_500_000_101;
        let (positions, mut late) = seed_settlement(true).await;
        let events = positions.pending_events().await;
        let replayed = StrategyPositions::default();
        for event in &events {
            replayed.replay(event).await;
        }

        assert!(
            replayed
                .settle_astro_cards(now, &HashSet::new())
                .await
                .is_empty()
        );
        assert!(replayed.pending_profits().await.is_empty());
        assert!(reset_events(&replayed.pending_events().await).is_empty());

        late.average_fill_price = Some(decimal("90"));
        replayed.confirm(late, now + 1).await;
        assert_eq!(
            replayed.settle_astro_cards(now + 2, &HashSet::new()).await,
            vec!["fs-card"]
        );
        assert_eq!(replayed.pending_profits().await[0].amount, decimal("20"));
        assert_eq!(reset_events(&replayed.pending_events().await).len(), 2);
    }

    #[tokio::test]
    async fn late_fee_quote_keeps_auto_settlement_due_until_fee_arrives() {
        let now = 6_500_000_101;
        let (positions, _) = seed_settlement(false).await;
        let fill = TradeFill {
            account: account("spot"),
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            fill_id: "fill-close-b".into(),
            venue_order_id: "venue-close-short".into(),
            client_order_id: Some("close-short".into()),
            signed_quantity: Decimal::ONE,
            price: decimal("90"),
            fee_asset: Some("UNKNOWN".into()),
            fee: Some(decimal("-1")),
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::Regular,
            timestamp_ns: 4_000_000_101,
            source: "test".into(),
        };
        positions.observe(&AccountFact::Fill(fill.clone())).await;

        assert!(
            positions
                .settle_astro_cards(now, &HashSet::new())
                .await
                .is_empty()
        );
        assert!(reset_events(&positions.pending_events().await).is_empty());

        positions.record_fill_fee(&fill, Some(decimal("-1"))).await;
        assert_eq!(
            positions.settle_astro_cards(now + 1, &HashSet::new()).await,
            vec!["fs-card"]
        );
        assert_eq!(positions.pending_profits().await[0].amount, decimal("19"));
    }

    #[tokio::test]
    async fn card_summary_uses_display_fee_rule_and_profit_start_fact() {
        let now = 6_500_000_101;
        let (positions, _) = seed_settlement(false).await;
        let hedging = settlement_card();
        let initial = positions.astro_card_profit_summary(&hedging).await;
        assert_eq!(initial.long_open_average, Some(decimal("100")));
        assert_eq!(initial.short_open_average, Some(decimal("100")));
        assert_eq!(initial.long_close_average, Some(decimal("110")));
        assert_eq!(initial.short_close_average, Some(decimal("90")));
        assert_eq!(initial.long_open_quantity, Decimal::ONE);
        assert_eq!(initial.short_open_quantity, Decimal::ONE);
        assert_eq!(initial.realized_profit, Some(decimal("20")));

        positions
            .register(
                intent(
                    "pending-open",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "2",
                ),
                50_000_000,
            )
            .await;
        let with_pending = positions.astro_card_profit_summary(&hedging).await;
        assert_eq!(with_pending.long_open_quantity, decimal("3"));
        assert_eq!(with_pending.long_open_average, Some(decimal("100")));
        assert_eq!(with_pending.realized_profit, Some(decimal("20")));

        // The display quote is deliberately different from the signed final fee used by the
        // settlement projection, proving both consumers use the same conversion source.
        let fill = TradeFill {
            account: account("spot"),
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            fill_id: "display-fee".into(),
            venue_order_id: "venue-close-short".into(),
            client_order_id: Some("close-short".into()),
            signed_quantity: Decimal::ONE,
            price: decimal("90"),
            fee_asset: Some("USDT".into()),
            fee: Some(decimal("-1")),
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::Regular,
            timestamp_ns: 4_000_000_101,
            source: "test".into(),
        };
        positions.observe(&AccountFact::Fill(fill.clone())).await;
        positions.record_fill_fee(&fill, Some(decimal("-2"))).await;
        let with_display_fee = positions.astro_card_profit_summary(&hedging).await;
        assert_eq!(with_display_fee.realized_profit, Some(decimal("16")));

        assert_eq!(
            positions.settle_astro_cards(now, &HashSet::new()).await,
            vec!["fs-card"]
        );
        let profit = &positions.pending_profits().await[0];
        assert_eq!(profit.amount, decimal("18"));
        assert_eq!(profit.kind, arb_domain::AstroProfitKind::FS);
        assert_eq!(profit.start_ts_ms, Some(100));
    }

    #[tokio::test]
    async fn opening_total_uses_pending_request_then_confirmed_quantity() {
        let positions = StrategyPositions::default();
        let hedging = settlement_card();
        positions
            .register(
                intent(
                    "partial",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "2",
                ),
                1,
            )
            .await;
        let pending = positions.astro_card_profit_summary(&hedging).await;
        assert_eq!(pending.long_open_quantity, decimal("2"));
        assert_eq!(pending.long_open_average, None);
        let mut state = filled_state(
            "partial",
            "contract",
            MarketType::UsdmFutures,
            "venue-partial",
            "1.5",
        );
        state.status = OrderStatus::Cancelled;
        state.requested_quantity = decimal("2");
        positions.confirm(state, 2).await;
        let confirmed = positions.astro_card_profit_summary(&hedging).await;
        assert_eq!(confirmed.long_open_quantity, decimal("1.5"));
        assert_eq!(confirmed.long_open_average, Some(decimal("100")));
    }

    #[test]
    fn display_profit_rounds_inside_ten_and_truncates_outside() {
        let mut accounting = CardAccounting {
            close_fees: Some(Decimal::ZERO),
            ..CardAccounting::default()
        };
        accounting.legs = [
            CardLegAccounting {
                ordered_open_quantity: Decimal::ONE,
                open_quantity: Decimal::ONE,
                open_notional: decimal("100"),
                close_quantity: Decimal::ONE,
                close_notional: decimal("109.94"),
                open_price_known: true,
                close_price_known: true,
            },
            CardLegAccounting {
                ordered_open_quantity: Decimal::ONE,
                open_quantity: Decimal::ONE,
                open_notional: decimal("100"),
                close_quantity: Decimal::ONE,
                close_notional: decimal("100"),
                open_price_known: true,
                close_price_known: true,
            },
        ];
        assert_eq!(display_realized_profit(&accounting), Some(decimal("9.9")));

        accounting.legs[0].close_notional = decimal("110.04");
        assert_eq!(display_realized_profit(&accounting), Some(decimal("10")));
        accounting.legs[0].close_notional = decimal("89.96");
        assert_eq!(display_realized_profit(&accounting), Some(decimal("-10")));
    }

    #[tokio::test]
    async fn finished_liquidation_records_card_profit() {
        let (positions, _) = seed_settlement(false).await;
        positions
            .finish_liquidation(&settlement_card(), 6_500_000_101)
            .await;
        let profits = positions.pending_profits().await;
        assert_eq!(profits.len(), 1);
        assert_eq!(profits[0].remark, "卡片成交结算");
        assert_eq!(reset_events(&positions.pending_events().await).len(), 2);
    }

    #[tokio::test]
    async fn force_settlement_keeps_explicit_clear_when_profit_facts_are_missing() {
        let now = 6_500_000_101;
        let (positions, _) = seed_settlement(true).await;
        assert!(positions.force_settle_card(&settlement_card(), now).await);
        assert!(positions.pending_profits().await.is_empty());
        assert_eq!(reset_events(&positions.pending_events().await).len(), 2);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // One chronological source lifecycle including reset replay.
    async fn position_rate_updates_on_opening_only_and_replays_reset() {
        let positions = StrategyPositions::default();
        let long = leg("contract", MarketType::UsdmFutures);
        let short = leg("spot", MarketType::Spot);
        positions
            .register(
                intent(
                    "rate-open-long",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "10",
                ),
                1,
            )
            .await;
        positions
            .confirm(
                filled_state_at_price(
                    "rate-open-long",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-rate-open-long",
                    "10",
                    "100",
                ),
                2,
            )
            .await;
        positions
            .register(
                intent(
                    "rate-open-short",
                    owner(EpisodeLeg::Short, true),
                    "spot",
                    MarketType::Spot,
                    OrderSide::Sell,
                    "5",
                ),
                3,
            )
            .await;
        positions
            .confirm(
                filled_state_at_price(
                    "rate-open-short",
                    "spot",
                    MarketType::Spot,
                    "venue-rate-open-short",
                    "5",
                    "100",
                ),
                4,
            )
            .await;
        assert_eq!(
            positions.position_rate("fs-card", &long, &short).await,
            Some(decimal("2"))
        );

        positions
            .register(
                intent(
                    "rate-close-long",
                    owner(EpisodeLeg::Long, false),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Sell,
                    "5",
                ),
                5,
            )
            .await;
        positions
            .confirm(
                filled_state_at_price(
                    "rate-close-long",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-rate-close-long",
                    "5",
                    "150",
                ),
                6,
            )
            .await;
        assert_eq!(
            positions.position_rate("fs-card", &long, &short).await,
            Some(decimal("2"))
        );
        positions
            .confirm(
                filled_state_at_price(
                    "rate-open-short",
                    "spot",
                    MarketType::Spot,
                    "venue-rate-open-short",
                    "5",
                    "100",
                ),
                7,
            )
            .await;
        assert_eq!(
            positions.position_rate("fs-card", &long, &short).await,
            Some(decimal("2"))
        );

        // Reopening after a partial close refreshes the ratio; another close preserves it.
        for (id, opening, quantity, price, at) in [
            ("rate-reopen-long", true, "10", "200", 8),
            ("rate-close-again", false, "5", "210", 10),
        ] {
            positions
                .register(
                    intent(
                        id,
                        owner(EpisodeLeg::Long, opening),
                        "contract",
                        MarketType::UsdmFutures,
                        if opening {
                            OrderSide::Buy
                        } else {
                            OrderSide::Sell
                        },
                        quantity,
                    ),
                    at,
                )
                .await;
            positions
                .confirm(
                    filled_state_at_price(
                        id,
                        "contract",
                        MarketType::UsdmFutures,
                        &format!("venue-{id}"),
                        quantity,
                        price,
                    ),
                    at + 1,
                )
                .await;
            assert_eq!(
                positions.position_rate("fs-card", &long, &short).await,
                Some(decimal("3"))
            );
        }
        assert_eq!(
            positions
                .position("fs-card", &long, EpisodeLeg::Long)
                .await
                .entry_price,
            Some(decimal("150"))
        );

        let events = positions.pending_events().await;
        let replayed = StrategyPositions::default();
        for event in &events {
            replayed.replay(event).await;
        }
        assert_eq!(
            replayed.position_rate("fs-card", &long, &short).await,
            Some(decimal("3"))
        );

        replayed
            .replay(&LedgerEvent {
                event_id: "rate-reset".into(),
                occurred_at_ns: 12,
                recorded_at_ns: 12,
                source: "test".into(),
                fact: LedgerFact::StrategyPositionReset(arb_domain::StrategyPositionResetFact {
                    retire_orders: false,
                    quantity: Decimal::ZERO,
                    price: None,
                    account: account("contract"),
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                    hedging: "fs-card".into(),
                    leg: EpisodeLeg::Long,
                }),
            })
            .await;
        assert_eq!(
            replayed.position_rate("fs-card", &long, &short).await,
            Some(decimal("3"))
        );
    }

    async fn seed_closed_long_card(positions: &StrategyPositions) {
        positions
            .register(
                intent(
                    "open-long",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "1",
                ),
                100,
            )
            .await;
        positions
            .confirm(
                filled_state(
                    "open-long",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-open-long",
                    "1",
                ),
                101,
            )
            .await;
        positions
            .register(
                intent(
                    "open-short",
                    owner(EpisodeLeg::Short, true),
                    "spot",
                    MarketType::Spot,
                    OrderSide::Sell,
                    "1",
                ),
                102,
            )
            .await;
        positions
            .confirm(
                filled_state(
                    "open-short",
                    "spot",
                    MarketType::Spot,
                    "venue-open-short",
                    "1",
                ),
                103,
            )
            .await;
        positions
            .register(
                intent(
                    "close-long",
                    owner(EpisodeLeg::Long, false),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Sell,
                    "1",
                ),
                200,
            )
            .await;
        positions
            .confirm(
                filled_state(
                    "close-long",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-close-long",
                    "1",
                ),
                201,
            )
            .await;
    }

    fn reset_events(events: &[LedgerEvent]) -> Vec<LedgerEvent> {
        events
            .iter()
            .filter(|event| matches!(event.fact, LedgerFact::StrategyPositionReset(_)))
            .cloned()
            .collect()
    }

    async fn card_quantity(
        positions: &StrategyPositions,
        account_id: &str,
        market_type: MarketType,
        side: EpisodeLeg,
    ) -> Decimal {
        positions
            .position("fs-card", &leg(account_id, market_type), side)
            .await
            .quantity
    }

    #[tokio::test]
    async fn fs_close_clears_memory_without_cutting_off_incomplete_profit() {
        let positions = StrategyPositions::default();
        seed_closed_long_card(&positions).await;
        let old_events = positions.pending_events().await;

        assert_eq!(
            card_quantity(
                &positions,
                "contract",
                MarketType::UsdmFutures,
                EpisodeLeg::Long
            )
            .await,
            Decimal::ZERO
        );
        assert_eq!(
            card_quantity(&positions, "spot", MarketType::Spot, EpisodeLeg::Short).await,
            decimal("1")
        );

        assert_eq!(
            positions
                .settle_astro_cards(2_500_000_201, &HashSet::from(["fs-card".into()]))
                .await,
            Vec::<String>::new()
        );
        assert_eq!(
            card_quantity(&positions, "spot", MarketType::Spot, EpisodeLeg::Short).await,
            decimal("1")
        );
        assert!(
            positions
                .settle_astro_cards(2_500_000_201, &HashSet::new())
                .await
                .is_empty()
        );
        assert_eq!(
            card_quantity(
                &positions,
                "contract",
                MarketType::UsdmFutures,
                EpisodeLeg::Long
            )
            .await,
            Decimal::ZERO
        );
        assert_eq!(
            card_quantity(&positions, "spot", MarketType::Spot, EpisodeLeg::Short).await,
            Decimal::ZERO
        );
        let resets = reset_events(&positions.pending_events().await);
        assert!(resets.is_empty());

        let replayed = StrategyPositions::default();
        for event in &old_events {
            replayed.replay(event).await;
        }
        assert_eq!(
            card_quantity(&replayed, "spot", MarketType::Spot, EpisodeLeg::Short).await,
            decimal("1")
        );
        for event in &old_events {
            replayed.replay(event).await;
        }
        assert_eq!(
            card_quantity(
                &replayed,
                "contract",
                MarketType::UsdmFutures,
                EpisodeLeg::Long
            )
            .await,
            Decimal::ZERO
        );
        assert_eq!(
            card_quantity(&replayed, "spot", MarketType::Spot, EpisodeLeg::Short).await,
            decimal("1")
        );
    }

    #[tokio::test]
    async fn reopening_within_reset_window_cancels_pending_reset() {
        let positions = StrategyPositions::default();
        seed_closed_long_card(&positions).await;
        positions
            .register(
                intent(
                    "reopen-long",
                    owner(EpisodeLeg::Long, true),
                    "contract",
                    MarketType::UsdmFutures,
                    OrderSide::Buy,
                    "1",
                ),
                1_000_000_000,
            )
            .await;
        positions
            .confirm(
                filled_state(
                    "reopen-long",
                    "contract",
                    MarketType::UsdmFutures,
                    "venue-reopen-long",
                    "1",
                ),
                1_000_000_001,
            )
            .await;

        assert!(
            positions
                .settle_astro_cards(2_500_000_201, &HashSet::new())
                .await
                .is_empty()
        );
        assert!(reset_events(&positions.pending_events().await).is_empty());
        assert_eq!(
            card_quantity(
                &positions,
                "contract",
                MarketType::UsdmFutures,
                EpisodeLeg::Long
            )
            .await,
            decimal("1")
        );
        assert_eq!(
            card_quantity(&positions, "spot", MarketType::Spot, EpisodeLeg::Short).await,
            decimal("1")
        );
    }
}
