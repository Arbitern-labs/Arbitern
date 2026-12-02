//! Core v0 BBO WebSocket 协议与租约会话。
//! 升级时保留连接配额，后台会话从 `TickStore` 取快照并交给有界写端。
//! 会话结束释放订阅 owner，物理订阅协调由 Engine 负责。

use super::{
    ApiError,
    core_bearer::{CoreBearerAuth, require_core_bearer},
    core_v0::{Bbo, CoreReadState, MarketRow, bbo_rows, resolve_symbols},
};
use arb_domain::{AccessTokenScope, AccessTokenView, PairCatalogEntry};
use arb_ports::SubscriptionCoordinator;
use axum::{
    Extension, Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    middleware,
    response::Response,
    routing::get,
};
use futures_util::{SinkExt, StreamExt, stream::SplitSink};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc},
    time::{Instant, MissedTickBehavior},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const TTL: Duration = Duration::from_secs(30);
const COALESCE: Duration = Duration::from_millis(200);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const SYMBOL_LIMIT: usize = 64;
static NEXT_LEASE: AtomicU64 = AtomicU64::new(1);

type Quotas = Arc<Mutex<HashMap<String, HashMap<u64, usize>>>>;

#[derive(Clone)]
pub(super) struct StreamRuntime {
    subscriptions: Arc<dyn SubscriptionCoordinator>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
    quotas: Quotas,
    event_quotas: Quotas,
}

impl StreamRuntime {
    pub(super) fn new(
        subscriptions: Arc<dyn SubscriptionCoordinator>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            subscriptions,
            shutdown,
            tasks: TaskTracker::new(),
            quotas: Arc::default(),
            event_quotas: Arc::default(),
        }
    }

    pub(super) fn open_event_slot(&self, identity: String) -> Result<Slot, ApiError> {
        Slot::open(
            self.event_quotas.clone(),
            identity,
            "此令牌最多兩條事件連線。",
        )
    }

    pub(super) fn session_token(&self) -> tokio_util::task::task_tracker::TaskTrackerToken {
        self.tasks.token()
    }

    pub(super) fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    pub(super) async fn join(&self) {
        self.shutdown.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}

pub(super) struct Slot {
    quotas: Quotas,
    identity: String,
    id: u64,
}

impl Slot {
    fn open(quotas: Quotas, identity: String, message: &str) -> Result<Self, ApiError> {
        let id = NEXT_LEASE.fetch_add(1, Ordering::Relaxed);
        {
            let mut quotas = quotas.lock().unwrap();
            let slots = quotas.entry(identity.clone()).or_default();
            if slots.len() >= 2 {
                return Err(ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "connection_quota",
                    message,
                ));
            }
            slots.insert(id, 0);
        }
        Ok(Self {
            quotas,
            identity,
            id,
        })
    }

    // Hold the old count during a shrinking replacement so a failed commit can roll back.
    fn reserve(&self, count: usize) -> bool {
        let mut quotas = self.quotas.lock().unwrap();
        let slots = quotas.get_mut(&self.identity).unwrap();
        let reserved = count.max(slots[&self.id]);
        let used: usize = slots
            .iter()
            .filter(|(id, _)| **id != self.id)
            .map(|(_, count)| count)
            .sum();
        if used + reserved > SYMBOL_LIMIT {
            return false;
        }
        slots.insert(self.id, reserved);
        true
    }

    fn set_count(&self, count: usize) {
        self.quotas
            .lock()
            .unwrap()
            .get_mut(&self.identity)
            .unwrap()
            .insert(self.id, count);
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut quotas = self.quotas.lock().unwrap();
        let slots = quotas.get_mut(&self.identity).unwrap();
        slots.remove(&self.id);
        if slots.is_empty() {
            quotas.remove(&self.identity);
        }
    }
}

#[derive(Clone)]
struct StreamState {
    reads: CoreReadState,
    runtime: StreamRuntime,
}

impl StreamState {
    async fn can_stream(&self, id: &str) -> Result<bool, ApiError> {
        self.reads
            .tokens
            .has_active_scope(id, AccessTokenScope::ReadMarkets)
            .await
            .map_err(super::map_access_token_service_error)
    }
}

