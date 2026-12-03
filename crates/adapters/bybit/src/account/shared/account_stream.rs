//! 运行 Bybit V5 的认证私有 WebSocket，并解码钱包、订单和执行事件。
//! 输入凭据与按市场限定的账户请求，通过 sink 持续输出统一的 `AccountEvent`，并保留
//! `OneWay` 仓位的原生方向，直到收到取消信号。
//! 本模块不实现 REST 快照、订单 API 或 Supervisor 层的重连策略。
use crate::account::{futures::protocol as futures_protocol, shared::protocol};
use crate::shared::private::BybitCredentials;
use adapter_polling::websocket::send as send_ws;
use arb_domain::{
    AccountBalance, AccountEvent, AccountOrderCause, AccountOrderKey, AccountOrderUpdate,
    AccountPosition, AccountRisk, AccountSnapshotRequest, BalanceKey, FundingPayment,
    LiquidityRole, MarketType, OrderSide, OrderStatus, PositionKey, PositionSide, TradeFill,
};
use arb_ports::{AccountDataError, AccountEventSink};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

type HmacSha256 = Hmac<Sha256>;
const PRIVATE_WS_URL: &str = "wss://stream.bybit.com/v5/private";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

// 1. 校验产品身份并取得认证连接；2. 本次会话独占认证、心跳与事件投递，等待可取消。
// 3. 会话结束后最多等待 1 秒 Close，返回给 Supervisor；重连和上层停机 join 由 Supervisor 持有。
pub(crate) async fn run(
    credentials: &BybitCredentials,
    market_type: MarketType,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    validate(&request, market_type)?;
    let connect = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(PRIVATE_WS_URL));
    let (mut socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => result
            .map_err(|_| AccountDataError::Transport("Bybit private WS connect timed out".into()))?
            .map_err(transport)?,
    };
    let result = shutdown
        .run_until_cancelled(async {
            let expires = unix_millis()?.saturating_add(10_000);
            let mut mac = HmacSha256::new_from_slice(credentials.api_secret().as_bytes())
                .map_err(|_| AccountDataError::Authentication("invalid HMAC secret".into()))?;
            mac.update(format!("GET/realtime{expires}").as_bytes());
            send_ws(
                &mut socket,
                Message::Text(
                    json!({
                        "op": "auth",
                        "args": [credentials.api_key(), expires, hex::encode(mac.finalize().into_bytes())]
                    })
                    .to_string()
                    .into(),
                ),
            )
            .await
            .map_err(transport)?;
            send_ws(
                &mut socket,
                Message::Text(
                    json!({"op":"subscribe","args":private_topics(market_type)})
                        .to_string()
                        .into(),
                ),
            )
            .await
            .map_err(transport)?;

            let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let idle = tokio::time::sleep(adapter_polling::websocket::IDLE_TIMEOUT);
            tokio::pin!(idle);
            loop {
                tokio::select! {
                    _ = heartbeat.tick() => {
                        send_ws(&mut socket, Message::Text(json!({"op":"ping"}).to_string().into()))
                            .await
                            .map_err(transport)?;
                    }
                    () = &mut idle => {
                        return Err(AccountDataError::Transport("Bybit private WS idle timeout".into()));
                    }
                    message = socket.next() => match message {
                        Some(Ok(message)) => {
                            idle.as_mut().reset(tokio::time::Instant::now() + adapter_polling::websocket::IDLE_TIMEOUT);
                            match message {
                                Message::Text(text) => {
                                    let value: Value = serde_json::from_str(&text)
                                        .map_err(|error| AccountDataError::Transport(format!("invalid Bybit private JSON: {error}")))?;
                                    if let Some(error) = rejected_control(&value) {
                                        return Err(error);
                                    }
                                    for event in parse(&value, &request, market_type)? {
                                        sink.apply_account_event(event).await?;
                                    }
                                }
                                Message::Ping(payload) => {
                                    send_ws(&mut socket, Message::Pong(payload)).await.map_err(transport)?;
                                }
                                Message::Close(_) => return Err(AccountDataError::UnexpectedStreamEnd),
                                Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
                            }
                        }
                        None => return Err(AccountDataError::UnexpectedStreamEnd),
                        Some(Err(error)) => return Err(transport(error)),
                    }
                }
            }
        })
        .await
        .unwrap_or(Ok(()));
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}

