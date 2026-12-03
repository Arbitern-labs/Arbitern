//! Typed judgement output and bounded, process-local Core event delivery.
//!
//! Producers offer observations without waiting. A background owner assigns cursors and maintains
//! replay. HTTP authentication, subject filtering and WebSocket framing belong to the adapter.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use arb_domain::{EpisodeLeg, FormulaDimension, Venue};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

pub(crate) const CAPACITY: usize = 4096;

#[derive(Debug)]
pub enum EventSubject {
    Card {
        card_id: String,
    },
    Instrument {
        symbol: String,
    },
    MarketProduct,
    /// The process-wide self-check completion stream. Access is controlled by the
    /// dedicated operator scope rather than a card or instrument grant.
    SelfCheck,
}

#[derive(Debug)]
pub enum Judgement {
    Threshold {
        threshold_id: String,
        limit: Decimal,
        unit: FormulaDimension,
    },
    PriceAlert(crate::CardPriceAlertEvent),
    DataAnomaly {
        anomaly: crate::anomaly_tracker::DataAnomaly,
        cleared: bool,
    },
    Risk {
        block_open: bool,
        force_reduce: bool,
        reason_code: &'static str,
    },
    StopLoss {
        triggered_at_ms: i64,
        value: Decimal,
        limit: Decimal,
        unit: &'static str,
    },
    FxBlocked {
        base: String,
        quote: String,
        reason_code: &'static str,
    },
    FxCleared {
        base: String,
        quote: String,
        reason_code: &'static str,
    },
    Halted {
        trading_status: arb_domain::InstrumentTradingStatus,
    },
    Resumed {
        trading_status: arb_domain::InstrumentTradingStatus,
    },
    ExecutionFailed {
        leg: EpisodeLeg,
        phase: &'static str,
        reason_code: &'static str,
    },
    StopTrade {
        stopped: bool,
        reason_code: &'static str,
    },
    /// A completed self-check report. The wire status is intentionally derived from
    /// `failed_checks` so producers cannot disagree with the report summary.
    SelfCheckCompleted {
        run_id: String,
        failed_checks: usize,
        venues_failed: Vec<Venue>,
    },
}

struct Input {
    subject: EventSubject,
    judgement: Judgement,
    notification_lines: Option<Vec<String>>,
    occurred_at_ms: i64,
}

#[derive(Debug)]
pub struct CoreEvent {
    pub id: String,
    pub cursor: String,
    pub occurred_at_ms: i64,
    pub subject: EventSubject,
    pub judgement: Judgement,
    pub notification_lines: Option<Vec<String>>,
}

#[derive(Default)]
struct Ingress {
    dropped: AtomicU64,
    gap: Notify,
}

#[derive(Clone)]
pub struct EventPublisher {
    tx: mpsc::Sender<(u64, Input)>,
    ingress: Arc<Ingress>,
}

impl EventPublisher {
    #[cfg(test)]
    pub(crate) fn full_for_test() -> (Self, impl Sized) {
        let (tx, rx) = mpsc::channel(1);
        let publisher = Self {
            tx,
            ingress: Arc::default(),
        };
        publisher.card(
            "filler",
            Judgement::StopTrade {
                stopped: true,
                reason_code: "fixture",
            },
        );
        (publisher, rx)
    }

    pub fn card(&self, card_id: &str, judgement: Judgement) {
        self.card_at(card_id, judgement, event_time_ms());
    }

    pub(crate) fn card_at(&self, card_id: &str, judgement: Judgement, occurred_at_ms: i64) {
        self.offer(Input {
            subject: EventSubject::Card {
                card_id: card_id.into(),
            },
            judgement,
            notification_lines: None,
            occurred_at_ms,
        });
    }

    pub fn publish(&self, subject: EventSubject, judgement: Judgement) {
        self.publish_with_notification(subject, judgement, None);
    }

