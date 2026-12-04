//! 控制台 TOTP、短期会话、CSRF 与独立模式首次绑定。
//!
//! 独立模式要求先验证初始化码，并按连接来源限制验证失败。TOTP 密钥加密保存，
//! 会话和 CSRF 只保存摘要。认证状态不参与交易运行时。

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use anyhow::{Context, Result, anyhow, bail};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hmac::{Hmac, Mac, digest::CtOutput};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, OpenOptions},
    io::Write,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

const AUTH_SCHEMA_VERSION: u32 = 2;
const LEGACY_AUTH_SCHEMA_VERSION: u32 = 1;
const KEY_BYTES: usize = 32;
const SESSION_BYTES: usize = 32;
const TOTP_SECRET_BYTES: usize = 20;
const SESSION_TTL_SECONDS: u64 = 12 * 60 * 60;
const TOTP_STEP_SECONDS: u64 = 30;
const SETUP_CODE_FILE: &str = "setup-code.txt";
const SETUP_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
pub(crate) const SESSION_ACTOR: &str = "cloudflare-access";

#[derive(Debug, Clone)]
pub(crate) struct LoginSession {
    pub(crate) session_token: String,
    pub(crate) csrf_token: String,
}

#[derive(Debug, Clone)]
pub(crate) struct AuthenticatedSession {
    pub(crate) actor: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthFailure {
    SetupRequired,
    AlreadyInitialized,
    InvalidTotpCode,
    InvalidSession,
    InvalidCsrf,
    NoPendingTotp,
    InvalidSetupCode,
    TooManyAttempts,
    TotpRequired,
    Storage,
}

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AuthFile {
    schema_version: u32,
    totp_secret: Option<EncryptedSecret>,
    sessions: Vec<SessionRecord>,
    pending_totp: Option<EncryptedSecret>,
    #[serde(skip)]
    throttle: VerificationThrottle,
    #[serde(skip)]
    last_totp_counter: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyAuthFile {
    schema_version: u32,
    #[allow(dead_code)]
    setup_token_hash: Option<String>,
    user: Option<LegacyUserRecord>,
    #[allow(dead_code)]
    sessions: Vec<SessionRecord>,
    #[allow(dead_code)]
    pending_totp: Option<EncryptedSecret>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyUserRecord {
    #[allow(dead_code)]
    username: String,
    #[allow(dead_code)]
    password_salt: String,
    #[allow(dead_code)]
    password_hash: String,
    totp_secret: Option<EncryptedSecret>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionRecord {
    token_hash: String,
    csrf_hash: String,
    expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EncryptedSecret {
    nonce: String,
    ciphertext: String,
}

#[derive(Clone)]
pub(crate) struct AuthService {
    path: Arc<PathBuf>,
    key: Arc<[u8; KEY_BYTES]>,
    state: Arc<Mutex<AuthFile>>,
    standalone: bool,
    setup_code_path: PathBuf,
}

impl AuthService {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn load(directory: &Path) -> Result<Self> {
        Self::load_for_mode(directory, false)
    }

    pub(crate) fn load_for_mode(directory: &Path, standalone: bool) -> Result<Self> {
        fs::create_dir_all(directory)
            .with_context(|| format!("failed to create auth directory {}", directory.display()))?;
        let path = directory.join("auth.json");
        let auth_missing = !path.exists();
        let setup_code_path = directory.join(SETUP_CODE_FILE);
        let key = load_or_create_key(directory)?;
        let (state, must_persist) = load_auth_file(&path)?;
        if standalone {
            if state.totp_secret.is_some() {
                remove_if_present(&setup_code_path)?;
            } else if auth_missing || !setup_code_path.exists() {
                replace_private_file(&setup_code_path, generate_setup_code()?.as_bytes())?;
            }
        }
        if must_persist {
            write_json(&path, &state)?;
        }
        remove_if_present(&directory.join("setup-token.txt"))?;
        Ok(Self {
            path: Arc::new(path),
            key: Arc::new(key),
            state: Arc::new(Mutex::new(state)),
            standalone,
            setup_code_path,
        })
    }

    #[cfg(test)]
    pub(crate) async fn confirm_totp_setup(
        &self,
        code: &str,
    ) -> std::result::Result<LoginSession, AuthFailure> {
        self.confirm_totp_enrollment(code, None, IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
            .await?
            .ok_or(AuthFailure::TotpRequired)
    }

    fn verify_setup_code(
        &self,
        code: Option<&str>,
        throttle: &mut VerificationThrottle,
        peer: IpAddr,
        now: Instant,
    ) -> std::result::Result<(), AuthFailure> {
        let expected =
            fs::read_to_string(&self.setup_code_path).map_err(|_| AuthFailure::Storage)?;
        let provided = code
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase()
            .replace([' ', '-'], "");
        let expected = expected.trim().replace('-', "");
        let digest = |code: &str| CtOutput::<Sha256>::new(Sha256::digest(code.as_bytes()));
        if expected.len() == 8 && digest(&expected) == digest(&provided) {
            return Ok(());
        }
        throttle.failed(peer, now);
        Err(AuthFailure::InvalidSetupCode)
    }
}

impl AuthService {
    pub(crate) fn standalone(&self) -> bool {
        self.standalone
    }

    pub(crate) async fn totp_enabled(&self) -> bool {
        self.state.lock().await.totp_secret.is_some()
    }

    #[cfg(test)]
    pub(crate) async fn begin_totp_setup(
        &self,
    ) -> std::result::Result<(String, String), AuthFailure> {
        self.begin_totp_enrollment(None, std::net::Ipv4Addr::LOCALHOST.into())
            .await
    }

    pub(crate) async fn begin_totp_enrollment(
        &self,
        setup_code: Option<&str>,
        peer: IpAddr,
    ) -> std::result::Result<(String, String), AuthFailure> {
        let mut state = self.state.lock().await;
        if state.totp_secret.is_some() {
            return Err(AuthFailure::AlreadyInitialized);
        }
        if self.standalone {
            let now = Instant::now();
            state.throttle.check(peer, now)?;
            self.verify_setup_code(setup_code, &mut state.throttle, peer, now)?;
        }
        let secret = generate_secret();
        let secret_text = base32_encode(&secret);
        let encrypted =
            encrypt_secret(&self.key, &secret).map_err(|_| AuthFailure::NoPendingTotp)?;
        let previous = state.pending_totp.replace(encrypted);
        if persist_locked(&self.path, &state).is_err() {
            state.pending_totp = previous;
            return Err(AuthFailure::Storage);
        }
        if self.standalone {
            state.throttle.succeeded(peer);
        }
        let uri = format!(
            "otpauth://totp/arbitern:operator?secret={secret_text}&issuer=arbitern&algorithm=SHA1&digits=6&period=30"
        );
        Ok((secret_text, uri))
    }

    pub(crate) async fn confirm_totp_enrollment(
        &self,
        code: &str,
        setup_code: Option<&str>,
        peer: IpAddr,
    ) -> std::result::Result<Option<LoginSession>, AuthFailure> {
        let mut state = self.state.lock().await;
        if state.totp_secret.is_some() {
            return Err(AuthFailure::AlreadyInitialized);
        }
        let now = Instant::now();
        if self.standalone {
            state.throttle.check(peer, now)?;
            self.verify_setup_code(setup_code, &mut state.throttle, peer, now)?;
        }
        let pending = state
            .pending_totp
            .clone()
            .ok_or(AuthFailure::NoPendingTotp)?;
        let secret = decrypt_secret(&self.key, &pending).map_err(|_| AuthFailure::Storage)?;
        let Some(counter) = verify_totp(&secret, code, None) else {
            if self.standalone {
                state.throttle.failed(peer, now);
            }
            return Err(AuthFailure::InvalidTotpCode);
        };
        let session = (!self.standalone).then(new_session);
        let bound = AuthFile {
            schema_version: AUTH_SCHEMA_VERSION,
            totp_secret: Some(pending),
            sessions: session.iter().map(session_record).collect(),
            last_totp_counter: self.standalone.then_some(counter),
            ..AuthFile::default()
        };
        persist_locked(&self.path, &bound).map_err(|_| AuthFailure::Storage)?;
        // 保留全局失败窗口和其他来源的锁定；绑定成功只清除当前来源的失败次数。
        state.throttle.succeeded(peer);
        let throttle = std::mem::take(&mut state.throttle);
        *state = AuthFile { throttle, ..bound };
        if self.standalone
            && let Err(error) = remove_if_present(&self.setup_code_path)
        {
            tracing::warn!(%error, "failed to remove consumed setup code file");
        }
        Ok(session)
    }

    pub(crate) async fn login(
        &self,
        code: &str,
        peer: IpAddr,
    ) -> std::result::Result<LoginSession, AuthFailure> {
        let mut state = self.state.lock().await;
        let encrypted = state
            .totp_secret
            .as_ref()
            .ok_or(AuthFailure::SetupRequired)?;
        let now = Instant::now();
        if self.standalone {
            state.throttle.check(peer, now)?;
        }
        let secret = decrypt_secret(&self.key, encrypted).map_err(|_| AuthFailure::Storage)?;
        let Some(counter) = verify_totp(&secret, code, state.last_totp_counter) else {
            if self.standalone {
                state.throttle.failed(peer, now);
            }
            return Err(AuthFailure::InvalidTotpCode);
        };
        let session = new_session();
        state
            .sessions
            .retain(|item| item.expires_at > now_seconds());
        state.sessions.push(session_record(&session));
        if persist_locked(&self.path, &state).is_err() {
            state.sessions.pop();
            return Err(AuthFailure::Storage);
        }
        if self.standalone {
            state.last_totp_counter = Some(counter);
            state.throttle.succeeded(peer);
        }
        Ok(session)
    }

    pub(crate) async fn logout(&self, token: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        let token_hash = hash_token(token);
        state.sessions.retain(|item| item.token_hash != token_hash);
        persist_locked(&self.path, &state)
    }

    pub(crate) async fn disable_totp(&self) -> std::result::Result<bool, AuthFailure> {
        if self.standalone {
            return Err(AuthFailure::TotpRequired);
        }
        let mut state = self.state.lock().await;
        if state.totp_secret.is_none() {
            return Ok(false);
        }
        state.totp_secret = None;
        state.pending_totp = None;
        state.sessions.clear();
        persist_locked(&self.path, &state).map_err(|_| AuthFailure::Storage)?;
        Ok(true)
    }

    pub(crate) async fn authenticate(
        &self,
        token: &str,
        csrf: Option<&str>,
        method: &str,
    ) -> std::result::Result<AuthenticatedSession, AuthFailure> {
        let state = self.state.lock().await;
        if state.totp_secret.is_none() {
            return Err(AuthFailure::SetupRequired);
        }
        let Some(session) = state
            .sessions
            .iter()
            .find(|item| item.expires_at > now_seconds() && token_matches(&item.token_hash, token))
        else {
            return Err(AuthFailure::InvalidSession);
        };
        if matches!(method, "POST" | "PUT" | "PATCH" | "DELETE")
            && csrf.is_none_or(|value| !token_matches(&session.csrf_hash, value))
        {
            return Err(AuthFailure::InvalidCsrf);
        }
        Ok(AuthenticatedSession {
            actor: if self.standalone {
                "operator"
            } else {
                SESSION_ACTOR
            },
        })
    }
}

#[derive(Debug, Default)]
struct VerificationThrottle {
    clients: HashMap<IpAddr, ClientFailures>,
    recent_failures: VecDeque<Instant>,
    global_locked_until: Option<Instant>,
}

#[derive(Debug, Default)]
struct ClientFailures {
    count: u32,
    locked_until: Option<Instant>,
}

impl VerificationThrottle {
    fn check(&self, peer: IpAddr, now: Instant) -> std::result::Result<(), AuthFailure> {
        let locked = |until: Option<Instant>| until.is_some_and(|until| until > now);
        if locked(self.global_locked_until)
            || self
                .clients
                .get(&peer)
                .is_some_and(|entry| locked(entry.locked_until))
        {
            return Err(AuthFailure::TooManyAttempts);
        }
        Ok(())
    }

    fn failed(&mut self, peer: IpAddr, now: Instant) {
        if self.clients.len() >= 10_000 && !self.clients.contains_key(&peer) {
            self.clients
                .retain(|_, entry| entry.locked_until.is_some_and(|until| until > now));
        }
        let entry = self.clients.entry(peer).or_default();
        entry.count = entry.count.saturating_add(1);
        if entry.count >= 5 {
            let seconds = (60 << (entry.count - 5).min(6)).min(3_600);
            entry.locked_until = Some(now + Duration::from_secs(seconds));
        }

        self.recent_failures
            .retain(|at| now.duration_since(*at) < Duration::from_secs(600));
        self.recent_failures.push_back(now);
        if self.recent_failures.len() >= 30 {
            self.global_locked_until = Some(now + Duration::from_secs(300));
            self.recent_failures.clear();
        }
    }

    fn succeeded(&mut self, peer: IpAddr) {
        self.clients.remove(&peer);
    }
}

fn load_auth_file(path: &Path) -> Result<(AuthFile, bool)> {
    if !path.exists() {
        return Ok((
            AuthFile {
                schema_version: AUTH_SCHEMA_VERSION,
                ..AuthFile::default()
            },
            true,
        ));
    }
    let bytes = fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let schema_version = serde_json::from_slice::<serde_json::Value>(&bytes)
        .with_context(|| format!("invalid auth state {}", path.display()))?
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| anyhow!("auth state {} has no schema version", path.display()))?;
    match u32::try_from(schema_version)? {
        AUTH_SCHEMA_VERSION => Ok((
            serde_json::from_slice::<AuthFile>(&bytes)
                .with_context(|| format!("invalid auth state {}", path.display()))?,
            false,
        )),
        LEGACY_AUTH_SCHEMA_VERSION => {
            let legacy = serde_json::from_slice::<LegacyAuthFile>(&bytes)
                .with_context(|| format!("invalid legacy auth state {}", path.display()))?;
            debug_assert_eq!(legacy.schema_version, LEGACY_AUTH_SCHEMA_VERSION);
            Ok((
                AuthFile {
                    schema_version: AUTH_SCHEMA_VERSION,
                    totp_secret: legacy.user.and_then(|user| user.totp_secret),
                    sessions: Vec::new(),
                    ..AuthFile::default()
                },
                true,
            ))
        }
        version => bail!("unsupported auth state schema version {version}"),
    }
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("failed to remove {}", path.display())),
    }
}

fn new_session() -> LoginSession {
    LoginSession {
        session_token: generate_token().expect("secure randomness is available"),
        csrf_token: generate_token().expect("secure randomness is available"),
    }
}

fn session_record(session: &LoginSession) -> SessionRecord {
    SessionRecord {
        token_hash: hash_token(&session.session_token),
        csrf_hash: hash_token(&session.csrf_token),
        expires_at: now_seconds().saturating_add(SESSION_TTL_SECONDS),
    }
}

fn generate_token() -> Result<String> {
    let mut bytes = [0_u8; SESSION_BYTES];
    getrandom::fill(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn hash_token(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

fn token_matches(expected_hash: &str, value: &str) -> bool {
    hash_token(value) == expected_hash
}

fn generate_secret() -> [u8; TOTP_SECRET_BYTES] {
    let mut secret = [0_u8; TOTP_SECRET_BYTES];
    getrandom::fill(&mut secret).expect("secure randomness is available");
    secret
}

fn base32_encode(value: &[u8]) -> String {
    base32::encode(base32::Alphabet::Rfc4648 { padding: false }, value)
}

fn generate_setup_code() -> Result<String> {
    let mut bytes = [0_u8; 5];
    getrandom::fill(&mut bytes)?;
    let entropy = u64::from_be_bytes([0, 0, 0, bytes[0], bytes[1], bytes[2], bytes[3], bytes[4]]);
    let mut code = String::with_capacity(9);
    for index in (0..8).rev() {
        code.push(char::from(
            SETUP_ALPHABET[((entropy >> (index * 5)) & 31) as usize],
        ));
        if index == 4 {
            code.push('-');
        }
    }
    Ok(code)
}

fn verify_totp(secret: &[u8], code: &str, last_counter: Option<u64>) -> Option<u64> {
    if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let code = code.parse::<u32>().ok()?;
    let current = now_seconds() / TOTP_STEP_SECONDS;
    [current.saturating_sub(1), current, current + 1]
        .into_iter()
        .find(|counter| {
            last_counter.is_none_or(|last| *counter > last) && totp_code(secret, *counter) == code
        })
}

fn totp_code(secret: &[u8], counter: u64) -> u32 {
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let index = usize::from(digest[19] & 0x0f);
    let value = (u32::from(digest[index]) & 0x7f) << 24
        | u32::from(digest[index + 1]) << 16
        | u32::from(digest[index + 2]) << 8
        | u32::from(digest[index + 3]);
    value % 1_000_000
}

#[cfg(test)]
pub(super) fn current_totp_code(secret: &[u8]) -> String {
    format!(
        "{:06}",
        totp_code(secret, now_seconds() / TOTP_STEP_SECONDS)
    )
}

fn encrypt_secret(key: &[u8; KEY_BYTES], value: &[u8]) -> Result<EncryptedSecret> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("invalid auth key"))?;
    let mut nonce = [0_u8; 12];
    getrandom::fill(&mut nonce)?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), value)
        .map_err(|_| anyhow!("failed to encrypt TOTP secret"))?;
    Ok(EncryptedSecret {
        nonce: STANDARD.encode(nonce),
        ciphertext: STANDARD.encode(ciphertext),
    })
}

fn decrypt_secret(key: &[u8; KEY_BYTES], value: &EncryptedSecret) -> Result<Vec<u8>> {
    let nonce = STANDARD.decode(&value.nonce)?;
    let ciphertext = STANDARD.decode(&value.ciphertext)?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("invalid auth key"))?;
    cipher
        .decrypt(Nonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|_| anyhow!("failed to decrypt TOTP secret"))
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn load_or_create_key(directory: &Path) -> Result<[u8; KEY_BYTES]> {
    if let Ok(value) = std::env::var("ARBITERN_AUTH_MASTER_KEY") {
        let bytes = STANDARD.decode(value.trim())?;
        return bytes
            .try_into()
            .map_err(|_| anyhow!("ARBITERN_AUTH_MASTER_KEY must be 32 bytes"));
    }
    let path = directory.join("auth.key");
    if path.exists() {
        let bytes = fs::read(&path)?;
        return bytes
            .try_into()
            .map_err(|_| anyhow!("auth.key must be 32 bytes"));
    }
    let mut key = [0_u8; KEY_BYTES];
    getrandom::fill(&mut key)?;
    write_private_file(&path, &key)?;
    Ok(key)
}

fn persist_locked(path: &Path, state: &AuthFile) -> Result<()> {
    write_json(path, state)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    replace_private_file(path, &serde_json::to_vec_pretty(value)?)
}

fn replace_private_file(path: &Path, payload: &[u8]) -> Result<()> {
    let temporary = path.with_added_extension("tmp");
    write_private_file(&temporary, payload)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_directory() -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("arbitern-auth-{}", generate_token().unwrap()));
        path
    }

