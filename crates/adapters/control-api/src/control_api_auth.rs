//! 控制面认证模式、会话中间件与 TOTP HTTP 协议。
//!
//! 默认模式沿用上游 Access 身份准入及可选 TOTP。独立模式在首次绑定前封闭业务接口，
//! 绑定后统一校验会话与写请求 CSRF。Core Bearer API 使用独立路由。

use super::{
    AUTH_REQUIRED_ENV, ApiError, AuthFailure, AuthService, AuthenticatedSession, CONTROL_HOST_ENV,
    CONTROL_PORT, CONTROL_UI_DIR_ENV, Context, ControlApiState, Deserialize, HeaderMap,
    HeaderValue, IntoResponse, IpAddr, Ipv4Addr, Json, JsonRejection, LoginSession, Next, PathBuf,
    Request, Response, Result, Serialize, SocketAddr, State, StatusCode, control_json, env, header,
};

use axum::{Extension, extract::ConnectInfo};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct ControlAuthState {
    pub(super) auth_required: bool,
    pub(super) auth: Arc<AuthService>,
    pub(super) ui_preferences: Arc<super::UiPreferences>,
}

impl From<&ControlApiState> for ControlAuthState {
    fn from(state: &ControlApiState) -> Self {
        Self {
            auth_required: state.auth_required,
            auth: state.auth.clone(),
            ui_preferences: state.ui_preferences.clone(),
        }
    }
}

const AUTH_MODE_ENV: &str = "ARBITERN_AUTH_MODE";
type Peer = Extension<ConnectInfo<SocketAddr>>;

