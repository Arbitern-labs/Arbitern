//! 不可变交易事实的 Episode 审计投影、历史补齐与收益聚合。
//!
//! 消费有归属的成交和资金费，后台确认账户归零后封存审计轮次；启动从账本恢复归属。
//! 审计失败不授予或撤销卡片交易许可，不改变策略目标、不自动停用卡片；卡片业务生命周期由
//! 卡片状态负责。外部协议、实时交易决策、HTTP 查询和数据库事务实现不属于本模块。

use crate::{
    AccountMirror, LedgerService, LedgerServiceError, MarketStore, PairCatalogStore,
    RuntimeHedgingStore, TickStore,
};
use arb_domain::{
    AccountFact, AccountOrderCause, AccountOrderKey, Episode, EpisodeEventQuery, EpisodeFill,
    EpisodeFunding, EpisodeLeg, EpisodeQuery, EpisodeStatus, ExecutionHistoryQuery, FundingPayment,
    HedgingLeg, HistoryWindow, PairCatalogEntry, TickType, TradeFill,
    arbitern_market_capabilities_for_instrument, market_pair, market_pair_id,
};
use arb_ports::{
    AccountDataError, ControlStateError, ControlStatePort, EpisodeStateError, EpisodeStatePort,
    ExecutionHistoryPort, ExecutionHistoryResolverPort,
};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use thiserror::Error;
use tokio::sync::{Mutex, RwLock};

pub const EPISODE_ZERO_CONFIRM_NS: i64 = 5_000_000_000;
pub const EPISODE_FINALIZE_DELAY_NS: i64 = 10_000_000_000;
/// A round that went flat just before its card was deleted still gets this long to settle.
const DELETED_CARD_SETTLE_WINDOW_NS: i64 = 600_000_000_000;
pub const EPISODE_FINALIZE_RETRY_NS: i64 = 30_000_000_000;
pub const EPISODE_FUNDING_LOOKBACK_NS: i64 = 7_200_000_000_000;
const EPISODE_BACKGROUND_PAGE_SIZE: usize = 1_000;

fn funding_share_event_id(funding: &FundingPayment, episode: &str, leg: EpisodeLeg) -> String {
    format!(
        "{}:{episode}:{leg:?}",
        episode_event_id(
            "funding",
            &funding.account,
            funding.market_type,
            &funding.instrument,
            &funding.payment_id
        )
    )
}

