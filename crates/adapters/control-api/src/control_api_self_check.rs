//! Exposes self-check reads and manual admission on console and Core v1 routes.
//! Console authorization is applied by the parent router. Core routes use separate Bearer scopes.
//! Report generation, schedule validation and storage belong to the self-check service.

use crate::{
    ApiError, ControlApiState,
    core_bearer::{CoreBearerAuth, require_core_bearer},
};
use arb_domain::{
    AccessTokenScope,
    self_check::{Settings, View},
};
use arb_engine_core::AccessTokenService;
use arb_ports::self_check::{SelfCheckError, SelfCheckPort};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{FromRef, State},
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct SelfCheckState(Option<Arc<dyn SelfCheckPort>>);

impl FromRef<ControlApiState> for SelfCheckState {
    fn from_ref(state: &ControlApiState) -> Self {
        Self(state.self_check.clone())
    }
}

pub(super) fn core_router(state: &ControlApiState) -> Router {
    core_routes(state.self_check.clone(), &state.access_tokens)
}

fn core_routes(
    service: Option<Arc<dyn SelfCheckPort>>,
    tokens: &Arc<AccessTokenService>,
) -> Router {
    let auth = |required_scope| {
        middleware::from_fn_with_state(
            CoreBearerAuth {
                tokens: tokens.clone(),
                required_scope,
            },
            require_core_bearer,
        )
    };
    Router::new()
        .route("/self-check", get(view))
        .route_layer(auth(AccessTokenScope::ReadSelfCheck))
        .merge(
            Router::new()
                .route("/self-check/run", post(run))
                .route_layer(auth(AccessTokenScope::RunSelfCheck)),
        )
        .with_state(SelfCheckState(service))
}

impl SelfCheckState {
    fn service(&self) -> Result<&dyn SelfCheckPort, ApiError> {
        self.0
            .as_deref()
            .ok_or_else(|| api_error(SelfCheckError::Unavailable))
    }
}

fn api_error(error: SelfCheckError) -> ApiError {
    match error {
        SelfCheckError::Busy => ApiError::new(
            StatusCode::CONFLICT,
            "self_check_busy",
            "交易所自检已在执行。",
        ),
        SelfCheckError::Unavailable => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "self_check_unavailable",
            "交易所自检暂不可用。",
        ),
        SelfCheckError::InvalidSettings => ApiError::bad_request(
            "invalid_self_check_settings",
            "请使用 HH:MM 格式设置 UTC 时间。",
        ),
    }
}

pub(super) async fn view(State(state): State<SelfCheckState>) -> Result<Json<View>, ApiError> {
    state.service()?.view().await.map(Json).map_err(api_error)
}

pub(super) async fn settings(
    State(state): State<SelfCheckState>,
    Json(settings): Json<Settings>,
) -> Result<Json<Settings>, ApiError> {
    state
        .service()?
        .set_settings(settings)
        .await
        .map(Json)
        .map_err(api_error)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RunRequest {}

pub(super) async fn run(
    State(state): State<SelfCheckState>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    if !body.is_empty() {
        serde_json::from_slice::<RunRequest>(&body).map_err(|_| {
            ApiError::bad_request("invalid_self_check_run", "自检请求只接受空 JSON 对象。")
        })?;
    }
    state.service()?.run_now().map_err(api_error)?;
    Ok(StatusCode::ACCEPTED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, header},
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tower::ServiceExt;

    #[derive(Default)]
    struct Fixture(AtomicBool);

    #[async_trait::async_trait]
    impl SelfCheckPort for Fixture {
        async fn view(&self) -> Result<View, SelfCheckError> {
            Ok(View {
                settings: Settings::default(),
                latest: None,
                history: Vec::new(),
                running: self.0.load(Ordering::Relaxed),
            })
        }

        async fn set_settings(&self, _: Settings) -> Result<Settings, SelfCheckError> {
            unreachable!("Core must not change settings")
        }

        fn run_now(&self) -> Result<(), SelfCheckError> {
            if self.0.swap(true, Ordering::Relaxed) {
                Err(SelfCheckError::Busy)
            } else {
                Ok(())
            }
        }
    }

    #[tokio::test]
    async fn core_authorizes_read_and_run_independently() {
        let tokens = crate::test_support::access_token_service();
        let read = tokens
            .issue(
                "self-check reader".into(),
                [AccessTokenScope::ReadSelfCheck].into(),
                1,
            )
            .await
            .unwrap();
        let run = tokens
            .issue(
                "self-check runner".into(),
                [AccessTokenScope::RunSelfCheck].into(),
                1,
            )
            .await
            .unwrap();
        let router = core_routes(Some(Arc::new(Fixture::default())), &tokens);
        let request = |method, uri, token: Option<&str>, body| {
            let mut request = Request::builder().method(method).uri(uri);
            if let Some(token) = token {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            router
                .clone()
                .oneshot(request.body(Body::from(body)).unwrap())
        };
        let read_path = "/self-check";
        let run_path = "/self-check/run";
        let codes = [
            (
                request("GET", read_path, None, "").await,
                StatusCode::UNAUTHORIZED,
            ),
            (
                request("GET", read_path, Some(&read.token), "").await,
                StatusCode::OK,
            ),
            (
                request("GET", read_path, Some(&run.token), "").await,
                StatusCode::FORBIDDEN,
            ),
            (
                request("POST", run_path, Some(&read.token), "").await,
                StatusCode::FORBIDDEN,
            ),
            (
                request("POST", run_path, Some(&run.token), r#"{"orderChain":true}"#).await,
                StatusCode::BAD_REQUEST,
            ),
            (
                request("POST", run_path, Some(&run.token), "{}").await,
                StatusCode::ACCEPTED,
            ),
            (
                request("POST", run_path, Some(&run.token), "").await,
                StatusCode::CONFLICT,
            ),
        ];
        for (response, expected) in codes {
            assert_eq!(response.unwrap().status(), expected);
        }
    }
}
