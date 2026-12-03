//! Aster Futures 与 Spot 私有账户共享会话机制。
//!
//! 产品 Adapter 传入各自的账户请求与关闭信号，本模块复用签名 REST、私有 WebSocket 和事件解析；
//! 快照仓位仅输出请求声明的 instrument，空 scope 仍独立同步产品余额；全量清理使用单独的
//! Futures positionRisk 读取发现所有非零 native symbol，不把快照 scope 当作发现范围。
//! Futures 的原生 `positionAmt`/`pa` 符号在 `OneWay` 仓位中保留为净方向，Spot 钱包余额与现金仓位也在此归一化；产品生命周期入口和交易执行不属于本模块。

use crate::shared::{
    AsterCredentials, FUTURES_BASE, SPOT_BASE, client, signed_request, unix_nanos,
};
use adapter_polling::websocket::send as send_ws;
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    AccountBalance, AccountEvent, AccountInstrument, AccountOrderCause, AccountOrderKey,
    AccountOrderUpdate, AccountPosition, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    LiquidityRole, MarketType, OrderSide, OrderStatus, PositionKey, PositionSide, TradeFill, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink};
use futures_util::{Sink, StreamExt};
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::BTreeSet, str::FromStr, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const KEEPALIVE_INTERVAL: Duration = Duration::from_mins(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub(crate) struct AsterAccountSession {
    client: reqwest::Client,
    credentials: AsterCredentials,
}

impl AsterAccountSession {
    pub(crate) fn new(credentials: AsterCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: client()?,
            credentials,
        })
    }

    pub(crate) async fn fetch_futures_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_request(request, MarketType::Futures)?;
        let (position_rows, balance_rows) = tokio::try_join!(
            signed_request(
                &self.client,
                &self.credentials,
                Method::GET,
                FUTURES_BASE,
                "/fapi/v3/positionRisk",
                &[],
            ),
            signed_request(
                &self.client,
                &self.credentials,
                Method::GET,
                FUTURES_BASE,
                "/fapi/v3/balance",
                &[],
            ),
        )?;
        let observed_at_ns = unix_nanos()?;
        let positions = parse_futures_positions(&position_rows, request, observed_at_ns)?;
        let balances = parse_futures_balances(&balance_rows, request, observed_at_ns)?;
        let mut risks = arb_domain::account_risks(
            &request.account,
            [MarketType::Futures],
            None,
            observed_at_ns,
            "Aster signed REST futures snapshot",
        );
        for risk in &mut risks {
            risk.risk_metrics.extend(balances.iter().map(|balance| {
                arb_domain::RiskMetric::available_margin(
                    Some(balance.available),
                    &balance.key.asset,
                    observed_at_ns,
                    "Aster /fapi/v3/balance availableBalance",
                )
            }));
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: vec![MarketType::Futures],
            positions,
            balances,
            risks,
            observed_at_ns,
            source: "Aster signed REST futures snapshot".into(),
        })
    }

    pub(crate) async fn futures_position_instruments(
        &self,
    ) -> Result<Vec<String>, AccountDataError> {
        let value = signed_request(
            &self.client,
            &self.credentials,
            Method::GET,
            FUTURES_BASE,
            "/fapi/v3/positionRisk",
            &[],
        )
        .await?;
        let rows = value.as_array().ok_or_else(|| {
            AccountDataError::Transport("Aster positionRisk is not an array".into())
        })?;
        let mut symbols = BTreeSet::new();
        for row in rows {
            let symbol = text(row, "symbol")?;
            let amount = decimal(row, "positionAmt")?;
            if !amount.is_zero() {
                symbols.insert(symbol.to_owned());
            }
        }
        Ok(symbols.into_iter().collect())
    }

    pub(crate) async fn fetch_spot_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_request(request, MarketType::Spot)?;
        let value = signed_request(
            &self.client,
            &self.credentials,
            Method::GET,
            SPOT_BASE,
            "/api/v3/account",
            &[],
        )
        .await?;
        if value.get("canTrade").and_then(Value::as_bool) == Some(false) {
            return Err(AccountDataError::Rejected {
                status: 200,
                code: "aster_spot_trade_disabled".into(),
                message: "Aster spot account has canTrade=false".into(),
            });
        }
        let observed_at_ns = unix_nanos()?;
        let balances = parse_spot_balances(&value, request, observed_at_ns)?;
        let positions = spot_positions(&balances, request, observed_at_ns);
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: vec![MarketType::Spot],
            positions,
            balances,
            risks: arb_domain::account_risks(
                &request.account,
                [MarketType::Spot],
                None,
                observed_at_ns,
                "Aster signed REST spot snapshot",
            ),
            observed_at_ns,
            source: "Aster signed REST spot snapshot".into(),
        })
    }

    pub(crate) async fn run_futures_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        validate_request(&request, MarketType::Futures)?;
        run_stream(
            &self.client,
            &self.credentials,
            StreamProfile::Futures,
            request,
            sink,
            shutdown,
        )
        .await
    }

    pub(crate) async fn run_spot_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        validate_request(&request, MarketType::Spot)?;
        run_stream(
            &self.client,
            &self.credentials,
            StreamProfile::Spot,
            request,
            sink,
            shutdown,
        )
        .await
    }
}