async fn episode_at(
    episodes: &dyn EpisodeStatePort,
    hedging: &str,
    timestamp_ns: i64,
) -> Result<Option<Episode>, EpisodeStateError> {
    let mut cursor = None;
    loop {
        let page = episodes
            .query_episodes(EpisodeQuery {
                search: String::new(),
                statuses: Vec::new(),
                hedging: Some(hedging.into()),
                cursor,
                limit: EPISODE_BACKGROUND_PAGE_SIZE,
            })
            .await?;
        if let Some(episode) = page.items.into_iter().find(|episode| {
            episode.open_time_ns <= timestamp_ns
                && episode
                    .close_time_ns
                    .is_none_or(|closed| timestamp_ns < closed)
        }) {
            return Ok(Some(episode));
        }
        let Some(next) = page.cursor else {
            return Ok(None);
        };
        cursor = Some(next);
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum EpisodeObservation {
    Applied,
    DuplicateOrReplay,
    Unmatched,
}

pub struct EpisodeProjector {
    episodes: Arc<dyn EpisodeStatePort>,
    catalog: Arc<PairCatalogStore>,
    ticks: Arc<TickStore>,
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    order_causes: RwLock<HashMap<AccountOrderKey, AccountOrderCause>>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum EpisodeSettlementAction {
    DeletedEmpty { episode: String },
    BeganSettling { episode: String },
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum EpisodeReconciliationAction {
    Closed { episode: String },
    Blocked { episode: String, reason: String },
    FundingApplied { episode: String, events: usize },
    OrderHistoryBlocked { leg: HedgingLeg, reason: String },
    FundingAllocationBlocked { leg: HedgingLeg, reason: String },
}

async fn all_episodes_with_status(
    episodes: &dyn EpisodeStatePort,
    status: EpisodeStatus,
) -> Result<Vec<Episode>, EpisodeStateError> {
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let page = episodes
            .query_episodes(EpisodeQuery {
                search: String::new(),
                statuses: vec![status],
                hedging: None,
                cursor,
                limit: EPISODE_BACKGROUND_PAGE_SIZE,
            })
            .await?;
        items.extend(page.items);
        let Some(next) = page.cursor else {
            return Ok(items);
        };
        cursor = Some(next);
    }
}

async fn all_episode_fills(
    episodes: &dyn EpisodeStatePort,
    episode: &str,
) -> Result<Vec<EpisodeFill>, EpisodeStateError> {
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let page = episodes
            .query_episode_fills(
                episode,
                EpisodeEventQuery {
                    cursor: cursor.clone(),
                    limit: EPISODE_BACKGROUND_PAGE_SIZE,
                },
            )
            .await?;
        items.extend(page.items);
        let Some(next) = page.cursor else {
            return Ok(items);
        };
        if cursor.as_ref() == Some(&next) {
            return Err(EpisodeStateError::CorruptData(
                "episode fill pagination repeated its cursor".into(),
            ));
        }
        cursor = Some(next);
    }
}

async fn all_episode_fundings(
    episodes: &dyn EpisodeStatePort,
    episode: &str,
) -> Result<Vec<EpisodeFunding>, EpisodeStateError> {
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let page = episodes
            .query_episode_fundings(
                episode,
                EpisodeEventQuery {
                    cursor: cursor.clone(),
                    limit: EPISODE_BACKGROUND_PAGE_SIZE,
                },
            )
            .await?;
        items.extend(page.items);
        let Some(next) = page.cursor else {
            return Ok(items);
        };
        if cursor.as_ref() == Some(&next) {
            return Err(EpisodeStateError::CorruptData(
                "episode funding pagination repeated its cursor".into(),
            ));
        }
        cursor = Some(next);
    }
}

/// First half of audit Episode settlement, independent of strategy execution permission.
///
/// Both owned legs must remain at authoritative zero/dust without pending intents for five seconds.
/// Terminal closing is deliberately left to the history-reconciliation service because it must
/// refetch authoritative fills and funding before recomputing the aggregate.
pub struct EpisodeSettler {
    episodes: Arc<dyn EpisodeStatePort>,
    mirror: Arc<AccountMirror>,
    markets: Arc<MarketStore>,
    ticks: Arc<TickStore>,
    zero_since: Mutex<HashMap<String, i64>>,
}

impl EpisodeSettler {
    #[must_use]
    pub fn new(
        episodes: Arc<dyn EpisodeStatePort>,
        mirror: Arc<AccountMirror>,
        markets: Arc<MarketStore>,
        ticks: Arc<TickStore>,
    ) -> Self {
        Self {
            episodes,
            mirror,
            markets,
            ticks,
            zero_since: Mutex::new(HashMap::new()),
        }
    }

    /// Observes authoritative flat positions for five seconds and closes the audit interval.
    /// Persistence failure leaves the audit pending without changing card execution permission.
    ///
    /// # Errors
    /// Returns when persisted episode state cannot be read or updated.
    #[allow(clippy::too_many_lines)] // Preserve the ordered per-card settlement and persistence lifecycle.
    pub async fn iteration(
        &self,
        now_ns: i64,
    ) -> Result<Vec<EpisodeSettlementAction>, EpisodeProjectorError> {
        let open = all_episodes_with_status(self.episodes.as_ref(), EpisodeStatus::Open).await?;
        let open_hedgings = open
            .iter()
            .map(|episode| episode.hedging.clone())
            .collect::<HashSet<_>>();
        let active_ids = open_hedgings;
        let mut actions = Vec::new();
        for episode in open {
            // Legacy account-level episodes have no order ownership proof. Keep them visible for
            // explicit reconciliation instead of declaring a synthetic zero or claiming inventory.
            if !self
                .mirror
                .strategy_positions
                .has_orders(&episode.hedging)
                .await
                && (!episode.long_open_quantity.is_zero() || !episode.short_open_quantity.is_zero())
            {
                continue;
            }
            if !self
                .confirm_flat(&episode.hedging, &episode.long, &episode.short, now_ns)
                .await?
            {
                continue;
            }
            // Advance only the audit interval; this persistence never stops or enables a card.
            let has_fill = !self
                .episodes
                .list_episode_fills(&episode.id, 1)
                .await?
                .is_empty();
            let has_funding = !self
                .episodes
                .list_episode_fundings(&episode.id, 1)
                .await?
                .is_empty();
            let advanced = if !has_fill && !has_funding {
                if self.episodes.delete_empty_episode(&episode.id).await? {
                    actions.push(EpisodeSettlementAction::DeletedEmpty {
                        episode: episode.id,
                    });
                    true
                } else {
                    false
                }
            } else if self
                .episodes
                .begin_episode_settling(&episode.id, now_ns)
                .await?
                .is_some()
            {
                actions.push(EpisodeSettlementAction::BeganSettling {
                    episode: episode.id,
                });
                true
            } else {
                false
            };
            if advanced {
                self.zero_since.lock().await.remove(&episode.hedging);
            }
        }
        self.zero_since
            .lock()
            .await
            .retain(|id, _| active_ids.contains(id));
        Ok(actions)
    }

    async fn confirm_flat(
        &self,
        id: &str,
        long: &HedgingLeg,
        short: &HedgingLeg,
        now_ns: i64,
    ) -> Result<bool, EpisodeProjectorError> {
        if !self.leg_is_dust(id, long, EpisodeLeg::Long, now_ns).await
            || !self.leg_is_dust(id, short, EpisodeLeg::Short, now_ns).await
        {
            self.zero_since.lock().await.remove(id);
            return Ok(false);
        }
        let mut zero_since = self.zero_since.lock().await;
        let first_seen = *zero_since.entry(id.to_owned()).or_insert(now_ns);
        Ok(now_ns.saturating_sub(first_seen) >= EPISODE_ZERO_CONFIRM_NS)
    }

    async fn leg_is_dust(&self, id: &str, leg: &HedgingLeg, side: EpisodeLeg, now_ns: i64) -> bool {
        leg_is_dust(
            &self.mirror,
            &self.markets,
            &self.ticks,
            id,
            leg,
            side,
            now_ns,
        )
        .await
    }
}

async fn leg_is_dust(
    mirror: &AccountMirror,
    markets: &MarketStore,
    ticks: &TickStore,
    id: &str,
    leg: &HedgingLeg,
    side: EpisodeLeg,
    now_ns: i64,
) -> bool {
    let account = arb_domain::AccountScope {
        venue: leg.venue,
        account_id: leg.account_id.clone(),
    };
    // arbitern 只有在对应账户市场实例已经就绪时才允许用仓位判断 Episode 已归零。
    // 从未同步过的账户没有仓位行代表“未知”，不能当成权威零仓位关闭轮次。
    if mirror.account_revision(&account).await == 0 || mirror.has_pending_strategy_intents(id).await
    {
        return false;
    }
    let quantity = mirror
        .strategy_positions
        .position(id, leg, side)
        .await
        .quantity;
    if quantity.is_zero() {
        return true;
    }
    let Some(metadata) = markets
        .instrument(&market_pair(leg.venue, leg.market_type, &leg.instrument))
        .await
    else {
        return false;
    };
    if metadata
        .quantity_step
        .is_some_and(|step| quantity.abs() < step)
    {
        return true;
    }
    let Some(capabilities) = arbitern_market_capabilities_for_instrument(&metadata) else {
        return false;
    };
    if capabilities.reduce_exempt_min_notional {
        return false;
    }
    let last_price = ticks
        .market_snapshot(market_pair_id(leg.venue, leg.market_type, &leg.instrument))
        .await
        .and_then(|snapshot| snapshot.fresh_latest(TickType::LastPrice, now_ns))
        .map(|value| value.value.value());
    let notional = last_price.map(|price| (quantity * price).abs());
    metadata
        .min_notional
        .zip(notional)
        .is_some_and(|(minimum, actual)| actual < minimum)
}

/// `arbitern`'s authoritative second half of Episode accounting.
///
/// Settling episodes are rebuilt from account-bound exchange history after ten seconds. Failures
/// are isolated per episode and retried after thirty seconds. The same service also performs the
/// saved-bill allocation repair and Open-episode funding pull; the application owns the cadence.
pub struct EpisodeReconciler {
    positions: Arc<crate::StrategyPositions>,
    projector: Option<Arc<EpisodeProjector>>,
    control: Arc<dyn ControlStatePort>,
    episodes: Arc<dyn EpisodeStatePort>,
    histories: Arc<dyn ExecutionHistoryResolverPort>,
    ledger: LedgerService,
    catalog: Arc<PairCatalogStore>,
    ticks: Arc<TickStore>,
    last_attempt: Mutex<HashMap<String, i64>>,
}

impl EpisodeReconciler {
    #[must_use]
    pub fn with_projector(mut self, projector: Arc<EpisodeProjector>) -> Self {
        self.positions = projector.strategy_positions();
        self.projector = Some(projector);
        self
    }
    #[must_use]
    pub fn with_strategy_positions(mut self, positions: Arc<crate::StrategyPositions>) -> Self {
        self.positions = positions;
        self
    }
    #[must_use]
    pub fn new(
        control: Arc<dyn ControlStatePort>,
        episodes: Arc<dyn EpisodeStatePort>,
        histories: Arc<dyn ExecutionHistoryResolverPort>,
        ledger: LedgerService,
        catalog: Arc<PairCatalogStore>,
        ticks: Arc<TickStore>,
    ) -> Self {
        Self {
            control,
            episodes,
            histories,
            ledger,
            catalog,
            ticks,
            last_attempt: Mutex::new(HashMap::new()),
            positions: Arc::default(),
            projector: None,
        }
    }

    /// Rebuilds eligible Settling episodes, isolating one blocked account product from the rest.
    ///
    /// # Errors
    ///
    /// Returns only when the episode list itself cannot be loaded. Per-episode history or
    /// conversion failures are returned as [`EpisodeReconciliationAction::Blocked`].
    pub async fn settlement_iteration(
        &self,
        now_ns: i64,
    ) -> Result<Vec<EpisodeReconciliationAction>, EpisodeReconcileError> {
        let settling = self
            .live_card_episodes(EpisodeStatus::Settling, now_ns)
            .await?;
        let active = settling
            .iter()
            .map(|episode| episode.id.as_str())
            .collect::<HashSet<_>>();
        self.last_attempt
            .lock()
            .await
            .retain(|episode, _| active.contains(episode.as_str()));
        let mut actions = Vec::new();
        for episode in settling {
            if episode_retry_is_backed_off(
                self.last_attempt.lock().await.get(&episode.id).copied(),
                now_ns,
            ) {
                continue;
            }
            let Some(close_time_ns) = episode.close_time_ns else {
                self.last_attempt
                    .lock()
                    .await
                    .insert(episode.id.clone(), now_ns);
                actions.push(EpisodeReconciliationAction::Blocked {
                    episode: episode.id,
                    reason: "settling episode has no close time".into(),
                });
                continue;
            };
            if now_ns < close_time_ns.saturating_add(EPISODE_FINALIZE_DELAY_NS) {
                continue;
            }
            let mut attempts = self.last_attempt.lock().await;
            attempts.insert(episode.id.clone(), now_ns);
            drop(attempts);
            match self.finalize_one(&episode, now_ns).await {
                Ok(true) => actions.push(EpisodeReconciliationAction::Closed {
                    episode: episode.id,
                }),
                Ok(false) => {}
                Err(error) => actions.push(EpisodeReconciliationAction::Blocked {
                    episode: episode.id,
                    reason: error.to_string(),
                }),
            }
        }
        Ok(actions)
    }

    /// Reconciles saved bill allocations across all episode states, then fetches Open funding.
    /// Late attribution and a crash between ledger/projection writes are repaired on the next poll.
    /// Empty history may precede exchange settlement posting and must not suppress later polls.
    ///
    /// # Errors
    ///
    /// Returns only when the Open episode list cannot be loaded. Individual legs are isolated as
    /// blocked actions so a disabled venue does not suppress the other accounts.
    pub async fn funding_iteration(
        &self,
        now_ns: i64,
    ) -> Result<Vec<EpisodeReconciliationAction>, EpisodeReconcileError> {
        let mut actions = Vec::new();
        if let Some(projector) = &self.projector {
            for (leg, start_ns) in self.positions.missing_fill_windows().await {
                if let Err(error) = self
                    .recover_owned_fills(projector, &leg, start_ns, now_ns)
                    .await
                {
                    actions.push(EpisodeReconciliationAction::OrderHistoryBlocked {
                        leg,
                        reason: error.to_string(),
                    });
                }
            }
        }
        if let Some(projector) = &self.projector {
            for payment in self.positions.allocated_funding_payments().await {
                let result = async {
                    self.positions
                        .allocate_funding(&self.ledger, &payment, now_ns)
                        .await?;
                    projector
                        .observe(&AccountFact::Funding(payment.clone()), now_ns)
                        .await?;
                    Ok::<_, EpisodeReconcileError>(())
                }
                .await;
                if let Err(error) = result {
                    actions.push(EpisodeReconciliationAction::FundingAllocationBlocked {
                        leg: HedgingLeg {
                            venue: payment.account.venue,
                            account_id: payment.account.account_id,
                            market_type: payment.market_type,
                            instrument: payment.instrument,
                        },
                        reason: error.to_string(),
                    });
                }
            }
        }
        let open = self.live_card_episodes(EpisodeStatus::Open, now_ns).await?;
        for episode in open {
            let mut applied = 0_usize;
            for (episode_leg, leg) in [
                (EpisodeLeg::Long, &episode.long),
                (EpisodeLeg::Short, &episode.short),
            ] {
                match self
                    .repair_open_funding(&episode, episode_leg, leg, now_ns)
                    .await
                {
                    Ok(events) => applied = applied.saturating_add(events),
                    Err(error) => actions.push(EpisodeReconciliationAction::Blocked {
                        episode: episode.id.clone(),
                        reason: error.to_string(),
                    }),
                }
            }
            if applied > 0 {
                actions.push(EpisodeReconciliationAction::FundingApplied {
                    episode: episode.id,
                    events: applied,
                });
            }
        }
        Ok(actions)
    }

    /// Episodes of deleted cards are left as-is: deleting a card is the operator's choice to stop
    /// following it, so its unfinished rounds are neither settled nor funded any more. The one
    /// exception is a round that went flat moments before deletion: it keeps a short window to
    /// finish its authoritative settlement, so closing and deleting right away loses no profit.
    async fn live_card_episodes(
        &self,
        status: EpisodeStatus,
        now_ns: i64,
    ) -> Result<Vec<Episode>, EpisodeReconcileError> {
        let cards = self
            .control
            .list_hedgings()
            .await?
            .into_iter()
            .map(|record| record.state.hedging.id)
            .collect::<HashSet<_>>();
        let mut episodes = all_episodes_with_status(self.episodes.as_ref(), status).await?;
        episodes.retain(|episode| {
            cards.contains(&episode.hedging)
                || episode.close_time_ns.is_some_and(|close| {
                    now_ns.saturating_sub(close) < DELETED_CARD_SETTLE_WINDOW_NS
                })
        });
        Ok(episodes)
    }

    async fn recover_owned_fills(
        &self,
        projector: &EpisodeProjector,
        leg: &HedgingLeg,
        start_ns: i64,
        now_ns: i64,
    ) -> Result<(), EpisodeReconcileError> {
        let history = self.resolve_history(leg).await?;
        for fill in fetch_all_fills(history.as_ref(), history_query(leg, start_ns, now_ns)).await? {
            self.ledger
                .persist_account_fact(AccountFact::Fill(fill.clone()), now_ns)
                .await?;
            projector.observe(&AccountFact::Fill(fill), now_ns).await?;
        }
        Ok(())
    }

    async fn finalize_one(
        &self,
        episode: &Episode,
        now_ns: i64,
    ) -> Result<bool, EpisodeReconcileError> {
        let close_time_ns = episode.close_time_ns.ok_or_else(|| {
            EpisodeReconcileError::InvalidHistory("settling episode has no close time".into())
        })?;
        let scale = self
            .control
            .load_hedging(&episode.hedging)
            .await?
            .map(|record| record.state.hedging.scale);
        self.fetch_and_append_leg_history(
            episode,
            EpisodeLeg::Long,
            &episode.long,
            close_time_ns,
            scale,
            now_ns,
        )
        .await?;
        self.fetch_and_append_leg_history(
            episode,
            EpisodeLeg::Short,
            &episode.short,
            close_time_ns,
            scale,
            now_ns,
        )
        .await?;
        let existing_fills = all_episode_fills(self.episodes.as_ref(), &episode.id).await?;
        let existing_fundings = all_episode_fundings(self.episodes.as_ref(), &episode.id).await?;
        let scale = scale.or_else(|| existing_fills.iter().find_map(|fill| fill.scale));
        let mut fills = Vec::with_capacity(existing_fills.len());
        for existing in existing_fills {
            let mut projected = self
                .project_fill(
                    episode,
                    existing.leg,
                    existing.fill,
                    existing.scale.or(scale),
                    now_ns,
                )
                .await?;
            projected.reason = existing.reason;
            fills.push(projected);
        }
        let mut fundings = Vec::with_capacity(existing_fundings.len());
        for existing in existing_fundings {
            let mut projected = self
                .project_funding(
                    episode,
                    existing.leg,
                    funding_fact_from_episode(episode, &existing),
                    now_ns,
                )
                .await?;
            projected.revision = existing.revision;
            fundings.push(projected);
        }
        sort_episode_events(&mut fills, &mut fundings);
        let mut rebuilt = Episode::open(
            episode.id.clone(),
            episode.hedging.clone(),
            episode.long.clone(),
            episode.short.clone(),
            episode.open_time_ns,
        );
        rebuilt.begin_settling(close_time_ns);
        for fill in &fills {
            rebuilt.apply_fill(fill);
        }
        for funding in &fundings {
            rebuilt.apply_funding(funding);
        }
        let long_last = final_price(&rebuilt, EpisodeLeg::Long, &fills)?;
        let short_last = final_price(&rebuilt, EpisodeLeg::Short, &fills)?;
        rebuilt.close(long_last, short_last);
        Ok(self
            .episodes
            .finalize_episode(rebuilt, fills, fundings)
            .await?
            .is_some())
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_and_append_leg_history(
        &self,
        episode: &Episode,
        episode_leg: EpisodeLeg,
        leg: &HedgingLeg,
        close_time_ns: i64,
        _scale: Option<Decimal>,
        now_ns: i64,
    ) -> Result<(), EpisodeReconcileError> {
        let (fills, fundings) = self
            .fetch_leg_history(leg, episode.open_time_ns, close_time_ns)
            .await?;
        for fill in &fills {
            self.ledger
                .persist_account_fact(AccountFact::Fill(fill.clone()), now_ns)
                .await?;
        }
        for funding in &fundings {
            self.ledger
                .persist_account_fact(AccountFact::Funding(funding.clone()), now_ns)
                .await?;
        }
        let mut owned_fills = Vec::new();
        for fill in fills {
            self.positions
                .observe(&AccountFact::Fill(fill.clone()))
                .await;
            if let Some(owner) = self.positions.fill_owner(&fill).await
                && owner.hedging == episode.hedging
                && owner.leg == episode_leg
                && owner.long == episode.long
                && owner.short == episode.short
            {
                owned_fills.push(EpisodeFill {
                    event_id: episode_event_id(
                        "fill",
                        &fill.account,
                        fill.market_type,
                        &fill.instrument,
                        &fill.fill_id,
                    ),
                    episode: episode.id.clone(),
                    leg: episode_leg,
                    reason: fill.cause,
                    fill,
                    scale: Some(owner.scale),
                    fee_quote: None,
                    base_fee: Decimal::ZERO,
                });
            }
        }
        let fills = owned_fills;
        let mut owned_fundings = Vec::new();
        for funding in fundings {
            if let Some(projected) = self
                .allocated_funding(episode, episode_leg, funding, now_ns)
                .await?
            {
                owned_fundings.push(projected);
            }
        }
        let fundings = owned_fundings;
        self.episodes
            .append_settling_history(&episode.id, fills, fundings)
            .await?;
        Ok(())
    }

    async fn repair_open_funding(
        &self,
        episode: &Episode,
        episode_leg: EpisodeLeg,
        leg: &HedgingLeg,
        now_ns: i64,
    ) -> Result<usize, EpisodeReconcileError> {
        let latest = self
            .ledger
            .latest_funding_timestamp(
                &arb_domain::AccountScope {
                    venue: leg.venue,
                    account_id: leg.account_id.clone(),
                },
                leg.market_type,
                &leg.instrument,
                now_ns,
            )
            .await?
            .unwrap_or(episode.open_time_ns);
        let start_ns = episode
            .open_time_ns
            .max(latest.saturating_sub(EPISODE_FUNDING_LOOKBACK_NS));
        let history = self.resolve_history(leg).await?;
        let query = history_query(leg, start_ns, now_ns);
        let facts = fetch_all_fundings(history.as_ref(), query).await?;
        let mut applied = 0_usize;
        for funding in facts
            .into_iter()
            .filter(|funding| funding.timestamp_ns >= episode.open_time_ns)
        {
            self.ledger
                .persist_account_fact(AccountFact::Funding(funding.clone()), now_ns)
                .await?;
            let Some(projected) = self
                .allocated_funding(episode, episode_leg, funding, now_ns)
                .await?
            else {
                continue;
            };
            if self
                .episodes
                .record_episode_funding(projected)
                .await?
                .is_some()
            {
                applied = applied.saturating_add(1);
            }
        }
        Ok(applied)
    }

    async fn fetch_leg_history(
        &self,
        leg: &HedgingLeg,
        start_ns: i64,
        close_time_ns: i64,
    ) -> Result<(Vec<TradeFill>, Vec<FundingPayment>), EpisodeReconcileError> {
        let history = self.resolve_history(leg).await?;
        let query = history_query(leg, start_ns, close_time_ns);
        let fills = fetch_all_fills(history.as_ref(), query.clone()).await?;
        let fundings = fetch_all_fundings(history.as_ref(), query).await?;
        Ok((fills, fundings))
    }

    async fn resolve_history(
        &self,
        leg: &HedgingLeg,
    ) -> Result<Arc<dyn ExecutionHistoryPort>, EpisodeReconcileError> {
        let account = arb_domain::AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        };
        self.histories
            .resolve_history(&account, leg.market_type)
            .await
            .ok_or_else(|| EpisodeReconcileError::HistoryUnavailable(leg.storage_key()))
    }

    async fn project_fill(
        &self,
        episode: &Episode,
        leg: EpisodeLeg,
        fill: TradeFill,
        scale: Option<Decimal>,
        now_ns: i64,
    ) -> Result<EpisodeFill, EpisodeReconcileError> {
        let pair = self
            .catalog
            .get(fill.account.venue, fill.market_type, &fill.instrument)
            .await
            .ok_or_else(|| EpisodeReconcileError::MissingPair(fill.instrument.clone()))?;
        let (fee_quote, base_fee) = self.fill_fee_in_quote(&fill, &pair, now_ns).await?;
        Ok(EpisodeFill {
            event_id: episode_event_id(
                "fill",
                &fill.account,
                fill.market_type,
                &fill.instrument,
                &fill.fill_id,
            ),
            episode: episode.id.clone(),
            leg,
            reason: fill.cause,
            fill,
            scale,
            fee_quote: Some(fee_quote),
            base_fee,
        })
    }

    async fn allocated_funding(
        &self,
        episode: &Episode,
        leg: EpisodeLeg,
        mut funding: FundingPayment,
        now_ns: i64,
    ) -> Result<Option<EpisodeFunding>, EpisodeReconcileError> {
        let Some(allocation) = self
            .positions
            .allocate_funding(&self.ledger, &funding, now_ns)
            .await?
        else {
            return Ok(None);
        };
        let Some(share) = allocation
            .shares
            .into_iter()
            .find(|share| share.hedging == episode.hedging && share.leg == leg)
        else {
            return Ok(None);
        };
        funding.amount = share.amount;
        let mut projected = self.project_funding(episode, leg, funding, now_ns).await?;
        projected.revision = allocation.revision;
        Ok(Some(projected))
    }

    async fn project_funding(
        &self,
        episode: &Episode,
        leg: EpisodeLeg,
        funding: FundingPayment,
        now_ns: i64,
    ) -> Result<EpisodeFunding, EpisodeReconcileError> {
        let pair = self
            .catalog
            .get(
                funding.account.venue,
                funding.market_type,
                &funding.instrument,
            )
            .await
            .ok_or_else(|| EpisodeReconcileError::MissingPair(funding.instrument.clone()))?;
        let amount_quote = self
            .asset_in_quote(
                funding.account.venue,
                &pair,
                &funding.asset,
                funding.amount,
                None,
                now_ns,
            )
            .await?;
        Ok(EpisodeFunding {
            revision: 0,
            event_id: funding_share_event_id(&funding, &episode.id, leg),
            episode: episode.id.clone(),
            leg,
            payment_id: funding.payment_id,
            asset: funding.asset,
            amount: funding.amount,
            amount_quote: Some(amount_quote),
            timestamp_ns: funding.timestamp_ns,
        })
    }

    async fn fill_fee_in_quote(
        &self,
        fill: &TradeFill,
        pair: &PairCatalogEntry,
        now_ns: i64,
    ) -> Result<(Decimal, Decimal), EpisodeReconcileError> {
        let Some(fee) = fill.fee else {
            return Ok((Decimal::ZERO, Decimal::ZERO));
        };
        let asset = fill.fee_asset.as_deref().ok_or_else(|| {
            EpisodeReconcileError::MissingAssetConversion("fill fee asset is missing".into())
        })?;
        let fee_quote = self
            .asset_in_quote(
                fill.account.venue,
                pair,
                asset,
                fee,
                Some(fill.price),
                now_ns,
            )
            .await?;
        let base_fee = if asset.eq_ignore_ascii_case(&pair.base_asset) {
            fee
        } else {
            Decimal::ZERO
        };
        Ok((fee_quote, base_fee))
    }

    #[allow(clippy::too_many_arguments)] // Quote conversion requires the native market and asset context.
    async fn asset_in_quote(
        &self,
        venue: arb_domain::Venue,
        pair: &PairCatalogEntry,
        asset: &str,
        amount: Decimal,
        own_price: Option<Decimal>,
        now_ns: i64,
    ) -> Result<Decimal, EpisodeReconcileError> {
        asset_in_quote(
            &self.catalog,
            &self.ticks,
            venue,
            pair,
            asset,
            amount,
            own_price,
            now_ns,
        )
        .await
        .ok_or_else(|| {
            EpisodeReconcileError::MissingAssetConversion(format!(
                "{} cannot convert {asset} into {}",
                venue.as_str(),
                pair.quote_asset
            ))
        })
    }
}

fn episode_retry_is_backed_off(last_attempt_ns: Option<i64>, now_ns: i64) -> bool {
    last_attempt_ns
        .is_some_and(|attempt| now_ns.saturating_sub(attempt) < EPISODE_FINALIZE_RETRY_NS)
}

fn history_query(leg: &HedgingLeg, start_ns: i64, end_ns: i64) -> ExecutionHistoryQuery {
    ExecutionHistoryQuery {
        account: arb_domain::AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        },
        market_type: leg.market_type,
        instrument: Some(leg.instrument.clone()),
        window: HistoryWindow {
            start_ns,
            end_ns: end_ns.saturating_add(1),
        },
        cursor: None,
        limit: 1_000,
    }
}