pub(crate) fn parse(
    value: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let Some(topic) = value.get("topic").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    let expected_category = category_for_market_type(market_type);
    if topic_category(topic).is_some_and(|category| category != expected_category) {
        return Ok(Vec::new());
    }
    let rows = value.get("data").and_then(Value::as_array).ok_or_else(|| {
        AccountDataError::Transport("Bybit private event has no data array".into())
    })?;
    let observed_at_ns = millis_to_nanos(
        value
            .get("creationTime")
            .and_then(Value::as_u64)
            .unwrap_or(unix_millis()?),
    );
    let mut events = Vec::new();
    for row in rows {
        if row
            .get("category")
            .and_then(Value::as_str)
            .is_some_and(|category| category != expected_category)
        {
            continue;
        }
        match topic.split('.').next().unwrap_or(topic) {
            "wallet" => parse_wallet(row, request, market_type, observed_at_ns, &mut events)?,
            "position" => {
                if let Some(item) = instrument(request, market_type, text(row, "symbol")?) {
                    let side = position_side(row);
                    let signed_quantity = signed_position_quantity(
                        decimal(row, "size")?,
                        side,
                        Some(text(row, "side")?),
                    );
                    let risk_metrics = if matches!(
                        market_type,
                        MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
                    ) {
                        futures_protocol::position_risk_metrics(
                            row,
                            item.settle_asset.as_deref(),
                            observed_at_ns,
                            "Bybit private WS position",
                        )
                    } else {
                        Vec::new()
                    };
                    let position = AccountPosition {
                        key: PositionKey {
                            account: request.account.clone(),
                            market_type,
                            instrument: item.key.instrument.clone(),
                            side,
                        },
                        risk_metrics,
                        net_side: None,
                        quantity: signed_quantity.abs(),
                        entry_price: optional_decimal(row, "entryPrice"),
                        liquidation_price: optional_decimal(row, "liqPrice"),
                        leverage: optional_decimal(row, "leverage"),
                        source_version: u64_field(row, "updatedTime")
                            .or_else(|| u64_field(row, "seq")),
                        observed_at_ns,
                        source: "Bybit private WS position".into(),
                    };
                    events.push(AccountEvent::Position(if signed_quantity.is_zero() {
                        position
                    } else {
                        position.with_net_quantity(signed_quantity)
                    }));
                }
            }
            "order" => {
                if let Some(event) = parse_order(row, request, market_type, observed_at_ns)? {
                    events.push(AccountEvent::Order(event));
                }
            }
            "execution" => parse_execution(row, request, market_type, observed_at_ns, &mut events)?,
            _ => {}
        }
    }
    Ok(events)
}

fn private_topics(market_type: MarketType) -> &'static [&'static str] {
    match market_type {
        MarketType::Spot | MarketType::CrossMargin => &["wallet", "order.spot", "execution.spot"],
        _ => &[
            "wallet",
            "position.linear",
            "order.linear",
            "execution.linear",
        ],
    }
}

fn category_for_market_type(market_type: MarketType) -> &'static str {
    match market_type {
        MarketType::Spot | MarketType::CrossMargin => "spot",
        _ => "linear",
    }
}

fn topic_category(topic: &str) -> Option<&str> {
    topic.split_once('.').map(|(_, category)| category)
}

fn parse_wallet(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    events.push(AccountEvent::Risk(AccountRisk {
        account: request.account.clone(),
        market_type,
        liquidation_probability: arb_domain::clamp_probability(optional_decimal(
            row,
            "accountMMRate",
        )),
        risk_metrics: protocol::account_risk_metrics(
            Some(row),
            observed_at_ns,
            "Bybit private WS wallet",
        ),
        source_version: u64_field(row, "updatedTime"),
        observed_at_ns,
        source: "Bybit private WS accountMMRate".into(),
    }));
    let coins = row.get("coin").and_then(Value::as_array).ok_or_else(|| {
        AccountDataError::Transport("Bybit wallet event has no coin array".into())
    })?;
    for coin in coins {
        let asset = text(coin, "coin")?;
        let total = decimal(coin, "walletBalance")?;
        let available = optional_decimal(coin, "availableToWithdraw").unwrap_or(total);
        let version = u64_field(coin, "updatedTime");
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: asset.into(),
            },
            total,
            available,
            source_version: version,
            observed_at_ns,
            source: "Bybit private WS wallet".into(),
        }));
        if matches!(market_type, MarketType::Spot | MarketType::CrossMargin) {
            for item in request.instruments.iter().filter(|item| {
                item.key.market_type == market_type && item.base_asset.eq_ignore_ascii_case(asset)
            }) {
                events.push(AccountEvent::Position(AccountPosition {
                    key: PositionKey {
                        account: request.account.clone(),
                        market_type,
                        instrument: item.key.instrument.clone(),
                        side: PositionSide::OneWay,
                    },
                    risk_metrics: Vec::new(),
                    net_side: None,
                    quantity: total,
                    entry_price: None,
                    liquidation_price: None,
                    leverage: None,
                    source_version: version,
                    observed_at_ns,
                    source: "Bybit private WS wallet".into(),
                }));
            }
        }
    }
    Ok(())
}

