//! 提供交易私有 WebSocket RPC 的有界、单请求传输生命周期。
//!
//! [`WebSocketRpcClient`] 按实例独占连接、串行发送请求、匹配 JSON `id` 响应，并处理心跳、
//! 连接超时、服务端关闭和断线重连；它只输出原始 JSON 响应，不认识交易所认证、业务字段或
//! 订单状态。连接建立前失败可安全重试，已发送请求后的断线统一标记为不确定且不会自动重放。

use crate::websocket::send;
use futures_util::StreamExt;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use thiserror::Error;
use tokio::{
    sync::{OnceCell, mpsc, oneshot},
    time,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

const COMMAND_CAPACITY: usize = 1;
const SOCKET_PROBE_TIMEOUT: Duration = Duration::from_millis(1);

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type HandshakeFactory = dyn Fn() -> Result<(String, String), String> + Send + Sync;
type HandshakeValidator = dyn Fn(&Value) -> Result<(), String> + Send + Sync;

/// Heartbeat frame used by one private RPC session.
#[derive(Debug, Clone)]
pub enum Heartbeat {
    /// Use the WebSocket protocol Ping control frame.
    WebSocketPing,
    /// Send a text JSON frame such as an exchange-specific `{"op":"ping"}` message.
    Text(String),
}

/// Optional authentication handshake run after every new connection.
#[derive(Clone)]
pub struct Handshake {
    factory: Arc<HandshakeFactory>,
    validator: Arc<HandshakeValidator>,
}

impl Handshake {
    /// Creates a handshake whose request is regenerated on every reconnect.
    #[must_use]
    pub fn new<F, V>(factory: F, validator: V) -> Self
    where
        F: Fn() -> Result<(String, String), String> + Send + Sync + 'static,
        V: Fn(&Value) -> Result<(), String> + Send + Sync + 'static,
    {
        Self {
            factory: Arc::new(factory),
            validator: Arc::new(validator),
        }
    }
}

/// Time limits and heartbeat cadence for one private RPC session.
#[derive(Debug, Clone)]
pub struct Config {
    pub connect_timeout: Duration,
    pub acknowledgement_timeout: Duration,
    pub heartbeat_interval: Duration,
    pub heartbeat: Heartbeat,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            acknowledgement_timeout: Duration::from_secs(10),
            heartbeat_interval: Duration::from_secs(30),
            heartbeat: Heartbeat::WebSocketPing,
        }
    }
}

/// Transport result classification for a request submitted to a private RPC socket.
#[derive(Debug, Error)]
pub enum Error {
    #[error("websocket RPC transport failed: {0}")]
    Transport(String),
    #[error("websocket RPC request outcome is indeterminate: {0}")]
    Sent(String),
}

impl Error {
    #[must_use]
    pub fn was_sent(&self) -> bool {
        matches!(self, Self::Sent(_))
    }
}

struct Command {
    id: String,
    frame: String,
    result: oneshot::Sender<Result<Value, Error>>,
}

impl Command {
    fn request(&self) -> Request {
        Request {
            id: self.id.clone(),
            frame: self.frame.clone(),
        }
    }
}

struct Request {
    id: String,
    frame: String,
}

struct Worker {
    commands: mpsc::Sender<Command>,
    shutdown: tokio_util::sync::CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

/// Product-owned lazy RPC client. Construction is synchronous and does not require a Tokio
/// runtime; the worker and its socket are created on the first [`Self::request`] call.
#[derive(Clone)]
pub struct WebSocketRpcClient {
    url: Arc<str>,
    config: Config,
    handshake: Option<Handshake>,
    worker: Arc<OnceCell<Arc<Worker>>>,
}

impl WebSocketRpcClient {
    #[must_use]
    pub fn new(url: impl Into<Arc<str>>, config: Config) -> Self {
        Self {
            url: url.into(),
            config,
            handshake: None,
            worker: Arc::new(OnceCell::new()),
        }
    }

    /// Builds a client with an authentication handshake repeated after each reconnect.
    #[must_use]
    pub fn with_handshake(url: impl Into<Arc<str>>, config: Config, handshake: Handshake) -> Self {
        Self {
            url: url.into(),
            config,
            handshake: Some(handshake),
            worker: Arc::new(OnceCell::new()),
        }
    }

