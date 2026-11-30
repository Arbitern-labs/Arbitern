//! Cloudflare Access 后方控制台的可选 TOTP、短期会话和 CSRF 状态。
//!
//! 未绑定 TOTP 时，上游 Cloudflare Access 是唯一访问边界；绑定后，本模块增加第二道验证，
//! TOTP Secret 以 AES-256-GCM 加密，Session 与 CSRF 只保存摘要。交易所凭据、账本、Engine
//! 运行时和 Access JWT 验证都不属于本模块。

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use anyhow::{Context, Result, anyhow, bail};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

const AUTH_SCHEMA_VERSION: u32 = 2;
const LEGACY_AUTH_SCHEMA_VERSION: u32 = 1;
const KEY_BYTES: usize = 32;
const SESSION_BYTES: usize = 32;
const TOTP_SECRET_BYTES: usize = 20;
const SESSION_TTL_SECONDS: u64 = 12 * 60 * 60;
const TOTP_STEP_SECONDS: u64 = 30;
const SESSION_ACTOR: &str = "cloudflare-access";

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AuthFile {
    schema_version: u32,
    totp_secret: Option<EncryptedSecret>,
    sessions: Vec<SessionRecord>,
    pending_totp: Option<EncryptedSecret>,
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
}

#[derive(Debug, Clone)]
pub(crate) struct LoginSession {
    pub(crate) session_token: String,
    pub(crate) csrf_token: String,
}

#[derive(Debug, Clone)]
pub(crate) struct AuthenticatedSession {
    pub(crate) actor: &'static str,
}

impl AuthenticatedSession {
    pub(crate) const fn cloudflare_access() -> Self {
        Self {
            actor: SESSION_ACTOR,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthFailure {
    SetupRequired,
    AlreadyInitialized,
    InvalidTotpCode,
    InvalidSession,
    InvalidCsrf,
    NoPendingTotp,
}

impl AuthFailure {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::SetupRequired => "setup_required",
            Self::AlreadyInitialized => "already_initialized",
            Self::InvalidTotpCode => "invalid_totp_code",
            Self::InvalidSession => "invalid_session",
            Self::InvalidCsrf => "invalid_csrf",
            Self::NoPendingTotp => "no_pending_totp",
        }
    }

    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::SetupRequired => "尚未绑定 TOTP 验证器。",
            Self::AlreadyInitialized => "TOTP 验证器已经完成绑定。",
            Self::InvalidTotpCode => "验证器验证码无效。",
            Self::InvalidSession => "验证会话已失效，请重新验证。",
            Self::InvalidCsrf => "请求安全校验失败，请刷新页面后重试。",
            Self::NoPendingTotp => "没有待确认的 TOTP 绑定。",
        }
    }
}

impl AuthService {
    pub(crate) fn load(directory: &Path) -> Result<Self> {
        fs::create_dir_all(directory)
            .with_context(|| format!("failed to create auth directory {}", directory.display()))?;
        let path = directory.join("auth.json");
        let key = load_or_create_key(directory)?;
        let (state, must_persist) = load_auth_file(&path)?;
        if must_persist {
            write_json(&path, &state)?;
        }
        remove_legacy_setup_token(directory)?;
        Ok(Self {
            path: Arc::new(path),
            key: Arc::new(key),
            state: Arc::new(Mutex::new(state)),
        })
    }

    pub(crate) async fn totp_enabled(&self) -> bool {
        self.state.lock().await.totp_secret.is_some()
    }

    pub(crate) async fn begin_totp_setup(
        &self,
    ) -> std::result::Result<(String, String), AuthFailure> {
        let mut state = self.state.lock().await;
        if state.totp_secret.is_some() {
            return Err(AuthFailure::AlreadyInitialized);
        }
        let secret = generate_secret();
        let secret_text = base32_encode(&secret);
        let encrypted =
            encrypt_secret(&self.key, &secret).map_err(|_| AuthFailure::NoPendingTotp)?;
        state.pending_totp = Some(encrypted);
        persist_locked(&self.path, &state).map_err(|_| AuthFailure::NoPendingTotp)?;
        let uri = format!(
            "otpauth://totp/arbitern:operator?secret={secret_text}&issuer=arbitern&algorithm=SHA1&digits=6&period=30"
        );
        Ok((secret_text, uri))
    }

