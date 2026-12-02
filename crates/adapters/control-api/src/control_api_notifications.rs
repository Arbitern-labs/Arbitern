//! 通知渠道与访问令牌的控制面 DTO、CRUD Handler 和测试辅助刷新。运行时投递由 `NotificationService` 负责。

use super::{
    AccessTokenView, ApiError, ControlApiState, Deserialize, IntoResponse, Json, JsonRejection,
    Notification, NotificationConfig, NotificationUpdate, NotificationView, Path, ResourceItems,
    Result, Serialize, State, StatusCode, control_json, map_access_token_service_error,
    map_notification_delivery_error, map_notification_service_error, map_operator_state_error,
    random_resource_id, unix_timestamp_ns,
};
use arb_domain::AccessTokenGrant;

pub(super) async fn list_notifications(
    State(state): State<ControlApiState>,
) -> Result<Json<ResourceItems<NotificationView>>, ApiError> {
    Ok(Json(ResourceItems {
        items: state
            .notification_service
            .list()
            .await
            .map_err(map_notification_service_error)?,
    }))
}

pub(super) async fn create_notification(
    State(state): State<ControlApiState>,
    payload: Result<Json<CreateNotificationRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    // 配置先写 OperatorState，再刷新 projection 的资源计数；arbitern add 是 void 响应，
    // webhook、密钥和 token 永远不会随创建响应返回。
    let Json(request) = control_json(payload, "通知")?;
    let notification = Notification {
        id: random_resource_id().map_err(ApiError::internal)?,
        alias: request.alias,
        config: request.config,
        cooldown_ms: request.cooldown_ms,
        disabled: false,
    };
    state
        .notification_state
        .insert_notification(notification)
        .await
        .map_err(map_operator_state_error)?;
    refresh_operator_resource_counts(&state).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn update_notification(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateNotificationRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "通知")?;
    state
        .notification_state
        .update_notification(NotificationUpdate {
            id: id.clone(),
            alias: request.alias,
            cooldown_ms: request.cooldown_ms,
            disabled: request.disabled,
        })
        .await
        .map_err(map_operator_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn delete_notification(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .notification_state
        .delete_notification(&id)
        .await
        .map_err(map_operator_state_error)?;
    refresh_operator_resource_counts(&state).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn test_notification(
    State(state): State<ControlApiState>,
    payload: Result<Json<TestNotificationRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    // 测试既支持未保存配置，也支持已保存 ID；两条路径最终都只把配置交给 Delivery
    // 服务，测试失败返回网关错误但不改变通知状态或冷却计时。
    let Json(request) = control_json(payload, "通知测试")?;
    let config = match request.target {
        NotificationTestTarget::Config { config } => config,
        NotificationTestTarget::Saved { id } => {
            state
                .notification_state
                .load_notification(&id)
                .await
                .map_err(map_operator_state_error)?
                .ok_or_else(|| {
                    ApiError::not_found("notification_not_found", "通知渠道不存在，可能已被删除。")
                })?
                .config
        }
    };
    state
        .notification_service
        .test(&config)
        .await
        .map_err(map_notification_delivery_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn list_access_tokens(
    State(state): State<ControlApiState>,
) -> Result<Json<ResourceItems<AccessTokenView>>, ApiError> {
    Ok(Json(ResourceItems {
        items: state
            .access_tokens
            .list()
            .await
            .map_err(map_access_token_service_error)?,
    }))
}

pub(super) async fn issue_access_token(
    State(state): State<ControlApiState>,
    payload: Result<Json<IssueAccessTokenRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    // 令牌明文只存在于 issue 的一次响应中；列表和 projection 只保存/返回公开元数据。
    let Json(request) = control_json(payload, "访问令牌")?;
    let issued = state
        .access_tokens
        .issue_with_grants(
            request.alias,
            request.scopes,
            request.grants,
            unix_timestamp_ns().map_err(ApiError::internal)?,
        )
        .await
        .map_err(map_access_token_service_error)?;
    refresh_operator_resource_counts(&state).await?;
    Ok((
        StatusCode::CREATED,
        Json(IssuedAccessTokenView {
            item: issued.item,
            token: issued.token,
        }),
    ))
}

pub(super) async fn rename_access_token(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    payload: Result<Json<RenameAccessTokenRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "访问令牌")?;
    state
        .access_tokens
        .rename(&id, &request.alias)
        .await
        .map_err(map_access_token_service_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn revoke_access_token(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .access_tokens
        .revoke(&id)
        .await
        .map_err(map_access_token_service_error)?;
    refresh_operator_resource_counts(&state).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn refresh_operator_resource_counts(
    state: &ControlApiState,
) -> Result<(), ApiError> {
    // 资源计数是 bootstrap/settings 的派生值，不作为独立事实持久化；每次增删通知
    // 或令牌后重新从服务读取，避免计数在失败重试或进程恢复后漂移。
    let notifications = state
        .notification_service
        .list()
        .await
        .map_err(map_notification_service_error)?
        .len();
    let tokens = state
        .access_tokens
        .list()
        .await
        .map_err(map_access_token_service_error)?
        .len();
    state
        .projection
        .set_operator_resource_counts(notifications, tokens)
        .await;
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateNotificationRequest {
    alias: String,
    #[serde(rename = "cooldown")]
    cooldown_ms: u64,
    config: NotificationConfig,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateNotificationRequest {
    alias: String,
    disabled: bool,
    #[serde(rename = "cooldown")]
    cooldown_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TestNotificationRequest {
    target: NotificationTestTarget,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum NotificationTestTarget {
    Config { config: NotificationConfig },
    Saved { id: String },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IssueAccessTokenRequest {
    alias: String,
    scopes: std::collections::BTreeSet<arb_domain::AccessTokenScope>,
    #[serde(default)]
    grants: AccessTokenGrant,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RenameAccessTokenRequest {
    alias: String,
}

#[derive(Debug, Serialize)]
pub(super) struct IssuedAccessTokenView {
    item: AccessTokenView,
    token: String,
}

#[cfg(test)]
mod tests {
    use super::IssueAccessTokenRequest;
    use arb_domain::AccessTokenScope;
    use serde_json::{from_value, json};

    #[test]
    fn token_issuance_decodes_only_declared_scopes() {
        let request = from_value::<IssueAccessTokenRequest>(json!({
            "alias": "agent",
            "scopes": ["read:markets", "read:catalog", "read:markets"]
        }))
        .unwrap();
        assert_eq!(
            request.scopes,
            [AccessTokenScope::ReadCatalog, AccessTokenScope::ReadMarkets].into()
        );
        assert!(request.grants.is_empty());
        assert!(request.grants.card_ids.is_empty());
        assert!(request.grants.symbol_keys.is_empty());
        for invalid in [
            json!({"alias": "agent"}),
            json!({"alias": "agent", "scopes": ["write:markets"]}),
        ] {
            assert!(from_value::<IssueAccessTokenRequest>(invalid).is_err());
        }
    }

    #[test]
    fn token_issuance_accepts_explicit_card_and_full_symbol_grants() {
        let request = from_value::<IssueAccessTokenRequest>(json!({
            "alias": "events-agent",
            "scopes": ["read:events", "read:cards"],
            "grants": {
                "cardIds": ["card-a"],
                "commandCardIds": ["card-command-a"],
                "symbolKeys": ["binance:spot:BTCUSDT"]
            }
        }))
        .unwrap();
        let grants = request.grants;
        assert_eq!(
            grants.card_ids.iter().cloned().collect::<Vec<_>>(),
            vec!["card-a".to_owned()]
        );
        assert_eq!(
            grants.command_card_ids.iter().cloned().collect::<Vec<_>>(),
            vec!["card-command-a".to_owned()]
        );
        assert_eq!(
            grants.symbol_keys.iter().cloned().collect::<Vec<_>>(),
            vec!["binance:spot:BTCUSDT".to_owned()]
        );
        assert!(grants.is_valid());
    }

    #[test]
    fn token_issuance_accepts_command_scope_and_keeps_command_grants_separate() {
        let request = from_value::<IssueAccessTokenRequest>(json!({
            "alias": "command-agent",
            "scopes": ["cmd:cards"],
            "grants": {"commandCardIds": ["card-a"]}
        }))
        .unwrap();
        assert!(request.scopes.contains(&AccessTokenScope::CommandCards));
        assert!(request.grants.allows_command_card("card-a"));
        assert!(!request.grants.allows_card("card-a"));
    }
}