#[derive(Clone, Copy)]
enum StreamProfile {
    Futures,
    Spot,
}

impl StreamProfile {
    const fn base(self) -> &'static str {
        match self {
            Self::Futures => FUTURES_BASE,
            Self::Spot => SPOT_BASE,
        }
    }

    const fn listen_key_path(self) -> &'static str {
        match self {
            Self::Futures => "/fapi/v3/listenKey",
            Self::Spot => "/api/v3/listenKey",
        }
    }

    const fn websocket_base(self) -> &'static str {
        match self {
            Self::Futures => "wss://fstream.asterdex.com/ws/",
            Self::Spot => "wss://sstream.asterdex.com/ws/",
        }
    }
}

// 1. 可取消地取得 ListenKey 并连接；2. 独占续期、心跳与账户投递，取消覆盖分支内等待。
// 3. 结束后最多等待 1 秒 Close，再返回 Supervisor，由上层持有重连和停机 join。
async fn run_stream(
    client: &reqwest::Client,
    credentials: &AsterCredentials,
    profile: StreamProfile,
    request: AccountSnapshotRequest,
    sink: Arc<dyn AccountEventSink>,
    shutdown: CancellationToken,
) -> Result<(), AccountDataError> {
    let Some(listen) = shutdown
        .run_until_cancelled(signed_request(
            client,
            credentials,
            Method::POST,
            profile.base(),
            profile.listen_key_path(),
            &[],
        ))
        .await
    else {
        return Ok(());
    };
    let listen = listen?;
    let listen_key = listen
        .get("listenKey")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AccountDataError::Transport("Aster omitted listenKey".into()))?;
    let connect = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async(format!("{}{}", profile.websocket_base(), listen_key)),
    );
    let (mut socket, _) = tokio::select! {
        () = shutdown.cancelled() => return Ok(()),
        result = connect => result
            .map_err(|_| AccountDataError::Transport("Aster private WS connect timed out".into()))?
            .map_err(|error| AccountDataError::Transport(error.to_string()))?,
    };

    let result = shutdown
        .run_until_cancelled(async {
            let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
            keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            keepalive.tick().await;
            let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let idle = tokio::time::sleep(adapter_polling::websocket::IDLE_TIMEOUT);
            tokio::pin!(idle);

            loop {
                tokio::select! {
                    _ = keepalive.tick() => {
                        signed_request(
                            client,
                            credentials,
                            Method::PUT,
                            profile.base(),
                            profile.listen_key_path(),
                            &[],
                        ).await?;
                    }
                    _ = heartbeat.tick() => {
                        send_ws(&mut socket, tokio_tungstenite::tungstenite::Message::Ping(Vec::new().into()))
                            .await
                            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
                    }
                    () = &mut idle => {
                        return Err(AccountDataError::Transport("Aster private WS idle timeout".into()));
                    }
                    message = socket.next() => {
                        let message = message
                            .ok_or(AccountDataError::UnexpectedStreamEnd)?
                            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
                        idle.as_mut().reset(tokio::time::Instant::now() + adapter_polling::websocket::IDLE_TIMEOUT);
                        let Some(text) = process_incoming_message(&mut socket, message).await? else {
                            continue;
                        };
                        let value: Value = serde_json::from_str(&text).map_err(|error| {
                            AccountDataError::Transport(format!("invalid Aster private event: {error}"))
                        })?;
                        if value.get("e").and_then(Value::as_str) == Some("listenKeyExpired") {
                            return Err(AccountDataError::UnexpectedStreamEnd);
                        }
                        for event in parse_stream_events(profile, &value, &request)? {
                            sink.apply_account_event(event).await?;
                        }
                    }
                }
            }
        })
        .await
        .unwrap_or(Ok(()));
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}

