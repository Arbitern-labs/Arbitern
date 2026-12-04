//! Hedging-runtime test doubles for control state, immutable ledger, and Episode ports.
//!
//! The fakes retain the small state needed by the offline strategy fixtures and accept account
//! facts through the same Port boundaries as production. They deliberately do not model database
//! transactions or adapter protocols; persistence and exchange integration belong to app-level
//! and adapter tests.

use arb_domain::{
    AccountPosition, AccountScope, Episode, EpisodeEventQuery, EpisodeFill, EpisodeFillPage,
    EpisodeFunding, EpisodeFundingPage, EpisodePage, EpisodeQuery, EpisodeStatus,
};
use arb_ports::{
    AppendOutcome, EpisodeStateError, EpisodeStatePort, FillAuditTrail, LedgerReplayQuery,
    OrderAuditTrail, OwnedOrderRecord, PersistedLedgerEvent, PersistenceError, PersistencePort,
    RecoveredOrder, RestartRecovery,
};
use arb_test_support::ControlStateFake;
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{Mutex, RwLock};

pub(crate) struct TestState {
    pub(crate) control: Arc<ControlStateFake>,
    ledger: Mutex<Vec<PersistedLedgerEvent>>,
    next_sequence: AtomicU64,
    pub(crate) episode: RwLock<Option<Episode>>,
}

impl TestState {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            control: Arc::new(ControlStateFake::with_runtime_cards()),
            ledger: Mutex::default(),
            next_sequence: AtomicU64::default(),
            episode: RwLock::default(),
        })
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

fn episode_unavailable<T>() -> Result<T, EpisodeStateError> {
    Err(EpisodeStateError::Storage(
        "episode-state operation is unavailable in hedging fixture".into(),
    ))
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
