//! Binance 跨功能复用的签名 REST、凭据和账户/订单字段转换工具。
//!
//! 本模块接收产品请求参数与密钥，生成 HMAC 查询并解析共享的现金、衍生品和订单字段；衍生品
//! `OneWay` `positionAmt` 的符号通过统一账户仓位方向保留。它不发起长生命周期会话、不维护订阅状态，
//! 也不决定某个产品的端点或业务边界。下单与按 client ID 查单时在 wire 层加 broker 前缀，
//! 读回时还原本地身份。

use crate::shared::broker::{BINANCE_FUTURES_BROKER_ID, BINANCE_SPOT_BROKER_ID};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    AccountBalance, AccountInstrument, AccountPosition, AccountSnapshotRequest, BalanceKey,
    MarketType, OrderLocator, OrderSide, OrderState, OrderStatus, OrderType, PositionKey,
    PositionSide, SubmitOrder, TimeInForce, Venue,
};
use arb_ports::{AccountDataError, OrderExecutionError};
use hmac::{Hmac, Mac};
use reqwest::header::HeaderValue;
use rust_decimal::Decimal;
use serde_json::Value;
use sha2::Sha256;
use std::{fmt, time::Duration};
use url::form_urlencoded;

type HmacSha256 = Hmac<Sha256>;

/// Documented funds refusals establish that submit created no order. `-2013 NO_SUCH_ORDER` is the
/// documented "order does not exist" answer; the repair scanner corroborates it before settling.
/// Other response codes retain the existing uncertainty semantics.
pub(crate) fn order_rejection(
    status: u16,
    code: impl Into<String>,
    message: impl Into<String>,
) -> OrderExecutionError {
    let code = code.into();
    let message = message.into();
    if status < 500
        && (matches!(code.as_str(), "-2018" | "-2019")
            || code == "-2010"
                && message == "Account has insufficient balance for requested action.")
    {
        OrderExecutionError::insufficient_funds(code, message)
    } else if status < 500 && code == "-2013" {
        OrderExecutionError::order_not_found(code, message)
    } else {
        OrderExecutionError::rejected(status, code, message)
    }
}

/// Credentials shared by Binance's signed REST products.
#[derive(Clone)]
pub struct BinanceCredentials {
    api_key: String,
    api_secret: String,
}

impl BinanceCredentials {
    #[must_use]
    pub fn new(api_key: impl Into<String>, api_secret: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            api_secret: api_secret.into(),
        }
    }

    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    pub(crate) fn api_secret(&self) -> &str {
        &self.api_secret
    }
}

impl fmt::Debug for BinanceCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BinanceCredentials")
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .finish()
    }
}

pub(crate) fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())
}