fn parse_order(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
) -> Result<Option<AccountOrderUpdate>, AccountDataError> {
    let symbol = text(row, "symbol")?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(None);
    }
    let status = match text(row, "orderStatus")? {
        "Created" | "New" | "Untriggered" => OrderStatus::Open,
        "PartiallyFilled" | "PartiallyFilledCanceled" => OrderStatus::PartiallyFilled,
        "Filled" => OrderStatus::Filled,
        "Cancelled" | "Deactivated" => OrderStatus::Cancelled,
        "Rejected" => OrderStatus::Rejected,
        other => {
            return Err(AccountDataError::Transport(format!(
                "unknown Bybit order status {other}"
            )));
        }
    };
    // Regular order updates may omit the creation reason.
    let create_type = optional_text(row, "createType").unwrap_or_default();
    let normalized_type = create_type.to_ascii_lowercase();
    let cause = if normalized_type.contains("adl") {
        AccountOrderCause::AutoDeleveraging
    } else if normalized_type.contains("liq") {
        AccountOrderCause::Liquidation
    } else {
        AccountOrderCause::Regular
    };
    Ok(Some(AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            venue_order_id: text(row, "orderId")?.into(),
        },
        client_order_id: optional_text(row, "orderLinkId")
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        side: order_side(text(row, "side")?)?,
        position_side: position_side(row),
        status,
        requested_quantity: decimal(row, "qty")?.abs(),
        filled_quantity: decimal(row, "cumExecQty")?.abs(),
        average_fill_price: optional_decimal(row, "avgPrice"),
        cause,
        reason: optional_text(row, "cancelType")
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        source_version: u64_field(row, "updatedTime"),
        observed_at_ns,
        source: "Bybit private WS order".into(),
    }))
}

fn parse_execution(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let symbol = text(row, "symbol")?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(());
    }
    let execution_type = text(row, "execType")?;
    if execution_type == "Funding" {
        events.push(AccountEvent::Funding(FundingPayment {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            payment_id: text(row, "execId")?.into(),
            asset: text(row, "feeCurrency")?.into(),
            amount: -decimal(row, "execFee")?,
            timestamp_ns: event_time(row, observed_at_ns),
            source: "Bybit private WS funding execution".into(),
        }));
        return Ok(());
    }
    let quantity = decimal(row, "execQty")?;
    if quantity < Decimal::ZERO {
        return Err(arb_domain::data_anomaly::DataParseError::implausible("execQty").into());
    }
    if quantity.is_zero() {
        return Ok(());
    }
    let side = order_side(text(row, "side")?)?;
    events.push(AccountEvent::Fill(TradeFill {
        account: request.account.clone(),
        market_type,
        instrument: symbol.into(),
        fill_id: text(row, "execId")?.into(),
        venue_order_id: text(row, "orderId")?.into(),
        client_order_id: optional_text(row, "orderLinkId")
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        signed_quantity: if side == OrderSide::Buy {
            quantity
        } else {
            -quantity
        },
        price: decimal(row, "execPrice")?,
        fee_asset: Some(text(row, "feeCurrency")?.into()),
        // Bybit `execFee` is a positive charge magnitude in private executions. Normalize it to
        // the signed account-fact convention used by history ingestion and Episode accounting.
        fee: Some(-decimal(row, "execFee")?),
        liquidity: match row.get("isMaker").and_then(Value::as_bool) {
            Some(true) => LiquidityRole::Maker,
            Some(false) => LiquidityRole::Taker,
            None => LiquidityRole::Unknown,
        },
        cause: execution_cause(execution_type),
        timestamp_ns: event_time(row, observed_at_ns),
        source: "Bybit private WS execution".into(),
    }));
    Ok(())
}