async fn fetch_all_fills(
    history: &dyn ExecutionHistoryPort,
    mut query: ExecutionHistoryQuery,
) -> Result<Vec<TradeFill>, EpisodeReconcileError> {
    let mut output = Vec::new();
    let mut cursors = HashSet::new();
    loop {
        let page = history.fetch_fills(&query).await?;
        output.extend(page.items);
        let Some(cursor) = page.next_cursor else {
            return Ok(output);
        };
        if !cursors.insert(cursor.clone()) {
            return Err(EpisodeReconcileError::RepeatedCursor(cursor));
        }
        query.cursor = Some(cursor);
    }
}

async fn fetch_all_fundings(
    history: &dyn ExecutionHistoryPort,
    mut query: ExecutionHistoryQuery,
) -> Result<Vec<FundingPayment>, EpisodeReconcileError> {
    let mut output = Vec::new();
    let mut cursors = HashSet::new();
    loop {
        let page = history.fetch_fundings(&query).await?;
        output.extend(page.items);
        let Some(cursor) = page.next_cursor else {
            return Ok(output);
        };
        if !cursors.insert(cursor.clone()) {
            return Err(EpisodeReconcileError::RepeatedCursor(cursor));
        }
        query.cursor = Some(cursor);
    }
}

fn final_price(
    episode: &Episode,
    leg: EpisodeLeg,
    fills: &[EpisodeFill],
) -> Result<Decimal, EpisodeReconcileError> {
    let residual = match leg {
        EpisodeLeg::Long => {
            episode.long_open_quantity - episode.long_close_quantity + episode.long_base_fee
        }
        EpisodeLeg::Short => {
            episode.short_close_quantity - episode.short_open_quantity + episode.short_base_fee
        }
    };
    if residual.is_zero() {
        return Ok(Decimal::ONE);
    }
    fills
        .iter()
        .rev()
        .find(|fill| fill.leg == leg)
        .map(|fill| fill.fill.price)
        .ok_or_else(|| {
            EpisodeReconcileError::InvalidHistory(format!(
                "{leg:?} leg has residual quantity but no final fill price"
            ))
        })
}

