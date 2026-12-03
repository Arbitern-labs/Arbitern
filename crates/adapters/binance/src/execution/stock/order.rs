//! Binance Stock/Equity 订单规则、执行、恢复与历史 Adapter 实现。
//!
//! 本模块维护交易时段和交易规则缓存，调用 Equity 专用 REST 完成下单/撤单/查询并归一化成交；
//! 大型公开规则请求使用目录超时，签名私有请求保留独立的短超时。
//! 它不负责行情订阅、账户快照或普通 Spot/Futures 订单端点。

use crate::execution::shared::open_orders::parse_open_orders;
use crate::shared::PUBLIC_CATALOG_TIMEOUT;
use crate::shared::private::{BinanceCredentials, build_client, header, sign, unix_millis};
use arb_domain::{
    AccountOrderCause, AccountScope, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment,
    LiquidityRole, MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState,
    OrderStatus, OrderType, PositionSide, PrepareOrder, SubmitOrder, TimeInForce, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::HashMap, str::FromStr, sync::Arc};
use tokio::sync::{OnceCell, RwLock};
use url::form_urlencoded;

const PRIVATE_BASE: &str = "https://api.binance.com";
const PUBLIC_BASE: &str = "https://www.binance.com";
const PLACE_PATH: &str = "/sapi/v1/equity/order/place";
const CANCEL_PATH: &str = "/sapi/v1/equity/order/cancel";
const OPEN_ORDERS_PATH: &str = "/sapi/v1/equity/order/open-orders";
const ORDER_DETAIL_PATH: &str = "/sapi/v1/equity/order/detail";
const ORDER_HISTORY_PATH: &str = "/sapi/v1/equity/order/history";
const EXCHANGE_INFO_PATH: &str = "/bapi/equity/v2/public/equity/symbol/get-exchange-info";
const CALENDAR_PATH: &str = "/bapi/equity/v1/public/equity/calendar/periods";
const RECV_WINDOW_MILLIS: u64 = 5_000;
const RULE_REFRESH_MILLIS: u64 = 300_000;
const ACCOUNT_HISTORY_LOOKBACK_MILLIS: u64 = 90_000_000;
const HISTORY_PAGE_SIZE: u64 = 100;
const HISTORY_MAX_PAGES: u64 = 200;

#[derive(Debug, Clone, Eq, PartialEq)]
struct StockRule {
    tradability: String,
    overnight: bool,
    extended: bool,
    fractionable_extended: bool,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum StockPhase {
    MarketClosed,
    Overnight,
    OvernightEarly,
    OvernightLate,
    PreMarket,
    MarketOpen,
    PostMarket,
}

impl StockPhase {
    fn parse(value: &str) -> Result<Self, OrderExecutionError> {
        match value {
            "MARKET_CLOSED" => Ok(Self::MarketClosed),
            "OVERNIGHT" => Ok(Self::Overnight),
            "OVERNIGHT_EARLY" => Ok(Self::OvernightEarly),
            "OVERNIGHT_LATE" => Ok(Self::OvernightLate),
            "PRE_MARKET" => Ok(Self::PreMarket),
            "MARKET_OPEN" => Ok(Self::MarketOpen),
            "POST_MARKET" => Ok(Self::PostMarket),
            other => Err(OrderExecutionError::Protocol(format!(
                "unknown Binance Stock market phase {other}"
            ))),
        }
    }

    const fn trading_session(self) -> &'static str {
        match self {
            Self::MarketOpen => "RTH",
            Self::PreMarket | Self::PostMarket => "EXTENDED",
            Self::MarketClosed | Self::Overnight | Self::OvernightEarly | Self::OvernightLate => {
                "24H"
            }
        }
    }
}

struct StockRuntime {
    rules: RwLock<HashMap<String, StockRule>>,
    phase: RwLock<StockPhase>,
    refreshed_at: RwLock<u64>,
}

#[derive(Clone)]
pub struct BinanceStockOrderAdapter {
    client: reqwest::Client,
    credentials: BinanceCredentials,
    runtime: Arc<OnceCell<StockRuntime>>,
}