async fn process_incoming_message<S>(
    socket: &mut S,
    message: tokio_tungstenite::tungstenite::Message,
) -> Result<Option<String>, AccountDataError>
where
    S: Sink<tokio_tungstenite::tungstenite::Message, Error = tokio_tungstenite::tungstenite::Error>
        + Unpin,
{
    match message {
        tokio_tungstenite::tungstenite::Message::Text(text) => Ok(Some(text.to_string())),
        tokio_tungstenite::tungstenite::Message::Ping(payload) => {
            send_ws(
                socket,
                tokio_tungstenite::tungstenite::Message::Pong(payload),
            )
            .await
            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
            Ok(None)
        }
        tokio_tungstenite::tungstenite::Message::Close(_) => {
            Err(AccountDataError::UnexpectedStreamEnd)
        }
        tokio_tungstenite::tungstenite::Message::Pong(_)
        | tokio_tungstenite::tungstenite::Message::Binary(_)
        | tokio_tungstenite::tungstenite::Message::Frame(_) => Ok(None),
    }
}

fn parse_stream_events(
    profile: StreamProfile,
    value: &Value,
    request: &AccountSnapshotRequest,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let event = value
        .get("e")
        .ok_or_else(|| DataParseError::missing("e"))?
        .as_str()
        .filter(|event| !event.is_empty())
        .ok_or_else(|| DataParseError::unparseable("e"))?;
    match (profile, event) {
        (StreamProfile::Futures, "ACCOUNT_UPDATE") => futures_account_events(value, request),
        (StreamProfile::Futures, "ORDER_TRADE_UPDATE") => {
            let order = value.get("o").ok_or_else(|| {
                AccountDataError::Transport("Aster order update omitted o".into())
            })?;
            order_events(order, value, request, MarketType::Futures)
        }
        (StreamProfile::Spot, "outboundAccountPosition") => spot_balance_events(value, request),
        (StreamProfile::Spot, "executionReport") => {
            order_events(value, value, request, MarketType::Spot)
        }
        (_, "ACCOUNT_CONFIG_UPDATE" | "balanceUpdate" | "announcement" | "tradepro") => {
            Ok(Vec::new())
        }
        _ => Ok(Vec::new()),
    }
}

fn futures_account_events(
    value: &Value,
    request: &AccountSnapshotRequest,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let payload = value
        .get("a")
        .ok_or_else(|| AccountDataError::Transport("Aster ACCOUNT_UPDATE omitted a".into()))?;
    let observed_at_ns = event_time_ns(value)?;
    let source_version = first_u64(value, &["E", "T"]);
    let mut events = Vec::new();
    for row in optional_array(payload, "B")? {
        let total = decimal(row, "wb")?;
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type: MarketType::Futures,
                asset: text(row, "a")?.into(),
            },
            total,
            available: optional_decimal(row, "cw").unwrap_or(total),
            source_version,
            observed_at_ns,
            source: "Aster Futures ACCOUNT_UPDATE".into(),
        }));
    }
    for row in optional_array(payload, "P")? {
        let symbol = text(row, "s")?;
        let Some(instrument) = find_instrument(request, symbol) else {
            continue;
        };
        let side = position_side(row.get("ps").and_then(Value::as_str));
        let signed_quantity = decimal(row, "pa")?;
        events.push(AccountEvent::Position(position_from_native_quantity(
            request,
            instrument,
            side,
            signed_quantity,
            optional_nonzero_decimal(row, "ep"),
            None,
            None,
            source_version,
            observed_at_ns,
            "Aster Futures ACCOUNT_UPDATE",
        )));
    }
    Ok(events)
}

