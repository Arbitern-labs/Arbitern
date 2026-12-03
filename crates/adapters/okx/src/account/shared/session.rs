//! 封装 OKX 账户同步共用的私有 REST/WS 会话机制，把余额、仓位、订单和成交归一化为账户领域模型；
//! 资金费历史由账单接口提供，不从余额/仓位推导逐笔资金费事实。
//! 合约数量乘 ctVal 统一为基础币，仓位保存非负数量；net 仓位的原生符号仅用于表达方向。
//! 输入是已认证凭据与产品请求，输出快照或事件；产品边界由 Spot/CrossMargin/Swap 包装层校验，重连由 Supervisor 负责。

use crate::execution::swap::OkxSwapContractSpec;
use crate::shared::{auth::rest_timestamp, credentials::OkxCredentials};
use ::time::OffsetDateTime;
use adapter_polling::websocket::send as send_ws;
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    AccountBalance, AccountEvent, AccountInstrument, AccountOrderCause, AccountOrderKey,
    AccountOrderUpdate, AccountPosition, AccountRisk, AccountScope, AccountSnapshot,
    AccountSnapshotRequest, BalanceKey, LiquidityRole, MarketType, OrderSide, OrderStatus,
    PositionKey, PositionSide, RiskMetric, RiskMetricKind, TradeFill, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

type HmacSha256 = Hmac<Sha256>;
const BASE_URL: &str = "https://www.okx.com";
const PRIVATE_WS_URL: &str = "wss://ws.okx.com:8443/ws/v5/private";
const PRIVATE_WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PRIVATE_WS_AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const PRIVATE_WS_HEARTBEAT_IDLE: Duration = Duration::from_secs(20);
const PRIVATE_WS_PONG_TIMEOUT: Duration = Duration::from_secs(5);

fn parse_error(error: DataParseError) -> AccountDataError {
    AccountDataError::from(error)
}

#[derive(Clone)]
pub(crate) struct OkxPrivateAccountClient {
    client: reqwest::Client,
    credentials: OkxCredentials,
    contract_multipliers: HashMap<String, Decimal>,
}

impl OkxPrivateAccountClient {
    /// Builds an OKX private account snapshot Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: OkxCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| AccountDataError::Authentication(error.to_string()))?,
            credentials,
            contract_multipliers: HashMap::new(),
        })
    }

    pub(crate) fn with_contracts(
        mut self,
        contracts: impl IntoIterator<Item = OkxSwapContractSpec>,
    ) -> Self {
        self.contract_multipliers = contracts
            .into_iter()
            .map(|spec| (spec.instrument, spec.contract_multiplier))
            .collect();
        self
    }

    pub(crate) async fn get(&self, path: &str) -> Result<Value, AccountDataError> {
        let timestamp = rest_timestamp(OffsetDateTime::now_utc())
            .map_err(|error| AccountDataError::Authentication(error.to_string()))?;
        let mut mac = HmacSha256::new_from_slice(self.credentials.api_secret().as_bytes())
            .map_err(|_| AccountDataError::Authentication("invalid HMAC secret".into()))?;
        mac.update(format!("{timestamp}GET{path}").as_bytes());
        let signature = STANDARD.encode(mac.finalize().into_bytes());
        let response = self
            .client
            .get(format!("{BASE_URL}{path}"))
            .header("OK-ACCESS-KEY", self.credentials.api_key())
            .header("OK-ACCESS-SIGN", signature)
            .header("OK-ACCESS-TIMESTAMP", timestamp)
            .header("OK-ACCESS-PASSPHRASE", self.credentials.passphrase())
            .send()
            .await
            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
        let code = match value.get("code") {
            Some(value) => value
                .as_str()
                .ok_or_else(|| parse_error(DataParseError::unparseable("code")))?,
            None if (200..300).contains(&status) => {
                return Err(parse_error(DataParseError::missing("code")));
            }
            None => "",
        };
        if !(200..300).contains(&status) || code != "0" {
            return Err(AccountDataError::Rejected {
                status,
                code: code.into(),
                message: value
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown OKX account rejection")
                    .into(),
            });
        }
        Ok(value)
    }

    pub(crate) async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        let value = self.get("/api/v5/account/positions?instType=SWAP").await?;
        let rows = required_rows(&value, "data")?;
        let mut instruments = HashSet::new();
        for row in rows {
            if text(row, "instType")? != "SWAP" {
                return Err(AccountDataError::Transport(
                    "OKX SWAP positions response contained another instrument type".into(),
                ));
            }
            let instrument = text(row, "instId")?;
            let quantity = required_decimal(row, "pos")?;
            if !quantity.is_zero() {
                instruments.insert(instrument.to_owned());
            }
        }
        let mut instruments = instruments.into_iter().collect::<Vec<_>>();
        instruments.sort_unstable();
        Ok(instruments)
    }
}

#[allow(clippy::too_many_lines)]
impl OkxPrivateAccountClient {
    pub(crate) async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        market_type: MarketType,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        OkxPrivateAccountStream::new(self.credentials.clone(), self.contract_multipliers.clone())
            .run(request, market_type, sink, shutdown)
            .await
    }

    pub(crate) async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
        product_market_type: MarketType,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request.account.venue != Venue::Okx {
            return Err(AccountDataError::InvalidRequest(
                "OKX account Adapter received another venue".into(),
            ));
        }
        let observed_at_ns = unix_nanos()?;
        let balance_value = self.get("/api/v5/account/balance").await?;
        let position_value = self.get("/api/v5/account/positions").await?;
        Self::snapshot_from_responses(
            request,
            product_market_type,
            observed_at_ns,
            &balance_value,
            &position_value,
            &self.contract_multipliers,
        )
    }

    fn snapshot_from_responses(
        request: &AccountSnapshotRequest,
        product_market_type: MarketType,
        observed_at_ns: i64,
        balance_value: &Value,
        position_value: &Value,
        contract_multipliers: &HashMap<String, Decimal>,
    ) -> Result<AccountSnapshot, AccountDataError> {
        let markets = snapshot_markets(request, product_market_type);
        let liquidation_probability = arb_domain::reciprocal_probability(
            Decimal::ONE,
            balance_value
                .pointer("/data/0")
                .and_then(|row| optional_decimal(row, "mgnRatio")),
        );
        let details = balance_value
            .pointer("/data/0/details")
            .ok_or_else(|| parse_error(DataParseError::missing("details")))
            .and_then(|value| {
                value
                    .as_array()
                    .map(Vec::as_slice)
                    .ok_or_else(|| parse_error(DataParseError::unparseable("details")))
            })?;
        let mut balances = Vec::new();
        for market_type in markets.iter().copied() {
            for row in details {
                let total = required_decimal(row, "cashBal")?;
                balances.push(AccountBalance {
                    key: BalanceKey {
                        account: request.account.clone(),
                        market_type,
                        asset: text(row, "ccy")?.into(),
                    },
                    total,
                    available: required_available_decimal(row)?,
                    source_version: checked_optional_u64(row, "uTime")?,
                    observed_at_ns,
                    source: "REST /api/v5/account/balance".into(),
                });
            }
        }
        let position_rows = required_rows(position_value, "data")?;
        let mut positions = Vec::new();
        for instrument in &request.instruments {
            if matches!(
                instrument.key.market_type,
                MarketType::Spot | MarketType::CrossMargin
            ) {
                let quantity = match details.iter().find(|row| {
                    row.get("ccy").and_then(Value::as_str) == Some(&instrument.base_asset)
                }) {
                    Some(row) => required_decimal(row, "cashBal")?,
                    None => Decimal::ZERO,
                };
                positions.push(account_position(
                    request,
                    instrument,
                    PositionSide::OneWay,
                    quantity,
                    None,
                    None,
                    None,
                    None,
                    observed_at_ns,
                    "REST /api/v5/account/balance",
                ));
                continue;
            }
            let matching: Vec<_> = position_rows
                .iter()
                .filter(|row| {
                    row.get("instId").and_then(Value::as_str) == Some(&instrument.key.instrument)
                })
                .collect();
            if matching.is_empty() {
                positions.push(account_position(
                    request,
                    instrument,
                    PositionSide::OneWay,
                    Decimal::ZERO,
                    None,
                    None,
                    None,
                    None,
                    observed_at_ns,
                    "REST /api/v5/account/positions",
                ));
            }
            for row in matching {
                let side = snapshot_position_side(row, instrument)?;
                let signed_quantity = base_quantity(
                    contract_multipliers,
                    instrument.key.market_type,
                    &instrument.key.instrument,
                    required_decimal(row, "pos")?,
                )?;
                let position = account_position(
                    request,
                    instrument,
                    side,
                    signed_quantity.abs(),
                    strict_optional_decimal(row, "avgPx")?,
                    strict_optional_decimal(row, "liqPx")?,
                    strict_optional_decimal(row, "lever")?,
                    checked_optional_u64(row, "uTime")?,
                    observed_at_ns,
                    "REST /api/v5/account/positions",
                );
                positions.push(if signed_quantity.is_zero() {
                    position
                } else {
                    position.with_net_quantity(signed_quantity)
                });
            }
        }
        let account_metrics = account_risk_metrics(
            balance_value.pointer("/data/0"),
            observed_at_ns,
            "OKX REST /api/v5/account/balance",
        );
        let mut risks = arb_domain::account_risks(
            &request.account,
            markets.iter().copied(),
            liquidation_probability,
            observed_at_ns,
            "OKX REST mgnRatio",
        );
        for risk in &mut risks {
            risk.risk_metrics.clone_from(&account_metrics);
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: markets.into_iter().collect(),
            positions,
            balances,
            risks,
            observed_at_ns,
            source: "OKX signed REST account snapshot".into(),
        })
    }
}