impl BinanceStockOrderAdapter {
    /// Builds one account-local Binance Stock order product.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the HTTP client cannot be built.
    pub fn new(credentials: BinanceCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: build_client().map_err(OrderExecutionError::Authentication)?,
            credentials,
            runtime: Arc::new(OnceCell::new()),
        })
    }

    /// Reproduces `arbitern`'s product-create gate: signed open orders, symbol rules and the current
    /// US-equity market phase must all be available before execution is registered.
    ///
    /// # Errors
    ///
    /// Preserves authentication, transport, rejection and schema failures.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        self.runtime().await?;
        Ok(self)
    }

    async fn runtime(&self) -> Result<&StockRuntime, OrderExecutionError> {
        self.runtime
            .get_or_try_init(|| async {
                self.open_orders().await?;
                let (rules, phase) = tokio::try_join!(self.fetch_rules(), self.fetch_phase())?;
                Ok(StockRuntime {
                    rules: RwLock::new(rules),
                    phase: RwLock::new(phase),
                    refreshed_at: RwLock::new(now_millis()?),
                })
            })
            .await
    }

    async fn refresh_if_due(&self, runtime: &StockRuntime) -> Result<(), OrderExecutionError> {
        let now = now_millis()?;
        if now.saturating_sub(*runtime.refreshed_at.read().await) < RULE_REFRESH_MILLIS {
            return Ok(());
        }
        let (rules, phase) = tokio::try_join!(self.fetch_rules(), self.fetch_phase())?;
        *runtime.rules.write().await = rules;
        *runtime.phase.write().await = phase;
        *runtime.refreshed_at.write().await = now;
        Ok(())
    }

    async fn fetch_rules(&self) -> Result<HashMap<String, StockRule>, OrderExecutionError> {
        let data = self.public_get(EXCHANGE_INFO_PATH).await?;
        let rows = data.get("syms").and_then(Value::as_array).ok_or_else(|| {
            OrderExecutionError::Protocol("Binance Stock exchange info omitted data.syms".into())
        })?;
        rows.iter()
            .map(|row| {
                let symbol = required_text(row, "s")?.to_owned();
                Ok((
                    symbol,
                    StockRule {
                        tradability: required_text(row, "tr")?.to_owned(),
                        overnight: required_bool(row, "os")?,
                        extended: required_bool(row, "es")?,
                        fractionable_extended: required_bool(row, "fe")?,
                    },
                ))
            })
            .collect()
    }

    async fn fetch_phase(&self) -> Result<StockPhase, OrderExecutionError> {
        let data = self.public_get(CALENDAR_PATH).await?;
        StockPhase::parse(required_text(&data, "currentPhase")?)
    }

    async fn public_get(&self, path: &str) -> Result<Value, OrderExecutionError> {
        let response = self
            .client
            .get(format!("{PUBLIC_BASE}{path}"))
            .timeout(PUBLIC_CATALOG_TIMEOUT)
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
        if !(200..300).contains(&status)
            || value.get("code").and_then(Value::as_str) != Some("000000")
        {
            let code = value.get("code").and_then(scalar_string).ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Binance Stock public rejection omitted a valid code".into(),
                )
            })?;
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .filter(|message| !message.is_empty())
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Binance Stock public rejection omitted a valid message".into(),
                    )
                })?;
            return Err(crate::shared::private::order_rejection(
                status, code, message,
            ));
        }
        value.get("data").cloned().ok_or_else(|| {
            OrderExecutionError::Protocol("Binance Stock public response omitted data".into())
        })
    }

    async fn private_request(
        &self,
        method: Method,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Value, OrderExecutionError> {
        let payload = private_payload(params)?;
        let signature = sign(self.credentials.api_secret(), &payload)
            .map_err(OrderExecutionError::Authentication)?;
        let body = format!("{payload}&signature={signature}");
        let url = if method == Method::GET {
            format!("{PRIVATE_BASE}{path}?{body}")
        } else {
            format!("{PRIVATE_BASE}{path}")
        };
        let mut request = self.client.request(method.clone(), url).header(
            "X-MBX-APIKEY",
            header(self.credentials.api_key()).map_err(OrderExecutionError::Authentication)?,
        );
        if method != Method::GET {
            request = request
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body);
        }
        let response = request
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
        if !(200..300).contains(&status) || value.get("code").is_some() {
            let code = value.get("code").and_then(scalar_string).ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Binance Stock private rejection omitted a valid code".into(),
                )
            })?;
            let message = value
                .get("msg")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .filter(|message| !message.is_empty())
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Binance Stock private rejection omitted a valid message".into(),
                    )
                })?;
            return Err(crate::shared::private::order_rejection(
                status, code, message,
            ));
        }
        Ok(value)
    }

    async fn open_orders(&self) -> Result<Value, OrderExecutionError> {
        self.private_request(Method::GET, OPEN_ORDERS_PATH, &[])
            .await
    }

    async fn history_pages(
        &self,
        path: &str,
        instrument: Option<&str>,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<Vec<Value>, AccountDataError> {
        let mut output = Vec::new();
        for page in 1..=HISTORY_MAX_PAGES {
            let mut params = vec![
                ("startTime", start_ms.to_string()),
                ("endTime", end_ms.to_string()),
                ("current", page.to_string()),
                ("size", HISTORY_PAGE_SIZE.to_string()),
            ];
            if let Some(instrument) = instrument {
                params.push(("symbol", instrument.to_owned()));
            }
            let value = self
                .private_request(Method::GET, path, &params)
                .await
                .map_err(account_history_error)?;
            let rows = value.get("rows").and_then(Value::as_array).ok_or_else(|| {
                AccountDataError::Transport(format!(
                    "Binance Stock history endpoint {path} omitted rows"
                ))
            })?;
            output.extend(rows.iter().cloned());
            if rows.len()
                < usize::try_from(HISTORY_PAGE_SIZE).map_err(|_| {
                    AccountDataError::Transport("Binance Stock history page size is invalid".into())
                })?
            {
                return Ok(output);
            }
        }
        Err(AccountDataError::Transport(format!(
            "Binance Stock history endpoint {path} exceeded {HISTORY_MAX_PAGES} pages of {HISTORY_PAGE_SIZE} rows"
        )))
    }

    /// `arbitern`'s three-second Equity fill poll: one active-order snapshot plus 25 hours of order and
    /// trade history, without a symbol filter. The caller seeds completed ids before publishing.
    pub(crate) async fn poll_terminal_fills(
        &self,
        account: &AccountScope,
    ) -> Result<Vec<TradeFill>, AccountDataError> {
        let end_ms = now_millis().map_err(account_history_error)?;
        let start_ms = end_ms.saturating_sub(ACCOUNT_HISTORY_LOOKBACK_MILLIS);
        let (open_orders, orders, trades) = tokio::try_join!(
            async { self.open_orders().await.map_err(account_history_error) },
            self.history_pages(ORDER_HISTORY_PATH, None, start_ms, end_ms),
            self.history_pages("/sapi/v1/equity/trade/history", None, start_ms, end_ms),
        )?;
        terminal_fills(account, None, &open_orders, &orders, &trades)
    }
}

