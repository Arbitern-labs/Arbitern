//! 通知插件程序入口。裝配獨立卷、Core v1 訂閱、渠道投遞和操作員 HTTP 介面；交易判定由 Core 擁有。

mod operator;
mod progress;
mod stream;

use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use adapter_notification::NotificationHttpAdapter;
use adapter_sqlite::SqlitePersistenceAdapter;
use anyhow::{Context, Result, ensure};
use arb_domain::NotificationConfig;
use arb_notification_service::NotificationService;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, Method, StatusCode},
    routing::get,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use tower_http::{cors::CorsLayer, services::ServeFile};
use url::Url;

use crate::{
    operator::{Delivery, Operator},
    progress::Progress,
    stream::{Status, Worker},
};

type StreamStatuses = Arc<Mutex<Vec<Status>>>;

#[derive(Clone, Serialize)]
struct PanelStatus {
    mode: &'static str,
    streams: Vec<Status>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("TLS provider already installed"))?;

    // 先驗證部署配置和卷，所有串流及 HTTP listener 隨同一個停機信號退出。
    let origin = Url::parse(&env::var("ARBITERN_CORE_ORIGIN")?)?;
    ensure!(
        matches!(origin.scheme(), "http" | "https")
            && origin.host().is_some()
            && origin.username().is_empty()
            && origin.password().is_none()
            && origin.path() == "/"
            && origin.query().is_none()
            && origin.fragment().is_none(),
        "invalid Core origin"
    );
    let shards = stream::load_shards(&PathBuf::from(env::var("NOTIFICATIONS_IDENTITIES_FILE")?))?;
    let operator_secret = fs::read_to_string(env::var("NOTIFICATIONS_OPERATOR_SECRET_FILE")?)?;
    let operator_secret = operator_secret.trim();
    ensure!(
        operator_secret.len() >= 32 && operator_secret.bytes().all(|byte| byte.is_ascii_graphic()),
        "invalid operator secret"
    );
    let secret_hash = Sha256::digest(operator_secret).into();
    let delivery = Arc::new(delivery()?);
    let mode = if delivery.destinations.is_empty() {
        "log-only"
    } else {
        "test"
    };

    let data = PathBuf::from(env::var("NOTIFICATIONS_DATA_DIR")?);
    fs::create_dir_all(&data)?;
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700))?;
    let channels = Arc::new(SqlitePersistenceAdapter::open(
        data.join("channels.sqlite3"),
    )?);
    let progress = Arc::new(Progress::open(&data.join("events.sqlite3"))?);
    let service = NotificationService::new(channels.clone(), delivery.clone());
    let statuses = Arc::new(Mutex::new(
        shards
            .iter()
            .map(|shard| shard.status(&progress))
            .collect::<Result<Vec<_>>>()?,
    ));
    let worker = Worker {
        origin,
        http: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()?,
        progress,
        notifications: service.clone(),
        statuses: statuses.clone(),
    };
    let shutdown = CancellationToken::new();
    let mut terminate = signal(SignalKind::terminate())?;
    let port = env::var("PORT")
        .unwrap_or_else(|_| "8789".into())
        .parse::<u16>()?;
    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    let router = panel_router(mode, statuses).merge(operator::router(Operator {
        secret_hash,
        channels,
        service,
        delivery,
    }));

    // HTTP 提供操作員入口和監控。停機取消各串流後 join，再讓 supervisor 接管退出狀態。
    let mut tasks = JoinSet::new();
    for (index, shard) in shards.into_iter().enumerate() {
        tasks.spawn(stream::run(shard, worker.clone(), index, shutdown.clone()));
    }
    let server =
        axum::serve(listener, router).with_graceful_shutdown(shutdown.clone().cancelled_owned());
    let mut server = std::pin::pin!(std::future::IntoFuture::into_future(server));
    let stopped = tokio::select! {
        result = &mut server => Some(result),
        _ = terminate.recv() => None,
        _ = tokio::signal::ctrl_c() => None,
        _ = tasks.join_next() => Some(Err(std::io::Error::other("event worker exited unexpectedly"))),
    };
    shutdown.cancel();
    while let Some(result) = tasks.join_next().await {
        result.context("notification stream task failed")?;
    }
    match stopped {
        Some(result) => result?,
        None => server.await?,
    }
    Ok(())
}

fn delivery() -> Result<Delivery> {
    let destinations = if let Some(path) = env::var_os("NOTIFICATIONS_TEST_DESTINATIONS_FILE") {
        let values: Vec<NotificationConfig> = serde_json::from_slice(&fs::read(path)?)
            .map_err(|_| anyhow::anyhow!("invalid test destinations file"))?;
        ensure!(
            !values.is_empty() && values.iter().all(NotificationConfig::is_valid),
            "invalid test destinations"
        );
        values
    } else {
        Vec::new()
    };
    Ok(Delivery {
        destinations,
        http: NotificationHttpAdapter::without_redirects()?,
    })
}

fn panel_router(mode: &'static str, statuses: StreamStatuses) -> Router {
    let panel = PathBuf::from(
        env::var_os("NOTIFICATIONS_PANEL_DIR")
            .unwrap_or_else(|| "plugins/notifications/panel".into()),
    );
    let panel_status = Router::new()
        .route("/status", get(status))
        .with_state((mode, statuses))
        .layer(
            CorsLayer::new()
                .allow_origin(HeaderValue::from_static("null"))
                .allow_methods([Method::GET]),
        );
    Router::new()
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .route_service("/", ServeFile::new(panel.join("index.html")))
        .route_service("/panel.js", ServeFile::new(panel.join("panel.js")))
        .merge(panel_status)
}

async fn status(
    State((mode, streams)): State<(&'static str, StreamStatuses)>,
) -> Json<PanelStatus> {
    Json(PanelStatus {
        mode,
        streams: streams.lock().unwrap().clone(),
    })
}