fn snapshot_markets(
    request: &AccountSnapshotRequest,
    product_market_type: MarketType,
) -> HashSet<MarketType> {
    let mut markets: HashSet<_> = request
        .instruments
        .iter()
        .map(|instrument| instrument.key.market_type)
        .collect();
    if markets.is_empty()
        && matches!(
            product_market_type,
            MarketType::Spot | MarketType::CrossMargin
        )
    {
        markets.insert(product_market_type);
    }
    markets
}

#[allow(clippy::too_many_arguments)]
fn account_position(
    request: &AccountSnapshotRequest,
    instrument: &arb_domain::AccountInstrument,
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

fn text<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| parse_error(DataParseError::missing(field)))
}

fn required_decimal(value: &Value, field: &'static str) -> Result<Decimal, AccountDataError> {
    required_text(value, field)?
        .parse()
        .map_err(|_| parse_error(DataParseError::unparseable(field)))
}

fn required_nonnegative_decimal(
    value: &Value,
    field: &'static str,
) -> Result<Decimal, AccountDataError> {
    let decimal = required_decimal(value, field)?;
    if decimal.is_sign_negative() {
        return Err(parse_error(DataParseError::implausible(field)));
    }
    Ok(decimal)
}

fn required_positive_decimal(
    value: &Value,
    field: &'static str,
) -> Result<Decimal, AccountDataError> {
    let decimal = required_nonnegative_decimal(value, field)?;
    if decimal.is_zero() {
        return Err(parse_error(DataParseError::implausible(field)));
    }
    Ok(decimal)
}

fn strict_optional_decimal(
    value: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, AccountDataError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) if raw.is_empty() => Ok(None),
        Some(value) => {
            let decimal: Decimal = value
                .as_str()
                .and_then(|raw| raw.parse().ok())
                .ok_or_else(|| parse_error(DataParseError::unparseable(field)))?;
            if decimal.is_sign_negative() {
                return Err(parse_error(DataParseError::implausible(field)));
            }
            Ok((!decimal.is_zero()).then_some(decimal))
        }
    }
}

fn required_available_decimal(value: &Value) -> Result<Decimal, AccountDataError> {
    let mut saw_empty = false;
    for field in ["availBal", "availEq"] {
        match value.get(field) {
            None => {}
            Some(Value::String(raw)) if raw.is_empty() => saw_empty = true,
            Some(_) => return required_decimal(value, field),
        }
    }
    if saw_empty {
        Err(parse_error(DataParseError::unparseable("availBal")))
    } else {
        Err(parse_error(DataParseError::missing("availBal")))
    }
}

fn required_any_text(
    value: &Value,
    primary: &'static str,
    fallback: &'static str,
) -> Result<String, AccountDataError> {
    for field in [primary, fallback] {
        if let Some(candidate) = value.get(field)
            && !matches!(candidate, Value::String(raw) if raw.is_empty())
        {
            return Ok(required_text(value, field)?.to_owned());
        }
    }
    Err(parse_error(DataParseError::missing(primary)))
}

fn required_any_decimal(
    value: &Value,
    primary: &'static str,
    fallback: &'static str,
) -> Result<Decimal, AccountDataError> {
    for field in [primary, fallback] {
        if let Some(candidate) = value.get(field)
            && !matches!(candidate, Value::String(raw) if raw.is_empty())
        {
            return required_decimal(value, field);
        }
    }
    Err(parse_error(DataParseError::missing(primary)))
}

fn optional_array<'a>(
    value: &'a Value,
    field: &'static str,
) -> Result<Option<&'a [Value]>, AccountDataError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_array()
            .map(|rows| Some(rows.as_slice()))
            .ok_or_else(|| parse_error(DataParseError::unparseable(field))),
    }
}

fn required_rows<'a>(
    value: &'a Value,
    field: &'static str,
) -> Result<&'a [Value], AccountDataError> {
    match value.get(field) {
        None => Err(parse_error(DataParseError::missing(field))),
        Some(value) => value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| parse_error(DataParseError::unparseable(field))),
    }
}

fn snapshot_position_side(
    value: &Value,
    instrument: &AccountInstrument,
) -> Result<PositionSide, AccountDataError> {
    match value.get("posSide").and_then(Value::as_str) {
        Some("long") => Ok(PositionSide::Long),
        Some("short") => Ok(PositionSide::Short),
        Some("net") if instrument.key.market_type != MarketType::CrossMargin => {
            Ok(PositionSide::OneWay)
        }
        Some("net") | None if instrument.key.market_type == MarketType::CrossMargin => {
            match value.get("posCcy").and_then(Value::as_str) {
                Some(asset) if asset.eq_ignore_ascii_case(&instrument.base_asset) => {
                    Ok(PositionSide::Long)
                }
                Some(asset) if asset.eq_ignore_ascii_case(&instrument.quote_asset) => {
                    Ok(PositionSide::Short)
                }
                None => Err(parse_error(DataParseError::missing("positionSide"))),
                Some(_) => Err(parse_error(DataParseError::unparseable("positionSide"))),
            }
        }
        // Net-mode OKX snapshots omit posSide; absence is the documented OneWay form.
        None => Ok(PositionSide::OneWay),
        Some(_) => Err(parse_error(DataParseError::unparseable("positionSide"))),
    }
}

fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
        .filter(|value| *value != Decimal::ZERO)
}

fn base_quantity(
    contract_multipliers: &HashMap<String, Decimal>,
    market_type: MarketType,
    instrument: &str,
    native_quantity: Decimal,
) -> Result<Decimal, AccountDataError> {
    if !matches!(market_type, MarketType::Swap | MarketType::Futures) {
        return Ok(native_quantity);
    }
    let multiplier = contract_multipliers
        .get(instrument)
        .copied()
        .ok_or_else(|| {
            AccountDataError::InvalidRequest(format!(
                "OKX derivative instrument {instrument} has no catalog contract multiplier"
            ))
        })?;
    if multiplier <= Decimal::ZERO {
        return Err(AccountDataError::InvalidRequest(format!(
            "OKX derivative instrument {instrument} has a non-positive contract multiplier"
        )));
    }
    native_quantity.checked_mul(multiplier).ok_or_else(|| {
        AccountDataError::Transport(format!(
            "OKX derivative quantity conversion overflow for {instrument}"
        ))
    })
}

