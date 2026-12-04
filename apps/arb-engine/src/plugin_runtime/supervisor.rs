//! 監督已啓用插件的獨立 Deno 子進程，處理有界管道、健康探測、退避和停機回收。
//! 輸入是已驗證的套件和權限，管道轉交限定於本插件的資料庫請求。
//! SQLite 執行、工作臺 HTTP 和安裝持久化由相鄰邊界處理。

use super::Installed;
use adapter_sqlite::plugin_database;
use anyhow::{Context, Result, ensure};
use arb_engine_core::AccessTokenService;
use arb_ports::plugins::{PluginError, PluginPanelRequest};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{self, MissedTickBehavior},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const PIPE_LIMIT: usize = 65_536;
const START_LIMIT: Duration = Duration::from_secs(10);
const REQUEST_LIMIT: Duration = Duration::from_secs(2);
const PING_INTERVAL: Duration = Duration::from_secs(5);
const STABLE_FOR: Duration = Duration::from_secs(30);
const STARTING: u8 = 0;
const READY: u8 = 1;
const BACKOFF: u8 = 2;

pub(super) struct Config {
    pub root: PathBuf,
    pub deno: Option<PathBuf>,
    pub sdk: PathBuf,
    pub base_url: String,
    pub tokens: Arc<AccessTokenService>,
}

struct PanelJob {
    request: PluginPanelRequest,
    reply: oneshot::Sender<Result<Value, PluginError>>,
}

pub(super) struct Worker {
    installed: Arc<Installed>,
    stop: CancellationToken,
    finished: CancellationToken,
    status: AtomicU8,
    jobs: mpsc::Sender<PanelJob>,
}

impl Worker {
    pub fn status(&self) -> &'static str {
        if self.stop.is_cancelled() {
            return "disabled";
        }
        match self.status.load(Ordering::Acquire) {
            READY => "ready",
            BACKOFF => "backoff",
            _ => "starting",
        }
    }

    pub async fn stop(&self, config: &Config) {
        self.stop.cancel();
        config
            .tokens
            .revoke_plugin_instance(&self.installed.row.token_id)
            .await;
        self.finished.cancelled().await;
    }

    pub async fn panel(&self, request: PluginPanelRequest) -> Result<Value, PluginError> {
        if self.status() != "ready" {
            return Err(PluginError::Unavailable);
        }
        let (reply, result) = oneshot::channel();
        self.jobs
            .try_send(PanelJob { request, reply })
            .map_err(|_| PluginError::Unavailable)?;
        tokio::select! {
            () = self.stop.cancelled() => Err(PluginError::Unavailable),
            result = time::timeout(REQUEST_LIMIT * 2, result) =>
                result.map_err(|_| PluginError::Unavailable)?
                    .map_err(|_| PluginError::Unavailable)?,
        }
    }
}

struct Spawn {
    worker: Arc<Worker>,
    jobs: mpsc::Receiver<PanelJob>,
}

#[derive(Clone)]
pub(super) struct Supervisor {
    jobs: mpsc::Sender<Spawn>,
    shutdown: CancellationToken,
}

impl Supervisor {
    // The control listeners are bound before workers are queued. Shutdown cancels every worker,
    // closes admission, then joins all children after graceful stop or kill and reap.
    pub fn start(config: Arc<Config>, shutdown: CancellationToken) -> (Self, JoinHandle<()>) {
        let (jobs, mut incoming) = mpsc::channel::<Spawn>(32);
        let listener_shutdown = shutdown.clone();
        let join = tokio::spawn(async move {
            let tasks = TaskTracker::new();
            loop {
                let message = tokio::select! {
                    biased;
                    () = listener_shutdown.cancelled() => break,
                    message = incoming.recv() => message,
                };
                let Some(Spawn { worker, jobs }) = message else {
                    break;
                };
                let config = config.clone();
                tasks.spawn(async move {
                    let _finished = worker.finished.clone().drop_guard();
                    worker.run(&config, jobs).await;
                });
            }
            incoming.close();
            while let Some(Spawn { worker, .. }) = incoming.recv().await {
                worker.stop.cancel();
                worker.finished.cancel();
            }
            tasks.close();
            tasks.wait().await;
        });
        (Self { jobs, shutdown }, join)
    }