pub(crate) fn sign(secret: &str, payload: &str) -> Result<String, String> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| "invalid HMAC secret".to_owned())?;
    mac.update(payload.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

pub(crate) fn header(value: &str) -> Result<HeaderValue, String> {
    HeaderValue::from_str(value).map_err(|_| "invalid API key header".to_owned())
}

pub(crate) async fn signed_get(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    base: &str,
    path: &str,
    recv_window_ms: u64,
) -> Result<Value, AccountDataError> {
    signed_request(
        client,
        credentials,
        reqwest::Method::GET,
        base,
        path,
        recv_window_ms,
    )
    .await
}

pub(crate) async fn signed_post(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    base: &str,
    path: &str,
    recv_window_ms: u64,
) -> Result<Value, AccountDataError> {
    signed_request(
        client,
        credentials,
        reqwest::Method::POST,
        base,
        path,
        recv_window_ms,
    )
    .await
}

async fn signed_request(
    client: &reqwest::Client,
    credentials: &BinanceCredentials,
    method: reqwest::Method,
    base: &str,
    path: &str,
    recv_window_ms: u64,
) -> Result<Value, AccountDataError> {
    let timestamp = unix_millis().map_err(AccountDataError::Authentication)?;
    let query = format!("recvWindow={recv_window_ms}&timestamp={timestamp}");
    let signature =
        sign(credentials.api_secret(), &query).map_err(AccountDataError::Authentication)?;
    let response = client
        .request(
            method,
            format!("{base}{path}?{query}&signature={signature}"),
        )
        .header(
            "X-MBX-APIKEY",
            header(credentials.api_key()).map_err(AccountDataError::Authentication)?,
        )
        .send()
        .await
        .map_err(|error| AccountDataError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|_| AccountDataError::from(DataParseError::unparseable("response")))?;
    if !(200..300).contains(&status) || value.get("code").is_some() {
        return Err(AccountDataError::Rejected {
            status,
            code: value.get("code").map_or_else(String::new, Value::to_string),
            message: value
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("unknown Binance account rejection")
                .into(),
        });
    }
    Ok(value)
}

pub(crate) fn parse_stock_funding_assets(
    value: &Value,
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
    balances: &mut Vec<AccountBalance>,
) -> Result<(), AccountDataError> {
    const EQUITY_ASSET_PREFIX: &str = "EQ_";
    const SOURCE: &str = "POST /sapi/v1/asset/get-funding-asset";
    let rows = required_array(value, "response")?;
    for row in rows {
        let asset = text(row, "asset")?;
        let Some(base_asset) = asset.strip_prefix(EQUITY_ASSET_PREFIX) else {
            continue;
        };
        if base_asset.is_empty() {
            continue;
        }
        let free = decimal(row, "free")?;
        let locked = decimal(row, "locked")?;
        balances.push(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type: MarketType::Stock,
                asset: base_asset.into(),
            },
            total: free + locked,
            available: free,
            source_version: None,
            observed_at_ns,
            source: SOURCE.into(),
        });
    }
    positions_from_balances(
        request,
        MarketType::Stock,
        balances,
        SOURCE,
        observed_at_ns,
        positions,
    );
    Ok(())
}

pub(crate) fn parse_cash(
    value: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    source: &str,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
    balances: &mut Vec<AccountBalance>,
) -> Result<(), AccountDataError> {
    let rows = required_array_field(value, "balances")?;
    for row in rows {
        let asset = text(row, "asset")?;
        let free = decimal(row, "free")?;
        let locked = decimal(row, "locked")?;
        balances.push(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: asset.into(),
            },
            total: free + locked,
            available: free,
            source_version: optional_u64(row, "updateTime")?,
            observed_at_ns,
            source: source.into(),
        });
    }
    positions_from_balances(
        request,
        market_type,
        balances,
        source,
        observed_at_ns,
        positions,
    );
    Ok(())
}

pub(crate) fn parse_margin(
    value: &Value,
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
    balances: &mut Vec<AccountBalance>,
) -> Result<(), AccountDataError> {
    let source = "REST /sapi/v1/margin/account";
    let rows = required_array_field(value, "userAssets")?;
    for row in rows {
        balances.push(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type: MarketType::CrossMargin,
                asset: text(row, "asset")?.into(),
            },
            total: decimal(row, "netAsset")?,
            available: decimal(row, "free")?,
            source_version: None,
            observed_at_ns,
            source: source.into(),
        });
    }
    positions_from_balances(
        request,
        MarketType::CrossMargin,
        balances,
        source,
        observed_at_ns,
        positions,
    );
    Ok(())
}

pub(crate) fn parse_portfolio_margin(
    value: &Value,
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
    balances: &mut Vec<AccountBalance>,
) -> Result<(), AccountDataError> {
    let source = "REST /papi/v1/balance";
    let rows = required_array(value, "response")?;
    for row in rows {
        let free = decimal(row, "crossMarginFree")?;
        let locked = decimal(row, "crossMarginLocked")?;
        let borrowed = decimal(row, "crossMarginBorrowed")?;
        let interest = decimal(row, "crossMarginInterest")?;
        balances.push(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type: MarketType::CrossMargin,
                asset: text(row, "asset")?.into(),
            },
            total: free + locked - borrowed - interest,
            available: free,
            source_version: optional_u64(row, "updateTime")?,
            observed_at_ns,
            source: source.into(),
        });
    }
    positions_from_balances(
        request,
        MarketType::CrossMargin,
        balances,
        source,
        observed_at_ns,
        positions,
    );
    Ok(())
}