fn unix_nanos() -> Result<i64, AccountDataError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AccountDataError::Transport("system clock before Unix epoch".into()))?
        .as_nanos();
    i64::try_from(nanos)
        .map_err(|_| AccountDataError::Transport("system clock is out of range".into()))
}

type OkxPrivateSocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type OkxPrivateWriter = SplitSink<OkxPrivateSocket, Message>;
type OkxPrivateReader = SplitStream<OkxPrivateSocket>;

/// Authenticated, single-session OKX account stream.
///
/// Reconnects intentionally belong to `AccountSupervisor`: one invocation owns exactly one
/// authenticated WebSocket session and returns its transport/protocol failure to the supervisor.
#[derive(Clone)]
pub(crate) struct OkxPrivateAccountStream {
    credentials: OkxCredentials,
    contract_multipliers: HashMap<String, Decimal>,
}

impl OkxPrivateAccountStream {
    pub(crate) fn new(
        credentials: OkxCredentials,
        contract_multipliers: HashMap<String, Decimal>,
    ) -> Self {
        Self {
            credentials,
            contract_multipliers,
        }
    }

    pub(crate) async fn run(
        &self,
        request: AccountSnapshotRequest,
        market_type: MarketType,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        validate_stream_request(&request, market_type)?;
        if shutdown.is_cancelled() {
            return Ok(());
        }

        let connection = time::timeout(PRIVATE_WS_CONNECT_TIMEOUT, connect_async(PRIVATE_WS_URL));
        tokio::pin!(connection);
        let connection = tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            result = &mut connection => result
                .map_err(|_| AccountDataError::Transport("OKX private WS connection timed out".into()))?
                .map_err(|error| {
                    AccountDataError::Transport(format!("OKX private WS connect failed: {error}"))
                })?,
        };
        let (socket, _response) = connection;
        let (mut writer, mut reader) = socket.split();

        let result = shutdown
            .run_until_cancelled(async {
                let timestamp = ws_timestamp();
                if !send_message(
                    &mut writer,
                    Message::Text(login_request(
                        self.credentials.api_key(),
                        self.credentials.passphrase(),
                        &timestamp,
                        self.credentials.api_secret(),
                    )?),
                    &shutdown,
                    "login",
                )
                .await?
                {
                    return Ok(());
                }

                if !wait_for_login(&mut writer, &mut reader, &shutdown).await? {
                    return Ok(());
                }

                let subscriptions = subscription_args(market_type);
                if !send_message(
                    &mut writer,
                    Message::Text(subscription_request(&subscriptions).into()),
                    &shutdown,
                    "subscription",
                )
                .await?
                {
                    return Ok(());
                }

                let context = AccountStreamContext::new(
                    request,
                    market_type,
                    self.contract_multipliers.clone(),
                );
                let mut state = AccountStreamState::default();
                if !wait_for_subscriptions(
                    &mut writer,
                    &mut reader,
                    &shutdown,
                    subscriptions.len(),
                    &context,
                    &mut state,
                    &sink,
                )
                .await?
                {
                    return Ok(());
                }

                run_session(
                    &mut writer,
                    &mut reader,
                    &shutdown,
                    &context,
                    &mut state,
                    &sink,
                )
                .await
            })
            .await
            .unwrap_or(Ok(()));
        let _ = time::timeout(Duration::from_secs(1), writer.send(Message::Close(None))).await;
        result
    }
}

fn validate_stream_request(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Okx {
        return Err(AccountDataError::InvalidRequest(
            "OKX account stream received another venue".into(),
        ));
    }
    if let Some(instrument) = request
        .instruments
        .iter()
        .find(|instrument| instrument.key.market_type != market_type)
    {
        return Err(AccountDataError::InvalidRequest(format!(
            "OKX {} account stream received {} instrument",
            market_type.as_str(),
            instrument.key.market_type.as_str()
        )));
    }
    if request
        .instruments
        .iter()
        .any(|instrument| instrument.key.instrument.trim().is_empty())
    {
        return Err(AccountDataError::InvalidRequest(
            "OKX account stream received an empty instrument".into(),
        ));
    }
    Ok(())
}

fn ws_timestamp() -> String {
    OffsetDateTime::now_utc().unix_timestamp().to_string()
}

fn login_request(
    api_key: &str,
    passphrase: &str,
    timestamp: &str,
    secret: &str,
) -> Result<tokio_tungstenite::tungstenite::Utf8Bytes, AccountDataError> {
    let signature = ws_login_signature(secret, timestamp)?;
    serde_json::to_string(&json!({
        "op": "login",
        "args": [{
            "apiKey": api_key,
            "passphrase": passphrase,
            "timestamp": timestamp,
            "sign": signature,
        }]
    }))
    .map(Into::into)
    .map_err(|_| AccountDataError::Authentication("failed to encode OKX WS login request".into()))
}

fn ws_login_signature(secret: &str, timestamp: &str) -> Result<String, AccountDataError> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| AccountDataError::Authentication("invalid HMAC secret".into()))?;
    mac.update(format!("{timestamp}GET/users/self/verify").as_bytes());
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}

fn subscription_args(market_type: MarketType) -> Vec<Value> {
    let inst_type = okx_inst_type(market_type);
    let mut args = vec![json!({"channel": "account"})];
    if market_type != MarketType::Spot {
        args.push(json!({"channel": "positions", "instType": inst_type}));
        args.push(json!({"channel": "balance_and_position"}));
    }
    args.push(json!({"channel": "orders", "instType": inst_type}));
    args
}

fn subscription_request(args: &[Value]) -> String {
    serde_json::to_string(&json!({
        "op": "subscribe",
        "args": args,
    }))
    .unwrap_or_else(|_| "{\"op\":\"subscribe\",\"args\":[]}".into())
}

fn okx_inst_type(market_type: MarketType) -> &'static str {
    match market_type {
        MarketType::Spot => "SPOT",
        MarketType::CrossMargin => "MARGIN",
        MarketType::Swap => "SWAP",
        MarketType::Futures => "FUTURES",
        _ => "ANY",
    }
}

async fn wait_for_login(
    writer: &mut OkxPrivateWriter,
    reader: &mut OkxPrivateReader,
    shutdown: &CancellationToken,
) -> Result<bool, AccountDataError> {
    let deadline = time::sleep(PRIVATE_WS_AUTH_TIMEOUT);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return Ok(false),
            () = &mut deadline => {
                return Err(AccountDataError::Authentication(
                    "OKX private WS login timed out".into(),
                ));
            }
            message = reader.next() => {
                let Some(message) = message else {
                    return Err(AccountDataError::UnexpectedStreamEnd);
                };
                if let Some(text) = private_text_message(message, writer).await? {
                    if text == "pong" {
                        continue;
                    }
                    let value = parse_ws_value(&text)?;
                    if value.get("event").and_then(Value::as_str) != Some("login") {
                        continue;
                    }
                    if value.get("code").and_then(Value::as_str) == Some("0") {
                        return Ok(true);
                    }
                    return Err(AccountDataError::Authentication(
                        "OKX private WS login rejected".into(),
                    ));
                }
            }
        }
    }
}

