//! 运行 Kraken 认证的 Spot 或 Futures 私有 WebSocket 账户流。
//! 凭据、市场身份和取消令牌驱动统一余额、仓位、订单和成交事件写入 sink，直到生命周期结束。
//! Futures `open_positions.balance` 的原生符号保留为 `OneWay` 净方向；Spot 现金仍不设置净方向。REST 快照、历史查询和订单提交明确不属于本模块。
use super::account::KrakenPrivateAccountClient;
use crate::shared::{assets::normalize_asset, credentials::KrakenCredentials};
use adapter_polling::websocket::{IDLE_TIMEOUT, send as send_ws};
use arb_domain::{
    AccountBalance, AccountEvent, AccountOrderCause, AccountOrderKey, AccountOrderUpdate,
    AccountPosition, AccountSnapshotRequest, BalanceKey, LiquidityRole, MarketType, OrderSide,
    OrderStatus, PositionKey, PositionSide, TradeFill, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha512};
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

type HmacSha512 = Hmac<Sha512>;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

// 1. 校验产品身份并取得认证连接；2. 本次会话独占认证、心跳与事件投递，等待可取消。
// 3. 会话结束后最多等待 1 秒 Close，返回给 Supervisor；重连和上层停机 join 由 Supervisor 持有。
pub(crate) async fn run(
    client: &KrakenPrivateAccountClient,
    market_type: MarketType,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    validate(&request, market_type)?;
    if market_type == MarketType::Spot {
        run_spot(client, request, sink, shutdown).await
    } else {
        run_futures(client.credentials(), market_type, request, sink, shutdown).await
    }
}

async fn run_spot(
    client: &KrakenPrivateAccountClient,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    let token = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = client.websocket_token() => result?,
    };
    let connect = tokio::time::timeout(
        CONNECT_TIMEOUT,
        connect_async("wss://ws-auth.kraken.com/v2"),
    );
    let (mut socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => result
            .map_err(|_| AccountDataError::Transport("Kraken Spot private WS connect timed out".into()))?
            .map_err(transport)?,
    };

    let result = shutdown.run_until_cancelled(async {
        for params in [
            json!({"channel":"executions","token":token,"snap_orders":false,"snap_trades":false}),
            json!({"channel":"balances","token":token,"snapshot":true}),
        ] {
            send_ws(&mut socket, Message::Text(
                    json!({"method":"subscribe","params":params})
                        .to_string()
                        .into(),
                ))
                .await
                .map_err(transport)?;
        }
        read_loop(
            &mut socket,
            &request,
            MarketType::Spot,
            sink,
            shutdown.clone(),
            None,
        )
        .await
    }).await.unwrap_or(Ok(()));
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}

async fn run_futures(
    credentials: &KrakenCredentials,
    market_type: MarketType,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    let connect = tokio::time::timeout(
        CONNECT_TIMEOUT,
        connect_async("wss://futures.kraken.com/ws/v1"),
    );
    let (mut socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => result
            .map_err(|_| AccountDataError::Transport("Kraken Futures private WS connect timed out".into()))?
            .map_err(transport)?,
    };

    let result = shutdown
        .run_until_cancelled(async {
            send_ws(
                &mut socket,
                Message::Text(
                    json!({"event":"challenge","api_key":credentials.futures_api_key()})
                        .to_string()
                        .into(),
                ),
            )
            .await
            .map_err(transport)?;
            read_loop(
                &mut socket,
                &request,
                market_type,
                sink,
                shutdown.clone(),
                Some(credentials),
            )
            .await
        })
        .await
        .unwrap_or(Ok(()));
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}

async fn read_loop<S>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
    futures_credentials: Option<&KrakenCredentials>,
) -> Result<(), AccountDataError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let idle = tokio::time::sleep(IDLE_TIMEOUT);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            () = &mut idle => return Err(AccountDataError::Transport("Kraken private WS idle timed out".into())),
            _ = heartbeat.tick() => send_ws(socket, Message::Ping(Vec::new().into())).await.map_err(transport)?,
            () = shutdown.cancelled() => { return Ok(()); }
            message = socket.next() => {
                idle.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                match message {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(&text).map_err(|error| AccountDataError::Transport(format!("invalid Kraken private JSON: {error}")))?;
                    if let (Some(credentials), Some(challenge)) = (futures_credentials, value.get("message").and_then(Value::as_str).filter(|_| value.get("event").and_then(Value::as_str) == Some("challenge"))) {
                        let signed = sign_challenge(credentials, challenge)?;
                        for feed in ["open_positions", "fills", "open_orders"] {
                            send_ws(socket, Message::Text(json!({"event":"subscribe","feed":feed,"api_key":credentials.futures_api_key(),"original_challenge":challenge,"signed_challenge":signed}).to_string().into())).await.map_err(transport)?;
                        }
                        continue;
                    }
                    for event in parse(&value, request, market_type)? { sink.apply_account_event(event).await?; }
                }
                Some(Ok(Message::Ping(payload))) => send_ws(socket, Message::Pong(payload)).await.map_err(transport)?,
                Some(Ok(Message::Close(_))) | None => return Err(AccountDataError::UnexpectedStreamEnd),
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(transport(error)),
                }
            }
        }
    }
}

