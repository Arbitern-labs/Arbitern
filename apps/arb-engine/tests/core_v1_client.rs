//! Core v1 的本機 HTTP／WebSocket 客戶端，覆蓋 SQLite 命令受理及事件續傳。
//!
//! 使用真實控制路由和事件分發器，交易執行結果由夾具模擬，無需交易所或賬戶。

use adapter_sqlite::SqlitePersistenceAdapter;
use arb_control_api::test_control_router::{
    RouterFixtureControl, RouterFixtureReset, build_offline, command_fingerprint,
};
use arb_domain::{
    AccessTokenGrant, AccessTokenScope, CardRebalanceMode, EpisodeLeg, Hedging,
    HedgingExecutionSettings, HedgingLeg, HedgingRecord, HedgingStatus, InstrumentTradingStatus,
    MANUAL_STRATEGY_ID, MarketType, StoredHedging, Venue,
};
use arb_engine_core::{
    AccessTokenService, MarketChangeHub, MarketStore, SubscriptionRegistry, TickStore,
    core_events::{EventDispatcher, EventPublisher, EventStream, EventSubject, Judgement},
    unix_timestamp_ms,
};
use arb_ports::{
    ControlStatePort, MarketPipelineControl, MarketRoute,
    card_commands::{CardCommand, CardCommandRequest},
};
use futures_util::StreamExt;
use reqwest::{RequestBuilder, Response, StatusCode, header};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error as WsError, client::IntoClientRequest},
};
use tokio_util::sync::CancellationToken;

const CARD: &str = "/api/core/v1/cards/card";
const COMMANDS: &str = "/api/core/v1/cards/card/commands";

struct NoPipelines;

#[async_trait::async_trait]
impl MarketPipelineControl for NoPipelines {
    fn supports(&self, _: MarketRoute) -> bool {
        false
    }

    async fn reconcile(
        &self,
        _: MarketRoute,
        _: HashSet<arb_domain::Subscription>,
    ) -> anyhow::Result<()> {
        unreachable!()
    }
}

const DEADLINE: Duration = Duration::from_secs(5);
const SYMBOL: &str = "okx:swap:BTC-USDT-SWAP";
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct TempDirectory(PathBuf);

impl TempDirectory {
    fn new() -> Self {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!("arbitern-core-v1-{}", hex::encode(nonce)));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Client {
    http: reqwest::Client,
    address: std::net::SocketAddr,
}

impl Client {
    fn card(&self, token: &str) -> RequestBuilder {
        self.http
            .get(format!("http://{}{CARD}", self.address))
            .bearer_auth(token)
    }

    fn command(
        &self,
        token: &str,
        action: CardCommand,
        tag: Option<&str>,
        key: &str,
    ) -> RequestBuilder {
        let request = self
            .http
            .post(format!("http://{}{COMMANDS}", self.address))
            .bearer_auth(token)
            .header("idempotency-key", key)
            .json(&action);
        match tag {
            Some(tag) => request.header(header::IF_MATCH, tag),
            None => request,
        }
    }

    async fn events(&self, token: &str, query: &str) -> Result<Socket, WsError> {
        self.websocket(token, &format!("/api/core/v1/events/stream?{query}"))
            .await
    }