async fn wait_for_subscriptions(
    writer: &mut OkxPrivateWriter,
    reader: &mut OkxPrivateReader,
    shutdown: &CancellationToken,
    expected: usize,
    context: &AccountStreamContext,
    state: &mut AccountStreamState,
    sink: &Arc<dyn AccountEventSink>,
) -> Result<bool, AccountDataError> {
    let deadline = time::sleep(PRIVATE_WS_AUTH_TIMEOUT);
    tokio::pin!(deadline);
    let mut acknowledged = HashSet::new();
    while acknowledged.len() < expected {
        tokio::select! {
            () = shutdown.cancelled() => return Ok(false),
            () = &mut deadline => {
                return Err(AccountDataError::Transport(
                    "OKX private WS subscription confirmation timed out".into(),
                ));
            }
            message = reader.next() => {
                let Some(message) = message else {
                    return Err(AccountDataError::UnexpectedStreamEnd);
                };
                let Some(text) = private_text_message(message, writer).await? else {
                    continue;
                };
                if text == "pong" {
                    continue;
                }
                let value = parse_ws_value(&text)?;
                if value.get("event").and_then(Value::as_str) == Some("error") {
                    return Err(AccountDataError::Rejected {
                        status: 0,
                        code: value.get("code").and_then(Value::as_str).unwrap_or("unknown").into(),
                        message: "OKX private WS subscription rejected".into(),
                    });
                }
                if value.get("event").and_then(Value::as_str) == Some("subscribe") {
                    acknowledged.insert(subscription_key(value.get("arg")));
                    continue;
                }
                for event in parse_private_events(&text, context, state, unix_nanos()?)? {
                    tokio::select! {
                        () = shutdown.cancelled() => return Ok(false),
                        result = sink.apply_account_event(event) => result?,
                    }
                }
            }
        }
    }
    Ok(true)
}

async fn run_session(
    writer: &mut OkxPrivateWriter,
    reader: &mut OkxPrivateReader,
    shutdown: &CancellationToken,
    context: &AccountStreamContext,
    state: &mut AccountStreamState,
    sink: &Arc<dyn AccountEventSink>,
) -> Result<(), AccountDataError> {
    let mut heartbeat = time::interval(Duration::from_secs(1));
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut last_received = Instant::now();
    let mut ping_sent_at = None;

    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                return Ok(());
            }
            _ = heartbeat.tick() => {
                if ping_sent_at.is_some_and(|sent_at: Instant| sent_at.elapsed() >= PRIVATE_WS_PONG_TIMEOUT) {
                    return Err(AccountDataError::Transport("OKX private WS heartbeat timed out".into()));
                }
                if ping_sent_at.is_none() && last_received.elapsed() >= PRIVATE_WS_HEARTBEAT_IDLE {
                    send_ws(writer, Message::Text("ping".into())).await.map_err(|error| {
                        AccountDataError::Transport(format!("OKX private WS ping failed: {error}"))
                    })?;
                    ping_sent_at = Some(Instant::now());
                }
            }
            message = reader.next() => {
                let Some(message) = message else {
                    return Err(AccountDataError::UnexpectedStreamEnd);
                };
                let Some(text) = private_text_message(message, writer).await? else {
                    last_received = Instant::now();
                    ping_sent_at = None;
                    continue;
                };
                last_received = Instant::now();
                if text == "pong" {
                    ping_sent_at = None;
                    continue;
                }
                ping_sent_at = None;
                let events = parse_private_events(&text, context, state, unix_nanos()?)?;
                for event in events {
                    tokio::select! {
                        () = shutdown.cancelled() => return Ok(()),
                        result = sink.apply_account_event(event) => result?,
                    }
                }
            }
        }
    }
}

async fn private_text_message(
    message: Result<Message, tokio_tungstenite::tungstenite::Error>,
    writer: &mut OkxPrivateWriter,
) -> Result<Option<String>, AccountDataError> {
    let message = message.map_err(|error| {
        AccountDataError::Transport(format!("OKX private WS read failed: {error}"))
    })?;
    match message {
        Message::Text(text) => Ok(Some(text.to_string())),
        Message::Binary(bytes) => String::from_utf8(bytes.to_vec())
            .map(Some)
            .map_err(|_| AccountDataError::Transport("OKX private WS sent invalid UTF-8".into())),
        Message::Ping(payload) => {
            send_ws(writer, Message::Pong(payload))
                .await
                .map_err(|error| {
                    AccountDataError::Transport(format!("OKX private WS pong failed: {error}"))
                })?;
            Ok(None)
        }
        Message::Pong(_) | Message::Frame(_) => Ok(None),
        Message::Close(_) => Err(AccountDataError::UnexpectedStreamEnd),
    }
}

async fn send_message(
    writer: &mut OkxPrivateWriter,
    message: Message,
    shutdown: &CancellationToken,
    operation: &str,
) -> Result<bool, AccountDataError> {
    tokio::select! {
        () = shutdown.cancelled() => Ok(false),
        result = send_ws(writer, message) => result
            .map(|()| true)
            .map_err(|error| AccountDataError::Transport(format!("OKX private WS {operation} send failed: {error}"))),
    }
}

fn parse_ws_value(text: &str) -> Result<Value, AccountDataError> {
    serde_json::from_str(text)
        .map_err(|_| AccountDataError::Transport("invalid OKX private WS JSON".into()))
}

fn subscription_key(value: Option<&Value>) -> String {
    value.and_then(Value::as_object).map_or_else(
        || "unknown".into(),
        |arg| {
            ["channel", "instType", "instFamily", "instId", "ccy"]
                .into_iter()
                .filter_map(|key| {
                    arg.get(key)
                        .and_then(Value::as_str)
                        .map(|v| format!("{key}={v}"))
                })
                .collect::<Vec<_>>()
                .join("&")
        },
    )
}

#[derive(Clone)]
struct AccountStreamContext {
    account: AccountScope,
    market_type: MarketType,
    instruments: HashMap<String, AccountInstrument>,
    base_instruments: HashMap<String, Vec<AccountInstrument>>,
    contract_multipliers: HashMap<String, Decimal>,
}

impl AccountStreamContext {
    fn new(
        request: AccountSnapshotRequest,
        market_type: MarketType,
        contract_multipliers: HashMap<String, Decimal>,
    ) -> Self {
        let mut instruments = HashMap::new();
        let mut base_instruments: HashMap<String, Vec<AccountInstrument>> = HashMap::new();
        for instrument in request.instruments {
            base_instruments
                .entry(instrument.base_asset.to_ascii_uppercase())
                .or_default()
                .push(instrument.clone());
            instruments.insert(instrument.key.instrument.clone(), instrument);
        }
        Self {
            account: request.account,
            market_type,
            instruments,
            base_instruments,
            contract_multipliers,
        }
    }

    fn accepts_instrument(&self, instrument: &str) -> bool {
        self.instruments.is_empty() || self.instruments.contains_key(instrument)
    }

    fn base_quantity(
        &self,
        instrument: &str,
        native_quantity: Decimal,
    ) -> Result<Decimal, AccountDataError> {
        base_quantity(
            &self.contract_multipliers,
            self.market_type,
            instrument,
            native_quantity,
        )
    }
}

#[derive(Default)]
struct AccountStreamState {
    seen_trade_ids: HashSet<(String, String)>,
}

fn parse_private_events(
    text: &str,
    context: &AccountStreamContext,
    state: &mut AccountStreamState,
    received_at_ns: i64,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    if text == "pong" {
        return Ok(Vec::new());
    }
    let value = parse_ws_value(text)?;
    if value.get("event").and_then(Value::as_str).is_some() {
        if value.get("event").and_then(Value::as_str) == Some("error") {
            return Err(AccountDataError::Rejected {
                status: 0,
                code: value
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .into(),
                message: "OKX private WS operation rejected".into(),
            });
        }
        return Ok(Vec::new());
    }
    let channel = value
        .pointer("/arg/channel")
        .and_then(Value::as_str)
        .ok_or_else(|| parse_error(DataParseError::missing("channel")))?;
    match channel {
        "account" => parse_account_channel(&value, context, received_at_ns),
        "positions" => parse_positions_channel(&value, context, received_at_ns),
        "orders" => parse_orders_channel(&value, context, state, received_at_ns),
        "balance_and_position" => {
            parse_balance_and_position_channel(&value, context, received_at_ns)
        }
        _ => Err(parse_error(DataParseError::unparseable("channel"))),
    }
}