fn spot_balance_events(
    value: &Value,
    request: &AccountSnapshotRequest,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let observed_at_ns = event_time_ns(value)?;
    let source_version = first_u64(value, &["u", "E"]);
    let mut events = Vec::new();
    for row in optional_array(value, "B")? {
        let asset = text(row, "a")?;
        let free = decimal(row, "f")?;
        let locked = decimal(row, "l")?;
        let total = free + locked;
        events.push(AccountEvent::Balance(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type: MarketType::Spot,
                asset: asset.into(),
            },
            total,
            available: free,
            source_version,
            observed_at_ns,
            source: "Aster Spot outboundAccountPosition".into(),
        }));
        for instrument in request
            .instruments
            .iter()
            .filter(|instrument| instrument.base_asset.eq_ignore_ascii_case(asset))
        {
            events.push(AccountEvent::Position(position(
                request,
                instrument,
                PositionSide::OneWay,
                total,
                None,
                None,
                None,
                source_version,
                observed_at_ns,
                "Aster Spot outboundAccountPosition",
            )));
        }
    }
    Ok(events)
}

fn order_events(
    order: &Value,
    envelope: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let symbol = text(order, "s")?;
    if find_instrument(request, symbol).is_none() {
        return Ok(Vec::new());
    }
    let venue_order_id = id(order, "i")?;
    let side = match text(order, "S")? {
        "BUY" => OrderSide::Buy,
        "SELL" => OrderSide::Sell,
        _ => {
            return Err(AccountDataError::Transport(
                "invalid Aster order side".into(),
            ));
        }
    };
    let position_side = if market_type == MarketType::Spot {
        PositionSide::OneWay
    } else {
        position_side(order.get("ps").and_then(Value::as_str))
    };
    let status = order_status(text(order, "X")?)?;
    let requested_quantity = decimal(order, "q")?;
    let filled_quantity = decimal(order, "z")?;
    let observed_at_ns = event_time_ns(envelope)?;
    let source_version = first_u64(envelope, &["E", "T"]);
    let client_order_id = order
        .get("c")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let average_fill_price = optional_nonzero_decimal(order, "ap").or_else(|| {
        let quote = optional_decimal(order, "Z")?;
        (!filled_quantity.is_zero()).then_some(quote / filled_quantity)
    });
    let source = format!("Aster {market_type:?} private order event");
    let mut events = vec![AccountEvent::Order(AccountOrderUpdate {
        key: AccountOrderKey {
            account: request.account.clone(),
            market_type,
            instrument: symbol.into(),
            venue_order_id: venue_order_id.clone(),
        },
        client_order_id: client_order_id.clone(),
        side,
        position_side,
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price,
        cause: order_cause(order.get("c").and_then(Value::as_str)),
        reason: None,
        source_version,
        observed_at_ns,
        source: source.clone(),
    })];
    if order.get("x").and_then(Value::as_str) == Some("TRADE") {
        let quantity = decimal(order, "l")?;
        if !quantity.is_zero() {
            events.push(AccountEvent::Fill(TradeFill {
                account: request.account.clone(),
                market_type,
                instrument: symbol.into(),
                fill_id: id(order, "t")?,
                venue_order_id,
                client_order_id,
                signed_quantity: if side == OrderSide::Sell {
                    -quantity
                } else {
                    quantity
                },
                price: decimal(order, "L")?,
                fee_asset: order
                    .get("N")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned),
                // Aster follows Binance's positive commission magnitude. Normalize private fills
                // to the same signed convention as REST history: costs negative, rebates positive.
                fee: optional_decimal(order, "n").map(|value| -value),
                liquidity: if order.get("m").and_then(Value::as_bool) == Some(true) {
                    LiquidityRole::Maker
                } else {
                    LiquidityRole::Taker
                },
                cause: order_cause(order.get("c").and_then(Value::as_str)),
                timestamp_ns: observed_at_ns,
                source,
            }));
        }
    }
    Ok(events)
}

