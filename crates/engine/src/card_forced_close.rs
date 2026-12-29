//! 卡片强平/ADL 成交归属与剩余腿补偿计划。
//!
//! 接收私有流的真实异常成交，按账户、产品、原生 instrument 和方向分配给未删除卡片；
//! 冻结原始腿与只减数量，暂停匹配卡片，并用 60 秒 reservation 扣除已安排的补偿。
//! 人工全平卡片不被风险暂停覆盖；输出独立扫描器可消费的有限命令；不调用交易所、SQLite 或日志，也不追逐账户全局目标。

use crate::{RuntimeHedgingStore, StrategyPositions};
use arb_domain::{
    AccountOrderCause, AccountPosition, EpisodeLeg, ForcedFillAllocationFact, ForcedFillShare,
    HedgingRecord, HedgingStatus, OrderOwnership, PairMarketKind, TradeFill,
};
use rust_decimal::Decimal;
use std::collections::{HashMap, VecDeque};
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct CardForcedClose {
    pub record: HedgingRecord,
    pub leg: EpisodeLeg,
    pub position: AccountPosition,
    pub remaining: Decimal,
}

#[derive(Default)]
pub struct CardForcedCloses {
    fills: Mutex<VecDeque<TradeFill>>,
    reservations: Mutex<HashMap<(String, EpisodeLeg), Reservation>>,
}

struct Reservation {
    position: Decimal,
    size: Decimal,
    expires_ns: i64,
}

impl CardForcedCloses {
    pub async fn observe(&self, fill: &TradeFill) {
        if matches!(
            fill.cause,
            AccountOrderCause::Liquidation | AccountOrderCause::AutoDeleveraging
        ) && fill.price > Decimal::ZERO
            && !fill.signed_quantity.is_zero()
        {
            self.fills.lock().await.push_back(fill.clone());
        }
    }

    /// Completed liquidation ends this card's prior compensation reservations.
    pub async fn clear_card(&self, id: &str) {
        self.reservations
            .lock()
            .await
            .retain(|(card, _), _| card != id);
    }

    pub async fn clear(&self) {
        self.fills.lock().await.clear();
        self.reservations.lock().await.clear();
    }

