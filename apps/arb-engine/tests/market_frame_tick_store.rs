//! 测量 Binance Spot 格式的领域行情帧经有界队列进入 `TickStore` 的延迟。
//! 探针覆盖同任务和跨任务传递，使用固定帧，不连接交易所或解析网络消息。

use arb_domain::{MarketFrame, MarketType, TickType, Venue, market_pair_id};
use arb_engine_core::TickStore;
use rust_decimal::Decimal;
use std::{collections::HashSet, hint::black_box, sync::Arc, time::Instant};
use tokio::sync::mpsc;

/// Reproducible local latency probe; run explicitly in release mode with `--nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "manual latency probe"]
async fn benchmark_spot_market_frame_to_tick_store() {
    const WARMUP_ITERATIONS: usize = 20_000;
    const MEASURED_ITERATIONS: usize = 200_000;
    const ROUNDS: usize = 7;

    let frame = MarketFrame::new(
        market_pair_id(Venue::Binance, MarketType::Spot, "BTCUSDT"),
        Some(400_900_217),
        1_568_014_460_900_000_000,
        0,
        [
            (TickType::BidPrice, Decimal::new(6_012_340, 2)),
            (TickType::BidSize, Decimal::new(25, 1)),
            (TickType::AskPrice, Decimal::new(6_012_350, 2)),
            (TickType::AskSize, Decimal::new(375, 2)),
        ],
    )
    .unwrap();
    let _ = measure_same_task(frame, WARMUP_ITERATIONS).await;
    let _ = measure_cross_task(frame, WARMUP_ITERATIONS).await;

    let mut same_task_samples = Vec::with_capacity(ROUNDS);
    let mut cross_task_samples = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        same_task_samples.push(
            measure_same_task(frame, MEASURED_ITERATIONS)
                .await
                .as_nanos()
                / MEASURED_ITERATIONS as u128,
        );
        cross_task_samples.push(
            measure_cross_task(frame, MEASURED_ITERATIONS)
                .await
                .as_nanos()
                / MEASURED_ITERATIONS as u128,
        );
    }
    same_task_samples.sort_unstable();
    cross_task_samples.sort_unstable();

    println!(
        "Binance Spot MarketFrame -> bounded mpsc -> TickStore (same task): min={}ns median={}ns max={}ns/event",
        same_task_samples[0],
        same_task_samples[ROUNDS / 2],
        same_task_samples[ROUNDS - 1]
    );
    println!(
        "Binance Spot MarketFrame -> bounded mpsc -> TickStore (producer/consumer tasks): min={}ns median={}ns max={}ns/event",
        cross_task_samples[0],
        cross_task_samples[ROUNDS / 2],
        cross_task_samples[ROUNDS - 1]
    );
}

async fn measure_same_task(frame: MarketFrame, iterations: usize) -> std::time::Duration {
    let (tx, mut rx) = mpsc::channel(1);
    let store = TickStore::new();
    store.reset(HashSet::from([frame.pair_id])).await;
    let started = Instant::now();
    for _ in 0..iterations {
        tx.send(black_box(frame)).await.unwrap();
        let _ = store.apply(rx.recv().await.unwrap()).await;
    }
    let elapsed = started.elapsed();
    assert_eq!(store.len().await, 4);
    elapsed
}

async fn measure_cross_task(frame: MarketFrame, iterations: usize) -> std::time::Duration {
    let (tx, mut rx) = mpsc::channel(8_192);
    let store = Arc::new(TickStore::new());
    store.reset(HashSet::from([frame.pair_id])).await;
    let consumer_store = Arc::clone(&store);
    let consumer = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            let _ = consumer_store.apply(frame).await;
        }
    });

    let started = Instant::now();
    for _ in 0..iterations {
        tx.send(black_box(frame)).await.unwrap();
    }
    drop(tx);
    consumer.await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(store.len().await, 4);
    elapsed
}
