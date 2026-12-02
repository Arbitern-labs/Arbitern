//! Core v1 卡片狀態和命令的 HTTP 適配。
//! 校驗獨立讀寫授權、設定 `ETag` 和冪等鍵，並映射受理回執。不直接操作卡片運行狀態或交易所。

use std::sync::{Arc, Mutex};

use arb_domain::{AccessTokenScope, AccessTokenView};
use arb_engine_core::hedging_runtime::card_commands::CardCommandError;
use arb_ports::{
    ControlStateError,
    card_commands::{CardCommand, CardCommandReceipt, CardCommandRequest},
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{
    ApiError, ControlApiState,
    core_bearer::{CoreBearerAuth, require_core_bearer},
    map_access_token_service_error, map_control_state_error, random_resource_id, trading_reset_api,
    unix_timestamp_ns,
};

#[derive(Clone)]
struct CommandState {
    api: ControlApiState,
    active: Arc<Mutex<Option<String>>>,
}

pub(super) fn router(api: ControlApiState) -> Router {
    let auth = |required_scope| {
        middleware::from_fn_with_state(
            CoreBearerAuth {
                tokens: api.access_tokens.clone(),
                required_scope,
            },
            require_core_bearer,
        )
    };
    let commands = Router::new()
        .route("/api/core/v1/cards/{id}/commands", post(command))
        .route_layer(auth(AccessTokenScope::CommandCards))
        .layer(DefaultBodyLimit::max(4_096))
        .with_state(CommandState {
            api: api.clone(),
            active: Arc::default(),
        });
    Router::new()
        .route("/api/core/v1/cards/{id}", get(card))
        .route_layer(auth(AccessTokenScope::ReadCards))
        .with_state(api)
        .merge(commands)
}

fn forbidden_card() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "card_not_granted",
        "此令牌未獲授權訪問該卡片。",
    )
}

fn card_not_found() -> ApiError {
    ApiError::not_found("card_not_found", "卡片不存在。")
}

fn settings_etag(id: &str, revision: i64) -> String {
    let resource = Sha256::digest(id);
    format!("\"card-settings-{resource:x}-{revision}\"")
}