fn parse_account_channel(
    value: &Value,
    context: &AccountStreamContext,
    received_at_ns: i64,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let rows = required_rows(value, "data")?;
    let mut events = Vec::new();
    for item in rows {
        let item_version = checked_optional_u64(item, "uTime")?;
        let item_time = timestamp_ns_checked(item_version, received_at_ns)?;
        events.push(AccountEvent::Risk(AccountRisk {
            account: context.account.clone(),
            market_type: context.market_type,
            liquidation_probability: arb_domain::reciprocal_probability(
                Decimal::ONE,
                decimal_field(item, "mgnRatio"),
            ),
            risk_metrics: account_risk_metrics(Some(item), item_time, "OKX private WS account"),
            source_version: item_version,
            observed_at_ns: item_time,
            source: "OKX private WS account mgnRatio".into(),
        }));
        let details = required_rows(item, "details")?;
        for row in details {
            let asset = required_text(row, "ccy")?;
            let total = required_decimal(row, "cashBal")?;
            let available = required_available_decimal(row)?;
            let version = checked_optional_u64(row, "uTime")?.or(item_version);
            let observed_at_ns = timestamp_ns_checked(version, item_time)?;
            events.push(AccountEvent::Balance(AccountBalance {
                key: BalanceKey {
                    account: context.account.clone(),
                    market_type: context.market_type,
                    asset: asset.to_owned(),
                },
                total,
                available,
                source_version: version,
                observed_at_ns,
                source: "OKX private WS account".into(),
            }));
            if context.market_type == MarketType::Spot {
                events.extend(spot_positions_from_balance(
                    context,
                    asset,
                    total,
                    version,
                    observed_at_ns,
                ));
            }
        }
    }
    Ok(events)
}

fn parse_positions_channel(
    value: &Value,
    context: &AccountStreamContext,
    received_at_ns: i64,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let rows = required_rows(value, "data")?;
    let mut events = Vec::new();
    for row in rows {
        // 先按受管范围过滤：账户里未受管合约没有目录乘数，换算前不过滤会让整条私有流断开重连。
        if !context.accepts_instrument(required_text(row, "instId")?) {
            continue;
        }
        let position = parse_position(
            row,
            context,
            checked_optional_u64(row, "uTime")?,
            received_at_ns,
        )?;
        events.push(AccountEvent::Position(position));
    }
    Ok(events)
}

fn parse_balance_and_position_channel(
    value: &Value,
    context: &AccountStreamContext,
    received_at_ns: i64,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let rows = required_rows(value, "data")?;
    let mut events = Vec::new();
    for item in rows {
        let version = checked_optional_u64(item, "uTime")?
            .or(checked_optional_u64(item, "pTime")?)
            .or(checked_optional_u64(value, "ts")?);
        let observed_at_ns = timestamp_ns_checked(version, received_at_ns)?;
        if let Some(balances) = optional_array(item, "balData")? {
            for row in balances {
                let asset = required_text(row, "ccy")?;
                let total = required_decimal(row, "cashBal")?;
                let row_version = checked_optional_u64(row, "uTime")?.or(version);
                let row_time = timestamp_ns_checked(row_version, observed_at_ns)?;
                // balData supplies cashBal but has no available balance. The account channel
                // publishes the complete balance used by opening admission.
                if context.market_type == MarketType::Spot {
                    events.extend(spot_positions_from_balance(
                        context,
                        asset,
                        total,
                        row_version,
                        row_time,
                    ));
                }
            }
        }
        if let Some(positions) = optional_array(item, "posData")? {
            for row in positions {
                let instrument = required_text(row, "instId")?;
                if !context.accepts_instrument(instrument) {
                    continue;
                }
                let row_version = checked_optional_u64(row, "uTime")?.or(version);
                let position = parse_position(row, context, row_version, observed_at_ns)?;
                events.push(AccountEvent::Position(position));
            }
        }
    }
    Ok(events)
}

#[allow(clippy::too_many_lines)]
fn parse_orders_channel(
    value: &Value,
    context: &AccountStreamContext,
    state: &mut AccountStreamState,
    received_at_ns: i64,
) -> Result<Vec<AccountEvent>, AccountDataError> {
    let rows = required_rows(value, "data")?;
    let mut events = Vec::new();
    let mut trade_ids = HashSet::new();
    for row in rows {
        let instrument = required_text(row, "instId")?;
        if !context.accepts_instrument(instrument) {
            continue;
        }
        let category = nonempty_text(row, "category");
        let cause = match category.as_deref() {
            Some("adl") => AccountOrderCause::AutoDeleveraging,
            Some("full_liquidation" | "partial_liquidation") => AccountOrderCause::Liquidation,
            _ => AccountOrderCause::Regular,
        };
        let order_id = nonempty_text(row, "ordId").or_else(|| {
            nonempty_text(row, "tradeId")
                .filter(|_| cause != AccountOrderCause::Regular)
                .map(|trade_id| format!("system:{trade_id}"))
        });
        let Some(order_id) = order_id else {
            return Err(parse_error(DataParseError::missing("ordId")));
        };
        let version = checked_optional_u64(row, "uTime")?
            .or(checked_optional_u64(row, "fillTime")?)
            .or(checked_optional_u64(row, "cTime")?);
        let observed_at_ns = timestamp_ns_checked(version, received_at_ns)?;
        let requested_quantity =
            context.base_quantity(instrument, required_nonnegative_decimal(row, "sz")?)?;
        let filled_quantity =
            context.base_quantity(instrument, required_nonnegative_decimal(row, "accFillSz")?)?;
        let side = order_side(row)?;
        let position_side = position_side_for_context(row, context)?;
        let status = order_status(row)?;
        let reason = match cause {
            AccountOrderCause::Regular => nonempty_text(row, "cancelSource"),
            AccountOrderCause::Liquidation | AccountOrderCause::AutoDeleveraging => category,
        };
        events.push(AccountEvent::Order(AccountOrderUpdate {
            key: AccountOrderKey {
                account: context.account.clone(),
                market_type: context.market_type,
                instrument: instrument.to_owned(),
                venue_order_id: order_id.clone(),
            },
            client_order_id: nonempty_text(row, "clOrdId"),
            side,
            position_side,
            status,
            requested_quantity,
            filled_quantity,
            average_fill_price: strict_optional_decimal(row, "avgPx")?,
            cause,
            reason,
            source_version: version,
            observed_at_ns,
            source: "OKX private WS orders".into(),
        }));

        let Some(trade_id) = optional_id_checked(row, "tradeId")? else {
            continue;
        };
        let trade_key = (instrument.to_owned(), trade_id.clone());
        if state.seen_trade_ids.contains(&trade_key) || !trade_ids.insert(trade_key) {
            continue;
        }
        let fill_size =
            context.base_quantity(instrument, required_positive_decimal(row, "fillSz")?)?;
        let fill_price = required_positive_decimal(row, "fillPx")?;
        let signed_quantity = match side {
            OrderSide::Buy => fill_size.abs(),
            OrderSide::Sell => -fill_size.abs(),
        };
        let fill_time = timestamp_ns_checked(
            checked_optional_u64(row, "fillTime")?.or(version),
            observed_at_ns,
        )?;
        events.push(AccountEvent::Fill(TradeFill {
            account: context.account.clone(),
            market_type: context.market_type,
            instrument: instrument.to_owned(),
            fill_id: trade_id,
            venue_order_id: order_id,
            client_order_id: nonempty_text(row, "clOrdId"),
            signed_quantity,
            price: fill_price,
            fee_asset: Some(required_any_text(row, "fillFeeCcy", "feeCcy")?),
            fee: Some(required_any_decimal(row, "fillFee", "fee")?),
            liquidity: match nonempty_text(row, "execType").as_deref() {
                Some("M") => LiquidityRole::Maker,
                Some("T") => LiquidityRole::Taker,
                _ => LiquidityRole::Unknown,
            },
            cause,
            timestamp_ns: fill_time,
            source: "OKX private WS orders".into(),
        }));
    }
    state.seen_trade_ids.extend(trade_ids);
    Ok(events)
}