fn execution_cause(execution_type: &str) -> AccountOrderCause {
    let execution_type = execution_type.to_ascii_lowercase();
    if execution_type.contains("adl") {
        AccountOrderCause::AutoDeleveraging
    } else if execution_type.contains("bust") || execution_type.contains("liquidat") {
        AccountOrderCause::Liquidation
    } else {
        AccountOrderCause::Regular
    }
}

fn validate(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<(), AccountDataError> {
    if request.account.venue != arb_domain::Venue::Bybit
        || request
            .instruments
            .iter()
            .any(|item| item.key.market_type != market_type)
    {
        return Err(AccountDataError::InvalidRequest(
            "Bybit private stream request does not match product adapter".into(),
        ));
    }
    Ok(())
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

fn position_side(row: &Value) -> PositionSide {
    match row.get("positionIdx").and_then(Value::as_u64) {
        Some(1) => PositionSide::Long,
        Some(2) => PositionSide::Short,
        _ => PositionSide::OneWay,
    }
}

pub(crate) fn signed_position_quantity(
    quantity: Decimal,
    position_side: PositionSide,
    side: Option<&str>,
) -> Decimal {
    if position_side == PositionSide::OneWay && side == Some("Sell") {
        -quantity.abs()
    } else {
        quantity.abs()
    }
}

fn order_side(value: &str) -> Result<OrderSide, AccountDataError> {
    match value {
        "Buy" => Ok(OrderSide::Buy),
        "Sell" => Ok(OrderSide::Sell),
        other => Err(AccountDataError::Transport(format!(
            "unknown Bybit side {other}"
        ))),
    }
}

fn text<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, AccountDataError> {
    use arb_domain::data_anomaly::DataParseError;
    let value = value
        .get(field)
        .ok_or_else(|| DataParseError::missing(field))?;
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| DataParseError::unparseable(field).into())
}
fn optional_text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}
fn decimal(value: &Value, field: &'static str) -> Result<Decimal, AccountDataError> {
    Ok(crate::shared::private::required_decimal(value, field)?)
}
fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    optional_text(value, field)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
}
fn u64_field(value: &Value, field: &str) -> Option<u64> {
    value.get(field).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
    })
}
fn event_time(row: &Value, fallback_ns: i64) -> i64 {
    u64_field(row, "execTime").map_or(fallback_ns, millis_to_nanos)
}
fn millis_to_nanos(value: u64) -> i64 {
    i64::try_from(value.saturating_mul(1_000_000)).unwrap_or(i64::MAX)
}
fn unix_millis() -> Result<u64, AccountDataError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| AccountDataError::Transport(error.to_string()))
        .and_then(|duration| {
            u64::try_from(duration.as_millis())
                .map_err(|_| AccountDataError::Transport("clock overflow".into()))
        })
}
fn transport(error: impl std::fmt::Display) -> AccountDataError {
    AccountDataError::Transport(error.to_string())
}