pub(crate) fn parse(
    value: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    if value.get("success").and_then(Value::as_bool) == Some(false)
        || matches!(
            value.get("event").and_then(Value::as_str),
            Some("error" | "alert")
        )
    {
        return Err(AccountDataError::Transport(
            "Kraken private WS rejected request".into(),
        ));
    }
    if market_type == MarketType::Spot {
        parse_spot(value, request)
    } else {
        parse_futures(value, request, market_type)
    }
}

fn parse_spot(
    value: &Value,
    request: &AccountSnapshotRequest,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let Some(channel) = value.get("channel").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    if !matches!(channel, "balances" | "executions") {
        return Ok(Vec::new());
    }
    let rows = value.get("data").and_then(Value::as_array).ok_or_else(|| {
        AccountDataError::Transport("Kraken Spot private event has no data array".into())
    })?;
    let mut events = Vec::new();
    if channel == "balances" {
        for row in rows {
            let asset = text(row, "asset")?;
            let total = if let Some(wallets) = row.get("wallets").and_then(Value::as_array) {
                wallets
                    .iter()
                    .filter(|wallet| optional_text(wallet, "type") == Some("spot"))
                    .filter_map(|wallet| optional_decimal(wallet, "balance"))
                    .sum()
            } else {
                decimal(row, "balance")?
            };
            events.push(AccountEvent::Balance(AccountBalance {
                key: BalanceKey {
                    account: request.account.clone(),
                    market_type: MarketType::Spot,
                    asset: normalize_asset(asset),
                },
                total,
                available: total,
                source_version: None,
                observed_at_ns: unix_nanos(),
                source: "Kraken Spot WS balances".into(),
            }));
            for item in request
                .instruments
                .iter()
                .filter(|item| normalize_asset(&item.base_asset) == normalize_asset(asset))
            {
                events.push(AccountEvent::Position(AccountPosition {
                    risk_metrics: Vec::new(),
                    net_side: None,
                    key: PositionKey {
                        account: request.account.clone(),
                        market_type: MarketType::Spot,
                        instrument: item.key.instrument.clone(),
                        side: PositionSide::OneWay,
                    },
                    quantity: total,
                    entry_price: None,
                    liquidation_price: None,
                    leverage: None,
                    source_version: None,
                    observed_at_ns: unix_nanos(),
                    source: "Kraken Spot WS balances".into(),
                }));
            }
        }
    } else if channel == "executions" {
        for row in rows {
            parse_spot_execution(row, request, &mut events)?;
        }
    }
    Ok(events)
}