    pub async fn launch(&self, installed: Arc<Installed>) -> Option<Arc<Worker>> {
        let (jobs, inbox) = mpsc::channel(1);
        let worker = Arc::new(Worker {
            installed,
            stop: self.shutdown.child_token(),
            finished: CancellationToken::new(),
            status: AtomicU8::new(STARTING),
            jobs,
        });
        self.jobs
            .send(Spawn {
                worker: worker.clone(),
                jobs: inbox,
            })
            .await
            .ok()?;
        Some(worker)
    }
}

impl Worker {
    async fn run(&self, config: &Config, mut jobs: mpsc::Receiver<PanelJob>) {
        let mut delay = Duration::from_secs(1);
        while !self.stop.is_cancelled() {
            self.status.store(STARTING, Ordering::Release);
            let began = Instant::now();
            let instance_cache = config
                .root
                .join(".cache")
                .join(&self.installed.row.token_id);
            let result = self.run_attempt(config, &mut jobs, &instance_cache).await;
            self.status.store(BACKOFF, Ordering::Release);
            while let Ok(job) = jobs.try_recv() {
                let _ = job.reply.send(Err(PluginError::Unavailable));
            }
            let _ = tokio::fs::remove_dir_all(&instance_cache).await;
            if self.stop.is_cancelled() {
                break;
            }
            if result.is_err() {
                tracing::warn!(
                    plugin = self.installed.row.id,
                    "plugin instance exited or failed health check"
                );
            }
            if began.elapsed() >= STABLE_FOR {
                delay = Duration::from_secs(1);
            }
            tokio::select! {
                () = self.stop.cancelled() => break,
                () = time::sleep(delay) => {}
            }
            delay = (delay * 2).min(Duration::from_secs(60));
        }
    }

    async fn run_attempt(
        &self,
        config: &Config,
        jobs: &mut mpsc::Receiver<PanelJob>,
        cache: &std::path::Path,
    ) -> Result<()> {
        let data = self.installed.directory(&config.root).join("data");
        let mut child = self.spawn_child(config, cache, &data).await?;
        let mut pipe = Pipe {
            input: child.stdin.take().context("plugin stdin unavailable")?,
            output: BufReader::new(child.stdout.take().context("plugin stdout unavailable")?),
            pending: Vec::new(),
            data,
            database: None,
            logs: LogBudget {
                since: Instant::now(),
                count: 0,
            },
        };
        let row = &self.installed.row;
        let permissions = &self.installed.approval.core;
        let result = async {
            let bearer = config
                .tokens
                .issue_plugin_instance(
                    &row.token_id,
                    &row.id,
                    permissions.scopes.clone(),
                    permissions.grants.clone(),
                    row.installed_at,
                )
                .await?;
            if self.stop.is_cancelled() {
                return Ok(());
            }
            let boot = json!({
                "type": "start", "baseUrl": config.base_url, "bearer": bearer.token,
                "settings": self.installed.settings,
                "approval": super::permissions_view(&self.installed.approval),
            });
            tokio::select! {
                () = self.stop.cancelled() => Ok(()),
                result = self.sessions(config, jobs, &mut pipe, &mut child, boot) => result,
            }
        }
        .await;
        self.status.store(BACKOFF, Ordering::Release);
        config.tokens.revoke_plugin_instance(&row.token_id).await;
        if self.stop.is_cancelled() {
            let _ = time::timeout(REQUEST_LIMIT, async {
                pipe.send(&json!({"type":"stop"})).await?;
                loop {
                    tokio::select! {
                        status = child.wait() => { status?; break; }
                        frame = pipe.read() => {
                            let Ok(frame) = frame else { break };
                            pipe.handle_event(&row.id, &frame).await?;
                        }
                    }
                }
                Ok::<(), anyhow::Error>(())
            })
            .await;
        }
        // A cancelled pipe wait can leave a bounded SQL job in progress. Join it before
        // releasing the worker so deletion or restart cannot race a database writer.
        if let Some(job) = pipe.database.take() {
            let _ = job.await;
        }
        drop(pipe);
        if child.try_wait()?.is_none() {
            child.kill().await?;
        }
        result
    }