fn parse_futures_positions(
    value: &Value,
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
) -> Result<Vec<AccountPosition>, AccountDataError> {
    let rows = value
        .as_array()
        .ok_or_else(|| AccountDataError::Transport("Aster positionRisk is not an array".into()))?;
    let mut positions = Vec::new();
    // Positions must remain within the declared catalog scope, including an empty scope.
    // Wallet coverage is independent and still synchronizes in fetch_futures_snapshot.
    for instrument in &request.instruments {
        let matches = rows.iter().filter(|row| {
            row.get("symbol").and_then(Value::as_str) == Some(instrument.key.instrument.as_str())
        });
        let mut found = false;
        for row in matches {
            found = true;
            let side = position_side(row.get("positionSide").and_then(Value::as_str));
            let signed_quantity = decimal(row, "positionAmt")?;
            positions.push(position_from_native_quantity(
                request,
                instrument,
                side,
                signed_quantity,
                optional_nonzero_decimal(row, "entryPrice"),
                optional_nonzero_decimal(row, "liquidationPrice"),
                optional_nonzero_decimal(row, "leverage"),
                first_u64(row, &["updateTime"]),
                observed_at_ns,
                "Aster REST /fapi/v3/positionRisk",
            ));
        }
        if !found {
            positions.push(position(
                request,
                instrument,
                PositionSide::OneWay,
                Decimal::ZERO,
                None,
                None,
                None,
                None,
                observed_at_ns,
                "Aster REST /fapi/v3/positionRisk",
            ));
        }
    }
    Ok(positions)
}

fn parse_futures_balances(
    value: &Value,
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
) -> Result<Vec<AccountBalance>, AccountDataError> {
    value
        .as_array()
        .ok_or_else(|| AccountDataError::Transport("Aster balance is not an array".into()))?
        .iter()
        .map(|row| {
            Ok(AccountBalance {
                key: BalanceKey {
                    account: request.account.clone(),
                    market_type: MarketType::Futures,
                    asset: text(row, "asset")?.into(),
                },
                total: decimal(row, "balance")?,
                available: decimal(row, "availableBalance")?,
                source_version: first_u64(row, &["updateTime"]),
                observed_at_ns,
                source: "Aster REST /fapi/v3/balance".into(),
            })
        })
        .collect()
}

fn parse_spot_balances(
    value: &Value,
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
) -> Result<Vec<AccountBalance>, AccountDataError> {
    optional_array(value, "balances")?
        .iter()
        .map(|row| {
            let free = decimal(row, "free")?;
            let locked = decimal(row, "locked")?;
            Ok(AccountBalance {
                key: BalanceKey {
                    account: request.account.clone(),
                    market_type: MarketType::Spot,
                    asset: text(row, "asset")?.into(),
                },
                total: free + locked,
                available: free,
                source_version: first_u64(value, &["updateTime"]),
                observed_at_ns,
                source: "Aster REST /api/v3/account".into(),
            })
        })
        .collect()
}

