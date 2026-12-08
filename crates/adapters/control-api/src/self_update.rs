//! 發布清單輪詢、宿主機更新交接與策略設定恢復；不控制容器或執行交易。

use super::{ControlApiState, trading_reset_api};
use anyhow::{Context, Result, ensure};
use arb_domain::HedgingStatus;
use arb_engine_core::{
    hedging_runtime::HedgingRuntime,
    runtime_support::{random_resource_id, unix_timestamp_ns},
};
use arb_ports::{
    ControlStatePort,
    card_commands::{CardCommand, CardCommandRequest},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::RwLock, task::JoinHandle};
use tokio_util::sync::CancellationToken;

const MANIFEST_URL: &str =
    "https://github.com/Arbitern-labs/Arbitern/releases/latest/download/latest.json";
const RC_MANIFEST_URL: &str =
    "https://github.com/Arbitern-labs/Arbitern/releases/download/rc-channel/latest-rc.json";
const IMAGE_REPOSITORY: &str = "ghcr.io/arbitern-labs/arbitern";
/// 正式版通道每 10 分钟查一次；候选版通道用于快速迭代，每分钟查一次（只下载一个很小的 JSON）。
const STABLE_CHECK_INTERVAL: Duration = Duration::from_secs(600);
const RC_CHECK_INTERVAL: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const SETTINGS_FILE: &str = "update-settings.json";
const RESUME_FILE: &str = "update-resume.json";
const UPDATE_ACTOR: &str = "system-update";

#[derive(Clone, Deserialize, Serialize)]
struct Change {
    level: ChangeLevel,
    zh: String,
    en: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ChangeLevel {
    Major,
    Feature,
    Fix,
}

#[derive(Clone, Deserialize, Serialize)]
struct Release {
    version: String,
    changes: Vec<Change>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Manifest {
    #[serde(flatten)]
    release: Release,
    image: String,
    history: Vec<Release>,
    notes: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Downloading,
    Installing,
    Restarting,
    Done,
    RollingBack,
    Failed,
}

#[derive(Deserialize, Serialize)]
struct HostStatus {
    phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Serialize)]
#[allow(clippy::struct_excessive_bools)] // Independent flags in the HTTP response.
pub(super) struct UpdateView {
    enabled: bool,
    #[serde(rename = "autoUpdate")]
    auto_update: bool,
    current_version: String,
    latest: Option<Manifest>,
    available: bool,
    pending: bool,
    status: Option<HostStatus>,
}

impl UpdateView {
    pub(super) fn disabled() -> Self {
        Self {
            enabled: false,
            auto_update: false,
            current_version: current_version(),
            latest: None,
            available: false,
            pending: false,
            status: None,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct UpdateSettings {
    auto_update: bool,
    attempted_version: Option<String>,
    failed_versions: BTreeSet<String>,
}

#[derive(Clone, Copy)]
enum ReleaseChannel {
    Stable,
    Rc,
}

impl ReleaseChannel {
    fn manifest_url(self) -> &'static str {
        match self {
            Self::Stable => MANIFEST_URL,
            Self::Rc => RC_MANIFEST_URL,
        }
    }

    const fn check_interval(self) -> Duration {
        match self {
            Self::Stable => STABLE_CHECK_INTERVAL,
            Self::Rc => RC_CHECK_INTERVAL,
        }
    }

    fn accepts(self, release: &str) -> bool {
        version(release).is_some_and(|(_, is_final, _)| is_final || matches!(self, Self::Rc))
    }
}

pub(super) struct SelfUpdate {
    current_version: String,
    control_dir: PathBuf,
    update_dir: PathBuf,
    manifest_url: String,
    channel: ReleaseChannel,
    latest: RwLock<Option<Manifest>>,
}

impl SelfUpdate {
    pub(super) fn from_env(control_dir: &Path) -> Option<Self> {
        let update_dir = env::var_os("ARBITERN_UPDATE_DIR")?;
        let channel = match env::var("ARBITERN_RELEASE_CHANNEL").as_deref() {
            Ok("rc") => ReleaseChannel::Rc,
            _ => ReleaseChannel::Stable,
        };
        Self::new(
            control_dir,
            PathBuf::from(update_dir),
            current_version(),
            env::var("ARBITERN_RELEASE_MANIFEST_URL")
                .ok()
                .filter(|url| !url.is_empty())
                .unwrap_or_else(|| channel.manifest_url().into()),
            channel,
        )
    }

    fn new(
        control_dir: &Path,
        update_dir: PathBuf,
        current_version: String,
        manifest_url: String,
        channel: ReleaseChannel,
    ) -> Option<Self> {
        (!update_dir.as_os_str().is_empty()).then(|| Self {
            current_version,
            control_dir: control_dir.to_owned(),
            update_dir,
            manifest_url,
            channel,
            latest: RwLock::new(None),
        })
    }

    pub(super) fn start(
        self: Arc<Self>,
        state: ControlApiState,
        shutdown: CancellationToken,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            let client = match reqwest::Client::builder().timeout(REQUEST_TIMEOUT).build() {
                Ok(client) => client,
                Err(error) => {
                    tracing::warn!(%error, "could not initialize release manifest client");
                    return;
                }
            };
            loop {
                let result = tokio::select! {
                    () = shutdown.cancelled() => break,
                    result = fetch_manifest(&client, &self.manifest_url, self.channel) => result,
                };
                match result {
                    Ok(manifest) => {
                        let target = manifest.release.version.clone();
                        *self.latest.write().await = Some(manifest);
                        let _write = tokio::select! {
                            () = shutdown.cancelled() => break,
                            guard = state.reset_cleanup.lock_mutations() => guard,
                        };
                        if !trading_reset_api::blocks_card_write(&state).await
                            && let Err(error) = self
                                .maybe_auto_request(&target, state.control_state.as_ref())
                                .await
                        {
                            tracing::warn!(%error, "automatic update check failed");
                        }
                    }
                    Err(error) => tracing::warn!(%error, "release manifest check failed"),
                }
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(self.channel.check_interval()) => {}
                }
            }
        })
    }