fn parse_position(
    row: &Value,
    context: &AccountStreamContext,
    version: Option<u64>,
    received_at_ns: i64,
) -> Result<AccountPosition, AccountDataError> {
    let instrument = required_text(row, "instId")?;
    let side = position_side_for_context(row, context)?;
    let signed_quantity = context.base_quantity(instrument, required_decimal(row, "pos")?)?;
    let observed_at_ns = timestamp_ns_checked(version, received_at_ns)?;
    let position = AccountPosition {
        key: PositionKey {
            account: context.account.clone(),
            market_type: context.market_type,
            instrument: instrument.to_owned(),
            side,
        },
        risk_metrics: Vec::new(),
        net_side: None,
        quantity: signed_quantity.abs(),
        entry_price: strict_optional_decimal(row, "avgPx")?,
        liquidation_price: strict_optional_decimal(row, "liqPx")?,
        leverage: strict_optional_decimal(row, "lever")?,
        source_version: version,
        observed_at_ns,
        source: "OKX private WS positions".into(),
    };
    Ok(if signed_quantity.is_zero() {
        position
    } else {
        position.with_net_quantity(signed_quantity)
    })
}

fn spot_positions_from_balance(
    context: &AccountStreamContext,
    asset: &str,
    quantity: Decimal,
    source_version: Option<u64>,
    observed_at_ns: i64,
) -> Vec<AccountEvent> {
    context
        .base_instruments
        .get(&asset.to_ascii_uppercase())
        .into_iter()
        .flatten()
        .map(|instrument| {
            AccountEvent::Position(AccountPosition {
                key: PositionKey {
                    account: context.account.clone(),
                    market_type: MarketType::Spot,
                    instrument: instrument.key.instrument.clone(),
                    side: PositionSide::OneWay,
                },
                risk_metrics: Vec::new(),
                net_side: None,
                quantity,
                entry_price: None,
                liquidation_price: None,
                leverage: None,
                source_version,
                observed_at_ns,
                source: "OKX private WS account".into(),
            })
        })
        .collect()
}

fn required_text<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| parse_error(DataParseError::missing(field)))
}

fn nonempty_text(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn optional_id_checked(
    value: &Value,
    field: &'static str,
) -> Result<Option<String>, AccountDataError> {
    match value.get(field) {
        None => Ok(None),
        Some(Value::String(raw)) if raw.is_empty() => Ok(None),
        Some(Value::String(raw)) => Ok(Some(raw.to_owned())),
        Some(_) => Err(parse_error(DataParseError::unparseable(field))),
    }
}

fn decimal_field(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
}

fn account_risk_metrics(
    value: Option<&Value>,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let Some(value) = value else {
        return Vec::new();
    };
    let mut metrics = Vec::new();
    if value.get("mgnRatio").is_some() {
        metrics.push(RiskMetric::new(
            RiskMetricKind::AccountEquityToMaintenance,
            decimal_field(value, "mgnRatio"),
            observed_at_ns,
            source,
        ));
    }
    let account_usd = decimal_field(value, "availEq");
    if let Some(amount) = account_usd {
        metrics.push(RiskMetric::available_margin(
            Some(amount),
            "USD",
            observed_at_ns,
            source,
        ));
    }
    if let Some(details) = value.get("details").and_then(Value::as_array) {
        for detail in details {
            let (Some(currency), Some(amount)) = (
                detail.get("ccy").and_then(Value::as_str),
                decimal_field(detail, "availEq"),
            ) else {
                continue;
            };
            // The top-level USD figure is the account-wide total; don't let a USD currency row
            // replace it under the shared (kind, currency) merge key.
            if account_usd.is_some() && currency.eq_ignore_ascii_case("USD") {
                continue;
            }
            metrics.push(RiskMetric::available_margin(
                Some(amount),
                currency,
                observed_at_ns,
                source,
            ));
        }
    }
    metrics
}

fn checked_optional_u64(
    value: &Value,
    field: &'static str,
) -> Result<Option<u64>, AccountDataError> {
    match value.get(field) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .map(Some)
            .ok_or_else(|| parse_error(DataParseError::unparseable(field))),
    }
}

fn timestamp_ns_checked(
    version_ms: Option<u64>,
    fallback_ns: i64,
) -> Result<i64, AccountDataError> {
    let Some(version_ms) = version_ms else {
        return Ok(fallback_ns);
    };
    let timestamp = i64::try_from(version_ms)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| parse_error(DataParseError::implausible("timestamp")))?;
    let now = unix_nanos()?;
    if timestamp > now.saturating_add(86_400_000_000_000) {
        return Err(parse_error(DataParseError::implausible("timestamp")));
    }
    Ok(timestamp)
}

fn position_side(
    value: &Value,
    _market_type: MarketType,
) -> Result<PositionSide, AccountDataError> {
    match value.get("posSide").and_then(Value::as_str) {
        Some("long") => Ok(PositionSide::Long),
        Some("short") => Ok(PositionSide::Short),
        // Net-mode OKX position updates omit posSide; absence is the documented OneWay form.
        Some("net") | None => Ok(PositionSide::OneWay),
        Some(_) => Err(parse_error(DataParseError::unparseable("positionSide"))),
    }
}

fn position_side_for_context(
    value: &Value,
    context: &AccountStreamContext,
) -> Result<PositionSide, AccountDataError> {
    let side = position_side(value, context.market_type)?;
    if side != PositionSide::OneWay || context.market_type != MarketType::CrossMargin {
        return Ok(side);
    }
    let Some(instrument) = value
        .get("instId")
        .and_then(Value::as_str)
        .and_then(|instrument| context.instruments.get(instrument))
    else {
        return Err(parse_error(DataParseError::missing("positionSide")));
    };
    match value.get("posCcy").and_then(Value::as_str) {
        Some(asset) if asset.eq_ignore_ascii_case(&instrument.base_asset) => Ok(PositionSide::Long),
        Some(asset) if asset.eq_ignore_ascii_case(&instrument.quote_asset) => {
            Ok(PositionSide::Short)
        }
        None => Err(parse_error(DataParseError::missing("positionSide"))),
        Some(_) => Err(parse_error(DataParseError::unparseable("positionSide"))),
    }
}

fn order_side(value: &Value) -> Result<OrderSide, AccountDataError> {
    match value.get("side").and_then(Value::as_str) {
        Some("buy") => Ok(OrderSide::Buy),
        Some("sell") => Ok(OrderSide::Sell),
        None => Err(parse_error(DataParseError::missing("side"))),
        Some(_) => Err(parse_error(DataParseError::unparseable("side"))),
    }
}