const SESSION_COOKIE: &str = "arbitern_session";
const CSRF_COOKIE: &str = "arbitern_csrf";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LoginRequest {
    totp_code: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TotpConfirmRequest {
    code: String,
    setup_code: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetupRequest {
    setup_code: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct SetupStatusResponse {
    totp_enabled: bool,
    auth_required: bool,
    standalone: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct AuthSessionResponse {
    totp_enabled: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct TotpEnrollmentResponse {
    secret: String,
    otpauth_uri: String,
}

pub(super) async fn require_auth(
    State(state): State<ControlAuthState>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if (path == "/api/v1" || path.starts_with("/api/v1/"))
        && request
            .headers()
            .get_all(header::AUTHORIZATION)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(super::core_bearer::is_bearer)
    {
        return auth_failure_response(AuthFailure::InvalidSession);
    }
    let standalone = state.auth.standalone();
    // 代理模式延续登录前的语言引导。独立模式保护语言 API，登录前由浏览器回退。
    let public = is_public_auth_path(path)
        || (!standalone
            && (path == "/api/v1/auth/logout"
                || (path == "/api/v1/ui-preferences"
                    && (request.method() == axum::http::Method::GET
                        || !state.ui_preferences.chosen().await))));
    let session_required = standalone
        || totp_session_required(
            state.auth_required,
            state.auth_required && state.auth.totp_enabled().await,
        );
    if !session_required {
        if state.auth_required && path.starts_with("/api/") && !public {
            let mut request = request;
            request.extensions_mut().insert(AuthenticatedSession {
                actor: crate::auth::SESSION_ACTOR,
            });
            return next.run(request).await;
        }
        return next.run(request).await;
    }
    if public {
        return next.run(request).await;
    }
    let Some(session_token) = cookie_value(request.headers(), SESSION_COOKIE) else {
        return auth_failure_response(AuthFailure::InvalidSession);
    };
    let csrf = request
        .headers()
        .get("x-csrf-token")
        .and_then(|value| value.to_str().ok());
    match state
        .auth
        .authenticate(&session_token, csrf, request.method().as_str())
        .await
    {
        Ok(session) => {
            let mut request = request;
            request.extensions_mut().insert(session);
            next.run(request).await
        }
        Err(error) => auth_failure_response(error),
    }
}

pub(super) const fn totp_session_required(auth_required: bool, totp_enabled: bool) -> bool {
    auth_required && totp_enabled
}

fn is_public_auth_path(path: &str) -> bool {
    matches!(
        path,
        "/api/v1/setup/status"
            | "/api/v1/setup"
            | "/api/v1/setup/confirm"
            | "/api/v1/auth/login"
            | "/api/v1/health"
            | "/api/v1/error-reporting"
            | "/healthz"
    )
}

pub(super) async fn setup_status(
    State(state): State<ControlApiState>,
) -> Json<SetupStatusResponse> {
    Json(SetupStatusResponse {
        totp_enabled: state.auth.totp_enabled().await,
        auth_required: state.auth_required || state.auth.standalone(),
        standalone: state.auth.standalone(),
    })
}

pub(super) async fn setup(
    State(state): State<ControlApiState>,
    peer: Option<Peer>,
    payload: Result<Json<SetupRequest>, JsonRejection>,
) -> Result<Json<TotpEnrollmentResponse>, ApiError> {
    let setup_code = if state.auth.standalone() {
        control_json(payload, "TOTP 初始化")?.0.setup_code
    } else {
        None
    };
    let (secret, otpauth_uri) = state
        .auth
        .begin_totp_enrollment(setup_code.as_deref(), peer_ip(peer))
        .await
        .map_err(map_auth_failure)?;
    Ok(Json(TotpEnrollmentResponse {
        secret,
        otpauth_uri,
    }))
}

pub(super) async fn confirm_setup(
    State(state): State<ControlApiState>,
    peer: Option<Peer>,
    payload: Result<Json<TotpConfirmRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = control_json(payload, "TOTP 绑定")?;
    let session = state
        .auth
        .confirm_totp_enrollment(&request.code, request.setup_code.as_deref(), peer_ip(peer))
        .await
        .map_err(map_auth_failure)?;
    Ok(session.as_ref().map_or_else(
        || Json(AuthSessionResponse { totp_enabled: true }).into_response(),
        auth_session_response,
    ))
}

pub(super) async fn login(
    State(state): State<ControlApiState>,
    peer: Option<Peer>,
    payload: Result<Json<LoginRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = control_json(payload, "登录")?;
    let session = state
        .auth
        .login(&request.totp_code, peer_ip(peer))
        .await
        .map_err(map_auth_failure)?;
    Ok(auth_session_response(&session))
}

pub(super) async fn logout(
    State(state): State<ControlApiState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(token) = cookie_value(&headers, SESSION_COOKIE) {
        state
            .auth
            .logout(&token)
            .await
            .map_err(ApiError::internal)?;
    }
    Ok(clear_session_response())
}

pub(super) async fn disable_totp(
    State(state): State<ControlApiState>,
) -> Result<Response, ApiError> {
    if !state.auth.disable_totp().await.map_err(map_auth_failure)? {
        return Err(map_auth_failure(AuthFailure::SetupRequired));
    }
    Ok(clear_session_response())
}

fn peer_ip(peer: Option<Peer>) -> IpAddr {
    peer.map_or(
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        |Extension(ConnectInfo(address))| address.ip().to_canonical(),
    )
}

fn clear_session_response() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("arbitern_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"),
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("arbitern_csrf=; Path=/; Max-Age=0; SameSite=Lax"),
    );
    response
}

pub(super) async fn auth_session(
    State(state): State<ControlApiState>,
    headers: HeaderMap,
) -> Result<Json<AuthSessionResponse>, ApiError> {
    let token = cookie_value(&headers, SESSION_COOKIE)
        .ok_or_else(|| map_auth_failure(AuthFailure::InvalidSession))?;
    state
        .auth
        .authenticate(&token, None, "GET")
        .await
        .map_err(map_auth_failure)?;
    Ok(Json(AuthSessionResponse { totp_enabled: true }))
}

fn auth_session_response(session: &LoginSession) -> Response {
    let mut response = Json(AuthSessionResponse { totp_enabled: true }).into_response();
    let session_cookie = format!(
        "{SESSION_COOKIE}={}; Path=/; Max-Age=43200; HttpOnly; SameSite=Lax",
        session.session_token
    );
    let csrf_cookie = format!(
        "{CSRF_COOKIE}={}; Path=/; Max-Age=43200; SameSite=Lax",
        session.csrf_token
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&session_cookie).expect("session cookie is valid"),
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&csrf_cookie).expect("csrf cookie is valid"),
    );
    response
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|cookies| {
            cookies.split(';').find_map(|part| {
                let (key, value) = part.trim().split_once('=')?;
                (key == name).then(|| value.to_owned())
            })
        })
}