fn parse_spot_execution(
    row: &Value,
    request: &AccountSnapshotRequest,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let Some(symbol) = optional_text(row, "symbol") else {
        return Ok(());
    };
    if instrument(request, MarketType::Spot, symbol).is_none() {
        return Ok(());
    }
    let order_id = text(row, "order_id")?;
    let exec_type = text(row, "exec_type")?;
    let status = match exec_type {
        "pending_new" | "new" | "status" => OrderStatus::Open,
        "trade" => {
            if optional_text(row, "order_status") == Some("filled") {
                OrderStatus::Filled
            } else {
                OrderStatus::PartiallyFilled
            }
        }
        "filled" => OrderStatus::Filled,
        "canceled" | "cancel_pending" => OrderStatus::Cancelled,
        "expired" => OrderStatus::Expired,
        "rejected" => OrderStatus::Rejected,
        other => {
            return Err(AccountDataError::Transport(format!(
                "unknown Kraken Spot exec_type {other}"
            )));
        }
    };
    let side = order_side(optional_text(row, "side").unwrap_or("buy"))?;
    let last_qty = optional_decimal(row, "last_qty")
        .unwrap_or(Decimal::ZERO)
        .abs();
    let timestamp_ns = optional_text(row, "timestamp")
        .and_then(parse_rfc3339_nanos)
        .unwrap_or_else(unix_nanos);
    events.push(AccountEvent::Order(AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type: MarketType::Spot,
            instrument: symbol.into(),
            venue_order_id: order_id.into(),
        },
        client_order_id: optional_text(row, "cl_ord_id").map(str::to_owned),
        side,
        position_side: PositionSide::OneWay,
        status,
        requested_quantity: optional_decimal(row, "order_qty").unwrap_or(last_qty),
        filled_quantity: optional_decimal(row, "cum_qty").unwrap_or(last_qty),
        average_fill_price: optional_decimal(row, "avg_price")
            .or_else(|| optional_decimal(row, "last_price")),
        cause: AccountOrderCause::Regular,
        reason: optional_text(row, "reason").map(str::to_owned),
        source_version: None,
        observed_at_ns: timestamp_ns,
        source: "Kraken Spot WS executions".into(),
    }));
    if exec_type == "trade" && last_qty > Decimal::ZERO {
        let fee = row.get("fees").and_then(Value::as_array).and_then(|fees| {
            fees.iter()
                .find(|fee| optional_decimal(fee, "qty").is_some_and(|value| !value.is_zero()))
        });
        events.push(AccountEvent::Fill(TradeFill {
            account: request.account.clone(),
            market_type: MarketType::Spot,
            instrument: symbol.into(),
            fill_id: text(row, "exec_id")?.into(),
            venue_order_id: order_id.into(),
            client_order_id: optional_text(row, "cl_ord_id").map(str::to_owned),
            signed_quantity: if side == OrderSide::Buy {
                last_qty
            } else {
                -last_qty
            },
            price: decimal(row, "last_price")?,
            fee_asset: fee
                .and_then(|value| optional_text(value, "asset"))
                .map(normalize_asset),
            fee: fee
                .and_then(|value| optional_decimal(value, "qty"))
                .map(|value| -value),
            liquidity: LiquidityRole::Unknown,
            cause: AccountOrderCause::Regular,
            timestamp_ns,
            source: "Kraken Spot WS trade execution".into(),
        }));
    }
    Ok(())
}

fn parse_futures(
    value: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let Some(feed) = value.get("feed").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    let mut events = Vec::new();
    match feed {
        "open_positions" => {
            if let Some(rows) = value.get("positions").and_then(Value::as_array) {
                for row in rows {
                    let symbol = text(row, "instrument")?;
                    if instrument(request, market_type, symbol).is_none() {
                        continue;
                    }
                    let signed_quantity = decimal(row, "balance")?;
                    events.push(AccountEvent::Position(
                        AccountPosition {
                            risk_metrics: Vec::new(),
                            net_side: None,
                            key: PositionKey {
                                account: request.account.clone(),
                                market_type,
                                instrument: symbol.into(),
                                side: PositionSide::OneWay,
                            },
                            quantity: signed_quantity.abs(),
                            entry_price: None,
                            liquidation_price: None,
                            leverage: None,
                            source_version: None,
                            observed_at_ns: unix_nanos(),
                            source: "Kraken Futures WS open_positions".into(),
                        }
                        .with_net_quantity(signed_quantity),
                    ));
                }
            }
        }
        "fills" | "fills_snapshot" => {
            if let Some(rows) = value.get("fills").and_then(Value::as_array) {
                for row in rows {
                    parse_futures_fill(row, request, market_type, &mut events)?;
                }
            }
        }
        "open_orders" => {
            if let Some(rows) = value.get("orders").and_then(Value::as_array) {
                for row in rows {
                    if let Some(order) = parse_futures_order(row, request, market_type)? {
                        events.push(AccountEvent::Order(order));
                    }
                }
            }
        }
        _ => {}
    }
    Ok(events)
}

