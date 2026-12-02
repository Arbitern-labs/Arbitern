//! 通过有界内存传输连接 Core WebSocket，验证升级认证、租约生命周期与慢读。
//! 行情和管线使用本地夹具，协议经过实际 Axum 和 WebSocket 编解码器。

use super::*;
use crate::core_market_stream::{self, StreamRuntime};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};
use tokio::{
    io::DuplexStream,
    sync::{Notify, mpsc},
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, client_async,
    tungstenite::{Error, Message, client::IntoClientRequest},
};
use tokio_util::sync::CancellationToken;

const LIMIT: Duration = Duration::from_secs(5);
static NEXT_DB: AtomicU64 = AtomicU64::new(1);

struct Listener(mpsc::Receiver<DuplexStream>);

impl axum::serve::Listener for Listener {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (DuplexStream, ()) {
        match self.0.recv().await {
            Some(stream) => (stream, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Fixture {
    incoming: mpsc::Sender<DuplexStream>,
    shutdown: CancellationToken,
    streams: StreamRuntime,
    server: tokio::task::JoinHandle<()>,
    tokens: Arc<AccessTokenService>,
    changes: Arc<MarketChangeHub>,
    registry: Arc<SubscriptionRegistry>,
    pipelines: Arc<StreamPipelines>,
    entries: Vec<PairCatalogEntry>,
}

impl Fixture {
    async fn start(ticks: Arc<TickStore>, changes: Arc<MarketChangeHub>, count: usize) -> Self {
        let db = std::env::temp_dir().join(format!(
            "arbitern-ws-{}-{}.sqlite3",
            std::process::id(),
            NEXT_DB.fetch_add(1, Ordering::Relaxed)
        ));
        let tokens = Arc::new(AccessTokenService::new(Arc::new(
            SqlitePersistenceAdapter::open(db).unwrap(),
        )));
        let catalog = Arc::new(PairCatalogStore::new());
        let market_store = Arc::new(MarketStore::new());
        let pipelines = Arc::new(StreamPipelines::default());
        let registry = Arc::new(
            SubscriptionRegistry::new(
                [
                    (Venue::Okx, MarketType::Swap),
                    (Venue::Binance, MarketType::UsdmFutures),
                ],
                pipelines.clone(),
                ticks.clone(),
                changes.clone(),
                market_store.clone(),
            )
            .unwrap(),
        );
        let entries: Vec<_> = (0..count)
            .map(|index| {
                if index == 0 {
                    PairCatalogEntry::unclassified(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP")
                } else {
                    PairCatalogEntry::unclassified(
                        Venue::Okx,
                        MarketType::Swap,
                        format!("TEST-{index}"),
                    )
                }
            })
            .collect();
        catalog.seed(entries.clone()).await;
        let reads = CoreReadState {
            catalog,
            market_store,
            ticks,
            tokens: tokens.clone(),
        };
        let shutdown = CancellationToken::new();
        let streams = StreamRuntime::new(registry.clone(), shutdown.child_token());
        let app = router(reads.clone()).merge(core_market_stream::router(reads, streams.clone()));
        let (incoming, connections) = mpsc::channel(2);
        let stop = shutdown.clone();
        let server = tokio::spawn(async move {
            axum::serve(Listener(connections), app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
                .unwrap();
        });
        Self {
            incoming,
            shutdown,
            streams,
            server,
            tokens,
            changes,
            registry,
            pipelines,
            entries,
        }
    }

    async fn issue(&self, scope: AccessTokenScope) -> arb_engine_core::IssuedAccessToken {
        self.tokens
            .issue(format!("{scope:?}"), [scope].into(), 1)
            .await
            .unwrap()
    }

    async fn connect(&self, token: &str) -> Result<WebSocketStream<DuplexStream>, Error> {
        let (server, client) = tokio::io::duplex(512);
        self.incoming.send(server).await.unwrap();
        let mut request = "ws://localhost/api/core/v0/markets/stream"
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        timeout(LIMIT, client_async(request, client))
            .await
            .unwrap()
            .map(|(socket, _)| socket)
    }

    async fn wait_released(&self, entry: &PairCatalogEntry) {
        timeout(LIMIT, async {
            while self.changes.subscribe(entry.pair_id()).await.is_some() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn finish(self) {
        self.shutdown.cancel();
        self.server.await.unwrap();
        self.streams.join().await;
    }
}

#[derive(Default)]
struct StreamPipelines {
    reject_empty_once: AtomicBool,
    released: Notify,
}

#[async_trait::async_trait]
impl MarketPipelineControl for StreamPipelines {
    fn supports(&self, _: MarketRoute) -> bool {
        true
    }

    async fn reconcile(
        &self,
        _: MarketRoute,
        desired: HashSet<Subscription>,
    ) -> anyhow::Result<()> {
        if desired.is_empty() {
            anyhow::ensure!(
                !self.reject_empty_once.swap(false, Ordering::Relaxed),
                "fixture rejected empty desired set"
            );
            self.released.notify_one();
        }
        Ok(())
    }
}

async fn send(socket: &mut WebSocketStream<DuplexStream>, command: Value) {
    timeout(
        LIMIT,
        socket.send(Message::Text(command.to_string().into())),
    )
    .await
    .unwrap()
    .unwrap();
}

async fn recv(socket: &mut WebSocketStream<DuplexStream>) -> Value {
    let message = timeout(LIMIT, socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

fn http_status(result: Result<WebSocketStream<DuplexStream>, Error>) -> u16 {
    let Err(Error::Http(response)) = result else {
        panic!("expected HTTP rejection")
    };
    response.status().as_u16()
}

#[tokio::test]
async fn subscribe_delta_resync_renew_and_revoke() {
    let ticks = Arc::new(TickStore::new());
    let fixture = Fixture::start(ticks.clone(), Arc::default(), 2).await;
    let catalog = fixture.issue(AccessTokenScope::ReadCatalog).await;
    let markets = fixture.issue(AccessTokenScope::ReadMarkets).await;
    assert_eq!(http_status(fixture.connect(&catalog.token).await), 403);
    assert_eq!(http_status(fixture.connect("invalid").await), 401);
    let mut first = fixture.connect(&markets.token).await.unwrap();
    let mut second = fixture.connect(&markets.token).await.unwrap();
    assert_eq!(http_status(fixture.connect(&markets.token).await), 429);

    send(
        &mut first,
        json!({"type":"subscribe","symbols":["okx:swap:MISSING"]}),
    )
    .await;
    assert_eq!(recv(&mut first).await["code"], "unknown_symbol");
    send(&mut first, json!({"type":"subscribe","symbols":[CONTRACT]})).await;
    let snapshot = recv(&mut first).await;
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(snapshot["epoch"], 1);
    assert_eq!(snapshot["seq"], 0);
    assert_eq!(snapshot["items"][0]["status"], "unavailable");

    let now = unix_timestamp_ns().unwrap();
    ticks
        .apply(
            MarketFrame::new(
                fixture.entries[0].pair_id(),
                Some(42),
                now,
                0,
                [
                    (TickType::BidPrice, Decimal::ONE),
                    (TickType::BidSize, Decimal::ONE),
                    (TickType::AskPrice, Decimal::TWO),
                    (TickType::AskSize, Decimal::ONE),
                ],
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let delta = recv(&mut first).await;
    assert_eq!(delta["type"], "delta");
    assert_eq!(delta["epoch"], 1);
    assert_eq!(delta["seq"], 1);
    assert_eq!(delta["items"][0]["data"]["source_sequence"], 42);

    send(
        &mut first,
        json!({"type":"renew","lease_id":snapshot["lease_id"]}),
    )
    .await;
    assert_eq!(recv(&mut first).await["type"], "renewed");
    send(&mut first, json!({"type":"resync"})).await;
    let resync = recv(&mut first).await;
    assert_eq!(resync["epoch"], 2);
    assert_eq!(resync["seq"], 0);

    send(
        &mut second,
        json!({"type":"subscribe","symbols":[CONTRACT]}),
    )
    .await;
    let other = recv(&mut second).await;
    drop(first);
    assert!(
        fixture
            .changes
            .subscribe(fixture.entries[0].pair_id())
            .await
            .is_some()
    );
    let mut reconnected = timeout(LIMIT, async {
        loop {
            match fixture.connect(&markets.token).await {
                Ok(socket) => break socket,
                Err(Error::Http(response)) if response.status().as_u16() == 429 => {
                    sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("{error}"),
            }
        }
    })
    .await
    .unwrap();
    send(
        &mut reconnected,
        json!({"type":"subscribe","symbols":[fixture.entries[1].identity()]}),
    )
    .await;
    let reconnect = recv(&mut reconnected).await;
    assert_ne!(reconnect["lease_id"], other["lease_id"]);
    assert_eq!(reconnect["epoch"], 1);

    fixture.tokens.revoke(&markets.item.id).await.unwrap();
    fixture.wait_released(&fixture.entries[0]).await;
    fixture.wait_released(&fixture.entries[1]).await;
    assert_eq!(http_status(fixture.connect(&markets.token).await), 401);
    fixture.finish().await;
}

#[tokio::test(start_paused = true)]
async fn aggregate_quota_and_lease_expiry() {
    let fixture = Fixture::start(Arc::default(), Arc::default(), 64).await;
    let markets = fixture.issue(AccessTokenScope::ReadMarkets).await;
    let mut first = fixture.connect(&markets.token).await.unwrap();
    let mut second = fixture.connect(&markets.token).await.unwrap();
    let symbols: Vec<_> = fixture
        .entries
        .iter()
        .map(PairCatalogEntry::identity)
        .collect();
    send(&mut first, json!({"type":"subscribe","symbols":symbols})).await;
    let snapshot = recv(&mut first).await;
    send(
        &mut second,
        json!({"type":"subscribe","symbols":[CONTRACT]}),
    )
    .await;
    assert_eq!(recv(&mut second).await["code"], "symbol_quota");
    send(&mut first, json!({"type":"subscribe","symbols":[CONTRACT]})).await;
    let replacement = recv(&mut first).await;
    assert_eq!(replacement["epoch"], 2);
    assert_eq!(replacement["items"].as_array().unwrap().len(), 1);
    fixture.wait_released(&fixture.entries[1]).await;
    tokio::time::advance(Duration::from_secs(15)).await;
    send(
        &mut first,
        json!({"type":"renew","lease_id":snapshot["lease_id"]}),
    )
    .await;
    assert_eq!(recv(&mut first).await["type"], "renewed");
    tokio::time::advance(Duration::from_secs(16)).await;
    assert!(
        fixture
            .changes
            .subscribe(fixture.entries[0].pair_id())
            .await
            .is_some()
    );
    tokio::time::advance(Duration::from_secs(15)).await;
    fixture.wait_released(&fixture.entries[0]).await;
    let mut next = fixture.connect(&markets.token).await.unwrap();
    send(&mut next, json!({"type":"subscribe","symbols":[CONTRACT]})).await;
    assert_eq!(recv(&mut next).await["type"], "snapshot");
    let changes = fixture.changes.clone();
    let pair = fixture.entries[0].pair_id();
    fixture.finish().await;
    assert!(changes.subscribe(pair).await.is_none());
}

#[tokio::test]
async fn write_timeout_disconnects_and_retries_lease_release() {
    let fixture = Fixture::start(Arc::default(), Arc::default(), 64).await;
    let markets = fixture.issue(AccessTokenScope::ReadMarkets).await;
    let mut socket = fixture.connect(&markets.token).await.unwrap();
    let symbols: Vec<_> = fixture
        .entries
        .iter()
        .map(PairCatalogEntry::identity)
        .collect();
    send(&mut socket, json!({"type":"subscribe","symbols":symbols})).await;
    assert_eq!(recv(&mut socket).await["type"], "snapshot");

    fixture
        .pipelines
        .reject_empty_once
        .store(true, Ordering::Relaxed);
    // This single oversized response stalls the write without saturating the frame queue.
    send(&mut socket, json!({"type":"resync"})).await;
    timeout(LIMIT, fixture.pipelines.released.notified())
        .await
        .unwrap();
    assert!(!fixture.pipelines.reject_empty_once.load(Ordering::Relaxed));
    fixture.wait_released(&fixture.entries[0]).await;
    fixture.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run alone in release for isolated latency counters"]
#[allow(clippy::async_yields_async)] // Finish setup before replay, then run the reader alongside it.
async fn benchmark_latency_slow_ws() {
    arb_engine_core::hedging_runtime::paper_bench::benchmark_latency_with_reader(
        |ticks, changes, shutdown| async move {
            let fixture = Fixture::start(ticks, changes, 64).await;
            let watched = [
                fixture.entries[0].clone(),
                PairCatalogEntry::unclassified(Venue::Binance, MarketType::UsdmFutures, "BTCUSDT"),
            ];
            fixture
                .registry
                .reconcile_watched_catalog(&watched)
                .await
                .unwrap();
            let markets = fixture.issue(AccessTokenScope::ReadMarkets).await;
            let mut socket = fixture.connect(&markets.token).await.unwrap();
            let symbols: Vec<_> = fixture
                .entries
                .iter()
                .map(PairCatalogEntry::identity)
                .collect();
            send(&mut socket, json!({"type":"subscribe","symbols":symbols})).await;
            assert_eq!(recv(&mut socket).await["type"], "snapshot");

            tokio::spawn(async move {
                // Stop reading during the replay, then fill the bounded output with real snapshots.
                sleep(Duration::from_millis(300)).await;
                for _ in 0..5 {
                    if socket
                        .send(Message::Text(r#"{"type":"resync"}"#.into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                timeout(
                    Duration::from_secs(1),
                    fixture.wait_released(&fixture.entries[1]),
                )
                .await
                .expect("frame queue filled before the socket write timeout");
                for entry in &watched {
                    assert!(fixture.changes.subscribe(entry.pair_id()).await.is_some());
                }
                shutdown.cancelled().await;
                fixture.finish().await;
                1
            })
        },
    )
    .await;
}
