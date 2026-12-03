//! 驗證 ZIP 與內置插件的檔案、清單及 TypeScript 模塊，輸出獨立的套件快照。
//! 插件身份、持久化和執行旗標由呼叫方管理。

use anyhow::{Context, Result, bail, ensure};
use arb_ports::plugins::PluginPermissions;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
};
use tree_sitter::{Node, Parser};

pub(super) const MAX_ARCHIVE: u64 = 10 * 1024 * 1024;
const MAX_UNPACKED: u64 = 50 * 1024 * 1024;
const MAX_ENTRIES: usize = 1_000;
const MAX_MANIFEST: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Manifest {
    pub id: String,
    pub version: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub permissions: PluginPermissions,
    #[serde(default)]
    pub settings_schema: BTreeMap<String, Setting>,
    #[serde(default)]
    pub defaults: Map<String, Value>,
    pub panel: Option<Panel>,
    pub network_url_setting: Option<String>,
    pub channel_permissions_setting: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Setting {
    #[serde(rename = "type")]
    kind: SettingType,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub required: bool,
}

impl Setting {
    pub fn secret(&self) -> bool {
        self.secret
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum SettingType {
    String,
    Number,
    Boolean,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Panel {
    pub entry: String,
    #[serde(default)]
    pub operations: BTreeSet<String>,
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(super) fn valid_path(path: &Path) -> bool {
    path.to_str().is_some_and(|name| {
        !name.is_empty()
            && name.len() <= 512
            && name
                .split('/')
                .all(|part| part != "." && part != ".." && key(part, 128))
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    })
}

fn key(name: &str, max: usize) -> bool {
    !name.is_empty()
        && name.len() <= max
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn valid_network(address: &str) -> bool {
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    port.parse::<u16>().is_ok_and(|port| port > 0)
        && url::Host::parse(host).is_ok_and(|parsed| parsed.to_string() == host)
        && host.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':' | b'[' | b']')
        })
}

pub(super) fn read_manifest(root: &Path) -> Result<Manifest> {
    let file = File::open(root.join("plugin.json"))?;
    ensure!(
        file.metadata()?.len() <= MAX_MANIFEST,
        "plugin manifest too large"
    );
    let manifest: Manifest = serde_json::from_reader(file)?;
    ensure!(valid_id(&manifest.id), "invalid plugin ID");
    let (version, suffix) = manifest
        .version
        .split_once('-')
        .map_or((manifest.version.as_str(), None), |(version, suffix)| {
            (version, Some(suffix))
        });
    ensure!(
        manifest.version.len() <= 64
            && suffix.is_none_or(|suffix| key(suffix, 64) && !suffix.contains('_'))
            && version.split('.').count() == 3
            && version
                .split('.')
                .all(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())),
        "invalid version"
    );
    ensure!(
        !manifest.title.trim().is_empty()
            && manifest.title.chars().count() <= 80
            && manifest.description.len() <= 1_024,
        "invalid plugin title or description"
    );
    ensure!(
        manifest.permissions.net.len() <= 32
            && manifest
                .permissions
                .net
                .iter()
                .all(|net| valid_network(net))
            && manifest.permissions.core.grants.is_valid(),
        "invalid plugin permissions"
    );
    ensure!(
        manifest.settings_schema.len() <= 32
            && manifest.settings_schema.iter().all(|(name, field)| {
                key(name, 64) && (!field.secret || matches!(field.kind, SettingType::String))
            }),
        "invalid settings schema"
    );
    if let Some(name) = &manifest.network_url_setting {
        ensure!(
            manifest
                .settings_schema
                .get(name)
                .is_some_and(|setting| matches!(setting.kind, SettingType::String)),
            "network URL setting must be a declared string"
        );
    }
    if let Some(name) = &manifest.channel_permissions_setting {
        ensure!(
            manifest
                .settings_schema
                .get(name)
                .is_some_and(Setting::secret),
            "channel permissions setting must be a declared secret string"
        );
    }
    manifest.validate_settings(&manifest.defaults)?;
    manifest.requested_permissions(&manifest.defaults)?;
    ensure!(
        !manifest
            .defaults
            .keys()
            .any(|name| manifest.settings_schema[name].secret),
        "secret defaults are disallowed"
    );
    ensure!(root.join("main.ts").is_file(), "main.ts is required");
    if let Some(panel) = &manifest.panel {
        let entry = Path::new(&panel.entry);
        ensure!(
            valid_path(entry)
                && entry
                    .extension()
                    .is_some_and(|extension| extension == "html")
                && root.join("panel").join(entry).is_file(),
            "invalid panel entry"
        );
        ensure!(
            panel.operations.len() <= 32 && panel.operations.iter().all(|op| key(op, 64)),
            "invalid panel operations"
        );
    }
    Ok(manifest)
}

impl Manifest {
    pub fn requested_permissions(
        &self,
        settings: &Map<String, Value>,
    ) -> Result<PluginPermissions> {
        let mut requested = self.permissions.clone();
        if let Some(value) = self
            .network_url_setting
            .as_ref()
            .and_then(|key| settings.get(key))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            requested.net.insert(network_address(value)?);
        }
        if let Some(value) = self
            .channel_permissions_setting
            .as_ref()
            .and_then(|key| settings.get(key))
            .and_then(Value::as_str)
        {
            let channels: Vec<ChannelPermissions> = serde_json::from_str(value)
                .map_err(|_| anyhow::anyhow!("invalid channel settings"))?;
            ensure!(channels.len() <= 16, "too many notification channels");
            let self_check = channels.iter().any(|channel| channel.self_checks);
            for channel in channels {
                requested.net.insert(network_address(&channel.url)?);
                requested.core.grants.card_ids.extend(channel.cards);
                requested.core.grants.symbol_keys.extend(channel.symbols);
            }
            let grants = &requested.core.grants;
            ensure!(
                requested.net.len() <= 32
                    && grants.is_valid()
                    && grants.card_ids.len() + grants.symbol_keys.len() + usize::from(self_check)
                        <= 128,
                "channel permissions exceed quota"
            );
        }
        Ok(requested)
    }

    pub(super) fn configured(&self, settings: &Map<String, Value>) -> bool {
        self.settings_schema.iter().all(|(name, field)| {
            !field.required
                || settings
                    .get(name)
                    .is_some_and(|value| value.as_str().is_none_or(|text| !text.trim().is_empty()))
        })
    }

    pub(super) fn validate_settings(&self, settings: &Map<String, Value>) -> Result<()> {
        ensure!(
            serde_json::to_vec(settings)?.len() <= 16 * 1024,
            "plugin settings too large"
        );
        for (name, value) in settings {
            let field = self
                .settings_schema
                .get(name)
                .context("unknown plugin setting")?;
            let valid = match field.kind {
                SettingType::String => value.as_str().is_some_and(|text| text.len() <= 4096),
                SettingType::Number => value.is_number(),
                SettingType::Boolean => value.is_boolean(),
            };
            ensure!(valid, "invalid plugin setting type");
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct ChannelPermissions {
    url: String,
    cards: BTreeSet<String>,
    symbols: BTreeSet<String>,
    #[serde(default, rename = "selfChecks")]
    self_checks: bool,
}

fn network_address(value: &str) -> Result<String> {
    let url = url::Url::parse(value).map_err(|_| anyhow::anyhow!("invalid network URL setting"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none(),
        "network URL setting requires HTTP(S) without credentials"
    );
    let host = url.host().context("missing network URL host")?;
    let port = url
        .port_or_known_default()
        .context("missing network URL port")?;
    let address = format!("{host}:{port}");
    ensure!(valid_network(&address), "invalid network URL address");
    Ok(address)
}

pub(super) enum Source {
    Archive(PathBuf),
    Bundled(PathBuf),
}

impl Source {
    pub(super) fn extract(self, target: &Path) -> Result<Manifest> {
        fs::create_dir(target)?;
        let files = match self {
            Self::Archive(bytes) => extract_zip(bytes, target)?,
            Self::Bundled(path) => copy_bundled(&path, target)?,
        };
        let manifest = read_manifest(target)?;
        validate_modules(target, &files)?;
        Ok(manifest)
    }
}

#[derive(Default)]
struct Inventory {
    paths: BTreeSet<PathBuf>,
    files: Vec<PathBuf>,
    bytes: u64,
}

impl Inventory {
    fn add(&mut self, path: &Path) -> Result<()> {
        ensure!(valid_path(path), "invalid package path");
        ensure!(
            self.paths.len() < MAX_ENTRIES && self.paths.insert(path.to_owned()),
            "too many or duplicate package entries"
        );
        Ok(())
    }

    fn copy(&mut self, path: PathBuf, target: &Path, content: impl Read) -> Result<()> {
        let dest = target.join(&path);
        fs::create_dir_all(dest.parent().context("missing parent directory")?)?;
        let mut file = File::options().create_new(true).write(true).open(dest)?;
        let remaining = MAX_UNPACKED - self.bytes;
        let size = io::copy(&mut content.take(remaining + 1), &mut file)?;
        ensure!(size <= remaining, "unpacked plugin exceeds 50 MiB");
        self.bytes += size;
        self.files.push(path);
        Ok(())
    }
}

fn extract_zip(file: PathBuf, target: &Path) -> Result<Vec<PathBuf>> {
    let mut central = File::open(&file)?;
    ensure!(
        central.metadata()?.len() <= MAX_ARCHIVE,
        "archive exceeds 10 MiB"
    );
    let mut archive = zip::ZipArchive::new(File::open(file)?)?;
    central.seek(SeekFrom::Start(archive.central_directory_start()))?;
    let mut records = 0;
    let mut signature = [0; 4];
    while central.read_exact(&mut signature).is_ok() && &signature == b"PK\x01\x02" {
        let mut header = [0; 42];
        central.read_exact(&mut header)?;
        let (lengths, _) = header[24..30].as_chunks::<2>();
        let variable_length = lengths
            .iter()
            .map(|length| i64::from(u16::from_le_bytes(*length)))
            .sum();
        central.seek(SeekFrom::Current(variable_length))?;
        records += 1;
        ensure!(records <= MAX_ENTRIES, "archive has too many entries");
    }
    // The archive library collapses entries with identical names in its index.
    ensure!(records == archive.len(), "duplicate ZIP entries");
    let mut inventory = Inventory::default();
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let raw = std::str::from_utf8(entry.name_raw())?;
        let name = raw.strip_suffix('/').unwrap_or(raw);
        let path = PathBuf::from(name);
        inventory.add(&path)?;
        let expected = if entry.is_dir() { 0o040_000 } else { 0o100_000 };
        ensure!(
            entry
                .unix_mode()
                .is_none_or(|mode| matches!(mode & 0o170_000, 0) || mode & 0o170_000 == expected),
            "ZIP entries must be regular files or directories"
        );
        if entry.is_dir() {
            fs::create_dir_all(target.join(path))?;
        } else {
            ensure!(
                entry.size() <= MAX_UNPACKED - inventory.bytes,
                "unpacked plugin exceeds 50 MiB"
            );
            inventory.copy(path, target, entry)?;
        }
    }
    Ok(inventory.files)
}

fn copy_bundled(source: &Path, target: &Path) -> Result<Vec<PathBuf>> {
    ensure!(
        source.symlink_metadata()?.file_type().is_dir(),
        "invalid bundled plugin directory"
    );
    let mut inventory = Inventory::default();
    let mut directories = vec![PathBuf::new()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(source.join(directory))? {
            let entry = entry?;
            let full = entry.path();
            let path = full.strip_prefix(source)?.to_owned();
            inventory.add(&path)?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(path);
            } else {
                ensure!(
                    kind.is_file(),
                    "bundled entries must be regular files or directories"
                );
                inventory.copy(path, target, File::open(full)?)?;
            }
        }
    }
    Ok(inventory.files)
}

fn validate_modules(root: &Path, files: &[PathBuf]) -> Result<()> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())?;
    let mut source_bytes = 0;
    for path in files.iter().filter(|path| !path.starts_with("panel")) {
        if path == Path::new("plugin.json") {
            continue;
        }
        ensure!(typescript(path), "runtime package files must be TypeScript");
        let path_on_disk = root.join(path);
        let size = path_on_disk.metadata()?.len();
        source_bytes += size;
        ensure!(
            size <= 512 * 1024 && source_bytes <= 4 * 1024 * 1024,
            "TypeScript source budget exceeded"
        );
        let source = fs::read_to_string(path_on_disk)?;
        let parsed = parser
            .parse(&source, None)
            .context("cannot parse TypeScript")?;
        ensure!(
            !parsed.root_node().has_error(),
            "invalid TypeScript module syntax"
        );
        let mut cursor = parsed.walk();
        loop {
            validate_node(cursor.node(), &source, path, root)?;
            if cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break;
                }
            }
            if cursor.depth() == 0 {
                break;
            }
        }
    }
    Ok(())
}