#[derive(Debug, Error)]
pub enum EpisodeReconcileError {
    #[error(transparent)]
    Projection(#[from] EpisodeProjectorError),
    #[error(transparent)]
    Control(#[from] ControlStateError),
    #[error(transparent)]
    Episode(#[from] EpisodeStateError),
    #[error(transparent)]
    Account(#[from] AccountDataError),
    #[error(transparent)]
    Ledger(#[from] LedgerServiceError),
    #[error("execution history product is unavailable: {0}")]
    HistoryUnavailable(String),
    #[error("history pagination repeated cursor {0}")]
    RepeatedCursor(String),
    #[error("execution history is invalid: {0}")]
    InvalidHistory(String),
    #[error("pair catalog entry is unavailable for {0}")]
    MissingPair(String),
    #[error("asset conversion is unavailable: {0}")]
    MissingAssetConversion(String),
}

impl EpisodeProjector {
    #[must_use]
    pub fn strategy_positions(&self) -> Arc<crate::StrategyPositions> {
        Arc::clone(&self.runtime_hedgings.positions)
    }
    #[must_use]
    pub fn new(
        _control: Arc<dyn ControlStatePort>,
        episodes: Arc<dyn EpisodeStatePort>,
        catalog: Arc<PairCatalogStore>,
        ticks: Arc<TickStore>,
        runtime_hedgings: Arc<RuntimeHedgingStore>,
    ) -> Self {
        Self {
            episodes,
            catalog,
            ticks,
            runtime_hedgings,
            order_causes: RwLock::new(HashMap::new()),
        }
    }

    /// Delimit the audit episode after resetting card bookkeeping; this never controls orders.
    ///
    /// # Errors
    /// Returns the persistence error when the audit episode cannot be read or updated.
    pub async fn observe_accounting_reset(
        &self,
        hedging: &str,
        now_ns: i64,
    ) -> Result<(), EpisodeProjectorError> {
        if let Some(episode) = self.episodes.latest_episode(hedging).await?
            && episode.status == EpisodeStatus::Open
        {
            self.episodes
                .begin_episode_settling(&episode.id, now_ns)
                .await?;
        }
        Ok(())
    }

    /// Applies one already-persisted account fact to the `arbitern`-style episode projection.
    ///
    /// # Errors
    ///
    /// Returns when control-state or episode persistence fails, or active-leg uniqueness was
    /// violated by stored data.
    pub async fn observe(
        &self,
        fact: &AccountFact,
        now_ns: i64,
    ) -> Result<EpisodeObservation, EpisodeProjectorError> {
        self.runtime_hedgings.positions.observe(fact).await;
        match fact {
            AccountFact::Order(order) => {
                self.order_causes
                    .write()
                    .await
                    .insert(order.key.clone(), order.cause);
                Ok(EpisodeObservation::Unmatched)
            }
            AccountFact::Fill(fill) => self.observe_fill(fill, now_ns).await,
            AccountFact::Funding(funding) => self.observe_funding(funding, now_ns).await,
        }
    }

    async fn observe_fill(
        &self,
        fill: &TradeFill,
        now_ns: i64,
    ) -> Result<EpisodeObservation, EpisodeProjectorError> {
        let Some(owner) = self.runtime_hedgings.positions.fill_owner(fill).await else {
            return Ok(EpisodeObservation::Unmatched);
        };
        self.observe_owned_fill(fill, &owner, None, now_ns).await
    }

    /// Project each immutable forced-fill share into the same audit path as a normal owned fill.
    ///
    /// # Errors
    /// Returns a projection error when the audit store cannot record a share.
    pub async fn observe_forced_allocation(
        &self,
        allocation: &arb_domain::ForcedFillAllocationFact,
        now_ns: i64,
    ) -> Result<(), EpisodeProjectorError> {
        let fill = &allocation.fill;
        if self
            .runtime_hedgings
            .positions
            .fill_owner(fill)
            .await
            .is_some()
        {
            return Ok(());
        }
        let pair = self
            .catalog
            .get(fill.account.venue, fill.market_type, &fill.instrument)
            .await;
        let (fee, _) = self.fill_fee_in_quote(fill, pair.as_ref(), now_ns).await;
        self.runtime_hedgings
            .positions
            .record_fill_fee(fill, fee)
            .await;
        for share in &allocation.shares {
            let attributed = allocation.attributed_fill(share);
            self.observe_owned_fill(
                &attributed,
                &share.ownership,
                Some(&share.ownership.hedging),
                now_ns,
            )
            .await?;
        }
        Ok(())
    }

    async fn observe_owned_fill(
        &self,
        fill: &TradeFill,
        owner: &arb_domain::OrderOwnership,
        allocation: Option<&str>,
        now_ns: i64,
    ) -> Result<EpisodeObservation, EpisodeProjectorError> {
        if owner.transfer.is_some() {
            return Ok(EpisodeObservation::Unmatched);
        }
        let leg = owner.leg;
        let pair = self
            .catalog
            .get(fill.account.venue, fill.market_type, &fill.instrument)
            .await;
        let (fee_quote, base_fee) = self.fill_fee_in_quote(fill, pair.as_ref(), now_ns).await;
        if allocation.is_none() {
            self.runtime_hedgings
                .positions
                .record_fill_fee(fill, fee_quote)
                .await;
        }
        let reason = if fill.cause == AccountOrderCause::Regular {
            self.order_causes
                .read()
                .await
                .get(&AccountOrderKey {
                    account: fill.account.clone(),
                    market_type: fill.market_type,
                    instrument: fill.instrument.clone(),
                    venue_order_id: fill.venue_order_id.clone(),
                })
                .copied()
                .unwrap_or(AccountOrderCause::Regular)
        } else {
            fill.cause
        };
        let event_id = episode_event_id(
            "fill",
            &fill.account,
            fill.market_type,
            &fill.instrument,
            &fill.fill_id,
        );
        let event_id = allocation.map_or(event_id.clone(), |card| format!("{event_id}:{card}"));
        let episode_id = random_episode_id()?;
        let seed = Episode::open(
            episode_id.clone(),
            owner.hedging.clone(),
            owner.long.clone(),
            owner.short.clone(),
            fill.timestamp_ns,
        );
        let observation = EpisodeFill {
            event_id,
            episode: episode_id.clone(),
            leg,
            fill: fill.clone(),
            scale: Some(owner.scale),
            fee_quote,
            base_fee,
            reason,
        };
        let applied = self.episodes.record_episode_fill(seed, observation).await?;
        if applied.is_some() {
            Ok(EpisodeObservation::Applied)
        } else {
            Ok(EpisodeObservation::DuplicateOrReplay)
        }
    }

    async fn observe_funding(
        &self,
        funding: &FundingPayment,
        now_ns: i64,
    ) -> Result<EpisodeObservation, EpisodeProjectorError> {
        let Some(allocation) = self
            .runtime_hedgings
            .positions
            .funding_allocation(funding)
            .await
        else {
            return Ok(EpisodeObservation::Unmatched);
        };
        let pair = self
            .catalog
            .get(
                funding.account.venue,
                funding.market_type,
                &funding.instrument,
            )
            .await;
        let mut applied = false;
        for share in allocation.shares {
            let Some(episode) =
                episode_at(self.episodes.as_ref(), &share.hedging, funding.timestamp_ns).await?
            else {
                continue;
            };
            let observation = EpisodeFunding {
                revision: allocation.revision,
                event_id: funding_share_event_id(funding, &episode.id, share.leg),
                episode: episode.id.clone(),
                leg: share.leg,
                payment_id: funding.payment_id.clone(),
                asset: funding.asset.clone(),
                amount: share.amount,
                amount_quote: self
                    .amount_in_quote(share.amount, &funding.asset, pair.as_ref(), now_ns)
                    .await,
                timestamp_ns: funding.timestamp_ns,
            };
            applied |= self
                .episodes
                .record_episode_funding(observation)
                .await?
                .is_some();
        }
        Ok(if applied {
            EpisodeObservation::Applied
        } else {
            EpisodeObservation::DuplicateOrReplay
        })
    }

    async fn amount_in_quote(
        &self,
        amount: Decimal,
        asset: &str,
        pair: Option<&PairCatalogEntry>,
        now_ns: i64,
    ) -> Option<Decimal> {
        let pair = pair?;
        asset_in_quote(
            &self.catalog,
            &self.ticks,
            pair.venue,
            pair,
            asset,
            amount,
            None,
            now_ns,
        )
        .await
    }

    async fn fill_fee_in_quote(
        &self,
        fill: &TradeFill,
        pair: Option<&PairCatalogEntry>,
        now_ns: i64,
    ) -> (Option<Decimal>, Decimal) {
        let Some(fee) = fill.fee else {
            return (Some(Decimal::ZERO), Decimal::ZERO);
        };
        let (Some(asset), Some(pair)) = (fill.fee_asset.as_deref(), pair) else {
            return (None, Decimal::ZERO);
        };
        let fee_quote = asset_in_quote(
            &self.catalog,
            &self.ticks,
            fill.account.venue,
            pair,
            asset,
            fee,
            Some(fill.price),
            now_ns,
        )
        .await;
        let base_fee = if asset.eq_ignore_ascii_case(&pair.base_asset) {
            fee
        } else {
            Decimal::ZERO
        };
        (fee_quote, base_fee)
    }
}

#[allow(clippy::too_many_arguments)] // Quote conversion requires the native market and asset context.
async fn asset_in_quote(
    catalog: &PairCatalogStore,
    ticks: &TickStore,
    venue: arb_domain::Venue,
    pair: &PairCatalogEntry,
    asset: &str,
    amount: Decimal,
    own_price: Option<Decimal>,
    now_ns: i64,
) -> Option<Decimal> {
    if asset.eq_ignore_ascii_case(&pair.quote_asset)
        || arb_domain::venue_execution_policy(venue)
            .fee_assets_as_quote
            .contains(&asset)
    {
        return Some(amount);
    }
    if asset.eq_ignore_ascii_case(&pair.base_asset)
        && let Some(price) = own_price
    {
        return amount.checked_mul(price);
    }
    let (_, entries) = catalog.entries().await;
    let conversion = entries.into_iter().find(|entry| {
        entry.venue == venue
            && entry.base_asset.eq_ignore_ascii_case(asset)
            && entry.quote_asset.eq_ignore_ascii_case(&pair.quote_asset)
    })?;
    let price = ticks
        .market_snapshot(conversion.pair_id())
        .await?
        .fresh_latest(TickType::LastPrice, now_ns)?
        .value
        .value();
    amount.checked_mul(price)
}

fn funding_fact_from_episode(episode: &Episode, funding: &EpisodeFunding) -> FundingPayment {
    let leg = match funding.leg {
        EpisodeLeg::Long => &episode.long,
        EpisodeLeg::Short => &episode.short,
    };
    FundingPayment {
        account: arb_domain::AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        },
        market_type: leg.market_type,
        instrument: leg.instrument.clone(),
        payment_id: funding.payment_id.clone(),
        asset: funding.asset.clone(),
        amount: funding.amount,
        timestamp_ns: funding.timestamp_ns,
        source: "episode-history".into(),
    }
}

fn episode_event_id(
    kind: &str,
    account: &arb_domain::AccountScope,
    market_type: arb_domain::MarketType,
    instrument: &str,
    native_id: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(account.venue.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(account.account_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(market_type.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(instrument.as_bytes());
    hasher.update(b"\0");
    hasher.update(native_id.as_bytes());
    format!("ee_{}", hex_prefix(hasher.finalize().as_slice()))
}

fn sort_episode_events(fills: &mut [EpisodeFill], fundings: &mut [EpisodeFunding]) {
    fills.sort_by(|left, right| {
        left.fill
            .timestamp_ns
            .cmp(&right.fill.timestamp_ns)
            .then_with(|| left.fill.fill_id.len().cmp(&right.fill.fill_id.len()))
            .then_with(|| left.fill.fill_id.cmp(&right.fill.fill_id))
    });
    fundings.sort_by(|left, right| {
        left.timestamp_ns
            .cmp(&right.timestamp_ns)
            .then_with(|| left.payment_id.len().cmp(&right.payment_id.len()))
            .then_with(|| left.payment_id.cmp(&right.payment_id))
    });
}

fn random_episode_id() -> Result<String, EpisodeProjectorError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| EpisodeProjectorError::RandomId(error.to_string()))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let encoded = hex::encode(bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &encoded[0..8],
        &encoded[8..12],
        &encoded[12..16],
        &encoded[16..20],
        &encoded[20..32]
    ))
}

fn hex_prefix(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .take(10)
        .flat_map(|byte| {
            [
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 0x0f)]),
            ]
        })
        .collect()
}

#[derive(Debug, Error)]
pub enum EpisodeProjectorError {
    #[error(transparent)]
    Control(#[from] ControlStateError),
    #[error(transparent)]
    Episode(#[from] EpisodeStateError),
    #[error("failed to generate arbitern episode id: {0}")]
    RandomId(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::FUTURES_RATIO_STRATEGY_ID;
    use arb_domain::{
        AccountOrderCause, AccountScope, Adjustment, AdjustmentPage, AdjustmentQuery,
        ClientOrderId, CoinNameMapping, EpisodeFillPage, EpisodeFundingPage, EpisodePage,
        ForcedHedgingReduction, Hedging, HedgingExecutionSettings, HedgingLeg, HedgingPage,
        HedgingQuery, HedgingRecord, HedgingStatus, HedgingTargetUpdate, HedgingUpdate,
        LiquidityRole, MarketFrame, MarketType, MetricDefinition, OrderIntentFact, OrderOwnership,
        OrderSide, PairDefinition, PersistedPairTarget, PositionSide, StoredHedging,
        StrategyDefinition, StrategyPage, StrategyQuery, ThresholdDefinition, TimeInForce,
        TradeFill, Venue,
    };
    use arb_ports::{ControlStateError, ControlStatePort, EpisodeStateError, EpisodeStatePort};
    use async_trait::async_trait;
    use std::collections::HashSet;
    use std::sync::Arc;
    use tokio::sync::{Mutex, mpsc};

    struct ProjectionControl {
        hedgings: Vec<HedgingRecord>,
        reductions: Arc<Mutex<Vec<ForcedHedgingReduction>>>,
    }

    #[async_trait]
    impl ControlStatePort for ProjectionControl {
        async fn insert_strategy(&self, _: StrategyDefinition) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn update_strategy(&self, _: StrategyDefinition) -> Result<bool, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn delete_strategy(&self, _: &str) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn list_strategies(&self) -> Result<Vec<StrategyDefinition>, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn query_strategies(
            &self,
            _: StrategyQuery,
        ) -> Result<StrategyPage, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn load_strategy(
            &self,
            _: &str,
        ) -> Result<Option<StrategyDefinition>, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn insert_metric(&self, _: MetricDefinition) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn update_metric(&self, _: MetricDefinition) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn delete_metric(&self, _: &str) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn list_metrics(&self) -> Result<Vec<MetricDefinition>, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn insert_threshold(&self, _: ThresholdDefinition) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn update_threshold(&self, _: ThresholdDefinition) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn delete_threshold(&self, _: &str) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn list_thresholds(&self) -> Result<Vec<ThresholdDefinition>, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn insert_coin_name_mapping(
            &self,
            _: CoinNameMapping,
        ) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn list_coin_name_mappings(&self) -> Result<Vec<CoinNameMapping>, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn delete_coin_name_mapping(&self, _: &str) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn insert_hedging(&self, _: HedgingRecord) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn update_hedging(
            &self,
            _: HedgingUpdate,
            _: String,
        ) -> Result<StoredHedging, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn rename_hedging(
            &self,
            _: &str,
            _: String,
            _: String,
        ) -> Result<StoredHedging, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn delete_hedging(&self, _: &str) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn load_card_checkpoint(
            &self,
            _: &str,
        ) -> Result<Option<arb_domain::CardCheckpoint>, ControlStateError> {
            Ok(None)
        }
        async fn save_card_checkpoint(
            &self,
            _: &str,
            _: arb_domain::CardCheckpoint,
        ) -> Result<(), ControlStateError> {
            unreachable!()
        }
        async fn apply_card_adjustment(&self, _: &str, _: i64) -> Result<(), ControlStateError> {
            unreachable!()
        }
        async fn list_card_profits(
            &self,
            _: &str,
        ) -> Result<Vec<arb_domain::CardProfit>, ControlStateError> {
            unreachable!()
        }
        async fn insert_card_profit(
            &self,
            _: arb_domain::CardProfit,
        ) -> Result<(), ControlStateError> {
            unreachable!()
        }
        async fn delete_card_profit(&self, _: &str, _: &str) -> Result<(), ControlStateError> {
            unreachable!()
        }

        async fn load_hedging(&self, id: &str) -> Result<Option<HedgingRecord>, ControlStateError> {
            Ok(self
                .hedgings
                .iter()
                .find(|record| record.state.hedging.id == id)
                .cloned())
        }

        async fn list_hedgings(&self) -> Result<Vec<HedgingRecord>, ControlStateError> {
            Ok(self.hedgings.clone())
        }

        async fn query_hedgings(&self, _: HedgingQuery) -> Result<HedgingPage, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn write_hedging_target(
            &self,
            _: HedgingTargetUpdate,
        ) -> Result<bool, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn apply_forced_hedging_reduction(
            &self,
            reduction: ForcedHedgingReduction,
        ) -> Result<Option<StoredHedging>, ControlStateError> {
            self.reductions.lock().await.push(reduction);
            Ok(None)
        }

        async fn list_adjustments(
            &self,
            _: Option<&str>,
            _: u32,
        ) -> Result<Vec<Adjustment>, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn query_adjustments(
            &self,
            _: AdjustmentQuery,
        ) -> Result<AdjustmentPage, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn insert_pair_definition(&self, _: PairDefinition) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn update_pair_definition(&self, _: PairDefinition) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn list_pair_definitions(&self) -> Result<Vec<PairDefinition>, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn delete_pair_definition(&self, _: &str, _: i64) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn list_deleted_pair_definition_ids(&self) -> Result<Vec<String>, ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn upsert_pair_target(
            &self,
            _: PersistedPairTarget,
        ) -> Result<(), ControlStateError> {
            panic!("unused in episode projection test")
        }

        async fn load_pair_target(
            &self,
            _: &str,
        ) -> Result<Option<PersistedPairTarget>, ControlStateError> {
            panic!("unused in episode projection test")
        }
    }

    struct ProjectionEpisodes {
        open: Vec<Episode>,
        fills: Mutex<Vec<EpisodeFill>>,
    }

    #[async_trait]
    impl EpisodeStatePort for ProjectionEpisodes {
        async fn record_episode_fill(
            &self,
            seed: Episode,
            fill: EpisodeFill,
        ) -> Result<Option<Episode>, EpisodeStateError> {
            self.fills.lock().await.push(fill);
            Ok(Some(seed))
        }

        async fn record_episode_funding(
            &self,
            _: EpisodeFunding,
        ) -> Result<Option<Episode>, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn begin_episode_settling(
            &self,
            _: &str,
            _: i64,
        ) -> Result<Option<Episode>, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn append_settling_history(
            &self,
            _: &str,
            _: Vec<EpisodeFill>,
            _: Vec<EpisodeFunding>,
        ) -> Result<(), EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn close_episode(
            &self,
            _: &str,
            _: Decimal,
            _: Decimal,
        ) -> Result<Option<Episode>, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn finalize_episode(
            &self,
            _: Episode,
            _: Vec<EpisodeFill>,
            _: Vec<EpisodeFunding>,
        ) -> Result<Option<Episode>, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn delete_empty_episode(&self, _: &str) -> Result<bool, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn get_episode(&self, _: &str) -> Result<Option<Episode>, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn latest_episode(&self, _: &str) -> Result<Option<Episode>, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn count_episodes(&self, _: &str) -> Result<u64, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn list_episodes(
            &self,
            _: Option<&str>,
            _: &[EpisodeStatus],
            _: u32,
        ) -> Result<Vec<Episode>, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn list_episode_fills(
            &self,
            episode: &str,
            limit: u32,
        ) -> Result<Vec<EpisodeFill>, EpisodeStateError> {
            Ok(self
                .fills
                .lock()
                .await
                .iter()
                .filter(|fill| fill.episode == episode)
                .take(limit as usize)
                .cloned()
                .collect())
        }

        async fn list_episode_fundings(
            &self,
            _: &str,
            _: u32,
        ) -> Result<Vec<EpisodeFunding>, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn query_episodes(
            &self,
            query: EpisodeQuery,
        ) -> Result<EpisodePage, EpisodeStateError> {
            Ok(EpisodePage {
                items: self
                    .open
                    .iter()
                    .filter(|episode| query.statuses.contains(&episode.status))
                    .cloned()
                    .collect(),
                cursor: None,
            })
        }

        async fn query_episode_fills(
            &self,
            _: &str,
            _: EpisodeEventQuery,
        ) -> Result<EpisodeFillPage, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn query_episode_fundings(
            &self,
            _: &str,
            _: EpisodeEventQuery,
        ) -> Result<EpisodeFundingPage, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn query_hedging_fills(
            &self,
            _: &str,
            _: EpisodeEventQuery,
        ) -> Result<EpisodeFillPage, EpisodeStateError> {
            panic!("unused in episode projection test")
        }

        async fn query_hedging_fundings(
            &self,
            _: &str,
            _: EpisodeEventQuery,
        ) -> Result<EpisodeFundingPage, EpisodeStateError> {
            panic!("unused in episode projection test")
        }
    }

    fn projected_leg(account_id: &str) -> HedgingLeg {
        HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: account_id.into(),
        }
    }

    fn projected_hedging(id: &str, long: HedgingLeg) -> HedgingRecord {
        HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: id.into(),
                    long,
                    short: HedgingLeg {
                        venue: Venue::Bybit,
                        market_type: MarketType::UsdmFutures,
                        instrument: format!("ETH{id}USDT"),
                        account_id: format!("short-{id}"),
                    },
                    scale: Decimal::from(2_u32),
                    quantity: Decimal::from(10_u32),
                    status: HedgingStatus::Running,
                    strategy: "none".into(),
                    params: Vec::new(),
                    position_ladder: None,
                    created_at_ns: 1,
                },
                display_name: id.into(),
                keyword: id.into(),
                written_notional: Some(Decimal::from(100_u32)),
            },
            execution: HedgingExecutionSettings::default(),
        }
    }

