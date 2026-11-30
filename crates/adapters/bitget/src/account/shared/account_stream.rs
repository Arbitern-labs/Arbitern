//! 运行 Bitget 的认证私有 WebSocket，并归一化账户、订单和成交事件。
//! 输入凭据与账户请求，通过 sink 持续输出统一的 `AccountEvent`，直到收到取消信号。
//! UTA `OneWay` 仓位按 `posSide` 保留净方向，Classic 显式 `posMode` 与 Long/Short 方向经
//! futures 协议 helper 归一化；合约必须读取总仓位数量，不用可平仓量回退。现货现金仍按原身份输出；
//! REST 快照、订单提交和该流之外的重连归属不属于本模块。
use crate::{
    account::{futures::protocol as futures_protocol, shared::protocol as shared_protocol},
    diagnostics::account::BitgetAccountMode,
    shared::order_units::is_spot_market_buy,
    shared::private::BitgetCredentials,
};
use adapter_polling::websocket::{IDLE_TIMEOUT, send as send_ws};
use arb_domain::{
    AccountBalance, AccountEvent, AccountOrderCause, AccountOrderKey, AccountOrderUpdate,
    AccountPosition, AccountRisk, AccountSnapshotRequest, BalanceKey, LiquidityRole, MarketType,
    OrderSide, OrderStatus, PositionKey, PositionSide, TradeFill, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

type HmacSha256 = Hmac<Sha256>;
const CLASSIC_PRIVATE_WS_URL: &str = "wss://ws.bitget.com/v2/ws/private";
const UNIFIED_PRIVATE_WS_URL: &str = "wss://ws.bitget.com/v3/ws/private";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[allow(clippy::too_many_lines)]
// 1. 校验产品身份并取得认证连接；2. 本次会话独占认证、心跳与事件投递，等待可取消。
// 3. 会话结束后最多等待 1 秒 Close，返回给 Supervisor；重连和上层停机 join 由 Supervisor 持有。
pub(crate) async fn run(
    credentials: &BitgetCredentials,
    account_mode: BitgetAccountMode,
    market_type: MarketType,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    validate(&request, market_type)?;
    let private_ws_url = match account_mode {
        BitgetAccountMode::Classic => CLASSIC_PRIVATE_WS_URL,
        BitgetAccountMode::Unified => UNIFIED_PRIVATE_WS_URL,
    };
    let connect = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(private_ws_url));
    let (mut socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => result
            .map_err(|_| AccountDataError::Transport("Bitget private WS connect timed out".into()))?
            .map_err(transport)?,
    };

    // Cancel the entire auth/read/apply phase, including waits inside select branches.
    let result = shutdown.run_until_cancelled(async {
        let timestamp = unix_seconds()?.to_string();
        let mut mac = HmacSha256::new_from_slice(credentials.api_secret().as_bytes())
            .map_err(|_| AccountDataError::Authentication("invalid HMAC secret".into()))?;
        mac.update(format!("{timestamp}GET/user/verify").as_bytes());
        send_ws(&mut socket, Message::Text(
                json!({"op":"login","args":[{
                    "apiKey":credentials.api_key(),
                    "passphrase":credentials.passphrase(),
                    "timestamp":timestamp,
                    "sign":STANDARD.encode(mac.finalize().into_bytes())
                }]})
                .to_string()
                .into(),
            ))
            .await
            .map_err(transport)?;
        let login_timeout = tokio::time::sleep(CONNECT_TIMEOUT);
        tokio::pin!(login_timeout);
        loop {
            let message = tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                () = &mut login_timeout => {
                    return Err(AccountDataError::Transport(
                        "Bitget private WS login timed out".into(),
                    ));
                }
                message = socket.next() => message,
            };
            match message {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(&text).map_err(|error| {
                        AccountDataError::Transport(format!(
                            "invalid Bitget private login JSON: {error}"
                        ))
                    })?;
                    match value.get("event").and_then(Value::as_str) {
                        Some("login") if response_code(&value) == "0" => break,
                        Some("error" | "login") => return Err(rejected_event(&value)),
                        _ => {}
                    }
                }
                Some(Ok(Message::Ping(payload))) => {
                    send_ws(&mut socket, Message::Pong(payload))
                        .await
                        .map_err(transport)?;
                }
                Some(Ok(Message::Close(_))) | None => {
                    return Err(AccountDataError::UnexpectedStreamEnd);
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(transport(error)),
            }
        }
        let args = subscription_args(account_mode, market_type);
        send_ws(&mut socket, Message::Text(
                json!({"op":"subscribe","args":args}).to_string().into(),
            ))
            .await
            .map_err(transport)?;

        let mut heartbeat = tokio::time::interval(Duration::from_secs(25));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let idle = tokio::time::sleep(IDLE_TIMEOUT);
        tokio::pin!(idle);
        loop {
            tokio::select! {
                () = &mut idle => return Err(AccountDataError::Transport("Bitget private WS idle timed out".into())),

                _ = heartbeat.tick() => send_ws(&mut socket, Message::Text("ping".into())).await.map_err(transport)?,
                message = socket.next() => {
                    idle.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                    match message {
                    Some(Ok(Message::Text(text))) if text == "pong" => {}
                    Some(Ok(Message::Text(text))) => {
                        let value: Value = serde_json::from_str(&text)
                            .map_err(|error| AccountDataError::Transport(format!("invalid Bitget private JSON: {error}")))?;
                        if value.get("event").and_then(Value::as_str) == Some("error") {
                            return Err(rejected_event(&value));
                        }
                        for event in parse(&value, &request, account_mode, market_type)? {
                            sink.apply_account_event(event).await?;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => send_ws(&mut socket, Message::Pong(payload)).await.map_err(transport)?,
                    Some(Ok(Message::Close(_))) | None => return Err(AccountDataError::UnexpectedStreamEnd),
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(transport(error)),
                    }
            }
            }
        }
    }).await.unwrap_or(Ok(()));
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}

fn subscription_args(account_mode: BitgetAccountMode, market_type: MarketType) -> Vec<Value> {
    if account_mode == BitgetAccountMode::Unified {
        let mut topics = vec!["account", "order", "fill"];
        if market_type != MarketType::Spot {
            topics.push("position");
        }
        return topics
            .into_iter()
            .map(|topic| json!({"instType":"UTA","topic":topic}))
            .collect();
    }

    let inst_type = if market_type == MarketType::Spot {
        "SPOT"
    } else {
        "USDT-FUTURES"
    };
    let mut args = vec![json!({
        "instType": inst_type,
        "channel": "account",
        "coin": "default"
    })];
    if market_type != MarketType::Spot {
        args.push(json!({
            "instType": inst_type,
            "channel": "positions",
            "instId": "default"
        }));
    }
    args.push(json!({
        "instType": inst_type,
        "channel": "orders",
        "instId": "default"
    }));
    args
}

fn response_code(value: &Value) -> String {
    value
        .get("code")
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_i64().map(|value| value.to_string()))
        })
        .unwrap_or_else(|| "ws_error".into())
}