fn typescript(path: &Path) -> bool {
    matches!(path.extension().and_then(|ext| ext.to_str()), Some("ts"))
}

fn validate_node(node: Node<'_>, source: &str, path: &Path, root: &Path) -> Result<()> {
    match node.kind() {
        "comment" => {
            let comment = &source[node.byte_range()];
            ensure!(
                !comment.starts_with("///")
                    && ![
                        "deno-types",
                        "ts-types",
                        "jsxImportSource",
                        "sourceMappingURL"
                    ]
                    .iter()
                    .any(|directive| comment.contains(directive)),
                "module loading directives are disallowed"
            );
        }
        "import"
            if node
                .parent()
                .is_some_and(|parent| parent.kind() == "call_expression") =>
        {
            bail!("dynamic module imports are disallowed")
        }
        "import_require_clause" | "import_alias" => {
            bail!("TypeScript import aliases are disallowed")
        }
        "import_statement" | "export_statement" => {
            if let Some(specifier) = node.child_by_field_name("source") {
                validate_specifier(&source[specifier.byte_range()], path, root)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_specifier(specifier: &str, path: &Path, root: &Path) -> Result<()> {
    let specifier = specifier
        .get(1..specifier.len().saturating_sub(1))
        .context("invalid module specifier")?;
    if specifier == "arbitern:plugin" {
        return Ok(());
    }
    ensure!(
        specifier.starts_with("./") || specifier.starts_with("../"),
        "only relative imports and arbitern:plugin are allowed"
    );
    let mut target = path.parent().context("invalid module path")?.to_owned();
    for part in specifier.split('/') {
        match part {
            "." => {}
            ".." => ensure!(target.pop(), "module import escapes the package"),
            _ => {
                ensure!(key(part, 128), "invalid module path");
                target.push(part);
            }
        }
    }
    ensure!(
        !target.starts_with("panel") && typescript(&target) && root.join(target).is_file(),
        "imported module is unavailable"
    );
    Ok(())
}