    async fn websocket(&self, token: &str, path: &str) -> Result<Socket, WsError> {
        let mut request = format!("ws://{}{path}", self.address)
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        timeout(DEADLINE, connect_async(request))
            .await
            .expect("WebSocket upgrade timed out")
            .map(|(socket, _)| socket)
    }
}

async fn send(request: RequestBuilder) -> Response {
    request.send().await.unwrap()
}

async fn body(response: Response) -> Value {
    response.json().await.unwrap()
}

async fn error(response: Response, status: StatusCode, code: &str) {
    assert_eq!(response.status(), status);
    assert_eq!(body(response).await["error"]["code"], code);
}

fn etag(response: &Response) -> String {
    response.headers()[header::ETAG]
        .to_str()
        .unwrap()
        .to_owned()
}

fn record() -> HedgingRecord {
    let leg = |instrument: &str| HedgingLeg {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: instrument.into(),
        account_id: "account".into(),
    };
    HedgingRecord {
        state: StoredHedging {
            hedging: Hedging {
                id: "card".into(),
                long: leg("BTC-USDT-SWAP"),
                short: leg("BTC-USDC-SWAP"),
                scale: Decimal::ONE,
                quantity: Decimal::TWO,
                status: HedgingStatus::Running,
                strategy: MANUAL_STRATEGY_ID.into(),
                params: vec![Some(Decimal::ONE)],
                position_ladder: None,
                created_at_ns: 1,
            },
            display_name: "card".into(),
            keyword: "card".into(),
            written_notional: None,
        },
        execution: HedgingExecutionSettings::default(),
    }
}

#[tokio::test]
async fn core_v1_http_and_websocket_client() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let directory = TempDirectory::new();
    let database =
        Arc::new(SqlitePersistenceAdapter::open(directory.0.join("commands.sqlite3")).unwrap());
    database.insert_hedging(record()).await.unwrap();
    let tokens = Arc::new(AccessTokenService::new(database.clone()));
    let shutdown = CancellationToken::new();
    let _cancel_on_drop = shutdown.clone().drop_guard();
    let (dispatcher, publisher, events) = EventDispatcher::start(shutdown.clone()).unwrap();
    let ticks = Arc::new(TickStore::new());
    let markets = Arc::new(MarketStore::new());
    let subscriptions = Arc::new(
        SubscriptionRegistry::new(
            [],
            Arc::new(NoPipelines),
            ticks.clone(),
            Arc::new(MarketChangeHub::new()),
            markets.clone(),
        )
        .unwrap(),
    );
    let reset = Arc::new(RouterFixtureReset::default());
    let (router, accounts) = build_offline(
        &directory.0,
        ticks,
        markets,
        subscriptions,
        RouterFixtureControl {
            reset: reset.clone(),
            access_tokens: tokens.clone(),
            control_state: database.clone(),
            event_stream: Some(events.clone()),
            shutdown: shutdown.clone(),
        },
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client {
        http: reqwest::Client::builder()
            .no_proxy()
            .timeout(DEADLINE)
            .build()
            .unwrap(),
        address: listener.local_addr().unwrap(),
    };
    let server_shutdown = shutdown.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(server_shutdown.cancelled_owned())
            .await
            .unwrap();
    });

    market_route_versions(&client, &tokens).await;
    command_workflow(&client, &tokens, &database, &reset).await;
    event_workflow(&client, &tokens, &database, &publisher, &events).await;

    shutdown.cancel();
    timeout(DEADLINE, async {
        server.await.unwrap();
        accounts.join().await.unwrap();
        dispatcher.join().await;
    })
    .await
    .expect("fixture shutdown timed out");
}

