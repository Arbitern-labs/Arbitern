//! 卡片显式减仓的共享执行器：人工全平独立处理两腿已确认归属仓位，并撤查该卡原单。
//!
//! 输入是持锁后的当前卡片与内存账户/行情；每轮只减仓，人工全平每轮释放锁并承接迟到成交。
//! 不消费自动信号、stopTrade、AB 或风险重调，不认领账户未分配仓位。经订单和 REST 核验后，
//! 现货小于一个下单步长的残量留在账户零头；合约的残留分账仅在对应真实仓位已归零时核销。
//! 复用持久 reset 后停用本卡，原始余额、仓位、成交与审计事实保留。

use super::{
    ExecutionLeg, HedgingLegRole, HedgingRecord, HedgingStatus, LegPlanDecision, LegPlanningInput,
    PositionConvergenceExecutor, PositionSide, RepairCoordinator, RepairPass, Result,
    execution_client_order_id, execution_quote, leg_account, leg_pair, market_pair_id, plan_leg,
    repair_order_limit, unix_timestamp_ns,
};

impl RepairCoordinator {
    #[cfg(test)]
    pub(super) async fn reduce_card_once(&self, record: &HedgingRecord) -> Result<RepairPass> {
        self.reduce_card_with_judgements(record, &mut Vec::new())
            .await
    }

