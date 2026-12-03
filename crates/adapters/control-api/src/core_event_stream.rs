//! Core v1 event stream transport.
//!
//! Authorizes a fixed subject set before upgrade and applies that set throughout replay and live
//! delivery. The Engine owns judgement, event order and cursor validity.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use arb_domain::{AccessTokenScope, AccessTokenView};
use arb_engine_core::{
    AccessTokenService, CardPriceAlertEvent,
    core_events::{CoreEvent, EventStream, EventSubject, EventSubscription, Judgement},
};
use axum::{
    Extension, Router,
    extract::{
        RawQuery, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    middleware,
    response::Response,
    routing::get,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::{
    ApiError,
    core_bearer::{CoreBearerAuth, require_core_bearer},
    core_market_stream::StreamRuntime,
};

const SUBJECT_LIMIT: usize = 64;
const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(200);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct StreamState {
    events: EventStream,
    tokens: Arc<AccessTokenService>,
    runtime: StreamRuntime,
}

pub(super) fn router(
    events: EventStream,
    tokens: Arc<AccessTokenService>,
    runtime: StreamRuntime,
) -> Router {
    Router::new()
        .route("/events/stream", get(upgrade))
        .route_layer(middleware::from_fn_with_state(
            CoreBearerAuth {
                tokens: tokens.clone(),
                required_scope: AccessTokenScope::ReadEvents,
            },
            require_core_bearer,
        ))
        .with_state(StreamState {
            events,
            tokens,
            runtime,
        })
}

#[derive(Default)]
struct Filters {
    card_ids: BTreeSet<String>,
    symbols: BTreeSet<String>,
    self_check: bool,
    cursor: Option<String>,
}

impl Filters {
    fn authorize(raw: &str, identity: &AccessTokenView) -> Result<Self, ApiError> {
        let invalid = || {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_event_subscription",
                "請指定 1 到 64 個事件主體及至多一個游標。",
            )
        };
        if raw.len() > 16 * 1024 {
            return Err(invalid());
        }
        let mut filters = Self::default();
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            if value.is_empty() {
                return Err(invalid());
            }
            match key.as_ref() {
                "card_id" => {
                    filters.card_ids.insert(value.into_owned());
                }
                "symbol" => {
                    filters.symbols.insert(value.into_owned());
                }
                "self_check" if value == "true" && !filters.self_check => {
                    filters.self_check = true;
                }
                "cursor" if filters.cursor.is_none() => filters.cursor = Some(value.into_owned()),
                _ => return Err(invalid()),
            }
        }
        let subjects =
            filters.card_ids.len() + filters.symbols.len() + usize::from(filters.self_check);
        if !(1..=SUBJECT_LIMIT).contains(&subjects) {
            return Err(invalid());
        }
        if (!filters.card_ids.is_empty()
            && (!identity.scopes.contains(&AccessTokenScope::ReadCards)
                || !filters
                    .card_ids
                    .iter()
                    .all(|id| identity.grants.allows_card(id))))
            || !filters
                .symbols
                .iter()
                .all(|symbol| identity.grants.allows_symbol(symbol))
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "event_subject_forbidden",
                "訪問令牌未獲授權訂閱全部指定主體。",
            ));
        }
        if filters.self_check && !identity.scopes.contains(&AccessTokenScope::ReadSelfCheck) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "event_subject_forbidden",
                "訪問令牌未獲授權訂閱自檢完成事件。",
            ));
        }
        Ok(filters)
    }

    fn includes(&self, subject: &EventSubject) -> bool {
        match subject {
            EventSubject::Card { card_id } => self.card_ids.contains(card_id),
            EventSubject::Instrument { symbol } => self.symbols.contains(symbol),
            EventSubject::MarketProduct => false,
            EventSubject::SelfCheck => self.self_check,
        }
    }
}

async fn upgrade(
    State(state): State<StreamState>,
    Extension(identity): Extension<AccessTokenView>,
    RawQuery(query): RawQuery,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let filters = Filters::authorize(query.as_deref().unwrap_or_default(), &identity)?;
    let mut revocations = state.tokens.subscribe_revocations();
    if !state
        .tokens
        .has_active_scope(&identity.id, AccessTokenScope::ReadEvents)
        .await
        .map_err(super::map_access_token_service_error)?
    {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_bearer",
            "訪問令牌已撤銷。",
        ));
    }
    let slot = state.runtime.open_event_slot(identity.id.clone())?;
    let task = state.runtime.session_token();
    let shutdown = state.runtime.shutdown_token();
    let subscription = state.events.subscribe(filters.cursor.as_deref());
    Ok(ws
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            let _task = task;
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {}
                () = revoked(&mut revocations, &identity.id) => {}
                () = serve(socket, subscription.ok(), filters) => {}
            }
        }))
}