fn with_etag(mut response: Response, id: &str, revision: i64) -> Response {
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&settings_etag(id, revision)).expect("ASCII settings ETag"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn card(
    State(state): State<ControlApiState>,
    Extension(identity): Extension<AccessTokenView>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    if !identity.grants.allows_card(&id) {
        return Err(forbidden_card());
    }
    let _settings = state.hedging_runtime.lock_card_settings().await;
    let (stored, revision) = state
        .control_state
        .load_card_version(&id)
        .await
        .map_err(map_control_state_error)?
        .ok_or_else(card_not_found)?;
    let current = state.hedging_runtime.current_record(&id).await;
    let saved = &stored.state.hedging;
    let live = current
        .as_ref()
        .map_or(saved, |record| &record.state.hedging);
    let closing = saved.is_manual_close() || live.is_manual_close();
    let status = if closing {
        arb_domain::HedgingStatus::ReduceOnly
    } else {
        live.status
    };
    let quantity = if closing {
        rust_decimal::Decimal::ZERO
    } else {
        live.quantity
    };
    let projection = Json(json!({
        "id": id,
        "status": status,
        "quantity": quantity.to_string(),
        "closing": closing,
        "stopped": state.hedging_runtime.card_stopped(&id).await,
    }));
    Ok(with_etag(projection.into_response(), &id, revision))
}

fn required_header<'a>(
    headers: &'a HeaderMap,
    name: &str,
    code: &'static str,
    max_len: usize,
) -> Result<&'a str, ApiError> {
    let mut all = headers.get_all(name).iter();
    let value = all.next().ok_or_else(|| {
        ApiError::new(
            StatusCode::PRECONDITION_REQUIRED,
            code,
            format!("必須提供 {name}。"),
        )
    })?;
    value
        .to_str()
        .ok()
        .filter(|value| {
            all.next().is_none()
                && !value.is_empty()
                && value.len() <= max_len
                && value.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .ok_or_else(|| ApiError::bad_request("invalid_command_header", format!("{name} 無效。")))
}

fn accepted(card_id: &str, receipt: &CardCommandReceipt) -> Response {
    with_etag(
        (
            StatusCode::ACCEPTED,
            Json(json!({"command_id": receipt.command_id})),
        )
            .into_response(),
        card_id,
        receipt.revision,
    )
}

fn unknown() -> ApiError {
    ApiError::conflict(
        "command_outcome_unknown",
        "命令結果未知。相同命令鍵不會重新派送。",
    )
}

fn map_command_error(error: CardCommandError) -> ApiError {
    match error {
        CardCommandError::Storage(ControlStateError::NotFound(_)) => card_not_found(),
        CardCommandError::Storage(
            ControlStateError::InvalidRequest(_) | ControlStateError::Conflict(_),
        )
        | CardCommandError::Unavailable(_) => {
            ApiError::conflict("card_command_unavailable", "目前卡片狀態無法受理命令。")
        }
        CardCommandError::Storage(error) => map_control_state_error(error),
        CardCommandError::Closing => map_control_state_error(ControlStateError::CardClosing),
        CardCommandError::RebalanceQueued => {
            ApiError::conflict("rebalance_already_queued", "卡片已有待消費的再平衡。")
        }
        CardCommandError::OutcomeUnknown => unknown(),
    }
}

impl CommandState {
    async fn receipt(
        &self,
        request: &CardCommandRequest,
    ) -> Result<Option<CardCommandReceipt>, ApiError> {
        let lookup = || {
            self.api.control_state.card_command_receipt(
                &request.token_id,
                &request.key,
                request.now_ms,
            )
        };
        let Some(mut receipt) = lookup().await.map_err(map_control_state_error)? else {
            return Ok(None);
        };
        if receipt.fingerprint != request.fingerprint {
            return Err(ApiError::conflict(
                "idempotency_key_reused",
                "此命令鍵已用於其他請求。",
            ));
        }
        if receipt.pending {
            let active = self
                .active
                .lock()
                .expect("command slot poisoned")
                .as_deref()
                == Some(receipt.command_id.as_str());
            if active {
                return Err(ApiError::conflict("command_in_progress", "命令仍在處理。"));
            }
            // The receipt may have been finalized after the first read and before the
            // in-process marker was removed. Re-read after observing the removed marker.
            receipt = lookup()
                .await
                .map_err(map_control_state_error)?
                .filter(|latest| latest.command_id == receipt.command_id && !latest.pending)
                .ok_or_else(unknown)?;
        }
        Ok(Some(receipt))
    }

    async fn admit(
        &self,
        mut request: CardCommandRequest,
        if_match: String,
    ) -> Result<Response, ApiError> {
        let _guard = self.api.reset_cleanup.lock_mutations().await;
        if !self
            .api
            .access_tokens
            .has_active_scope(&request.token_id, AccessTokenScope::CommandCards)
            .await
            .map_err(map_access_token_service_error)?
        {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid_bearer",
                "需要有效的訪問令牌。",
            ));
        }
        request.now_ms = unix_timestamp_ns().map_err(ApiError::internal)? / 1_000_000;
        if let Some(receipt) = self.receipt(&request).await? {
            if !request.action.is_rebalance()
                && !trading_reset_api::blocks_card_write(&self.api).await
            {
                self.api
                    .hedging_runtime
                    .recover_card_settings(&request.card_id, receipt.revision)
                    .await;
            }
            return Ok(accepted(&request.card_id, &receipt));
        }
        if trading_reset_api::blocks_card_write(&self.api).await {
            return Err(ApiError::conflict(
                "reset_in_progress",
                "全賬戶清理尚未完成。",
            ));
        }

        let id = request.card_id.clone();
        let (_, revision) = self
            .api
            .control_state
            .load_card_version(&id)
            .await
            .map_err(map_control_state_error)?
            .ok_or_else(card_not_found)?;
        if settings_etag(&id, revision) != if_match {
            return Err(map_control_state_error(
                ControlStateError::StaleCardSettings,
            ));
        }
        request.expected_revision = revision;
        *self.active.lock().expect("command slot poisoned") = Some(request.command_id.clone());
        let _active = ActiveCommand(&self.active);
        let receipt = self
            .api
            .hedging_runtime
            .execute_card_command(request)
            .await
            .map_err(map_command_error)?;
        Ok(accepted(&id, &receipt))
    }
}