    fn projected_fill(cause: AccountOrderCause, signed_quantity: Decimal) -> TradeFill {
        TradeFill {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            fill_id: "fill-1".into(),
            venue_order_id: "order-1".into(),
            client_order_id: None,
            signed_quantity,
            price: Decimal::from(100_u32),
            fee_asset: None,
            fee: None,
            liquidity: LiquidityRole::Unknown,
            cause,
            timestamp_ns: 1,
            source: "test".into(),
        }
    }

    fn projected_fill_for_leg(
        cause: AccountOrderCause,
        signed_quantity: Decimal,
        leg: &HedgingLeg,
    ) -> TradeFill {
        let mut fill = projected_fill(cause, signed_quantity);
        fill.account.venue = leg.venue;
        fill.account.account_id = leg.account_id.clone();
        fill.market_type = leg.market_type;
        fill.instrument = leg.instrument.clone();
        fill
    }

    fn projector_for(
        control: Arc<ProjectionControl>,
        episodes: Arc<ProjectionEpisodes>,
    ) -> EpisodeProjector {
        projector_with_runtime(control, episodes, Arc::new(RuntimeHedgingStore::new()))
    }

    fn projector_with_runtime(
        control: Arc<ProjectionControl>,
        episodes: Arc<ProjectionEpisodes>,
        runtime: Arc<RuntimeHedgingStore>,
    ) -> EpisodeProjector {
        EpisodeProjector::new(
            control,
            episodes,
            Arc::new(PairCatalogStore::new()),
            Arc::new(TickStore::new()),
            runtime,
        )
    }

