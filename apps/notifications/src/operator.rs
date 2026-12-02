//! 插件的渠道管理和投遞模式。操作員憑證與 Core 部署身份獨立，渠道密鑰只交給本地狀態與投遞端口。

use std::sync::Arc;

use adapter_notification::NotificationHttpAdapter;
use arb_domain::{Notification, NotificationConfig, NotificationUpdate, NotificationView};
use arb_notification_service::NotificationService;
use arb_ports::{
    NotificationDeliveryError, NotificationDeliveryPort, NotificationStatePort, OperatorStateError,
};
use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub(crate) struct Delivery {
    pub(crate) destinations: Vec<NotificationConfig>,
    pub(crate) http: NotificationHttpAdapter,
}

impl Delivery {
    fn allows(&self, config: &NotificationConfig) -> bool {
        config.is_valid() && (self.destinations.is_empty() || self.destinations.contains(config))
    }
}

#[async_trait]
impl NotificationDeliveryPort for Delivery {
    async fn deliver(
        &self,
        config: &NotificationConfig,
        lines: &[String],
    ) -> Result<(), NotificationDeliveryError> {
        if !self.allows(config) {
            return Err(NotificationDeliveryError::InvalidRequest(
                "destination is outside the plugin test allowlist".into(),
            ));
        }
        if self.destinations.is_empty() {
            tracing::info!(channel = ?config.channel(), lines = lines.len(), "log-only notification");
            return Ok(());
        }
        self.http.deliver(config, lines).await.map_err(|_| {
            NotificationDeliveryError::Delivery(
                "test destination rejected the notification or did not respond".into(),
            )
        })
    }
}

#[derive(Clone)]
pub(crate) struct Operator {
    pub(crate) secret_hash: [u8; 32],
    pub(crate) channels: Arc<dyn NotificationStatePort>,
    pub(crate) service: NotificationService,
    pub(crate) delivery: Arc<Delivery>,
}

pub(crate) fn router(operator: Operator) -> Router {
    Router::new()
        .route("/channels", get(list).post(create))
        .route(
            "/channels/{id}",
            axum::routing::patch(update).delete(delete),
        )
        .route("/channels/test", post(test))
        .route_layer(middleware::from_fn_with_state(
            operator.secret_hash,
            authorize,
        ))
        .with_state(operator)
}

async fn authorize(
    State(hash): State<[u8; 32]>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let bearer = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !bool::from(Sha256::digest(bearer).as_slice().ct_eq(&hash)) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(request).await)
}

fn state_error(error: &OperatorStateError) -> StatusCode {
    match error {
        OperatorStateError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
        OperatorStateError::NotFound(_) => StatusCode::NOT_FOUND,
        OperatorStateError::Conflict(_) => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn list(State(operator): State<Operator>) -> Result<Json<Vec<NotificationView>>, StatusCode> {
    Ok(Json(
        operator
            .service
            .list()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    alias: String,
    config: NotificationConfig,
    cooldown: u64,
}

async fn create(
    State(operator): State<Operator>,
    Json(request): Json<Create>,
) -> Result<(StatusCode, Json<NotificationView>), StatusCode> {
    if !operator.delivery.allows(&request.config) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let item = Notification {
        id: hex::encode(random),
        alias: request.alias,
        config: request.config,
        cooldown_ms: request.cooldown,
        disabled: false,
    };
    let view = item.public_view();
    operator
        .channels
        .insert_notification(item)
        .await
        .map_err(|error| state_error(&error))?;
    Ok((StatusCode::CREATED, Json(view)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    alias: String,
    cooldown: u64,
    disabled: bool,
}

async fn update(
    State(operator): State<Operator>,
    Path(id): Path<String>,
    Json(update): Json<Update>,
) -> Result<StatusCode, StatusCode> {
    operator
        .channels
        .update_notification(NotificationUpdate {
            id,
            alias: update.alias,
            cooldown_ms: update.cooldown,
            disabled: update.disabled,
        })
        .await
        .map_err(|error| state_error(&error))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete(
    State(operator): State<Operator>,
    Path(id): Path<String>,
) -> Result<StatusCode, StatusCode> {
    operator
        .channels
        .delete_notification(&id)
        .await
        .map_err(|error| state_error(&error))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum TestTarget {
    Config { config: NotificationConfig },
    Saved { id: String },
}

async fn test(
    State(operator): State<Operator>,
    Json(target): Json<TestTarget>,
) -> Result<StatusCode, StatusCode> {
    let config = match target {
        TestTarget::Config { config } => config,
        TestTarget::Saved { id } => {
            operator
                .channels
                .load_notification(&id)
                .await
                .map_err(|error| state_error(&error))?
                .ok_or(StatusCode::NOT_FOUND)?
                .config
        }
    };
    operator
        .service
        .test(&config)
        .await
        .map_err(|error| match error {
            NotificationDeliveryError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
            NotificationDeliveryError::Delivery(_) => StatusCode::BAD_GATEWAY,
        })?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use adapter_sqlite::SqlitePersistenceAdapter;
    use axum::{
        body::{Body, to_bytes},
        http::Method,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn request(
        app: &Router,
        bearer: Option<&str>,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Response {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some(bearer) = bearer {
            builder = builder.header(AUTHORIZATION, format!("Bearer {bearer}"));
        }
        app.clone()
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn operator_auth_gates_crud_and_log_only_tests() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let db = std::env::temp_dir().join(format!(
            "arbitern-notification-operator-{}.sqlite3",
            std::process::id()
        ));
        let storage = Arc::new(SqlitePersistenceAdapter::open(&db).unwrap());
        let delivery = Arc::new(Delivery {
            destinations: Vec::new(),
            http: NotificationHttpAdapter::without_redirects().unwrap(),
        });
        let app = router(Operator {
            secret_hash: Sha256::digest("operator-fixture").into(),
            service: NotificationService::new(storage.clone(), delivery.clone()),
            channels: storage,
            delivery,
        });
        let operator = Some("operator-fixture");
        let create = json!({"alias":"test","cooldown":1200,"config":{"channel":"lark","webhookUrl":"https://example.invalid/fixture"}});
        let response = request(&app, Some("wrong"), Method::POST, "/channels", &create).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = request(&app, operator, Method::POST, "/channels", &create).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let public: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert!(public.get("config").is_none());
        let id = public["id"].as_str().unwrap();
        let path = format!("/channels/{id}");
        let response = request(
            &app,
            operator,
            Method::PATCH,
            &path,
            &json!({"alias":"renamed","cooldown":1200,"disabled":true}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = request(&app, operator, Method::GET, "/channels", &Value::Null).await;
        let list: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(list[0]["alias"], "renamed");
        assert_eq!(list[0]["disabled"], true);
        let test = json!({"kind":"saved","id":id});
        let response = request(&app, None, Method::POST, "/channels/test", &test).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = request(&app, operator, Method::POST, "/channels/test", &test).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = request(&app, operator, Method::DELETE, &path, &Value::Null).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        drop(app);
        std::fs::remove_file(db).unwrap();
    }
}