fn rejected_event(value: &Value) -> AccountDataError {
    AccountDataError::Rejected {
        status: 0,
        code: response_code(value),
        message: value
            .get("msg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("Bitget private WS rejected request")
            .into(),
    }
}

pub(crate) fn parse(
    value: &Value,
    request: &AccountSnapshotRequest,
    account_mode: BitgetAccountMode,
    market_type: MarketType,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let topic_field = if account_mode == BitgetAccountMode::Unified {
        "topic"
    } else {
        "channel"
    };
    let Some(channel) = value
        .pointer(&format!("/arg/{topic_field}"))
        .and_then(Value::as_str)
    else {
        return Ok(Vec::new());
    };
    let Some(rows) = value.get("data").and_then(Value::as_array) else {
        return if value.get("event").is_some() {
            Ok(Vec::new())
        } else {
            Err(AccountDataError::Transport(
                "Bitget private event has no data array".into(),
            ))
        };
    };
    let observed_at_ns = millis_to_nanos(u64_field(value, "ts").unwrap_or(unix_millis()?));
    let mut events = Vec::new();
    for row in rows {
        match (account_mode, channel) {
            (BitgetAccountMode::Unified, "account") => {
                parse_uta_account(row, request, market_type, observed_at_ns, &mut events)?;
            }
            (BitgetAccountMode::Unified, "position") => {
                parse_uta_position(row, request, market_type, observed_at_ns, &mut events)?;
            }
            (BitgetAccountMode::Unified, "order") => {
                parse_uta_order(row, request, market_type, observed_at_ns, &mut events)?;
            }
            (BitgetAccountMode::Unified, "fill") => {
                parse_uta_fill(row, request, market_type, observed_at_ns, &mut events)?;
            }
            (BitgetAccountMode::Classic, "account") => {
                parse_account(row, request, market_type, observed_at_ns, &mut events)?;
            }
            (BitgetAccountMode::Classic, "positions") => {
                if let Some(item) = instrument(request, market_type, text(row, "instId")?) {
                    let side = futures_protocol::classic_position_side(row);
                    let signed_quantity = futures_protocol::classic_signed_quantity(
                        futures_protocol::required_position_quantity(row, "total")?,
                        row,
                    );
                    let normalized = AccountPosition {
                        net_side: None,
                        key: PositionKey {
                            account: request.account.clone(),
                            market_type,
                            instrument: item.key.instrument.clone(),
                            side,
                        },
                        quantity: signed_quantity.abs(),
                        entry_price: first_optional_decimal(
                            row,
                            &["openPriceAvg", "averageOpenPrice"],
                        ),
                        liquidation_price: first_optional_decimal(
                            row,
                            &["liquidationPrice", "liqPx"],
                        ),
                        leverage: first_optional_decimal(row, &["leverage"]),
                        risk_metrics: futures_protocol::classic_position_risk_metrics(
                            row,
                            observed_at_ns,
                            "Bitget private WS positions",
                        ),
                        source_version: u64_field(row, "uTime"),
                        observed_at_ns,
                        source: "Bitget private WS positions".into(),
                    };
                    events.push(
                        if side == PositionSide::OneWay
                            && futures_protocol::classic_has_explicit_one_way_mode(row)
                        {
                            AccountEvent::Position(normalized.with_net_quantity(signed_quantity))
                        } else {
                            AccountEvent::Position(normalized)
                        },
                    );
                }
            }
            (BitgetAccountMode::Classic, "orders") => {
                parse_order(row, request, market_type, observed_at_ns, &mut events)?;
            }
            _ => {}
        }
    }
    Ok(events)
}

fn parse_uta_account(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    if market_type != MarketType::Spot {
        let total =
            first_optional_decimal(row, &["totalEquity", "effEquity"]).unwrap_or(Decimal::ZERO);
        let available = first_optional_decimal(row, &["effEquity"]).unwrap_or(total);
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: "USDT".into(),
            },
            total,
            available,
            source_version: None,
            observed_at_ns,
            source: "Bitget UTA private WS account".into(),
        }));
        events.push(AccountEvent::Risk(AccountRisk {
            account: request.account.clone(),
            market_type,
            liquidation_probability: None,
            risk_metrics: shared_protocol::uta_account_risk_metrics(
                row,
                observed_at_ns,
                "Bitget UTA private WS account",
            ),
            source_version: None,
            observed_at_ns,
            source: "Bitget UTA private WS account".into(),
        }));
        return Ok(());
    }

    let coins = row.get("coin").and_then(Value::as_array).ok_or_else(|| {
        AccountDataError::Transport("Bitget UTA account event has no coin array".into())
    })?;
    for coin in coins {
        let asset = text(coin, "coin")?;
        let total = first_optional_decimal(coin, &["balance"]).unwrap_or(Decimal::ZERO)
            - first_optional_decimal(coin, &["debts", "debt"]).unwrap_or(Decimal::ZERO);
        let available = first_optional_decimal(coin, &["available"]).unwrap_or(total);
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: asset.into(),
            },
            total,
            available,
            source_version: None,
            observed_at_ns,
            source: "Bitget UTA private WS account".into(),
        }));
        for item in request
            .instruments
            .iter()
            .filter(|item| item.base_asset.eq_ignore_ascii_case(asset))
        {
            events.push(AccountEvent::Position(AccountPosition {
                net_side: None,
                key: PositionKey {
                    account: request.account.clone(),
                    market_type,
                    instrument: item.key.instrument.clone(),
                    side: PositionSide::OneWay,
                },
                quantity: total.max(Decimal::ZERO),
                entry_price: None,
                liquidation_price: None,
                leverage: None,
                risk_metrics: Vec::new(),
                source_version: None,
                observed_at_ns,
                source: "Bitget UTA private WS account".into(),
            }));
        }
    }
    Ok(())
}

