//! 裝配插件安裝生命週期、SQLite 狀態、沙箱進程及工作臺所需的投影。
//! 套件解析與子進程管道在各自模塊內，交易與 Core v1 路由由原有服務處理。

mod package;
mod supervisor;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use arb_control_api::PluginApi;
use arb_domain::AccessTokenScope;
use arb_engine_core::AccessTokenService;
use arb_ports::plugins::{
    PluginAsset, PluginControlPort, PluginError, PluginPanelRequest, PluginPermissions,
    PluginReader, PluginRow, PluginStatePort, PluginUpdate,
};
use async_trait::async_trait;
use package::{Manifest, Source, read_manifest, valid_id, valid_path};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use supervisor::{Config, Supervisor, Worker};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{Mutex, RwLock, Semaphore},
    task::JoinHandle,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const MAX_ENABLED: usize = 8;
const MAX_INSTALLED: usize = 32;

pub(crate) struct PluginRuntime {
    host: Arc<Host>,
    supervisor: JoinHandle<()>,
}

#[derive(Clone)]
struct Host {
    config: Arc<Config>,
    store: Arc<dyn PluginStatePort>,
    installed: Arc<RwLock<BTreeMap<String, Entry>>>,
    bundled: Arc<BTreeMap<String, Manifest>>,
    bundled_dir: PathBuf,
    changes: Arc<Mutex<()>>,
    tasks: TaskTracker,
    uploads: Arc<Semaphore>,
    supervisor: Supervisor,
}

struct Entry {
    installed: Arc<Installed>,
    worker: Option<Arc<Worker>>,
}

struct Installed {
    row: PluginRow,
    manifest: Arc<Manifest>,
    settings: Map<String, Value>,
    approval: PluginPermissions,
}

impl Installed {
    fn runnable(&self) -> bool {
        self.row.enabled && self.manifest.configured(&self.settings)
    }

    fn package(&self, root: &Path) -> PathBuf {
        self.directory(root)
            .join(&self.row.token_id)
            .join("package")
    }

    fn directory(&self, root: &Path) -> PathBuf {
        root.join(&self.row.id)
    }

    fn from_row(root: &Path, row: PluginRow) -> Result<Self> {
        ensure!(
            valid_id(&row.id)
                && row.token_id.len() == 32
                && row.token_id.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid stored plugin identity"
        );
        let manifest = read_manifest(&root.join(&row.id).join(&row.token_id).join("package"))?;
        let settings = serde_json::from_str(&row.settings_json)?;
        let approval = serde_json::from_str(&row.approval_json)?;
        ensure!(
            row.version == manifest.version
                && row.id == manifest.id
                && approval_is_subset(&approval, &manifest.requested_permissions(&settings)?),
            "invalid stored plugin metadata"
        );
        manifest.validate_settings(&settings)?;
        Ok(Self {
            row,
            manifest: Arc::new(manifest),
            settings,
            approval,
        })
    }
}

struct Prepared {
    root: PathBuf,
    bundled_dir: PathBuf,
    bundled: BTreeMap<String, Manifest>,
    sdk: PathBuf,
    deno: PathBuf,
    installed: Vec<Installed>,
}

impl PluginRuntime {
    // Load and reconcile files against SQLite before accepting any lifecycle commands. Bind the
    // private listener before queuing children. The application starts HTTP and then activates
    // persisted enabled packages. Shared cancellation reaches all children before join.
    pub(crate) async fn prepare(
        control_directory: &Path,
        store: Arc<dyn PluginStatePort>,
        tokens: Arc<AccessTokenService>,
        shutdown: CancellationToken,
    ) -> Result<(Self, PluginApi)> {
        Self::prepare_with_paths(
            control_directory,
            store,
            tokens,
            shutdown,
            RuntimePaths::configured()?,
        )
        .await
    }

