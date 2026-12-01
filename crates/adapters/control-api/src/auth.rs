//! Cloudflare Access 后方控制台的可选 TOTP、短期会话和 CSRF 状态。
//!
//! 未绑定 TOTP 时，上游 Cloudflare Access 是唯一访问边界；绑定后，本模块增加第二道验证，
//! TOTP Secret 以 AES-256-GCM 加密，Session 与 CSRF 只保存摘要。交易所凭据、账本、Engine
//! 运行时和 Access JWT 验证都不属于本模块。

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use anyhow::{Context, Result, anyhow, bail};
use arb_ports::{AuthFailure, AuthPort, AuthenticatedSession, LoginSession};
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
pub(crate) const SESSION_ACTOR: &str = "cloudflare-access";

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
}

#[async_trait::async_trait]
impl AuthPort for AuthService {
    async fn totp_enabled(&self) -> bool {
        self.state.lock().await.totp_secret.is_some()
    }

    async fn begin_totp_setup(&self) -> std::result::Result<(String, String), AuthFailure> {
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

    async fn confirm_totp_setup(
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

    async fn login(&self, code: &str) -> std::result::Result<LoginSession, AuthFailure> {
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

    async fn logout(&self, token: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        let token_hash = hash_token(token);
        state.sessions.retain(|item| item.token_hash != token_hash);
        persist_locked(&self.path, &state)
    }

    async fn disable_totp(&self) -> Result<bool> {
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

    async fn authenticate(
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
            actor: SESSION_ACTOR,
        })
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
    #[allow(clippy::too_many_lines)]
    async fn scoped_bearer_and_control_session_are_isolated() {
        use crate::{
            UiPreferences,
            auth_api::{ControlAuthState, require_auth},
            core_bearer::{CoreBearerAuth, require_core_bearer},
        };
        use adapter_sqlite::SqlitePersistenceAdapter;
        use arb_domain::{AccessTokenScope, AccessTokenView};
        use arb_engine_core::{AccessTokenService, unix_timestamp_ns};
        use axum::{
            Extension, Router,
            body::to_bytes,
            http::{Method, Request, StatusCode, header},
            middleware,
            routing::get,
        };

        const CONTROL: &str = "/api/v1/tokens";
        const MARKETS: &str = "/api/core/v0/markets";
        const CATALOG: &str = "/api/core/v0/catalog";

        let directory = test_directory();
        let auth = Arc::new(AuthService::load(&directory).unwrap());
        let preferences = Arc::new(UiPreferences::load(&directory, false).unwrap());
        let tokens = Arc::new(AccessTokenService::new(Arc::new(
            SqlitePersistenceAdapter::open(directory.join("ledger.sqlite3")).unwrap(),
        )));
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
