//! Core v1 訂閱及恢復。將獲授權的通知事件交給共享投遞服務，持久化消費位置；不重算交易判定。

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, bail, ensure};
use arb_domain::{AccessTokenGrant, AccessTokenScope};
use arb_notification_service::NotificationService;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest, http::header::AUTHORIZATION},
};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::progress::Progress;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    name: String,
    secret_file: PathBuf,
    scopes: BTreeSet<AccessTokenScope>,
    grants: AccessTokenGrant,
}

#[derive(Clone, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum Subject {
    CardId(String),
    Symbol(String),
}

pub(crate) struct Shard {
    bearer: Arc<str>,
    subjects: Vec<Subject>,
    key: String,
}

pub(crate) fn load_shards(path: &Path) -> Result<Vec<Shard>> {
    let identities: Vec<Identity> = serde_json::from_slice(&fs::read(path)?)
        .map_err(|_| anyhow::anyhow!("invalid deployment identity manifest"))?;
    let mut shards = Vec::new();
    let mut all_subjects = HashSet::new();
    let mut tokens = HashSet::new();
    let mut names = HashSet::new();
    for identity in identities.into_iter().filter(|identity| {
        identity.name == "notifications" || identity.name.starts_with("notifications-")
    }) {
        ensure!(
            names.insert(identity.name),
            "duplicate notification identity"
        );
        ensure!(
            identity.grants.is_valid()
                && identity.grants.command_card_ids.is_empty()
                && identity.scopes.contains(&AccessTokenScope::ReadEvents)
                && identity.scopes.iter().all(|scope| matches!(
                    scope,
                    AccessTokenScope::ReadEvents | AccessTokenScope::ReadCards
                ))
                && (identity.grants.card_ids.is_empty()
                    || identity.scopes.contains(&AccessTokenScope::ReadCards)),
            "invalid notification scopes or grants"
        );
        let bearer = fs::read_to_string(
            path.parent()
                .unwrap_or_else(|| Path::new(""))
                .join(identity.secret_file),
        )?
        .trim()
        .to_owned();
        ensure!(
            !bearer.is_empty() && tokens.insert(bearer.clone()),
            "missing or repeated notification bearer"
        );
        let subjects = identity
            .grants
            .card_ids
            .into_iter()
            .map(Subject::CardId)
            .chain(identity.grants.symbol_keys.into_iter().map(Subject::Symbol))
            .collect::<Vec<_>>();
        ensure!(
            (1..=128).contains(&subjects.len()),
            "each notification identity needs 1 to 128 subjects"
        );
        let bearer: Arc<str> = bearer.into();
        let mut chunk = Vec::new();
        let mut encoded = 0;
        for subject in subjects {
            ensure!(
                all_subjects.insert(subject.clone()),
                "duplicate notification subject"
            );
            // Core caps the encoded query at 16 KiB. Leave room for the opaque cursor.
            let length = url::form_urlencoded::Serializer::new(String::new())
                .append_pair(subject.parameter(), subject.value())
                .finish()
                .len()
                + 1;
            if chunk.len() == 64 || encoded + length > 15 * 1024 {
                shards.push(Shard::new(bearer.clone(), std::mem::take(&mut chunk))?);
                encoded = 0;
            }
            encoded += length;
            chunk.push(subject);
        }
        let connections = shards
            .iter()
            .rev()
            .take_while(|shard| Arc::ptr_eq(&shard.bearer, &bearer))
            .count()
            + 1;
        ensure!(
            connections <= 2,
            "notification filter exceeds two connections; allocate another identity"
        );
        shards.push(Shard::new(bearer, chunk)?);
    }
    ensure!(!shards.is_empty(), "no notifications deployment identity");
    Ok(shards)
}

impl Subject {
    fn parameter(&self) -> &'static str {
        match self {
            Self::CardId(_) => "card_id",
            Self::Symbol(_) => "symbol",
        }
    }

    fn value(&self) -> &str {
        match self {
            Self::CardId(value) | Self::Symbol(value) => value,
        }
    }
}

impl Shard {
    fn new(bearer: Arc<str>, subjects: Vec<Subject>) -> Result<Self> {
        let key = hex::encode(Sha256::digest(serde_json::to_vec(&subjects)?));
        Ok(Self {
            bearer,
            subjects,
            key,
        })
    }