pub(super) fn router(reads: CoreReadState, runtime: StreamRuntime) -> Router {
    Router::new()
        .route("/api/core/v0/markets/stream", get(upgrade))
        .route_layer(middleware::from_fn_with_state(
            CoreBearerAuth {
                tokens: reads.tokens.clone(),
                required_scope: AccessTokenScope::ReadMarkets,
            },
            require_core_bearer,
        ))
        .with_state(StreamState { reads, runtime })
}

async fn upgrade(
    State(state): State<StreamState>,
    Extension(identity): Extension<AccessTokenView>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    // Subscribe before rechecking the verified ID to cover revocation racing with the upgrade.
    let revocations = state.reads.tokens.subscribe_revocations();
    if !state.can_stream(&identity.id).await? {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_bearer",
            "訪問令牌已撤銷。",
        ));
    }
    let slot = Slot::open(
        state.runtime.quotas.clone(),
        identity.id,
        "此令牌最多兩條行情連線。",
    )?;
    let task = state.runtime.tasks.token();
    Ok(ws
        .max_message_size(16 * 1024)
        .max_frame_size(16 * 1024)
        .on_upgrade(move |socket| async move {
            let _task = task;
            run(socket, state, slot, revocations).await;
        }))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Subscribe { symbols: Vec<String> },
    Renew { lease_id: u64 },
    Resync,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame<'a> {
    Snapshot {
        lease_id: u64,
        epoch: u64,
        seq: u64,
        items: &'a [MarketRow<Bbo>],
    },
    Delta {
        epoch: u64,
        seq: u64,
        items: &'a [&'a MarketRow<Bbo>],
    },
    Renewed {
        lease_id: u64,
    },
    Error {
        code: &'a str,
    },
}

fn enqueue(output: &mpsc::Sender<Message>, frame: &Frame<'_>) -> bool {
    let Ok(permit) = output.try_reserve() else {
        return false;
    };
    let Ok(text) = serde_json::to_string(frame) else {
        return false;
    };
    permit.send(Message::Text(text.into()));
    true
}

struct Lease {
    slot: Slot,
    entries: Vec<PairCatalogEntry>,
    previous: Vec<MarketRow<Bbo>>,
    epoch: u64,
    seq: u64,
    expires: tokio::sync::watch::Sender<Instant>,
}

impl Lease {
    async fn command(
        &mut self,
        command: Command,
        state: &StreamState,
        output: &mpsc::Sender<Message>,
    ) -> bool {
        match command {
            Command::Subscribe { mut symbols } => {
                symbols.sort_unstable();
                symbols.dedup();
                let entries = match resolve_symbols(&state.reads, &symbols, true).await {
                    Ok(entries) => entries,
                    Err(error) => return enqueue(output, &Frame::Error { code: error.code }),
                };
                if !self.slot.reserve(entries.len()) {
                    return enqueue(
                        output,
                        &Frame::Error {
                            code: "symbol_quota",
                        },
                    );
                }
                // Finish the registry transaction before reacting to cancellation.
                let replaced = state
                    .runtime
                    .subscriptions
                    .replace_bbo_lease(self.slot.id, &entries)
                    .await;
                if replaced.is_err() {
                    self.slot.set_count(self.entries.len());
                    return enqueue(
                        output,
                        &Frame::Error {
                            code: "subscription_unavailable",
                        },
                    );
                }
                let first = self.epoch == 0;
                self.slot.set_count(entries.len());
                self.entries = entries;
                if first && !lease_expired(&self.expires) {
                    self.expires.send_replace(Instant::now() + TTL);
                }
                self.snapshot(&state.reads, output).await
            }
            Command::Renew { lease_id } if lease_id == self.slot.id && self.epoch != 0 => {
                if !matches!(state.can_stream(&self.slot.identity).await, Ok(true))
                    || lease_expired(&self.expires)
                {
                    return false;
                }
                self.expires.send_replace(Instant::now() + TTL);
                enqueue(output, &Frame::Renewed { lease_id })
            }
            Command::Resync if self.epoch != 0 => self.snapshot(&state.reads, output).await,
            _ => enqueue(
                output,
                &Frame::Error {
                    code: "invalid_lease",
                },
            ),
        }
    }

