//! Records product anomaly counters and releases rate-limited operator events.
//!
//! The tracker receives typed observations from ingestion and account synchronization. The Core
//! dispatcher owns event delivery. Trading admission is enforced by the owning market or account.

use crate::core_events::{EventPublisher, EventSubject, Judgement};
use arb_domain::{AccountScope, MarketType, Venue, data_anomaly::DataErrorKind};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const EVENT_INTERVAL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnomalyAction {
    Dropped,
    Halted,
    Degraded,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct DataAnomaly {
    pub venue: Venue,
    pub market: MarketType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub field: String,
    pub kind: DataErrorKind,
    pub action: AnomalyAction,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Counts {
    pub dropped: u64,
    pub halted: u64,
    pub degraded: u64,
}

#[derive(Debug, Serialize)]
pub struct ProductAnomalyCounts {
    pub venue: Venue,
    pub market: MarketType,
    #[serde(flatten)]
    pub counts: Counts,
}

#[derive(Default)]
struct State {
    counts: HashMap<(Venue, MarketType), Counts>,
    active: HashSet<DataAnomaly>,
    last_reported: HashMap<DataAnomaly, Instant>,
    accounts: HashMap<AccountScope, HashSet<DataAnomaly>>,
}

#[derive(Default)]
pub struct AnomalyTracker {
    state: Mutex<State>,
    publisher: OnceLock<EventPublisher>,
    dropped_active: AtomicBool,
}

impl AnomalyTracker {
    pub fn install_event_publisher(&self, publisher: EventPublisher) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.publisher.set(publisher).is_ok() {
            for anomaly in &state.active {
                self.publish(anomaly.clone(), false);
            }
        }
    }

    pub fn record(&self, anomaly: DataAnomaly) {
        self.record_at(anomaly, None, Instant::now());
    }

    pub fn record_for_account(&self, anomaly: DataAnomaly, account: &AccountScope) {
        self.record_at(anomaly, Some(account), Instant::now());
    }

    fn record_at(&self, anomaly: DataAnomaly, account: Option<&AccountScope>, now: Instant) {
        let publish = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(account) = account {
                state
                    .accounts
                    .entry(account.clone())
                    .or_default()
                    .insert(anomaly.clone());
            }
            if anomaly.action == AnomalyAction::Dropped {
                self.dropped_active.store(true, Ordering::Release);
            }
            let counts = state
                .counts
                .entry((anomaly.venue, anomaly.market))
                .or_default();
            let count = match anomaly.action {
                AnomalyAction::Dropped => &mut counts.dropped,
                AnomalyAction::Halted => &mut counts.halted,
                AnomalyAction::Degraded => &mut counts.degraded,
            };
            *count = count.saturating_add(1);
            state.active.insert(anomaly.clone());
            let publish = state
                .last_reported
                .get(&anomaly)
                .is_none_or(|previous| now.saturating_duration_since(*previous) >= EVENT_INTERVAL);
            if publish {
                state
                    .last_reported
                    .retain(|_, time| now.saturating_duration_since(*time) < EVENT_INTERVAL);
                state.last_reported.insert(anomaly.clone(), now);
            }
            publish
        };
        if publish {
            self.publish(anomaly, false);
        }
    }

    pub fn clear_account(&self, account: &AccountScope, market: MarketType) {
        let cleared = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(anomalies) = state.accounts.get_mut(account) else {
                return;
            };
            let candidates: Vec<_> = anomalies
                .iter()
                .filter(|anomaly| anomaly.market == market)
                .cloned()
                .collect();
            for anomaly in &candidates {
                anomalies.remove(anomaly);
            }
            if anomalies.is_empty() {
                state.accounts.remove(account);
            }
            candidates
                .into_iter()
                .filter(|anomaly| {
                    !state
                        .accounts
                        .values()
                        .any(|entries| entries.contains(anomaly))
                        && state.active.remove(anomaly)
                })
                .collect::<Vec<_>>()
        };
        for anomaly in cleared {
            self.publish(anomaly, true);
        }
    }

    #[must_use]
    pub fn has_dropped(&self) -> bool {
        self.dropped_active.load(Ordering::Acquire)
    }

    /// Clears anomalies for a successfully decoded observation in the same data path.
    pub fn clear_matching(&self, mut matches: impl FnMut(&DataAnomaly) -> bool) {
        let cleared = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let cleared: Vec<_> = state
                .active
                .iter()
                .filter(|key| matches(key))
                .cloned()
                .collect();
            for key in &cleared {
                state.active.remove(key);
            }
            self.dropped_active.store(
                state
                    .active
                    .iter()
                    .any(|key| key.action == AnomalyAction::Dropped),
                Ordering::Release,
            );
            cleared
        };
        for key in cleared {
            self.publish(key, true);
        }
    }

    fn publish(&self, anomaly: DataAnomaly, cleared: bool) {
        if let Some(publisher) = self.publisher.get() {
            let subject = match &anomaly.symbol {
                Some(symbol) => EventSubject::Instrument {
                    symbol: arb_domain::market_pair(anomaly.venue, anomaly.market, symbol),
                },
                None => EventSubject::MarketProduct,
            };
            let status = if cleared {
                "交易所資料已恢復"
            } else {
                "交易所資料異常"
            };
            let description = format!(
                "{status} {} {} {} {} ({})",
                anomaly.venue.as_str(),
                anomaly.market.as_str(),
                anomaly.symbol.as_deref().unwrap_or(""),
                anomaly.field,
                anomaly.kind.as_str()
            );
            publisher.publish_with_notification(
                subject,
                Judgement::DataAnomaly { anomaly, cleared },
                Some(vec![description]),
            );
        }
    }

    #[must_use]
    pub fn counts(&self) -> Vec<ProductAnomalyCounts> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut counts: Vec<_> = state
            .counts
            .iter()
            .map(|(&(venue, market), &counts)| ProductAnomalyCounts {
                venue,
                market,
                counts,
            })
            .collect();
        counts.sort_unstable_by_key(|product| (product.venue.as_str(), product.market.as_str()));
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_events::EventDispatcher;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn counts_every_observation_and_rate_limits_events_across_recovery() {
        let shutdown = CancellationToken::new();
        let (dispatcher, publisher, stream) = EventDispatcher::start(shutdown.clone()).unwrap();
        let tracker = AnomalyTracker::default();
        tracker.install_event_publisher(publisher);
        let mut events = stream.subscribe(None).unwrap();
        let anomaly = DataAnomaly {
            venue: Venue::Okx,
            market: MarketType::Swap,
            symbol: Some("BTC-USDT-SWAP".into()),
            field: "ctVal".into(),
            kind: DataErrorKind::Missing,
            action: AnomalyAction::Halted,
        };
        let now = Instant::now();
        tracker.record_at(anomaly.clone(), None, now);
        tracker.record_at(anomaly.clone(), None, now);
        tracker.clear_matching(|key| key == &anomaly);
        tracker.record_at(anomaly.clone(), None, now);
        tracker.record_at(anomaly, None, now + EVENT_INTERVAL);
        assert_eq!(tracker.counts()[0].counts.halted, 4);
        for expected in [false, true, false] {
            let event = tokio::time::timeout(Duration::from_secs(1), events.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(
                matches!(event.judgement, Judgement::DataAnomaly { cleared, .. } if cleared == expected)
            );
        }
        shutdown.cancel();
        dispatcher.join().await;
    }
}
