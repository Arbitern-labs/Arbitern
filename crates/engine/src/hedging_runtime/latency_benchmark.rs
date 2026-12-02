//! Runs isolated release paper scenarios through the ordinary Watch and order execution path.
//!
//! The harness owns synthetic market inputs, competing readers, and mocked orders. It prints
//! process-local histograms after all tasks join and makes no external requests.

#[cfg(test)]
use super::Duration;
use super::{
    Arc, AtomicU64, CancellationToken, Decimal, Future, HashSet, Instant, MarketChangeHub,
    MarketFrame, MarketIngestor, MarketType, Ordering, PaperMarket, TickStore, TickType, Venue,
    hedging_pair_id, leg, mpsc, paper_runtime_state, run_tick_to_trade_paper_sample,
    unix_timestamp_ns,
};
use arb_domain::{PairCatalogEntry, PairId};
use arb_ports::DerivedMarketRouter;
#[cfg(test)]
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

const ROUNDS: usize = 10_000;
const INSTRUMENTS: [(&str, &str); 4] = [
    ("BTC-USDT-SWAP", "BTCUSDT"),
    ("ETH-USDT-SWAP", "ETHUSDT"),
    ("SOL-USDT-SWAP", "SOLUSDT"),
    ("XRP-USDT-SWAP", "XRPUSDT"),
];

struct NoDerivedMarkets;

impl DerivedMarketRouter for NoDerivedMarkets {
    fn reconcile(&self, _: &[PairCatalogEntry]) -> Vec<PairCatalogEntry> {
        Vec::new()
    }