fn parse_futures_fill(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let symbol = text(row, "instrument")?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(());
    }
    let side = if row.get("buy").and_then(Value::as_bool).unwrap_or(false) {
        OrderSide::Buy
    } else {
        OrderSide::Sell
    };
    let quantity = decimal(row, "qty")?.abs();
    let fill_type = optional_text(row, "fill_type").unwrap_or("normal");
    let cause = match fill_type {
        "liquidation" => AccountOrderCause::Liquidation,
        "assignor" | "assignee" | "unwindBankrupt" | "unwindCounterparty" => {
            AccountOrderCause::AutoDeleveraging
        }
        _ => AccountOrderCause::Regular,
    };
    let order_id = text(row, "order_id")?;
    let timestamp_ns = optional_text(row, "time")
        .and_then(parse_rfc3339_nanos)
        .unwrap_or_else(unix_nanos);
    events.push(AccountEvent::Fill(TradeFill {
        account: request.account.clone(),
        market_type,
        instrument: symbol.into(),
        fill_id: text(row, "fill_id")?.into(),
        venue_order_id: order_id.into(),
        client_order_id: None,
        signed_quantity: if side == OrderSide::Buy {
            quantity
        } else {
            -quantity
        },
        price: decimal(row, "price")?,
        fee_asset: optional_text(row, "fee_currency").map(str::to_owned),
        fee: optional_decimal(row, "fee_paid").map(|value| -value),
        liquidity: LiquidityRole::Unknown,
        cause,
        timestamp_ns,
        source: "Kraken Futures WS fills".into(),
    }));
    if cause != AccountOrderCause::Regular {
        events.push(AccountEvent::Order(AccountOrderUpdate {
            key: AccountOrderKey {
                account: request.account.clone(),
                market_type,
                instrument: symbol.into(),
                venue_order_id: order_id.into(),
            },
            client_order_id: None,
            side,
            position_side: PositionSide::OneWay,
            status: OrderStatus::Filled,
            requested_quantity: quantity,
            filled_quantity: quantity,
            average_fill_price: optional_decimal(row, "price"),
            cause,
            reason: Some(fill_type.into()),
            source_version: None,
            observed_at_ns: timestamp_ns,
            source: "Kraken Futures WS forced fill".into(),
        }));
    }
    Ok(())
}

fn parse_futures_order(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<Option<AccountOrderUpdate>, AccountDataError> {
    let symbol = text(row, "instrument")?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(None);
    }
    let order_id = text(row, "order_id")?;
    let side = order_side(text(row, "direction")?)?;
    Ok(Some(AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            venue_order_id: order_id.into(),
        },
        client_order_id: optional_text(row, "cli_ord_id").map(str::to_owned),
        side,
        position_side: PositionSide::OneWay,
        status: OrderStatus::Open,
        requested_quantity: optional_decimal(row, "qty").unwrap_or(Decimal::ZERO),
        filled_quantity: Decimal::ZERO,
        average_fill_price: None,
        cause: AccountOrderCause::Regular,
        reason: None,
        source_version: None,
        observed_at_ns: unix_nanos(),
        source: "Kraken Futures WS open_orders".into(),
    }))
}