fn parse_uta_position(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let symbol = first_text(row, &["symbol", "instId"])?;
    let Some(item) = instrument(request, market_type, symbol) else {
        return Ok(());
    };
    let side = futures_protocol::uta_position_side(row);
    let signed_quantity = futures_protocol::signed_uta_quantity(
        futures_protocol::required_position_quantity(row, "size")?,
        row,
    );
    let normalized = AccountPosition {
        net_side: None,
        key: PositionKey {
            account: request.account.clone(),
            market_type,
            instrument: item.key.instrument.clone(),
            side,
        },
        quantity: signed_quantity.abs(),
        entry_price: first_optional_decimal(row, &["avgPrice", "openPriceAvg"]),
        liquidation_price: first_optional_decimal(row, &["liqPrice", "liquidationPrice"]),
        leverage: first_optional_decimal(row, &["leverage"]),
        risk_metrics: futures_protocol::uta_position_risk_metrics(
            row,
            observed_at_ns,
            "Bitget UTA private WS position",
        ),
        source_version: u64_field(row, "updatedTime").or_else(|| u64_field(row, "uTime")),
        observed_at_ns,
        source: "Bitget UTA private WS position".into(),
    };
    events.push(
        if side == PositionSide::OneWay && futures_protocol::uta_has_explicit_one_way_mode(row) {
            AccountEvent::Position(normalized.with_net_quantity(signed_quantity))
        } else {
            AccountEvent::Position(normalized)
        },
    );
    Ok(())
}

fn parse_uta_order(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    if !uta_category_matches(row, market_type) {
        return Ok(());
    }
    let symbol = first_text(row, &["symbol", "instId"])?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(());
    }
    let side = order_side(text(row, "side")?)?;
    let Some((requested_quantity, filled_quantity)) = uta_order_quantities(row, market_type)?
    else {
        return Ok(());
    };
    events.push(AccountEvent::Order(AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            venue_order_id: text(row, "orderId")?.into(),
        },
        client_order_id: optional_text(row, "clientOid")
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        side,
        position_side: match optional_text(row, "holdSide")
            .or_else(|| optional_text(row, "posSide"))
        {
            Some("long") => PositionSide::Long,
            Some("short") => PositionSide::Short,
            _ => PositionSide::OneWay,
        },
        status: bitget_order_status(first_text(row, &["orderStatus", "status"])?)?,
        requested_quantity,
        filled_quantity,
        average_fill_price: first_optional_decimal(row, &["avgPrice", "priceAvg"]),
        cause: bitget_order_cause(row),
        reason: optional_text(row, "cancelReason")
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        source_version: u64_field(row, "updatedTime").or_else(|| u64_field(row, "uTime")),
        observed_at_ns,
        source: "Bitget UTA private WS order".into(),
    }));
    Ok(())
}