    pub(crate) fn status(&self, progress: &Progress) -> Result<Status> {
        Ok(Status {
            subjects: self.subjects.len(),
            state: "connecting",
            gaps: progress.load(&self.key)?.1,
        })
    }

    fn request(
        &self,
        origin: &Url,
        cursor: Option<&str>,
    ) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
        let mut url = origin.join("/api/core/v1/events/stream")?;
        let scheme = if origin.scheme() == "https" {
            "wss"
        } else {
            "ws"
        };
        url.set_scheme(scheme)
            .map_err(|()| anyhow::anyhow!("invalid WebSocket scheme"))?;
        for subject in &self.subjects {
            url.query_pairs_mut()
                .append_pair(subject.parameter(), subject.value());
        }
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("cursor", cursor);
        }
        let mut request = url.as_str().into_client_request()?;
        let mut authorization = format!("Bearer {}", self.bearer)
            .parse::<tokio_tungstenite::tungstenite::http::HeaderValue>()?;
        authorization.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, authorization);
        Ok(request)
    }

    async fn recover(&self, worker: &Worker) -> Result<()> {
        // v1 card state is point-readable. Symbol transitions and one-shot alerts cannot be
        // reconstructed from current state; the persisted gap remains visible in the panel.
        for subject in &self.subjects {
            if let Subject::CardId(id) = subject {
                let response = worker
                    .http
                    .get(worker.origin.join(&format!("/api/core/v1/cards/{id}"))?)
                    .bearer_auth(&self.bearer)
                    .send()
                    .await?;
                if response.status() != 404 {
                    let snapshot = response.error_for_status()?.json::<CardSnapshot>().await?;
                    ensure!(snapshot.id == *id, "card resync returned another card");
                }
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct CardSnapshot {
    id: String,
}

#[derive(Clone, Serialize)]
pub(crate) struct Status {
    subjects: usize,
    state: &'static str,
    gaps: i64,
}

#[derive(Clone)]
pub(crate) struct Worker {
    pub(crate) origin: Url,
    pub(crate) http: reqwest::Client,
    pub(crate) progress: Arc<Progress>,
    pub(crate) notifications: NotificationService,
    pub(crate) statuses: Arc<Mutex<Vec<Status>>>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Frame {
    #[serde(rename = "checkpoint")]
    Checkpoint { cursor: String },
    #[serde(rename = "resync_required")]
    ResyncRequired,
    #[serde(untagged)]
    Event(Event),
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    cursor: String,
    subject: Subject,
    notification_lines: Option<Vec<String>>,
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type NextFrame = Result<Option<Frame>>;

async fn next_frame(socket: &mut Socket) -> NextFrame {
    loop {
        let message = if let Ok(message) =
            tokio::time::timeout(Duration::from_secs(30), socket.next()).await
        {
            message
        } else {
            // A quiet filter can legitimately have no checkpoints. Probe the socket
            // before reconnecting so an idle but healthy stream survives.
            let probe = async {
                socket.send(Message::Ping(Vec::new().into())).await?;
                Ok::<_, Error>(socket.next().await)
            };
            tokio::time::timeout(Duration::from_secs(10), probe).await??
        };
        match message.transpose()? {
            Some(Message::Text(text)) => return Ok(Some(serde_json::from_str(&text)?)),
            Some(Message::Close(_)) | None => return Ok(None),
            _ => {}
        }
    }
}

#[derive(Default)]
struct Batch {
    lines: Vec<String>,
    ids: Vec<String>,
    cursor: String,
}

impl Batch {
    fn push(&mut self, shard: &Shard, progress: &Progress, event: Event) -> Result<()> {
        ensure!(
            shard.subjects.binary_search(&event.subject).is_ok(),
            "unexpected event subject"
        );
        if !self.ids.contains(&event.id) && !progress.seen(&event.id)? {
            if let Some(lines) = event.notification_lines.filter(|lines| {
                matches!(
                    event.kind.as_str(),
                    "card.threshold.triggered"
                        | "card.price_alert.triggered"
                        | "instrument.halted"
                        | "instrument.resumed"
                ) && !lines.is_empty()
                    && lines.iter().all(|line| !line.is_empty())
            }) {
                self.lines.extend(lines);
            }
            self.ids.push(event.id);
        }
        self.cursor = event.cursor;
        Ok(())
    }

    async fn finish(self, shard: &Shard, worker: &Worker) -> Result<()> {
        if !self.lines.is_empty() {
            let report = worker.notifications.send(self.lines).await?;
            tracing::info!(
                delivered = report.delivered,
                failed = report.failed,
                cooled_down = report.cooled_down,
                disabled = report.disabled,
                "notification batch processed"
            );
        }
        worker.progress.commit(&shard.key, &self.cursor, &self.ids)
    }
}

async fn gather_prices(
    shard: &Shard,
    worker: &Worker,
    socket: &mut Socket,
    batch: &mut Batch,
) -> Result<Option<NextFrame>> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(954);
    while batch.ids.len() < 64 {
        match tokio::time::timeout_at(deadline, next_frame(socket)).await {
            Ok(Ok(Some(Frame::Event(event)))) if event.kind == "card.price_alert.triggered" => {
                batch.push(shard, &worker.progress, event)?;
            }
            Ok(Ok(Some(Frame::Checkpoint { cursor }))) => batch.cursor = cursor,
            Ok(frame) => return Ok(Some(frame)),
            Err(_) => break,
        }
    }
    Ok(None)
}

enum End {
    Disconnected,
    Denied,
    Gap,
}

async fn session(shard: &Shard, worker: &Worker, index: usize) -> Result<End> {
    let (cursor, _) = worker.progress.load(&shard.key)?;
    let request = shard.request(&worker.origin, cursor.as_deref())?;
    let (mut socket, _) =
        match tokio::time::timeout(Duration::from_secs(10), connect_async(request)).await? {
            Ok(connection) => connection,
            Err(Error::Http(response)) if matches!(response.status().as_u16(), 401 | 403) => {
                return Ok(End::Denied);
            }
            Err(_) => bail!("event stream unavailable"),
        };
    let mut next = next_frame(&mut socket).await?;
    let mut last_price_batch: Option<tokio::time::Instant> = None;
    loop {
        match next.take() {
            Some(Frame::Checkpoint { cursor }) => {
                worker.progress.commit(&shard.key, &cursor, &[])?;
                worker.statuses.lock().unwrap()[index].state = "live";
            }
            Some(Frame::ResyncRequired) => return Ok(End::Gap),
            Some(Frame::Event(event)) => {
                let price = event.kind == "card.price_alert.triggered";
                let mut batch = Batch::default();
                batch.push(shard, &worker.progress, event)?;
                let deferred = if price
                    && last_price_batch.is_some_and(|at| at.elapsed() <= Duration::from_millis(888))
                {
                    gather_prices(shard, worker, &mut socket, &mut batch).await?
                } else {
                    None
                };
                batch.finish(shard, worker).await?;
                if price {
                    last_price_batch = Some(tokio::time::Instant::now());
                }
                if let Some(frame) = deferred {
                    next = frame?;
                    continue;
                }
            }
            None => return Ok(End::Disconnected),
        }
        next = next_frame(&mut socket).await?;
    }
}

pub(crate) async fn run(shard: Shard, worker: Worker, index: usize, shutdown: CancellationToken) {
    let follow = async {
        let mut recovering =
            matches!(worker.progress.load(&shard.key), Ok((None, gaps)) if gaps > 0);
        loop {
            let state = if recovering && shard.recover(&worker).await.is_err() {
                "resync_required"
            } else {
                recovering = false;
                match session(&shard, &worker, index).await {
                    Ok(End::Gap) => {
                        if let Err(error) = worker.progress.gap(&shard.key) {
                            tracing::error!(%error, "failed to persist notification stream gap");
                            "storage_error"
                        } else {
                            let mut statuses = worker.statuses.lock().unwrap();
                            statuses[index].gaps += 1;
                            recovering = true;
                            "resync_required"
                        }
                    }
                    Ok(End::Denied) => "unauthorized",
                    Ok(End::Disconnected) | Err(_) => "disconnected",
                }
            };
            worker.statuses.lock().unwrap()[index].state = state;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    };
    tokio::select! {
        () = shutdown.cancelled() => {}
        () = follow => {}
    }
}

#[cfg(test)]
mod tests;