    /// The scanner is the sole liquidation owner. An old opening cannot block confirmed
    /// exposure; an unresolved closing on the same card/leg must not be submitted twice.
    /// A confirmed closing never blocks: the remainder comes from the card ledger.
    #[allow(clippy::too_many_lines)] // Keep per-leg fact checks, planning and submission in order.
    pub(super) async fn reduce_card_with_judgements(
        &self,
        record: &HedgingRecord,
        judgements: &mut Vec<crate::core_events::Judgement>,
    ) -> Result<RepairPass> {
        let h = &record.state.hedging;
        let manual = h.is_manual_close();
        if h.status != HedgingStatus::ReduceOnly {
            return Ok(RepairPass::Finish);
        }
        if manual && self.finish_manual_close(record, judgements).await? {
            return Ok(RepairPass::Finish);
        }
        if manual {
            let card = self.runtime_hedgings.card(&h.id).await;
            let mut card = card.lock().await;
            card.ab_pending = None;
            card.rebalance = None;
            card.manual_close_status = Some("人工清仓执行中：只处理本卡片已确认仓位。".into());
        }
        let mut status = "本卡片已确认仓位已清空；继续核查旧单并处理迟到成交。".to_owned();
        let mut keep_lock = false;
        for (role, side, label, leg, leverage, slippage) in [
            (
                HedgingLegRole::Long,
                PositionSide::Long,
                "long",
                &h.long,
                record.execution.long_leverage,
                record.execution.long_slippage_ticks,
            ),
            (
                HedgingLegRole::Short,
                PositionSide::Short,
                "short",
                &h.short,
                record.execution.short_leverage,
                record.execution.short_slippage_ticks,
            ),
        ] {
            let mut closing_pending = false;
            for pending in self
                .accounts
                .pending_orders(&leg_account(leg), leg.market_type, &leg.instrument)
                .await
            {
                // A resolved order already has a terminal result and its fill is in the card
                // ledger that sizes the next close; it only awaits a newer account position
                // frame, which may never arrive for the last partial close of a leg.
                if pending.resolved {
                    continue;
                }
                if let Some(owner) = self
                    .accounts
                    .strategy_positions
                    .order_owner(pending.account(), &pending.order)
                    .await
                    && owner.hedging == h.id
                {
                    status = "人工清仓持续处理中：后台撤查原单，迟到成交仍会继续减仓。".into();
                    closing_pending |= !owner.opening;
                }
            }
            if closing_pending {
                keep_lock = true;
                status =
                    "本腿平仓单结果待确认，正在撤查原单；其他腿继续清仓，不重复发出本腿平仓单。"
                        .into();
                continue;
            }
            let Some(metadata) = self.markets.instrument(&leg_pair(leg)).await else {
                keep_lock = true;
                status = "人工清仓等待本腿产品规则，其他腿继续处理。".into();
                continue;
            };
            let Some(actual) = self
                .accounts
                .strategy_position_for_transfer_with_metadata(
                    &h.id,
                    leg,
                    side,
                    record.execution.card_options.transfer,
                    &metadata,
                )
                .await
            else {
                keep_lock = true;
                status = "人工清仓等待本腿账户仓位同步，其他腿继续处理。".into();
                continue;
            };
            let target = (if role == HedgingLegRole::Long {
                h.quantity
            } else {
                h.quantity * h.scale
            })
            .min(actual.quantity);
            if actual.quantity == target {
                continue;
            }
            let Some(ports) = self
                .execution
                .resolve(&leg_account(leg), leg.market_type)
                .await
                .filter(|ports| ports.has_initial_positions(&leg.instrument))
            else {
                keep_lock = true;
                status = "人工清仓等待本腿交易接口就绪，其他腿继续处理。".into();
                continue;
            };
            // Refresh after the previous leg's I/O; never submit B with A's old timestamp.
            let now_ns = unix_timestamp_ns()?;
            let pair = market_pair_id(leg.venue, leg.market_type, &leg.instrument);
            let (quote, _) = self.ticks.pair_bbo_results(pair, pair, now_ns).await;
            let Ok(quote) = quote else {
                keep_lock = true;
                status = "人工清仓等待本腿有效盘口，其他腿继续处理。".into();
                continue;
            };
            let input = LegPlanningInput {
                role: if actual.key.side == PositionSide::Short
                    || actual.key.side == PositionSide::OneWay
                        && actual.net_side == Some(arb_domain::OrderSide::Sell)
                {
                    HedgingLegRole::Short
                } else {
                    HedgingLegRole::Long
                },
                actual,
                target_quantity: target,
                max_order_quantity: None,
                slippage_ticks: slippage,
                quote: execution_quote(quote),
                metadata: &metadata,
                client_order_id: execution_client_order_id()?,
                close_only: true,
                now_ns,
            };
            let plan = match plan_leg(input.clone()) {
                LegPlanDecision::Ready(plan) => plan,
                LegPlanDecision::Noop => {
                    status = "人工清仓剩余小额仓位低于交易所最小可执行数量或金额。".into();
                    continue;
                }
                LegPlanDecision::Blocked(reason) => {
                    keep_lock = true;
                    status = manual_close_blocked_message(leg, reason);
                    continue;
                }
            };
            let Some(limit) = repair_order_limit(quote, &plan, &metadata) else {
                keep_lock = true;
                status = "人工清仓等待本腿可执行盘口数量，其他腿继续处理。".into();
                continue;
            };
            // A top-of-book slice must not strand a remainder below the venue minimum: it is
            // neither executable nor sub-step dust, so the card could never finish. Send the
            // whole remainder instead; the limit price still bounds the fill.
            let remainder = plan.order.quantity - limit;
            let stranded = remainder > rust_decimal::Decimal::ZERO
                && matches!(
                    plan_leg(LegPlanningInput {
                        max_order_quantity: Some(remainder),
                        ..input.clone()
                    }),
                    LegPlanDecision::Noop
                );
            let decision = plan_leg(LegPlanningInput {
                max_order_quantity: (!stranded).then_some(limit),
                ..input
            })
            .with_ownership(
                record,
                if role == HedgingLegRole::Long {
                    arb_domain::EpisodeLeg::Long
                } else {
                    arb_domain::EpisodeLeg::Short
                },
                &metadata.base_asset,
            );
            let result = PositionConvergenceExecutor::new(&self.accounts)
                .execute_single(ExecutionLeg {
                    decision,
                    leverage,
                    preparation: ports.preparation.as_ref(),
                    execution: ports.execution.as_ref(),
                })
                .await;
            let event_leg = if role == HedgingLegRole::Long {
                arb_domain::EpisodeLeg::Long
            } else {
                arb_domain::EpisodeLeg::Short
            };
            judgements.extend(crate::execution_helpers::execution_failure(
                event_leg, &result,
            ));
            judgements.extend(
                crate::record_execution_errors(&self.runtime_hedgings, &h.id, &[(leg, &result)])
                    .await,
            );
            self.trade_logs
                .emit_repair_result(&h.id, label, leg, &result);
            keep_lock = true;
            status = match result {
                crate::LegExecutionResult::Submitted(_) => {
                    "人工平仓单已提交，持续核对成交并处理剩余仓位。".into()
                }
                crate::LegExecutionResult::SubmitFailed(_)
                | crate::LegExecutionResult::PreparationFailed(_) => {
                    "人工平仓提交失败或结果未知；后台继续核查，具体失败见交易日志。".into()
                }
                crate::LegExecutionResult::Blocked(reason) => {
                    manual_close_blocked_message(leg, reason)
                }
                crate::LegExecutionResult::Noop => {
                    "人工清仓本轮未产生可执行订单，继续核验仓位及原单；其他腿继续处理。".into()
                }
            };
            if !manual && matches!(result, crate::LegExecutionResult::Submitted(_)) {
                break;
            }
        }
        if !manual {
            return Ok(if keep_lock {
                RepairPass::KeepLock
            } else {
                RepairPass::Finish
            });
        }
        self.runtime_hedgings
            .card(&h.id)
            .await
            .lock()
            .await
            .manual_close_status = Some(status);
        // Orders remain queryable, including superseded openings and unknown manual closes.
        // Do this after attempting both legs so a slow old-order query cannot delay their close.
        self.query_pending_orders(record).await;
        Ok(RepairPass::Release)
    }
}