    pub(crate) fn publish_with_notification(
        &self,
        subject: EventSubject,
        judgement: Judgement,
        notification_lines: Option<Vec<String>>,
    ) {
        self.offer(Input {
            subject,
            judgement,
            notification_lines,
            occurred_at_ms: event_time_ms(),
        });
    }

    fn offer(&self, input: Input) {
        let epoch = self.ingress.dropped.load(Ordering::Acquire);
        if let Err(mpsc::error::TrySendError::Full(_)) = self.tx.try_send((epoch, input)) {
            self.record_drops(1);
        }
    }

    pub(crate) fn record_drops(&self, count: u64) {
        self.ingress.dropped.fetch_add(count, Ordering::AcqRel);
        self.ingress.gap.notify_one();
    }

    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.ingress.dropped.load(Ordering::Acquire)
    }
}

pub(crate) fn event_time_ms() -> i64 {
    crate::runtime_support::unix_timestamp_ns().unwrap_or_default() / 1_000_000
}

struct Replay {
    generation: u64,
    head: u64,
    boundary: String,
    events: VecDeque<Arc<CoreEvent>>,
}

struct Shared {
    replay: Mutex<Replay>,
    ingress: Arc<Ingress>,
    instance: String,
}

fn cursor_for(instance: &str, generation: u64, seq: u64) -> String {
    let mut hash = Sha256::new();
    hash.update(instance.as_bytes());
    hash.update(generation.to_be_bytes());
    hash.update(seq.to_be_bytes());
    format!("{:x}", hash.finalize())
}

#[derive(Clone)]
pub struct EventStream {
    shared: Arc<Shared>,
    changed: watch::Receiver<()>,
}

pub struct EventDispatcher {
    task: JoinHandle<()>,
}

impl EventDispatcher {
    /// # Errors
    /// Returns an error if a process-unique cursor namespace cannot be generated.
    pub fn start(
        shutdown: CancellationToken,
    ) -> anyhow::Result<(Self, EventPublisher, EventStream)> {
        let instance = crate::runtime_support::random_resource_id()?;
        let ingress = Arc::new(Ingress::default());
        let shared = Arc::new(Shared {
            replay: Mutex::new(Replay {
                generation: 0,
                head: 0,
                boundary: cursor_for(&instance, 0, 0),
                events: VecDeque::with_capacity(CAPACITY),
            }),
            ingress: ingress.clone(),
            instance,
        });
        let (tx, mut rx) = mpsc::channel::<(u64, Input)>(CAPACITY);
        let (changed, subscriber) = watch::channel(());
        let stream = EventStream {
            shared: shared.clone(),
            changed: subscriber,
        };
        let task = tokio::spawn(async move {
            loop {
                let item = tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    () = ingress.gap.notified() => None,
                    item = rx.recv() => match item {
                        Some(item) => Some(item),
                        None => break,
                    },
                };
                {
                    let Ok(mut replay) = shared.replay.lock() else {
                        break;
                    };
                    let mut generation = ingress.dropped.load(Ordering::Acquire);
                    let item = item.and_then(|(epoch, input)| {
                        if epoch == generation {
                            Some(input)
                        } else {
                            // An offer can enqueue its old epoch after subscribers have resynced.
                            generation = ingress.dropped.fetch_add(1, Ordering::AcqRel) + 1;
                            None
                        }
                    });
                    if replay.generation != generation {
                        replay.events.clear();
                        replay.generation = generation;
                        replay.head = 0;
                        replay.boundary = cursor_for(&shared.instance, generation, 0);
                    }
                    if let Some(input) = item {
                        replay.head += 1;
                        let cursor = cursor_for(&shared.instance, generation, replay.head);
                        let event = Arc::new(CoreEvent {
                            id: cursor.clone(),
                            cursor,
                            subject: input.subject,
                            judgement: input.judgement,
                            notification_lines: input.notification_lines,
                            occurred_at_ms: input.occurred_at_ms,
                        });
                        if replay.events.len() == CAPACITY
                            && let Some(oldest) = replay.events.pop_front()
                        {
                            replay.boundary.clone_from(&oldest.cursor);
                        }
                        replay.events.push_back(event);
                    }
                }
                changed.send_replace(());
            }
        });
        Ok((
            Self { task },
            EventPublisher {
                tx,
                ingress: stream.shared.ingress.clone(),
            },
            stream,
        ))
    }

    pub async fn join(self) {
        let _ = self.task.await;
    }
}