    fn owned_intent(
        hedging: &HedgingRecord,
        episode_leg: EpisodeLeg,
        client_order_id: &str,
    ) -> OrderIntentFact {
        let leg = match episode_leg {
            EpisodeLeg::Long => &hedging.state.hedging.long,
            EpisodeLeg::Short => &hedging.state.hedging.short,
        };
        let side = match episode_leg {
            EpisodeLeg::Long => OrderSide::Buy,
            EpisodeLeg::Short => OrderSide::Sell,
        };
        OrderIntentFact {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            account: AccountScope {
                venue: leg.venue,
                account_id: leg.account_id.clone(),
            },
            intent_id: client_order_id.into(),
            strategy_id: None,
            ownership: Some(OrderOwnership {
                transfer: None,
                hedging: hedging.state.hedging.id.clone(),
                long: hedging.state.hedging.long.clone(),
                short: hedging.state.hedging.short.clone(),
                leg: episode_leg,
                opening: true,
                scale: hedging.state.hedging.scale,
                base_asset: "USDT".into(),
            }),
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            side,
            position_side: match episode_leg {
                EpisodeLeg::Long => PositionSide::Long,
                EpisodeLeg::Short => PositionSide::Short,
            },
            quantity: Decimal::ONE,
            limit_price: Decimal::from(100_u32),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new(client_order_id).unwrap(),
        }
    }