async fn market_route_versions(client: &Client, tokens: &AccessTokenService) {
    let token = tokens
        .issue(
            "market route fixture".into(),
            [AccessTokenScope::ReadCatalog, AccessTokenScope::ReadMarkets].into(),
            1,
        )
        .await
        .unwrap();
    for (path, expected) in [
        ("/catalog", StatusCode::OK),
        ("/catalog/groups", StatusCode::OK),
        (
            "/markets/specs?symbol=okx:swap:BTC-USDT-SWAP",
            StatusCode::NOT_FOUND,
        ),
        (
            "/markets/funding?symbol=okx:swap:BTC-USDT-SWAP",
            StatusCode::NOT_FOUND,
        ),
        (
            "/markets/snapshot?symbol=okx:swap:BTC-USDT-SWAP",
            StatusCode::NOT_FOUND,
        ),
    ] {
        let get = |version| {
            client
                .http
                .get(format!(
                    "http://{}/api/core/{version}{path}",
                    client.address
                ))
                .bearer_auth(&token.token)
        };
        let response = send(get("v1")).await;
        if expected == StatusCode::NOT_FOUND {
            error(response, expected, "unknown_symbol").await;
        } else {
            assert_eq!(response.status(), expected, "{path}");
        }
        assert_eq!(
            send(get("v0")).await.status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }

    client
        .websocket(&token.token, "/api/core/v1/markets/stream")
        .await
        .unwrap()
        .close(None)
        .await
        .unwrap();
    match client
        .websocket(&token.token, "/api/core/v0/markets/stream")
        .await
    {
        Err(WsError::Http(response)) => assert_eq!(response.status(), StatusCode::NOT_FOUND),
        other => panic!("expected retired market stream to return 404, got {other:?}"),
    }
}

#[allow(clippy::too_many_lines)]
async fn command_workflow(
    client: &Client,
    tokens: &AccessTokenService,
    database: &SqlitePersistenceAdapter,
    reset: &RouterFixtureReset,
) {
    let read = tokens
        .issue_with_grants(
            "reader".into(),
            [AccessTokenScope::ReadCards, AccessTokenScope::CommandCards].into(),
            AccessTokenGrant {
                card_ids: ["card".into()].into(),
                ..Default::default()
            },
            1,
        )
        .await
        .unwrap();
    let commands = tokens
        .issue_with_grants(
            "commands".into(),
            [AccessTokenScope::ReadCards, AccessTokenScope::CommandCards].into(),
            AccessTokenGrant {
                command_card_ids: ["card".into()].into(),
                ..Default::default()
            },
            1,
        )
        .await
        .unwrap();
    error(
        send(client.card(&commands.token)).await,
        StatusCode::FORBIDDEN,
        "card_not_granted",
    )
    .await;
    let response = send(client.card(&read.token)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let first_tag = etag(&response);
    assert_eq!(
        body(response).await,
        json!({
            "id": "card", "status": "running", "quantity": "2", "closing": false, "stopped": false
        })
    );
    error(
        send(client.command(&read.token, CardCommand::Close {}, Some(&first_tag), "key")).await,
        StatusCode::FORBIDDEN,
        "card_not_granted",
    )
    .await;
    error(
        send(client.card("invalid")).await,
        StatusCode::UNAUTHORIZED,
        "invalid_bearer",
    )
    .await;

    let action = CardCommand::Rebalance {
        mode: CardRebalanceMode::Reduce,
    };
    let now_ms = unix_timestamp_ms().unwrap();
    let interrupted = database
        .accept_card_command(CardCommandRequest {
            token_id: commands.item.id.clone(),
            key: "interrupted".into(),
            fingerprint: command_fingerprint("card", action, &first_tag),
            command_id: "interrupted".into(),
            card_id: "card".into(),
            action,
            expected_revision: 0,
            now_ms,
        })
        .await
        .unwrap();
    for flag in [&reset.active, &reset.incomplete] {
        flag.store(true, Ordering::Relaxed);
        for (command, tag, key) in [
            (action, first_tag.as_str(), "interrupted"),
            (CardCommand::Close {}, "*", "new-while-resetting"),
        ] {
            error(
                send(client.command(&commands.token, command, Some(tag), key)).await,
                StatusCode::CONFLICT,
                "reset_in_progress",
            )
            .await;
        }
        flag.store(false, Ordering::Relaxed);
    }
    let replay =
        send(client.command(&commands.token, action, Some(&first_tag), "interrupted")).await;
    assert_eq!(replay.status(), StatusCode::ACCEPTED);
    assert_eq!(body(replay).await["command_id"], interrupted.command_id);
    database.pause_card("card").await.unwrap();
    error(
        send(client.command(
            &commands.token,
            CardCommand::Close {},
            Some(&first_tag),
            "stale",
        ))
        .await,
        StatusCode::PRECONDITION_FAILED,
        "stale_card_settings",
    )
    .await;

    let tag = etag(&send(client.card(&read.token)).await);
    error(
        send(client.command(&commands.token, CardCommand::Close {}, None, "key")).await,
        StatusCode::PRECONDITION_REQUIRED,
        "if_match_required",
    )
    .await;
    error(
        send(client.command(
            &commands.token,
            CardCommand::Disable {},
            Some("*"),
            "wildcard-disable",
        ))
        .await,
        StatusCode::PRECONDITION_FAILED,
        "stale_card_settings",
    )
    .await;
    error(
        send(client.command(
            &commands.token,
            CardCommand::Enable {},
            Some(&tag),
            "invalid-enable",
        ))
        .await,
        StatusCode::CONFLICT,
        "card_command_unavailable",
    )
    .await;
    let close = || client.command(&commands.token, CardCommand::Close {}, Some("*"), "key");
    let (first, retry) = tokio::join!(send(close()), send(close()));
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    assert_eq!(retry.status(), StatusCode::ACCEPTED);
    let closing_tag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(closing_tag, retry.headers()[header::ETAG]);
    assert_ne!(closing_tag, tag);
    let receipt = body(first).await;
    assert!(
        receipt["command_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert_eq!(receipt, body(retry).await);
    assert_eq!(receipt, body(send(close()).await).await);
    let repeated =
        send(client.command(&commands.token, CardCommand::Close {}, Some("*"), "repeat")).await;
    assert_eq!(repeated.status(), StatusCode::ACCEPTED);
    assert_eq!(etag(&repeated), closing_tag);
    error(
        send(client.command(
            &commands.token,
            CardCommand::Disable {},
            Some(&tag),
            "stale-after-close",
        ))
        .await,
        StatusCode::PRECONDITION_FAILED,
        "stale_card_settings",
    )
    .await;
    error(
        send(client.command(&commands.token, CardCommand::Disable {}, Some("*"), "key")).await,
        StatusCode::CONFLICT,
        "idempotency_key_reused",
    )
    .await;
    error(
        send(client.command(&commands.token, action, Some(&closing_tag), "new-key")).await,
        StatusCode::CONFLICT,
        "card_closing",
    )
    .await;
    let response = send(client.card(&read.token)).await;
    assert_eq!(etag(&response), closing_tag);
    assert_eq!(
        body(response).await,
        json!({
            "id": "card", "status": "reduce-only", "quantity": "0", "closing": true, "stopped": false
        })
    );

    let guard = reset.mutations.lock().await;
    reset.mutation_requested.notified().await;
    let disconnected = tokio::spawn(send(client.command(
        &commands.token,
        CardCommand::Close {},
        Some("*"),
        "disconnected",
    )));
    timeout(DEADLINE, reset.mutation_requested.notified())
        .await
        .unwrap();
    disconnected.abort();
    assert!(disconnected.await.unwrap_err().is_cancelled());
    drop(guard);
    // Wait for the admitted handoff by acquiring the same mutation guard.
    let guard = reset.mutations.lock().await;
    assert!(
        database
            .card_command_receipt(
                &commands.item.id,
                "disconnected",
                unix_timestamp_ms().unwrap(),
            )
            .await
            .unwrap()
            .is_some()
    );
    drop(guard);

    // Wait until HTTP authorization has passed and admission is blocked on the reset lock.
    let guard = reset.mutations.lock().await;
    let pending = tokio::spawn(send(close()));
    timeout(DEADLINE, reset.mutation_requested.notified())
        .await
        .unwrap();
    tokens.revoke(&commands.item.id).await.unwrap();
    drop(guard);
    error(
        pending.await.unwrap(),
        StatusCode::UNAUTHORIZED,
        "invalid_bearer",
    )
    .await;
    error(
        send(close()).await,
        StatusCode::UNAUTHORIZED,
        "invalid_bearer",
    )
    .await;
}

// Simulates the post-execution observation of the accepted close, at the same
// publisher boundary used by trading workers after the execution future returns.
struct SimulatedExecutor<'a>(&'a EventPublisher);

impl SimulatedExecutor<'_> {
    async fn observe_close(&self, database: &SqlitePersistenceAdapter) {
        let record = database.load_hedging("card").await.unwrap().unwrap();
        assert!(record.state.hedging.is_manual_close());
        self.0.card(
            &record.state.hedging.id,
            Judgement::ExecutionFailed {
                leg: EpisodeLeg::Long,
                phase: "submit",
                reason_code: "rejected",
            },
        );
    }
}

async fn frame(socket: &mut Socket) -> Value {
    let message = timeout(DEADLINE, socket.next())
        .await
        .expect("event frame timed out")
        .expect("event stream ended")
        .unwrap();
    assert!(message.is_text(), "{message:?}");
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

fn assert_event(event: &Value, kind: &str, subject: &Value, data: &Value) {
    assert_eq!(event["type"], kind);
    assert_eq!(&event["subject"], subject);
    assert_eq!(&event["data"], data);
    assert!(event["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(event["occurred_at_ms"].as_i64().is_some_and(|ms| ms > 0));
}

async fn assert_event_refusals(client: &Client, token: &str) {
    for (credential, query, status) in [
        ("invalid", "card_id=card", StatusCode::UNAUTHORIZED),
        (token, "card_id=outside", StatusCode::FORBIDDEN),
        (
            token,
            "symbol=okx:swap:ETH-USDT-SWAP",
            StatusCode::FORBIDDEN,
        ),
    ] {
        let failure = client.events(credential, query).await.unwrap_err();
        let WsError::Http(response) = failure else {
            panic!("expected HTTP refusal, got {failure:?}");
        };
        assert_eq!(response.status(), status);
    }
}

async fn event_workflow(
    client: &Client,
    tokens: &AccessTokenService,
    database: &SqlitePersistenceAdapter,
    publisher: &EventPublisher,
    events: &EventStream,
) {
    let token = tokens
        .issue_with_grants(
            "observer".into(),
            [AccessTokenScope::ReadCards, AccessTokenScope::ReadEvents].into(),
            AccessTokenGrant {
                card_ids: ["card".into()].into(),
                symbol_keys: [SYMBOL.into()].into(),
                ..Default::default()
            },
            1,
        )
        .await
        .unwrap();
    error(
        send(client.command(
            &token.token,
            CardCommand::Close {},
            None,
            "no-command-scope",
        ))
        .await,
        StatusCode::FORBIDDEN,
        "insufficient_scope",
    )
    .await;
    assert_event_refusals(client, &token.token).await;

    let filters = format!("card_id=card&symbol={SYMBOL}");
    let mut initial = client.events(&token.token, &filters).await.unwrap();
    let checkpoint = frame(&mut initial).await;
    assert_eq!(checkpoint["type"], "checkpoint");
    let cursor = checkpoint["cursor"].as_str().unwrap();
    initial.close(None).await.unwrap();
    drop(initial);

    // Wait for dispatch while the client is disconnected so reconnect exercises replay.
    let mut dispatched = events.subscribe(Some(cursor)).unwrap();
    publisher.card(
        "outside",
        Judgement::StopTrade {
            stopped: true,
            reason_code: "execution_failed",
        },
    );
    SimulatedExecutor(publisher).observe_close(database).await;
    let symbol = || EventSubject::Instrument {
        symbol: SYMBOL.into(),
    };
    publisher.publish(
        symbol(),
        Judgement::Halted {
            trading_status: InstrumentTradingStatus::Halted,
        },
    );
    let halt_cursor = timeout(DEADLINE, async {
        for _ in 0..2 {
            dispatched.next().await.unwrap().unwrap();
        }
        dispatched.next().await.unwrap().unwrap().cursor.clone()
    })
    .await
    .expect("fixture events were not dispatched");

    let mut resumed = client
        .events(&token.token, &format!("{filters}&cursor={cursor}"))
        .await
        .unwrap();
    assert_eq!(frame(&mut resumed).await, checkpoint);
    let failure = frame(&mut resumed).await;
    assert_event(
        &failure,
        "card.execution.failed",
        &json!({"card_id":"card"}),
        &json!({"leg":"long", "phase":"submit", "reason_code":"rejected"}),
    );
    let halt = frame(&mut resumed).await;
    assert_event(
        &halt,
        "instrument.halted",
        &json!({"symbol":SYMBOL}),
        &json!({"trading_status":"halted"}),
    );
    assert_eq!(halt["cursor"], halt_cursor);
    assert_ne!(failure["id"], halt["id"]);

    publisher.publish(
        symbol(),
        Judgement::Resumed {
            trading_status: InstrumentTradingStatus::Trading,
        },
    );
    let resume = frame(&mut resumed).await;
    assert_event(
        &resume,
        "instrument.resumed",
        &json!({"symbol":SYMBOL}),
        &json!({"trading_status":"trading"}),
    );
    assert_ne!(halt["cursor"], resume["cursor"]);
    resumed.close(None).await.unwrap();
}