struct ActiveCommand<'a>(&'a Mutex<Option<String>>);

impl Drop for ActiveCommand<'_> {
    fn drop(&mut self) {
        *self.0.lock().expect("command slot poisoned") = None;
    }
}

fn command_fingerprint(id: &str, action: CardCommand, if_match: &str) -> Result<String, ApiError> {
    let canonical = serde_json::to_vec(&(id, action, if_match))
        .map_err(|error| ApiError::internal(error.into()))?;
    Ok(format!("{:x}", Sha256::digest(canonical)))
}

async fn command(
    State(state): State<CommandState>,
    Extension(identity): Extension<AccessTokenView>,
    Path(id): Path<String>,
    headers: HeaderMap,
    payload: Result<Json<CardCommand>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, ApiError> {
    if !identity.grants.allows_command_card(&id) {
        return Err(forbidden_card());
    }
    let key = required_header(&headers, "idempotency-key", "idempotency_key_required", 128)?;
    let if_match = required_header(&headers, "if-match", "if_match_required", 128)?;
    let Json(action) = payload
        .map_err(|_| ApiError::bad_request("invalid_card_command", "卡片命令或參數無效。"))?;
    let request = CardCommandRequest {
        token_id: identity.id,
        key: key.to_owned(),
        fingerprint: command_fingerprint(&id, action, if_match)?,
        command_id: random_resource_id().map_err(ApiError::internal)?,
        card_id: id,
        action,
        expected_revision: 0,
        now_ms: unix_timestamp_ns().map_err(ApiError::internal)? / 1_000_000,
    };
    // Probe before waiting on the mutation guard so an in-flight dispatch is observable.
    // Known outcomes are re-read under the guard before optionally resuming runtime installation.
    if let Some(receipt) = state.receipt(&request).await?
        && request.action.is_rebalance()
    {
        return Ok(accepted(&request.card_id, &receipt));
    }
    let if_match = if_match.to_owned();
    // Once admitted, disconnecting the HTTP client must not cancel the durable handoff.
    tokio::spawn(async move { state.admit(request, if_match).await })
        .await
        .map_err(|error| ApiError::internal(error.into()))?
}

#[cfg(test)]
#[path = "core_card_commands_tests.rs"]
mod tests;

#[cfg(test)]
mod validation_tests {
    use super::*;

    #[test]
    fn command_preconditions_require_one_header_each() {
        let mut headers = HeaderMap::new();
        assert_eq!(
            required_header(&headers, "if-match", "if_match_required", 128)
                .unwrap_err()
                .status,
            StatusCode::PRECONDITION_REQUIRED
        );
        let tag = settings_etag("card", 2);
        assert_ne!(tag, settings_etag("card", 3));
        assert_ne!(tag, settings_etag("another", 2));
        headers.append(header::IF_MATCH, HeaderValue::from_str(&tag).unwrap());
        assert_eq!(
            required_header(&headers, "if-match", "if_match_required", 128).unwrap(),
            tag
        );
        headers.append(header::IF_MATCH, HeaderValue::from_static("\"other\""));
        assert_eq!(
            required_header(&headers, "if-match", "if_match_required", 128)
                .unwrap_err()
                .status,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn command_payload_accepts_only_the_four_actions_and_rebalance_modes() {
        for value in [
            json!({"action": "enable"}),
            json!({"action": "disable"}),
            json!({"action": "close"}),
            json!({"action": "rebalance", "mode": "fill"}),
            json!({"action": "rebalance", "mode": "reduce"}),
        ] {
            assert!(serde_json::from_value::<CardCommand>(value).is_ok());
        }
        for value in [
            json!({"action": "open"}),
            json!({"action": "rebalance"}),
            json!({"action": "rebalance", "mode": "open"}),
            json!({"action": "close", "quantity": 1}),
        ] {
            assert!(
                serde_json::from_value::<CardCommand>(value.clone()).is_err(),
                "{value}"
            );
        }
    }
}
