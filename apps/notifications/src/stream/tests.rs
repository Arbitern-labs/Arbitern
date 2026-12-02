//! 本地 Core 串流夾具檢查授權拒絕、回放去重、斷線續接、批次緩衝與重同步。

use super::*;
use adapter_sqlite::SqlitePersistenceAdapter;
use arb_domain::{Notification, NotificationConfig};
use arb_ports::{NotificationDeliveryError, NotificationDeliveryPort, NotificationStatePort};
use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::{RawQuery, WebSocketUpgrade, ws::Message as ServerMessage},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};

#[derive(Default)]
struct Received(Mutex<Vec<Vec<String>>>);

#[async_trait]
impl NotificationDeliveryPort for Received {
    async fn deliver(
        &self,
        _: &NotificationConfig,
        lines: &[String],
    ) -> Result<(), NotificationDeliveryError> {
        self.0.lock().unwrap().push(lines.to_vec());
        Ok(())
    }
}

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let mut bytes = [0; 12];
        getrandom::fill(&mut bytes).unwrap();
        let path =
            std::env::temp_dir().join(format!("arbitern-notifications-{}", hex::encode(bytes)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn event(id: &str, cursor: &str, text: &str) -> Value {
    json!({
        "type":"card.price_alert.triggered", "subject":{"card_id":"card-a"},
        "id":id, "cursor":cursor, "notification_lines":[text]
    })
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn worker_reconnects_at_checkpoint_dedups_recovers_and_observes_revocation() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temp = Temp::new();
    let channels =
        Arc::new(SqlitePersistenceAdapter::open(temp.0.join("channels.sqlite3")).unwrap());
    channels
        .insert_notification(Notification {
            id: "channel".into(),
            alias: "channel".into(),
            disabled: false,
            cooldown_ms: 0,
            config: NotificationConfig::Lark {
                webhook_url: "https://example.test/hook".into(),
            },
        })
        .await
        .unwrap();
    let received = Arc::new(Received::default());
    let progress_path = temp.0.join("progress.sqlite3");
    let progress = Arc::new(Progress::open(&progress_path).unwrap());
    let shard = Shard::new(
        "fixture-bearer".into(),
        vec![Subject::CardId("card-a".into())],
    )
    .unwrap();
    let key = shard.key.clone();
    let requests = Arc::new(AtomicUsize::new(0));
    let resync_reads = Arc::new(AtomicUsize::new(0));
    let reads = resync_reads.clone();
    let (sent, mut observed) = mpsc::channel(8);
    let app = Router::new()
        .route(
            "/api/core/v1/cards/card-a",
            get(move |headers: HeaderMap| {
                let reads = reads.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-bearer");
                    reads.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"id":"card-a"}))
                }
            }),
        )
        .route(
            "/api/core/v1/events/stream",
            get(
                move |headers: HeaderMap, RawQuery(query): RawQuery, ws: WebSocketUpgrade| {
                    let calls = requests.clone();
                    let sent = sent.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bearer fixture-bearer");
                        let request = calls.fetch_add(1, Ordering::SeqCst);
                        sent.send(query.unwrap()).await.unwrap();
                        if request == 3 {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        ws.on_upgrade(move |mut socket| async move {
                            let checkpoint = |cursor| json!({"type":"checkpoint","cursor":cursor});
                            let frames = match request {
                                0 => vec![
                                    checkpoint("start"),
                                    event("id-1", "p1", "价格 A"),
                                    event("id-2", "p2", "价格 B"),
                                    event("id-3", "p3", "价格 C"),
                                    checkpoint("caught-up"),
                                ],
                                1 => vec![
                                    event("id-1", "repeat", "价格 A"),
                                    json!({"type":"resync_required"}),
                                ],
                                2 => vec![checkpoint("after-gap")],
                                _ => unreachable!(),
                            };
                            for frame in frames {
                                socket
                                    .send(ServerMessage::Text(frame.to_string().into()))
                                    .await
                                    .unwrap();
                            }
                            let _ = socket.send(ServerMessage::Close(None)).await;
                        })
                    }
                },
            ),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    let statuses = Arc::new(Mutex::new(vec![shard.status(&progress).unwrap()]));
    let worker = Worker {
        origin,
        http: reqwest::Client::new(),
        notifications: NotificationService::new(channels, received.clone()),
        statuses: statuses.clone(),
        progress,
    };
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(run(shard, worker, 0, shutdown.clone()));
    timeout(Duration::from_secs(12), async {
        for query in [
            "card_id=card-a",
            "card_id=card-a&cursor=caught-up",
            "card_id=card-a",
            "card_id=card-a&cursor=after-gap",
        ] {
            assert_eq!(observed.recv().await.unwrap(), query);
        }
        while statuses.lock().unwrap()[0].state != "unauthorized" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(resync_reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        *received.0.lock().unwrap(),
        [
            ["价格 A".to_owned()].to_vec(),
            vec!["价格 B".to_owned(), "价格 C".to_owned()]
        ]
    );
    shutdown.cancel();
    task.await.unwrap();
    let reopened = Progress::open(&progress_path).unwrap();
    assert_eq!(reopened.load(&key).unwrap(), (Some("after-gap".into()), 1));
    assert!(reopened.seen("id-1").unwrap());
    server.abort();
}

#[test]
fn only_granted_instrument_notifications_are_formatted_for_delivery() {
    let progress = Progress::open(Path::new(":memory:")).unwrap();
    let symbols = ["binance:spot:BTCUSDT", "binance:spot:ETHUSDT"];
    let shard = Shard::new(
        "fixture-bearer".into(),
        symbols
            .iter()
            .map(|symbol| Subject::Symbol((*symbol).into()))
            .collect(),
    )
    .unwrap();
    let frame = |symbol: &str, kind: &str, status: &str| {
        serde_json::from_value::<Event>(json!({
            "type":kind, "subject":{"symbol":symbol},
            "id":format!("{symbol}-{status}"), "cursor":"position",
            "notification_lines":[format!("{symbol} {status}")],
        }))
        .unwrap()
    };
    let mut batch = Batch::default();
    for symbol in symbols {
        batch
            .push(
                &shard,
                &progress,
                frame(symbol, "instrument.halted", "HALTED"),
            )
            .unwrap();
        batch
            .push(
                &shard,
                &progress,
                frame(symbol, "instrument.resumed", "TRADING"),
            )
            .unwrap();
    }
    assert!(
        batch
            .push(
                &shard,
                &progress,
                frame(
                    "binance:usdm_futures:BTCUSDT",
                    "instrument.halted",
                    "HALTED"
                )
            )
            .is_err()
    );
    assert_eq!(
        batch.lines,
        [
            "binance:spot:BTCUSDT HALTED",
            "binance:spot:BTCUSDT TRADING",
            "binance:spot:ETHUSDT HALTED",
            "binance:spot:ETHUSDT TRADING",
        ]
    );
}

#[test]
fn more_than_two_full_shards_use_distinct_named_deployment_identities() {
    let dir = Temp::new();
    let manifest = dir.0.join("identities.json");
    fs::write(dir.0.join("one"), "fixture-1").unwrap();
    fs::write(dir.0.join("two"), "fixture-2").unwrap();
    let subjects = (0..129)
        .map(|index| format!("binance:spot:T{index}USDT"))
        .collect::<Vec<_>>();
    let mut identities = json!([
        {"name":"notifications","secretFile":"one","scopes":["read:events"],"grants":{"symbolKeys":subjects[..128]}},
        {"name":"notifications-2","secretFile":"two","scopes":["read:events"],"grants":{"symbolKeys":subjects[128..]}},
    ]);
    fs::write(&manifest, identities.to_string()).unwrap();
    let shards = load_shards(&manifest).unwrap();
    assert_eq!(
        shards
            .iter()
            .map(|shard| shard.subjects.len())
            .collect::<Vec<_>>(),
        [64, 64, 1]
    );
    assert_eq!(shards[0].bearer, shards[1].bearer);
    assert_ne!(shards[0].bearer, shards[2].bearer);
    assert_eq!(
        shards
            .iter()
            .map(|shard| &shard.key)
            .collect::<HashSet<_>>()
            .len(),
        3
    );
    identities[0]["grants"]["symbolKeys"] = json!(subjects);
    fs::write(&manifest, identities.to_string()).unwrap();
    assert!(load_shards(&manifest).is_err());
}