fn private_payload(params: &[(&str, String)]) -> Result<String, OrderExecutionError> {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        serializer.append_pair(key, value);
    }
    serializer.append_pair("recvWindow", &RECV_WINDOW_MILLIS.to_string());
    serializer.append_pair(
        "timestamp",
        &unix_millis()
            .map_err(OrderExecutionError::Authentication)?
            .to_string(),
    );
    Ok(serializer.finish())
}

#[async_trait]
impl OrderPreparationPort for BinanceStockOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderExecutionPort for BinanceStockOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate_order(&order)?;
        let runtime = self.runtime().await?;
        self.refresh_if_due(runtime).await?;
        let rule = runtime
            .rules
            .read()
            .await
            .get(&order.instrument)
            .cloned()
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(format!(
                    "Binance Stock {} is absent from the current symbol rules",
                    order.instrument
                ))
            })?;
        let phase = *runtime.phase.read().await;
        if !is_tradeable(&rule, phase) {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Binance Stock {} is not tradeable in the current market phase",
                order.instrument
            )));
        }
        let trading_session = phase.trading_session();
        if trading_session != "RTH"
            && !order.quantity.fract().is_zero()
            && !rule.fractionable_extended
        {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Binance Stock {} does not support fractional extended-hours orders",
                order.instrument
            )));
        }
        let open_orders = self.open_orders().await?;
        if rows(&open_orders, "open orders")?
            .iter()
            .any(|row| row.get("symbol").and_then(Value::as_str) == Some(order.instrument.as_str()))
        {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Binance Stock {} already has an active order",
                order.instrument
            )));
        }
        let params = place_params(&order, trading_session)?;
        let value = self
            .private_request(Method::POST, PLACE_PATH, &params)
            .await
            .map_err(|error| place_error(&order, error))?;
        require_success(&value, "place").map_err(|error| place_error(&order, error))?;
        let venue_order_id =
            required_id(&value, "orderId").map_err(|error| place_error(&order, error))?;
        Ok(OrderAcknowledgement {
            venue: Venue::Binance,
            market_type: MarketType::Stock,
            instrument: order.instrument,
            venue_order_id,
            client_order_id: order.client_order_id,
            // The stock place acknowledgement has no fill quantity; recovery/history supplies it.
            immediately_filled: Decimal::ZERO,
        })
    }
}