    async fn snapshot(&mut self, reads: &CoreReadState, output: &mpsc::Sender<Message>) -> bool {
        let Ok(items) = bbo_rows(reads, &self.entries).await else {
            return false;
        };
        self.previous = items;
        self.epoch += 1;
        self.seq = 0;
        enqueue(
            output,
            &Frame::Snapshot {
                lease_id: self.slot.id,
                epoch: self.epoch,
                seq: self.seq,
                items: &self.previous,
            },
        )
    }

    async fn delta(&mut self, reads: &CoreReadState, output: &mpsc::Sender<Message>) -> bool {
        let Ok(items) = bbo_rows(reads, &self.entries).await else {
            return false;
        };
        let changed: Vec<_> = items
            .iter()
            .zip(&self.previous)
            .filter_map(|(next, old)| (next != old).then_some(next))
            .collect();
        if !changed.is_empty() {
            self.seq += 1;
            if !enqueue(
                output,
                &Frame::Delta {
                    epoch: self.epoch,
                    seq: self.seq,
                    items: &changed,
                },
            ) {
                return false;
            }
        }
        self.previous = items;
        true
    }
}

fn lease_expired(expires: &tokio::sync::watch::Sender<Instant>) -> bool {
    Instant::now() >= *expires.borrow()
}

async fn run(
    socket: WebSocket,
    state: StreamState,
    slot: Slot,
    revocations: broadcast::Receiver<String>,
) {
    // The upgrade owns its quota and both halves. The writer independently reacts to
    // revocation, shutdown and backpressure while the reader finishes any registry commit.
    let (sink, mut source) = socket.split();
    let (output, frames) = mpsc::channel(2);
    let stopped = state.runtime.shutdown.child_token();
    let (expires, deadline) = tokio::sync::watch::channel(Instant::now() + TTL);
    let writer = tokio::spawn(write_frames(
        sink,
        frames,
        stopped.clone(),
        revocations,
        slot.identity.clone(),
        deadline,
    ));
    let id = slot.id;
    let mut lease = Lease {
        slot,
        entries: Vec::new(),
        previous: Vec::new(),
        epoch: 0,
        seq: 0,
        expires,
    };
    let mut tick = tokio::time::interval_at(Instant::now() + COALESCE, COALESCE);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let keep = tokio::select! {
            biased;
            () = stopped.cancelled() => false,
            _ = tick.tick(), if lease.epoch != 0 => lease.delta(&state.reads, &output).await,
            incoming = source.next() => match incoming {
                Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                    Ok(command) => lease.command(command, &state, &output).await,
                    Err(_) => enqueue(&output, &Frame::Error { code: "invalid_command" }),
                },
                Some(Ok(Message::Ping(payload))) => output.try_send(Message::Pong(payload)).is_ok(),
                Some(Ok(Message::Pong(_))) => true,
                _ => false,
            },
        };
        if !keep {
            break;
        }
    }

    // Stop network I/O and free quota before retrying failed owner removal.
    stopped.cancel();
    drop(source);
    let owned = !lease.entries.is_empty();
    drop(lease);
    let _ = writer.await;
    if owned {
        while let Err(error) = state.runtime.subscriptions.release_bbo_lease(id).await {
            tracing::warn!(lease_id = id, %error, "market stream lease release failed");
            tokio::select! {
                () = state.runtime.shutdown.cancelled() => break,
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    }
}

async fn write_frames(
    mut sink: SplitSink<WebSocket, Message>,
    mut frames: mpsc::Receiver<Message>,
    stopped: CancellationToken,
    mut revocations: broadcast::Receiver<String>,
    identity: String,
    mut deadline: tokio::sync::watch::Receiver<Instant>,
) {
    let _stop_reader = stopped.clone().drop_guard();
    let send = async {
        while let Some(frame) = frames.recv().await {
            if !matches!(
                tokio::time::timeout(WRITE_TIMEOUT, sink.send(frame)).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    };
    let revoked = async {
        while let Ok(id) = revocations.recv().await {
            if id == identity {
                break;
            }
        }
    };
    let expired = async {
        loop {
            let expires = *deadline.borrow_and_update();
            tokio::select! {
                biased;
                result = deadline.changed() => {
                    if result.is_err() { break; }
                }
                () = tokio::time::sleep_until(expires) => break,
            }
        }
    };
    tokio::select! {
        biased;
        () = stopped.cancelled() => {}
        () = expired => {}
        () = revoked => {}
        () = send => {}
    }
}