    async fn prepare_with_paths(
        control_directory: &Path,
        store: Arc<dyn PluginStatePort>,
        tokens: Arc<AccessTokenService>,
        shutdown: CancellationToken,
        paths: RuntimePaths,
    ) -> Result<(Self, PluginApi)> {
        let rows = store.load_plugins().await?;
        let root = control_directory.join("plugins");
        let prepared =
            tokio::task::spawn_blocking(move || Prepared::load(&root, rows, paths)).await??;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let config = Arc::new(Config {
            root: prepared.root,
            deno: prepared.deno,
            sdk: prepared.sdk,
            base_url: format!("http://{}", listener.local_addr()?),
            tokens,
        });
        let (supervisor, handle) = Supervisor::start(config.clone(), shutdown);
        let host = Arc::new(Host {
            config,
            store,
            installed: Arc::new(RwLock::new(
                prepared
                    .installed
                    .into_iter()
                    .map(|installed| {
                        (
                            installed.row.id.clone(),
                            Entry {
                                installed: Arc::new(installed),
                                worker: None,
                            },
                        )
                    })
                    .collect(),
            )),
            bundled: Arc::new(prepared.bundled),
            bundled_dir: prepared.bundled_dir,
            changes: Arc::default(),
            tasks: TaskTracker::new(),
            uploads: Arc::new(Semaphore::new(1)),
            supervisor,
        });
        if !host.store.bundled_initialized().await? {
            for id in host.bundled.keys() {
                if !host.installed.read().await.contains_key(id) {
                    host.install(
                        Source::Bundled(host.bundled_dir.join(id)),
                        Some(id.clone()),
                        false,
                    )
                    .await?;
                }
            }
            host.store.mark_bundled_initialized().await?;
        }
        let api = PluginApi {
            listener,
            control: host.clone(),
        };
        Ok((
            Self {
                host,
                supervisor: handle,
            },
            api,
        ))
    }

    pub(crate) async fn activate(&self) {
        let _changes = self.host.changes.lock().await;
        let mut entries = self.host.installed.write().await;
        for entry in entries.values_mut() {
            if entry.installed.runnable() && entry.worker.is_none() {
                entry.worker = self.host.supervisor.launch(entry.installed.clone()).await;
            }
        }
    }

    pub(crate) async fn join(self) -> Result<()> {
        self.host.tasks.close();
        self.host.tasks.wait().await;
        self.supervisor.await?;
        Ok(())
    }
}

struct RuntimePaths {
    bundled: PathBuf,
    sdk: PathBuf,
    deno: PathBuf,
}

impl RuntimePaths {
    fn configured() -> Result<Self> {
        let bundled = env::var_os("ARBITERN_BUNDLED_PLUGINS_DIR")
            .map_or_else(|| PathBuf::from("plugins/bundled"), PathBuf::from);
        let sdk = std::path::absolute(
            env::var_os("ARBITERN_PLUGIN_SDK_DIR")
                .map_or_else(|| PathBuf::from("plugins/sdk"), PathBuf::from),
        )?;
        let deno = if let Some(bin) = env::var_os("ARBITERN_DENO_BIN") {
            std::path::absolute(bin)?
        } else {
            let name = Path::new("deno");
            let local = PathBuf::from(".claude/tools/deno/deno");
            let bin = env::var_os("PATH")
                .and_then(|path| {
                    env::split_paths(&path)
                        .map(|dir| dir.join(name))
                        .find(|bin| bin.is_file())
                })
                .or_else(|| local.is_file().then_some(local))
                .unwrap_or_else(|| PathBuf::from("/usr/local/bin/deno"));
            std::path::absolute(bin)?
        };
        Ok(Self { bundled, sdk, deno })
    }
}

impl Prepared {
    fn load(root: &Path, rows: Vec<PluginRow>, paths: RuntimePaths) -> Result<Self> {
        ensure!(
            rows.len() <= MAX_INSTALLED
                && rows.iter().filter(|row| row.enabled).count() <= MAX_ENABLED,
            "plugin count exceeds runtime limits"
        );
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        let installed = rows
            .into_iter()
            .map(|row| Installed::from_row(&root, row))
            .collect::<Result<Vec<_>>>()?;
        clean_orphans(&root, &installed)?;
        let bundled_dir = paths.bundled;
        let mut bundled = BTreeMap::new();
        if bundled_dir.is_dir() {
            for entry in fs::read_dir(&bundled_dir)? {
                let entry = entry?;
                ensure!(
                    entry.file_type()?.is_dir(),
                    "bundled package must be a directory"
                );
                let manifest = read_manifest(&entry.path())?;
                ensure!(
                    entry.file_name() == manifest.id.as_str(),
                    "bundled directory must match plugin ID"
                );
                bundled.insert(manifest.id.clone(), manifest);
            }
        }
        Ok(Self {
            root,
            bundled_dir,
            bundled,
            sdk: paths.sdk,
            deno: paths.deno,
            installed,
        })
    }
}