#[async_trait]
impl OrderRecoveryPort for BinanceStockOrderAdapter {
    async fn list_open_orders(
        &self,
        _instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.open_order_locators(None).await
    }

    async fn list_instrument_open_orders(
        &self,
        _instruments: &[String],
        instrument: &str,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.open_order_locators(Some(instrument)).await
    }

    fn cancel_unfilled_after_query(&self) -> bool {
        true
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let params = [locator.venue_order_id.as_ref().map_or_else(
            || ("clientOrderId", locator.client_order_id.to_string()),
            |id| ("orderId", id.clone()),
        )];
        let value = self
            .private_request(Method::GET, ORDER_DETAIL_PATH, &params)
            .await?;
        parse_order_detail(locator, &value, now_nanos()?)
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let order_id = if let Some(id) = &locator.venue_order_id {
            id.clone()
        } else {
            let state = self.query_order(locator).await?;
            if state.status.is_terminal() {
                return Ok(state);
            }
            state.venue_order_id.ok_or_else(|| {
                OrderExecutionError::Protocol("Binance Stock detail omitted venue order id".into())
            })?
        };
        let value = self
            .private_request(Method::POST, CANCEL_PATH, &[("orderId", order_id)])
            .await?;
        require_success(&value, "cancel")?;
        Ok(OrderState {
            locator: locator.clone(),
            venue_order_id: Some(required_id(&value, "orderId")?),
            status: OrderStatus::Cancelled,
            requested_quantity: Decimal::ZERO,
            filled_quantity: Decimal::ZERO,
            average_fill_price: None,
            source_version: None,
            observed_at_ns: now_nanos()?,
        })
    }
}

#[async_trait]
impl ExecutionHistoryPort for BinanceStockOrderAdapter {
    async fn fetch_fills(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            crate::execution::shared::history::validate_query(query, |market| {
                market == MarketType::Stock
            })?;
        let (open_orders, orders, trades) = tokio::try_join!(
            async { self.open_orders().await.map_err(account_history_error) },
            self.history_pages(ORDER_HISTORY_PATH, Some(&instrument), start_ms, end_ms),
            self.history_pages(
                "/sapi/v1/equity/trade/history",
                Some(&instrument),
                start_ms,
                end_ms
            ),
        )?;
        let fills = terminal_fills(
            &query.account,
            Some(&instrument),
            &open_orders,
            &orders,
            &trades,
        )?;
        Ok(ExecutionHistoryPage {
            items: fills,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let _ = crate::execution::shared::history::validate_query(query, |market| {
            market == MarketType::Stock
        })?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

fn terminal_fills(
    account: &AccountScope,
    instrument: Option<&str>,
    open_orders: &Value,
    orders: &[Value],
    trades: &[Value],
) -> Result<Vec<TradeFill>, AccountDataError> {
    let pending = open_orders
        .as_array()
        .ok_or_else(|| {
            AccountDataError::Transport(
                "Binance Stock open-orders history response is not an array".into(),
            )
        })?
        .iter()
        .filter_map(|row| row.get("orderId"))
        .map(value_string)
        .collect::<std::collections::HashSet<_>>();
    let mut executions = HashMap::<String, Vec<&Value>>::new();
    for trade in trades {
        let order_id = history_id(trade, "orderId")?;
        executions.entry(order_id).or_default().push(trade);
    }
    let tolerance = Decimal::from_str("0.000000001").expect("static decimal is valid");
    let mut fills = Vec::new();
    for order in orders {
        let symbol = history_text(order, "symbol")?;
        if instrument.is_some_and(|instrument| instrument != symbol) {
            continue;
        }
        let order_id = history_id(order, "orderId")?;
        let filled = history_decimal(order, "filledQty")?;
        if filled.is_zero() || pending.contains(&order_id) {
            continue;
        }
        let order_executions = executions.get(&order_id).map_or(&[][..], Vec::as_slice);
        let mut executed = Decimal::ZERO;
        let mut notional = Decimal::ZERO;
        for execution in order_executions {
            let quantity = history_decimal(execution, "qty")?;
            executed += quantity;
            notional += history_decimal(execution, "price")? * quantity;
        }
        if executed < filled - tolerance {
            continue;
        }
        let timestamp_ms = history_u64(order, "updatedAt")?;
        fills.push(TradeFill {
            account: account.clone(),
            market_type: MarketType::Stock,
            instrument: symbol.into(),
            fill_id: format!("{order_id}:{timestamp_ms}"),
            venue_order_id: order_id,
            client_order_id: None,
            signed_quantity: if history_text(order, "side")? == "SELL" {
                -filled
            } else {
                filled
            },
            price: if executed.is_zero() {
                Decimal::ZERO
            } else {
                notional / executed
            },
            fee_asset: Some("USDC".into()),
            fee: Some(-history_decimal(order, "fee")?),
            liquidity: LiquidityRole::Unknown,
            cause: AccountOrderCause::Regular,
            timestamp_ns: crate::execution::shared::history::millis_to_nanos(timestamp_ms)?,
            source: "binance_stock_history".into(),
        });
    }
    fills.sort_by_key(|fill| fill.timestamp_ns);
    Ok(fills)
}

fn account_history_error(error: OrderExecutionError) -> AccountDataError {
    AccountDataError::from(error)
}

fn history_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Binance Stock history omitted {field}"))
        })
}

fn history_decimal(value: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_str()
                .and_then(|value| Decimal::from_str(value).ok())
                .or_else(|| value.as_i64().map(Decimal::from))
                .or_else(|| value.as_u64().map(Decimal::from))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!(
                "Binance Stock history has invalid decimal {field}"
            ))
        })
}