pub(crate) fn parse_derivatives(
    value: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    source: &str,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
    balances: &mut Vec<AccountBalance>,
) -> Result<(), AccountDataError> {
    parse_derivative_positions(
        value,
        request,
        market_type,
        source,
        observed_at_ns,
        positions,
    )?;
    let rows = required_array_field(value, "assets")?;
    for row in rows {
        balances.push(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: text(row, "asset")?.into(),
            },
            total: decimal(row, "walletBalance")?,
            available: decimal(row, "availableBalance")?,
            source_version: optional_u64(value, "updateTime")?,
            observed_at_ns,
            source: source.into(),
        });
    }
    Ok(())
}

/// Parses only the Binance Portfolio Margin UM positions from arbitern's product endpoint.
///
/// Portfolio Margin wallet equity is deliberately not projected into this product snapshot; the
/// account-level wallet service reads `accountEquity` separately.
pub(crate) fn parse_portfolio_margin_usdm_positions(
    value: &Value,
    hedge_mode: bool,
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
) -> Result<(), AccountDataError> {
    const SOURCE: &str = "REST /papi/v1/um/positionRisk";
    let rows = required_array(value, "response")?;
    let context = DerivativePositionContext {
        request,
        market_type: MarketType::UsdmFutures,
        source: SOURCE,
        observed_at_ns,
        hedge_mode: Some(hedge_mode),
        default_source_version: None,
    };
    parse_derivative_position_rows(rows, positions, &context)?;
    Ok(())
}

fn parse_derivative_positions(
    value: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    source: &str,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
) -> Result<(), AccountDataError> {
    let rows = required_array_field(value, "positions")?;
    let context = DerivativePositionContext {
        request,
        market_type,
        source,
        observed_at_ns,
        hedge_mode: optional_bool(value, "dualSidePosition")?,
        default_source_version: optional_u64(value, "updateTime")?,
    };
    parse_derivative_position_rows(rows, positions, &context)
}

struct DerivativePositionContext<'a> {
    request: &'a AccountSnapshotRequest,
    market_type: MarketType,
    source: &'a str,
    observed_at_ns: i64,
    hedge_mode: Option<bool>,
    default_source_version: Option<u64>,
}

fn parse_derivative_position_rows(
    rows: &[Value],
    positions: &mut Vec<AccountPosition>,
    context: &DerivativePositionContext<'_>,
) -> Result<(), AccountDataError> {
    for instrument in instruments(context.request, context.market_type) {
        let matching: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.get("symbol").and_then(Value::as_str) == Some(&instrument.key.instrument)
            })
            .collect();
        if context.hedge_mode == Some(true) {
            parse_hedge_mode_position_rows(&matching, instrument, positions, context)?;
            continue;
        }
        if matching.is_empty() {
            push_zero_position(positions, instrument, PositionSide::OneWay, context);
        }
        for row in matching {
            let side = position_side(row)?;
            if context.hedge_mode == Some(false) && side != PositionSide::OneWay {
                return Err(AccountDataError::from(DataParseError::implausible(
                    "positionSide",
                )));
            }
            positions.push(position_from_derivative_row(
                row, instrument, side, context,
            )?);
        }
    }
    Ok(())
}

fn parse_hedge_mode_position_rows(
    rows: &[&Value],
    instrument: &AccountInstrument,
    positions: &mut Vec<AccountPosition>,
    context: &DerivativePositionContext<'_>,
) -> Result<(), AccountDataError> {
    let mut saw_long = false;
    let mut saw_short = false;
    for row in rows {
        let side = match row.get("positionSide").and_then(Value::as_str) {
            Some("LONG") => {
                if saw_long {
                    return Err(AccountDataError::from(DataParseError::implausible(
                        "positionSide",
                    )));
                }
                saw_long = true;
                PositionSide::Long
            }
            Some("SHORT") => {
                if saw_short {
                    return Err(AccountDataError::from(DataParseError::implausible(
                        "positionSide",
                    )));
                }
                saw_short = true;
                PositionSide::Short
            }
            Some("BOTH") if decimal(row, "positionAmt")? == Decimal::ZERO => continue,
            None | Some(_) => {
                return Err(AccountDataError::from(DataParseError::implausible(
                    "positionSide",
                )));
            }
        };
        positions.push(position_from_derivative_row(
            row, instrument, side, context,
        )?);
    }
    for (side, seen) in [
        (PositionSide::Long, saw_long),
        (PositionSide::Short, saw_short),
    ] {
        if !seen {
            push_zero_position(positions, instrument, side, context);
        }
    }
    Ok(())
}