    async fn sessions(
        &self,
        config: &Config,
        jobs: &mut mpsc::Receiver<PanelJob>,
        pipe: &mut Pipe,
        child: &mut Child,
        boot: Value,
    ) -> Result<()> {
        let plugin = self.installed.row.id.as_str();
        time::timeout(START_LIMIT, async {
            pipe.send(&boot).await?;
            pipe.expect(plugin, "ready").await?;
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        self.status.store(READY, Ordering::Release);
        let mut heartbeat = time::interval_at(time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                status = child.wait() => anyhow::bail!("plugin child exited: {}", status?),
                _ = heartbeat.tick() => {
                    time::timeout(REQUEST_LIMIT, pipe.send(&json!({"type": "ping"}))).await??;
                    // Keep waiting on the same probe after the first missed deadline.
                    // A duplicate ping could leave an unsolicited stale reply in the pipe.
                    match time::timeout(REQUEST_LIMIT, pipe.expect(plugin, "pong")).await {
                        Ok(response) => { response?; }
                        Err(_) => { time::timeout(REQUEST_LIMIT, pipe.expect(plugin, "pong")).await??; }
                    }
                    ensure!(config.tokens.renew_plugin_instance(&self.installed.row.token_id).await,
                        "plugin instance bearer expired");

                }
                Some(job) = jobs.recv() => {
                    if job.reply.is_closed() {
                        continue;
                    }
                    let response = time::timeout(REQUEST_LIMIT, async {
                        pipe.send(&json!({"type":"panel", "op":job.request.op, "args":job.request.args})).await?;
                        pipe.expect(plugin, "result").await
                    }).await;
                    let frame = response??;
                    let value = if frame["ok"] == true {
                        Ok(frame.get("result").cloned().unwrap_or(Value::Null))
                    } else {
                        Err(PluginError::Unavailable)
                    };
                    let _ = job.reply.send(value);
                }
                frame = pipe.read() => {
                    let frame = frame?;
                    ensure!(pipe.handle_event(plugin, &frame).await?, "unexpected plugin protocol frame");
                }
            }
        }
    }

    async fn spawn_child(
        &self,
        config: &Config,
        cache: &std::path::Path,
        data: &std::path::Path,
    ) -> Result<Child> {
        let package = self.installed.package(&config.root);
        let data = data.join("storage");
        tokio::fs::create_dir_all(&data).await?;
        tokio::fs::create_dir_all(cache).await?;
        let import_map = cache.join("imports.json");
        let launcher = cache.join("launcher.ts");
        let as_url = |path: PathBuf| -> Result<String> {
            url::Url::from_file_path(path)
                .map(|url| url.to_string())
                .map_err(|()| anyhow::anyhow!("invalid runtime path"))
        };
        let sdk = as_url(config.sdk.join("plugin.ts"))?;
        let host = as_url(config.sdk.join("host.ts"))?;
        let main = as_url(package.join("main.ts"))?;
        tokio::fs::write(
            &import_map,
            json!({"imports": {"arbitern:plugin": sdk}}).to_string(),
        )
        .await?;
        tokio::fs::write(&launcher, format!("import {{ run }} from {host:?};\nimport plugin from {main:?};\nawait run(plugin);\n")).await?;
        let mut hosts = self.installed.approval.net.clone();
        hosts.insert(
            config
                .base_url
                .strip_prefix("http://")
                .context("invalid loopback bind")?
                .into(),
        );
        let directory = data
            .to_str()
            .filter(|path| !path.contains(','))
            .context("invalid plugin data directory")?;
        let deno = config
            .deno
            .as_ref()
            .context("Deno unavailable; set ARBITERN_DENO_BIN or add deno to PATH")?;
        Ok(Command::new(deno)
            .args([
                "run",
                "--no-prompt",
                "--no-config",
                "--no-lock",
                "--no-remote",
                "--no-npm",
                "--deny-import",
                "--v8-flags=--max-old-space-size=128",
            ])
            .arg(format!(
                "--allow-net={}",
                hosts.into_iter().collect::<Vec<_>>().join(",")
            ))
            .arg(format!("--allow-read={directory}"))
            .arg(format!("--allow-write={directory}"))
            .arg("--import-map")
            .arg(import_map)
            .arg(launcher)
            .current_dir(data)
            .env_clear()
            .env("DENO_DIR", cache)
            .env("DENO_NO_UPDATE_CHECK", "1")
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?)
    }
}

struct LogBudget {
    since: Instant,
    count: u8,
}

struct Pipe {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    pending: Vec<u8>,
    logs: LogBudget,
    data: PathBuf,
    database: Option<JoinHandle<Result<Value>>>,
}

impl Pipe {
    async fn send(&mut self, frame: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(frame)?;
        bytes.push(b'\n');
        ensure!(bytes.len() <= PIPE_LIMIT, "plugin frame exceeds limit");
        self.input.write_all(&bytes).await?;
        Ok(())
    }