fn history_id(value: &Value, field: &str) -> Result<String, AccountDataError> {
    value
        .get(field)
        .map(value_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Binance Stock history omitted {field}"))
        })
}

fn history_u64(value: &Value, field: &str) -> Result<u64, AccountDataError> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!(
                "Binance Stock history has invalid integer {field}"
            ))
        })
}

fn validate_order(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Binance || order.market_type != MarketType::Stock {
        return Err(OrderExecutionError::UnsupportedMarket {
            venue: "binance",
            market_type: order.market_type.as_str(),
            detail: "Binance Stock adapter accepts only Binance stock orders",
        });
    }
    if order.position_side == PositionSide::Short {
        return Err(OrderExecutionError::InvalidOrder(
            "Binance Stock does not support short positions".into(),
        ));
    }
    if order.order_type == OrderType::Limit && order.time_in_force != TimeInForce::Ioc {
        return Err(OrderExecutionError::InvalidOrder(
            "arbitern Engine must submit IOC intent before Binance Stock maps it to DAY".into(),
        ));
    }
    Ok(())
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Binance
        || locator.market_type != MarketType::Stock
        || locator.instrument.trim().is_empty()
    {
        return Err(OrderExecutionError::InvalidOrder(
            "Binance Stock locator has the wrong product or an empty instrument".into(),
        ));
    }
    Ok(())
}

fn is_tradeable(rule: &StockRule, phase: StockPhase) -> bool {
    if rule.tradability != "BUY_SELL" {
        return false;
    }
    match phase {
        StockPhase::MarketClosed => false,
        StockPhase::Overnight | StockPhase::OvernightEarly | StockPhase::OvernightLate => {
            rule.overnight
        }
        StockPhase::PreMarket | StockPhase::PostMarket => rule.extended,
        StockPhase::MarketOpen => true,
    }
}

const fn side_text(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    }
}

