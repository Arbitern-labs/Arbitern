//! 已提交实时行情的轻量版本通知与按 `PairId` 管理的变化订阅 Hub。
//!
//! 输入是 `TickStore` 成功提交后的版本与原始帧，输出普通消费者可合并的 watch 唤醒，以及仅为
//! 明确历史 owner 按需创建的有界逐帧流；帧存储、TTL、可靠回放、订阅 owner 和策略计算不属于本模块。

use arb_domain::{MarketFrame, PairId};
use std::collections::{HashMap, HashSet};
use tokio::sync::{RwLock, broadcast, watch};

const EXACT_FRAME_CAPACITY: usize = 16_384;

/// Lightweight receipt proving that a frame has already advanced [`crate::TickStore`].
///
/// It intentionally carries no prices or quantities. A downstream evaluator uses the
/// `pair_id` as a wake-up key and reads the latest atomic snapshot from the store.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct MarketUpdate {
    pair_id: PairId,
    frame_version: u64,
}

impl MarketUpdate {
    pub(crate) const fn initial(pair_id: PairId) -> Self {
        Self {
            pair_id,
            frame_version: 0,
        }
    }

    pub(crate) const fn applied(pair_id: PairId, frame_version: u64) -> Self {
        Self {
            pair_id,
            frame_version,
        }
    }

    #[must_use]
    pub const fn pair_id(self) -> PairId {
        self.pair_id
    }

    #[must_use]
    pub const fn frame_version(self) -> u64 {
        self.frame_version
    }

    #[must_use]
    pub const fn is_initial(self) -> bool {
        self.frame_version == 0
    }
}

/// One committed frame retained in order for consumers that must inspect transient extrema.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct CommittedMarketFrame {
    update: MarketUpdate,
    frame: MarketFrame,
}

impl CommittedMarketFrame {
    #[must_use]
    pub const fn update(self) -> MarketUpdate {
        self.update
    }

    #[must_use]
    pub const fn frame(self) -> MarketFrame {
        self.frame
    }
}

/// Per-market latest-version notification hub.
///
/// Each `PairId` owns one Tokio watch channel. Rapid updates are deliberately coalesced:
/// receivers observe the latest committed version and then read data from `TickStore`. Exact
/// frame channels are allocated lazily only while an explicit consumer requests one.
pub struct MarketChangeHub {
    senders: RwLock<HashMap<PairId, watch::Sender<MarketUpdate>>>,
    exact_senders: RwLock<HashMap<PairId, broadcast::Sender<CommittedMarketFrame>>>,
}

impl MarketChangeHub {
    #[must_use]
    pub fn new() -> Self {
        Self {
            senders: RwLock::new(HashMap::new()),
            exact_senders: RwLock::new(HashMap::new()),
        }
    }

    /// Replaces the registered market set and closes receivers for the previous generation.
    ///
    /// Startup calls this before any producer can publish. Runtime subscription changes must
    /// coordinate the same complete active set with `TickStore` before admitting new frames.
    pub async fn reset(&self, active: HashSet<PairId>) {
        let senders = active
            .into_iter()
            .map(|pair_id| {
                let (sender, _receiver) = watch::channel(MarketUpdate::initial(pair_id));
                (pair_id, sender)
            })
            .collect();
        *self.senders.write().await = senders;
        self.exact_senders.write().await.clear();
    }

    /// Applies a runtime subscription change while preserving receivers for retained markets.
    pub async fn reconcile_active(&self, active: HashSet<PairId>) {
        let mut senders = self.senders.write().await;
        senders.retain(|pair_id, _| active.contains(pair_id));
        for pair_id in active {
            senders.entry(pair_id).or_insert_with(|| {
                let (sender, _receiver) = watch::channel(MarketUpdate::initial(pair_id));
                sender
            });
        }
        let active = senders.keys().copied().collect::<HashSet<_>>();
        drop(senders);
        self.exact_senders
            .write()
            .await
            .retain(|pair_id, _| active.contains(pair_id));
    }

    /// Subscribes to the latest committed version for one active market.
    pub async fn subscribe(&self, pair_id: PairId) -> Option<watch::Receiver<MarketUpdate>> {
        self.senders
            .read()
            .await
            .get(&pair_id)
            .map(watch::Sender::subscribe)
    }

    /// Subscribes to every committed frame for one explicitly selected active market.
    ///
    /// Unlike [`Self::subscribe`], this bounded broadcast stream does not deliberately collapse
    /// intermediate frames. It is created lazily, so unmonitored markets pay no frame-buffer cost.
    pub async fn subscribe_frames(
        &self,
        pair_id: PairId,
    ) -> Option<broadcast::Receiver<CommittedMarketFrame>> {
        if !self.senders.read().await.contains_key(&pair_id) {
            return None;
        }
        let mut senders = self.exact_senders.write().await;
        let sender = senders.entry(pair_id).or_insert_with(|| {
            let (sender, _) = broadcast::channel(EXACT_FRAME_CAPACITY);
            sender
        });
        Some(sender.subscribe())
    }

    pub(crate) async fn publish(&self, update: MarketUpdate) -> bool {
        let senders = self.senders.read().await;
        let Some(sender) = senders.get(&update.pair_id()) else {
            return false;
        };
        sender.send_replace(update);
        true
    }

    pub(crate) async fn publish_frame(&self, update: MarketUpdate, frame: MarketFrame) -> bool {
        if !self.publish(update).await {
            return false;
        }
        if let Some(sender) = self.exact_senders.read().await.get(&update.pair_id()) {
            let _ = sender.send(CommittedMarketFrame { update, frame });
        }
        true
    }
}

impl Default for MarketChangeHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reconciliation_preserves_retained_receivers_and_adds_new_pairs() {
        let hub = MarketChangeHub::new();
        let retained = PairId(1);
        let added = PairId(2);
        hub.reset(HashSet::from([retained])).await;
        let mut receiver = hub.subscribe(retained).await.unwrap();

        hub.reconcile_active(HashSet::from([retained, added])).await;
        assert!(hub.subscribe(added).await.is_some());
        assert!(hub.publish(MarketUpdate::applied(retained, 7)).await);
        receiver.changed().await.unwrap();
        assert_eq!(receiver.borrow().frame_version(), 7);

        hub.reconcile_active(HashSet::from([added])).await;
        assert!(!hub.publish(MarketUpdate::applied(retained, 8)).await);
        assert!(receiver.changed().await.is_err());
    }

    #[tokio::test]
    async fn exact_subscription_retains_intermediate_committed_frames() {
        let hub = MarketChangeHub::new();
        let pair_id = PairId(1);
        hub.reset(HashSet::from([pair_id])).await;
        let mut frames = hub.subscribe_frames(pair_id).await.unwrap();
        for sequence in 1..=3 {
            let frame = MarketFrame::new(
                pair_id,
                Some(sequence),
                i64::try_from(sequence).unwrap(),
                0,
                [(arb_domain::TickType::BidPrice, sequence.into())],
            )
            .unwrap();
            assert!(
                hub.publish_frame(MarketUpdate::applied(pair_id, sequence), frame)
                    .await
            );
        }

        for sequence in 1..=3 {
            let observed = frames.recv().await.unwrap();
            assert_eq!(observed.update().frame_version(), sequence);
            assert_eq!(observed.frame().source_sequence(), Some(sequence));
        }
    }
}
