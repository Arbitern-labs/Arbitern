//! 控制面 WebSocket：策略投影、Exchange Fill 和 Exchange Alert 实时流。只负责连接生命周期与线协议编码。

use super::{
    ApiError, Arc, ControlApiState, ControlProjection, Deserialize, ExchangeAlert,
    ExchangeAlertStreamView, ExchangeFillEvent, ExchangeFillStreamView, HedgingLeg, IntoResponse,
    LedgerService, Message, Query, Result, State, WebSocket, WebSocketUpgrade, broadcast, json,
    load_record_views, raw_fill_item_view,
};

pub(super) async fn exchange_fill_stream(
    State(state): State<ControlApiState>,
    upgrade: WebSocketUpgrade,
) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| exchange_fill_socket(socket, state))
}

pub(super) async fn exchange_fill_socket(mut socket: WebSocket, state: ControlApiState) {
    let mut fills = state.exchange_events.subscribe_fills().await;
    while let Some(event) = fills.recv().await {
        let view = match exchange_fill_stream_view(&state, event).await {
            Ok(view) => view,
            Err(error) => {
                tracing::warn!(message = %error.message, "global exchange fill could not be encoded");
                continue;
            }
        };
        let payload = match serde_json::to_string(&view) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(%error, "global exchange fill could not be serialized");
                continue;
            }
        };
        if socket.send(Message::Text(payload.into())).await.is_err() {
            return;
        }
    }
}

pub(super) async fn exchange_fill_stream_view(
    state: &ControlApiState,
    event: ExchangeFillEvent,
) -> Result<ExchangeFillStreamView, ApiError> {
    let pair_name = exchange_pair_name(state, &event.leg).await;
    let leg = event.leg.try_into()?;
    let reason = event.fill.cause.into();
    let fill = raw_fill_item_view(state, event.fill, reason).await?;
    Ok(ExchangeFillStreamView {
        fill,
        leg,
        pair_name,
    })
}

pub(super) async fn exchange_alert_stream(
    State(state): State<ControlApiState>,
    upgrade: WebSocketUpgrade,
) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| exchange_alert_socket(socket, state))
}

pub(super) async fn exchange_alert_socket(mut socket: WebSocket, state: ControlApiState) {
    let mut alerts = state.exchange_events.subscribe_alerts().await;
    while let Some(event) = alerts.recv().await {
        let view = match exchange_alert_stream_view(&state, event).await {
            Ok(view) => view,
            Err(error) => {
                tracing::warn!(message = %error.message, "exchange alert could not be encoded");
                continue;
            }
        };
        let payload = match serde_json::to_string(&view) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(%error, "exchange alert could not be serialized");
                continue;
            }
        };
        if socket.send(Message::Text(payload.into())).await.is_err() {
            return;
        }
    }
}

pub(super) async fn exchange_alert_stream_view(
    state: &ControlApiState,
    event: ExchangeAlert,
) -> Result<ExchangeAlertStreamView, ApiError> {
    let pair_name = exchange_pair_name(state, &event.leg).await;
    Ok(ExchangeAlertStreamView {
        leg: event.leg.try_into()?,
        stage: event.stage,
        reason: event.reason,
        timestamp: event.timestamp_ms,
        pair_name,
    })
}

pub(super) async fn exchange_pair_name(
    state: &ControlApiState,
    leg: &HedgingLeg,
) -> Option<String> {
    state
        .pair_catalog
        .get(leg.venue, leg.market_type, &leg.instrument)
        .await
        .map(|pair| pair.name)
}

pub(super) async fn control_stream(
    State(state): State<ControlApiState>,
    Query(query): Query<StreamQuery>,
    upgrade: WebSocketUpgrade,
) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| {
        stream_socket(socket, state.projection, state.ledger, query.after)
    })
}

#[derive(Debug, Deserialize)]
pub(super) struct StreamQuery {
    after: Option<u64>,
}

pub(super) async fn stream_socket(
    mut socket: WebSocket,
    projection: Arc<ControlProjection>,
    ledger: LedgerService,
    after: Option<u64>,
) {
    // 先订阅广播，再读取同一投影的权威快照。快照锁释放前发生的事件已经包含在快照中，
    // 锁释放后的事件则排队等待发送；客户端按 revision 忽略前一类重复事件，因此 HTTP
    // bootstrap 与 WebSocket 之间不再存在会反复触发 snapshot_required 的竞态窗口。
    let mut events = projection.events.subscribe();
    if let Some(after) = after {
        // 兼容仍从 Service Worker 缓存加载的旧 PWA：旧客户端先读取 HTTP bootstrap，
        // 再以精确 revision 接流。新版客户端不带 after，直接走下方无窗口握手。
        let revision = projection.revision().await;
        if after != revision {
            let payload = json!({"type":"snapshot_required","revision":revision}).to_string();
            let _ = socket.send(Message::Text(payload.into())).await;
            return;
        }
    } else {
        let mut bootstrap = projection.bootstrap().await;
        let Ok(records) = load_record_views(&ledger).await else {
            return;
        };
        bootstrap.records = records;
        let payload = json!({"type":"snapshot","data":bootstrap}).to_string();
        if socket.send(Message::Text(payload.into())).await.is_err() {
            return;
        }
    }
    loop {
        match events.recv().await {
            Ok(payload) => {
                if socket.send(Message::Text(payload.into())).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let revision = projection.revision().await;
                let payload = json!({"type":"snapshot_required","revision":revision}).to_string();
                let _ = socket.send(Message::Text(payload.into())).await;
                break;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}
