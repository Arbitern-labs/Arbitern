//! Bybit Trade WebSocket 的无状态认证、请求封装和 ACK 解码辅助。
//! 产品执行模块传入已经编码好的订单 args，并各自构造独占的 RPC client；本模块只负责认证、
//! `order.create` envelope 和原始 ACK/传输错误归一，不保存产品、订单或连接生命周期状态。

use crate::shared::private::{
    BybitCredentials, DEFAULT_RECV_WINDOW_MS, order_rejection, sign_payload, unix_millis,
};
use adapter_polling::broker::{BYBIT_BROKER_ID, BYBIT_REFERER_HEADER};
use adapter_polling::websocket_rpc::{
    Config as RpcConfig, Error as RpcError, Handshake, Heartbeat, WebSocketRpcClient,
};
use arb_domain::SubmitOrder;
use arb_ports::OrderExecutionError;
use serde_json::{Value, json};
use std::time::Duration;

pub(crate) const ORDER_WS_URL: &str = "wss://stream.bybit.com/v5/trade";

/// Builds one product-owned authenticated RPC client.
pub(crate) fn order_worker(
    url: impl Into<String>,
    credentials: &BybitCredentials,
) -> WebSocketRpcClient {
    let handshake_credentials = credentials.clone();
    let handshake = Handshake::new(
        move || {
            let expires = unix_millis()
                .map_err(|error| format!("Bybit auth clock unavailable: {error:?}"))?
                .saturating_add(1_000);
            let payload = format!("GET/realtime{expires}");
            let signature = sign_payload(handshake_credentials.api_secret(), &payload)
                .map_err(|error| format!("Bybit auth signing failed: {error:?}"))?;
            let req_id = format!("auth-{expires}");
            let frame = json!({
                "reqId": req_id,
                "op": "auth",
                "args": [handshake_credentials.api_key(), expires, signature],
            })
            .to_string();
            Ok((req_id, frame))
        },
        |value| {
            if value.get("retCode").and_then(Value::as_i64) == Some(0) {
                Ok(())
            } else {
                Err(format!(
                    "Bybit auth rejected: {}",
                    value
                        .get("retMsg")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown Bybit authentication rejection")
                ))
            }
        },
    );
    WebSocketRpcClient::with_handshake(
        url.into(),
        RpcConfig {
            connect_timeout: Duration::from_secs(5),
            acknowledgement_timeout: Duration::from_secs(10),
            heartbeat_interval: Duration::from_secs(20),
            heartbeat: Heartbeat::Text(r#"{"op":"ping"}"#.into()),
        },
        handshake,
    )
}

pub(crate) fn order_create_frame(req_id: &str, timestamp: u64, args: &Value) -> String {
    json!({
        "reqId": req_id,
        "header": {
            "X-BAPI-TIMESTAMP": timestamp.to_string(),
            "X-BAPI-RECV-WINDOW": DEFAULT_RECV_WINDOW_MS.to_string(),
            BYBIT_REFERER_HEADER: BYBIT_BROKER_ID,
        },
        "op": "order.create",
        "args": [args],
    })
    .to_string()
}

pub(crate) fn map_rpc_error(error: RpcError, order: &SubmitOrder) -> OrderExecutionError {
    match error {
        RpcError::Transport(detail) => OrderExecutionError::Transport(detail),
        RpcError::Sent(detail) => OrderExecutionError::indeterminate(order, detail),
    }
}

pub(crate) fn parse_order_create_response(
    value: &Value,
    order: &SubmitOrder,
) -> Result<Value, OrderExecutionError> {
    let ret_code = value
        .get("retCode")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "Bybit websocket response has no retCode")
        })?;
    if ret_code != 0 {
        return Err(order_rejection(
            200,
            ret_code.to_string(),
            value
                .get("retMsg")
                .and_then(Value::as_str)
                .unwrap_or("unknown Bybit websocket rejection")
                .to_owned(),
        ));
    }
    value.get("data").cloned().ok_or_else(|| {
        OrderExecutionError::indeterminate(order, "Bybit websocket response has no data")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        ClientOrderId, MarketType, OrderSide, OrderType, PositionSide, TimeInForce, Venue,
    };
    use rust_decimal::Decimal;

    fn order() -> SubmitOrder {
        SubmitOrder {
            order_type: OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Bybit,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("bybit-ws-test").unwrap(),
        }
    }

    #[test]
    fn classifies_documented_balance_rejection_and_preserves_unknown_ack_errors() {
        let order = order();
        assert!(matches!(
            parse_order_create_response(
                &json!({
                    "retCode": 110_007,
                    "retMsg": "Available balance is insufficient",
                }),
                &order,
            ),
            Err(OrderExecutionError::InsufficientFunds { code, message })
                if code == "110007" && message == "Available balance is insufficient"
        ));
        assert!(matches!(
            parse_order_create_response(
                &json!({"retCode": 110_999, "retMsg": "unknown"}),
                &order,
            ),
            Err(OrderExecutionError::Rejected { code, .. }) if code == "110999"
        ));
    }
}