fn push_zero_position(
    positions: &mut Vec<AccountPosition>,
    instrument: &AccountInstrument,
    side: PositionSide,
    context: &DerivativePositionContext<'_>,
) {
    positions.push(position(
        context.request,
        instrument,
        side,
        Decimal::ZERO,
        None,
        None,
        None,
        context.default_source_version,
        context.observed_at_ns,
        context.source,
    ));
}

fn position_from_derivative_row(
    row: &Value,
    instrument: &AccountInstrument,
    side: PositionSide,
    context: &DerivativePositionContext<'_>,
) -> Result<AccountPosition, AccountDataError> {
    let signed_quantity = decimal(row, "positionAmt")?;
    let position = position(
        context.request,
        instrument,
        side,
        signed_quantity.abs(),
        optional_decimal(row, "entryPrice")?,
        optional_decimal(row, "liquidationPrice")?,
        optional_decimal(row, "leverage")?,
        optional_u64(row, "updateTime")?.or(context.default_source_version),
        context.observed_at_ns,
        context.source,
    );
    Ok(if signed_quantity.is_zero() {
        position
    } else {
        position.with_net_quantity(signed_quantity)
    })
}

fn positions_from_balances(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    balances: &[AccountBalance],
    source: &str,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
) {
    for instrument in instruments(request, market_type) {
        let quantity = balances
            .iter()
            .find(|balance| {
                balance.key.market_type == market_type
                    && balance
                        .key
                        .asset
                        .eq_ignore_ascii_case(&instrument.base_asset)
            })
            .map_or(Decimal::ZERO, |balance| balance.total);
        positions.push(position(
            request,
            instrument,
            PositionSide::OneWay,
            quantity,
            None,
            None,
            None,
            None,
            observed_at_ns,
            source,
        ));
    }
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
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side,
        },
        risk_metrics: Vec::new(),
        net_side: None,
        quantity,
        entry_price,
        liquidation_price,
        leverage,
        source_version,
        observed_at_ns,
        source: source.into(),
    }
}

fn instruments(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> impl Iterator<Item = &AccountInstrument> {
    request
        .instruments
        .iter()
        .filter(move |instrument| instrument.key.market_type == market_type)
}

fn required_array<'a>(
    value: &'a Value,
    field: &'static str,
) -> Result<&'a [Value], AccountDataError> {
    match value {
        Value::Array(rows) => Ok(rows),
        _ => Err(AccountDataError::from(DataParseError::unparseable(field))),
    }
}

fn required_array_field<'a>(
    value: &'a Value,
    field: &'static str,
) -> Result<&'a [Value], AccountDataError> {
    match value.get(field) {
        None => Err(AccountDataError::from(DataParseError::missing(field))),
        Some(value) => required_array(value, field),
    }
}

fn text<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AccountDataError::from(DataParseError::missing(field)))
}

fn decimal(value: &Value, field: &'static str) -> Result<Decimal, AccountDataError> {
    text(value, field)?
        .parse()
        .map_err(|_| AccountDataError::from(DataParseError::unparseable(field)))
}

fn optional_decimal(
    value: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, AccountDataError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) if raw.is_empty() => Ok(None),
        Some(value) => value.as_str().and_then(|raw| raw.parse().ok()).map_or_else(
            || Err(AccountDataError::from(DataParseError::unparseable(field))),
            |value: Decimal| {
                if value.is_sign_negative() {
                    Err(AccountDataError::from(DataParseError::implausible(field)))
                } else {
                    Ok((!value.is_zero()).then_some(value))
                }
            },
        ),
    }
}

fn optional_bool(value: &Value, field: &'static str) -> Result<Option<bool>, AccountDataError> {
    match value.get(field) {
        None => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| AccountDataError::from(DataParseError::unparseable(field))),
    }
}

fn optional_u64(value: &Value, field: &'static str) -> Result<Option<u64>, AccountDataError> {
    match value.get(field) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .map(Some)
            .ok_or_else(|| AccountDataError::from(DataParseError::unparseable(field))),
    }
}