fn spot_positions(
    balances: &[AccountBalance],
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
) -> Vec<AccountPosition> {
    request
        .instruments
        .iter()
        .map(|instrument| {
            let quantity = balances
                .iter()
                .find(|balance| {
                    balance
                        .key
                        .asset
                        .eq_ignore_ascii_case(&instrument.base_asset)
                })
                .map_or(Decimal::ZERO, |balance| balance.total);
            position(
                request,
                instrument,
                PositionSide::OneWay,
                quantity,
                None,
                None,
                None,
                None,
                observed_at_ns,
                "Aster REST /api/v3/account",
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn position(
    request: &AccountSnapshotRequest,
    instrument: &AccountInstrument,
    side: PositionSide,
    quantity: Decimal,
    entry_price: Option<Decimal>,
    liquidation_price: Option<Decimal>,
    leverage: Option<Decimal>,
    source_version: Option<u64>,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    AccountPosition {
        risk_metrics: Vec::new(),
        net_side: None,
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side,
        },
        quantity,
        entry_price,
        liquidation_price,
        leverage,
        source_version,
        observed_at_ns,
        source: source.into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn position_from_native_quantity(
    request: &AccountSnapshotRequest,
    instrument: &AccountInstrument,
    side: PositionSide,
    signed_quantity: Decimal,
    entry_price: Option<Decimal>,
    liquidation_price: Option<Decimal>,
    leverage: Option<Decimal>,
    source_version: Option<u64>,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    position(
        request,
        instrument,
        side,
        signed_quantity.abs(),
        entry_price,
        liquidation_price,
        leverage,
        source_version,
        observed_at_ns,
        source,
    )
    .with_net_quantity(signed_quantity)
}

fn validate_request(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Aster
        || request
            .instruments
            .iter()
            .any(|instrument| instrument.key.market_type != market_type)
    {
        return Err(AccountDataError::InvalidRequest(format!(
            "Aster {market_type:?} Adapter received another account product"
        )));
    }
    Ok(())
}

fn find_instrument<'a>(
    request: &'a AccountSnapshotRequest,
    symbol: &str,
) -> Option<&'a AccountInstrument> {
    request
        .instruments
        .iter()
        .find(|instrument| instrument.key.instrument == symbol)
}

fn optional_array<'a>(value: &'a Value, field: &str) -> Result<&'a [Value], AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| AccountDataError::Transport(format!("Aster omitted array {field}")))
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| AccountDataError::Transport(format!("Aster omitted text {field}")))
}

fn decimal(value: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    value
        .get(field)
        .and_then(value_text)
        .and_then(|value| Decimal::from_str(&value).ok())
        .ok_or_else(|| AccountDataError::Transport(format!("invalid Aster decimal {field}")))
}

fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(value_text)
        .and_then(|value| Decimal::from_str(&value).ok())
}

fn optional_nonzero_decimal(value: &Value, field: &str) -> Option<Decimal> {
    optional_decimal(value, field).filter(|value| !value.is_zero())
}

fn id(value: &Value, field: &str) -> Result<String, AccountDataError> {
    value
        .get(field)
        .and_then(value_text)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AccountDataError::Transport(format!("Aster omitted id {field}")))
}

fn value_text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
}

fn first_u64(value: &Value, fields: &[&str]) -> Option<u64> {
    fields.iter().find_map(|field| {
        value
            .get(*field)
            .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
    })
}

fn position_side(value: Option<&str>) -> PositionSide {
    match value {
        Some("LONG") => PositionSide::Long,
        Some("SHORT") => PositionSide::Short,
        _ => PositionSide::OneWay,
    }
}

fn order_status(value: &str) -> Result<OrderStatus, AccountDataError> {
    match value {
        "NEW" | "PENDING_NEW" | "NEW_INSURANCE" | "NEW_ADL" => Ok(OrderStatus::Open),
        "PARTIALLY_FILLED" => Ok(OrderStatus::PartiallyFilled),
        "FILLED" => Ok(OrderStatus::Filled),
        "CANCELED" | "CANCELLED" | "TRADE_PREVENTION" => Ok(OrderStatus::Cancelled),
        "REJECTED" => Ok(OrderStatus::Rejected),
        "EXPIRED" | "EXPIRED_IN_MATCH" | "CALCULATED" => Ok(OrderStatus::Expired),
        _ => Err(AccountDataError::Transport(format!(
            "unknown Aster order status {value}"
        ))),
    }
}