async fn revoked(revocations: &mut broadcast::Receiver<String>, identity: &str) {
    while let Ok(id) = revocations.recv().await {
        if id == identity {
            return;
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ControlFrame<'a> {
    Checkpoint { cursor: &'a str },
    ResyncRequired,
}

#[derive(Serialize)]
struct EventFrame<'a> {
    id: &'a str,
    cursor: &'a str,
    occurred_at_ms: i64,
    #[serde(rename = "type")]
    kind: &'static str,
    subject: Value,
    data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    notification_lines: Option<&'a [String]>,
}

fn event_subject(subject: &EventSubject) -> Value {
    match subject {
        EventSubject::Card { card_id } => json!({ "card_id": card_id }),
        EventSubject::Instrument { symbol } => json!({ "symbol": symbol }),
        EventSubject::MarketProduct => json!({}),
        EventSubject::SelfCheck => json!({ "self_check": true }),
    }
}

fn event_frame(event: &CoreEvent) -> EventFrame<'_> {
    let (kind, data) = match &event.judgement {
        Judgement::Threshold {
            threshold_id,
            limit,
            unit,
        } => (
            "card.threshold.triggered",
            json!({ "threshold_id": threshold_id, "limit": limit.to_string(), "unit": unit }),
        ),
        Judgement::DataAnomaly { anomaly, cleared } => {
            let mut data = json!(anomaly);
            data["cleared"] = json!(cleared);
            ("market.data_anomaly", data)
        }
        Judgement::PriceAlert(alert) => ("card.price_alert.triggered", price_alert(alert)),
        Judgement::Risk {
            block_open,
            force_reduce,
            reason_code,
        } => (
            "card.risk.changed",
            json!({ "block_open": block_open, "force_reduce": force_reduce, "reason_code": reason_code }),
        ),
        Judgement::StopLoss {
            triggered_at_ms,
            value,
            limit,
            unit,
        } => (
            "card.stop_loss.triggered",
            json!({ "triggered_at_ms": triggered_at_ms, "value": value.to_string(), "limit": limit.to_string(), "unit": unit }),
        ),
        Judgement::FxBlocked {
            base,
            quote,
            reason_code,
        }
        | Judgement::FxCleared {
            base,
            quote,
            reason_code,
        } => (
            if matches!(event.judgement, Judgement::FxBlocked { .. }) {
                "card.fx.blocked"
            } else {
                "card.fx.cleared"
            },
            json!({ "base": base, "quote": quote, "reason_code": reason_code }),
        ),
        Judgement::Halted { trading_status } | Judgement::Resumed { trading_status } => (
            if matches!(event.judgement, Judgement::Halted { .. }) {
                "instrument.halted"
            } else {
                "instrument.resumed"
            },
            json!({ "trading_status": trading_status }),
        ),
        Judgement::ExecutionFailed {
            leg,
            phase,
            reason_code,
        } => (
            "card.execution.failed",
            json!({ "leg": leg, "phase": phase, "reason_code": reason_code }),
        ),
        Judgement::StopTrade {
            stopped,
            reason_code,
        } => (
            "card.stop_trade.changed",
            json!({ "stopped": stopped, "reason_code": reason_code }),
        ),
        Judgement::SelfCheckCompleted {
            run_id,
            failed_checks,
            venues_failed,
        } => (
            "selfcheck.completed",
            self_check_payload(run_id, *failed_checks, venues_failed),
        ),
    };
    EventFrame {
        id: &event.id,
        cursor: &event.cursor,
        occurred_at_ms: event.occurred_at_ms,
        kind,
        subject: event_subject(&event.subject),
        data,
        notification_lines: event.notification_lines.as_deref(),
    }
}

fn self_check_payload(
    run_id: &str,
    failed_checks: usize,
    venues_failed: &[arb_domain::Venue],
) -> Value {
    json!({
        "run_id": run_id,
        "status": if failed_checks == 0 { "pass" } else { "fail" },
        "failed_checks": failed_checks,
        "venues_failed": venues_failed,
    })
}

fn price_alert(alert: &CardPriceAlertEvent) -> Value {
    match alert {
        CardPriceAlertEvent::PriceChange {
            open_change_percent,
            close_change_percent,
            limit,
            unit,
        } => json!({
            "kind": "price_change",
            "a_change_pct": open_change_percent.map(|value| value.to_string()),
            "b_change_pct": close_change_percent.map(|value| value.to_string()),
            "limit": limit.to_string(),
            "unit": unit,
        }),
        CardPriceAlertEvent::Greater {
            value, limit, unit, ..
        }
        | CardPriceAlertEvent::Less {
            value, limit, unit, ..
        } => json!({
            "kind": if matches!(alert, CardPriceAlertEvent::Greater { .. }) { "greater" } else { "less" },
            "value": value.to_string(),
            "limit": limit.to_string(),
            "unit": unit,
        }),
    }
}

async fn send(socket: &mut WebSocket, frame: &impl Serialize) -> bool {
    let Ok(json) = serde_json::to_string(frame) else {
        return false;
    };
    matches!(
        tokio::time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(json.into()))).await,
        Ok(Ok(()))
    )
}