    #[tokio::test]
    async fn unsynchronized_account_is_not_authoritative_dust() {
        let (facts, _receiver) = mpsc::channel(1);
        let mirror = AccountMirror::new(facts);
        let markets = MarketStore::new();
        let ticks = TickStore::new();
        let leg = HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "main".into(),
        };

        assert!(
            !leg_is_dust(
                &mirror,
                &markets,
                &ticks,
                "hedging",
                &leg,
                EpisodeLeg::Long,
                1,
            )
            .await
        );
    }

    #[test]
    fn rebuilt_episode_events_use_arbitern_native_id_tiebreakers() {
        let fill = |event_id: &str, fill_id: &str| EpisodeFill {
            event_id: event_id.into(),
            episode: "episode".into(),
            leg: EpisodeLeg::Long,
            fill: TradeFill {
                account: AccountScope {
                    venue: Venue::Binance,
                    account_id: "main".into(),
                },
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                fill_id: fill_id.into(),
                venue_order_id: "order".into(),
                client_order_id: None,
                signed_quantity: Decimal::ONE,
                price: Decimal::from(100_u32),
                fee_asset: None,
                fee: None,
                liquidity: LiquidityRole::Unknown,
                cause: AccountOrderCause::Regular,
                timestamp_ns: 1_000,
                source: "test".into(),
            },
            scale: None,
            fee_quote: None,
            base_fee: Decimal::ZERO,
            reason: AccountOrderCause::Regular,
        };
        let funding = |event_id: &str, payment_id: &str| EpisodeFunding {
            revision: 0,
            event_id: event_id.into(),
            episode: "episode".into(),
            leg: EpisodeLeg::Long,
            payment_id: payment_id.into(),
            asset: "USDT".into(),
            amount: Decimal::ONE,
            amount_quote: Some(Decimal::ONE),
            timestamp_ns: 1_000,
        };
        let mut fills = vec![fill("a", "10"), fill("z", "2")];
        let mut fundings = vec![funding("a", "10"), funding("z", "2")];

        sort_episode_events(&mut fills, &mut fundings);

        assert_eq!(
            fills
                .iter()
                .map(|event| event.fill.fill_id.as_str())
                .collect::<Vec<_>>(),
            vec!["2", "10"]
        );
        assert_eq!(
            fundings
                .iter()
                .map(|event| event.payment_id.as_str())
                .collect::<Vec<_>>(),
            vec!["2", "10"]
        );
    }

    #[test]
    fn episode_ids_are_random_uuid_v4_values_like_arbitern() {
        let first = random_episode_id().unwrap();
        let second = random_episode_id().unwrap();

        assert_ne!(first, second);
        assert_eq!(first.len(), 36);
        assert_eq!(&first[14..15], "4");
        assert!(matches!(&first[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn episode_event_ids_are_scoped_to_the_account_product_surface() {
        let account = AccountScope {
            venue: Venue::Bybit,
            account_id: "main".into(),
        };
        let spot = episode_event_id("fill", &account, MarketType::Spot, "DOGEUSDT", "exec-1");
        let linear = episode_event_id(
            "fill",
            &account,
            MarketType::UsdmFutures,
            "DOGEUSDT",
            "exec-1",
        );

        assert_ne!(spot, linear);
    }

    #[test]
    fn missing_close_time_uses_arbitern_thirty_second_retry_backoff() {
        let attempted_at = 1_000_000_000;
        assert!(episode_retry_is_backed_off(
            Some(attempted_at),
            attempted_at + EPISODE_FINALIZE_RETRY_NS - 1
        ));
        assert!(!episode_retry_is_backed_off(
            Some(attempted_at),
            attempted_at + EPISODE_FINALIZE_RETRY_NS
        ));
        assert!(!episode_retry_is_backed_off(None, attempted_at));
    }

    #[tokio::test]
    async fn ambiguous_fill_is_archived_without_episode_scale_or_forced_reduction() {
        let long = projected_leg("main");
        let reductions = Arc::new(Mutex::new(Vec::new()));
        let control = Arc::new(ProjectionControl {
            hedgings: vec![
                projected_hedging("hedging-a", long.clone()),
                projected_hedging("hedging-b", long),
            ],
            reductions: Arc::clone(&reductions),
        });
        let episodes = Arc::new(ProjectionEpisodes {
            open: Vec::new(),
            fills: Mutex::new(Vec::new()),
        });
        let projector = projector_for(Arc::clone(&control), Arc::clone(&episodes));
        let fact = AccountFact::Fill(projected_fill(
            AccountOrderCause::AutoDeleveraging,
            -Decimal::ONE,
        ));

        assert_eq!(
            projector.observe(&fact, 2).await.unwrap(),
            EpisodeObservation::Unmatched
        );
        assert!(episodes.fills.lock().await.is_empty());
        assert!(reductions.lock().await.is_empty());
    }

    #[tokio::test]
    async fn forced_allocation_preserves_real_fill_identity_and_splits_fees_per_card() {
        let records = [
            projected_hedging("allocated-a", projected_leg("main")),
            projected_hedging("allocated-b", projected_leg("main")),
        ];
        let control = Arc::new(ProjectionControl {
            hedgings: records.to_vec(),
            reductions: Arc::new(Mutex::new(Vec::new())),
        });
        let episodes = Arc::new(ProjectionEpisodes {
            open: Vec::new(),
            fills: Mutex::new(Vec::new()),
        });
        let projector = projector_for(control, Arc::clone(&episodes));
        projector
            .catalog
            .seed([PairCatalogEntry::new(
                Venue::Binance,
                MarketType::UsdmFutures,
                "BTCUSDT",
                "BTC",
                "USDT",
            )])
            .await;
        let mut fill = projected_fill(AccountOrderCause::AutoDeleveraging, Decimal::from(-3));
        fill.fee_asset = Some("USDT".into());
        fill.fee = Some(Decimal::from(-3));
        let shares = records
            .iter()
            .zip([Decimal::ONE, Decimal::TWO])
            .map(|(record, quantity)| {
                let mut ownership = owned_intent(record, EpisodeLeg::Long, "unused")
                    .ownership
                    .unwrap();
                ownership.opening = false;
                arb_domain::ForcedFillShare {
                    ownership,
                    quantity,
                }
            })
            .collect();
        projector
            .observe_forced_allocation(
                &arb_domain::ForcedFillAllocationFact {
                    fill: fill.clone(),
                    shares,
                    unallocated_quantity: Decimal::ZERO,
                },
                2,
            )
            .await
            .unwrap();
        let projected = episodes.fills.lock().await;
        assert_eq!(projected.len(), 2);
        assert_ne!(projected[0].event_id, projected[1].event_id);
        assert!(
            projected
                .iter()
                .all(|part| part.fill.fill_id == fill.fill_id
                    && part.reason == AccountOrderCause::AutoDeleveraging)
        );
        assert_eq!(projected[0].fill.signed_quantity, -Decimal::ONE);
        assert_eq!(projected[1].fill.signed_quantity, -Decimal::TWO);
        assert_eq!(projected[0].fee_quote, Some(-Decimal::ONE));
        assert_eq!(projected[1].fee_quote, Some(-Decimal::TWO));
    }

    #[tokio::test]
    async fn unique_regular_fill_still_creates_scaled_episode_fact() {
        let hedging = projected_hedging("hedging-regular", projected_leg("main"));
        let reductions = Arc::new(Mutex::new(Vec::new()));
        let control = Arc::new(ProjectionControl {
            hedgings: vec![hedging.clone()],
            reductions: Arc::clone(&reductions),
        });
        let episodes = Arc::new(ProjectionEpisodes {
            open: Vec::new(),
            fills: Mutex::new(Vec::new()),
        });
        let runtime = Arc::new(RuntimeHedgingStore::new());
        let projector = projector_with_runtime(
            Arc::clone(&control),
            Arc::clone(&episodes),
            Arc::clone(&runtime),
        );
        runtime
            .positions
            .register(owned_intent(&hedging, EpisodeLeg::Long, "regular-order"), 1)
            .await;
        let mut fill = projected_fill(AccountOrderCause::Regular, Decimal::ONE);
        fill.client_order_id = Some("regular-order".into());
        let fact = AccountFact::Fill(fill);

        assert_eq!(
            projector.observe(&fact, 2).await.unwrap(),
            EpisodeObservation::Applied
        );
        let fills = episodes.fills.lock().await;
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].scale, Some(hedging.state.hedging.scale));
        assert_eq!(fills[0].reason, AccountOrderCause::Regular);
        assert!(reductions.lock().await.is_empty());
    }

    #[tokio::test]
    async fn unique_adl_fill_still_records_episode_and_forced_reduction() {
        let hedging = projected_hedging("hedging-adl", projected_leg("main"));
        let reductions = Arc::new(Mutex::new(Vec::new()));
        let control = Arc::new(ProjectionControl {
            hedgings: vec![hedging.clone()],
            reductions: Arc::clone(&reductions),
        });
        let episodes = Arc::new(ProjectionEpisodes {
            open: Vec::new(),
            fills: Mutex::new(Vec::new()),
        });
        let projector = projector_for(Arc::clone(&control), Arc::clone(&episodes));
        let fact = AccountFact::Fill(projected_fill(
            AccountOrderCause::AutoDeleveraging,
            -Decimal::ONE,
        ));

        assert_eq!(
            projector.observe(&fact, 2).await.unwrap(),
            EpisodeObservation::Unmatched
        );
        let fills = episodes.fills.lock().await;
        assert!(fills.is_empty());
        drop(fills);
        let reductions = reductions.lock().await;
        assert!(reductions.is_empty());
    }

    #[tokio::test]
    async fn futures_ratio_short_adl_fill_records_episode_without_forced_reduction() {
        let mut hedging = projected_hedging("hedging-fr-adl", projected_leg("main"));
        hedging.state.hedging.strategy = FUTURES_RATIO_STRATEGY_ID.into();
        // The audit's 1/50 example describes the two-symbol quantity case; FR's persisted
        // position-value ratio must stay within its valid range, so this fixture uses 1.
        hedging.state.hedging.quantity = Decimal::ONE;
        hedging.state.hedging.scale = Decimal::ONE;
        hedging.state.hedging.params = vec![
            Some(Decimal::from(100_u32)),
            Some(Decimal::ONE),
            Some(Decimal::from(2_u32)),
            Some(Decimal::ONE),
            None,
        ];
        let reductions = Arc::new(Mutex::new(Vec::new()));
        let control = Arc::new(ProjectionControl {
            hedgings: vec![hedging.clone()],
            reductions: Arc::clone(&reductions),
        });
        let episodes = Arc::new(ProjectionEpisodes {
            open: Vec::new(),
            fills: Mutex::new(Vec::new()),
        });
        let projector = projector_for(Arc::clone(&control), Arc::clone(&episodes));
        let fact = AccountFact::Fill(projected_fill_for_leg(
            AccountOrderCause::AutoDeleveraging,
            Decimal::ONE,
            &hedging.state.hedging.short,
        ));

        assert_eq!(
            projector.observe(&fact, 2).await.unwrap(),
            EpisodeObservation::Unmatched
        );
        let fills = episodes.fills.lock().await;
        assert!(fills.is_empty());
        drop(fills);
        let reductions = reductions.lock().await;
        assert!(reductions.is_empty());
    }

    #[tokio::test]
    async fn known_owner_fill_stays_attributed_after_card_is_disabled() {
        let mut hedging = projected_hedging("hedging-disabled", projected_leg("main"));
        hedging.state.hedging.status = HedgingStatus::Disabled;
        let reductions = Arc::new(Mutex::new(Vec::new()));
        let control = Arc::new(ProjectionControl {
            hedgings: vec![hedging.clone()],
            reductions: Arc::clone(&reductions),
        });
        let episodes = Arc::new(ProjectionEpisodes {
            open: Vec::new(),
            fills: Mutex::new(Vec::new()),
        });
        let runtime = Arc::new(RuntimeHedgingStore::new());
        let projector = projector_with_runtime(
            Arc::clone(&control),
            Arc::clone(&episodes),
            Arc::clone(&runtime),
        );
        runtime
            .positions
            .register(
                owned_intent(&hedging, EpisodeLeg::Long, "disabled-order"),
                1,
            )
            .await;
        let mut fill = projected_fill(AccountOrderCause::Regular, Decimal::ONE);
        fill.client_order_id = Some("disabled-order".into());

        assert_eq!(
            projector
                .observe(&AccountFact::Fill(fill), 2)
                .await
                .unwrap(),
            EpisodeObservation::Applied
        );
        let fills = episodes.fills.lock().await;
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].scale, Some(hedging.state.hedging.scale));
        drop(fills);
        assert!(reductions.lock().await.is_empty());
    }

    #[tokio::test]
    async fn guardian_converts_third_fee_asset_with_fresh_venue_pair() {
        let traded = PairCatalogEntry::new(
            Venue::Binance,
            MarketType::UsdmFutures,
            "BTCUSDT",
            "BTC",
            "USDT",
        );
        let conversion =
            PairCatalogEntry::new(Venue::Binance, MarketType::Spot, "BNBUSDT", "BNB", "USDT");
        let catalog = PairCatalogStore::new();
        catalog.seed([traded.clone(), conversion.clone()]).await;
        let ticks = TickStore::new();
        ticks.reset(HashSet::from([conversion.pair_id()])).await;
        ticks
            .apply(
                MarketFrame::new(
                    conversion.pair_id(),
                    None,
                    1_000,
                    0,
                    [(TickType::LastPrice, Decimal::from(300_u32))],
                )
                .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            asset_in_quote(
                &catalog,
                &ticks,
                Venue::Binance,
                &traded,
                "BNB",
                Decimal::from(2_u32),
                None,
                1_000,
            )
            .await,
            Some(Decimal::from(600_u32))
        );
        assert_eq!(
            asset_in_quote(
                &catalog,
                &ticks,
                Venue::Binance,
                &traded,
                "BNB",
                Decimal::from(-2_i32),
                None,
                1_000,
            )
            .await,
            Some(Decimal::from(-600_i32))
        );
    }
}