fn auth_failure_response(error: AuthFailure) -> Response {
    map_auth_failure(error).into_response()
}

fn map_auth_failure(error: AuthFailure) -> ApiError {
    let (status, code, message) = match error {
        AuthFailure::SetupRequired => (
            StatusCode::PRECONDITION_REQUIRED,
            "setup_required",
            "尚未绑定 TOTP 验证器。",
        ),
        AuthFailure::AlreadyInitialized => (
            StatusCode::CONFLICT,
            "already_initialized",
            "TOTP 验证器已经完成绑定。",
        ),
        AuthFailure::InvalidTotpCode => (
            StatusCode::UNAUTHORIZED,
            "invalid_totp_code",
            "验证器验证码无效。",
        ),
        AuthFailure::InvalidSession => (
            StatusCode::UNAUTHORIZED,
            "invalid_session",
            "验证会话已失效，请重新验证。",
        ),
        AuthFailure::InvalidCsrf => (
            StatusCode::UNAUTHORIZED,
            "invalid_csrf",
            "请求安全校验失败，请刷新页面后重试。",
        ),
        AuthFailure::NoPendingTotp => (
            StatusCode::CONFLICT,
            "no_pending_totp",
            "没有待确认的 TOTP 绑定。",
        ),
        AuthFailure::InvalidSetupCode => (
            StatusCode::UNAUTHORIZED,
            "invalid_setup_code",
            "初始化码无效。",
        ),
        AuthFailure::TooManyAttempts => (
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_attempts",
            "验证尝试过多，请稍后重试。",
        ),
        AuthFailure::TotpRequired => (
            StatusCode::FORBIDDEN,
            "totp_required",
            "独立模式必须启用 TOTP。",
        ),
        AuthFailure::Storage => {
            return ApiError::internal(anyhow::anyhow!("auth state storage failed"));
        }
    };
    ApiError::new(status, code, message)
}

pub(super) fn control_host() -> Result<IpAddr> {
    parse_control_host(env::var(CONTROL_HOST_ENV).ok().as_deref())
}

pub(super) fn standalone_auth() -> Result<bool> {
    match env::var(AUTH_MODE_ENV) {
        Ok(mode) if mode == "standalone" => Ok(true),
        Ok(mode) if mode == "cloudflare" => Ok(false),
        Err(env::VarError::NotPresent) => Ok(false),
        _ => anyhow::bail!("{AUTH_MODE_ENV} must be cloudflare or standalone"),
    }
}

pub(super) fn auth_required() -> bool {
    auth_required_value(env::var(AUTH_REQUIRED_ENV).ok().as_deref())
}

pub(super) fn auth_required_value(value: Option<&str>) -> bool {
    value.is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

pub(super) fn parse_control_host(value: Option<&str>) -> Result<IpAddr> {
    // 本机开发仍默认 loopback；Docker 内部需要监听所有容器接口，但只有明确开启认证
    // 时才允许这么做，避免误把未认证控制 API 映射到网络。
    let host = value.map_or(Ok(IpAddr::V4(Ipv4Addr::LOCALHOST)), |value| {
        value
            .parse::<IpAddr>()
            .with_context(|| format!("{CONTROL_HOST_ENV} must be a valid IP address"))
    })?;
    let standalone = standalone_auth()?;
    anyhow::ensure!(
        host.is_loopback() || standalone || auth_required(),
        "{CONTROL_HOST_ENV} must be loopback unless {AUTH_MODE_ENV}=standalone or {AUTH_REQUIRED_ENV}=true"
    );
    Ok(host)
}

/// Resolves the configured control listener address.
///
/// # Errors
/// Returns an error for invalid control listener settings.
pub fn control_bind_address() -> Result<SocketAddr> {
    Ok(SocketAddr::new(control_host()?, CONTROL_PORT))
}

pub(super) fn control_ui_directory() -> PathBuf {
    env::var_os(CONTROL_UI_DIR_ENV).map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../web/control-ui/dist"),
        PathBuf::from,
    )
}