    /// Sends one request and waits for the response carrying the same JSON `id`.
    ///
    /// Requests are serialized per client and are never replayed after a request may have reached
    /// the exchange. A connection failure before the request is sent is [`Error::Transport`];
    /// failures after the send attempt are [`Error::Sent`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Transport`] when the worker cannot connect or has stopped, and
    /// [`Error::Sent`] when the request may have reached the exchange but no matching response
    /// was received.
    pub async fn request(&self, id: String, frame: String) -> Result<Value, Error> {
        let worker = self
            .worker
            .get_or_init(|| async {
                Worker::new(
                    self.url.clone(),
                    self.config.clone(),
                    self.handshake.clone(),
                )
            })
            .await;
        let (result, response) = oneshot::channel();
        worker
            .commands
            .send(Command { id, frame, result })
            .await
            .map_err(|_| Error::Transport("websocket RPC worker stopped".into()))?;
        response
            .await
            .map_err(|_| Error::Transport("websocket RPC worker stopped".into()))?
    }
}

impl Worker {
    fn new(url: Arc<str>, config: Config, handshake: Option<Handshake>) -> Arc<Self> {
        let (commands, command_rx) = mpsc::channel(COMMAND_CAPACITY);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(run(command_rx, url, config, handshake, task_shutdown));
        Arc::new(Self {
            commands,
            shutdown,
            task,
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.task.abort();
    }
}

async fn run(
    mut commands: mpsc::Receiver<Command>,
    url: Arc<str>,
    config: Config,
    handshake: Option<Handshake>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let mut socket: Option<Socket> = None;
    let mut heartbeat = time::interval(config.heartbeat_interval);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    heartbeat.tick().await;
    loop {
        if let Some(active) = socket.as_mut() {
            tokio::select! {
                () = shutdown.cancelled() => break,
                command = commands.recv() => {
                    let Some(command) = command else { break; };
                    if socket_closed_or_idle(active).await {
                        socket = None;
                        let Some(mut reconnected) = connect(&url, &config, &shutdown).await else {
                            let _ = command.result.send(Err(Error::Transport("websocket RPC reconnect failed".into())));
                            continue;
                        };
                        if let Err(detail) = initialize(&mut reconnected, handshake.as_ref(), &config, &shutdown).await {
                            let _ = command.result.send(Err(Error::Transport(format!("websocket RPC reconnect handshake failed: {detail}"))));
                            continue;
                        }
                        socket = Some(reconnected);
                    }
                    let active = socket.as_mut().expect("RPC socket was just installed");
                    if let Err(error) = send(active, Message::Text(command.frame.clone().into())).await {
                        let _ = command.result.send(Err(Error::Sent(format!("websocket RPC send failed: {error}"))));
                        socket = None;
                        continue;
                    }
                    let request = command.request();
                    let outcome = wait_for_response(active, &request, config.acknowledgement_timeout, &shutdown).await;
                    if outcome.closed {
                        socket = None;
                    }
                    let _ = command.result.send(outcome.result);
                }
                message = active.next() => {
                    if handle_idle_message(active, message).await.is_err() {
                        socket = None;
                    }
                }
                _ = heartbeat.tick() => {
                    if send_heartbeat(active, &config.heartbeat).await.is_err() {
                        socket = None;
                    }
                }
            }
            continue;
        }

        tokio::select! {
            () = shutdown.cancelled() => break,
            command = commands.recv() => {
                let Some(command) = command else { break; };
                let Some(mut active) = connect(&url, &config, &shutdown).await else {
                    let _ = command.result.send(Err(Error::Transport("websocket RPC connect failed".into())));
                    continue;
                };
                if let Err(detail) = initialize(&mut active, handshake.as_ref(), &config, &shutdown).await {
                    let _ = command.result.send(Err(Error::Transport(format!("websocket RPC handshake failed: {detail}"))));
                    continue;
                }
                if let Err(error) = send(&mut active, Message::Text(command.frame.clone().into())).await {
                    let _ = command.result.send(Err(Error::Sent(format!("websocket RPC send failed: {error}"))));
                    continue;
                }
                let request = command.request();
                let outcome = wait_for_response(&mut active, &request, config.acknowledgement_timeout, &shutdown).await;
                if !outcome.closed {
                    socket = Some(active);
                }
                let _ = command.result.send(outcome.result);
            }
        }
    }
}

async fn connect(
    url: &str,
    config: &Config,
    shutdown: &tokio_util::sync::CancellationToken,
) -> Option<Socket> {
    tokio::select! {
        () = shutdown.cancelled() => None,
        result = time::timeout(config.connect_timeout, connect_async(url)) => {
            result.ok().and_then(Result::ok).map(|(socket, _)| socket)
        }
    }
}

async fn initialize(
    socket: &mut Socket,
    handshake: Option<&Handshake>,
    config: &Config,
    shutdown: &tokio_util::sync::CancellationToken,
) -> Result<(), String> {
    let Some(handshake) = handshake else {
        return Ok(());
    };
    let (id, frame) = (handshake.factory)()?;
    let request = Request { id, frame };
    send(socket, Message::Text(request.frame.clone().into()))
        .await
        .map_err(|error| format!("send failed: {error}"))?;
    let outcome =
        wait_for_response(socket, &request, config.acknowledgement_timeout, shutdown).await;
    let value = outcome.result.map_err(|error| error.to_string())?;
    (handshake.validator)(&value)
}

async fn send_heartbeat(
    socket: &mut Socket,
    heartbeat: &Heartbeat,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
    match heartbeat {
        Heartbeat::WebSocketPing => send(socket, Message::Ping(Vec::new().into())).await,
        Heartbeat::Text(frame) => send(socket, Message::Text(frame.clone().into())).await,
    }
}

struct Outcome {
    result: Result<Value, Error>,
    closed: bool,
}

async fn wait_for_response(
    socket: &mut Socket,
    request: &Request,
    acknowledgement_timeout: Duration,
    shutdown: &tokio_util::sync::CancellationToken,
) -> Outcome {
    let deadline = time::sleep(acknowledgement_timeout);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return Outcome { result: Err(Error::Sent("websocket RPC worker stopped after send".into())), closed: true },
            () = &mut deadline => return Outcome { result: Err(Error::Sent("websocket RPC acknowledgement timed out".into())), closed: true },
            message = socket.next() => {
                let Some(message) = message else {
                    return Outcome { result: Err(Error::Sent("websocket RPC closed after send".into())), closed: true };
                };
                let message = match message {
                    Ok(message) => message,
                    Err(error) => return Outcome { result: Err(Error::Sent(format!("websocket RPC read failed after send: {error}"))), closed: true },
                };
                match message {
                    Message::Ping(payload) => {
                        if send(socket, Message::Pong(payload)).await.is_err() {
                            return Outcome { result: Err(Error::Sent("websocket RPC pong failed after send".into())), closed: true };
                        }
                    }
                    Message::Text(text) => {
                        if let Some(value) = matching_response(text.as_ref(), &request.id) {
                            return Outcome { result: Ok(value), closed: false };
                        }
                    }
                    Message::Binary(bytes) => {
                        if let Ok(text) = std::str::from_utf8(bytes.as_ref())
                            && let Some(value) = matching_response(text, &request.id)
                        {
                            return Outcome { result: Ok(value), closed: false };
                        }
                    }
                    Message::Close(_) => return Outcome { result: Err(Error::Sent("websocket RPC closed after send".into())), closed: true },
                    Message::Pong(_) | Message::Frame(_) => {}
                }
            }
        }
    }
}

fn matching_response(text: &str, expected_id: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(text).ok()?;
    let response_id = value
        .get("id")
        .or_else(|| value.get("reqId"))
        .and_then(Value::as_str);
    (response_id == Some(expected_id)).then_some(value)
}

async fn handle_idle_message(
    socket: &mut Socket,
    message: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
) -> Result<(), ()> {
    let Some(message) = message else {
        return Err(());
    };
    match message.map_err(|_| ())? {
        Message::Ping(payload) => send(socket, Message::Pong(payload)).await.map_err(|_| ())?,
        Message::Close(_) => return Err(()),
        Message::Text(_) | Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
    }
    Ok(())
}

async fn socket_closed_or_idle(socket: &mut Socket) -> bool {
    match time::timeout(SOCKET_PROBE_TIMEOUT, socket.next()).await {
        Ok(None | Some(Err(_) | Ok(Message::Close(_)))) => true,
        Ok(Some(Ok(Message::Ping(payload)))) => send(socket, Message::Pong(payload)).await.is_err(),
        Ok(Some(Ok(
            Message::Text(_) | Message::Binary(_) | Message::Pong(_) | Message::Frame(_),
        )))
        | Err(_) => false,
    }
}