    pub(crate) async fn confirm_totp_setup(
        &self,
        code: &str,
    ) -> std::result::Result<LoginSession, AuthFailure> {
        let mut state = self.state.lock().await;
        if state.totp_secret.is_some() {
            return Err(AuthFailure::AlreadyInitialized);
        }
        let Some(pending) = state.pending_totp.clone() else {
            return Err(AuthFailure::NoPendingTotp);
        };
        let secret =
            decrypt_secret(&self.key, &pending).map_err(|_| AuthFailure::InvalidTotpCode)?;
        if !verify_totp(&secret, code) {
            return Err(AuthFailure::InvalidTotpCode);
        }
        state.totp_secret = Some(pending);
        state.pending_totp = None;
        state.sessions.clear();
        let session = new_session();
        state.sessions.push(session_record(&session));
        persist_locked(&self.path, &state).map_err(|_| AuthFailure::InvalidTotpCode)?;
        Ok(session)
    }

    pub(crate) async fn login(&self, code: &str) -> std::result::Result<LoginSession, AuthFailure> {
        let mut state = self.state.lock().await;
        let Some(encrypted) = state.totp_secret.as_ref() else {
            return Err(AuthFailure::SetupRequired);
        };
        let secret =
            decrypt_secret(&self.key, encrypted).map_err(|_| AuthFailure::InvalidTotpCode)?;
        if !verify_totp(&secret, code) {
            return Err(AuthFailure::InvalidTotpCode);
        }
        let session = new_session();
        state
            .sessions
            .retain(|item| item.expires_at > now_seconds());
        state.sessions.push(session_record(&session));
        persist_locked(&self.path, &state).map_err(|_| AuthFailure::InvalidTotpCode)?;
        Ok(session)
    }

    pub(crate) async fn logout(&self, token: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        let token_hash = hash_token(token);
        state.sessions.retain(|item| item.token_hash != token_hash);
        persist_locked(&self.path, &state)
    }

    pub(crate) async fn disable_totp(&self) -> Result<bool> {
        let mut state = self.state.lock().await;
        if state.totp_secret.is_none() {
            return Ok(false);
        }
        state.totp_secret = None;
        state.pending_totp = None;
        state.sessions.clear();
        persist_locked(&self.path, &state)?;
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
        Ok(AuthenticatedSession::cloudflare_access())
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
                    pending_totp: None,
                },
                true,
            ))
        }
        version => bail!("unsupported auth state schema version {version}"),
    }
}

fn remove_legacy_setup_token(directory: &Path) -> Result<()> {
    let path = directory.join("setup-token.txt");
    match fs::remove_file(&path) {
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

fn verify_totp(secret: &[u8], code: &str) -> bool {
    if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Ok(code) = code.parse::<u32>() else {
        return false;
    };
    let current = now_seconds() / TOTP_STEP_SECONDS;
    (-1_i64..=1).any(|offset| {
        let counter = if offset.is_negative() {
            current.saturating_sub(offset.unsigned_abs())
        } else {
            current.saturating_add(u64::try_from(offset).expect("non-negative offset"))
        };
        totp_code(secret, counter) == code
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
fn current_totp_code(secret: &[u8]) -> String {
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
    let temporary = path.with_extension("json.tmp");
    let payload = serde_json::to_vec_pretty(value)?;
    write_private_file(&temporary, &payload)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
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

        let logged_in = service.login(&current_totp_code(&secret)).await.unwrap();
        assert_ne!(logged_in.session_token, session.session_token);
        assert!(matches!(
            service.login("invalid").await,
            Err(AuthFailure::InvalidTotpCode)
        ));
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