fn order_status(value: &Value) -> Result<OrderStatus, AccountDataError> {
    match value.get("state").and_then(Value::as_str) {
        Some("live") => Ok(OrderStatus::Open),
        Some("partially_filled") => Ok(OrderStatus::PartiallyFilled),
        Some("filled") => Ok(OrderStatus::Filled),
        Some("canceled" | "mmp_canceled") => Ok(OrderStatus::Cancelled),
        Some(_) => Err(parse_error(DataParseError::unparseable("state"))),
        None => Err(parse_error(DataParseError::missing("state"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> AccountScope {
        AccountScope {
            venue: Venue::Okx,
            account_id: "fixture".into(),
        }
    }

    #[test]
    fn empty_wallet_snapshot_covers_and_preserves_product_balances() {
        let request = AccountSnapshotRequest {
            account: scope(),
            instruments: Vec::new(),
        };
        for market_type in [MarketType::Spot, MarketType::CrossMargin] {
            for details in [
                json!([]),
                json!([{"ccy":"USDT","cashBal":"12","availBal":"10","uTime":"1"}]),
            ] {
                let snapshot = OkxPrivateAccountClient::snapshot_from_responses(
                    &request,
                    market_type,
                    1,
                    &json!({"data":[{"details":details}]}),
                    &json!({"data":[]}),
                    &HashMap::new(),
                )
                .unwrap();
                assert_eq!(snapshot.covered_balance_markets, vec![market_type]);
                assert!(snapshot.covered_positions.is_empty());
                assert!(snapshot.positions.is_empty());
                if details.as_array().unwrap().is_empty() {
                    assert!(snapshot.balances.is_empty());
                } else {
                    assert_eq!(snapshot.balances.len(), 1);
                    assert_eq!(snapshot.balances[0].key.market_type, market_type);
                    assert_eq!(snapshot.balances[0].total, Decimal::from(12));
                    assert_eq!(snapshot.balances[0].available, Decimal::from(10));
                }
            }
        }
    }

    #[test]
    fn derivative_snapshot_coverage_remains_instrument_scoped() {
        let request = AccountSnapshotRequest {
            account: scope(),
            instruments: Vec::new(),
        };
        assert!(snapshot_markets(&request, MarketType::Swap).is_empty());
        assert!(snapshot_markets(&request, MarketType::Futures).is_empty());
    }

    fn swap_context() -> AccountStreamContext {
        AccountStreamContext::new(
            AccountSnapshotRequest {
                account: scope(),
                instruments: vec![AccountInstrument {
                    key: arb_domain::AccountInstrumentKey {
                        market_type: MarketType::Swap,
                        instrument: "BTC-USDT-SWAP".into(),
                    },
                    base_asset: "BTC".into(),
                    quote_asset: "USDT".into(),
                    settle_asset: Some("USDT".into()),
                }],
            },
            MarketType::Swap,
            HashMap::from([("BTC-USDT-SWAP".into(), Decimal::new(1, 1))]),
        )
    }

    #[test]
    fn parses_optional_empty_decimal_as_none() {
        assert_eq!(
            optional_decimal(&serde_json::json!({"liqPx": ""}), "liqPx"),
            None
        );
        assert_eq!(
            optional_decimal(&serde_json::json!({"liqPx": "12.5"}), "liqPx"),
            Some(Decimal::new(125, 1))
        );
    }

    #[test]
    fn position_size_requires_a_decimal_but_preserves_signed_and_zero_values() {
        assert!(required_decimal(&serde_json::json!({}), "pos").is_err());
        assert!(required_decimal(&serde_json::json!({"pos": "invalid"}), "pos").is_err());
        assert_eq!(
            required_decimal(&serde_json::json!({"pos": "-2"}), "pos").unwrap(),
            Decimal::from(-2)
        );
        assert_eq!(
            required_decimal(&serde_json::json!({"pos": "0"}), "pos").unwrap(),
            Decimal::ZERO
        );
    }

    #[test]
    fn private_balance_requires_valid_cash_balance_without_eq_fallback() {
        let context = swap_context();
        for detail in [
            serde_json::json!({"ccy":"USDT"}),
            serde_json::json!({"ccy":"USDT","cashBal":""}),
            serde_json::json!({"ccy":"USDT","cashBal":"invalid"}),
            serde_json::json!({"ccy":"USDT","eq":"100"}),
        ] {
            let payload = serde_json::json!({
                "arg":{"channel":"account"},
                "data":[{"details":[detail]}]
            });
            let mut state = AccountStreamState::default();
            assert!(parse_private_events(&payload.to_string(), &context, &mut state, 1).is_err());
        }
        let valid = serde_json::json!({
            "arg":{"channel":"account"},
            "data":[{"details":[{"ccy":"USDT","cashBal":"0","availBal":"0"}]}]
        });
        let mut state = AccountStreamState::default();
        assert!(parse_private_events(&valid.to_string(), &context, &mut state, 1).is_ok());

        let balance_and_position = serde_json::json!({
            "arg":{"channel":"balance_and_position"},
            "data":[{"balData":[{"ccy":"USDT","eq":"100"}]}]
        });
        let mut state = AccountStreamState::default();
        assert!(
            parse_private_events(&balance_and_position.to_string(), &context, &mut state, 1,)
                .is_err()
        );
    }

    #[test]
    fn converts_derivative_native_contracts_to_base_quantity() {
        let multipliers = HashMap::from([("BTC-USDT-SWAP".into(), Decimal::new(1, 1))]);
        assert_eq!(
            base_quantity(
                &multipliers,
                MarketType::Swap,
                "BTC-USDT-SWAP",
                Decimal::from(2)
            )
            .unwrap(),
            Decimal::new(2, 1)
        );
        assert_eq!(
            base_quantity(&multipliers, MarketType::Spot, "BTC-USDT", Decimal::from(2)).unwrap(),
            Decimal::from(2)
        );
        assert!(matches!(
            base_quantity(
                &HashMap::new(),
                MarketType::Swap,
                "ETH-USDT-SWAP",
                Decimal::ONE
            ),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }

    #[test]
    fn private_position_rejects_missing_or_invalid_pos_without_zero_fallback() {
        let context = swap_context();
        assert!(
            parse_position(
                &serde_json::json!({"instId":"BTC-USDT-SWAP"}),
                &context,
                None,
                1,
            )
            .is_err()
        );
        assert!(
            parse_position(
                &serde_json::json!({"instId":"BTC-USDT-SWAP","pos":"invalid"}),
                &context,
                None,
                1,
            )
            .is_err()
        );
        let position = parse_position(
            &serde_json::json!({"instId":"BTC-USDT-SWAP","pos":"-2"}),
            &context,
            None,
            1,
        )
        .unwrap();
        assert_eq!(position.quantity, Decimal::new(2, 1));
        assert_eq!(position.net_side, Some(OrderSide::Sell));
    }

    #[test]
    fn signs_login_with_users_self_verify_path() {
        assert_eq!(
            ws_login_signature("secret", "1700000000").unwrap(),
            "lhmJXK08fk9SI1ZwFXKFRrPtzfbNOwC+D1xMJJ/1KZg="
        );
        let request = login_request("key", "pass", "1700000000", "secret")
            .unwrap()
            .to_string();
        assert!(!request.contains("users/self/verify"));
        assert!(request.contains("\"sign\":\"lhmJXK08fk9SI1ZwFXKFRrPtzfbNOwC+D1xMJJ/1KZg=\""));
        assert!(!request.contains("secret"));
    }

    #[test]
    fn subscriptions_use_account_positions_orders_without_vip_fills() {
        let args = subscription_args(MarketType::Swap);
        let channels: Vec<_> = args
            .iter()
            .filter_map(|arg| arg.get("channel").and_then(Value::as_str))
            .collect();
        assert!(channels.contains(&"account"));
        assert!(channels.contains(&"positions"));
        assert!(channels.contains(&"orders"));
        assert!(channels.contains(&"balance_and_position"));
        assert!(!channels.contains(&"fills"));
    }

    #[test]
    fn maps_okx_account_and_currency_available_equity_without_cash_balance_fallback() {
        let metrics = account_risk_metrics(
            Some(&json!({
                "mgnRatio": "4",
                "availEq": "125.50",
                "details": [
                    {"ccy": "USDT", "availEq": "80.25", "availBal": "999"},
                    {"ccy": "BTC", "availEq": "0.015", "availBal": "2"},
                    {"ccy": "USD", "availEq": "90", "availBal": "100"},
                    {"ccy": "ETH", "availBal": "30"}
                ]
            })),
            1,
            "fixture",
        );
        assert_eq!(metrics.len(), 4);
        assert_eq!(metrics[0].kind, RiskMetricKind::AccountEquityToMaintenance);
        assert_eq!(metrics[0].value, Some(Decimal::from(4)));
        assert_eq!(metrics[1].kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metrics[1].currency.as_deref(), Some("USD"));
        assert_eq!(metrics[1].value, Some(Decimal::new(12550, 2)));
        assert_eq!(metrics[2].kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metrics[2].currency.as_deref(), Some("USDT"));
        assert_eq!(metrics[2].value, Some(Decimal::new(8025, 2)));
        assert_eq!(metrics[3].kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metrics[3].currency.as_deref(), Some("BTC"));
        assert_eq!(metrics[3].value, Some(Decimal::new(15, 3)));
    }

    #[test]
    fn maps_okx_currency_available_equity_when_account_total_is_absent() {
        let metrics = account_risk_metrics(
            Some(&json!({
                "details": [{"ccy": "BTC", "availEq": "0.015"}]
            })),
            1,
            "fixture",
        );
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metrics[0].currency.as_deref(), Some("BTC"));
        assert_eq!(metrics[0].value, Some(Decimal::new(15, 3)));
        let single_currency = account_risk_metrics(
            Some(&json!({
                "availEq": "",
                "details": [{"ccy": "USDT", "availEq": "50"}]
            })),
            1,
            "fixture",
        );
        assert_eq!(single_currency.len(), 1);
        assert_eq!(single_currency[0].currency.as_deref(), Some("USDT"));
        assert_eq!(single_currency[0].value, Some(Decimal::from(50)));
    }

    #[test]
    fn parses_account_position_orders_and_fills_without_vip_fills() {
        let context = swap_context();
        let mut state = AccountStreamState::default();
        let account = r#"{
          "arg":{"channel":"account"},
          "data":[{"uTime":"1700000000000","mgnRatio":"4","details":[
            {"ccy":"USDT","cashBal":"100","availBal":"99"}
          ]}]
        }"#;
        let events = parse_private_events(account, &context, &mut state, 1).unwrap();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AccountEvent::Balance(_)))
        );
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Risk(risk)
                if risk.liquidation_probability == Some(Decimal::new(25, 2))
                    && risk.risk_metrics.len() == 1
                    && risk.risk_metrics[0].kind == RiskMetricKind::AccountEquityToMaintenance
                    && risk.risk_metrics[0].value == Some(Decimal::from(4))
        )));

        let position = r#"{
          "arg":{"channel":"positions"},
          "data":[{"instId":"BTC-USDT-SWAP","posSide":"short","pos":"2",
            "avgPx":"50000","liqPx":"55000","lever":"3","uTime":"1700000000001"}]
        }"#;
        let events = parse_private_events(position, &context, &mut state, 1).unwrap();
        let AccountEvent::Position(position) = &events[0] else {
            panic!("expected position event");
        };
        assert_eq!(position.quantity, Decimal::new(2, 1));
        assert_eq!(position.liquidation_price, Some(Decimal::new(55000, 0)));
        assert!(position.net_side.is_none());

        let order = r#"{
          "arg":{"channel":"orders","instType":"SWAP"},
          "data":[{"instId":"BTC-USDT-SWAP","ordId":"order-1","clOrdId":"client-1",
            "side":"sell","posSide":"short","ordType":"market","state":"partially_filled","sz":"2",
            "accFillSz":"1","fillSz":"1","fillPx":"50000","fillTime":"1700000000002",
            "tradeId":"trade-1","uTime":"1700000000002","category":"normal",
            "execType":"T","fillFee":"-0.1","fillFeeCcy":"USDT"}]
        }"#;
        let events = parse_private_events(order, &context, &mut state, 1).unwrap();
        assert!(
            matches!(events[0], AccountEvent::Order(ref value) if value.status == OrderStatus::PartiallyFilled)
        );
        assert!(matches!(
            events[0],
            AccountEvent::Order(ref value)
                if value.requested_quantity == Decimal::new(2, 1)
                    && value.filled_quantity == Decimal::new(1, 1)
        ));
        assert!(
            matches!(events[1], AccountEvent::Fill(ref value) if value.signed_quantity == Decimal::new(-1, 1))
        );
        let duplicate = parse_private_events(order, &context, &mut state, 1).unwrap();
        assert_eq!(
            duplicate
                .iter()
                .filter(|event| matches!(event, AccountEvent::Fill(_)))
                .count(),
            0
        );

        let liquidation = r#"{
          "arg":{"channel":"orders","instType":"SWAP"},
          "data":[{"instId":"BTC-USDT-SWAP","ordId":"system-order-2","side":"buy",
            "posSide":"short","state":"filled","sz":"1","accFillSz":"1",
            "fillSz":"1","fillPx":"49900","fillTime":"1700000000003",
            "tradeId":"-2","uTime":"1700000000003","category":"full_liquidation"}]
        }"#;
        assert!(
            parse_private_events(liquidation, &context, &mut state, 1).is_err(),
            "a filled order cannot publish fabricated fee data"
        );
        let liquidation = liquidation.replace(
            r#""category":"full_liquidation""#,
            r#""category":"full_liquidation","fillFee":"-0.25","fillFeeCcy":"USDT""#,
        );
        let events = parse_private_events(&liquidation, &context, &mut state, 1).unwrap();
        assert!(
            matches!(events[0], AccountEvent::Order(ref value) if value.cause == AccountOrderCause::Liquidation && value.status == OrderStatus::Filled)
        );
    }

    #[test]
    fn funding_position_update_does_not_invent_an_available_balance() {
        let context = swap_context();
        let mut state = AccountStreamState::default();
        let funding = r#"{
          "arg":{"channel":"balance_and_position"},
          "data":[{"eventType":"funding_fee","pTime":"1700000000004",
            "balData":[{"ccy":"USDT","cashBal":"99.75","uTime":"1700000000004"}],
            "posData":[{"instId":"BTC-USDT-SWAP","instType":"SWAP","posSide":"short",
              "pos":"1","ccy":"USDT","fundingFee":"-0.25","uTime":"1700000000004"}]}]
        }"#;
        let events = parse_private_events(funding, &context, &mut state, 1).unwrap();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AccountEvent::Balance(_)))
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AccountEvent::Position(_)))
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AccountEvent::Funding(_)))
        );
    }

    #[test]
    fn parses_net_position_sign_as_one_way_direction() {
        let context = swap_context();
        for (quantity, expected) in [("2", OrderSide::Buy), ("-2", OrderSide::Sell)] {
            let payload = format!(
                r#"{{"arg":{{"channel":"positions"}},"data":[{{"instId":"BTC-USDT-SWAP","posSide":"net","pos":"{quantity}"}}]}}"#
            );
            let mut state = AccountStreamState::default();
            let events = parse_private_events(&payload, &context, &mut state, 1).unwrap();
            assert!(matches!(
                &events[0],
                AccountEvent::Position(position)
                    if position.key.side == PositionSide::OneWay
                        && position.quantity == Decimal::new(2, 1)
                        && position.net_side == Some(expected)
            ));
        }
    }

    #[test]
    fn unmanaged_position_without_multiplier_is_skipped_not_fatal() {
        let context = swap_context();
        let payload = r#"{"arg":{"channel":"positions"},"data":[
            {"instId":"INTC-USDT-SWAP","posSide":"net","pos":"3"},
            {"instId":"BTC-USDT-SWAP","posSide":"net","pos":"2"}]}"#;
        let mut state = AccountStreamState::default();
        let events = parse_private_events(payload, &context, &mut state, 1).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AccountEvent::Position(position) if position.key.instrument == "BTC-USDT-SWAP"
        ));
    }

    #[test]
    fn spot_account_balance_becomes_catalog_scoped_position() {
        let context = AccountStreamContext::new(
            AccountSnapshotRequest {
                account: scope(),
                instruments: vec![AccountInstrument {
                    key: arb_domain::AccountInstrumentKey {
                        market_type: MarketType::Spot,
                        instrument: "BTC-USDT".into(),
                    },
                    base_asset: "BTC".into(),
                    quote_asset: "USDT".into(),
                    settle_asset: None,
                }],
            },
            MarketType::Spot,
            HashMap::new(),
        );
        let mut state = AccountStreamState::default();
        let events = parse_private_events(
            r#"{"arg":{"channel":"account"},"data":[{"uTime":"1700000000000","details":[{"ccy":"BTC","cashBal":"0.25","availBal":"0.2"}]}]}"#,
            &context,
            &mut state,
            1,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AccountEvent::Balance(_)))
        );
        assert!(events.iter().any(|event| matches!(event, AccountEvent::Position(position) if position.quantity == Decimal::new(25, 2))));
        assert!(events.iter().any(|event| matches!(
            event,
            AccountEvent::Risk(risk) if risk.liquidation_probability.is_none()
        )));
    }
}
