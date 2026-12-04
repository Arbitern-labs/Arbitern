//! 驗收插件套件、SQLite 生命週期和本機 HTTP／Deno 管道。
//! 使用離線控制路由和虛構插件，無需交易所或交易賬戶。

use super::*;
use adapter_sqlite::SqlitePersistenceAdapter;
use arb_control_api::test_control_router::{RouterFixtureControl, build_offline_plugins};
use arb_domain::{AccessTokenGrant, AccessTokenScope, Subscription};
use arb_engine_core::{
    MarketChangeHub, MarketStore, SubscriptionRegistry, TickStore,
    core_events::{EventDispatcher, EventPublisher, EventSubject, Judgement},
};
use arb_ports::{MarketPipelineControl, MarketRoute};
use reqwest::{Client, StatusCode};
use std::{
    collections::HashSet,
    io::{Cursor, Write},
    time::Duration,
};

const ID: &str = "runtime-probe";
const SYMBOL: &str = "okx:swap:BTC-USDT-SWAP";
const PACKAGES: &str = "/api/v1/plugin-packages";
const REGISTRY: &str = "/api/v1/plugin-registry";
const HEALTH: &str = "/api/v1/health";
const ENTRY: &str = "/plugin-panels/runtime-probe/index.html";
const CATALOG: &str = "/api/core/v1/catalog";
const MANIFEST: &str = include_str!("../../../../plugins/fixtures/runtime-probe/plugin.json");
const MAIN: &str = include_str!("../../../../plugins/fixtures/runtime-probe/main.ts");
const PANEL: &str = include_str!("../../../../plugins/fixtures/runtime-probe/panel/index.html");

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let mut bytes = [0; 12];
        getrandom::fill(&mut bytes).unwrap();
        let path = env::temp_dir().join(format!("arbitern-plugin-{}", hex::encode(bytes)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn archive(files: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (path, content) in files {
        zip.start_file(*path, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn fixture(id: &str) -> Vec<u8> {
    let manifest = MANIFEST.replace(ID, id);
    archive(&[
        ("plugin.json", &manifest),
        ("main.ts", MAIN),
        ("panel/index.html", PANEL),
    ])
}

#[test]
fn validates_complete_typescript_graph() {
    let directory = Directory::new();
    let cases = [
        (
            "relative",
            "import { ping } from './lib/ping.ts'; export default { onStart: ping };",
            true,
        ),
        ("outside", "export { x } from '../outside.ts';", false),
        (
            "nested",
            "import './lib/escape.ts'; export default {};",
            false,
        ),
        (
            "dynamic",
            "void import('./lib/ping.ts'); export default {};",
            false,
        ),
        (
            "remote",
            "import 'https://example.invalid/module.ts'; export default {};",
            false,
        ),
        (
            "file",
            "import 'file:///outside.ts'; export default {};",
            false,
        ),
        ("npm", "import 'npm:example'; export default {};", false),
        (
            "pragma",
            "/// <reference path='../outside.ts'/>\nexport default {};",
            false,
        ),
        (
            "encoded",
            "import '.%2foutside.ts'; export default {};",
            false,
        ),
    ];
    for (id, main, allowed) in cases {
        let manifest = MANIFEST.replace(ID, id);
        let mut files = vec![
            ("plugin.json", manifest.as_str()),
            ("main.ts", main),
            ("panel/index.html", PANEL),
            ("lib/ping.ts", "export const ping = () => undefined;"),
        ];
        if id == "nested" {
            files.push(("lib/escape.ts", "import '../../outside.ts';"));
        }
        let path = directory.0.join(format!("{id}.zip"));
        fs::write(&path, archive(&files)).unwrap();
        let result = Source::Archive(path).extract(&directory.0.join(id));
        assert_eq!(result.is_ok(), allowed, "{id}: {:?}", result.err());
    }
}

#[test]
fn validates_archive_entry_types_and_paths() {
    let directory = Directory::new();
    let zipped = archive(&[
        ("plugin.json", MANIFEST),
        ("main.ts", MAIN),
        ("../escape", "unsafe"),
        ("panel/index.html", PANEL),
    ]);
    let path = directory.0.join("traversal.zip");
    fs::write(&path, zipped).unwrap();
    assert!(
        Source::Archive(path)
            .extract(&directory.0.join("traversal"))
            .is_err()
    );
    assert!(!directory.0.join("escape").exists());

    let path = directory.0.join("symlink.zip");
    let mut linked = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    linked
        .add_symlink(
            "linked.ts",
            "../outside.ts",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    linked.finish().unwrap();
    let error = Source::Archive(path)
        .extract(&directory.0.join("symlink"))
        .err()
        .unwrap();
    assert!(error.to_string().contains("regular files or directories"));

    let mut duplicate = archive(&[
        ("plugin.json", MANIFEST),
        ("main.ts", MAIN),
        ("one.txt", "a"),
        ("two.txt", "b"),
        ("panel/index.html", PANEL),
    ]);
    let offsets: Vec<_> = duplicate
        .windows(7)
        .enumerate()
        .filter_map(|(index, bytes)| (bytes == b"two.txt").then_some(index))
        .collect();
    for index in offsets {
        duplicate[index..index + 7].copy_from_slice(b"one.txt");
    }
    let path = directory.0.join("duplicate.zip");
    fs::write(&path, duplicate).unwrap();
    let error = Source::Archive(path)
        .extract(&directory.0.join("duplicate"))
        .err()
        .unwrap();
    assert!(error.to_string().contains("duplicate ZIP entries"));
}

struct NoPipelines;

#[async_trait]
impl MarketPipelineControl for NoPipelines {
    fn supports(&self, _: MarketRoute) -> bool {
        false
    }

    async fn reconcile(&self, _: MarketRoute, _: HashSet<Subscription>) -> Result<()> {
        unreachable!()
    }
}

fn test_deno() -> Option<PathBuf> {
    let deno = resolve_deno().unwrap();
    if deno.is_none() {
        eprintln!("skipping plugin runtime test: Deno is unavailable");
    }
    deno
}

struct Server {
    runtime: PluginRuntime,
    shutdown: CancellationToken,
    operator: String,
    private: String,
    client: Client,
    tasks: Vec<JoinHandle<()>>,
    publisher: EventPublisher,
}

impl Server {
    async fn start(
        directory: &Path,
        db: Arc<SqlitePersistenceAdapter>,
        tokens: Arc<AccessTokenService>,
        deno: &Path,
    ) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let shutdown = CancellationToken::new();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let paths = RuntimePaths {
            bundled: directory.join("bundled"),
            sdk: repo.join("plugins/sdk"),
            deno: Some(deno.to_path_buf()),
        };
        let (runtime, api) = PluginRuntime::prepare_with_paths(
            directory,
            db.clone(),
            tokens.clone(),
            shutdown.clone(),
            paths,
        )
        .await
        .unwrap();
        let tick = Arc::new(TickStore::new());
        let market = Arc::new(MarketStore::new());
        let subscriptions = Arc::new(
            SubscriptionRegistry::new(
                [],
                Arc::new(NoPipelines),
                tick.clone(),
                Arc::new(MarketChangeHub::new()),
                market.clone(),
            )
            .unwrap(),
        );
        let (events, publisher, stream) = EventDispatcher::start(shutdown.clone()).unwrap();
        let (control, core, accounts) = build_offline_plugins(
            directory,
            tick,
            market,
            subscriptions,
            RouterFixtureControl {
                reset: Arc::default(),
                access_tokens: tokens,
                control_state: db,
                event_stream: Some(stream),
                shutdown: shutdown.clone(),
            },
            api.control,
        );
        let operator = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let operator_url = format!("http://{}", operator.local_addr().unwrap());
        let private_url = format!("http://{}", api.listener.local_addr().unwrap());
        let tasks = vec![
            serve(operator, control, shutdown.clone()),
            serve(api.listener, core, shutdown.clone()),
            tokio::spawn(async move {
                events.join().await;
                accounts.join().await.unwrap();
            }),
        ];
        runtime.activate().await;
        Self {
            runtime,
            shutdown,
            operator: operator_url,
            private: private_url,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(6))
                .build()
                .unwrap(),
            tasks,
            publisher,
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.operator))
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.request(reqwest::Method::GET, path)
            .send()
            .await
            .unwrap()
    }

    async fn upload(&self, body: Vec<u8>) -> StatusCode {
        self.request(reqwest::Method::POST, PACKAGES)
            .body(body)
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn change(&self, id: &str, body: Value) -> StatusCode {
        self.request(reqwest::Method::PUT, &format!("{PACKAGES}/{id}"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn panel(&self, id: &str, op: &str, args: Value) -> reqwest::Response {
        self.request(reqwest::Method::POST, &format!("{PACKAGES}/{id}/panel"))
            .json(&json!({"op":op, "args":args}))
            .send()
            .await
            .unwrap()
    }

    async fn result(&self, op: &str, args: Value) -> Value {
        self.panel(ID, op, args)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn wait_status(&self, id: &str, status: &str) {
        tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                let plugins: Vec<Value> = self.get(PACKAGES).await.json().await.unwrap();
                if plugins
                    .iter()
                    .any(|plugin| plugin["id"] == id && plugin["status"] == status)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{id} did not reach {status}"));
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.runtime.join().await.unwrap();
        for task in self.tasks {
            task.await.unwrap();
        }
    }
}

fn serve(
    listener: TcpListener,
    router: axum::Router,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
        .unwrap();
    })
}

fn approval(scopes: &[&str], symbols: &[&str]) -> Value {
    json!({"net": [], "core": {"scopes": scopes, "grants": {"symbolKeys": symbols}}})
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // The acceptance covers one persisted lifecycle across both Core startups.
async fn plugin_runtime_deno_lifecycle() {
    let Some(deno) = test_deno() else {
        return;
    };
    let directory = Directory::new();
    let bundled = directory.0.join("bundled/bundled-probe");
    fs::create_dir_all(bundled.join("panel")).unwrap();
    fs::write(
        bundled.join("plugin.json"),
        MANIFEST.replace(ID, "bundled-probe"),
    )
    .unwrap();
    fs::write(bundled.join("main.ts"), MAIN).unwrap();
    fs::write(bundled.join("panel/index.html"), PANEL).unwrap();

    let db = Arc::new(SqlitePersistenceAdapter::open(directory.0.join("plugins.sqlite3")).unwrap());
    let tokens = Arc::new(AccessTokenService::new(db.clone()));
    let server = Server::start(&directory.0, db.clone(), tokens.clone(), &deno).await;
    let _stop_on_failure = server.shutdown.clone().drop_guard();
    server.wait_status("bundled-probe", "disabled").await;
    assert!(
        server
            .get(REGISTRY)
            .await
            .json::<Vec<Value>>()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry["active"] == false)
    );
    assert_eq!(
        server
            .upload(vec![0; usize::try_from(package::MAX_ARCHIVE).unwrap() + 1])
            .await,
        StatusCode::BAD_REQUEST,
    );
    assert_eq!(server.upload(fixture(ID)).await, StatusCode::CREATED);
    assert_eq!(server.upload(fixture(ID)).await, StatusCode::CONFLICT);
    let identity = db
        .load_plugins()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.id == ID)
        .unwrap()
        .token_id;
    fs::write(
        directory
            .0
            .join("plugins/runtime-probe/runtime-probe-outside.txt"),
        "outside",
    )
    .unwrap();
    assert_eq!(
        server.change(ID, json!({"enabled": true})).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server
            .change(
                ID,
                json!({"enabled": true, "approval": approval(&["cmd:cards"], &[])})
            )
            .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(server.change(ID, json!({"enabled": true, "approval": approval(&[], &[]), "settings":{"secret":"test-only-secret"}})).await, StatusCode::NO_CONTENT);
    server.wait_status(ID, "ready").await;
    assert!(
        !server
            .get(PACKAGES)
            .await
            .text()
            .await
            .unwrap()
            .contains("test-only-secret")
    );
    let panel = server.get(ENTRY).await;
    assert_eq!(panel.status(), StatusCode::OK);
    assert!(
        panel.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox allow-scripts")
    );
    assert_eq!(
        server
            .get("/plugin-panels/runtime-probe/main.ts")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .panel("bundled-probe", "echo", json!(1))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server.panel(ID, "missing", Value::Null).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server
            .request(reqwest::Method::POST, &format!("{PACKAGES}/{ID}/panel"))
            .header("sec-fetch-site", "cross-site")
            .json(&json!({"op":"echo","args":1}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    for op in [
        "net.denied",
        "read.denied",
        "write.denied",
        "core.denied",
        "storage.limit",
    ] {
        assert_eq!(server.result(op, Value::Null).await["denied"], true, "{op}");
    }
    assert_eq!(server.result("echo", json!({"a":1})).await, json!({"a":1}));
    server
        .result("storage.write", json!({"path":"state","value":"saved"}))
        .await;
    assert_eq!(
        server
            .client
            .get(format!("{}{HEALTH}", server.private))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let operator_token = tokens
        .issue("operator".into(), [AccessTokenScope::ReadCatalog].into(), 1)
        .await
        .unwrap();
    assert_eq!(
        server
            .client
            .get(format!("{}{CATALOG}", server.private))
            .bearer_auth(operator_token.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let instance = tokens
        .issue_plugin_instance(
            "fixture-verifier",
            "fixture",
            [AccessTokenScope::ReadCatalog].into(),
            AccessTokenGrant::default(),
            1,
        )
        .await
        .unwrap();
    for (base, status) in [
        (&server.private, StatusCode::OK),
        (&server.operator, StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(
            server
                .client
                .get(format!("{base}{CATALOG}"))
                .bearer_auth(&instance.token)
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }
    tokens.revoke_plugin_instance("fixture-verifier").await;
    assert_eq!(
        server
            .client
            .get(format!("{}{CATALOG}", server.private))
            .bearer_auth(&instance.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(tokens.list().await.unwrap().len(), 1);

    let mut revocations = tokens.subscribe_revocations();
    assert_eq!(
        server
            .change(
                ID,
                json!({"approval":approval(&["read:events"], &[SYMBOL])})
            )
            .await,
        StatusCode::NO_CONTENT
    );
    assert!(
        revocations
            .recv()
            .await
            .unwrap()
            .starts_with(&format!("plugin:{identity}:"))
    );
    server.wait_status(ID, "ready").await;
    assert_eq!(server.result("ws.auth", Value::Null).await["opened"], true);
    assert_eq!(
        server
            .change(ID, json!({"approval":approval(&[], &[])}))
            .await,
        StatusCode::NO_CONTENT
    );
    let revoked = revocations.recv().await.unwrap();
    assert!(
        !tokens
            .for_plugin_instances()
            .has_active_scope(&revoked, AccessTokenScope::ReadEvents)
            .await
            .unwrap()
    );
    server.wait_status(ID, "ready").await;
    assert_eq!(server.result("ws.auth", Value::Null).await["opened"], false);

    for op in ["crash", "hang"] {
        let failure = server.panel(ID, op, Value::Null);
        let (failure, health) = tokio::join!(failure, server.get(HEALTH));
        assert_eq!(failure.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(health.status(), StatusCode::OK);
        server.wait_status(ID, "ready").await;
        assert_eq!(
            server
                .result("storage.read", json!({"path":"state","value":""}))
                .await,
            "saved"
        );
    }
    let plugin_db = directory
        .0
        .join("plugins")
        .join(ID)
        .join("data/plugin.sqlite3");
    let core_db = directory.0.join("plugins.sqlite3");
    let core_bytes = fs::read(&core_db).unwrap();
    let literal = "quoted ' value";
    assert_eq!(
        server
            .result("db.read", json!({"path":"","value":literal}))
            .await,
        json!([[literal]])
    );
    assert_eq!(server.result("db.file.denied", Value::Null).await, true);
    assert!(plugin_db.is_file());
    assert_eq!(fs::read(core_db).unwrap(), core_bytes);

    assert_eq!(
        server
            .change(
                "bundled-probe",
                json!({"enabled":true,"approval":approval(&[], &[])})
            )
            .await,
        StatusCode::NO_CONTENT
    );
    server.wait_status("bundled-probe", "ready").await;
    let bundled_db = directory
        .0
        .join("plugins/bundled-probe/data/plugin.sqlite3");
    assert!(bundled_db.is_file());
    let old_bundled = db
        .load_plugins()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.id == "bundled-probe")
        .unwrap()
        .token_id;
    assert_eq!(
        server
            .request(
                reqwest::Method::DELETE,
                &format!("{PACKAGES}/bundled-probe")
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    server.stop().await;

    let orphan = directory.0.join("plugins/orphan/package");
    fs::create_dir_all(&orphan).unwrap();
    let server = Server::start(&directory.0, db.clone(), tokens, &deno).await;
    let _stop_on_failure = server.shutdown.clone().drop_guard();
    assert!(!orphan.exists());
    server.wait_status(ID, "ready").await;
    server.wait_status("bundled-probe", "available").await;
    assert_eq!(
        server
            .request(
                reqwest::Method::POST,
                &format!("{PACKAGES}/bundled-probe/reinstall")
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let reinstalled = db
        .load_plugins()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.id == "bundled-probe")
        .unwrap();
    assert_ne!(reinstalled.token_id, old_bundled);
    assert!(!reinstalled.enabled);
    assert!(!bundled_db.exists());
    assert_eq!(
        server.change(ID, json!({"enabled":false})).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        server.panel(ID, "echo", Value::Null).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(server.get(ENTRY).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        server
            .request(reqwest::Method::DELETE, &format!("{PACKAGES}/{ID}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(!plugin_db.exists());
    assert!(!directory.0.join("plugins").join(ID).exists());
    server.stop().await;
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One installed process lifecycle covers denial, approval and revocation.
async fn bundled_opportunities_requires_exact_source_approval() {
    let Some(deno) = test_deno() else {
        return;
    };
    let directory = Directory::new();
    for (id, files) in [
        (
            "opportunities",
            &["plugin.json", "main.ts", "boards.ts"][..],
        ),
        ("xsec", &["plugin.json", "main.ts"][..]),
    ] {
        let bundled = directory.0.join("bundled").join(id);
        fs::create_dir_all(bundled.join("panel")).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins")
            .join(id);
        for file in files {
            fs::copy(source.join(file), bundled.join(file)).unwrap();
        }
        fs::write(bundled.join("panel/index.html"), PANEL).unwrap();
    }

    let db = Arc::new(SqlitePersistenceAdapter::open(directory.0.join("plugins.sqlite3")).unwrap());
    let server = Server::start(
        &directory.0,
        db.clone(),
        Arc::new(AccessTokenService::new(db)),
        &deno,
    )
    .await;
    let _stop_on_failure = server.shutdown.clone().drop_guard();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let source_task = serve(
        listener,
        axum::Router::new().route(
            "/boards",
            axum::routing::get({
                let hits = hits.clone();
                move || {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        axum::Json(json!({"priceOpportunities": [], "fundingOpportunities": []}))
                    }
                }
            }),
        ),
        server.shutdown.clone(),
    );
    let mut approved = approval(&["read:catalog", "read:markets"], &[]);
    let id = "opportunities";
    server.wait_status(id, "ready").await;
    server.wait_status("xsec", "ready").await;
    let status = async || {
        server
            .panel(id, "boards", json!({}))
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    assert_eq!(status().await["status"], "unconfigured");
    let settings = json!({"sourceUrl":format!("http://{address}/boards")});
    approved["net"] = json!(["127.0.0.1:1"]);
    assert_eq!(
        server
            .change(id, json!({"settings":settings,"approval":approved}))
            .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server.change(id, json!({"settings":settings})).await,
        StatusCode::NO_CONTENT
    );
    server.wait_status(id, "ready").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match status().await["status"].as_str() {
                Some("unavailable") => break,
                Some("loading") => tokio::time::sleep(Duration::from_millis(40)).await,
                state => panic!("unexpected source state without approval: {state:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 0);

    approved["net"] = json!([address.to_string()]);
    assert_eq!(
        server.change(id, json!({"approval":approved})).await,
        StatusCode::NO_CONTENT
    );
    server.wait_status(id, "ready").await;
    let ready = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let result = status().await;
            if result["status"] == "ready" {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap();
    assert!(hits.load(std::sync::atomic::Ordering::Relaxed) >= 2);
    let page: Value = server
        .panel(
            id,
            "board.page",
            json!({"board":"spread","offset":0,"revision":ready["revision"]}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["rows"], json!([]));
    assert_eq!(
        server
            .change(id, json!({"settings":{"sourceUrl":""}}))
            .await,
        StatusCode::NO_CONTENT
    );
    server.wait_status(id, "ready").await;
    assert_eq!(status().await["status"], "unconfigured");
    server.stop().await;
    source_task.await.unwrap();
}

#[test]
fn plugin_database_enforces_isolation_and_limits() {
    use adapter_sqlite::plugin_database::{FILE_NAME, Request};

    let directory = Directory::new();
    let data = directory.0.join("plugin");
    let other = directory.0.join("other");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&other).unwrap();
    let call = |data: &Path, request: Value| {
        serde_json::from_value::<Request>(request)
            .unwrap()
            .run(data)
            .map_err(|error| error.to_string())
    };
    let sql = |method: &str, sql: &str, params: Value| {
        call(
            &data,
            json!({"method":method,"statement":{"sql":sql,"params":params}}),
        )
    };
    let control = directory.0.join("control.sqlite3");
    drop(SqlitePersistenceAdapter::open(&control).unwrap());
    let original = fs::read(&control).unwrap();

    for path in [&control, &other.join(FILE_NAME)] {
        assert!(sql("execute", "ATTACH DATABASE ? AS foreign_db", json!([path])).is_err());
    }
    assert!(sql("execute", "DETACH DATABASE main", json!([])).is_err());
    assert!(sql("query", "SELECT load_extension(?)", json!(["extension"])).is_err());
    assert!(sql("query", "PRAGMA page_size", json!([])).is_ok());
    assert!(sql("execute", "PRAGMA max_page_count = 1000000", json!([])).is_err());
    assert!(sql("execute", "CREATE TABLE t (data)", json!([])).is_ok());
    assert!(sql("execute", "INSERT INTO t VALUES (?); SELECT 1", json!([1])).is_err());

    assert!(
        call(
            &data,
            json!({"method":"transaction","statements":[
                {"sql":"INSERT INTO t VALUES (?)","params":["rolled back"]},
                {"sql":"INSERT INTO missing VALUES (?)","params":[1]}
            ]})
        )
        .is_err()
    );
    assert_eq!(
        sql("query", "SELECT * FROM t", json!([])).unwrap(),
        json!([])
    );

    assert_eq!(sql("execute", "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?) INSERT INTO t SELECT zeroblob(?) FROM seq", json!([40, 512 * 1024])).unwrap_err(), "database size quota exceeded");
    assert_eq!(sql("query", "WITH RECURSIVE spin(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM spin) SELECT sum(n) FROM spin", json!([])).unwrap_err(), "database statement time limit exceeded");
    assert_eq!(
        sql("query", "SELECT printf('%0*d', ?, 0)", json!([50_000])).unwrap_err(),
        "database result byte limit exceeded"
    );
    assert_eq!(sql("query", "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?) SELECT n FROM seq", json!([513])).unwrap_err(), "database row limit exceeded");

    assert_eq!(fs::read(control).unwrap(), original);
    assert!(!other.join(FILE_NAME).exists());
    assert!(fs::metadata(data.join(FILE_NAME)).unwrap().len() <= 16 * 1024 * 1024);
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Keep approval and the two-stream check on one instance.
async fn bundled_notifications_uses_approved_hosts_and_subjects() {
    let Some(deno) = test_deno() else {
        return;
    };
    let directory = Directory::new();
    let id = "notifications";
    let bundled = directory.0.join("bundled").join(id);
    fs::create_dir_all(bundled.join("panel")).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/notifications");
    for file in ["plugin.json", "main.ts", "delivery.ts"] {
        fs::copy(source.join(file), bundled.join(file)).unwrap();
    }
    fs::write(bundled.join("panel/index.html"), PANEL).unwrap();

    let db = Arc::new(SqlitePersistenceAdapter::open(directory.0.join("plugins.sqlite3")).unwrap());
    let server = Server::start(
        &directory.0,
        db.clone(),
        Arc::new(AccessTokenService::new(db)),
        &deno,
    )
    .await;
    let _stop_on_failure = server.shutdown.clone().drop_guard();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let (received, mut messages) = tokio::sync::mpsc::unbounded_channel();
    let http_task = serve(
        listener,
        axum::Router::new().route(
            "/fixture",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let received = received.clone();
                async move {
                    received.send(body).unwrap();
                    axum::Json(json!({"code":0}))
                }
            }),
        ),
        server.shutdown.clone(),
    );
    let panel = async |op: &str, args: Value| {
        server
            .panel(id, op, args)
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    server.wait_status(id, "ready").await;
    assert_eq!(panel("channels", Value::Null).await["channels"], json!([]));

    let symbols: Vec<_> = (0..65)
        .map(|i| format!("okx:swap:TEST{i}-USDT-SWAP"))
        .collect();
    let settings = json!({"channels":json!([{
        "id":"fixture","name":"Local","kind":"lark","cards":[],"symbols":symbols,"selfChecks":true,
        "url":format!("http://{host}/fixture?secret=fixture-secret")
    }]).to_string()});
    assert_eq!(
        server.change(id, json!({"settings": settings})).await,
        StatusCode::NO_CONTENT
    );
    server.wait_status(id, "ready").await;
    let list = server.get(PACKAGES).await.text().await.unwrap();
    assert!(list.contains(&host));
    assert!(!list.contains("fixture-secret"));
    assert_eq!(
        panel("channel.test", json!({"id":"fixture"})).await["status"],
        "host_not_approved"
    );
    assert!(messages.try_recv().is_err());

    let mut approved = approval(
        &["read:events", "read:selfcheck"],
        &["okx:swap:ETH-USDT-SWAP"],
    );
    approved["net"] = json!([host]);
    assert_eq!(
        server.change(id, json!({"approval": approved})).await,
        StatusCode::BAD_REQUEST
    );
    approved["core"]["grants"]["symbolKeys"] = json!(symbols);
    assert_eq!(
        server.change(id, json!({"approval": approved})).await,
        StatusCode::NO_CONTENT
    );
    server.wait_status(id, "ready").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if panel("channels", Value::Null).await["channels"][0]["status"] == "listening" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        panel("channel.test", json!({"id":"fixture"})).await["ok"],
        true
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), messages.recv())
            .await
            .unwrap(),
        Some(json!({"msg_type":"text","content":{"text":"通知渠道測試\nArbitern"}}))
    );
    server.publisher.publish(
        EventSubject::SelfCheck,
        Judgement::SelfCheckCompleted {
            run_id: "public-run".into(),
            failed_checks: 1,
            venues_failed: vec![arb_domain::Venue::Okx],
        },
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), messages.recv())
            .await
            .unwrap(),
        Some(json!({
            "msg_type": "text",
            "content": {"text": "自檢完成：public-run\n結果：fail，失敗檢查：1\n失敗交易所：okx"}
        }))
    );
    assert!(
        directory
            .0
            .join("plugins/notifications/data/plugin.sqlite3")
            .is_file()
    );
    server.stop().await;
    http_task.await.unwrap();
}
