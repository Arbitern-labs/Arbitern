//! Hedging-runtime test doubles for control state, immutable ledger, and Episode ports.
//!
//! The fakes retain the small state needed by the offline strategy fixtures and accept account
//! facts through the same Port boundaries as production. They deliberately do not model database
//! transactions or adapter protocols; persistence and exchange integration belong to app-level
//! and adapter tests.

use arb_domain::{
    AccountPosition, AccountScope, Adjustment, AdjustmentPage, AdjustmentQuery, CoinNameMapping,
    Episode, EpisodeEventQuery, EpisodeFill, EpisodeFillPage, EpisodeFunding, EpisodeFundingPage,
    EpisodePage, EpisodeQuery, EpisodeStatus, ForcedHedgingReduction, HedgingPage, HedgingQuery,
    HedgingRecord, HedgingTargetUpdate, HedgingUpdate, MetricDefinition, PairDefinition,
    PersistedPairTarget, StoredHedging, StrategyDefinition, StrategyPage, StrategyQuery,
    ThresholdDefinition,
};
use arb_ports::{
    AppendOutcome, ControlStateError, ControlStatePort, EpisodeStateError, EpisodeStatePort,
    FillAuditTrail, LedgerReplayQuery, OrderAuditTrail, OwnedOrderRecord, PersistedLedgerEvent,
    PersistenceError, PersistencePort, RecoveredOrder, RestartRecovery,
    card_commands::{CardCommand, CardCommandReceipt, CardCommandRequest},
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tokio::sync::{Mutex, Notify, RwLock};

#[derive(Default)]
pub(crate) struct TestState {
    hedgings: RwLock<HashMap<String, HedgingRecord>>,
    ledger: Mutex<Vec<PersistedLedgerEvent>>,
    next_sequence: AtomicU64,
    pub(super) adjustment_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    pub(super) adjustments: Mutex<Vec<i64>>,
    pub(crate) checkpoints: Mutex<Vec<arb_domain::CardCheckpoint>>,
    pub(crate) pauses: Mutex<Vec<(String, usize)>>,
    pub(crate) episode: RwLock<Option<Episode>>,
    pub(super) fail_next_profit: AtomicBool,
    pub(super) profit_attempts: Mutex<Vec<String>>,
}

impl TestState {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    async fn append_event(&self, event: arb_domain::LedgerEvent) -> AppendOutcome {
        let sequence = self.next_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        self.ledger
            .lock()
            .await
            .push(PersistedLedgerEvent { sequence, event });
        AppendOutcome::Inserted { sequence }
    }
}

fn control_unavailable<T>() -> Result<T, ControlStateError> {
    Err(ControlStateError::Storage(
        "control-state operation is unavailable in hedging fixture".into(),
    ))
}

fn episode_unavailable<T>() -> Result<T, EpisodeStateError> {
    Err(EpisodeStateError::Storage(
        "episode-state operation is unavailable in hedging fixture".into(),
    ))
}

#[async_trait]
impl ControlStatePort for TestState {
    async fn insert_strategy(&self, _: StrategyDefinition) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn update_strategy(&self, _: StrategyDefinition) -> Result<bool, ControlStateError> {
        control_unavailable()
    }

    async fn delete_strategy(&self, _: &str) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn list_strategies(&self) -> Result<Vec<StrategyDefinition>, ControlStateError> {
        control_unavailable()
    }

    async fn query_strategies(&self, _: StrategyQuery) -> Result<StrategyPage, ControlStateError> {
        control_unavailable()
    }

    async fn load_strategy(
        &self,
        _: &str,
    ) -> Result<Option<StrategyDefinition>, ControlStateError> {
        control_unavailable()
    }

    async fn insert_metric(&self, _: MetricDefinition) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn update_metric(&self, _: MetricDefinition) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn delete_metric(&self, _: &str) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn list_metrics(&self) -> Result<Vec<MetricDefinition>, ControlStateError> {
        control_unavailable()
    }

    async fn insert_threshold(&self, _: ThresholdDefinition) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn update_threshold(&self, _: ThresholdDefinition) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn delete_threshold(&self, _: &str) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn list_thresholds(&self) -> Result<Vec<ThresholdDefinition>, ControlStateError> {
        control_unavailable()
    }

    async fn insert_coin_name_mapping(&self, _: CoinNameMapping) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn list_coin_name_mappings(&self) -> Result<Vec<CoinNameMapping>, ControlStateError> {
        control_unavailable()
    }

    async fn delete_coin_name_mapping(&self, _: &str) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn insert_hedging(&self, record: HedgingRecord) -> Result<(), ControlStateError> {
        self.hedgings
            .write()
            .await
            .insert(record.state.hedging.id.clone(), record);
        Ok(())
    }

    async fn update_hedging(
        &self,
        _: HedgingUpdate,
        _: String,
    ) -> Result<StoredHedging, ControlStateError> {
        control_unavailable()
    }

    async fn rename_hedging(
        &self,
        _: &str,
        _: String,
        _: String,
    ) -> Result<StoredHedging, ControlStateError> {
        control_unavailable()
    }

    async fn delete_hedging(&self, id: &str) -> Result<(), ControlStateError> {
        self.hedgings.write().await.remove(id);
        Ok(())
    }

    async fn pause_card(&self, id: &str) -> Result<(), ControlStateError> {
        let checkpoints = self.checkpoints.lock().await.len();
        self.pauses.lock().await.push((id.into(), checkpoints));
        if let Some(record) = self.hedgings.write().await.get_mut(id) {
            record.state.hedging.status = arb_domain::HedgingStatus::Disabled;
        }
        Ok(())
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
        checkpoint: arb_domain::CardCheckpoint,
    ) -> Result<(), ControlStateError> {
        self.checkpoints.lock().await.push(checkpoint);
        Ok(())
    }

    async fn apply_card_adjustment(&self, _: &str, at_ms: i64) -> Result<(), ControlStateError> {
        if let Some((entered, resume)) = self.adjustment_gate.lock().await.take() {
            entered.notify_one();
            resume.notified().await;
        }
        self.adjustments.lock().await.push(at_ms);
        Ok(())
    }

    async fn list_card_profits(
        &self,
        _: &str,
    ) -> Result<Vec<arb_domain::CardProfit>, ControlStateError> {
        Ok(Vec::new())
    }

    async fn insert_card_profit(
        &self,
        profit: arb_domain::CardProfit,
    ) -> Result<(), ControlStateError> {
        self.profit_attempts.lock().await.push(profit.id);
        if self.fail_next_profit.swap(false, Ordering::Relaxed) {
            return control_unavailable();
        }
        Ok(())
    }

    async fn delete_card_profit(&self, _: &str, _: &str) -> Result<(), ControlStateError> {
        Ok(())
    }

    async fn load_hedging(&self, id: &str) -> Result<Option<HedgingRecord>, ControlStateError> {
        Ok(self.hedgings.read().await.get(id).cloned())
    }

    async fn accept_card_command(
        &self,
        request: CardCommandRequest,
    ) -> Result<CardCommandReceipt, ControlStateError> {
        if !matches!(request.action, CardCommand::Enable {}) {
            return control_unavailable();
        }
        let mut hedgings = self.hedgings.write().await;
        let record = hedgings
            .get_mut(&request.card_id)
            .ok_or_else(|| ControlStateError::NotFound(request.card_id.clone()))?;
        record.state.hedging.status = arb_domain::HedgingStatus::Running;
        Ok(CardCommandReceipt {
            command_id: request.command_id,
            fingerprint: request.fingerprint,
            revision: request.expected_revision + 1,
        })
    }

    async fn close_hedging(&self, id: &str) -> Result<StoredHedging, ControlStateError> {
        let mut hedgings = self.hedgings.write().await;
        let record = hedgings
            .get_mut(id)
            .ok_or_else(|| ControlStateError::NotFound(id.into()))?;
        record.state.hedging.quantity = Decimal::ZERO;
        record.state.hedging.status = arb_domain::HedgingStatus::ReduceOnly;
        Ok(record.state.clone())
    }

    async fn list_hedgings(&self) -> Result<Vec<HedgingRecord>, ControlStateError> {
        let mut records = self
            .hedgings
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        records.sort_by(|left, right| left.state.hedging.id.cmp(&right.state.hedging.id));
        Ok(records)
    }

    async fn query_hedgings(&self, _: HedgingQuery) -> Result<HedgingPage, ControlStateError> {
        Ok(HedgingPage {
            items: Vec::new(),
            cursor: None,
        })
    }

    async fn write_hedging_target(
        &self,
        _: HedgingTargetUpdate,
    ) -> Result<bool, ControlStateError> {
        control_unavailable()
    }

    async fn apply_forced_hedging_reduction(
        &self,
        _: ForcedHedgingReduction,
    ) -> Result<Option<StoredHedging>, ControlStateError> {
        control_unavailable()
    }

    async fn list_adjustments(
        &self,
        _: Option<&str>,
        _: u32,
    ) -> Result<Vec<Adjustment>, ControlStateError> {
        control_unavailable()
    }

    async fn query_adjustments(
        &self,
        _: AdjustmentQuery,
    ) -> Result<AdjustmentPage, ControlStateError> {
        control_unavailable()
    }

    async fn insert_pair_definition(&self, _: PairDefinition) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn update_pair_definition(&self, _: PairDefinition) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn list_pair_definitions(&self) -> Result<Vec<PairDefinition>, ControlStateError> {
        control_unavailable()
    }

    async fn delete_pair_definition(&self, _: &str, _: i64) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn list_deleted_pair_definition_ids(&self) -> Result<Vec<String>, ControlStateError> {
        control_unavailable()
    }

    async fn upsert_pair_target(&self, _: PersistedPairTarget) -> Result<(), ControlStateError> {
        control_unavailable()
    }

    async fn load_pair_target(
        &self,
        _: &str,
    ) -> Result<Option<PersistedPairTarget>, ControlStateError> {
        control_unavailable()
    }
}

#[async_trait]
impl PersistencePort for TestState {
    async fn append(
        &self,
        event: arb_domain::LedgerEvent,
    ) -> Result<AppendOutcome, PersistenceError> {
        Ok(self.append_event(event).await)
    }

    async fn append_batch(
        &self,
        events: Vec<arb_domain::LedgerEvent>,
    ) -> Result<Vec<AppendOutcome>, PersistenceError> {
        let mut outcomes = Vec::with_capacity(events.len());
        for event in events {
            outcomes.push(self.append_event(event).await);
        }
        Ok(outcomes)
    }

    async fn replay(
        &self,
        _: &LedgerReplayQuery,
    ) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
        Ok(self.ledger.lock().await.clone())
    }

    async fn recent(&self, limit: u32) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
        let mut events = self.ledger.lock().await.clone();
        events.reverse();
        events.truncate(limit as usize);
        Ok(events)
    }

    async fn audit_order(
        &self,
        account: &AccountScope,
        order_id: &str,
    ) -> Result<OrderAuditTrail, PersistenceError> {
        Ok(OrderAuditTrail {
            account: account.clone(),
            venue_order_id: Some(order_id.into()),
            client_order_id: None,
            events: Vec::new(),
        })
    }

    async fn audit_fill(
        &self,
        account: &AccountScope,
        fill_id: &str,
    ) -> Result<FillAuditTrail, PersistenceError> {
        Ok(FillAuditTrail {
            account: account.clone(),
            fill_id: fill_id.into(),
            events: Vec::new(),
        })
    }

    async fn recover_account(
        &self,
        account: &AccountScope,
    ) -> Result<RestartRecovery, PersistenceError> {
        Ok(RestartRecovery {
            account: account.clone(),
            through_sequence: self.next_sequence.load(Ordering::Relaxed),
            unresolved_orders: Vec::<RecoveredOrder>::new(),
            latest_positions: Vec::<AccountPosition>::new(),
        })
    }

    async fn hedging_orders(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<OwnedOrderRecord>, PersistenceError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl EpisodeStatePort for TestState {
    async fn record_episode_fill(
        &self,
        seed: Episode,
        _: EpisodeFill,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        Ok(Some(seed))
    }

    async fn record_episode_funding(
        &self,
        _: EpisodeFunding,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        Ok(None)
    }

    async fn begin_episode_settling(
        &self,
        _: &str,
        _: i64,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        Ok(None)
    }

    async fn append_settling_history(
        &self,
        _: &str,
        _: Vec<EpisodeFill>,
        _: Vec<EpisodeFunding>,
    ) -> Result<(), EpisodeStateError> {
        Ok(())
    }

    async fn close_episode(
        &self,
        _: &str,
        _: Decimal,
        _: Decimal,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        Ok(None)
    }

    async fn finalize_episode(
        &self,
        _: Episode,
        _: Vec<EpisodeFill>,
        _: Vec<EpisodeFunding>,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        Ok(None)
    }

    async fn delete_empty_episode(&self, _: &str) -> Result<bool, EpisodeStateError> {
        Ok(false)
    }

    async fn get_episode(&self, id: &str) -> Result<Option<Episode>, EpisodeStateError> {
        Ok(self
            .episode
            .read()
            .await
            .as_ref()
            .filter(|episode| episode.id == id)
            .cloned())
    }

    async fn latest_episode(&self, _: &str) -> Result<Option<Episode>, EpisodeStateError> {
        Ok(None)
    }

    async fn count_episodes(&self, _: &str) -> Result<u64, EpisodeStateError> {
        Ok(0)
    }

    async fn list_episodes(
        &self,
        _: Option<&str>,
        _: &[EpisodeStatus],
        _: u32,
    ) -> Result<Vec<Episode>, EpisodeStateError> {
        Ok(Vec::new())
    }

    async fn list_episode_fills(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<EpisodeFill>, EpisodeStateError> {
        Ok(Vec::new())
    }

    async fn list_episode_fundings(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<EpisodeFunding>, EpisodeStateError> {
        Ok(Vec::new())
    }

    async fn query_episodes(&self, _: EpisodeQuery) -> Result<EpisodePage, EpisodeStateError> {
        Ok(EpisodePage {
            items: Vec::new(),
            cursor: None,
        })
    }

    async fn query_episode_fills(
        &self,
        _: &str,
        _: EpisodeEventQuery,
    ) -> Result<EpisodeFillPage, EpisodeStateError> {
        Ok(EpisodeFillPage {
            items: Vec::new(),
            cursor: None,
        })
    }

    async fn query_episode_fundings(
        &self,
        _: &str,
        _: EpisodeEventQuery,
    ) -> Result<EpisodeFundingPage, EpisodeStateError> {
        Ok(EpisodeFundingPage {
            items: Vec::new(),
            cursor: None,
        })
    }

    async fn query_hedging_fills(
        &self,
        _: &str,
        _: EpisodeEventQuery,
    ) -> Result<EpisodeFillPage, EpisodeStateError> {
        episode_unavailable()
    }

    async fn query_hedging_fundings(
        &self,
        _: &str,
        _: EpisodeEventQuery,
    ) -> Result<EpisodeFundingPage, EpisodeStateError> {
        episode_unavailable()
    }
}