fn place_params(
    order: &SubmitOrder,
    trading_session: &str,
) -> Result<Vec<(&'static str, String)>, OrderExecutionError> {
    let mut params = vec![
        ("symbol", order.instrument.clone()),
        ("side", side_text(order.side).into()),
        (
            "orderType",
            match order.order_type {
                OrderType::Limit => "LIMIT".into(),
                OrderType::Market => "MARKET".into(),
            },
        ),
        ("quoteAsset", "USDC".into()),
    ];
    match order.order_type {
        OrderType::Limit => params.extend([
            ("price", order.limit_price.normalize().to_string()),
            ("quantity", order.quantity.normalize().to_string()),
            ("timeInForce", "DAY".into()),
        ]),
        OrderType::Market => {
            if order.side == OrderSide::Buy {
                let notional = order.quote_quantity.ok_or_else(|| {
                    OrderExecutionError::InvalidOrder(
                        "Binance Stock market buys require an approved quote quantity".into(),
                    )
                })?;
                params.push(("notional", notional.normalize().to_string()));
            } else {
                params.push(("quantity", order.quantity.normalize().to_string()));
            }
        }
    }
    params.extend([
        ("tradingSession", trading_session.into()),
        ("walletType", "MAIN".into()),
        ("tokenize", "false".into()),
        ("clientOrderId", order.client_order_id.to_string()),
    ]);
    Ok(params)
}

fn require_success(value: &Value, operation: &str) -> Result<(), OrderExecutionError> {
    match value.get("status").and_then(Value::as_str) {
        Some("S") => Ok(()),
        Some(status @ "F") => Err(crate::shared::private::order_rejection(
            200,
            format!("binance_stock_{operation}_not_accepted"),
            format!("Binance Stock {operation} returned status {status}"),
        )),
        _ => Err(OrderExecutionError::Protocol(format!(
            "Binance Stock {operation} response has invalid status"
        ))),
    }
}

fn parse_order_detail(
    locator: &OrderLocator,
    value: &Value,
    observed_at_ns: i64,
) -> Result<OrderState, OrderExecutionError> {
    let order_id = required_id(value, "orderId")?;
    let client_matches = locator.venue_order_id.as_ref().map_or_else(
        || {
            value.get("clientOrderId").and_then(Value::as_str)
                == Some(locator.client_order_id.as_str())
        },
        |expected| expected == &order_id,
    );
    if !client_matches || value.get("symbol").and_then(Value::as_str) != Some(&locator.instrument) {
        return Err(OrderExecutionError::Protocol(
            "Binance Stock detail did not match original locator".into(),
        ));
    }
    let status = match value.get("status").and_then(Value::as_str) {
        Some("NEW" | "ACCEPTED") => OrderStatus::Open,
        Some("PARTIALLY_FILLED") => OrderStatus::PartiallyFilled,
        Some("FILLED") => OrderStatus::Filled,
        Some("CANCELED") => OrderStatus::Cancelled,
        Some("EXPIRED") => OrderStatus::Expired,
        Some("REJECTED") => OrderStatus::Rejected,
        _ => {
            return Err(OrderExecutionError::Protocol(
                "Binance Stock detail has invalid status".into(),
            ));
        }
    };
    let filled_quantity = required_decimal(value, "filledQty")?;
    let requested_quantity = if value.get("qty") == Some(&Value::Null)
        && value["orderType"] == "MARKET"
        && value["side"] == "BUY"
        && required_decimal(value, "notional")? > Decimal::ZERO
    {
        // Quote-budget buys have no requested base quantity. Only executed base units are known.
        filled_quantity
    } else {
        required_decimal(value, "qty")?
    };
    if filled_quantity < Decimal::ZERO || requested_quantity < filled_quantity {
        return Err(OrderExecutionError::Protocol(
            "Binance Stock detail has invalid quantities".into(),
        ));
    }
    let average_fill_price = if filled_quantity > Decimal::ZERO {
        let price = required_decimal(value, "avgFilledPrice")?;
        if price <= Decimal::ZERO {
            return Err(OrderExecutionError::Protocol(
                "Binance Stock detail has invalid avgFilledPrice".into(),
            ));
        }
        Some(price)
    } else {
        None
    };
    let updated = value
        .get("updatedAt")
        .and_then(Value::as_u64)
        .filter(|timestamp| *timestamp > 0)
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Binance Stock detail has invalid updatedAt".into())
        })?;
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: Some(order_id),
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price,
        source_version: Some(updated),
        observed_at_ns,
    })
}

fn rows<'a>(value: &'a Value, label: &str) -> Result<&'a [Value], OrderExecutionError> {
    value.as_array().map(Vec::as_slice).ok_or_else(|| {
        OrderExecutionError::Protocol(format!("Binance Stock {label} response is not an array"))
    })
}