    #[tokio::test]
    async fn standalone_auth_rejects_missing_setup_code_and_totp_replay() {
        let directory = test_directory();
        let service = AuthService::load_for_mode(&directory, true).unwrap();
        let peer = std::net::Ipv4Addr::LOCALHOST.into();
        let setup_path = directory.join(SETUP_CODE_FILE);
        let setup_code = fs::read_to_string(&setup_path).unwrap();
        assert_eq!(setup_code.len(), 9);
        assert_eq!(setup_code.as_bytes()[4], b'-');
        assert!(
            setup_code
                .bytes()
                .filter(|byte| *byte != b'-')
                .all(|byte| SETUP_ALPHABET.contains(&byte))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&setup_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(matches!(
            service.begin_totp_enrollment(None, peer).await,
            Err(AuthFailure::InvalidSetupCode)
        ));
        let (secret, _) = service
            .begin_totp_enrollment(Some(&setup_code), peer)
            .await
            .unwrap();
        let secret = base32::decode(base32::Alphabet::Rfc4648 { padding: false }, &secret).unwrap();
        let binding_code = current_totp_code(&secret);
        assert!(matches!(
            service
                .confirm_totp_enrollment(&binding_code, None, peer)
                .await,
            Err(AuthFailure::InvalidSetupCode)
        ));
        assert!(!service.totp_enabled().await);
        assert!(
            service
                .confirm_totp_enrollment(&binding_code, Some(&setup_code), peer)
                .await
                .unwrap()
                .is_none()
        );
        assert!(service.totp_enabled().await);
        assert!(!setup_path.exists());
        assert_eq!(service.disable_totp().await, Err(AuthFailure::TotpRequired));

        assert!(matches!(
            service.login(&binding_code, peer).await,
            Err(AuthFailure::InvalidTotpCode)
        ));
        let counter = service.state.lock().await.last_totp_counter.unwrap();
        let code = format!("{:06}", totp_code(&secret, counter + 1));
        let session = service.login(&code, peer).await.unwrap();
        assert!(matches!(
            service
                .login(&code, std::net::Ipv4Addr::new(127, 0, 0, 2).into())
                .await,
            Err(AuthFailure::InvalidTotpCode)
        ));
        let identity = service
            .authenticate(&session.session_token, Some(&session.csrf_token), "POST")
            .await
            .unwrap();
        assert_eq!(identity.actor, "operator");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn standalone_auth_regenerates_setup_code_when_auth_file_is_missing() {
        let directory = test_directory();
        drop(AuthService::load_for_mode(&directory, true).unwrap());
        let setup_file = directory.join(SETUP_CODE_FILE);
        let first = fs::read_to_string(&setup_file).unwrap();
        drop(AuthService::load_for_mode(&directory, true).unwrap());
        assert_eq!(fs::read_to_string(&setup_file).unwrap(), first);
        fs::remove_file(directory.join("auth.json")).unwrap();
        drop(AuthService::load_for_mode(&directory, true).unwrap());
        assert_ne!(fs::read_to_string(&setup_file).unwrap(), first);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn standalone_auth_throttle_locks_doubles_and_caps() {
        let mut throttle = VerificationThrottle::default();
        let peer = std::net::Ipv4Addr::LOCALHOST.into();
        let mut now = Instant::now();
        for _ in 0..4 {
            throttle.check(peer, now).unwrap();
            throttle.failed(peer, now);
        }
        for seconds in [60, 120, 240, 480, 960, 1_920, 3_600, 3_600] {
            throttle.check(peer, now).unwrap();
            throttle.failed(peer, now);
            now += Duration::from_secs(seconds - 1);
            assert_eq!(throttle.check(peer, now), Err(AuthFailure::TooManyAttempts));
            now += Duration::from_secs(1);
        }
        throttle.succeeded(peer);
        throttle.failed(peer, now);
        assert!(throttle.check(peer, now).is_ok());
    }

    #[test]
    fn standalone_auth_global_pause_applies_to_other_peers() {
        let mut throttle = VerificationThrottle::default();
        let now = Instant::now();
        for suffix in 1..=30 {
            let peer = std::net::Ipv4Addr::new(192, 0, 2, suffix).into();
            throttle.check(peer, now).unwrap();
            throttle.failed(peer, now);
        }
        let other = std::net::Ipv4Addr::LOCALHOST.into();
        assert_eq!(
            throttle.check(other, now + Duration::from_secs(299)),
            Err(AuthFailure::TooManyAttempts)
        );
        assert!(
            throttle
                .check(other, now + Duration::from_secs(300))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn standalone_auth_throttles_setup_and_totp_attempts_together() {
        let directory = test_directory();
        let service = AuthService::load_for_mode(&directory, true).unwrap();
        let peer = std::net::Ipv4Addr::LOCALHOST.into();
        let setup_code = fs::read_to_string(directory.join(SETUP_CODE_FILE)).unwrap();
        service
            .begin_totp_enrollment(Some(&setup_code), peer)
            .await
            .unwrap();
        for _ in 0..4 {
            assert!(matches!(
                service
                    .confirm_totp_enrollment("invalid", Some(&setup_code), peer)
                    .await,
                Err(AuthFailure::InvalidTotpCode)
            ));
        }
        assert!(matches!(
            service.begin_totp_enrollment(None, peer).await,
            Err(AuthFailure::InvalidSetupCode)
        ));
        assert!(matches!(
            service.begin_totp_enrollment(Some(&setup_code), peer).await,
            Err(AuthFailure::TooManyAttempts)
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn totp_setup_login_and_csrf_are_enforced() {
        let directory = test_directory();
        let service = AuthService::load(&directory).unwrap();
        let (secret_text, _) = service.begin_totp_setup().await.unwrap();
        let secret =
            base32::decode(base32::Alphabet::Rfc4648 { padding: false }, &secret_text).unwrap();
        let session = service
            .confirm_totp_setup(&current_totp_code(&secret))
            .await
            .unwrap();
        assert!(service.totp_enabled().await);
        assert!(
            service
                .authenticate(&session.session_token, Some(&session.csrf_token), "POST")
                .await
                .is_ok()
        );
        assert!(matches!(
            service
                .authenticate(&session.session_token, Some("wrong"), "POST")
                .await,
            Err(AuthFailure::InvalidCsrf)
        ));

        let logged_in = service
            .login(
                &current_totp_code(&secret),
                std::net::Ipv4Addr::LOCALHOST.into(),
            )
            .await
            .unwrap();
        assert_ne!(logged_in.session_token, session.session_token);
        assert!(matches!(
            service
                .login("invalid", std::net::Ipv4Addr::LOCALHOST.into())
                .await,
            Err(AuthFailure::InvalidTotpCode)
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    async fn send_auth_request(
        router: &axum::Router,
        request: axum::http::request::Builder,
    ) -> axum::response::Response {
        use tower::ServiceExt as _;

        router
            .clone()
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn standalone_auth_protects_control_router_before_binding() {
        use arb_domain::PairCatalogEntry;
        use arb_engine_core::{MarketStore, PairCatalogStore, TickStore};
        use arb_ports::SubscriptionCoordinator;
        use axum::{
            body::Body,
            http::{Method, Request, StatusCode, header},
        };
        use tower::ServiceExt;

        struct OfflineSubscriptions;

        #[async_trait::async_trait]
        impl SubscriptionCoordinator for OfflineSubscriptions {
            async fn ensure_bbo_many(&self, _: &[PairCatalogEntry]) -> Result<()> {
                unreachable!()
            }

            async fn reconcile_watched_catalog(&self, _: &[PairCatalogEntry]) -> Result<()> {
                unreachable!()
            }

            async fn replace_bbo_lease(&self, _: u64, _: &[PairCatalogEntry]) -> Result<()> {
                unreachable!()
            }
        }

        let directory = test_directory();
        let auth = Arc::new(AuthService::load_for_mode(&directory, true).unwrap());
        let (app, accounts) = crate::test_control_router::build(
            &directory,
            auth,
            Arc::new(PairCatalogStore::new()),
            Arc::new(TickStore::new()),
            Arc::new(MarketStore::new()),
            Arc::new(OfflineSubscriptions),
            crate::test_control_router::RouterFixtureControl {
                reset: Arc::default(),
                access_tokens: crate::test_support::access_token_service(),
                control_state: crate::test_support::control_state(),
                event_stream: None,
                shutdown: tokio_util::sync::CancellationToken::new(),
            },
        );

        for (method, path) in [
            (Method::GET, "/api/v1/bootstrap"),
            (Method::GET, "/api/v1/stream"),
            (Method::GET, "/api/v1/exchange/fills"),
            (Method::GET, "/api/v1/exchange/alerts"),
            (Method::GET, "/api/v1/ui-preferences"),
            (Method::PUT, "/api/v1/ui-preferences"),
            (Method::POST, "/api/v1/auth/logout"),
            (Method::DELETE, "/api/v1/auth/totp"),
            (Method::POST, "/api/v1/accounts"),
        ] {
            assert_eq!(
                send_auth_request(&app, Request::builder().method(method).uri(path))
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED,
                "{path}",
            );
        }
        for path in ["/api/v1/health", "/api/v1/setup/status"] {
            assert_eq!(
                send_auth_request(&app, Request::get(path)).await.status(),
                StatusCode::OK
            );
        }
        let response = app
            .oneshot(
                Request::post("/api/v1/setup")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["code"], "invalid_setup_code");
        accounts.join().await.unwrap();
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn scoped_bearer_and_control_session_are_isolated() {
        use crate::{
            UiPreferences,
            auth_api::{ControlAuthState, require_auth},
            core_bearer::{CoreBearerAuth, require_core_bearer},
        };
        use arb_domain::{AccessTokenScope, AccessTokenView};
        use arb_engine_core::unix_timestamp_ns;
        use axum::{
            Extension, Router,
            body::to_bytes,
            http::{Method, Request, StatusCode, header},
            middleware,
            routing::get,
        };

        const CONTROL: &str = "/api/v1/tokens";
        const MARKETS: &str = "/api/core/v1/markets";
        const CATALOG: &str = "/api/core/v1/catalog";

        let directory = test_directory();
        let auth = Arc::new(AuthService::load(&directory).unwrap());
        let preferences = Arc::new(UiPreferences::load(&directory, false).unwrap());
        let tokens = crate::test_support::access_token_service();
        let issued = tokens
            .issue(
                "test-client".into(),
                [AccessTokenScope::ReadMarkets].into(),
                unix_timestamp_ns().unwrap(),
            )
            .await
            .unwrap();
        let control_route = |auth_required| {
            Router::new()
                .route(
                    CONTROL,
                    get(|| async { StatusCode::NO_CONTENT })
                        .post(|| async { StatusCode::NO_CONTENT }),
                )
                .layer(middleware::from_fn_with_state(
                    ControlAuthState {
                        auth_required,
                        auth: auth.clone(),
                        ui_preferences: preferences.clone(),
                    },
                    require_auth,
                ))
        };
        let core_route = |path, required_scope| {
            Router::new()
                .route(path, get(|Extension(identity): Extension<AccessTokenView>| async move {
                    identity.id
                }))
                .route_layer(middleware::from_fn_with_state(
                    CoreBearerAuth { tokens: tokens.clone(), required_scope },
                    require_core_bearer,
                ))
        };
        let router = control_route(true)
            .merge(core_route(MARKETS, AccessTokenScope::ReadMarkets))
            .merge(core_route(CATALOG, AccessTokenScope::ReadCatalog));
        let auth_off = control_route(false);
        let get_request = |uri| Request::builder().uri(uri);
        let post_control = || Request::builder().method(Method::POST).uri(CONTROL);
        let bearer = format!("Bearer {}", issued.token);
        let with_bearer =
            |request: axum::http::request::Builder| request.header(header::AUTHORIZATION, &bearer);

        for app in [&router, &auth_off] {
            let response = send_auth_request(app, get_request(CONTROL)).await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            for request in [get_request(CONTROL), post_control()] {
                let response = send_auth_request(app, with_bearer(request)).await;
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            }
        }

        let (secret, _) = auth.begin_totp_setup().await.unwrap();
        let secret = base32::decode(base32::Alphabet::Rfc4648 { padding: false }, &secret).unwrap();
        let session = auth
            .confirm_totp_setup(&current_totp_code(&secret))
            .await
            .unwrap();
        let cookie = format!("arbitern_session={}", session.session_token);
        let with_cookie =
            |request: axum::http::request::Builder| request.header(header::COOKIE, &cookie);
        for (request, expected) in [
            (with_bearer(post_control()), StatusCode::UNAUTHORIZED),
            (with_cookie(get_request(CONTROL)), StatusCode::NO_CONTENT),
            (with_cookie(post_control()), StatusCode::UNAUTHORIZED),
            (
                with_cookie(post_control()).header("x-csrf-token", &session.csrf_token),
                StatusCode::NO_CONTENT,
            ),
            (with_cookie(get_request(MARKETS)), StatusCode::UNAUTHORIZED),
            (
                get_request(MARKETS).header(header::AUTHORIZATION, "Bearer arbitern_invalid"),
                StatusCode::UNAUTHORIZED,
            ),
            (with_bearer(get_request(CATALOG)), StatusCode::FORBIDDEN),
        ] {
            assert_eq!(send_auth_request(&router, request).await.status(), expected);
        }

        let response = send_auth_request(&router, with_bearer(get_request(MARKETS))).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 128).await.unwrap();
        assert_eq!(body.as_ref(), issued.item.id.as_bytes());

        tokens.revoke(&issued.item.id).await.unwrap();
        let response = send_auth_request(&router, with_bearer(get_request(MARKETS))).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn totp_can_be_skipped_and_removed() {
        let directory = test_directory();
        let service = AuthService::load(&directory).unwrap();
        assert!(!service.totp_enabled().await);

        let (secret_text, _) = service.begin_totp_setup().await.unwrap();
        let secret =
            base32::decode(base32::Alphabet::Rfc4648 { padding: false }, &secret_text).unwrap();
        let session = service
            .confirm_totp_setup(&current_totp_code(&secret))
            .await
            .unwrap();
        assert!(service.totp_enabled().await);
        assert!(
            service
                .authenticate(&session.session_token, Some(&session.csrf_token), "DELETE")
                .await
                .is_ok()
        );

        assert!(service.disable_totp().await.unwrap());
        assert!(!service.totp_enabled().await);
        assert!(!service.disable_totp().await.unwrap());
        assert!(matches!(
            service
                .authenticate(&session.session_token, Some(&session.csrf_token), "POST")
                .await,
            Err(AuthFailure::SetupRequired)
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_account_state_keeps_only_totp_and_invalidates_sessions() {
        let directory = test_directory();
        fs::create_dir_all(&directory).unwrap();
        let key = load_or_create_key(&directory).unwrap();
        let encrypted = encrypt_secret(&key, b"legacy-totp-secret").unwrap();
        let legacy = serde_json::json!({
            "schema_version": 1,
            "setup_token_hash": "obsolete",
            "user": {
                "username": "operator",
                "password_salt": "obsolete",
                "password_hash": "obsolete",
                "totp_secret": encrypted,
            },
            "sessions": [{
                "token_hash": "obsolete",
                "csrf_hash": "obsolete",
                "expires_at": u64::MAX,
            }],
            "pending_totp": null,
        });
        write_json(&directory.join("auth.json"), &legacy).unwrap();
        write_private_file(&directory.join("setup-token.txt"), b"obsolete").unwrap();

        let service = AuthService::load(&directory).unwrap();
        assert!(service.state.blocking_lock().totp_secret.is_some());
        assert!(service.state.blocking_lock().sessions.is_empty());
        assert!(!directory.join("setup-token.txt").exists());
        let migrated: serde_json::Value =
            serde_json::from_slice(&fs::read(directory.join("auth.json")).unwrap()).unwrap();
        assert_eq!(migrated["schema_version"], AUTH_SCHEMA_VERSION);
        assert!(migrated.get("user").is_none());
        assert!(migrated.get("setup_token_hash").is_none());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn encrypted_totp_secret_round_trips() {
        let key = [7_u8; KEY_BYTES];
        let value = b"totp-secret";
        let encrypted = encrypt_secret(&key, value).unwrap();
        assert_eq!(decrypt_secret(&key, &encrypted).unwrap(), value);
    }
}
