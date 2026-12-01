//! 控制面可选 TOTP、会话与监听配置。这里负责第二道验证边界和相关 HTTP 协议，不处理业务资源。
//!
//! Cloudflare Access 必须在请求到达本服务前完成身份准入；未绑定 TOTP 时请求直接沿用该
//! 身份边界，绑定后才要求应用会话与写请求 CSRF。业务 Handler、投影和账户生命周期不属于本模块。

use super::{
    AUTH_REQUIRED_ENV, ApiError, AuthFailure, AuthenticatedSession, CONTROL_HOST_ENV, CONTROL_PORT,
    CONTROL_UI_DIR_ENV, Context, ControlApiState, Deserialize, HeaderMap, HeaderValue,
    IntoResponse, IpAddr, Ipv4Addr, Json, JsonRejection, LoginSession, Next, PathBuf, Request,
    Response, Result, Serialize, SocketAddr, State, StatusCode, control_json, env, header,
};

use arb_ports::AuthPort;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct ControlAuthState {
    pub(super) auth_required: bool,
    pub(super) auth: Arc<dyn AuthPort>,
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
}

#[derive(Debug, Serialize)]
pub(super) struct SetupStatusResponse {
    totp_enabled: bool,
    auth_required: bool,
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
    // 登录页本身也要按所选语言渲染，因此界面语言读取与认证引导路由同样公开；
    // 写入只在全新部署尚未选择语言时公开，之后修改仍需要会话。
    let public = is_public_auth_path(path)
        || (path == "/api/v1/ui-preferences"
            && (request.method() == axum::http::Method::GET
                || !state.ui_preferences.chosen().await));
    let session_required = totp_session_required(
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
    if !path.starts_with("/api/") || public {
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
            | "/api/v1/auth/logout"
            | "/api/v1/health"
            | "/healthz"
    )
}

pub(super) async fn setup_status(
    State(state): State<ControlApiState>,
) -> Json<SetupStatusResponse> {
    Json(SetupStatusResponse {
        totp_enabled: state.auth.totp_enabled().await,
        auth_required: state.auth_required,
    })
}

pub(super) async fn setup(
    State(state): State<ControlApiState>,
) -> Result<Json<TotpEnrollmentResponse>, ApiError> {
    let (secret, otpauth_uri) = state
        .auth
        .begin_totp_setup()
        .await
        .map_err(map_auth_failure)?;
    Ok(Json(TotpEnrollmentResponse {
        secret,
        otpauth_uri,
    }))
}

pub(super) async fn confirm_setup(
    State(state): State<ControlApiState>,
    payload: Result<Json<TotpConfirmRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = control_json(payload, "TOTP 绑定")?;
    let session = state
        .auth
        .confirm_totp_setup(&request.code)
        .await
        .map_err(map_auth_failure)?;
    Ok(auth_session_response(&session))
}

pub(super) async fn login(
    State(state): State<ControlApiState>,
    payload: Result<Json<LoginRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = control_json(payload, "登录")?;
    let session = state
        .auth
        .login(&request.totp_code)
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
    if !state
        .auth
        .disable_totp()
        .await
        .map_err(ApiError::internal)?
    {
        return Err(map_auth_failure(AuthFailure::SetupRequired));
    }
    Ok(clear_session_response())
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
    };
    ApiError::new(status, code, message)
}

pub(super) fn control_host() -> Result<IpAddr> {
    parse_control_host(env::var(CONTROL_HOST_ENV).ok().as_deref())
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
    anyhow::ensure!(
        host.is_loopback() || auth_required(),
        "{CONTROL_HOST_ENV} must be loopback unless {AUTH_REQUIRED_ENV}=true"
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
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/control-ui/dist"),
        PathBuf::from,
    )
}