    #[allow(clippy::too_many_lines)] // Freeze one real fill allocation before publishing its finite commands.
    pub async fn plan_pending(
        &self,
        store: &RuntimeHedgingStore,
        positions: &StrategyPositions,
        now_ns: i64,
    ) -> (Vec<CardForcedClose>, Vec<String>) {
        let fills: Vec<_> = self.fills.lock().await.drain(..).collect();
        if !store
            .global_settings()
            .await
            .unwrap_or_default()
            .adl_liq_clean
        {
            return (Vec::new(), Vec::new());
        }
        let mut records = store.snapshot().await;
        records.sort_by(|a, b| a.state.hedging.id.cmp(&b.state.hedging.id));
        let mut jobs = Vec::new();
        let mut stopped_cards = Vec::new();
        for fill in fills {
            if positions.has_forced_fill(&fill).await {
                continue;
            }
            let affected = if fill.signed_quantity.is_sign_negative() {
                EpisodeLeg::Long
            } else {
                EpisodeLeg::Short
            };
            let opposite = if affected == EpisodeLeg::Long {
                EpisodeLeg::Short
            } else {
                EpisodeLeg::Long
            };
            let liquidation = fill.cause == AccountOrderCause::Liquidation;
            let account = fill.account.clone();
            let market = fill.market_type;
            let owner = positions.fill_owner(&fill).await;
            let mut remaining = fill.signed_quantity.abs();
            let mut shares = Vec::new();
            let mut planned = Vec::new();
            for record in &records {
                let h = &record.state.hedging;
                // Forced-close cleanup handles SF/FF/SR/FR. Spot targets may only be sold; FS has no
                // borrowed spot position in this application and SS has no liquidation leg.
                if remaining.is_zero()
                    || record.execution.card_options.transfer.is_some()
                    || PairMarketKind::from_market_type(h.short.market_type)
                        != PairMarketKind::Contract
                    || owner
                        .as_ref()
                        .is_some_and(|owner| owner.hedging != h.id || owner.opening)
                {
                    continue;
                }
                let (source, target) = if affected == EpisodeLeg::Long {
                    (&h.long, &h.short)
                } else {
                    (&h.short, &h.long)
                };
                if source.venue != fill.account.venue
                    || source.account_id != fill.account.account_id
                    || source.market_type != fill.market_type
                    || source.instrument != fill.instrument
                    || PairMarketKind::from_market_type(source.market_type)
                        != PairMarketKind::Contract
                {
                    continue;
                }
                let source_position = positions.position(&h.id, source, affected).await;
                let source_quantity = source_position.quantity
                    + if owner.is_some() {
                        fill.signed_quantity.abs()
                    } else {
                        Decimal::ZERO
                    };
                if source_quantity <= Decimal::ZERO {
                    continue;
                }
                let target_position = positions.position(&h.id, target, opposite).await;
                let quantity = remaining.min(source_quantity);
                remaining -= quantity;
                if !liquidation {
                    let close = self
                        .reserve(
                            &h.id,
                            opposite,
                            target_position.quantity,
                            quantity / source_quantity,
                            now_ns,
                        )
                        .await;
                    if close > Decimal::ZERO {
                        planned.push(CardForcedClose {
                            record: record.clone(),
                            leg: opposite,
                            position: target_position,
                            remaining: close,
                        });
                    }
                }
                shares.push(ForcedFillShare {
                    ownership: OrderOwnership {
                        transfer: None,
                        hedging: h.id.clone(),
                        long: h.long.clone(),
                        short: h.short.clone(),
                        leg: affected,
                        opening: false,
                        scale: h.scale,
                        base_asset: String::new(),
                    },
                    quantity,
                });
            }
            // The ledger drops before the card is paused below. Hold the executor in between.
            for share in &shares {
                store
                    .card(&share.ownership.hedging)
                    .await
                    .lock()
                    .await
                    .forced_fill = true;
            }
            let allocated = positions
                .allocate_forced_fill(ForcedFillAllocationFact {
                    fill,
                    shares: shares.clone(),
                    unallocated_quantity: remaining,
                })
                .await;
            if !allocated {
                release_forced_fill(store, &shares).await;
                continue;
            }
            // Liquidation closes the opposite leg of every matching card within this
            // account/product scope, preserving multi-account isolation. Only the actual
            // instrument's real Fill is allocated above; unrelated fills are never invented.
            if liquidation {
                for record in &records {
                    let h = &record.state.hedging;
                    if record.execution.card_options.transfer.is_some()
                        || PairMarketKind::from_market_type(h.short.market_type)
                            != PairMarketKind::Contract
                    {
                        continue;
                    }
                    let matches = |leg: &arb_domain::HedgingLeg| {
                        leg.venue == account.venue
                            && leg.account_id == account.account_id
                            && leg.market_type == market
                    };
                    let (target, side) = if matches(&h.long) {
                        (&h.short, EpisodeLeg::Short)
                    } else if matches(&h.short) {
                        (&h.long, EpisodeLeg::Long)
                    } else {
                        continue;
                    };
                    let position = positions.position(&h.id, target, side).await;
                    let close = self
                        .reserve(&h.id, side, position.quantity, Decimal::ONE, now_ns)
                        .await;
                    if close > Decimal::ZERO {
                        planned.push(CardForcedClose {
                            record: record.clone(),
                            leg: side,
                            position,
                            remaining: close,
                        });
                    }
                }
            }
            let mut paused: std::collections::HashSet<_> = shares
                .iter()
                .map(|share| share.ownership.hedging.clone())
                .collect();
            paused.extend(
                planned
                    .iter()
                    .map(|job| job.record.state.hedging.id.clone()),
            );
            for id in paused {
                if let Some(record) = store.shared(&id).await {
                    let mut record = record.write().await;
                    if record.state.hedging.is_manual_close() {
                        // Explicit full close already owns both residuals; do not pause it.
                        continue;
                    }
                    record.state.hedging.status = HedgingStatus::Disabled;
                }
                let card = store.card(&id).await;
                let mut card = card.lock().await;
                let stopped = !std::mem::replace(&mut card.stopped, true);
                card.single_leg = true;
                card.pause_to_persist = true;
                if stopped {
                    stopped_cards.push(id);
                }
            }
            release_forced_fill(store, &shares).await;
            jobs.extend(planned);
        }
        (jobs, stopped_cards)
    }

    async fn reserve(
        &self,
        id: &str,
        side: EpisodeLeg,
        position: Decimal,
        fraction: Decimal,
        now_ns: i64,
    ) -> Decimal {
        let mut reservations = self.reservations.lock().await;
        reservations.retain(|_, value| value.expires_ns > now_ns);
        let key = (id.to_owned(), side);
        let reserved = reservations
            .get_mut(&key)
            .map_or(Decimal::ZERO, |reserved| {
                reserved.size = (reserved.size - (reserved.position - position).max(Decimal::ZERO))
                    .max(Decimal::ZERO);
                reserved.position = position;
                reserved.size
            });
        let close = fraction * (position - reserved).max(Decimal::ZERO);
        if close > Decimal::ZERO {
            reservations.insert(
                key,
                Reservation {
                    position,
                    size: reserved + close,
                    expires_ns: now_ns.saturating_add(60_000_000_000),
                },
            );
        }
        close
    }
}
async fn release_forced_fill(store: &RuntimeHedgingStore, shares: &[ForcedFillShare]) {
    for share in shares {
        store
            .card(&share.ownership.hedging)
            .await
            .lock()
            .await
            .forced_fill = false;
    }
}