fn required_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Binance Stock response omitted {field}"))
        })
}

fn required_bool(value: &Value, field: &str) -> Result<bool, OrderExecutionError> {
    value.get(field).and_then(Value::as_bool).ok_or_else(|| {
        OrderExecutionError::Protocol(format!("Binance Stock response omitted {field}"))
    })
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, OrderExecutionError> {
    value.get(field).map_or_else(
        || {
            Err(OrderExecutionError::Protocol(format!(
                "Binance Stock response omitted {field}"
            )))
        },
        decimal_value,
    )
}

fn decimal_value(value: &Value) -> Result<Decimal, OrderExecutionError> {
    value
        .as_str()
        .and_then(|value| Decimal::from_str(value).ok())
        .or_else(|| value.as_i64().map(Decimal::from))
        .or_else(|| value.as_u64().map(Decimal::from))
        .ok_or_else(|| OrderExecutionError::Protocol("Binance Stock decimal is invalid".into()))
}

fn required_id(value: &Value, field: &str) -> Result<String, OrderExecutionError> {
    value.get(field).and_then(scalar_string).ok_or_else(|| {
        OrderExecutionError::Protocol(format!("Binance Stock response omitted {field}"))
    })
}

fn scalar_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
}

fn place_error(order: &SubmitOrder, error: OrderExecutionError) -> OrderExecutionError {
    match error {
        OrderExecutionError::Transport(detail) | OrderExecutionError::Protocol(detail) => {
            OrderExecutionError::indeterminate(order, detail)
        }
        other => other,
    }
}

fn value_string(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
        .unwrap_or_else(|| value.to_string())
}

fn now_millis() -> Result<u64, OrderExecutionError> {
    unix_millis().map_err(OrderExecutionError::Authentication)
}

fn now_nanos() -> Result<i64, OrderExecutionError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| OrderExecutionError::Authentication("system clock before Unix epoch".into()))?
        .as_nanos();
    i64::try_from(nanos)
        .map_err(|_| OrderExecutionError::Authentication("system clock is out of range".into()))
}