    pub(super) async fn view(&self) -> Result<UpdateView> {
        let latest = self.latest.read().await.clone();
        let available = latest
            .as_ref()
            .is_some_and(|manifest| newer(&manifest.release.version, &self.current_version));
        Ok(UpdateView {
            enabled: true,
            auto_update: self.settings()?.auto_update,
            current_version: self.current_version.clone(),
            latest,
            available,
            pending: self.pending(),
            status: self
                .host_status()
                .inspect_err(|error| tracing::debug!(%error, "could not read host update status"))
                .ok()
                .flatten(),
        })
    }

    fn host_status(&self) -> Result<Option<HostStatus>> {
        read_json(&self.update_dir.join("status.json"))
    }

    fn settings(&self) -> Result<UpdateSettings> {
        Ok(read_json(&self.control_dir.join(SETTINGS_FILE))?.unwrap_or_default())
    }

    fn save_settings(&self, settings: &UpdateSettings) -> Result<()> {
        write_atomic(
            &self.control_dir.join(SETTINGS_FILE),
            &serde_json::to_vec(settings)?,
        )
    }

    pub(super) fn set_auto_update(&self, enabled: bool) -> Result<()> {
        let mut settings = self.settings()?;
        settings.auto_update = enabled;
        self.save_settings(&settings)
    }