    async fn read(&mut self) -> Result<Value> {
        let remaining = PIPE_LIMIT - self.pending.len();
        (&mut self.output)
            .take(remaining as u64)
            .read_until(b'\n', &mut self.pending)
            .await?;
        ensure!(
            self.pending.last() == Some(&b'\n'),
            "incomplete or oversized plugin frame"
        );
        let frame = serde_json::from_slice(&self.pending)?;
        self.pending.clear();
        Ok(frame)
    }

    async fn expect(&mut self, plugin: &str, expected: &str) -> Result<Value> {
        loop {
            let frame = self.read().await?;
            if !self.handle_event(plugin, &frame).await? {
                ensure!(frame["type"] == expected, "unexpected plugin response");
                return Ok(frame);
            }
        }
    }

    async fn handle_event(&mut self, plugin: &str, frame: &Value) -> Result<bool> {
        if frame["type"] != "db" {
            return Ok(self.log(plugin, frame));
        }
        let id = frame["id"]
            .as_u64()
            .context("invalid database request identifier")?;
        // Any earlier job was interrupted at the pipe boundary, not in SQLite.
        if let Some(job) = self.database.as_mut() {
            let _ = job.await;
            self.database = None;
        }
        let result =
            match serde_json::from_value::<plugin_database::Request>(frame["request"].clone()) {
                Ok(request) => {
                    let data = self.data.clone();
                    let job = self
                        .database
                        .insert(tokio::task::spawn_blocking(move || request.run(&data)));
                    let result = job.await;
                    self.database = None;
                    result.context("plugin database job failed")?
                }
                Err(_) => Err(anyhow::anyhow!("invalid database request")),
            };
        let reply = match result {
            Ok(result) => json!({"type":"db_result","id":id,"result":result}),
            Err(error) => json!({"type":"db_result","id":id,"error":error.to_string()}),
        };
        self.send(&reply).await?;
        Ok(true)
    }

    fn log(&mut self, plugin: &str, frame: &Value) -> bool {
        if frame["type"] != "log" {
            return false;
        }
        if self.logs.since.elapsed() >= Duration::from_secs(1) {
            self.logs = LogBudget {
                since: Instant::now(),
                count: 0,
            };
        }
        if self.logs.count < 8 {
            self.logs.count += 1;
            // The child can emit arbitrary data, including its bearer and sensitive settings.
            // Persist only the plugin identity and the finite level, never its payload.
            match frame["level"].as_str() {
                Some("error") => tracing::error!(plugin, "plugin reported an error"),
                Some("warn") => tracing::warn!(plugin, "plugin reported a warning"),
                Some("info") => tracing::info!(plugin, "plugin reported an event"),
                Some("debug") => tracing::debug!(plugin, "plugin reported a diagnostic"),
                _ => {}
            }
        }
        true
    }
}
