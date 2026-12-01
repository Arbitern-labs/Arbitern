//! 统一实时行情从 `MarketFrame` 提交到 `TickStore` 再发布变化通知的顺序边界。
//!
//! 本模块接收 Adapter Consumer 已归一化的单帧行情，输出已提交的可选 `MarketUpdate`，并在提交后
//! 发布普通合并通知及按需逐帧流；队列消费、协议解析、订阅管理、TTL 读取和策略求值不属于本模块。

use crate::latency_metrics::{Counter, Metric, count, record_duration};
use crate::{MarketChangeHub, MarketUpdate, TickStore};
use arb_domain::MarketFrame;
use std::sync::Arc;
use std::time::Instant;

/// Application service that commits a normalized frame before publishing its wake-up signal.
///
/// Production consumers should enter the market-state path through this type so a receiver can
/// never observe a notification for a version that has not been committed to `TickStore`.
pub struct MarketIngestor {
    store: Arc<TickStore>,
    changes: Arc<MarketChangeHub>,
}

impl MarketIngestor {
    #[must_use]
    pub const fn new(store: Arc<TickStore>, changes: Arc<MarketChangeHub>) -> Self {
        Self { store, changes }
    }

    /// Applies one frame and publishes both notification forms only after the store write completes.
    pub async fn handle(&self, frame: MarketFrame) -> Option<MarketUpdate> {
        self.handle_dequeued(frame, Instant::now(), false).await
    }

    pub(crate) async fn handle_dequeued(
        &self,
        frame: MarketFrame,
        dequeued_at: Instant,
        derived: bool,
    ) -> Option<MarketUpdate> {
        let group = frame.pair_id.0;
        let (attempt, inactive, metric) = if derived {
            (
                Counter::DerivedAttempts,
                Counter::DerivedInactive,
                Metric::DerivedDequeueToWrite,
            )
        } else {
            (
                Counter::NativeAttempts,
                Counter::NativeInactive,
                Metric::DequeueToWrite,
            )
        };
        count(group, attempt);
        let Some(update) = self.store.apply(frame).await else {
            count(group, inactive);
            return None;
        };
        record_duration(group, metric, dequeued_at.elapsed());
        let _registered = self.changes.publish_frame(update, frame).await;
        Some(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{PairId, TickType};
    use rust_decimal::Decimal;
    use std::collections::HashSet;

    fn frame(pair_id: PairId, price: i64) -> MarketFrame {
        MarketFrame::new(
            pair_id,
            None,
            price,
            0,
            [
                (TickType::BidPrice, Decimal::new(price, 1)),
                (TickType::AskPrice, Decimal::new(price + 1, 1)),
            ],
        )
        .unwrap()
    }

    #[tokio::test]
    async fn publishes_only_after_the_snapshot_is_readable() {
        let pair_id = PairId(17);
        let store = Arc::new(TickStore::new());
        store.reset(HashSet::from([pair_id])).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(HashSet::from([pair_id])).await;
        let mut updates = changes.subscribe(pair_id).await.unwrap();
        let ingestor = MarketIngestor::new(Arc::clone(&store), changes);

        let committed = ingestor.handle(frame(pair_id, 1_000)).await.unwrap();
        updates.changed().await.unwrap();
        let observed = *updates.borrow_and_update();
        let snapshot = store.market_snapshot(pair_id).await.unwrap();

        assert_eq!(observed, committed);
        assert_eq!(snapshot.frame_version, observed.frame_version());
    }

    #[tokio::test]
    async fn coalesces_wakeups_to_the_latest_committed_version() {
        let pair_id = PairId(23);
        let store = Arc::new(TickStore::new());
        store.reset(HashSet::from([pair_id])).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(HashSet::from([pair_id])).await;
        let mut updates = changes.subscribe(pair_id).await.unwrap();
        let ingestor = MarketIngestor::new(Arc::clone(&store), changes);

        ingestor.handle(frame(pair_id, 1_000)).await.unwrap();
        ingestor.handle(frame(pair_id, 1_010)).await.unwrap();
        ingestor.handle(frame(pair_id, 1_020)).await.unwrap();

        updates.changed().await.unwrap();
        let observed = *updates.borrow_and_update();
        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        assert_eq!(observed.frame_version(), 3);
        assert_eq!(snapshot.frame_version, 3);
    }

    #[tokio::test]
    async fn preserves_rapid_frames_for_exact_subscribers() {
        let pair_id = PairId(23);
        let store = Arc::new(TickStore::new());
        store.reset(HashSet::from([pair_id])).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(HashSet::from([pair_id])).await;
        let mut frames = changes.subscribe_frames(pair_id).await.unwrap();
        let ingestor = MarketIngestor::new(store, changes);

        ingestor.handle(frame(pair_id, 1_000)).await.unwrap();
        ingestor.handle(frame(pair_id, 1_010)).await.unwrap();
        ingestor.handle(frame(pair_id, 1_020)).await.unwrap();

        for expected_version in 1..=3 {
            assert_eq!(
                frames.recv().await.unwrap().update().frame_version(),
                expected_version
            );
        }
    }

    #[tokio::test]
    async fn inactive_frames_neither_write_nor_notify() {
        let active = PairId(17);
        let inactive = PairId(99);
        let store = Arc::new(TickStore::new());
        store.reset(HashSet::from([active])).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(HashSet::from([active])).await;
        let ingestor = MarketIngestor::new(Arc::clone(&store), changes);

        assert!(ingestor.handle(frame(inactive, 1_000)).await.is_none());
        assert!(store.market_snapshot(inactive).await.is_none());
    }
}