fn uta_order_quantities(
    row: &Value,
    market_type: MarketType,
) -> Result<Option<(Decimal, Decimal)>, AccountDataError> {
    let quote_market_buy = market_type == MarketType::Spot && is_spot_market_buy(row);
    let filled =
        first_optional_decimal(row, &["cumExecQty", "accBaseVolume"]).map(|value| value.abs());
    if quote_market_buy && filled.is_none() {
        return Ok(None);
    }
    let filled = filled.unwrap_or(Decimal::ZERO);
    let requested = if quote_market_buy {
        filled
    } else {
        first_decimal(row, &["qty", "size"])?.abs()
    };
    Ok(Some((requested, filled)))
}

fn parse_uta_fill(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    if !uta_category_matches(row, market_type) {
        return Ok(());
    }
    let symbol = first_text(row, &["symbol", "instId"])?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(());
    }
    let side = order_side(text(row, "side")?)?;
    let quantity = first_decimal(row, &["execQty", "baseVolume", "fillSize"])?.abs();
    let (fee_asset, fee) = uta_fee(row)?;
    events.push(AccountEvent::Fill(TradeFill {
        account: request.account.clone(),
        market_type,
        instrument: symbol.into(),
        fill_id: first_text(row, &["execId", "tradeId"])?.into(),
        venue_order_id: text(row, "orderId")?.into(),
        client_order_id: optional_text(row, "clientOid")
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        signed_quantity: if side == OrderSide::Buy {
            quantity
        } else {
            -quantity
        },
        price: first_decimal(row, &["execPrice", "price", "fillPrice"])?,
        fee_asset,
        fee,
        liquidity: match optional_text(row, "tradeScope") {
            Some("maker" | "M") => LiquidityRole::Maker,
            Some("taker" | "T") => LiquidityRole::Taker,
            _ => LiquidityRole::Unknown,
        },
        cause: bitget_order_cause(row),
        timestamp_ns: u64_field(row, "execTime")
            .or_else(|| u64_field(row, "fillTime"))
            .map_or(observed_at_ns, millis_to_nanos),
        source: "Bitget UTA private WS fill".into(),
    }));
    Ok(())
}

fn uta_category_matches(row: &Value, market_type: MarketType) -> bool {
    let Some(category) = optional_text(row, "category") else {
        return false;
    };
    if market_type == MarketType::Spot {
        category.eq_ignore_ascii_case("spot")
    } else {
        category.eq_ignore_ascii_case("usdt-futures")
            || category.eq_ignore_ascii_case("usdc-futures")
    }
}

fn uta_fee(row: &Value) -> Result<(Option<String>, Option<Decimal>), AccountDataError> {
    let entries = row
        .get("feeDetail")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Bitget UTA fill has no feeDetail".into()))?;
    let Some(first) = entries.first() else {
        return Ok((None, Some(Decimal::ZERO)));
    };
    let asset = text(first, "feeCoin")?;
    let mut total = Decimal::ZERO;
    for entry in entries {
        if text(entry, "feeCoin")? != asset {
            return Err(AccountDataError::Transport(
                "Bitget UTA fill mixed multiple fee assets".into(),
            ));
        }
        total += first_decimal(entry, &["fee", "totalFee"])?;
    }
    Ok((Some(asset.into()), Some(-total)))
}

fn bitget_order_status(value: &str) -> Result<OrderStatus, AccountDataError> {
    match value {
        "new" | "live" | "init" | "pending" => Ok(OrderStatus::Open),
        "partially_filled" | "partial-fill" | "partial_fill" => Ok(OrderStatus::PartiallyFilled),
        "filled" | "full-fill" | "full_fill" => Ok(OrderStatus::Filled),
        "canceled" | "cancelled" => Ok(OrderStatus::Cancelled),
        "rejected" | "fail" => Ok(OrderStatus::Rejected),
        other => Err(AccountDataError::Transport(format!(
            "unknown Bitget order status {other}"
        ))),
    }
}

fn bitget_order_cause(row: &Value) -> AccountOrderCause {
    let marker = format!(
        "{} {}",
        optional_text(row, "tradeSide").unwrap_or_default(),
        optional_text(row, "delegateType").unwrap_or_default()
    )
    .to_ascii_lowercase();
    if marker.contains("adl") || marker.contains("dte_sys") {
        AccountOrderCause::AutoDeleveraging
    } else if marker.contains("liquidation")
        || marker.contains("burst")
        || marker.contains("reduce_offset")
    {
        AccountOrderCause::Liquidation
    } else {
        AccountOrderCause::Regular
    }
}