fn clean_orphans(root: &Path, installed: &[Installed]) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(plugin) = installed
            .iter()
            .find(|plugin| name == plugin.row.id.as_str())
        {
            for snapshot in fs::read_dir(entry.path())? {
                let snapshot = snapshot?;
                let name = snapshot.file_name();
                if name != "data" && name != plugin.row.token_id.as_str() {
                    remove_path(&snapshot.path())?;
                }
            }
        } else {
            remove_path(&entry.path())?;
        }
    }
    fs::create_dir(root.join(".staging"))?;
    Ok(())
}

fn remove_path(path: &Path) -> Result<()> {
    let kind = match path.symlink_metadata() {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if kind.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn approval_is_subset(approved: &PluginPermissions, requested: &PluginPermissions) -> bool {
    let approved_core = &approved.core;
    let requested_core = &requested.core;
    approved.net.is_subset(&requested.net)
        && approved_core.scopes.is_subset(&requested_core.scopes)
        && approved_core
            .grants
            .card_ids
            .is_subset(&requested_core.grants.card_ids)
        && approved_core
            .grants
            .symbol_keys
            .is_subset(&requested_core.grants.symbol_keys)
        && approved_core
            .grants
            .command_card_ids
            .is_subset(&requested_core.grants.command_card_ids)
}

impl Host {
    async fn queued<T, F, Fut>(&self, operation: F) -> Result<T, PluginError>
    where
        T: Send + 'static,
        F: FnOnce(Self) -> Fut,
        Fut: Future<Output = Result<T, PluginError>> + Send + 'static,
    {
        // Client disconnect cannot interrupt a lifecycle transaction after its SQLite commit.
        self.tasks
            .spawn(operation(self.clone()))
            .await
            .map_err(anyhow::Error::from)?
    }

    async fn install(
        &self,
        source: Source,
        bundled_id: Option<String>,
        replace: bool,
    ) -> Result<(), PluginError> {
        let _changes = self.changes.lock().await;
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random)
            .map_err(|_| anyhow::anyhow!("plugin identity entropy unavailable"))?;
        let token_id = hex::encode(random);
        let staging = self.config.root.join(".staging").join(&token_id);
        let candidate = staging.join("package");
        tokio::fs::create_dir(&staging)
            .await
            .map_err(anyhow::Error::from)?;
        let manifest = tokio::task::spawn_blocking(move || source.extract(&candidate))
            .await
            .map_err(anyhow::Error::from)?;
        let result = match manifest {
            Ok(manifest) => {
                self.commit_install(manifest, bundled_id, replace, token_id, &staging)
                    .await
            }
            Err(_) => Err(PluginError::Invalid("插件套件格式、大小或模塊路徑無效")),
        };
        self.cleanup(staging).await;
        result
    }

    async fn commit_install(
        &self,
        manifest: Manifest,
        bundled_id: Option<String>,
        replace: bool,
        token_id: String,
        staging: &Path,
    ) -> Result<(), PluginError> {
        let id = manifest.id.clone();
        let bundled = bundled_id.is_some();
        if bundled_id.is_some_and(|expected| expected != id)
            || (!bundled && self.bundled.contains_key(&id))
        {
            return Err(PluginError::Conflict);
        }
        let replacing = {
            let entries = self.installed.read().await;
            if let Some(existing) = entries.get(&id) {
                if !replace || !existing.installed.row.bundled {
                    return Err(PluginError::Conflict);
                }
                true
            } else {
                if entries.len() >= MAX_INSTALLED {
                    return Err(PluginError::Invalid("已達安裝插件數量上限"));
                }
                false
            }
        };
        let settings = manifest.defaults.clone();
        let enabled = bundled
            && !replace
            && matches!(id.as_str(), "opportunities" | "xsec" | "notifications");
        let mut approval = PluginPermissions::default();
        if enabled {
            approval.core.scopes = [AccessTokenScope::ReadCatalog, AccessTokenScope::ReadMarkets]
                .into_iter()
                .filter(|scope| manifest.permissions.core.scopes.contains(scope))
                .collect();
        }
        let row = PluginRow {
            id: id.clone(),
            version: manifest.version.clone(),
            enabled,
            installed_at: i64::try_from(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(anyhow::Error::from)?
                    .as_millis(),
            )
            .map_err(anyhow::Error::from)?,
            settings_json: serde_json::to_string(&settings).map_err(anyhow::Error::from)?,
            approval_json: serde_json::to_string(&approval).map_err(anyhow::Error::from)?,
            token_id,
            bundled,
        };
        let directory = self.config.root.join(&id);
        if !replacing {
            // An earlier deletion may have been interrupted after the registry commit.
            let orphan = directory.clone();
            tokio::task::spawn_blocking(move || remove_path(&orphan))
                .await
                .map_err(anyhow::Error::from)??;
        }
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(anyhow::Error::from)?;
        let snapshot = directory.join(&row.token_id);
        tokio::fs::rename(staging, &snapshot)
            .await
            .map_err(anyhow::Error::from)?;
        self.quiesce(&id).await;
        if let Err(error) = self.store.save_plugin(row.clone()).await {
            self.resume(&id).await;
            self.cleanup(snapshot).await;
            return Err(error.into());
        }
        let installed = Arc::new(Installed {
            row,
            manifest: Arc::new(manifest),
            settings,
            approval,
        });
        let previous = self.installed.write().await.insert(
            id,
            Entry {
                installed,
                worker: None,
            },
        );
        if let Some(previous) = previous {
            let data = directory.join("data");
            let cleared =
                tokio::task::spawn_blocking(move || adapter_sqlite::plugin_database::remove(&data))
                    .await
                    .map_err(anyhow::Error::from)?;
            self.cleanup(directory.join(&previous.installed.row.token_id))
                .await;
            cleared.map_err(anyhow::Error::from)?;
        }
        Ok(())
    }

    // Lifecycle operations hold changes across quiescence, persistence, and resume. A
    // failed SQLite write can restart the original snapshot with a fresh instance identity.
    async fn quiesce(&self, id: &str) {
        let worker = self
            .installed
            .write()
            .await
            .get_mut(id)
            .and_then(|entry| entry.worker.take());
        if let Some(worker) = worker {
            worker.stop(&self.config).await;
        }
    }

    async fn resume(&self, id: &str) {
        let mut entries = self.installed.write().await;
        if let Some(entry) = entries
            .get_mut(id)
            .filter(|entry| entry.installed.runnable() && entry.worker.is_none())
        {
            entry.worker = self.supervisor.launch(entry.installed.clone()).await;
        }
    }

    async fn cleanup(&self, path: PathBuf) {
        if !matches!(
            tokio::task::spawn_blocking(move || remove_path(&path)).await,
            Ok(Ok(()))
        ) {
            tracing::warn!("plugin path cleanup deferred until startup");
        }
    }

    async fn change(&self, id: &str, update: PluginUpdate) -> Result<(), PluginError> {
        let _changes = self.changes.lock().await;
        let old = {
            let entries = self.installed.read().await;
            let old = entries.get(id).ok_or(PluginError::Missing)?;
            if update.enabled == Some(true)
                && !old.installed.row.enabled
                && entries
                    .values()
                    .filter(|entry| entry.installed.runnable())
                    .count()
                    >= MAX_ENABLED
            {
                return Err(PluginError::Invalid("已達啓用插件數量上限"));
            }
            old.installed.clone()
        };
        if update.enabled == Some(true) && !old.row.enabled && update.approval.is_none() {
            return Err(PluginError::Invalid("啓用前必須確認有效權限"));
        }
        let mut approval = update.approval.unwrap_or_else(|| old.approval.clone());
        let mut settings = old.settings.clone();
        for (key, value) in update.settings.unwrap_or_default() {
            if value.is_null() && old.manifest.settings_schema.contains_key(&key) {
                settings.remove(&key);
            } else {
                settings.insert(key, value);
            }
        }
        old.manifest
            .validate_settings(&settings)
            .map_err(|_| PluginError::Invalid("插件設定不符合清單"))?;
        let requested = old
            .manifest
            .requested_permissions(&settings)
            .map_err(|_| PluginError::Invalid("插件網絡或渠道設定無效"))?;
        if old.manifest.network_url_setting.is_some()
            || old.manifest.channel_permissions_setting.is_some()
        {
            // Changing the configured origin removes the previous grant. An approval
            // submitted in the same request must still be within the new request.
            for address in old
                .manifest
                .requested_permissions(&old.settings)?
                .net
                .difference(&requested.net)
            {
                approval.net.remove(address);
            }
        }
        if old.manifest.channel_permissions_setting.is_some() {
            let previous = old
                .manifest
                .requested_permissions(&old.settings)?
                .core
                .grants;
            let next = &requested.core.grants;
            for id in previous.card_ids.difference(&next.card_ids) {
                approval.core.grants.card_ids.remove(id);
            }
            for key in previous.symbol_keys.difference(&next.symbol_keys) {
                approval.core.grants.symbol_keys.remove(key);
            }
        }
        if !approval_is_subset(&approval, &requested) {
            return Err(PluginError::Invalid("批准權限超出套件聲明"));
        }
        let enabled = update.enabled.unwrap_or(old.row.enabled);
        if enabled == old.row.enabled && approval == old.approval && settings == old.settings {
            return Ok(());
        }
        let row = PluginRow {
            enabled,
            settings_json: serde_json::to_string(&settings).map_err(anyhow::Error::from)?,
            approval_json: serde_json::to_string(&approval).map_err(anyhow::Error::from)?,
            ..old.row.clone()
        };
        self.quiesce(id).await;
        if let Err(error) = self.store.save_plugin(row.clone()).await {
            self.resume(id).await;
            return Err(error.into());
        }
        let installed = Arc::new(Installed {
            row,
            manifest: old.manifest.clone(),
            settings,
            approval,
        });
        self.installed.write().await.insert(
            id.to_owned(),
            Entry {
                installed,
                worker: None,
            },
        );
        self.resume(id).await;
        Ok(())
    }
}

fn permissions_view(permissions: &PluginPermissions) -> Value {
    json!({
        "net": permissions.net, "core": {
            "scopes": permissions.core.scopes,
            "grants": {
                "cardIds": permissions.core.grants.card_ids,
                "symbolKeys": permissions.core.grants.symbol_keys,
                "commandCardIds": permissions.core.grants.command_card_ids,
            },
        },
    })
}

#[async_trait]
impl PluginControlPort for Host {
    async fn list(&self) -> Value {
        let entries = self.installed.read().await;
        let mut items = Vec::with_capacity(entries.len());
        for (id, entry) in &*entries {
            let installed = &entry.installed;
            let manifest = &installed.manifest;
            let settings: Map<String, Value> = installed
                .settings
                .iter()
                .filter(|(key, _)| !manifest.settings_schema[*key].secret())
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            items.push(json!({
                "id": id, "version": installed.row.version, "title": manifest.title, "description": manifest.description,
                "source": if installed.row.bundled { "bundled" } else { "uploaded" },
                "enabled": installed.row.enabled,
                "status": entry.worker.as_ref().map_or(if !installed.row.enabled { "disabled" } else if installed.runnable() { "starting" } else { "waiting-config" }, |worker| worker.status()),
                "permissions": permissions_view(&manifest.requested_permissions(&installed.settings).expect("validated plugin settings")),
                "networkUrlSetting": manifest.network_url_setting,
                "effectivePermissions": permissions_view(&installed.approval),
                "settingsSchema": manifest.settings_schema, "settings": settings,
            }));
        }
        items.extend(self.bundled.iter().filter(|(id, _)| !entries.contains_key(*id)).map(|(id, manifest)| json!({
            "id": id, "version": manifest.version, "title": manifest.title, "description": manifest.description,
            "source": "bundled", "enabled": false, "status": "available",
            "permissions": permissions_view(&manifest.permissions), "effectivePermissions": permissions_view(&PluginPermissions::default()),
            "settingsSchema": {}, "settings": {},
        })));
        Value::Array(items)
    }

    async fn registry(&self) -> Value {
        let entries = self.installed.read().await;
        Value::Array(entries.values().map(|entry| {
            let installed = &entry.installed;
            if let Some(panel) = installed.manifest.panel.as_ref().filter(|_| installed.runnable()) {
                let host_operations: &[&str] = match (installed.row.bundled, installed.row.id.as_str()) {
                    (true, "opportunities") => &["storage.get", "storage.set", "watch.add"],
                    (true, "xsec") => &["storage.get", "storage.set", "watch.add", "watch.status", "watch.open", "xsec.candles"],
                    _ => &[],
                };
                json!({
                    "id": installed.row.id, "version": installed.row.version, "title": installed.manifest.title,
                    "entry": format!("/plugin-panels/{}/{}", installed.row.id, panel.entry),
                    "capabilities": panel.operations, "hostOperations": host_operations, "runtime": true,
                })
            } else {
                json!({"id": installed.row.id, "runtime": true, "active": false})
            }
        }).collect())
    }

    async fn upload(&self, archive: PluginReader) -> Result<(), PluginError> {
        let permit = self
            .uploads
            .clone()
            .try_acquire_owned()
            .map_err(|_| PluginError::Conflict)?;
        self.queued(async move |host| {
            let _permit = permit;
            let path = host.config.root.join(".staging/upload.zip");
            let result = async {
                let mut file = tokio::fs::File::create(&path)
                    .await
                    .map_err(anyhow::Error::from)?;
                let size = tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    tokio::io::copy(&mut archive.take(package::MAX_ARCHIVE + 1), &mut file),
                )
                .await
                .map_err(|_| PluginError::Invalid("插件上傳逾時"))?
                .map_err(|_| PluginError::Invalid("插件上傳中斷"))?;
                if size > package::MAX_ARCHIVE {
                    return Err(PluginError::Invalid("插件壓縮檔超過 10 MiB"));
                }
                file.flush().await.map_err(anyhow::Error::from)?;
                drop(file);
                host.install(Source::Archive(path.clone()), None, false)
                    .await
            }
            .await;
            host.cleanup(path).await;
            result
        })
        .await
    }

    async fn update(&self, id: &str, update: PluginUpdate) -> Result<(), PluginError> {
        let id = id.to_owned();
        self.queued(async move |host| host.change(&id, update).await)
            .await
    }

    async fn delete(&self, id: &str) -> Result<(), PluginError> {
        let id = id.to_owned();
        self.queued(async move |host| {
            let _changes = host.changes.lock().await;
            if !host.installed.read().await.contains_key(&id) {
                return Err(PluginError::Missing);
            }
            host.quiesce(&id).await;
            if let Err(error) = host.store.delete_plugin(id.clone()).await {
                host.resume(&id).await;
                return Err(error.into());
            }
            let entry = host
                .installed
                .write()
                .await
                .remove(&id)
                .context("plugin disappeared during deletion")?;
            let directory = entry.installed.directory(&host.config.root);
            tokio::task::spawn_blocking(move || remove_path(&directory))
                .await
                .map_err(anyhow::Error::from)??;
            Ok(())
        })
        .await
    }

    async fn reinstall(&self, id: &str) -> Result<(), PluginError> {
        if !self.bundled.contains_key(id) {
            return Err(PluginError::Missing);
        }
        let id = id.to_owned();
        self.queued(async move |host| {
            host.install(Source::Bundled(host.bundled_dir.join(&id)), Some(id), true)
                .await
        })
        .await
    }

    async fn panel(&self, id: &str, request: PluginPanelRequest) -> Result<Value, PluginError> {
        let worker = {
            let entries = self.installed.read().await;
            let entry = entries
                .get(id)
                .filter(|entry| entry.installed.runnable())
                .ok_or(PluginError::Missing)?;
            if !entry
                .installed
                .manifest
                .panel
                .as_ref()
                .is_some_and(|panel| panel.operations.contains(&request.op))
            {
                return Err(PluginError::Invalid("面板操作未在插件清單聲明"));
            }
            entry.worker.clone().ok_or(PluginError::Unavailable)?
        };
        worker.panel(request).await
    }

    async fn asset(&self, id: &str, path: &str) -> Result<PluginAsset, PluginError> {
        let relative = Path::new(path);
        if !valid_path(relative) {
            return Err(PluginError::Missing);
        }
        let content_type = match relative.extension().and_then(|ext| ext.to_str()) {
            Some("html") => "text/html; charset=utf-8",
            Some("js" | "mjs") => "text/javascript; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("woff2") => "font/woff2",
            _ => return Err(PluginError::Missing),
        };
        let package = {
            let entries = self.installed.read().await;
            entries
                .get(id)
                .filter(|entry| {
                    entry.installed.runnable() && entry.installed.manifest.panel.is_some()
                })
                .ok_or(PluginError::Missing)?
                .installed
                .package(&self.config.root)
        };
        let file = tokio::fs::File::open(package.join("panel").join(relative))
            .await
            .map_err(|_| PluginError::Missing)?;
        if !file
            .metadata()
            .await
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Err(PluginError::Missing);
        }
        Ok(PluginAsset {
            content_type,
            body: Box::pin(file),
        })
    }
}