    async fn maybe_auto_request(&self, target: &str, store: &dyn ControlStatePort) -> Result<()> {
        let mut settings = self.settings()?;
        if !settings.auto_update && settings.attempted_version.is_none() {
            return Ok(());
        }
        if self.host_status()?.is_some_and(|status| {
            matches!(
                status.phase,
                Phase::Downloading | Phase::Installing | Phase::Restarting | Phase::RollingBack
            )
        }) || self.pending()
        {
            return Ok(());
        }

        if let Some(attempted) = settings.attempted_version.take() {
            // The host keeps request until it finishes and reports the restored version on failure.
            if read_json::<ResumeReceipt>(&self.receipt_path())?
                .is_some_and(|receipt| receipt.cards.is_empty())
            {
                fs::remove_file(self.receipt_path())?;
            }
            if newer(&attempted, &self.current_version) {
                settings.failed_versions.insert(attempted);
            }
            self.save_settings(&settings)?;
        }
        if !settings.auto_update
            || !newer(target, &self.current_version)
            || settings.failed_versions.contains(target)
            || has_running_cards(store).await?
        {
            return Ok(());
        }

        // Only the manual flow pauses cards. An unfinished manual receipt belongs to recovery.
        if self.receipt_path().try_exists()? {
            return Ok(());
        }
        self.write_receipt(&ResumeReceipt {
            pause_verified: true,
            cards: Vec::new(),
        })?;
        settings.attempted_version = Some(target.to_owned());
        let result = async {
            self.save_settings(&settings)?;
            if has_running_cards(store).await? {
                return Ok(false);
            }
            self.write_request(target)?;
            Ok(true)
        }
        .await;
        match result {
            Ok(true) => tracing::info!(event = "update.auto_requested", version = target),
            Ok(false) => {
                fs::remove_file(self.receipt_path())?;
                settings.attempted_version = None;
                self.save_settings(&settings)?;
            }
            Err(error) => {
                if let Err(cleanup_error) = fs::remove_file(self.receipt_path()) {
                    tracing::warn!(%cleanup_error, "could not remove empty update receipt");
                }
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn pending(&self) -> bool {
        self.request_path().exists()
    }

    pub(super) async fn can_confirm(&self, target: &str) -> bool {
        newer(target, &self.current_version)
            && self
                .latest
                .read()
                .await
                .as_ref()
                .is_some_and(|manifest| manifest.release.version == target)
    }

    pub(super) async fn request(
        &self,
        target: &str,
        store: &dyn ControlStatePort,
        runtime: &HedgingRuntime,
    ) -> Result<()> {
        // A failed handoff may have left a receipt. Finish recovery before taking a new snapshot.
        self.resume(store, Some(runtime)).await?;
        let receipt = ResumeReceipt::capture(store).await?;
        self.write_receipt(&receipt)?;
        let result = async {
            for entry in &receipt.cards {
                // Do not claim cards already paused by a risk or funds transition whose
                // background persistence has not yet caught up.
                if runtime
                    .current_record(&entry.id)
                    .await
                    .is_some_and(|card| card.state.hedging.status != HedgingStatus::Running)
                {
                    continue;
                }
                runtime
                    .execute_card_command(
                        entry.command(CardCommand::Disable {}, entry.revision)?,
                        false,
                    )
                    .await?;
                ensure!(
                    runtime
                        .current_record(&entry.id)
                        .await
                        .is_none_or(|card| card.state.hedging.status != HedgingStatus::Running),
                    "paused card is still running"
                );
            }
            self.write_request(target)
        }
        .await;
        if let Err(error) = result {
            if let Err(recovery_error) = self.resume(store, Some(runtime)).await {
                tracing::error!(%recovery_error, "could not recover cards after update handoff failed");
            }
            return Err(error);
        }
        Ok(())
    }

    fn write_receipt(&self, receipt: &ResumeReceipt) -> Result<()> {
        write_atomic(&self.receipt_path(), &serde_json::to_vec(receipt)?)
    }

    fn write_request(&self, target: &str) -> Result<()> {
        ensure!(
            self.channel.accepts(target),
            "invalid release version for channel"
        );
        write_atomic(&self.request_path(), format!("{target}\n").as_bytes())
    }

    fn request_path(&self) -> PathBuf {
        self.update_dir.join("request")
    }

    fn receipt_path(&self) -> PathBuf {
        self.control_dir.join(RESUME_FILE)
    }

    pub(super) async fn resume(
        &self,
        store: &dyn ControlStatePort,
        runtime: Option<&HedgingRuntime>,
    ) -> Result<()> {
        let path = self.receipt_path();
        let Some(mut receipt) = read_json::<ResumeReceipt>(&path)? else {
            return Ok(());
        };
        if !receipt.pause_verified {
            // Resolve the prepared journal before enabling anything. Card commands can
            // expire old command receipts, so recovery must carry its own verified set.
            let mut paused = Vec::new();
            for entry in receipt.cards {
                if let Some(command) = store
                    .card_command_receipt(UPDATE_ACTOR, &entry.key, 0)
                    .await?
                    && entry.revision.checked_add(1) == Some(command.revision)
                {
                    paused.push(entry);
                }
            }
            receipt.cards = paused;
            receipt.pause_verified = true;
            write_atomic(&path, &serde_json::to_vec(&receipt)?)?;
        }
        for entry in receipt.cards {
            if let Some((card, revision)) = store.load_card_version(&entry.id).await?
                && entry.revision.checked_add(1) == Some(revision)
                && card.state.hedging.status == HedgingStatus::Disabled
            {
                let enable = entry.command(CardCommand::Enable {}, revision)?;
                if let Some(runtime) = runtime {
                    runtime.execute_card_command(enable, false).await?;
                } else {
                    store.accept_card_command(enable).await?;
                }
            }
        }
        fs::remove_file(path).context("remove strategy update receipt")
    }
}

#[derive(Deserialize, Serialize)]
struct ResumeReceipt {
    pause_verified: bool,
    cards: Vec<ResumeCard>,
}

#[derive(Deserialize, Serialize)]
struct ResumeCard {
    id: String,
    revision: i64,
    key: String,
}

impl ResumeReceipt {
    async fn capture(store: &dyn ControlStatePort) -> Result<Self> {
        let mut cards = Vec::new();
        for card in store.list_hedgings().await? {
            let id = card.state.hedging.id;
            if let Some((card, revision)) = store.load_card_version(&id).await?
                && card.state.hedging.status == HedgingStatus::Running
            {
                cards.push(ResumeCard {
                    id,
                    revision,
                    key: random_resource_id()?,
                });
            }
        }
        Ok(Self {
            pause_verified: false,
            cards,
        })
    }
}

impl ResumeCard {
    fn command(&self, action: CardCommand, expected_revision: i64) -> Result<CardCommandRequest> {
        let key = if matches!(action, CardCommand::Enable {}) {
            format!("{}-resume", self.key)
        } else {
            self.key.clone()
        };
        Ok(CardCommandRequest {
            token_id: UPDATE_ACTOR.into(),
            fingerprint: key.clone(),
            command_id: key.clone(),
            key,
            card_id: self.id.clone(),
            action,
            expected_revision,
            now_ms: unix_timestamp_ns()? / 1_000_000,
        })
    }
}

async fn has_running_cards(store: &dyn ControlStatePort) -> Result<bool> {
    // Card enables are persisted under the shared mutation lock. Background pauses
    // can leave a temporarily stale Running record, which defers the handoff.
    Ok(store
        .list_hedgings()
        .await?
        .iter()
        .any(|card| card.state.hedging.status == HedgingStatus::Running))
}

async fn fetch_manifest(
    client: &reqwest::Client,
    url: &str,
    channel: ReleaseChannel,
) -> Result<Manifest> {
    let manifest = client
        .get(url)
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .send()
        .await?
        .error_for_status()?
        .json::<Manifest>()
        .await?;
    manifest.validate(channel)?;
    Ok(manifest)
}

impl Manifest {
    fn validate(&self, channel: ReleaseChannel) -> Result<()> {
        ensure!(
            self.image == format!("{IMAGE_REPOSITORY}:v{}", self.release.version),
            "unexpected release image"
        );
        ensure!(self.history.len() <= 5, "invalid release history");
        for release in std::iter::once(&self.release).chain(&self.history) {
            ensure!(
                channel.accepts(&release.version),
                "invalid release version for channel"
            );
            ensure!(
                (1..=4).contains(&release.changes.len())
                    && release.changes.iter().all(|change| {
                        !change.en.trim().is_empty() && !change.zh.trim().is_empty()
                    }),
                "invalid localized release changes"
            );
        }
        Ok(())
    }
}

fn current_version() -> String {
    let version = env::var("ARBITERN_VERSION").unwrap_or_else(|_| "dev".into());
    // Compose exposes its full image tag through env_file; the image default is unprefixed.
    version.strip_prefix('v').unwrap_or(&version).to_owned()
}

fn version(value: &str) -> Option<([u64; 3], bool, u64)> {
    fn number(value: &str) -> Option<u64> {
        if !value.bytes().all(|byte| byte.is_ascii_digit())
            || (value.len() > 1 && value.starts_with('0'))
        {
            return None;
        }
        value.parse().ok()
    }

    let (base, is_final, candidate) = match value.split_once("-rc.") {
        Some((base, candidate)) => (base, false, number(candidate)?),
        None => (value, true, 0),
    };
    let mut parts = base.split('.');
    let mut result = [0; 3];
    for component in &mut result {
        *component = number(parts.next()?)?;
    }
    // A final release sorts after all candidates with the same base version.
    parts
        .next()
        .is_none()
        .then_some((result, is_final, candidate))
}

fn newer(candidate: &str, current: &str) -> bool {
    matches!((version(candidate), version(current)), (Some(next), Some(current)) if next > current)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .context("parse update file"),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("read update file"),
    }
}

fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let directory = path.parent().context("update file has no parent")?;
    let temp = directory.join(format!(".update-{}.tmp", random_resource_id()?));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(temp);
        return Err(error).context("publish update file");
    }
    if let Err(error) = File::open(directory).and_then(|dir| dir.sync_all()) {
        tracing::warn!(%error, "could not sync update directory");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically_and_dev_does_not_prompt() {
        assert!(newer("1.10.0", "1.9.9"));
        assert!(!newer("1.9.9", "1.10.0"));
        assert!(!newer("1.3.0", "1.3.0"));
        assert!(!newer("1.3.0", "dev"));
        assert!(version("01.3.0").is_none());
        assert!(newer("1.4.0-rc.2", "1.4.0-rc.1"));
        assert!(newer("1.4.0-rc.10", "1.4.0-rc.2"));
        assert!(newer("1.4.0", "1.4.0-rc.10"));
        assert!(newer("1.4.0-rc.1", "1.3.9"));
        assert!(!newer("1.4.0-rc.10", "1.4.0"));
        assert!(!newer("1.4.0-rc.1", "dev"));
        assert!(version("1.3.0-rc.01").is_none());
        assert!(version("1.3.0-rc.").is_none());
        assert!(version("1.3").is_none());
    }

    #[test]
    fn rc_channel_checks_every_minute_and_stable_every_ten() {
        assert_eq!(ReleaseChannel::Rc.check_interval(), Duration::from_secs(60));
        assert_eq!(
            ReleaseChannel::Stable.check_interval(),
            Duration::from_secs(600)
        );
    }

    #[test]
    fn manifest_requires_exact_image_and_bilingual_changes() -> Result<()> {
        let mut manifest: Manifest = serde_json::from_value(serde_json::json!({
            "version": "1.3.0",
            "image": "ghcr.io/arbitern-labs/arbitern:v1.3.0",
            "changes": [{"level": "major", "zh": "在線更新", "en": "Online updates"}],
            "history": [],
            "notes": "在線更新"
        }))?;
        assert!(manifest.validate(ReleaseChannel::Stable).is_ok());
        manifest.release.changes[0].en.clear();
        assert!(manifest.validate(ReleaseChannel::Stable).is_err());
        manifest.release.changes[0].en = "Update".into();
        manifest.release.version = "1.3.0-rc.1".into();
        assert!(manifest.validate(ReleaseChannel::Rc).is_err());
        manifest.image = format!("{IMAGE_REPOSITORY}:v1.3.0-rc.1");
        assert!(manifest.validate(ReleaseChannel::Rc).is_ok());
        assert!(manifest.validate(ReleaseChannel::Stable).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn automatic_update_is_opt_in_and_requires_no_running_cards() -> Result<()> {
        use arb_domain::{
            Hedging, HedgingExecutionSettings, HedgingLeg, HedgingRecord, MarketType,
            StoredHedging, Venue,
        };
        use rust_decimal::Decimal;

        let storage = super::super::test_support::control_state();
        let store = storage.as_ref();
        let (root, update) = update_fixture()?;
        assert!(!update.view().await?.auto_update);
        update.maybe_auto_request("1.3.0", store).await?;
        assert!(!update.pending());

        update.set_auto_update(true)?;
        let leg = HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "example".into(),
        };
        store
            .insert_hedging(HedgingRecord {
                state: StoredHedging {
                    hedging: Hedging {
                        id: "running-card".into(),
                        long: leg.clone(),
                        short: leg,
                        scale: Decimal::ONE,
                        quantity: Decimal::ZERO,
                        status: HedgingStatus::Running,
                        strategy: String::new(),
                        params: Vec::new(),
                        position_ladder: None,
                        created_at_ns: 0,
                    },
                    display_name: String::new(),
                    keyword: String::new(),
                    written_notional: None,
                },
                execution: HedgingExecutionSettings::default(),
            })
            .await?;
        update.maybe_auto_request("1.3.0", store).await?;
        assert!(!update.pending());
        assert!(!update.receipt_path().exists());

        store.delete_hedging("running-card").await?;
        update.maybe_auto_request("1.3.0", store).await?;
        assert_eq!(fs::read_to_string(update.request_path())?, "1.3.0\n");
        let receipt: ResumeReceipt =
            read_json(&update.receipt_path())?.context("missing receipt")?;
        assert!(receipt.cards.is_empty());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn automatic_update_setting_and_failed_versions_survive_restart() -> Result<()> {
        let storage = super::super::test_support::control_state();
        let store = storage.as_ref();
        let (root, update) = update_fixture()?;
        update.set_auto_update(true)?;
        update.maybe_auto_request("1.3.0", store).await?;
        assert!(update.pending());
        write_atomic(
            &update.update_dir.join("status.json"),
            br#"{"phase":"rolling_back","version":"1.3.0"}"#,
        )?;
        let update = SelfUpdate::new(
            &update.control_dir,
            update.update_dir.clone(),
            "1.2.0".into(),
            MANIFEST_URL.into(),
            ReleaseChannel::Stable,
        )
        .context("enabled update")?;
        assert!(update.view().await?.auto_update);
        update.resume(store, None).await?;
        update.maybe_auto_request("1.4.0", store).await?;
        assert_eq!(fs::read_to_string(update.request_path())?, "1.3.0\n");
        write_atomic(
            &update.update_dir.join("status.json"),
            br#"{"phase":"failed","version":"1.2.0"}"#,
        )?;
        fs::remove_file(update.request_path())?;
        update.maybe_auto_request("1.3.0", store).await?;
        assert!(!update.pending());
        assert!(update.settings()?.failed_versions.contains("1.3.0"));
        update.set_auto_update(false)?;
        update.set_auto_update(true)?;
        update.maybe_auto_request("1.3.0", store).await?;
        assert!(!update.pending());
        update.maybe_auto_request("1.4.0", store).await?;
        assert_eq!(fs::read_to_string(update.request_path())?, "1.4.0\n");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    fn update_fixture() -> Result<(PathBuf, SelfUpdate)> {
        let root = env::temp_dir().join(random_resource_id()?);
        let control = root.join("control");
        let handoff = root.join("update");
        fs::create_dir_all(&control)?;
        fs::create_dir(&handoff)?;
        let update = SelfUpdate::new(
            &control,
            handoff,
            "1.2.0".into(),
            MANIFEST_URL.into(),
            ReleaseChannel::Stable,
        )
        .context("enabled update")?;
        Ok((root, update))
    }

    #[tokio::test]
    async fn request_and_receipt_use_the_host_protocol() -> Result<()> {
        let (root, update) = update_fixture()?;
        let control = &update.control_dir;
        assert!(
            SelfUpdate::new(
                control,
                PathBuf::new(),
                "1.2.0".into(),
                MANIFEST_URL.into(),
                ReleaseChannel::Stable
            )
            .is_none()
        );
        assert!(!update.pending());
        assert!(update.write_request("1.3.0/invalid").is_err());
        assert!(update.write_request("1.3.0-rc.1").is_err());
        update.write_request("1.3.0")?;
        assert!(update.pending());
        assert_eq!(fs::read_to_string(update.request_path())?, "1.3.0\n");

        let storage = super::super::test_support::control_state();
        let receipt = ResumeReceipt::capture(storage.as_ref()).await?;
        assert!(receipt.cards.is_empty());
        write_atomic(&update.receipt_path(), &serde_json::to_vec(&receipt)?)?;
        assert!(update.receipt_path().exists());
        update.resume(storage.as_ref(), None).await?;
        assert!(!update.receipt_path().exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