fn order_cause(client_order_id: Option<&str>) -> AccountOrderCause {
    // External orders may omit a client order identifier.
    let client_order_id = client_order_id.unwrap_or_default();
    if client_order_id.starts_with("autoclose-") {
        AccountOrderCause::Liquidation
    } else if client_order_id.starts_with("adl_autoclose") {
        AccountOrderCause::AutoDeleveraging
    } else {
        AccountOrderCause::Regular
    }
}

fn event_time_ns(value: &Value) -> Result<i64, AccountDataError> {
    let milliseconds = first_u64(value, &["T", "E", "O"]).ok_or_else(|| {
        AccountDataError::Transport("Aster private event omitted timestamp".into())
    })?;
    let nanos = milliseconds.checked_mul(1_000_000).ok_or_else(|| {
        AccountDataError::Transport("Aster private timestamp is out of range".into())
    })?;
    i64::try_from(nanos)
        .map_err(|_| AccountDataError::Transport("Aster timestamp is out of range".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_adapter_testkit::account_snapshot_request;
    use arb_domain::RiskMetricKind;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, connect_async, tungstenite::Message};

    #[test]
    fn missing_or_invalid_private_event_type_degrades_account_data() {
        use arb_domain::data_anomaly::DataErrorKind;

        for (profile, market) in [
            (StreamProfile::Spot, MarketType::Spot),
            (StreamProfile::Futures, MarketType::Futures),
        ] {
            let request = account_snapshot_request(Venue::Aster, market);
            for (row, kind) in [
                (serde_json::json!({}), DataErrorKind::Missing),
                (serde_json::json!({"e": 0}), DataErrorKind::Unparseable),
            ] {
                let error = parse_stream_events(profile, &row, &request).unwrap_err();
                assert_eq!(error.data_anomaly(), Some((kind, "e")));
            }
        }
    }

    #[test]
    fn empty_futures_scope_does_not_emit_uncovered_positions() {
        let mut request = account_snapshot_request(Venue::Aster, MarketType::Futures);
        request.instruments.clear();
        let value = serde_json::json!([
            {"symbol":"BTCUSDT", "positionSide":"LONG", "positionAmt":"2"}
        ]);
        assert!(
            parse_futures_positions(&value, &request, 1)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn parses_aster_futures_position_risk() {
        let value = serde_json::json!([{
            "symbol":"BTCUSDT", "positionSide":"SHORT", "positionAmt":"2",
            "entryPrice":"100", "liquidationPrice":"80", "leverage":"5", "updateTime":7
        }]);
        let positions = parse_futures_positions(
            &value,
            &account_snapshot_request(Venue::Aster, MarketType::Futures),
            1,
        )
        .unwrap();
        assert_eq!(positions[0].quantity, Decimal::new(2, 0));
        assert_eq!(positions[0].key.side, PositionSide::Short);
        assert_eq!(positions[0].net_side, None);
    }

    #[test]
    fn futures_balance_available_becomes_native_margin_in_its_asset() {
        let balances = parse_futures_balances(
            &serde_json::json!([{
                "asset": "USDT",
                "balance": "100",
                "availableBalance": "12.5"
            }]),
            &account_snapshot_request(Venue::Aster, MarketType::Futures),
            1,
        )
        .unwrap();
        let balance = &balances[0];
        let metric = arb_domain::RiskMetric::available_margin(
            Some(balance.available),
            &balance.key.asset,
            1,
            "fixture",
        );

        assert_eq!(metric.kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metric.value, Some(Decimal::new(125, 1)));
        assert_eq!(metric.currency.as_deref(), Some("USDT"));
    }

    #[test]
    fn preserves_aster_one_way_native_direction_and_magnitude() {
        let value = serde_json::json!([
            {"symbol":"BTCUSDT", "positionSide":"BOTH", "positionAmt":"-2", "updateTime":7},
            {"symbol":"BTCUSDT", "positionSide":"BOTH", "positionAmt":"3", "updateTime":8},
            {"symbol":"BTCUSDT", "positionSide":"BOTH", "positionAmt":"0", "updateTime":9}
        ]);
        let positions = parse_futures_positions(
            &value,
            &account_snapshot_request(Venue::Aster, MarketType::Futures),
            1,
        )
        .unwrap();
        assert_eq!(positions.len(), 3);
        assert_eq!(positions[0].quantity, Decimal::from(2));
        assert_eq!(positions[0].net_side, Some(OrderSide::Sell));
        assert_eq!(positions[1].quantity, Decimal::from(3));
        assert_eq!(positions[1].net_side, Some(OrderSide::Buy));
        assert_eq!(positions[2].quantity, Decimal::ZERO);
        assert_eq!(positions[2].net_side, None);
    }

    #[test]
    fn preserves_aster_one_way_ws_native_direction_and_magnitude() {
        let events = parse_stream_events(
            StreamProfile::Futures,
            &serde_json::json!({
                "e":"ACCOUNT_UPDATE", "E":10,
                "a":{"B":[],"P":[{"s":"BTCUSDT","ps":"BOTH","pa":"-2"}]}
            }),
            &account_snapshot_request(Venue::Aster, MarketType::Futures),
        )
        .unwrap();
        assert!(matches!(
            &events[0],
            AccountEvent::Position(position)
                if position.key.side == PositionSide::OneWay
                    && position.quantity == Decimal::from(2)
                    && position.net_side == Some(OrderSide::Sell)
        ));
    }

    #[test]
    fn rejects_wrong_product_before_network_access() {
        assert!(
            validate_request(
                &account_snapshot_request(Venue::Aster, MarketType::Spot),
                MarketType::Futures,
            )
            .is_err()
        );
    }

    #[test]
    fn private_trade_normalizes_commission_to_a_negative_cost() {
        let value = serde_json::json!({
            "e":"ORDER_TRADE_UPDATE", "E":10,
            "o":{
                "s":"BTCUSDT", "c":"client-1", "S":"BUY", "ps":"LONG",
                "X":"FILLED", "x":"TRADE", "i":42, "q":"0.5", "z":"0.5",
                "ap":"100", "l":"0.5", "L":"100", "t":7,
                "n":"0.01", "N":"USDT", "m":false
            }
        });
        let events = parse_stream_events(
            StreamProfile::Futures,
            &value,
            &account_snapshot_request(Venue::Aster, MarketType::Futures),
        )
        .unwrap();
        let AccountEvent::Fill(fill) = &events[1] else {
            panic!("expected fill")
        };
        assert_eq!(fill.fee, Some(Decimal::new(-1, 2)));
    }

    #[tokio::test]
    async fn private_ws_control_frames_do_not_enter_json_parser() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let connect = tokio::spawn(connect_async(format!("ws://{address}")));
        let (stream, _) = listener.accept().await.unwrap();
        let mut peer = accept_async(stream).await.unwrap();
        let (mut socket, _) = connect.await.unwrap().unwrap();

        let ping_payload = vec![0xff, 0xfe, 0xfd];
        peer.send(Message::Ping(ping_payload.clone().into()))
            .await
            .unwrap();
        let inbound = tokio::time::timeout(Duration::from_secs(1), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            process_incoming_message(&mut socket, inbound)
                .await
                .unwrap()
                .is_none()
        );
        let outbound = tokio::time::timeout(Duration::from_secs(1), peer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let Message::Pong(payload) = outbound else {
            panic!("expected Pong response");
        };
        assert_eq!(payload.as_ref(), ping_payload.as_slice());

        peer.send(Message::Pong(Vec::new().into())).await.unwrap();
        let inbound = tokio::time::timeout(Duration::from_secs(1), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            process_incoming_message(&mut socket, inbound)
                .await
                .unwrap()
                .is_none()
        );

        peer.send(Message::Close(None)).await.unwrap();
        let inbound = tokio::time::timeout(Duration::from_secs(1), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(
            process_incoming_message(&mut socket, inbound).await,
            Err(AccountDataError::UnexpectedStreamEnd)
        ));
    }
}
