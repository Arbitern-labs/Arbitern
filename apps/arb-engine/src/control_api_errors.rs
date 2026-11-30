//! 控制面错误分类、统一 JSON 错误响应和 Port/Service 错误映射。
//!
//! 本模块不包含业务 Handler；它只定义跨控制面能力共用的错误出站契约。

use super::{
    AccessTokenServiceError, Body, ControlStateError, EpisodeStateError, IntoResponse,
    NotificationDeliveryError, NotificationServiceError, OperatorStateError, Response, StatusCode,
    header, json,
};

pub(super) fn map_control_state_error(error: ControlStateError) -> ApiError {
    // Port 错误在 API 层做稳定分类：调用方输入/冲突/不存在分别映射 4xx，存储损坏统一
    // 隐藏内部细节并记录为 500，避免把 SQLite schema 或密文内容返回给浏览器。
    match error {
        ControlStateError::InvalidRequest(message) => {
            ApiError::bad_request("invalid_control_state", &message)
                .with_details(json!({"reason": message}))
        }
        ControlStateError::Conflict(message) => {
            ApiError::conflict("control_state_conflict", &message)
                .with_details(json!({"reason": message}))
        }
        ControlStateError::NotFound(message) => {
            ApiError::not_found("control_state_not_found", &message)
                .with_details(json!({"reason": message}))
        }
        ControlStateError::Storage(message) | ControlStateError::CorruptData(message) => {
            ApiError::internal(anyhow::anyhow!(message))
        }
    }
}

pub(super) fn map_episode_state_error(error: EpisodeStateError) -> ApiError {
    // Episode 是事实投影，查询参数错误和幂等冲突可反馈给客户端；存储/损坏错误不降级
    // 成空页，否则会把账本不一致伪装成“没有交易”。
    match error {
        EpisodeStateError::InvalidRequest(message) => {
            ApiError::bad_request("invalid_episode_request", message)
        }
        EpisodeStateError::Conflict(message) => ApiError::conflict("episode_conflict", message),
        EpisodeStateError::Storage(message) | EpisodeStateError::CorruptData(message) => {
            ApiError::internal(anyhow::anyhow!(message))
        }
    }
}

pub(super) fn map_operator_state_error(error: OperatorStateError) -> ApiError {
    match error {
        OperatorStateError::InvalidRequest(message) => {
            ApiError::bad_request("invalid_operator_resource", message)
        }
        OperatorStateError::Conflict(message) => {
            ApiError::conflict("operator_resource_conflict", message)
        }
        OperatorStateError::NotFound(message) => {
            ApiError::not_found("operator_resource_not_found", message)
        }
        OperatorStateError::Storage(message) | OperatorStateError::CorruptData(message) => {
            ApiError::internal(anyhow::anyhow!(message))
        }
    }
}

pub(super) fn map_notification_service_error(error: NotificationServiceError) -> ApiError {
    match error {
        NotificationServiceError::InvalidRequest(message) => {
            ApiError::bad_request("invalid_notification", message)
        }
        NotificationServiceError::State(error) => map_operator_state_error(error),
        NotificationServiceError::Clock => ApiError::internal(anyhow::anyhow!(
            "system clock is outside the supported range"
        )),
    }
}

pub(super) fn map_notification_delivery_error(error: NotificationDeliveryError) -> ApiError {
    // 通知投递失败是外部网关问题（502），不是通知配置持久化失败；调用方可重试测试，
    // 但不会因为一次测试失败而自动禁用已保存渠道。
    match error {
        NotificationDeliveryError::InvalidRequest(message) => {
            ApiError::bad_request("invalid_notification", message)
        }
        NotificationDeliveryError::Delivery(message) => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "notification_delivery_failed",
            message,
        ),
    }
}

pub(super) fn map_access_token_service_error(error: AccessTokenServiceError) -> ApiError {
    match error {
        AccessTokenServiceError::InvalidRequest(message) => {
            ApiError::bad_request("invalid_access_token", message)
        }
        AccessTokenServiceError::Entropy => {
            ApiError::internal(anyhow::anyhow!("secure random generation failed"))
        }
        AccessTokenServiceError::State(error) => map_operator_state_error(error),
    }
}

#[derive(Debug)]
/// API 错误的内部表示，统一序列化为 `{error:{code,message,details}}`；message 面向
/// 操作者，details 当前保持空对象以稳定前端协议，内部 anyhow 错误只写服务端日志。
pub(super) struct ApiError {
    pub(super) status: StatusCode,
    pub(super) code: &'static str,
    pub(super) message: String,
    pub(super) details: serde_json::Value,
}

impl ApiError {
    pub(super) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            details: json!({}),
        }
    }

    pub(super) fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = details;
        self
    }

    pub(super) fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    pub(super) fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    pub(super) fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, message)
    }

    pub(super) fn internal(error: anyhow::Error) -> Self {
        // 内部错误必须可在服务端追踪，但不能把路径、SQL、密文或第三方原文泄露给浏览器。
        tracing::error!(error = %error, "control API internal error");
        drop(error);
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "控制服务处理失败，请查看服务端日志。",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // 所有 Handler 的失败都从这里出站，保证前端无需按路由猜测错误 JSON 形状。
        let payload = json!({
            "error": {
                "code": self.code,
                "message": self.message,
                "details": self.details
            }
        });
        let mut response = Response::new(Body::from(payload.to_string()));
        *response.status_mut() = self.status;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        response
    }
}