async fn serve(mut socket: WebSocket, subscription: Option<EventSubscription>, filters: Filters) {
    let Some(mut subscription) = subscription else {
        send(&mut socket, &ControlFrame::ResyncRequired).await;
        return;
    };
    let mut sent_cursor = subscription.cursor().to_owned();
    if !send(
        &mut socket,
        &ControlFrame::Checkpoint {
            cursor: &sent_cursor,
        },
    )
    .await
    {
        return;
    }
    let mut checkpoint = tokio::time::interval_at(
        tokio::time::Instant::now() + CHECKPOINT_INTERVAL,
        CHECKPOINT_INTERVAL,
    );
    checkpoint.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                if !matches!(incoming, Some(Ok(Message::Ping(_) | Message::Pong(_)))) {
                    return;
                }
            }
            next = subscription.next() => match next {
                Ok(Some(event)) if filters.includes(&event.subject) => {
                    if !send(&mut socket, &event_frame(&event)).await { return; }
                    sent_cursor.clone_from(&event.cursor);
                }
                Ok(Some(_)) => {}
                Ok(None) => return,
                Err(_) => {
                    send(&mut socket, &ControlFrame::ResyncRequired).await;
                    return;
                }
            },
            _ = checkpoint.tick() => {
                let cursor = subscription.cursor();
                if cursor != sent_cursor {
                    if !send(&mut socket, &ControlFrame::Checkpoint { cursor }).await { return; }
                    sent_cursor.clear();
                    sent_cursor.push_str(cursor);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_display_lines_are_additive_to_the_instrument_event() {
        let event = CoreEvent {
            id: "fixture".into(),
            cursor: "position".into(),
            occurred_at_ms: 12,
            subject: EventSubject::Instrument {
                symbol: "binance:spot:BTCUSDT".into(),
            },
            notification_lines: Some(vec!["合约已停止交易：BTCUSDT（交易所状态 HALTED）".into()]),
            judgement: Judgement::Halted {
                trading_status: arb_domain::InstrumentTradingStatus::Halted,
            },
        };
        let wire = serde_json::to_value(event_frame(&event)).unwrap();
        assert_eq!(wire["type"], "instrument.halted");
        assert_eq!(wire["data"]["trading_status"], "halted");
        assert_eq!(
            wire["notification_lines"],
            json!(["合约已停止交易：BTCUSDT（交易所状态 HALTED）"])
        );
    }

    #[test]
    fn event_envelope_uses_fixed_point_strings() {
        use rust_decimal::Decimal;
        let event = CoreEvent {
            id: "fixture".to_owned(),
            cursor: "position".to_owned(),
            occurred_at_ms: 12,
            subject: EventSubject::Card {
                card_id: "card-id".to_owned(),
            },
            notification_lines: None,
            judgement: Judgement::StopLoss {
                triggered_at_ms: 12,
                value: Decimal::new(13, 1),
                limit: Decimal::ONE,
                unit: "bps",
            },
        };
        assert_eq!(
            serde_json::to_value(event_frame(&event)).unwrap(),
            json!({
                "id": "fixture",
                "cursor": "position",
                "occurred_at_ms": 12,
                "type": "card.stop_loss.triggered",
                "subject": { "card_id": "card-id" },
                "data": { "triggered_at_ms": 12, "value": "1.3", "limit": "1", "unit": "bps" },
            })
        );
    }

    #[test]
    fn self_check_completion_derives_status_and_uses_dedicated_subject() {
        let event = CoreEvent {
            id: "fixture".to_owned(),
            cursor: "position".to_owned(),
            occurred_at_ms: 12,
            subject: EventSubject::SelfCheck,
            notification_lines: None,
            judgement: Judgement::SelfCheckCompleted {
                run_id: "run-1".to_owned(),
                failed_checks: 2,
                venues_failed: vec![arb_domain::Venue::Binance, arb_domain::Venue::Okx],
            },
        };
        let wire = serde_json::to_value(event_frame(&event)).unwrap();
        assert_eq!(wire["type"], "selfcheck.completed");
        assert_eq!(wire["subject"], json!({ "self_check": true }));
        assert_eq!(
            wire["data"],
            json!({
                "run_id": "run-1",
                "status": "fail",
                "failed_checks": 2,
                "venues_failed": ["binance", "okx"],
            })
        );
    }
}