fn sign_challenge(
    credentials: &KrakenCredentials,
    challenge: &str,
) -> Result<String, AccountDataError> {
    let secret = STANDARD
        .decode(credentials.futures_api_secret_base64())
        .map_err(|_| AccountDataError::Authentication("invalid Kraken futures secret".into()))?;
    let digest = Sha256::digest(challenge.as_bytes());
    let mut mac = HmacSha512::new_from_slice(&secret)
        .map_err(|_| AccountDataError::Authentication("invalid Kraken futures secret".into()))?;
    mac.update(&digest);
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}
fn validate(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Kraken
        || request
            .instruments
            .iter()
            .any(|item| item.key.market_type != market_type)
    {
        Err(AccountDataError::InvalidRequest(
            "Kraken private stream request does not match product adapter".into(),
        ))
    } else {
        Ok(())
    }
}
fn instrument<'a>(
    request: &'a AccountSnapshotRequest,
    market_type: MarketType,
    symbol: &str,
) -> Option<&'a arb_domain::AccountInstrument> {
    request
        .instruments
        .iter()
        .find(|item| item.key.market_type == market_type && item.key.instrument == symbol)
}
fn order_side(value: &str) -> Result<OrderSide, AccountDataError> {
    match value.to_ascii_lowercase().as_str() {
        "buy" | "long" => Ok(OrderSide::Buy),
        "sell" | "short" => Ok(OrderSide::Sell),
        other => Err(AccountDataError::Transport(format!(
            "unknown Kraken side {other}"
        ))),
    }
}
fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    optional_text(value, field)
        .ok_or_else(|| AccountDataError::Transport(format!("missing Kraken private field {field}")))
}
fn optional_text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}
fn decimal(value: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    optional_decimal(value, field)
        .ok_or_else(|| AccountDataError::Transport(format!("invalid Kraken decimal field {field}")))
}
fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    value.get(field).and_then(|value| {
        value
            .as_str()
            .and_then(|value| value.parse().ok())
            .or_else(|| value.as_i64().map(Decimal::from))
    })
}
fn parse_rfc3339_nanos(value: &str) -> Option<i64> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .ok()
        .and_then(|value| i64::try_from(value.unix_timestamp_nanos()).ok())
}
fn unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}
fn transport(error: impl std::fmt::Display) -> AccountDataError {
    AccountDataError::Transport(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope};
    #[tokio::test(start_paused = true)]
    async fn silent_private_peer_times_out_despite_outgoing_heartbeats() {
        struct NoEvents;
        #[async_trait::async_trait]
        impl AccountEventSink for NoEvents {
            async fn apply_account_event(&self, _: AccountEvent) -> Result<(), AccountDataError> {
                panic!("silent peer must not produce account events");
            }
        }
        let (stream, _peer) = tokio::io::duplex(1024);
        let mut socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
            stream,
            tokio_tungstenite::tungstenite::protocol::Role::Client,
            None,
        )
        .await;
        let started = tokio::time::Instant::now();
        let error = read_loop(
            &mut socket,
            &request(),
            MarketType::Futures,
            Arc::new(NoEvents),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("idle timed out"));
        assert_eq!(started.elapsed(), Duration::from_secs(45));
    }

    #[test]
    fn private_control_messages_do_not_become_account_data() {
        for message in [
            json!({"channel":"heartbeat"}),
            json!({"method":"pong"}),
            json!({"method":"subscribe","success":true}),
        ] {
            assert!(
                parse(&message, &request(), MarketType::Spot)
                    .unwrap()
                    .is_empty()
            );
        }
        for market in [MarketType::Spot, MarketType::Futures] {
            for message in [
                json!({"method":"subscribe","success":false,"error":"private detail"}),
                json!({"event":"error","message":"private detail"}),
            ] {
                let error = parse(&message, &request(), market).unwrap_err().to_string();
                assert!(error.contains("rejected request"));
                assert!(!error.contains("private detail"));
            }
        }
        assert!(parse(&json!({"channel":"balances"}), &request(), MarketType::Spot).is_err());
    }

    fn request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Kraken,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Futures,
                    instrument: "PF_XBTUSD".into(),
                },
                base_asset: "XBT".into(),
                quote_asset: "USD".into(),
                settle_asset: Some("USD".into()),
            }],
        }
    }

    /// 没有受管币对的账户仍要同步余额：空品种列表不能让私有流反复被拒并重连。
    #[test]
    fn accepts_an_account_without_managed_instruments() {
        let mut empty = request();
        empty.instruments.clear();
        for market_type in [MarketType::Spot, MarketType::Futures] {
            validate(&empty, market_type).unwrap();
        }
    }
    #[test]
    fn parses_futures_adl_fill() {
        let events = parse(&json!({"feed":"fills","fills":[{"fill_id":"f1","order_id":"o1","instrument":"PF_XBTUSD","buy":false,"qty":"1","price":"100","time":"2026-08-18T00:00:00Z","fill_type":"assignor","fee_paid":"0.1","fee_currency":"USD"}]}), &request(), MarketType::Futures).unwrap();
        assert!(
            matches!(&events[1], AccountEvent::Order(order) if order.cause == AccountOrderCause::AutoDeleveraging)
        );
        assert!(matches!(
            &events[0],
            AccountEvent::Fill(fill) if fill.fee == Some(Decimal::new(-1, 1))
        ));
    }

    #[test]
    fn one_way_position_preserves_native_direction_and_magnitude() {
        let events = parse(
            &json!({"feed":"open_positions","positions":[
                {"instrument":"PF_XBTUSD","balance":"-2"},
                {"instrument":"PF_XBTUSD","balance":"3"},
                {"instrument":"PF_XBTUSD","balance":"0"}
            ]}),
            &request(),
            MarketType::Futures,
        )
        .unwrap();
        assert!(matches!(&events[0], AccountEvent::Position(position)
            if position.key.side == PositionSide::OneWay
                && position.quantity == Decimal::from(2)
                && position.net_side == Some(OrderSide::Sell)));
        assert!(matches!(&events[1], AccountEvent::Position(position)
            if position.quantity == Decimal::from(3)
                && position.net_side == Some(OrderSide::Buy)));
        assert!(matches!(&events[2], AccountEvent::Position(position)
            if position.quantity == Decimal::ZERO
                && position.net_side.is_none()));
    }
}