fn parse_account(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let asset = first_text(row, &["coin", "marginCoin"])?;
    let available =
        first_optional_decimal(row, &["available", "availableBalance"]).unwrap_or(Decimal::ZERO);
    let total = first_optional_decimal(row, &["equity", "usdtEquity", "accountEquity"])
        .unwrap_or_else(|| {
            available + first_optional_decimal(row, &["frozen", "locked"]).unwrap_or(Decimal::ZERO)
        });
    let version = u64_field(row, "uTime");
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
        source: "Bitget private WS account".into(),
    }));
    if market_type != MarketType::Spot {
        let mut risk_metrics = futures_protocol::classic_account_risk_metrics(
            row,
            observed_at_ns,
            "Bitget private WS account",
        );
        if let Some(metric) = futures_protocol::classic_available_margin_metric(
            row,
            observed_at_ns,
            "Bitget private WS account",
        ) {
            risk_metrics.push(metric);
        }
        events.push(AccountEvent::Risk(AccountRisk {
            account: request.account.clone(),
            market_type,
            liquidation_probability: None,
            risk_metrics,
            source_version: version,
            observed_at_ns,
            source: "Bitget private WS account".into(),
        }));
    }
    if market_type == MarketType::Spot {
        for item in request
            .instruments
            .iter()
            .filter(|item| item.base_asset.eq_ignore_ascii_case(asset))
        {
            events.push(AccountEvent::Position(AccountPosition {
                net_side: None,
                key: PositionKey {
                    account: request.account.clone(),
                    market_type,
                    instrument: item.key.instrument.clone(),
                    side: PositionSide::OneWay,
                },
                quantity: total,
                entry_price: None,
                liquidation_price: None,
                leverage: None,
                risk_metrics: Vec::new(),
                source_version: version,
                observed_at_ns,
                source: "Bitget private WS account".into(),
            }));
        }
    }
    Ok(())
}

fn parse_order(
    row: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    events: &mut Vec<AccountEvent>,
) -> Result<(), AccountDataError> {
    let symbol = text(row, "instId")?;
    if instrument(request, market_type, symbol).is_none() {
        return Ok(());
    }
    let status = match text(row, "status")? {
        "new" | "live" | "init" => OrderStatus::Open,
        "partially_filled" | "partial-fill" | "partial_fill" => OrderStatus::PartiallyFilled,
        "filled" | "full-fill" | "full_fill" => OrderStatus::Filled,
        "canceled" | "cancelled" => OrderStatus::Cancelled,
        "rejected" => OrderStatus::Rejected,
        other => {
            return Err(AccountDataError::Transport(format!(
                "unknown Bitget order status {other}"
            )));
        }
    };
    let trade_side = optional_text(row, "tradeSide")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let cause = if trade_side.contains("adl") || trade_side.contains("dte_sys") {
        AccountOrderCause::AutoDeleveraging
    } else if trade_side.contains("burst") || optional_text(row, "enterPointSource") == Some("SYS")
    {
        AccountOrderCause::Liquidation
    } else {
        AccountOrderCause::Regular
    };
    let side = order_side(text(row, "side")?)?;
    let Some((requested_quantity, filled_quantity)) = classic_order_quantities(row, market_type)?
    else {
        return Ok(());
    };
    events.push(AccountEvent::Order(AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            venue_order_id: text(row, "orderId")?.into(),
        },
        client_order_id: optional_text(row, "clientOid")
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        side,
        position_side: match optional_text(row, "posSide") {
            Some("long") => PositionSide::Long,
            Some("short") => PositionSide::Short,
            _ => PositionSide::OneWay,
        },
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price: first_optional_decimal(row, &["priceAvg", "fillPrice"]),
        cause,
        reason: optional_text(row, "cancelReason")
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        source_version: u64_field(row, "uTime"),
        observed_at_ns,
        source: "Bitget private WS orders".into(),
    }));
    let last_fill = first_optional_decimal(row, &["baseVolume", "fillSize"])
        .unwrap_or(Decimal::ZERO)
        .abs();
    if last_fill > Decimal::ZERO
        && let Some(fill_id) = optional_text(row, "tradeId").filter(|value| !value.is_empty())
    {
        events.push(AccountEvent::Fill(TradeFill {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            fill_id: fill_id.into(),
            venue_order_id: text(row, "orderId")?.into(),
            client_order_id: optional_text(row, "clientOid")
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            signed_quantity: if side == OrderSide::Buy {
                last_fill
            } else {
                -last_fill
            },
            price: first_decimal(row, &["fillPrice", "priceAvg"])?,
            fee_asset: optional_text(row, "fillFeeCoin").map(str::to_owned),
            fee: first_optional_decimal(row, &["fillFee"]),
            liquidity: match optional_text(row, "tradeScope") {
                Some("M") => LiquidityRole::Maker,
                Some("T") => LiquidityRole::Taker,
                _ => LiquidityRole::Unknown,
            },
            cause,
            timestamp_ns: u64_field(row, "fillTime").map_or(observed_at_ns, millis_to_nanos),
            source: "Bitget private WS order fill".into(),
        }));
    }
    Ok(())
}