#[derive(Debug)]
pub struct ResyncRequired;

pub struct EventSubscription {
    stream: EventStream,
    generation: u64,
    seq: u64,
    cursor: String,
}

impl EventStream {
    /// # Errors
    /// Rejects cursors from another process, generation or retained window.
    pub fn subscribe(&self, cursor: Option<&str>) -> Result<EventSubscription, ResyncRequired> {
        let replay = self.shared.replay.lock().map_err(|_| ResyncRequired)?;
        let generation = self.shared.ingress.dropped.load(Ordering::Acquire);
        let (seq, cursor) = match cursor {
            Some(cursor) if generation == replay.generation => (
                replay.find(cursor).ok_or(ResyncRequired)?,
                cursor.to_owned(),
            ),
            Some(_) => return Err(ResyncRequired),
            None if generation != replay.generation => {
                (0, cursor_for(&self.shared.instance, generation, 0))
            }
            None => (replay.head, replay.latest_cursor().to_owned()),
        };
        Ok(EventSubscription {
            stream: self.clone(),
            generation,
            seq,
            cursor,
        })
    }
}

impl Replay {
    fn latest_cursor(&self) -> &str {
        self.events
            .back()
            .map_or(&self.boundary, |event| &event.cursor)
    }

    fn find(&self, cursor: &str) -> Option<u64> {
        let boundary = self.head - u64::try_from(self.events.len()).unwrap();
        if cursor == self.boundary {
            return Some(boundary);
        }
        self.events
            .iter()
            .position(|event| event.cursor == cursor)
            .map(|offset| boundary + u64::try_from(offset).unwrap() + 1)
    }

    fn contains(&self, seq: u64) -> bool {
        seq <= self.head && self.head - seq <= u64::try_from(self.events.len()).unwrap()
    }
}

impl EventSubscription {
    #[must_use]
    pub fn cursor(&self) -> &str {
        &self.cursor
    }