fn position_side(value: &Value) -> Result<PositionSide, AccountDataError> {
    match value.get("positionSide").and_then(Value::as_str) {
        Some("BOTH") => Ok(PositionSide::OneWay),
        Some("LONG") => Ok(PositionSide::Long),
        Some("SHORT") => Ok(PositionSide::Short),
        None => Err(AccountDataError::from(DataParseError::missing(
            "positionSide",
        ))),
        Some(_) => Err(AccountDataError::from(DataParseError::unparseable(
            "positionSide",
        ))),
    }
}

pub(crate) fn unix_millis() -> Result<u64, String> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "system clock before Unix epoch".to_owned())?
        .as_millis();
    u64::try_from(millis).map_err(|_| "system clock is out of range".to_owned())
}

pub(crate) fn unix_nanos() -> Result<i64, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "system clock before Unix epoch".to_owned())?
        .as_nanos();
    i64::try_from(nanos).map_err(|_| "system clock is out of range".to_owned())
}

pub(crate) fn validate_account_venue(
    request: &AccountSnapshotRequest,
) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Binance {
        return Err(AccountDataError::InvalidRequest(
            "Binance account Adapter received another venue".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_account_request(
    request: &AccountSnapshotRequest,
    accepts_market: impl Fn(MarketType) -> bool,
) -> Result<(), AccountDataError> {
    validate_account_venue(request)?;
    if let Some(instrument) = request
        .instruments
        .iter()
        .find(|instrument| !accepts_market(instrument.key.market_type))
    {
        return Err(AccountDataError::InvalidRequest(format!(
            "Binance account adapter does not accept {}",
            instrument.key.market_type.as_str()
        )));
    }
    Ok(())
}

pub(crate) fn validate_order(
    order: &SubmitOrder,
    accepts_market: impl Fn(MarketType) -> bool,
) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Binance {
        return Err(OrderExecutionError::InvalidOrder(
            "Binance adapter received an order for another venue".into(),
        ));
    }
    if !accepts_market(order.market_type) {
        return Err(OrderExecutionError::UnsupportedMarket {
            venue: "binance",
            market_type: order.market_type.as_str(),
            detail: "this Binance order adapter only accepts its own market product",
        });
    }
    // Spot orders still carry the domain leg direction so the engine can identify the long
    // position they change, but Binance Spot has no position-side wire field. The payload builder
    // already omits it; only reduce-only is invalid for this product because Spot has no such
    // order flag.
    if order.market_type == MarketType::Spot && order.reduce_only {
        return Err(OrderExecutionError::InvalidOrder(
            "Binance Spot does not accept reduce-only semantics".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_locator(
    locator: &OrderLocator,
    accepts_market: impl Fn(MarketType) -> bool,
) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Binance || locator.instrument.trim().is_empty() {
        return Err(OrderExecutionError::InvalidOrder(
            "Binance order locator has another venue or an empty instrument".into(),
        ));
    }
    if !accepts_market(locator.market_type) {
        return Err(OrderExecutionError::UnsupportedMarket {
            venue: "binance",
            market_type: locator.market_type.as_str(),
            detail: "this Binance order adapter only accepts its own market product",
        });
    }
    Ok(())
}

/// Binance broker 归因要求原生 `newClientOrderId` 以 `x-<broker id>` 开头：现货用现货码，
/// 衍生品用合约码。本地订单身份保持无前缀，读回交易所 client ID 时用 [`local_client_order_id`] 还原。
pub(crate) fn wire_client_order_id(market_type: MarketType, client_order_id: &str) -> String {
    let broker_id = if market_type == MarketType::Spot {
        BINANCE_SPOT_BROKER_ID
    } else {
        BINANCE_FUTURES_BROKER_ID
    };
    format!("x-{broker_id}{client_order_id}")
}

/// 去掉本系统添加的 broker 前缀；外部或旧订单的 client ID 原样返回。
pub(crate) fn local_client_order_id(wire: &str) -> &str {
    [BINANCE_SPOT_BROKER_ID, BINANCE_FUTURES_BROKER_ID]
        .into_iter()
        .find_map(|broker_id| {
            wire.strip_prefix("x-")?
                .strip_prefix(broker_id)
                .filter(|local| !local.is_empty())
        })
        .unwrap_or(wire)
}

pub(crate) fn order_payload(order: &SubmitOrder, timestamp: u64, recv_window_ms: u64) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("symbol", &order.instrument);
    serializer.append_pair(
        "side",
        match order.side {
            OrderSide::Buy => "BUY",
            OrderSide::Sell => "SELL",
        },
    );
    let market_order = order.order_type == OrderType::Market;
    let spot_maker = !market_order
        && order.market_type == MarketType::Spot
        && order.time_in_force == TimeInForce::PostOnly;
    serializer.append_pair(
        "type",
        if market_order {
            "MARKET"
        } else if spot_maker {
            "LIMIT_MAKER"
        } else {
            "LIMIT"
        },
    );
    if !market_order && !spot_maker {
        serializer.append_pair(
            "timeInForce",
            match order.time_in_force {
                TimeInForce::Gtc => "GTC",
                TimeInForce::Ioc => "IOC",
                TimeInForce::Fok => "FOK",
                TimeInForce::PostOnly => "GTX",
            },
        );
    }
    serializer.append_pair("quantity", &order.quantity.normalize().to_string());
    if !market_order {
        serializer.append_pair("price", &order.limit_price.normalize().to_string());
    }
    serializer.append_pair(
        "newClientOrderId",
        &wire_client_order_id(order.market_type, order.client_order_id.as_str()),
    );
    serializer.append_pair("newOrderRespType", "RESULT");
    if order.market_type != MarketType::Spot {
        serializer.append_pair(
            "positionSide",
            match order.position_side {
                PositionSide::OneWay => "BOTH",
                PositionSide::Long => "LONG",
                PositionSide::Short => "SHORT",
            },
        );
        if order.position_side == PositionSide::OneWay {
            // Binance rejects reduceOnly in hedge mode. Directional close orders retain the
            // domain flag for execution semantics, but are represented by the opposite side plus
            // positionSide on the wire; only one-way orders need the native flag.
            serializer.append_pair(
                "reduceOnly",
                if order.reduce_only { "true" } else { "false" },
            );
        }
    }
    serializer.append_pair("recvWindow", &recv_window_ms.to_string());
    serializer.append_pair("timestamp", &timestamp.to_string());
    serializer.finish()
}

pub(crate) fn signed_order_query(
    locator: &OrderLocator,
    timestamp: u64,
    recv_window_ms: u64,
    credentials: &BinanceCredentials,
) -> Result<String, OrderExecutionError> {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("symbol", &locator.instrument);
    if let Some(order_id) = locator.venue_order_id.as_deref() {
        serializer.append_pair("orderId", order_id);
    } else {
        serializer.append_pair(
            "origClientOrderId",
            &wire_client_order_id(locator.market_type, locator.client_order_id.as_str()),
        );
    }
    serializer.append_pair("recvWindow", &recv_window_ms.to_string());
    serializer.append_pair("timestamp", &timestamp.to_string());
    let payload = serializer.finish();
    let signature =
        sign(credentials.api_secret(), &payload).map_err(OrderExecutionError::Authentication)?;
    Ok(format!("{payload}&signature={signature}"))
}

pub(crate) fn normalize_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let requested_quantity = order_decimal(locator, value, "origQty", true)?
        .ok_or_else(|| indeterminate_order_field(locator, "origQty", "missing"))?;
    let filled_quantity = order_decimal(locator, value, "executedQty", true)?
        .ok_or_else(|| indeterminate_order_field(locator, "executedQty", "missing"))?;
    if requested_quantity.is_sign_negative() {
        return Err(indeterminate_order_field(
            locator,
            "origQty",
            "negative quantity",
        ));
    }
    if filled_quantity.is_sign_negative() {
        return Err(indeterminate_order_field(
            locator,
            "executedQty",
            "negative quantity",
        ));
    }
    let average_fill_price = match order_decimal(locator, value, "avgPrice", false)? {
        Some(price) if price.is_sign_negative() => {
            return Err(indeterminate_order_field(
                locator,
                "avgPrice",
                "negative price",
            ));
        }
        Some(price) if !price.is_zero() => Some(price),
        _ => match order_decimal(locator, value, "cummulativeQuoteQty", false)? {
            Some(quote) if quote.is_sign_negative() => {
                return Err(indeterminate_order_field(
                    locator,
                    "cummulativeQuoteQty",
                    "negative quote quantity",
                ));
            }
            Some(quote) if !filled_quantity.is_zero() && quote.is_zero() => {
                return Err(indeterminate_order_field(
                    locator,
                    "cummulativeQuoteQty",
                    "zero quote quantity for a nonzero fill",
                ));
            }
            Some(quote) if !filled_quantity.is_zero() => Some(quote / filled_quantity),
            _ => None,
        },
    };
    let venue_order_id = value
        .get("orderId")
        .and_then(value_as_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| indeterminate_order_field(locator, "orderId", "missing or invalid"))?;
    let status = match value.get("status").and_then(Value::as_str) {
        Some("NEW" | "PENDING_NEW") => OrderStatus::Open,
        Some("PARTIALLY_FILLED") => OrderStatus::PartiallyFilled,
        Some("FILLED") => OrderStatus::Filled,
        Some("CANCELED") => OrderStatus::Cancelled,
        Some("REJECTED") => OrderStatus::Rejected,
        Some("EXPIRED" | "EXPIRED_IN_MATCH") => OrderStatus::Expired,
        Some(_) => {
            return Err(indeterminate_order_field(
                locator,
                "status",
                "unknown value",
            ));
        }
        None => {
            return Err(indeterminate_order_field(
                locator,
                "status",
                "missing or invalid",
            ));
        }
    };
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: Some(venue_order_id),
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price,
        source_version: order_source_version(locator, value)?,
        observed_at_ns: unix_nanos()
            .map_err(|error| OrderExecutionError::indeterminate_locator(locator, error))?,
    })
}

fn indeterminate_order_field(
    locator: &OrderLocator,
    field: &str,
    detail: &str,
) -> OrderExecutionError {
    OrderExecutionError::indeterminate_locator(
        locator,
        format!("invalid Binance order field {field}: {detail}"),
    )
}

fn order_decimal(
    locator: &OrderLocator,
    value: &Value,
    field: &str,
    required: bool,
) -> Result<Option<Decimal>, OrderExecutionError> {
    let Some(value) = value.get(field) else {
        return if required {
            Err(indeterminate_order_field(locator, field, "missing"))
        } else {
            Ok(None)
        };
    };
    let Some(raw) = value.as_str() else {
        return Err(indeterminate_order_field(
            locator,
            field,
            "not a decimal string",
        ));
    };
    if raw.trim().is_empty() {
        return if required {
            Err(indeterminate_order_field(locator, field, "empty"))
        } else {
            Ok(None)
        };
    }
    raw.parse()
        .map(Some)
        .map_err(|_| indeterminate_order_field(locator, field, "not a decimal string"))
}

fn order_source_version(
    locator: &OrderLocator,
    value: &Value,
) -> Result<Option<u64>, OrderExecutionError> {
    let Some((field, value)) = ["updateTime", "time"]
        .into_iter()
        .find_map(|field| value.get(field).map(|value| (field, value)))
    else {
        return Ok(None);
    };
    let version = value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .ok_or_else(|| indeterminate_order_field(locator, field, "not an unsigned timestamp"))?;
    let now = unix_millis()
        .map_err(|error| OrderExecutionError::indeterminate_locator(locator, error))?;
    if version > now.saturating_add(86_400_000) {
        return Err(indeterminate_order_field(
            locator,
            field,
            "timestamp is too far in the future",
        ));
    }
    Ok(Some(version))
}

pub(crate) fn value_as_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrumentKey, AccountScope};

    #[test]
    fn broker_prefix_round_trips_to_local_client_order_id() {
        let spot = wire_client_order_id(MarketType::Spot, "ABC123");
        let futures = wire_client_order_id(MarketType::UsdmFutures, "ABC123");
        assert_eq!(spot, "x-DFVUP2BAABC123");
        assert_eq!(futures, "x-aG7DMMNcABC123");
        assert_eq!(local_client_order_id(&spot), "ABC123");
        assert_eq!(local_client_order_id(&futures), "ABC123");
        assert_eq!(local_client_order_id("web_external"), "web_external");
    }

    #[test]
    fn definite_funds_refusals_are_distinct_from_unknown_outcomes() {
        for (code, message) in [
            ("-2019", "Margin is insufficient."),
            ("-2018", "Balance is insufficient."),
            (
                "-2010",
                "Account has insufficient balance for requested action.",
            ),
        ] {
            assert!(matches!(
                order_rejection(400, code, message),
                OrderExecutionError::InsufficientFunds { .. }
            ));
        }
        for (status, code, message) in [
            (503, "-2019", "Margin is insufficient."),
            (400, "-2010", "Duplicate order sent."),
            (
                400,
                "-1007",
                "Timeout waiting for response from backend server.",
            ),
        ] {
            assert!(matches!(
                order_rejection(status, code, message),
                OrderExecutionError::Rejected { .. }
            ));
        }
        assert!(matches!(
            order_rejection(400, "-2013", "Order does not exist."),
            OrderExecutionError::OrderNotFound { code, .. } if code == "-2013"
        ));
        assert!(matches!(
            order_rejection(503, "-2013", "Order does not exist."),
            OrderExecutionError::Rejected { .. }
        ));
    }

    #[test]
    fn stock_snapshot_uses_only_eq_prefixed_funding_assets() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Stock,
                    instrument: "arbitern".into(),
                },
                base_asset: "arbitern".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        };
        let value = serde_json::json!([
            {"asset":"USDT","free":"10","locked":"0"},
            {"asset":"EQ_arbitern","free":"1.25","locked":"0.5"}
        ]);
        let mut positions = Vec::new();
        let mut balances = Vec::new();
        parse_stock_funding_assets(&value, &request, 7, &mut positions, &mut balances).unwrap();

        assert_eq!(balances.len(), 1);
        assert_eq!(balances[0].key.asset, "arbitern");
        assert_eq!(balances[0].total, Decimal::new(175, 2));
        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0].quantity, Decimal::new(175, 2));
    }

    #[test]
    fn portfolio_margin_um_position_risk_is_a_position_only_snapshot() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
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
        };
        let value = serde_json::json!([{
            "symbol": "BTCUSDT", "positionSide": "BOTH", "positionAmt": "0",
            "entryPrice": "0", "leverage": "3", "updateTime": 7
        }]);
        let mut positions = Vec::new();

        parse_portfolio_margin_usdm_positions(&value, false, &request, 9, &mut positions).unwrap();
        assert_eq!(positions[0].quantity, Decimal::ZERO);
        assert_eq!(positions[0].source_version, Some(7));
        assert_eq!(positions[0].key.side, PositionSide::OneWay);
        assert!(positions[0].net_side.is_none());
    }

    #[test]
    fn portfolio_margin_hedge_mode_materializes_both_zero_position_sides() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::UsdmFutures,
                    instrument: "DOGEUSDC".into(),
                },
                base_asset: "DOGE".into(),
                quote_asset: "USDC".into(),
                settle_asset: Some("USDC".into()),
            }],
        };
        let value = serde_json::json!([{
            "symbol": "DOGEUSDC", "positionSide": "BOTH", "positionAmt": "0",
            "entryPrice": "0", "leverage": "20", "updateTime": 11
        }]);
        let mut positions = Vec::new();

        parse_portfolio_margin_usdm_positions(&value, true, &request, 12, &mut positions).unwrap();

        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].key.side, PositionSide::Long);
        assert_eq!(positions[1].key.side, PositionSide::Short);
        assert!(positions.iter().all(|position| position.quantity.is_zero()));

        positions.clear();
        let long_only = serde_json::json!([{
            "symbol": "DOGEUSDC", "positionSide": "LONG", "positionAmt": "12",
            "entryPrice": "0.1", "leverage": "20", "updateTime": 13
        }]);
        parse_portfolio_margin_usdm_positions(&long_only, true, &request, 14, &mut positions)
            .unwrap();
        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].key.side, PositionSide::Long);
        assert_eq!(positions[0].quantity, Decimal::from(12));
        assert_eq!(positions[1].key.side, PositionSide::Short);
        assert_eq!(positions[1].quantity, Decimal::ZERO);
    }
}
