//! 通过有界内存传输连接 Core WebSocket，验证升级认证、租约生命周期与慢读。
//! 行情和管线使用本地夹具，协议经过实际 Axum 和 WebSocket 编解码器。

use super::*;
use crate::core_market_stream::{self, StreamRuntime};
use arb_engine_core::core_events::{EventDispatcher, EventPublisher, EventSubject, Judgement};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering},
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
    event_dispatcher: EventDispatcher,
    events: EventPublisher,
}

impl Fixture {
    async fn start(ticks: Arc<TickStore>, changes: Arc<MarketChangeHub>, count: usize) -> Self {
        Self::start_with_tokens(
            ticks,
            changes,
            count,
            crate::test_support::access_token_service(),
        )
        .await
    }

    async fn start_with_tokens(
        ticks: Arc<TickStore>,
        changes: Arc<MarketChangeHub>,
        count: usize,
        tokens: Arc<AccessTokenService>,
    ) -> Self {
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
            market_queries: None,
            catalog,
            market_store,
            ticks,
            tokens: tokens.clone(),
        };
        let shutdown = CancellationToken::new();
        let streams = StreamRuntime::new(registry.clone(), shutdown.child_token());
        let (event_dispatcher, events, event_stream) =
            EventDispatcher::start(shutdown.clone()).unwrap();
        let core = router(reads.clone())
            .merge(core_market_stream::router(reads, streams.clone()))
            .merge(crate::core_event_stream::router(
                event_stream,
                tokens.clone(),
                streams.clone(),
            ));
        let app = Router::new().nest(crate::CORE_API_PREFIX, core);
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
            event_dispatcher,
            events,
        }
    }

    async fn issue(&self, scope: AccessTokenScope) -> arb_engine_core::IssuedAccessToken {
        self.tokens
            .issue(format!("{scope:?}"), [scope].into(), 1)
            .await
            .unwrap()
    }

    async fn issue_events(
        &self,
        alias: &str,
        scopes: &[AccessTokenScope],
        grants: arb_domain::AccessTokenGrant,
    ) -> arb_engine_core::IssuedAccessToken {
        self.tokens
            .issue_with_grants(alias.into(), scopes.iter().copied().collect(), grants, 1)
            .await
            .unwrap()
    }

    async fn connect(&self, token: &str) -> Result<WebSocketStream<DuplexStream>, Error> {
        self.connect_path(token, "/api/core/v1/markets/stream")
            .await
    }

    async fn connect_path(
        &self,
        token: &str,
        path: &str,
    ) -> Result<WebSocketStream<DuplexStream>, Error> {
        let (server, client) = tokio::io::duplex(512);
        self.incoming.send(server).await.unwrap();
        let mut request = format!("ws://localhost{path}")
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
        self.event_dispatcher.join().await;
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

async fn recv_event(socket: &mut WebSocketStream<DuplexStream>) -> Value {
    loop {
        let frame = recv(socket).await;
        if frame["type"] != "checkpoint" {
            return frame;
        }
    }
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

async fn publish_and_receive_instrument_transitions(
    events: &EventPublisher,
    live: &mut WebSocketStream<DuplexStream>,
) -> Vec<Value> {
    use arb_domain::InstrumentTradingStatus;

    let mut instruments = Vec::new();
    for halted in [true, false] {
        for symbol in [
            "binance:usdm_futures:BTCUSDT",
            "binance:spot:BTCUSDT",
            "binance:spot:ETHUSDT",
        ] {
            events.publish(
                EventSubject::Instrument {
                    symbol: symbol.into(),
                },
                if halted {
                    Judgement::Halted {
                        trading_status: InstrumentTradingStatus::Halted,
                    }
                } else {
                    Judgement::Resumed {
                        trading_status: InstrumentTradingStatus::Trading,
                    }
                },
            );
        }
        for symbol in ["binance:spot:BTCUSDT", "binance:spot:ETHUSDT"] {
            let event = recv_event(live).await;
            assert_eq!(event["subject"], json!({"symbol":symbol}));
            assert_eq!(
                event["type"],
                if halted {
                    "instrument.halted"
                } else {
                    "instrument.resumed"
                }
            );
            instruments.push(event);
        }
    }
    events.publish(
        EventSubject::Instrument {
            symbol: "binance:usdm_futures:BTCUSDT".into(),
        },
        Judgement::Resumed {
            trading_status: InstrumentTradingStatus::Trading,
        },
    );
    instruments
}

#[tokio::test]
async fn events_authorize_exact_subjects_and_filter_replay_and_live() {
    use arb_domain::AccessTokenGrant;
    let fixture = Fixture::start(Arc::default(), Arc::default(), 0).await;
    let grants = AccessTokenGrant {
        card_ids: ["card-a".to_owned()].into(),
        symbol_keys: [
            "binance:spot:BTCUSDT".to_owned(),
            "binance:spot:ETHUSDT".to_owned(),
        ]
        .into(),
        ..Default::default()
    };
    let token = fixture
        .issue_events(
            "event reader",
            &[AccessTokenScope::ReadEvents, AccessTokenScope::ReadCards],
            grants.clone(),
        )
        .await;
    let symbols_only = fixture
        .issue_events("symbol reader", &[AccessTokenScope::ReadEvents], grants)
        .await;
    let catalog = fixture.issue(AccessTokenScope::ReadCatalog).await;
    let path = "/api/core/v1/events/stream?card_id=card-a&symbol=binance:spot:BTCUSDT&symbol=binance:spot:ETHUSDT";
    assert_eq!(
        http_status(fixture.connect_path(&catalog.token, path).await),
        403
    );
    assert_eq!(
        http_status(fixture.connect_path(&symbols_only.token, path).await),
        403
    );
    for query in [
        "card_id=card-b",
        "symbol=binance:usdm_futures:BTCUSDT",
        "symbol=BTCUSDT",
    ] {
        let unauthorized = format!("/api/core/v1/events/stream?{query}");
        assert_eq!(
            http_status(fixture.connect_path(&token.token, &unauthorized).await),
            403
        );
    }

    let mut live = fixture.connect_path(&token.token, path).await.unwrap();
    let initial = recv(&mut live).await;
    assert_eq!(initial["type"], "checkpoint");
    fixture.events.card(
        "card-b",
        Judgement::StopTrade {
            stopped: true,
            reason_code: "hidden",
        },
    );
    fixture.events.card(
        "card-a",
        Judgement::StopTrade {
            stopped: true,
            reason_code: "visible",
        },
    );
    let card = recv_event(&mut live).await;
    assert_eq!(card["subject"], json!({"card_id":"card-a"}));
    let instruments = publish_and_receive_instrument_transitions(&fixture.events, &mut live).await;
    let checkpoint = recv(&mut live).await;
    assert_eq!(checkpoint["type"], "checkpoint");
    assert_ne!(checkpoint["cursor"], instruments.last().unwrap()["cursor"]);
    let resume = format!("{path}&cursor={}", initial["cursor"].as_str().unwrap());
    let mut replay = fixture.connect_path(&token.token, &resume).await.unwrap();
    assert_eq!(recv(&mut replay).await, initial);
    assert_eq!(recv_event(&mut replay).await, card);
    for event in instruments {
        assert_eq!(recv_event(&mut replay).await, event);
    }
    assert_eq!(recv(&mut replay).await, checkpoint);
    assert_eq!(
        http_status(fixture.connect_path(&token.token, path).await),
        429
    );

    fixture.tokens.revoke(&token.item.id).await.unwrap();
    for socket in [&mut live, &mut replay] {
        let end = timeout(LIMIT, socket.next()).await.unwrap();
        assert!(!matches!(end, Some(Ok(Message::Text(_)))));
    }
    assert_eq!(
        http_status(fixture.connect_path(&token.token, path).await),
        401
    );
    fixture.finish().await;
}

#[tokio::test]
async fn events_send_resync_for_unknown_cursor() {
    use arb_domain::AccessTokenGrant;
    let fixture = Fixture::start(Arc::default(), Arc::default(), 0).await;
    let token = fixture
        .issue_events(
            "event reader",
            &[AccessTokenScope::ReadEvents],
            AccessTokenGrant {
                symbol_keys: ["binance:spot:BTCUSDT".to_owned()].into(),
                ..Default::default()
            },
        )
        .await;
    let mut socket = fixture
        .connect_path(
            &token.token,
            "/api/core/v1/events/stream?symbol=binance:spot:BTCUSDT&cursor=previous-process",
        )
        .await
        .unwrap();
    assert_eq!(recv(&mut socket).await, json!({"type":"resync_required"}));
    fixture.finish().await;
}

#[tokio::test]
async fn events_close_a_slow_writer_and_release_its_connection_slot() {
    use arb_domain::AccessTokenGrant;

    let fixture = Fixture::start(Arc::default(), Arc::default(), 0).await;
    let token = fixture
        .issue_events(
            "slow reader",
            &[AccessTokenScope::ReadEvents, AccessTokenScope::ReadCards],
            AccessTokenGrant {
                card_ids: ["card-a".to_owned()].into(),
                ..Default::default()
            },
        )
        .await;
    let path = "/api/core/v1/events/stream?card_id=card-a";
    let mut slow = fixture.connect_path(&token.token, path).await.unwrap();
    let mut fast = fixture.connect_path(&token.token, path).await.unwrap();
    assert_eq!(recv(&mut slow).await["type"], "checkpoint");
    assert_eq!(recv(&mut fast).await["type"], "checkpoint");
    assert_eq!(
        http_status(fixture.connect_path(&token.token, path).await),
        429
    );
    for _ in 0..8 {
        fixture.events.card(
            "card-a",
            Judgement::StopTrade {
                stopped: true,
                reason_code: "fixture",
            },
        );
        assert_eq!(recv(&mut fast).await["type"], "card.stop_trade.changed");
    }

    let mut replacement = timeout(LIMIT, async {
        loop {
            let attempt = fixture.connect_path(&token.token, path).await;
            match attempt {
                Ok(socket) => break socket,
                Err(Error::Http(response)) if response.status().as_u16() == 429 => {
                    sleep(Duration::from_millis(25)).await;
                }
                Err(error) => panic!("unexpected event upgrade failure: {error}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(recv(&mut replacement).await["type"], "checkpoint");
    drop((slow, fast, replacement));
    fixture.finish().await;
}

#[tokio::test]
async fn named_deployment_identities_enforce_event_scopes_and_grants_before_upgrade() {
    use arb_domain::{ACCESS_TOKEN_PREFIX, AccessTokenGrant};
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    let reader = format!("{ACCESS_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode([1; 32]));
    let catalog = format!("{ACCESS_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode([2; 32]));
    let grants = AccessTokenGrant {
        card_ids: ["card-a".into()].into(),
        symbol_keys: ["binance:spot:BTCUSDT".into()].into(),
        ..Default::default()
    };
    let tokens = (*crate::test_support::access_token_service())
        .clone()
        .with_deployment_identity(
            "reader",
            &reader,
            [AccessTokenScope::ReadEvents, AccessTokenScope::ReadCards].into(),
            grants.clone(),
        )
        .unwrap()
        .with_deployment_identity(
            "catalog",
            &catalog,
            [AccessTokenScope::ReadCatalog].into(),
            grants,
        )
        .unwrap();
    let fixture =
        Fixture::start_with_tokens(Arc::default(), Arc::default(), 0, Arc::new(tokens)).await;
    let path = "/api/core/v1/events/stream?card_id=card-a&symbol=binance:spot:BTCUSDT";
    assert_eq!(http_status(fixture.connect_path(&catalog, path).await), 403);
    for query in ["card_id=card-b", "symbol=binance:usdm_futures:BTCUSDT"] {
        let path = format!("/api/core/v1/events/stream?{query}");
        assert_eq!(http_status(fixture.connect_path(&reader, &path).await), 403);
    }
    let mut socket = fixture.connect_path(&reader, path).await.unwrap();
    assert_eq!(recv(&mut socket).await["type"], "checkpoint");
    assert!(fixture.tokens.list().await.unwrap().is_empty());
    fixture.finish().await;
}