    /// # Errors
    /// A gap or an expired window requires a fresh subscription.
    pub async fn next(&mut self) -> Result<Option<Arc<CoreEvent>>, ResyncRequired> {
        loop {
            self.stream.changed.borrow_and_update();
            {
                let shared = &self.stream.shared;
                let replay = shared.replay.lock().map_err(|_| ResyncRequired)?;
                if self.generation != shared.ingress.dropped.load(Ordering::Acquire) {
                    return Err(ResyncRequired);
                }
                if replay.generation == self.generation {
                    if !replay.contains(self.seq) {
                        return Err(ResyncRequired);
                    }
                    let remaining =
                        usize::try_from(replay.head - self.seq).map_err(|_| ResyncRequired)?;
                    if remaining != 0 {
                        let event = replay
                            .events
                            .get(replay.events.len() - remaining)
                            .ok_or(ResyncRequired)?
                            .clone();
                        self.seq += 1;
                        self.cursor.clone_from(&event.cursor);
                        return Ok(Some(event));
                    }
                }
            }
            if self.stream.changed.changed().await.is_err() {
                return Ok(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop() -> Judgement {
        Judgement::StopTrade {
            stopped: true,
            reason_code: "test",
        }
    }

    #[tokio::test]
    async fn replay_hands_off_to_live_and_rejects_evicted_or_restarted_cursor() {
        let stop_task = CancellationToken::new();
        let (dispatcher, publisher, stream) = EventDispatcher::start(stop_task.clone()).unwrap();
        let mut live = stream.subscribe(None).unwrap();
        let start = live.cursor().to_owned();
        let mut lagging = stream.subscribe(Some(&start)).unwrap();
        publisher.card("first", stop());
        let first = live.next().await.unwrap().unwrap();
        let mut resumed = stream.subscribe(Some(&start)).unwrap();
        assert_eq!(resumed.next().await.unwrap().unwrap().id, first.id);
        publisher.card("second", stop());
        let second = resumed.next().await.unwrap().unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(live.next().await.unwrap().unwrap().id, second.id);

        for _ in 2..=CAPACITY {
            publisher.card("new", stop());
            live.next().await.unwrap().unwrap();
        }
        assert_eq!(publisher.dropped(), 0);
        assert!(stream.subscribe(Some(&start)).is_err());
        assert!(stream.subscribe(Some(&first.cursor)).is_ok());
        assert!(lagging.next().await.is_err());

        let (other, _, restarted) = EventDispatcher::start(stop_task.clone()).unwrap();
        assert!(restarted.subscribe(Some(live.cursor())).is_err());
        stop_task.cancel();
        dispatcher.join().await;
        other.join().await;
    }

    #[tokio::test]
    async fn full_ingress_invalidates_connected_and_reconnecting_readers() {
        let shutdown = CancellationToken::new();
        let (dispatcher, publisher, stream) = EventDispatcher::start(shutdown.clone()).unwrap();
        let mut old = stream.subscribe(None).unwrap();
        let cursor = old.cursor().to_owned();
        // The current-thread dispatcher cannot drain this synchronous burst.
        for _ in 0..=CAPACITY {
            publisher.card("before-loss", stop());
        }
        assert_eq!(publisher.dropped(), 1);
        assert!(old.next().await.is_err());
        assert!(stream.subscribe(Some(&cursor)).is_err());

        let mut during_drain = stream.subscribe(None).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while publisher.tx.capacity() < CAPACITY {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(publisher.dropped(), u64::try_from(CAPACITY).unwrap() + 1);
        assert!(during_drain.next().await.is_err());
        let mut fresh = stream.subscribe(None).unwrap();
        let fresh_cursor = fresh.cursor().to_owned();
        publisher.card("after-loss", stop());
        let event = fresh.next().await.unwrap().unwrap();
        assert!(
            matches!(&event.subject, EventSubject::Card { card_id } if card_id == "after-loss")
        );
        assert!(stream.subscribe(Some(&fresh_cursor)).is_ok());
        shutdown.cancel();
        dispatcher.join().await;
    }

    #[tokio::test]
    async fn late_offer_from_previous_epoch_invalidates_resubscribed_reader() {
        let shutdown = CancellationToken::new();
        let (dispatcher, publisher, stream) = EventDispatcher::start(shutdown.clone()).unwrap();
        let mut original = stream.subscribe(None).unwrap();
        let epoch = publisher.dropped();
        publisher.record_drops(1);
        assert!(original.next().await.is_err());
        let mut current = stream.subscribe(None).unwrap();
        let cursor = current.cursor().to_owned();

        // Resume an offer that sampled its epoch before the gap.
        publisher
            .tx
            .try_send((
                epoch,
                Input {
                    subject: EventSubject::Card {
                        card_id: "late".into(),
                    },
                    judgement: stop(),
                    notification_lines: None,
                    occurred_at_ms: 1,
                },
            ))
            .ok()
            .unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), current.next())
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(publisher.dropped(), 2);
        assert!(stream.subscribe(Some(&cursor)).is_err());

        let mut fresh = stream.subscribe(None).unwrap();
        publisher.card("new", stop());
        let event = fresh.next().await.unwrap().unwrap();
        assert!(matches!(&event.subject, EventSubject::Card { card_id } if card_id == "new"));
        shutdown.cancel();
        dispatcher.join().await;
    }
}