impl BinanceStockOrderAdapter {
    /// `scope` is `None` for whole-product enumeration and the card leg instrument for
    /// single-card liquidation, where unsupported orders elsewhere must not block.
    async fn open_order_locators(
        &self,
        scope: Option<&str>,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        parse_open_orders(&self.open_orders().await?, MarketType::Stock, scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountScope, ClientOrderId};
    use serde_json::json;

    fn rule() -> StockRule {
        StockRule {
            tradability: "BUY_SELL".into(),
            overnight: false,
            extended: true,
            fractionable_extended: false,
        }
    }

    #[test]
    fn arbitern_session_gate_uses_rule_specific_hours() {
        let rule = rule();
        assert!(is_tradeable(&rule, StockPhase::MarketOpen));
        assert!(is_tradeable(&rule, StockPhase::PreMarket));
        assert!(!is_tradeable(&rule, StockPhase::Overnight));
        assert!(!is_tradeable(&rule, StockPhase::MarketClosed));
        assert_eq!(StockPhase::MarketOpen.trading_session(), "RTH");
        assert_eq!(StockPhase::PostMarket.trading_session(), "EXTENDED");
    }

    #[test]
    fn one_sided_symbol_is_not_fully_tradeable() {
        let mut rule = rule();
        rule.tradability = "BUY".into();
        assert!(!is_tradeable(&rule, StockPhase::MarketOpen));
    }

    #[test]
    fn validates_stock_ioc_intent() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::Stock,
            instrument: "arbitern".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(500_u32),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("stock-1").unwrap(),
        };
        assert!(validate_order(&order).is_ok());
    }

    #[test]
    fn market_buy_uses_approved_quote_notional_without_limit_fields() {
        let order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: Some(Decimal::from(501_u32)),
            venue: Venue::Binance,
            market_type: MarketType::Stock,
            instrument: "arbitern".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(500_u32),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("stock-market-buy").unwrap(),
        };
        let params = place_params(&order, "RTH").unwrap();
        assert!(params.contains(&("orderType", "MARKET".into())));
        assert!(params.contains(&("notional", "501".into())));
        assert!(!params.iter().any(|(key, _)| *key == "price"));
        assert!(!params.iter().any(|(key, _)| *key == "timeInForce"));
    }

    #[test]
    fn market_sell_uses_base_quantity_without_limit_fields() {
        let order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::Stock,
            instrument: "arbitern".into(),
            side: OrderSide::Sell,
            position_side: PositionSide::Long,
            quantity: Decimal::new(125, 2),
            limit_price: Decimal::from(500_u32),
            time_in_force: TimeInForce::PostOnly,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("stock-market-sell").unwrap(),
        };
        let params = place_params(&order, "EXTENDED").unwrap();
        assert!(params.contains(&("orderType", "MARKET".into())));
        assert!(params.contains(&("quantity", "1.25".into())));
        assert!(!params.iter().any(|(key, _)| *key == "price"));
        assert!(!params.iter().any(|(key, _)| *key == "timeInForce"));
    }

    #[test]
    fn market_buy_requires_approved_quote_notional() {
        let order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::Stock,
            instrument: "arbitern".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(500_u32),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("stock-market-missing").unwrap(),
        };
        assert!(place_params(&order, "RTH").is_err());
    }

    #[test]
    fn malformed_place_response_is_indeterminate() {
        let order = SubmitOrder {
            order_type: OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::Stock,
            instrument: "arbitern".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(100_u32),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("stock-malformed").unwrap(),
        };
        for response in [
            json!({}),
            json!({"status": "S"}),
            json!({"status": "S", "orderId": {"id": 1}}),
        ] {
            let error = require_success(&response, "place")
                .and_then(|()| required_id(&response, "orderId"))
                .map_err(|error| place_error(&order, error))
                .unwrap_err();
            assert!(matches!(error, OrderExecutionError::Indeterminate { .. }));
        }
    }

    #[test]
    fn stock_detail_confirms_the_original_client_order_and_checks_required_fields() {
        let locator = OrderLocator {
            venue: Venue::Binance,
            market_type: MarketType::Stock,
            instrument: "AAPL".into(),
            venue_order_id: None,
            client_order_id: ClientOrderId::new("stock-original").unwrap(),
        };
        let valid = json!({
            "orderId": "order-1", "clientOrderId": "stock-original", "symbol": "AAPL",
            "status": "PARTIALLY_FILLED", "qty": "2", "filledQty": "1",
            "avgFilledPrice": "100", "updatedAt": 1_700_000_000_000_u64,
        });
        let state = parse_order_detail(&locator, &valid, 1).unwrap();
        assert_eq!(state.venue_order_id.as_deref(), Some("order-1"));
        assert_eq!(state.status, OrderStatus::PartiallyFilled);
        for field in ["clientOrderId", "status", "filledQty", "updatedAt"] {
            let mut invalid = valid.clone();
            invalid.as_object_mut().unwrap().remove(field);
            assert!(parse_order_detail(&locator, &invalid, 1).is_err());
        }
    }

    #[test]
    fn documented_stock_rejection_remains_rejected() {
        let error = require_success(&json!({"status": "F"}), "place").unwrap_err();
        assert!(matches!(error, OrderExecutionError::Rejected { .. }));
    }

    #[test]
    fn arbitern_terminal_fill_waits_for_complete_trade_history_and_uses_timestamp_id() {
        let account = AccountScope {
            venue: Venue::Binance,
            account_id: "main".into(),
        };
        let orders = vec![
            json!({
                "orderId":"11","symbol":"arbitern","filledQty":"2","side":"BUY",
                "fee":"0.4","updatedAt":1234
            }),
            json!({
                "orderId":"12","symbol":"SPY","filledQty":"2","side":"SELL",
                "fee":"0.5","updatedAt":1235
            }),
        ];
        let trades = vec![
            json!({"orderId":"11","qty":"1","price":"500"}),
            json!({"orderId":"11","qty":"1","price":"502"}),
            json!({"orderId":"12","qty":"1","price":"600"}),
        ];
        let fills = terminal_fills(&account, None, &json!([]), &orders, &trades).unwrap();
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].fill_id, "11:1234");
        assert_eq!(fills[0].instrument, "arbitern");
        assert_eq!(fills[0].signed_quantity, Decimal::from(2));
        assert_eq!(fills[0].price, Decimal::from(501));
        assert_eq!(fills[0].fee, Some(Decimal::new(-4, 1)));
        assert_eq!(fills[0].timestamp_ns, 1_234_000_000);
    }
}