fn rejected_control(value: &Value) -> Option<AccountDataError> {
    if value.get("op").and_then(Value::as_str) == Some("auth")
        && value.get("success").and_then(Value::as_bool) == Some(false)
    {
        return Some(AccountDataError::Authentication(
            "Bybit private WS authentication rejected".into(),
        ));
    }
    if value.get("op").and_then(Value::as_str) == Some("subscribe")
        && value.get("success").and_then(Value::as_bool) == Some(false)
    {
        return Some(AccountDataError::Transport(
            "Bybit private WS subscription rejected".into(),
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountScope, Venue};

    fn request() -> AccountSnapshotRequest {
        let mut request =
            arb_adapter_testkit::account_snapshot_request(Venue::Bybit, MarketType::UsdmFutures);
        request.account.account_id = "main".into();
        request
    }

    #[test]
    fn private_topics_are_scoped_to_the_product_category() {
        assert_eq!(
            private_topics(MarketType::Spot),
            &["wallet", "order.spot", "execution.spot"]
        );
        assert_eq!(
            private_topics(MarketType::UsdmFutures),
            &[
                "wallet",
                "position.linear",
                "order.linear",
                "execution.linear"
            ]
        );
    }

    #[test]
    fn private_control_failures_are_classified_and_sanitized() {
        assert!(matches!(
            rejected_control(&json!({"op":"auth","success":false,"ret_msg":"secret"})),
            Some(AccountDataError::Authentication(message))
                if message == "Bybit private WS authentication rejected"
        ));
        assert!(matches!(
            rejected_control(&json!({"op":"subscribe","success":false,"ret_msg":"secret"})),
            Some(AccountDataError::Transport(message))
                if message == "Bybit private WS subscription rejected"
        ));
        assert!(rejected_control(&json!({"op":"subscribe","success":true})).is_none());
    }

    #[test]
    fn wallet_stream_accepts_an_empty_instrument_scope() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bybit,
                account_id: "main".into(),
            },
            instruments: Vec::new(),
        };

        assert!(validate(&request, MarketType::Spot).is_ok());
    }

    #[test]
    fn parses_partial_fill_market_and_liquidation_order() {
        let events = parse(
            &json!({"topic":"order","creationTime":10,"data":[{"symbol":"BTCUSDT","orderId":"42","orderLinkId":"","side":"Sell","positionIdx":0,"orderType":"Market","orderStatus":"PartiallyFilled","qty":"2","cumExecQty":"1","avgPrice":"100","createType":"CreateByLiq","updatedTime":"10"}]}),
            &request(),
            MarketType::UsdmFutures,
        )
        .unwrap();
        let AccountEvent::Order(order) = &events[0] else {
            panic!("expected order")
        };
        assert_eq!(order.status, OrderStatus::PartiallyFilled);
        assert_eq!(order.cause, AccountOrderCause::Liquidation);
    }

    #[test]
    fn required_wallet_and_execution_fields_produce_private_anomalies() {
        use arb_domain::data_anomaly::DataErrorKind;

        for (frame, field, kind) in [
            (
                json!({"topic":"wallet","data":[{"coin":[{"coin":"USDT"}]}]}),
                "walletBalance",
                DataErrorKind::Missing,
            ),
            (
                json!({"topic":"execution","data":[{"symbol":"BTCUSDT","execType":7}]}),
                "execType",
                DataErrorKind::Unparseable,
            ),
            (
                json!({"topic":"execution","data":[{"symbol":"BTCUSDT","execType":"Funding","execId":"f1","execFee":"1"}]}),
                "feeCurrency",
                DataErrorKind::Missing,
            ),
        ] {
            let error = parse(&frame, &request(), MarketType::UsdmFutures).unwrap_err();
            assert_eq!(error.data_anomaly(), Some((kind, field)));
        }
    }

    #[test]
    fn parses_execution_as_immutable_fill() {
        let events = parse(
            &json!({"topic":"execution","creationTime":10,"data":[{"symbol":"BTCUSDT","execType":"Trade","execId":"f1","orderId":"42","orderLinkId":"c1","side":"Buy","execQty":"0.5","execPrice":"100","execFee":"0.01","feeCurrency":"USDT","isMaker":false,"execTime":"10"}]}),
            &request(),
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(matches!(
            &events[0],
            AccountEvent::Fill(fill)
                if fill.signed_quantity == Decimal::new(5, 1)
                    && fill.fee == Some(Decimal::new(-1, 2))
        ));
    }

    #[test]
    fn ignores_execution_from_another_product_category() {
        let value = json!({
            "topic":"execution",
            "creationTime":10,
            "data":[{
                "category":"spot",
                "symbol":"BTCUSDT",
                "execType":"Trade",
                "execId":"spot-fill",
                "orderId":"42",
                "side":"Buy",
                "execQty":"0.5",
                "execPrice":"100",
                "execFee":"0.01",
                "feeCurrency":"USDT",
                "execTime":"10"
            }]
        });
        assert!(
            parse(&value, &request(), MarketType::UsdmFutures)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn short_position_is_a_positive_magnitude() {
        let events = parse(
            &json!({"topic":"position","creationTime":10,"data":[{"symbol":"BTCUSDT","positionIdx":2,"side":"Sell","size":"-2","updatedTime":"10"}]}),
            &request(),
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(matches!(
            &events[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::Short
                    && position.quantity == Decimal::from(2)
                    && position.net_side.is_none()
        ));
    }

    #[test]
    fn one_way_position_preserves_buy_and_sell_direction() {
        for (side, size, expected) in [
            ("Buy", "-2", OrderSide::Buy),
            ("Sell", "2", OrderSide::Sell),
        ] {
            let events = parse(
                &json!({"topic":"position","creationTime":10,"data":[{"symbol":"BTCUSDT","positionIdx":0,"side":side,"size":size,"updatedTime":"10"}]}),
                &request(),
                MarketType::UsdmFutures,
            )
            .unwrap();
            assert!(matches!(
                &events[0],
                AccountEvent::Position(position)
                    if position.key.side == PositionSide::OneWay
                        && position.quantity == Decimal::from(2)
                        && position.net_side == Some(expected)
            ));
        }
    }
}