fn classic_order_quantities(
    row: &Value,
    market_type: MarketType,
) -> Result<Option<(Decimal, Decimal)>, AccountDataError> {
    let quote_market_buy = market_type == MarketType::Spot && is_spot_market_buy(row);
    let filled = first_optional_decimal(
        row,
        &["accBaseVolume", "baseVolume", "fillQuantity", "filledQty"],
    )
    .map(|value| value.abs());
    if quote_market_buy && filled.is_none() {
        return Ok(None);
    }
    let filled = filled.unwrap_or(Decimal::ZERO);
    let requested = if quote_market_buy {
        filled
    } else {
        first_decimal(row, &["size", "qty"])?.abs()
    };
    Ok(Some((requested, filled)))
}

fn validate(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Bitget
        || request
            .instruments
            .iter()
            .any(|item| item.key.market_type != market_type)
    {
        return Err(AccountDataError::InvalidRequest(
            "Bitget private stream request does not match product adapter".into(),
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
fn order_side(value: &str) -> Result<OrderSide, AccountDataError> {
    match value {
        "buy" => Ok(OrderSide::Buy),
        "sell" => Ok(OrderSide::Sell),
        other => Err(AccountDataError::Transport(format!(
            "unknown Bitget side {other}"
        ))),
    }
}
fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    optional_text(value, field)
        .ok_or_else(|| AccountDataError::Transport(format!("missing Bitget private field {field}")))
}
fn first_text<'a>(value: &'a Value, fields: &[&str]) -> Result<&'a str, AccountDataError> {
    fields
        .iter()
        .find_map(|field| optional_text(value, field))
        .ok_or_else(|| {
            AccountDataError::Transport(format!("missing Bitget private field {fields:?}"))
        })
}
fn optional_text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}
fn first_decimal(value: &Value, fields: &[&str]) -> Result<Decimal, AccountDataError> {
    first_optional_decimal(value, fields).ok_or_else(|| {
        AccountDataError::Transport(format!("invalid Bitget decimal field {fields:?}"))
    })
}
fn first_optional_decimal(value: &Value, fields: &[&str]) -> Option<Decimal> {
    fields.iter().find_map(|field| {
        optional_text(value, field)
            .filter(|value| !value.is_empty())
            .and_then(|value| value.parse().ok())
    })
}
fn u64_field(value: &Value, field: &str) -> Option<u64> {
    value.get(field).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
    })
}
fn millis_to_nanos(value: u64) -> i64 {
    i64::try_from(value.saturating_mul(1_000_000)).unwrap_or(i64::MAX)
}
fn unix_seconds() -> Result<u64, AccountDataError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| AccountDataError::Transport(error.to_string()))
        .map(|duration| duration.as_secs())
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

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::RiskMetricKind;
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope};
    fn request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bitget,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        }
    }

    /// 没有受管币对的账户仍要同步余额：空品种列表不能让私有流反复被拒并重连。
    #[test]
    fn accepts_an_account_without_managed_instruments() {
        let mut empty = request();
        empty.instruments.clear();
        for market_type in [MarketType::Spot, MarketType::UsdmFutures] {
            validate(&empty, market_type).unwrap();
        }
    }

    fn spot_request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bitget,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
            }],
        }
    }
    #[test]
    fn parses_adl_partial_fill_and_fill_fact() {
        let events = parse(&json!({"arg":{"channel":"orders"},"ts":"10","data":[{"instId":"BTCUSDT","orderId":"42","clientOid":"c1","side":"sell","posSide":"net","status":"partially_filled","size":"2","accBaseVolume":"1","baseVolume":"1","priceAvg":"100","fillPrice":"100","tradeId":"f1","tradeScope":"T","fillTime":"10","tradeSide":"dte_sys_adl_sell_in_single_side_mode","uTime":"10"}]}), &request(), BitgetAccountMode::Classic, MarketType::UsdmFutures).unwrap();
        assert!(
            matches!(&events[0], AccountEvent::Order(order) if order.cause == AccountOrderCause::AutoDeleveraging && order.status == OrderStatus::PartiallyFilled)
        );
        assert!(matches!(&events[1], AccountEvent::Fill(_)));
    }

    #[test]
    fn position_quantity_never_falls_back_to_available_size() {
        for (mode, arg, field) in [
            (
                BitgetAccountMode::Classic,
                json!({"channel":"positions"}),
                "total",
            ),
            (
                BitgetAccountMode::Unified,
                json!({"topic":"position"}),
                "size",
            ),
        ] {
            for invalid in [Value::Null, json!("invalid")] {
                let mut row = json!({
                    "instId":"BTCUSDT", "symbol":"BTCUSDT", "holdSide":"long",
                    "posSide":"long", "available":"0", "frozen":"2"
                });
                row[field] = invalid;
                assert!(
                    parse(
                        &json!({"arg":arg,"ts":"10","data":[row]}),
                        &request(),
                        mode,
                        MarketType::UsdmFutures,
                    )
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn classic_short_position_keeps_positive_magnitude() {
        let events = parse(
            &json!({"arg":{"channel":"positions"},"ts":"10","data":[{"instId":"BTCUSDT","holdSide":"short","total":"-2"}]}),
            &request(),
            BitgetAccountMode::Classic,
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
    fn classic_one_way_positions_emit_signed_net_direction() {
        for (hold_side, total, expected_net_side) in [
            ("long", "2", OrderSide::Buy),
            ("short", "-2", OrderSide::Sell),
        ] {
            let events = parse(
                &json!({"arg":{"channel":"positions"},"ts":"10","data":[{"instId":"BTCUSDT","posMode":"one_way_mode","holdSide":hold_side,"total":total}]}),
                &request(),
                BitgetAccountMode::Classic,
                MarketType::UsdmFutures,
            )
            .unwrap();
            assert!(matches!(
                &events[0],
                AccountEvent::Position(position)
                    if position.key.side == PositionSide::OneWay
                        && position.quantity == Decimal::from(2)
                        && position.net_side == Some(expected_net_side)
            ));
        }
    }

    #[test]
    fn classic_hedge_positions_keep_explicit_sides() {
        for (hold_side, expected_side) in
            [("long", PositionSide::Long), ("short", PositionSide::Short)]
        {
            let events = parse(
                &json!({"arg":{"channel":"positions"},"ts":"10","data":[{"instId":"BTCUSDT","posMode":"hedge_mode","holdSide":hold_side,"total":"2"}]}),
                &request(),
                BitgetAccountMode::Classic,
                MarketType::UsdmFutures,
            )
            .unwrap();
            assert!(matches!(
                &events[0],
                AccountEvent::Position(position)
                    if position.key.side == expected_side
                        && position.quantity == Decimal::from(2)
                        && position.net_side.is_none()
            ));
        }
    }

    #[test]
    fn spot_balance_stream_accepts_an_empty_instrument_scope() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bitget,
                account_id: "main".into(),
            },
            instruments: Vec::new(),
        };

        assert!(validate(&request, MarketType::Spot).is_ok());
    }

    #[test]
    fn classic_funding_account_update_keeps_balance_and_position_without_synthetic_funding() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bitget,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
            }],
        };
        let events = parse(
            &json!({"arg":{"channel":"account"},"ts":"10","data":[{"coin":"BTC","available":"1.5","equity":"2","businessType":"funding","instId":"BTCUSDT","balanceChange":"0.1","uTime":"10"}]}),
            &request,
            BitgetAccountMode::Classic,
            MarketType::Spot,
        )
        .unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Balance(balance)
                if balance.total == Decimal::from(2)
                    && balance.available == Decimal::new(15, 1)
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Position(position)
                if position.quantity == Decimal::from(2)
        )));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AccountEvent::Funding(_)))
        );
    }

    #[test]
    fn classic_account_stream_maps_crossed_risk_rate_without_union_amount() {
        let events = parse(
            &json!({
                "arg": {"channel": "account"},
                "ts": "10",
                "data": [{
                    "coin": "USDT",
                    "marginCoin": "USDT",
                    "available": "100",
                    "equity": "100",
                    "crossedRiskRate": "0.25",
                    "unionMm": "408.08",
                    "uTime": "10"
                }]
            }),
            &request(),
            BitgetAccountMode::Classic,
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Risk(risk)
                if risk.risk_metrics.len() == 2
                    && risk.risk_metrics[0].kind == RiskMetricKind::AccountMaintenanceRatio
                    && risk.risk_metrics[0].value == Some(Decimal::new(25, 2))
                    && risk.risk_metrics[0].currency.is_none()
                    && risk.risk_metrics[1].kind == RiskMetricKind::AvailableMargin
                    && risk.risk_metrics[1].value == Some(Decimal::from(100))
                    && risk.risk_metrics[1].currency.as_deref() == Some("USDT")
        )));
    }

    #[test]
    fn builds_mode_specific_private_subscriptions() {
        assert_eq!(
            subscription_args(BitgetAccountMode::Classic, MarketType::Spot),
            vec![
                json!({"instType":"SPOT","channel":"account","coin":"default"}),
                json!({"instType":"SPOT","channel":"orders","instId":"default"}),
            ]
        );
        assert_eq!(
            subscription_args(BitgetAccountMode::Unified, MarketType::UsdmFutures),
            vec![
                json!({"instType":"UTA","topic":"account"}),
                json!({"instType":"UTA","topic":"order"}),
                json!({"instType":"UTA","topic":"fill"}),
                json!({"instType":"UTA","topic":"position"}),
            ]
        );
    }

    #[test]
    fn parses_uta_position_order_and_fill_facts() {
        let request = request();
        let position = parse(
            &json!({"arg":{"instType":"UTA","topic":"position"},"ts":"10","data":[{"symbol":"BTCUSDT","holdMode":"hedge_mode","posSide":"short","size":"2","avgPrice":"100","liqPrice":"150","leverage":"10","updatedTime":"10"}]}),
            &request,
            BitgetAccountMode::Unified,
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(matches!(
            &position[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::Short
                    && position.quantity == Decimal::from(2)
                    && position.net_side.is_none()
        ));

        let one_way = parse(
            &json!({"arg":{"instType":"UTA","topic":"position"},"ts":"10","data":[{"symbol":"BTCUSDT","holdMode":"one_way_mode","posSide":"net","size":"-2","updatedTime":"10"}]}),
            &request,
            BitgetAccountMode::Unified,
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(matches!(
            &one_way[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::OneWay
                    && position.quantity == Decimal::from(2)
                    && position.net_side == Some(OrderSide::Sell)
        ));

        let missing_mode = parse(
            &json!({"arg":{"instType":"UTA","topic":"position"},"ts":"10","data":[{"symbol":"BTCUSDT","posSide":"short","size":"-2","updatedTime":"10"}]}),
            &request,
            BitgetAccountMode::Unified,
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(matches!(
            &missing_mode[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::Short
                    && position.quantity == Decimal::from(2)
                    && position.net_side.is_none()
        ));

        let order = parse(
            &json!({"arg":{"instType":"UTA","topic":"order"},"ts":"10","data":[{"category":"usdt-futures","symbol":"BTCUSDT","orderId":"42","clientOid":"c1","side":"sell","holdSide":"short","orderStatus":"filled","qty":"2","cumExecQty":"2","avgPrice":"100","updatedTime":"10"}]}),
            &request,
            BitgetAccountMode::Unified,
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(matches!(
            &order[0],
            AccountEvent::Order(order)
                if order.status == OrderStatus::Filled
                    && order.filled_quantity == Decimal::from(2)
        ));

        let fill = parse(
            &json!({"arg":{"instType":"UTA","topic":"fill"},"ts":"10","data":[{"category":"usdt-futures","symbol":"BTCUSDT","orderId":"42","clientOid":"c1","execId":"f1","side":"sell","holdSide":"short","tradeSide":"open","execQty":"2","execPrice":"100","execTime":"10","tradeScope":"taker","feeDetail":[{"feeCoin":"USDT","fee":"0.1"}]}]}),
            &request,
            BitgetAccountMode::Unified,
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(matches!(
            &fill[0],
            AccountEvent::Fill(fill)
                if fill.fill_id == "f1"
                    && fill.signed_quantity == Decimal::from(-2)
                    && fill.fee == Some(Decimal::new(-1, 1))
                    && fill.liquidity == LiquidityRole::Taker
        ));
    }

    #[test]
    fn parses_uta_spot_coin_balances() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bitget,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
            }],
        };
        let events = parse(
            &json!({"arg":{"instType":"UTA","topic":"account"},"ts":"10","data":[{"coin":[{"coin":"BTC","balance":"2","available":"1.5","debts":"0.25"}]}]}),
            &request,
            BitgetAccountMode::Unified,
            MarketType::Spot,
        )
        .unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Balance(balance)
                if balance.total == Decimal::new(175, 2)
                    && balance.available == Decimal::new(15, 1)
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Position(position)
                if position.quantity == Decimal::new(175, 2)
        )));
    }

    #[test]
    fn spot_market_buy_order_frames_keep_base_units_for_classic_and_uta() {
        let request = spot_request();
        let classic = parse(
            &json!({
                "arg": {"channel": "orders"},
                "ts": "10",
                "data": [{
                    "instId": "BTCUSDT",
                    "orderId": "42",
                    "clientOid": "c1",
                    "side": "buy",
                    "orderType": "market",
                    "status": "full_fill",
                    "size": "70",
                    "baseVolume": "0.00299",
                    "priceAvg": "23410",
                    "uTime": "10"
                }]
            }),
            &request,
            BitgetAccountMode::Classic,
            MarketType::Spot,
        )
        .unwrap();
        assert!(matches!(
            &classic[0],
            AccountEvent::Order(order)
                if order.status == OrderStatus::Filled
                    && order.requested_quantity == Decimal::new(299, 5)
                    && order.filled_quantity == Decimal::new(299, 5)
        ));

        let uta = parse(
            &json!({
                "arg": {"topic": "order"},
                "ts": "10",
                "data": [{
                    "category": "SPOT",
                    "symbol": "BTCUSDT",
                    "orderId": "42",
                    "clientOid": "c1",
                    "side": "buy",
                    "orderType": "market",
                    "orderStatus": "filled",
                    "qty": "0",
                    "amount": "70",
                    "cumExecQty": "0.00299",
                    "avgPrice": "23410",
                    "updatedTime": "10"
                }]
            }),
            &request,
            BitgetAccountMode::Unified,
            MarketType::Spot,
        )
        .unwrap();
        assert!(matches!(
            &uta[0],
            AccountEvent::Order(order)
                if order.status == OrderStatus::Filled
                    && order.requested_quantity == Decimal::new(299, 5)
                    && order.filled_quantity == Decimal::new(299, 5)
        ));
    }

    #[test]
    fn spot_market_buy_order_without_base_fill_is_ignored() {
        let events = parse(
            &json!({
                "arg": {"topic": "order"},
                "ts": "10",
                "data": [{
                    "category": "SPOT",
                    "symbol": "BTCUSDT",
                    "orderId": "42",
                    "side": "buy",
                    "orderType": "market",
                    "orderStatus": "filled",
                    "qty": "0",
                    "amount": "70"
                }]
            }),
            &spot_request(),
            BitgetAccountMode::Unified,
            MarketType::Spot,
        )
        .unwrap();
        assert!(events.is_empty());
    }
}
