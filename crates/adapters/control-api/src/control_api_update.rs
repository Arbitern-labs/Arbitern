//! 控制台發布資訊與更新確認的 HTTP 入口；暫停策略及宿主機交接由更新服務負責。

use super::{
    ApiError, ControlApiState,
    self_update::{SelfUpdate, UpdateView},
    trading_reset_api,
};
use arb_ports::AuthFailure;
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use serde::Deserialize;
use std::sync::Arc;

pub(super) async fn status(
    update: Option<Extension<Arc<SelfUpdate>>>,
) -> Result<impl IntoResponse, ApiError> {
    let view = match update {
        Some(Extension(update)) => update.view().await.map_err(ApiError::internal)?,
        None => UpdateView::disabled(),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(view)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SettingsRequest {
    auto_update: bool,
}

pub(super) async fn save_settings(
    update: Option<Extension<Arc<SelfUpdate>>>,
    Json(request): Json<SettingsRequest>,
) -> Result<StatusCode, ApiError> {
    let Extension(update) = update.ok_or_else(update_disabled)?;
    update
        .set_auto_update(request.auto_update)
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

fn update_disabled() -> ApiError {
    ApiError::not_found("update_disabled", "此部署未启用在线更新。")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfirmRequest {
    version: String,
}

pub(super) async fn confirm(
    State(state): State<ControlApiState>,
    update: Option<Extension<Arc<SelfUpdate>>>,
    headers: HeaderMap,
    Json(request): Json<ConfirmRequest>,
) -> Result<StatusCode, ApiError> {
    // This operation requires an application session even when the outer auth layer
    // permits access through a deployment's upstream identity provider.
    let token = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .into_iter()
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|part| part.trim().strip_prefix("arbitern_session="))
        .ok_or_else(session_required)?;
    let csrf = headers
        .get("x-csrf-token")
        .and_then(|value| value.to_str().ok());
    state
        .auth
        .authenticate(token, csrf, "POST")
        .await
        .map_err(|error| {
            if matches!(error, AuthFailure::InvalidCsrf) {
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "invalid_csrf",
                    "更新确认需要有效的 CSRF 凭证。",
                )
            } else {
                session_required()
            }
        })?;

    let Extension(update) = update.ok_or_else(update_disabled)?;
    // The existing mutation layer serializes this check and the handoff with card commands.
    if update.pending() || trading_reset_api::blocks_card_write(&state).await {
        return Err(ApiError::conflict(
            "update_busy",
            "正在更新或清理交易数据。",
        ));
    }
    if !update.can_confirm(&request.version).await {
        return Err(ApiError::conflict(
            "update_unavailable",
            "此版本目前无法更新。",
        ));
    }
    update
        .request(
            &request.version,
            state.control_state.as_ref(),
            &state.hedging_runtime,
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::ACCEPTED)
}

fn session_required() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid_session",
        "更新确认需要有效的登录会话。",
    )
}
