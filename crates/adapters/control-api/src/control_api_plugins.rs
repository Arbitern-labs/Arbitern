//! 適配工作臺的插件管理、受保護面板訊息以及沙箱資源端點。
//! 驗證 HTTP 請求大小及來源，套件校驗和子進程管道由插件控制端口負責。

use arb_ports::plugins::{PluginControlPort, PluginError, PluginPanelRequest, PluginUpdate};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use futures_util::TryStreamExt;
use serde_json::Value;
use std::sync::Arc;
use tokio_util::io::{ReaderStream, StreamReader};

use super::ApiError;

type Host = Arc<dyn PluginControlPort>;

pub(super) fn protected(host: Host) -> Router {
    Router::new()
        .route("/api/v1/plugin-registry", get(registry))
        .route("/api/v1/plugin-packages", get(list))
        .route("/api/v1/plugin-packages", post(upload))
        .route(
            "/api/v1/plugin-packages/{id}",
            put(update)
                .layer(DefaultBodyLimit::max(32 * 1024))
                .delete(delete),
        )
        .route("/api/v1/plugin-packages/{id}/reinstall", post(reinstall))
        .route(
            "/api/v1/plugin-packages/{id}/panel",
            post(panel).layer(DefaultBodyLimit::max(60 * 1024)),
        )
        .layer(middleware::from_fn(same_origin))
        .with_state(host)
}

pub(super) fn assets(host: Host) -> Router {
    Router::new()
        .route("/plugin-panels/{id}/{*path}", get(asset))
        .with_state(host)
}

async fn same_origin(request: Request, next: Next) -> Response {
    if request
        .headers()
        .get(header::ORIGIN)
        .is_some_and(|origin| origin == "null")
        || request
            .headers()
            .get("sec-fetch-site")
            .is_some_and(|value| value != "same-origin" && value != "none")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

async fn list(State(host): State<Host>) -> Json<Value> {
    Json(host.list().await)
}

async fn registry(State(host): State<Host>) -> Json<Value> {
    Json(host.registry().await)
}

async fn upload(State(host): State<Host>, request: Request) -> Result<StatusCode, ApiError> {
    let stream = request
        .into_body()
        .into_data_stream()
        .map_err(std::io::Error::other);
    host.upload(Box::pin(StreamReader::new(stream)))
        .await
        .map_err(|error| map_error(&error))?;
    Ok(StatusCode::CREATED)
}

async fn update(
    State(host): State<Host>,
    Path(id): Path<String>,
    Json(body): Json<PluginUpdate>,
) -> Result<StatusCode, ApiError> {
    host.update(&id, body)
        .await
        .map_err(|error| map_error(&error))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete(State(host): State<Host>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    host.delete(&id).await.map_err(|error| map_error(&error))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reinstall(
    State(host): State<Host>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    host.reinstall(&id)
        .await
        .map_err(|error| map_error(&error))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn panel(
    State(host): State<Host>,
    Path(id): Path<String>,
    Json(body): Json<PluginPanelRequest>,
) -> Result<Json<Value>, ApiError> {
    host.panel(&id, body)
        .await
        .map(Json)
        .map_err(|error| map_error(&error))
}

async fn asset(
    State(host): State<Host>,
    Path((id, path)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let asset = host
        .asset(&id, &path)
        .await
        .map_err(|error| map_error(&error))?;
    Ok(([
        (header::CONTENT_TYPE, asset.content_type),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "sandbox allow-scripts; default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "null"),
    ], Body::from_stream(ReaderStream::new(asset.body))).into_response())
}

fn map_error(error: &PluginError) -> ApiError {
    let status = match error {
        PluginError::Invalid(_) => StatusCode::BAD_REQUEST,
        PluginError::Missing => StatusCode::NOT_FOUND,
        PluginError::Conflict => StatusCode::CONFLICT,
        PluginError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        PluginError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError::new(status, "plugin_error", error.to_string())
}
