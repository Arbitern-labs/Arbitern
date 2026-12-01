//! Core v0 的 Bearer 鉴权中间件，接收令牌服务与路由所需权限并注入已验证身份。
//! 控制台 Cookie、CSRF 和令牌管理由控制面处理，Core 路由在后续步骤接入。

use crate::{ApiError, map_access_token_service_error, unix_timestamp_ns};
use arb_domain::{AccessTokenScope, AccessTokenView};
use arb_engine_core::AccessTokenService;
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

pub(super) fn is_bearer(value: &str) -> bool {
    value
        .split_ascii_whitespace()
        .next()
        .is_some_and(is_bearer_scheme)
}

fn is_bearer_scheme(scheme: &str) -> bool {
    scheme.eq_ignore_ascii_case("Bearer")
}

/// State supplied to the middleware for a group of Core v0 routes with the same scope.
#[derive(Clone)]
pub struct CoreBearerAuth {
    pub tokens: Arc<AccessTokenService>,
    pub required_scope: AccessTokenScope,
}

impl CoreBearerAuth {
    async fn authenticate(&self, headers: &HeaderMap) -> Result<AccessTokenView, ApiError> {
        let unauthorized = || {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid_bearer",
                "需要有效的访问令牌。",
            )
        };
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let value = values
            .next()
            .and_then(|value| value.to_str().ok())
            .filter(|_| values.next().is_none())
            .ok_or_else(unauthorized)?;
        let mut parts = value.split_ascii_whitespace();
        let token = parts
            .next()
            .filter(|scheme| is_bearer_scheme(scheme))
            .and_then(|_| parts.next())
            .filter(|_| parts.next().is_none())
            .ok_or_else(unauthorized)?;
        let identity = self
            .tokens
            .verify(token, unix_timestamp_ns().map_err(ApiError::internal)?)
            .await
            .map_err(map_access_token_service_error)?
            .ok_or_else(unauthorized)?;
        if !identity.scopes.contains(&self.required_scope) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "insufficient_scope",
                "访问令牌缺少所需权限。",
            ));
        }
        Ok(identity)
    }
}

/// Installs the verified token's public identity for the next Core v0 handler.
pub async fn require_core_bearer(
    State(auth): State<CoreBearerAuth>,
    mut request: Request,
    next: Next,
) -> Response {
    match auth.authenticate(request.headers()).await {
        Ok(identity) => {
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        Err(error) => {
            let status = error.status;
            let mut response = error.into_response();
            if status == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    header::HeaderValue::from_static("Bearer"),
                );
            }
            response
        }
    }
}