impl RepairCoordinator {
    /// Called under this card's two-leg lock, after its normal worker has joined.
    /// In-memory flatness/dust only admits verification; fresh REST and live-order checks must
    /// confirm it before stale contract attribution or an old identity can be retired.
    async fn finish_manual_close(
        &self,
        record: &HedgingRecord,
        judgements: &mut Vec<crate::core_events::Judgement>,
    ) -> Result<bool> {
        let h = &record.state.hedging;
        let card = self.runtime_hedgings.card(&h.id).await;
        if card.lock().await.manual_close_reset_at.is_some() {
            // The existing ledger consumer is the sole writer. Never disable before its reset
            // marker is durable, otherwise a crash could restore the old pending identities.
            if self
                .accounts
                .strategy_positions
                .pending_events()
                .await
                .iter()
                .any(|event| {
                    matches!(&event.fact, arb_domain::LedgerFact::StrategyPositionReset(reset)
                    if reset.retire_orders && reset.hedging == h.id)
                })
            {
                return Ok(false);
            }
            let _persistence = self.runtime_hedgings.card_persistence.lock().await;
            if let Some(state) = &self.control_state {
                state
                    .save_card_checkpoint(
                        &h.id,
                        arb_domain::CardCheckpoint {
                            single_leg: false,
                            disable_open: false,
                            position_rate: None,
                            ..arb_domain::CardCheckpoint::default()
                        },
                    )
                    .await?;
                state.pause_card(&h.id).await?;
            }
            if let Some(shared) = self.runtime_hedgings.shared(&h.id).await {
                shared.write().await.state.hedging.status = HedgingStatus::Disabled;
            }
            self.forced_jobs
                .lock()
                .await
                .retain(|job| job.record.state.hedging.id != h.id);
            self.accounts.forced_closes.clear_card(&h.id).await;
            let previous = std::mem::take(&mut *card.lock().await);
            if previous.stopped {
                judgements.push(crate::core_events::Judgement::StopTrade {
                    stopped: false,
                    reason_code: "manual_close_completed",
                });
            }
            self.runtime_hedgings.clear_closing_ratio(&h.id).await;
            return Ok(true);
        }
        for (leg, side) in [
            (&h.long, arb_domain::EpisodeLeg::Long),
            (&h.short, arb_domain::EpisodeLeg::Short),
        ] {
            if self
                .manual_close_residual(record, leg, side)
                .await
                .is_none()
            {
                return Ok(false);
            }
        }
        let now = unix_timestamp_ns()?;
        {
            let mut state = card.lock().await;
            if state
                .manual_close_check_at
                .is_some_and(|last| now.saturating_sub(last) < 4_800_000_000)
            {
                return Ok(false);
            }
            state.manual_close_check_at = Some(now);
        }
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            self.verify_empty_card(record),
        )
        .await;
        let orders = match result {
            Ok(Ok(Some(orders))) => orders,
            Ok(Ok(None)) => return Ok(false),
            error => {
                card.lock().await.execution_error = Some(match error {
                    Ok(Err(error)) => format!("清仓完成核验失败，后台会重试：{error}"),
                    _ => "清仓完成核验超时，后台会重试。".into(),
                });
                return Ok(false);
            }
        };
        // The immutable reset releases verified spot dust or externally flattened contract
        // attribution. It never edits account facts or assigns an external fill to an arbitrary card.
        // Persist retirement, rather than inventing a Canceled response for nonexistent old ids.
        self.accounts
            .strategy_positions
            .finish_liquidation(h, unix_timestamp_ns()?)
            .await;
        self.accounts.retire_strategy_orders(&orders).await;
        let mut state = card.lock().await;
        state.manual_close_reset_at = Some(now);
        state.execution_error = None;
        state.manual_close_status = Some("仓位和挂单已清理，正在保存重置并停用卡片。".into());
        Ok(false)
    }

    /// A nonzero card quantity can be spot precision dust or stale contract attribution whose
    /// exact physical side is explicitly flat. Called again after REST; absence is never flatness.
    async fn manual_close_residual(
        &self,
        record: &HedgingRecord,
        leg: &arb_domain::HedgingLeg,
        side: arb_domain::EpisodeLeg,
    ) -> Option<rust_decimal::Decimal> {
        let quantity = self
            .accounts
            .strategy_positions
            .position(&record.state.hedging.id, leg, side)
            .await
            .quantity;
        if quantity.is_zero() {
            return Some(quantity);
        }
        if quantity.is_sign_negative() {
            return None;
        }
        if arb_domain::PairMarketKind::from_market_type(leg.market_type)
            == arb_domain::PairMarketKind::Contract
        {
            let side = record.execution.card_options.transfer.map_or(
                if side == arb_domain::EpisodeLeg::Long {
                    PositionSide::Long
                } else {
                    PositionSide::Short
                },
                arb_domain::CardTransferMode::position_side,
            );
            let positions = self
                .accounts
                .authoritative_positions(&leg_account(leg))
                .await;
            let mut matching = positions.iter().filter(|position| {
                position.key.market_type == leg.market_type
                    && position.key.instrument == leg.instrument
                    && (position.key.side == side || position.key.side == PositionSide::OneWay)
            });
            return (matching.next()?.quantity.is_zero()
                && matching.all(|position| position.quantity.is_zero()))
            .then_some(quantity);
        }
        if leg.market_type != arb_domain::MarketType::Spot {
            return None;
        }
        let step = self
            .markets
            .instrument(&leg_pair(leg))
            .await?
            .quantity_step?;
        (step > rust_decimal::Decimal::ZERO && quantity < step).then_some(quantity)
    }

    #[allow(clippy::too_many_lines)] // Keep live-order cancellation and subsequent REST proof in sequence.
    async fn verify_empty_card(
        &self,
        record: &HedgingRecord,
    ) -> Result<Option<Vec<crate::PendingOrder>>> {
        let h = &record.state.hedging;
        let mut retired = Vec::new();
        for (leg, side) in [
            (&h.long, arb_domain::EpisodeLeg::Long),
            (&h.short, arb_domain::EpisodeLeg::Short),
        ] {
            let account = leg_account(leg);
            let ports = self
                .execution
                .resolve(&account, leg.market_type)
                .await
                .ok_or_else(|| anyhow::anyhow!("{} 交易接口未就绪", leg.instrument))?;
            let recovery = ports
                .recovery
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("缺少订单核验接口"))?;
            let supervisor = ports
                .supervisor
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("缺少账户核验接口"))?;
            let mut owned = Vec::new();
            for pending in self
                .accounts
                .pending_orders(&account, leg.market_type, &leg.instrument)
                .await
            {
                if self
                    .accounts
                    .strategy_positions
                    .order_owner(&account, &pending.order)
                    .await
                    .is_some_and(|owner| owner.hedging == h.id)
                {
                    if pending.started_at.elapsed()
                        < crate::card_order_check_delay(leg.venue, leg.market_type)
                    {
                        return Ok(None);
                    }
                    owned.push(pending);
                }
            }
            let instruments = ports.managed_instruments.as_ref().map_or_else(
                || vec![leg.instrument.clone()],
                |items| items.iter().cloned().collect(),
            );
            // Per-card scope: an order type the adapter cannot reconcile blocks only on this leg's
            // instrument; the account-wide rule belongs to the explicit full reset.
            let live = recovery
                .list_instrument_open_orders(&instruments, &leg.instrument)
                .await?;
            let mut canceled = false;
            for locator in live {
                let matched = owned.iter().find(|order| {
                    order.locator.client_order_id == locator.client_order_id
                        || order
                            .locator
                            .venue_order_id
                            .as_ref()
                            .is_some_and(|id| Some(id) == locator.venue_order_id.as_ref())
                });
                if let Some(pending) = matched {
                    let state = recovery.cancel_order(&locator).await?;
                    self.accounts.confirm_order(&pending.token, &state).await;
                    canceled = true;
                } else if locator.instrument == leg.instrument
                    && owned
                        .iter()
                        .any(|order| !order.resolved && order.locator.venue_order_id.is_none())
                {
                    anyhow::bail!(
                        "{} 尚有不能确认归属的当前挂单，未清理其他卡片订单",
                        leg.instrument
                    );
                }
            }
            if canceled {
                return Ok(None);
            } // Re-read the complete live set next pass.
            supervisor.reconcile_now().await?;
            let Some(residual) = self.manual_close_residual(record, leg, side).await else {
                return Ok(None);
            };
            // A nonzero projection is still ambiguous while this card has an unknown order.
            // Neither dust nor an external flattening may discard that original identity.
            if !residual.is_zero() && owned.iter().any(|order| !order.resolved) {
                return Ok(None);
            }
            // For an unresolved identity, require exchange flatness too: a zero local projection
            // cannot silently discard an accepted order whose fill has not reached the ledger.
            if owned.iter().any(|order| !order.resolved) {
                let positions = self.accounts.authoritative_positions(&account).await;
                let positions: Vec<_> = positions
                    .iter()
                    .filter(|p| {
                        p.key.market_type == leg.market_type && p.key.instrument == leg.instrument
                    })
                    .collect();
                if positions.is_empty() || positions.iter().any(|p| !p.quantity.is_zero()) {
                    return Ok(None);
                }
            }
            retired.extend(owned);
        }
        Ok(Some(retired))
    }
}

fn manual_close_blocked_message(
    leg: &arb_domain::HedgingLeg,
    reason: crate::PlanBlockReason,
) -> String {
    format!(
        "人工清仓 {}：{}；其他腿继续处理。",
        leg.instrument,
        crate::execution_result_label(reason.code()),
    )
}
