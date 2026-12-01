//! 全账户清理与初始化的 HTTP 入口。
//!
//! 映射操作请求与进度响应，并串行化控制面写入。清理执行和进程生命周期由应用服务负责。

use super::{ApiError, ControlApiState};
use arb_ports::trading_reset::ResetStatus;
use axum::{
    Json,
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};

pub(super) async fn status(State(state): State<ControlApiState>) -> Json<ResetStatus> {
    Json(state.reset_cleanup.trading_reset.status().await)
}

pub(super) async fn start(
    State(state): State<ControlApiState>,
) -> Result<Json<ResetStatus>, ApiError> {
    state
        .reset_cleanup
        .start()
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

pub(super) async fn factory_reset(
    State(state): State<ControlApiState>,
) -> Result<Json<ResetStatus>, ApiError> {
    state
        .reset_cleanup
        .factory_reset()
        .await
        .map_err(ApiError::internal)?
        .map(Json)
        .ok_or_else(|| {
            ApiError::bad_request("reset_in_progress", "已有清理或初始化正在进行，请稍候。")
        })
}

/// Serialize mutations with reset admission so an already-running enable/save cannot escape pause.
pub(super) async fn mutation_guard(
    State(state): State<ControlApiState>,
    request: Request,
    next: Next,
) -> Response {
    if matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) {
        return next.run(request).await;
    }
    let _write = state.reset_cleanup.trading_reset.writes.lock().await;
    let path = request.uri().path();
    let blocks_write = state.reset_cleanup.trading_reset.active().await
        || state.reset_cleanup.trading_reset.incomplete().await
            && (path.starts_with("/api/v1/hedgings")
                || *request.method() == axum::http::Method::DELETE);
    if blocks_write
        && path != "/api/v1/trading-reset"
        && path != "/api/v1/factory-reset"
        && !path.starts_with("/api/v1/auth/")
        && !path.starts_with("/api/v1/setup")
    {
        return ApiError::bad_request(
            "reset_in_progress",
            "全账户清理尚未完成；请重试清理后再修改交易配置。",
        )
        .into_response();
    }
    next.run(request).await
}
