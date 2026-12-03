//! 消费单条活动行情管线的有界队列，将原生帧与派生帧依次交给统一 Ingestor。
//! 取消时关闭接收端并排空已提交帧；产品启动、协议解析及路由规则由外部装配。

use crate::{
    MarketIngestor, MarketStore,
    anomaly_tracker::{AnomalyAction, DataAnomaly},
    runtime_support::unix_timestamp_ns,
};
use arb_domain::{
    MarketFrame, MarketType, TickType, Venue, data_anomaly::validate_market_frame, market_pair_id,
};
use arb_ports::DerivedMarketRouter;
use std::{sync::Arc, time::Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// 消费一条物理管线的定长实时帧，并通过统一 Ingestor 执行“先 Store、后通知”。
pub async fn consume_ticks(
    receiver: mpsc::Receiver<MarketFrame>,
    ingestor: Arc<MarketIngestor>,
    routes: Arc<dyn DerivedMarketRouter>,
    shutdown: CancellationToken,
) {
    consume_ticks_inner(receiver, ingestor, routes, shutdown, None).await;
}

/// Checks live frames before applying native or derived updates to the tick store.
pub async fn consume_validated_ticks(
    receiver: mpsc::Receiver<MarketFrame>,
    ingestor: Arc<MarketIngestor>,
    routes: Arc<dyn DerivedMarketRouter>,
    shutdown: CancellationToken,
    markets: Arc<MarketStore>,
    venue: Venue,
    market: MarketType,
) {
    consume_ticks_inner(
        receiver,
        ingestor,
        routes,
        shutdown,
        Some((markets, venue, market)),
    )
    .await;
}

async fn consume_ticks_inner(
    mut receiver: mpsc::Receiver<MarketFrame>,
    ingestor: Arc<MarketIngestor>,
    routes: Arc<dyn DerivedMarketRouter>,
    shutdown: CancellationToken,
    validation: Option<(Arc<MarketStore>, Venue, MarketType)>,
) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                // 停止接纳新帧，再应用所有已经成功提交到队列的帧，保留正常退出的排空语义。
                receiver.close();
                while let Some(frame) = receiver.recv().await {
                    ingest_with_routes(&ingestor, routes.as_ref(), frame, validation.as_ref()).await;
                }
                break;
            },
            result = receiver.recv() => match result {
                Some(frame) => {
                    ingest_with_routes(&ingestor, routes.as_ref(), frame, validation.as_ref()).await;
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
    validation: Option<&(Arc<MarketStore>, Venue, MarketType)>,
) {
    if let Some((markets, venue, market)) = validation
        && !validate(markets, *venue, *market, &frame).await
    {
        return;
    }
    let dequeued_at = Instant::now();
    let derived = routes.route(frame);
    let _ = ingestor.handle_dequeued(frame, dequeued_at, false).await;
    for frame in derived {
        let _ = ingestor.handle_dequeued(frame, dequeued_at, true).await;
    }
}

async fn validate(
    markets: &MarketStore,
    venue: Venue,
    market: MarketType,
    frame: &MarketFrame,
) -> bool {
    let Ok(now_ns) = unix_timestamp_ns() else {
        return false;
    };
    let tracker = markets.anomalies();
    if let Err(error) = validate_market_frame(frame, now_ns) {
        let symbol = markets.instrument_name(frame.pair_id).await;
        tracker.record(DataAnomaly {
            venue,
            market,
            symbol,
            field: error.field.into(),
            kind: error.kind,
            action: AnomalyAction::Dropped,
        });
        return false;
    }

    if tracker.has_dropped() {
        tracker.clear_matching(|anomaly| {
            anomaly.venue == venue
                && anomaly.market == market
                && anomaly.action == AnomalyAction::Dropped
                && anomaly
                    .symbol
                    .as_ref()
                    .is_some_and(|symbol| market_pair_id(venue, market, symbol) == frame.pair_id)
                && validates_field(frame, &anomaly.field)
        });
    }
    true
}

fn validates_field(frame: &MarketFrame, field: &str) -> bool {
    let has = |kind| frame.values().iter().any(|value| value.kind == kind);
    match field {
        "timestamp" | "E" | "ts" => true,
        "bid_price" | "bidPx" | "b" => has(TickType::BidPrice),
        "ask_price" | "askPx" | "a" => has(TickType::AskPrice),
        "bid_ask" | "bbo" => has(TickType::BidPrice) && has(TickType::AskPrice),
        "last_price" | "last" | "price" => has(TickType::LastPrice),
        "mark_price" | "markPx" | "markPrice" => has(TickType::MarkPrice),
        "index_price" | "idxPx" | "indexPrice" => has(TickType::IndexPrice),
        "funding_rate" | "fundingRate" | "lastFundingRate" => has(TickType::FundingRateNext),
        "funding_time" | "nextFundingTime" => has(TickType::SettleTimeNext),
        "quantity" | "B" | "A" | "bidSz" | "askSz" => {
            has(TickType::BidSize)
                || has(TickType::AskSize)
                || has(TickType::BaseVolume)
                || has(TickType::QuoteVolume)
                || has(TickType::BaseOpenInterest)
                || has(TickType::QuoteOpenInterest)
        }
        _ => false,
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
    async fn non_pilot_frames_are_validated_before_native_or_derived_ingest() {
        let venue = Venue::Bybit;
        let market = MarketType::Futures;
        let symbol = "BTCUSDT";
        let pair = market_pair_id(venue, market, symbol);
        let markets = Arc::new(MarketStore::new());
        markets
            .reset(HashSet::from([arb_domain::market_pair(
                venue, market, symbol,
            )]))
            .await;
        let store = Arc::new(TickStore::new());
        store.reset(HashSet::from([pair])).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(HashSet::from([pair])).await;
        let mut published = changes.subscribe_frames(pair).await.unwrap();
        let ingestor = Arc::new(MarketIngestor::new(store.clone(), changes));
        let (sender, receiver) = mpsc::channel(1);
        let task = tokio::spawn(consume_validated_ticks(
            receiver,
            ingestor,
            Arc::new(TestRouter),
            CancellationToken::new(),
            markets.clone(),
            venue,
            market,
        ));

        sender.send(frame(pair, 0)).await.unwrap();
        let tracker = markets.anomalies();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !tracker.has_dropped() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(store.latest(pair, TickType::LastPrice).await.is_none());
        assert!(published.try_recv().is_err());

        sender.send(frame(pair, 1)).await.unwrap();
        drop(sender);
        task.await.unwrap();
        assert!(!tracker.has_dropped());
        assert_eq!(tracker.counts()[0].counts.dropped, 1);
        for price in 1..=3 {
            assert_eq!(published.try_recv().unwrap().frame(), frame(pair, price));
        }
        assert!(published.try_recv().is_err());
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