    fn route(&self, _: MarketFrame) -> Vec<MarketFrame> {
        Vec::new()
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(not(test), allow(dead_code))]
enum Scenario {
    #[cfg(test)]
    Idle,
    Bulk,
    #[cfg(test)]
    Slow,
    #[cfg(feature = "paper-bench")]
    External,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run alone in release for isolated latency counters"]
async fn benchmark_latency_idle() {
    run(Scenario::Idle, |_, _, _| std::future::ready(None)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run alone in release for isolated latency counters"]
async fn benchmark_latency_bulk() {
    run(Scenario::Bulk, |_, _, _| std::future::ready(None)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run alone in release for isolated latency counters"]
async fn benchmark_latency_slow() {
    run(Scenario::Slow, |_, _, _| std::future::ready(None)).await;
}

/// Replays the standard heavy workload while an Adapter-owned consumer reads the same stores.
///
/// # Panics
/// Panics when the paper fixture or reader task fails.
#[cfg(feature = "paper-bench")]
pub async fn benchmark_latency_with_reader<F>(
    start: impl FnOnce(Arc<TickStore>, Arc<MarketChangeHub>, CancellationToken) -> F,
) where
    F: Future<Output = JoinHandle<u64>>,
{
    run(Scenario::External, |ticks, changes, shutdown| async move {
        Some(start(ticks, changes, shutdown).await)
    })
    .await;
}

#[allow(clippy::too_many_lines)] // Keep fixture setup and shutdown ordering together.
async fn run<F>(
    scenario: Scenario,
    start: impl FnOnce(Arc<TickStore>, Arc<MarketChangeHub>, CancellationToken) -> F,
) where
    F: Future<Output = Option<JoinHandle<u64>>>,
{
    let lanes = if matches!(scenario, Scenario::Bulk) {
        INSTRUMENTS.len()
    } else {
        1
    };
    let instruments = &INSTRUMENTS[..lanes];
    #[cfg(test)]
    let watched = hedging_pair_id(&leg(
        Venue::Okx,
        MarketType::Swap,
        instruments[0].0,
        "paper-okx",
    ));
    let mut active: HashSet<_> = instruments
        .iter()
        .flat_map(|&(long, short)| {
            [
                hedging_pair_id(&leg(Venue::Okx, MarketType::Swap, long, "paper-okx")),
                hedging_pair_id(&leg(
                    Venue::Binance,
                    MarketType::UsdmFutures,
                    short,
                    "paper-binance",
                )),
            ]
        })
        .collect();
    let filler = (1..=256).map(PairId);
    if matches!(scenario, Scenario::Bulk) {
        active.extend(filler.clone());
    }
    let ticks = Arc::new(TickStore::new());
    ticks.reset(active.clone()).await;
    if matches!(scenario, Scenario::Bulk) {
        let now = unix_timestamp_ns().unwrap();
        for pair in filler {
            ticks
                .apply(
                    MarketFrame::new(pair, None, now, 0, [(TickType::LastPrice, Decimal::ONE)])
                        .unwrap(),
                )
                .await
                .unwrap();
        }
    }
    let changes = Arc::new(MarketChangeHub::new());
    changes.reset(active.clone()).await;
    let shutdown = CancellationToken::new();
    let (sender, receiver) = mpsc::channel(1);
    let consumer = tokio::spawn(crate::consume_ticks(
        receiver,
        Arc::new(MarketIngestor::new(ticks.clone(), changes.clone())),
        Arc::new(NoDerivedMarkets),
        shutdown.clone(),
    ));
    let mut load = match scenario {
        #[cfg(test)]
        Scenario::Idle => Vec::new(),
        Scenario::Bulk => vec![bulk_reader(ticks.clone(), active, shutdown.clone())],
        #[cfg(test)]
        Scenario::Slow => slow_readers(&changes, watched, shutdown.clone()).await,
        #[cfg(feature = "paper-bench")]
        Scenario::External => Vec::new(),
    };
    load.extend(start(ticks.clone(), changes.clone(), shutdown.clone()).await);
    let market = Arc::new(PaperMarket {
        ticks,
        changes,
        sender,
        queue_full: AtomicU64::new(0),
    });
    let started = Instant::now();
    let mut tasks = tokio::task::JoinSet::new();
    for (lane, &pair) in instruments.iter().enumerate() {
        let market = market.clone();
        tasks.spawn(async move {
            for round in 0..ROUNDS / lanes {
                run_tick_to_trade_paper_sample(
                    |record| std::future::ready(paper_runtime_state(record)),
                    round * lanes + lane,
                    pair,
                    Some(&market),
                    None,
                )
                .await;
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    let seconds = started.elapsed().as_secs_f64();
    shutdown.cancel();
    consumer.await.unwrap();
    let mut loads = Vec::new();
    for task in load {
        loads.push(task.await.unwrap());
    }
    match scenario {
        #[cfg(test)]
        Scenario::Idle => {}
        #[cfg(feature = "paper-bench")]
        Scenario::External => println!("slow_ws_disconnects={}", loads[0]),
        Scenario::Bulk => {
            assert!(loads[0] > 0);
            println!("bulk_queries={}", loads[0]);
        }
        #[cfg(test)]
        Scenario::Slow => {
            assert!(loads.iter().all(|&count| count > 0));
            println!(
                "exact_lagged_frames={} display_watch_coalesced={}",
                loads[0], loads[1]
            );
        }
    }
    report(seconds, market.queue_full.load(Ordering::Relaxed));
}

fn bulk_reader(
    ticks: Arc<TickStore>,
    active: HashSet<PairId>,
    shutdown: CancellationToken,
) -> JoinHandle<u64> {
    tokio::spawn(async move {
        let mut queries = 0;
        while !shutdown.is_cancelled() {
            std::hint::black_box(ticks.market_snapshots(&active).await);
            queries += 1;
            tokio::task::yield_now().await;
        }
        queries
    })
}

#[cfg(test)]
async fn slow_readers(
    changes: &MarketChangeHub,
    pair: PairId,
    shutdown: CancellationToken,
) -> Vec<JoinHandle<u64>> {
    let mut exact = changes.subscribe_frames(pair).await.unwrap();
    let mut watch = changes.subscribe(pair).await.unwrap();
    let exact_shutdown = shutdown.clone();
    let exact = tokio::spawn(async move {
        let mut lagged = 0;
        while !exact_shutdown.is_cancelled() {
            tokio::select! {
                () = exact_shutdown.cancelled() => break,
                result = exact.recv() => match result {
                    Ok(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                    Err(RecvError::Lagged(count)) => lagged += count,
                    Err(RecvError::Closed) => break,
                },
            }
        }
        lagged
    });
    let display = tokio::spawn(async move {
        let mut coalesced = 0;
        let mut last_version: u64 = 0;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                result = watch.changed() => result.unwrap(),
            }
            let update = *watch.borrow_and_update();
            let version = update.frame_version();
            coalesced += version.saturating_sub(last_version).saturating_sub(1);
            last_version = version;
            // Keep processing slow after releasing the watch borrow.
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        coalesced
    });
    vec![exact, display]
}

#[allow(clippy::cast_precision_loss)] // Reporting rates for bounded paper sample counts.
fn report(seconds: f64, queue_full: u64) {
    let snapshot = crate::latency_snapshot();
    let count = |name| snapshot.counters[name];
    let samples = |name| snapshot.distributions[name].samples;
    let drop_rate = |eligible: u64, recorded: u64| {
        assert!(eligible >= recorded);
        (eligible > 0).then(|| 100.0 * (eligible - recorded) as f64 / eligible as f64)
    };
    let ack_samples = [
        "ack_success",
        "ack_rejected",
        "ack_uncertain",
        "ack_local_failure",
        "ack_failed",
    ]
    .into_iter()
    .map(samples)
    .sum();
    let frames = count("native_attempts") - count("native_inactive");
    assert_eq!(count("first_place_eligible"), ROUNDS as u64);
    assert_eq!(count("last_place_eligible"), ROUNDS as u64);
    assert_eq!(samples("ack_success"), 2 * ROUNDS as u64);
    assert!(count("freshness_checks") >= ROUNDS as u64);
    println!(
        "rounds/s={:.1} frames/s={:.1} queue_full={queue_full}",
        ROUNDS as f64 / seconds,
        frames as f64 / seconds
    );
    for (label, eligible, recorded) in [
        ("dequeue_to_write", frames, samples("dequeue_to_write")),
        (
            "watch_first",
            count("first_place_eligible"),
            samples("wake_to_first_place"),
        ),
        (
            "watch_last",
            count("last_place_eligible"),
            samples("wake_to_last_place"),
        ),
        ("ack", count("ack_attempts"), ack_samples),
        (
            "freshness_receipt",
            count("freshness_checks"),
            samples("older_receipt_age"),
        ),
        (
            "freshness_source",
            count("freshness_checks"),
            samples("older_source_age"),
        ),
    ] {
        println!("{label} drop_pct={:?}", drop_rate(eligible, recorded));
    }
    println!("{}", serde_json::to_string(&snapshot).unwrap());
}
