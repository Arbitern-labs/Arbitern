//! 消费单条活动行情管线的有界队列，将原生帧与派生帧依次交给统一 Ingestor。
//! 取消时关闭接收端并排空已提交帧；产品启动、协议解析及路由规则由外部装配。

use crate::MarketIngestor;
use arb_domain::MarketFrame;
use arb_ports::DerivedMarketRouter;
use std::{sync::Arc, time::Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// 消费一条物理管线的定长实时帧，并通过统一 Ingestor 执行“先 Store、后通知”。
pub async fn consume_ticks(
    mut receiver: mpsc::Receiver<MarketFrame>,
    ingestor: Arc<MarketIngestor>,
    routes: Arc<dyn DerivedMarketRouter>,
    shutdown: CancellationToken,
) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                // 停止接纳新帧，再应用所有已经成功提交到队列的帧，保留正常退出的排空语义。
                receiver.close();
                while let Some(frame) = receiver.recv().await {
                    ingest_with_routes(&ingestor, routes.as_ref(), frame).await;
                }
                break;
            },
            result = receiver.recv() => match result {
                Some(frame) => {
                    ingest_with_routes(&ingestor, routes.as_ref(), frame).await;
                }
                None => break,
            }
        }
    }
}

async fn ingest_with_routes(
    ingestor: &MarketIngestor,
    routes: &dyn DerivedMarketRouter,
    frame: MarketFrame,
) {
    let dequeued_at = Instant::now();
    let derived = routes.route(frame);
    let _ = ingestor.handle_dequeued(frame, dequeued_at, false).await;
    for frame in derived {
        let _ = ingestor.handle_dequeued(frame, dequeued_at, true).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MarketChangeHub, TickStore};
    use arb_domain::{PairCatalogEntry, PairId, TickType};
    use rust_decimal::Decimal;
    use std::collections::HashSet;

    struct TestRouter;

    impl DerivedMarketRouter for TestRouter {
        fn reconcile(&self, _: &[PairCatalogEntry]) -> Vec<PairCatalogEntry> {
            Vec::new()
        }

        fn route(&self, native: MarketFrame) -> Vec<MarketFrame> {
            // Share one observation stream so the test can assert the publication order.
            vec![frame(native.pair_id, 2), frame(native.pair_id, 3)]
        }
    }

    fn frame(pair: PairId, price: i64) -> MarketFrame {
        MarketFrame::new(
            pair,
            None,
            price,
            0,
            [(TickType::LastPrice, Decimal::from(price))],
        )
        .unwrap()
    }

    #[tokio::test]
    async fn cancellation_drains_queued_frames_and_publishes_native_before_derived() {
        let pair = PairId(1);
        let store = Arc::new(TickStore::new());
        store.reset(HashSet::from([pair])).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(HashSet::from([pair])).await;
        let mut published = changes.subscribe_frames(pair).await.unwrap();
        let ingestor = Arc::new(MarketIngestor::new(store, changes));
        let (sender, receiver) = mpsc::channel(1);
        sender.send(frame(pair, 1)).await.unwrap();
        let shutdown = CancellationToken::new();
        shutdown.cancel();

        consume_ticks(receiver, ingestor, Arc::new(TestRouter), shutdown).await;

        assert!(sender.is_closed());
        for price in 1..=3 {
            let published = published.try_recv().unwrap();
            assert_eq!(published.frame(), frame(pair, price));
        }
        assert!(published.try_recv().is_err());
    }
}
