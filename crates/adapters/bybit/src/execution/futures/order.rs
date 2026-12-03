//! 在 Bybit 执行域实现线性 Futures 的准备、提交、恢复和执行历史端口。
//! 初始化用签名 V5 查询逐个核实受管合约；要求双向持仓的永续合约在单向模式下只阻塞自身，
//! 交割合约保留原生单向执行；账户同步和订单恢复不受合约许可限制。
//! 执行只用已验证模式准备手动杠杆、归一化成交和资金费，不自动切换模式。
//! 本模块不推送私有账户事件、不轮询公开行情，也不执行 Spot/Cross Margin 订单。
use crate::account::futures::protocol::funding_payment_id;
use crate::execution::shared::{
    history::{cursor_rows, liquidity_role, millis_to_nanos, validate_history, windows},
    open_orders::list_open_orders,
    order_ws::{
        ORDER_WS_URL, map_rpc_error, order_create_frame, order_worker, parse_order_create_response,
    },
};
use crate::shared::private::{
    BybitCredentials, BybitPrivateRest, BybitPrivateRestError, unix_millis,
};
use adapter_polling::websocket_rpc::WebSocketRpcClient;
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, InstrumentKind,
    LeverageLimits, MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState,
    OrderStatus, OrderType, PositionSide, PrepareOrder, SubmitOrder, TimeInForce, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::RwLock;

const BASE_URL: &str = "https://api.bybit.com";
const QUERY_ORDER_PATH: &str = "/v5/order/realtime";
const CANCEL_ORDER_PATH: &str = "/v5/order/cancel";
const ACCOUNT_INFO_PATH: &str = "/v5/account/info";
const POSITION_LIST_PATH: &str = "/v5/position/list";
const INSTRUMENT_INFO_PATH: &str = "/v5/market/instruments-info";
const SET_LEVERAGE_PATH: &str = "/v5/position/set-leverage";
const LEVERAGE_NOT_MODIFIED_CODE: i64 = 110_043;
const EXECUTIONS_PATH: &str = "/v5/execution/list";
const TRANSACTION_LOG_PATH: &str = "/v5/account/transaction-log";

#[derive(Clone)]
pub struct BybitFuturesOrderAdapter {
    rest: BybitPrivateRest,
    order_worker: WebSocketRpcClient,
    portfolio_margin: Arc<RwLock<Option<bool>>>,
    hedge_modes: Arc<HashMap<String, bool>>,
    instrument_kinds: Arc<HashMap<String, InstrumentKind>>,
    leverage_by_symbol: Arc<RwLock<HashMap<String, BybitLeverageState>>>,
    leverage_limits: Arc<RwLock<HashMap<String, LeverageLimits>>>,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
struct BybitLeverageState {
    buy: Option<Decimal>,
    sell: Option<Decimal>,
    isolated_hedge: bool,
}

impl BybitFuturesOrderAdapter {
    /// Builds a Bybit order client with a bounded request timeout.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] if the HTTP client cannot be built.
    pub fn new(credentials: BybitCredentials) -> Result<Self, OrderExecutionError> {
        Self::with_order_ws_url(credentials, ORDER_WS_URL)
    }

    fn with_order_ws_url(
        credentials: BybitCredentials,
        order_ws_url: impl Into<String>,
    ) -> Result<Self, OrderExecutionError> {
        let order_worker = order_worker(order_ws_url, &credentials);
        Ok(Self {
            rest: BybitPrivateRest::new(credentials)
                .map_err(BybitPrivateRestError::into_prepare)?,
            order_worker,
            portfolio_margin: Arc::new(RwLock::new(None)),
            hedge_modes: Arc::new(HashMap::new()),
            instrument_kinds: Arc::new(HashMap::new()),
            leverage_by_symbol: Arc::new(RwLock::new(HashMap::new())),
            leverage_limits: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Loads account state and records each managed contract's execution mode and native kind.
    /// One-way perpetuals remain observable but cannot trade; dated delivery remains executable
    /// with its native one-way order mode. Request/protocol failures still abort.
    ///
    /// # Errors
    ///
    /// Returns a transport, rejection, or protocol error when Bybit account or position
    /// initialization cannot be completed.
    pub async fn initialize(mut self, instruments: &[String]) -> Result<Self, OrderExecutionError> {
        self.refresh_account_mode().await?;
        let mut modes = HashMap::new();
        let mut instrument_kinds = HashMap::new();
        for instrument in instruments {
            if instrument.trim().is_empty() {
                return Err(OrderExecutionError::InvalidOrder(
                    "Bybit initialization requires a non-empty instrument".into(),
                ));
            }
            if modes.contains_key(instrument) {
                continue;
            }
            // The settleCoin list can omit flat contracts; verify the exact symbol even when it
            // has no position. Publish modes only after every response has been validated.
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("category", "linear")
                .append_pair("symbol", instrument)
                .finish();
            let value = self.signed_prepare_get(POSITION_LIST_PATH, &query).await?;
            modes.insert(instrument.clone(), symbol_hedge_mode(&value, instrument)?);
            let metadata = self.public_get(INSTRUMENT_INFO_PATH, &query).await?;
            let item = metadata
                .pointer("/result/list")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find(|item| {
                        item.get("symbol").and_then(Value::as_str) == Some(instrument.as_str())
                    })
                })
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(format!(
                        "Bybit instrument-info response omitted requested symbol {instrument}"
                    ))
                })?;
            let kind =
                crate::market_data::shared::metadata::instrument_kind(item, MarketType::Futures)
                    .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
            instrument_kinds.insert(instrument.clone(), kind);
        }
        self.hedge_modes = Arc::new(modes);
        self.instrument_kinds = Arc::new(instrument_kinds);
        Ok(self)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BybitOrder<'a> {
    category: &'static str,
    symbol: &'a str,
    side: &'static str,
    order_type: &'static str,
    qty: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    time_in_force: Option<&'static str>,
    order_link_id: &'a str,
    position_idx: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    reduce_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_leverage: Option<u8>,
}

impl BybitFuturesOrderAdapter {
    async fn refresh_account_mode(&self) -> Result<(), OrderExecutionError> {
        let account = self.signed_prepare_get(ACCOUNT_INFO_PATH, "").await?;
        let margin_mode = account
            .pointer("/result/marginMode")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Bybit account info omitted marginMode".into())
            })?;
        *self.portfolio_margin.write().await = Some(margin_mode == "PORTFOLIO_MARGIN");

        let (primary_positions, secondary_positions) = tokio::try_join!(
            self.signed_prepare_get(
                POSITION_LIST_PATH,
                "category=linear&settleCoin=USDT&limit=200"
            ),
            self.signed_prepare_get(
                POSITION_LIST_PATH,
                "category=linear&settleCoin=USDC&limit=200"
            )
        )?;
        let mut leverage_by_symbol: HashMap<String, BybitLeverageState> = HashMap::new();
        for value in [&primary_positions, &secondary_positions] {
            for row in value
                .pointer("/result/list")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(symbol) = row.get("symbol").and_then(Value::as_str) else {
                    continue;
                };
                let position_idx = row.get("positionIdx").and_then(Value::as_u64);
                if let Some(leverage) = decimal(row, "leverage") {
                    let state = leverage_by_symbol.entry(symbol.to_owned()).or_default();
                    state.isolated_hedge = state.isolated_hedge
                        || matches!(position_idx, Some(1 | 2))
                            && row.get("tradeMode").and_then(Value::as_u64) == Some(1);
                    match position_idx {
                        Some(1) => state.buy = Some(leverage),
                        Some(2) => state.sell = Some(leverage),
                        _ => {
                            state.buy = Some(leverage);
                            state.sell = Some(leverage);
                        }
                    }
                }
            }
        }
        *self.leverage_by_symbol.write().await = leverage_by_symbol;
        Ok(())
    }

    fn position_index(&self, order: &SubmitOrder) -> Result<u8, OrderExecutionError> {
        if let Some(reason) = self.instrument_execution_block(&order.instrument) {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Bybit {} {reason}",
                order.instrument
            )));
        }
        if self.instrument_kind(&order.instrument) == InstrumentKind::Delivery {
            if order.position_side != PositionSide::OneWay {
                return Err(OrderExecutionError::InvalidOrder(
                    "Bybit dated linear delivery orders require one-way position side".into(),
                ));
            }
            return Ok(0);
        }
        OrderExecutionError::require_hedge_order(order)?;
        Ok(match order.position_side {
            PositionSide::Long => 1,
            PositionSide::Short => 2,
            PositionSide::OneWay => unreachable!("hedge order validated above"),
        })
    }

    async fn signed_prepare_get(
        &self,
        path: &str,
        query: &str,
    ) -> Result<Value, OrderExecutionError> {
        self.rest
            .signed_get(path, query)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit rejection"))
            .map_err(BybitPrivateRestError::into_prepare)
    }

    async fn signed_prepare_post(
        &self,
        path: &str,
        body: &Value,
        accepted_codes: &[i64],
    ) -> Result<Value, OrderExecutionError> {
        let body = body.to_string();
        self.rest
            .signed_post(path, &body)
            .await
            .and_then(|response| response.into_value(accepted_codes, "unknown Bybit rejection"))
            .map_err(BybitPrivateRestError::into_prepare)
    }

    async fn public_get(&self, path: &str, query: &str) -> Result<Value, OrderExecutionError> {
        let response = self
            .rest
            .client()
            .get(format!("{BASE_URL}{path}?{query}"))
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        normalize_prepare_response(response, &[]).await
    }

    async fn cached_leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        if let Some(limits) = self.leverage_limits.read().await.get(instrument).copied() {
            return Ok(limits);
        }
        self.fetch_leverage_limits(instrument).await
    }

    async fn fetch_leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        if instrument.trim().is_empty() {
            return Err(OrderExecutionError::InvalidOrder(
                "Bybit Futures leverage limits require an instrument".into(),
            ));
        }
        if self.portfolio_margin.read().await.is_none() {
            self.refresh_account_mode().await?;
        }
        if *self.portfolio_margin.read().await == Some(true) {
            return Err(OrderExecutionError::InvalidOrder(
                "Bybit Portfolio Margin does not support fixed leverage".into(),
            ));
        }
        let query = {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            serializer.append_pair("category", "linear");
            serializer.append_pair("symbol", instrument);
            serializer.finish()
        };
        let limits =
            parse_bybit_leverage_limits(&self.public_get(INSTRUMENT_INFO_PATH, &query).await?)?;
        self.leverage_limits
            .write()
            .await
            .insert(instrument.to_owned(), limits);
        Ok(limits)
    }

    fn instrument_kind(&self, instrument: &str) -> InstrumentKind {
        self.instrument_kinds
            .get(instrument)
            .copied()
            .unwrap_or(InstrumentKind::Perpetual)
    }
}

#[async_trait]
impl OrderPreparationPort for BybitFuturesOrderAdapter {
    fn instrument_execution_block(&self, instrument: &str) -> Option<&'static str> {
        match self.hedge_modes.get(instrument) {
            Some(_) if self.instrument_kind(instrument) == InstrumentKind::Delivery => None,
            Some(true) => None,
            Some(false) => Some(
                "合约为单向持仓，禁止下单；请在交易所切换为双向后，停用再启用账户合约产品以重新检查。",
            ),
            None => Some("合约尚未完成持仓模式初始化，请等待账户产品就绪。"),
        }
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        validate(&preparation.order)?;
        let order = &preparation.order;
        self.position_index(order)?;
        let fixed_leverage = preparation.leverage;
        if *self.portfolio_margin.read().await == Some(true) {
            if fixed_leverage.is_some() {
                return Err(OrderExecutionError::InvalidOrder(
                    "Bybit Portfolio Margin does not support fixed leverage".into(),
                ));
            }
        } else if let Some(leverage) = fixed_leverage {
            let limits = self.cached_leverage_limits(&order.instrument).await?;
            if !limits.contains(leverage) {
                return Err(OrderExecutionError::InvalidOrder(format!(
                    "Bybit leverage {leverage} is outside {}..={} (step {}) for {}",
                    limits.min, limits.max, limits.step, order.instrument
                )));
            }
            let state = self
                .leverage_by_symbol
                .read()
                .await
                .get(&order.instrument)
                .copied();
            if let Some((buy_leverage, sell_leverage)) =
                bybit_leverage_request(state, order.position_side, Some(leverage))
            {
                self.signed_prepare_post(
                    SET_LEVERAGE_PATH,
                    &serde_json::json!({
                        "category":"linear",
                        "symbol":order.instrument,
                        "buyLeverage":buy_leverage.normalize().to_string(),
                        "sellLeverage":sell_leverage.normalize().to_string(),
                    }),
                    &[LEVERAGE_NOT_MODIFIED_CODE],
                )
                .await
                .map_err(|error| error.during(&format!("设置杠杆 {}x", leverage.normalize())))?;
                self.leverage_by_symbol.write().await.insert(
                    order.instrument.clone(),
                    BybitLeverageState {
                        buy: Some(buy_leverage),
                        sell: Some(sell_leverage),
                        isolated_hedge: state.is_some_and(|state| state.isolated_hedge),
                    },
                );
            }
        }
        Ok(())
    }

    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        self.fetch_leverage_limits(instrument).await
    }
}

#[async_trait]
impl OrderExecutionPort for BybitFuturesOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        if !is_linear_market(order.market_type) {
            return Err(unsupported(order.market_type));
        }
        let position_idx = self.position_index(&order)?;
        let (req_id, frame) = ws_order_request(
            &order,
            position_idx,
            unix_millis().map_err(|error| {
                OrderExecutionError::Authentication(format!(
                    "Bybit order clock unavailable: {error:?}"
                ))
            })?,
        )?;
        let value = self
            .order_worker
            .request(req_id, frame)
            .await
            .map_err(|error| map_rpc_error(error, &order))?;
        let data = parse_order_create_response(&value, &order)?;
        let venue_order_id = data
            .get("orderId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::indeterminate(&order, "success response has no orderId")
            })?
            .to_owned();
        Ok(OrderAcknowledgement {
            venue: Venue::Bybit,
            market_type: order.market_type,
            instrument: order.instrument,
            venue_order_id,
            client_order_id: order.client_order_id,
            immediately_filled: Decimal::ZERO,
        })
    }
}

#[async_trait]
impl OrderRecoveryPort for BybitFuturesOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        list_open_orders(&self.rest, MarketType::Futures, "linear", instruments).await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let mut fields = vec![
            ("category", "linear".to_owned()),
            ("symbol", locator.instrument.clone()),
        ];
        if let Some(order_id) = locator.venue_order_id.as_deref() {
            fields.push(("orderId", order_id.to_owned()));
        } else {
            fields.push(("orderLinkId", locator.client_order_id.as_str().to_owned()));
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        let value = self.signed_get(QUERY_ORDER_PATH, &query, locator).await?;
        normalize_order_state(locator, &value)
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let mut body = serde_json::json!({
            "category": "linear",
            "symbol": locator.instrument,
        });
        if let Some(order_id) = locator.venue_order_id.as_deref() {
            body["orderId"] = Value::String(order_id.to_owned());
        } else {
            body["orderLinkId"] = Value::String(locator.client_order_id.to_string());
        }
        self.signed_post(CANCEL_ORDER_PATH, &body.to_string(), locator)
            .await?;
        self.query_order(locator).await
    }
}

#[async_trait]
impl ExecutionHistoryPort for BybitFuturesOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = validate_history(request, is_linear_market)?;
        let mut items = Vec::new();
        for (start, end) in windows(start_ms, end_ms) {
            let fields = [
                ("category", "linear".to_owned()),
                ("symbol", instrument.clone()),
                ("startTime", start.to_string()),
                ("endTime", end.to_string()),
            ];
            for row in cursor_rows(&self.rest, EXECUTIONS_PATH, &fields, 100).await? {
                if history_text(&row, "execType")? == "Funding" {
                    continue;
                }
                let fill = bybit_fill(&row, request, &instrument, "bybit_futures_history")?;
                if fill.timestamp_ns >= request.window.start_ns
                    && fill.timestamp_ns < request.window.end_ns
                {
                    items.push(fill);
                }
            }
        }
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let (instrument, start_ms, end_ms) = validate_history(request, is_linear_market)?;
        if self.instrument_kinds.get(&instrument) == Some(&InstrumentKind::Delivery) {
            return Ok(ExecutionHistoryPage {
                items: Vec::new(),
                next_cursor: None,
            });
        }
        let (base_coin, currency) = split_linear_symbol(&instrument)?;
        let mut items = Vec::new();
        for (start, end) in windows(start_ms, end_ms) {
            let fields = [
                ("accountType", "UNIFIED".to_owned()),
                ("category", "linear".to_owned()),
                ("baseCoin", base_coin.clone()),
                ("currency", currency.clone()),
                ("type", "SETTLEMENT".to_owned()),
                ("startTime", start.to_string()),
                ("endTime", end.to_string()),
            ];
            for row in cursor_rows(&self.rest, TRANSACTION_LOG_PATH, &fields, 50).await? {
                if history_text(&row, "symbol")? != instrument
                    || history_text(&row, "type")? != "SETTLEMENT"
                    || row.get("funding").is_none_or(Value::is_null)
                {
                    continue;
                }
                let timestamp_ns = millis_to_nanos(history_u64(&row, "transactionTime")?)?;
                if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                    continue;
                }
                items.push(FundingPayment {
                    account: request.account.clone(),
                    market_type: request.market_type,
                    instrument: instrument.clone(),
                    payment_id: funding_payment_id(&row)?.into(),
                    asset: history_text(&row, "currency")?.into(),
                    amount: history_decimal(&row, "funding")?,
                    timestamp_ns,
                    source: "bybit_futures_history".into(),
                });
            }
        }
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }
}

fn bybit_fill(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
    source: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = history_decimal(row, "execQty")?;
    Ok(TradeFill {
        account: request.account.clone(),
        market_type: request.market_type,
        instrument: instrument.into(),
        fill_id: history_text(row, "execId")?.into(),
        venue_order_id: history_text(row, "orderId")?.into(),
        client_order_id: row
            .get("orderLinkId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        signed_quantity: if history_text(row, "side")? == "Sell" {
            -quantity
        } else {
            quantity
        },
        price: history_decimal(row, "execPrice")?,
        fee_asset: Some(history_text(row, "feeCurrency")?.into()),
        fee: Some(-history_decimal(row, "execFee")?),
        liquidity: liquidity_role(row),
        cause: match history_text(row, "execType")? {
            "BustTrade" => AccountOrderCause::Liquidation,
            "AdlTrade" => AccountOrderCause::AutoDeleveraging,
            _ => AccountOrderCause::Regular,
        },
        timestamp_ns: millis_to_nanos(history_u64(row, "execTime")?)?,
        source: source.into(),
    })
}

fn split_linear_symbol(instrument: &str) -> Result<(String, String), AccountDataError> {
    for quote in ["USDT", "USDC"] {
        if let Some(base) = instrument
            .strip_suffix(quote)
            .filter(|value| !value.is_empty())
        {
            return Ok((base.into(), quote.into()));
        }
    }
    Err(AccountDataError::InvalidRequest(format!(
        "Bybit linear symbol {instrument} has no USDT/USDC quote"
    )))
}

fn history_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Bybit history omitted string field {field}"))
    })
}

fn history_decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    history_text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!("Bybit history has invalid decimal field {field}"))
    })
}

fn history_u64(row: &Value, field: &str) -> Result<u64, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Bybit history has invalid integer field {field}"))
        })
}

impl BybitFuturesOrderAdapter {
    async fn signed_get(
        &self,
        path: &str,
        query: &str,
        locator: &OrderLocator,
    ) -> Result<Value, OrderExecutionError> {
        self.rest
            .signed_get(path, query)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit recovery rejection"))
            .map_err(|error| error.into_recovery(locator))
    }

    async fn signed_post(
        &self,
        path: &str,
        body: &str,
        locator: &OrderLocator,
    ) -> Result<Value, OrderExecutionError> {
        self.rest
            .signed_post(path, body)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit recovery rejection"))
            .map_err(|error| error.into_recovery(locator))
    }
}

async fn normalize_prepare_response(
    response: reqwest::Response,
    accepted_codes: &[i64],
) -> Result<Value, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        OrderExecutionError::Protocol(format!("invalid Bybit JSON response: {error}"))
    })?;
    let code = value.get("retCode").and_then(Value::as_i64).unwrap_or(-1);
    if (200..300).contains(&status) && (code == 0 || accepted_codes.contains(&code)) {
        return Ok(value);
    }
    Err(OrderExecutionError::rejected(
        status,
        code.to_string(),
        value
            .get("retMsg")
            .and_then(Value::as_str)
            .unwrap_or("unknown Bybit rejection"),
    ))
}

fn order_body(order: &SubmitOrder, position_idx: u8) -> Result<String, OrderExecutionError> {
    let market = order.order_type == OrderType::Market;
    serde_json::to_string(&BybitOrder {
        category: "linear",
        symbol: &order.instrument,
        side: match order.side {
            OrderSide::Buy => "Buy",
            OrderSide::Sell => "Sell",
        },
        order_type: if market { "Market" } else { "Limit" },
        qty: order.quantity.normalize().to_string(),
        price: (!market).then(|| order.limit_price.normalize().to_string()),
        time_in_force: (!market).then_some(match order.time_in_force {
            TimeInForce::Gtc => "GTC",
            TimeInForce::Ioc => "IOC",
            TimeInForce::Fok => "FOK",
            TimeInForce::PostOnly => "PostOnly",
        }),
        order_link_id: order.client_order_id.as_str(),
        position_idx,
        reduce_only: Some(order.reduce_only),
        is_leverage: None,
    })
    .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))
}

fn ws_order_request(
    order: &SubmitOrder,
    position_idx: u8,
    timestamp: u64,
) -> Result<(String, String), OrderExecutionError> {
    let req_id = order.client_order_id.to_string();
    let args: Value = serde_json::from_str(&order_body(order, position_idx)?)
        .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
    Ok((
        req_id.clone(),
        order_create_frame(&req_id, timestamp, &args),
    ))
}

fn symbol_hedge_mode(value: &Value, instrument: &str) -> Result<bool, OrderExecutionError> {
    let rows = value
        .pointer("/result/list")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Bybit position response omitted result.list".into())
        })?;
    let mut mode = None;
    for row in rows
        .iter()
        .filter(|row| row.get("symbol").and_then(Value::as_str) == Some(instrument))
    {
        let hedge = match row.get("positionIdx").and_then(Value::as_u64) {
            Some(1 | 2) => true,
            Some(0) => false,
            _ => {
                return Err(OrderExecutionError::Protocol(
                    "Bybit position response has invalid positionIdx".into(),
                ));
            }
        };
        if mode
            .replace(hedge)
            .is_some_and(|previous| previous != hedge)
        {
            return Err(OrderExecutionError::Protocol(
                "Bybit position response contains conflicting position modes".into(),
            ));
        }
    }
    mode.ok_or_else(|| {
        OrderExecutionError::Protocol(format!(
            "Bybit position response omitted requested symbol {instrument}"
        ))
    })
}

fn bybit_leverage_matches(
    state: Option<BybitLeverageState>,
    position_side: PositionSide,
    desired: Decimal,
) -> bool {
    let Some(state) = state else {
        return false;
    };
    if state.isolated_hedge {
        match position_side {
            PositionSide::Long => state.buy == Some(desired),
            PositionSide::Short => state.sell == Some(desired),
            PositionSide::OneWay => state.buy == Some(desired) && state.sell == Some(desired),
        }
    } else {
        state.buy == Some(desired) && state.sell == Some(desired)
    }
}

fn bybit_leverage_values(
    state: Option<BybitLeverageState>,
    position_side: PositionSide,
    desired: Decimal,
) -> (Decimal, Decimal) {
    let Some(state) = state.filter(|state| state.isolated_hedge) else {
        return (desired, desired);
    };
    match position_side {
        PositionSide::Long => (desired, state.sell.unwrap_or(desired)),
        PositionSide::Short => (state.buy.unwrap_or(desired), desired),
        PositionSide::OneWay => (desired, desired),
    }
}

fn bybit_leverage_request(
    state: Option<BybitLeverageState>,
    position_side: PositionSide,
    desired: Option<Decimal>,
) -> Option<(Decimal, Decimal)> {
    let desired = desired?;
    (!bybit_leverage_matches(state, position_side, desired))
        .then(|| bybit_leverage_values(state, position_side, desired))
}

fn parse_bybit_leverage_limits(value: &Value) -> Result<LeverageLimits, OrderExecutionError> {
    let filter = value
        .pointer("/result/list/0/leverageFilter")
        .ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Bybit instruments-info response omitted leverageFilter".into(),
            )
        })?;
    let limits = LeverageLimits {
        min: required_decimal(filter, "minLeverage")?,
        max: required_decimal(filter, "maxLeverage")?,
        step: required_decimal(filter, "leverageStep")?,
    };
    if !limits.is_valid() {
        return Err(OrderExecutionError::Protocol(
            "Bybit leverageFilter contains invalid limits".into(),
        ));
    }
    Ok(limits)
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, OrderExecutionError> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_f64().map(|value| value.to_string()))
                .or_else(|| value.as_i64().map(|value| value.to_string()))
                .or_else(|| value.as_u64().map(|value| value.to_string()))
        })
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Bybit response omitted decimal {field}"))
        })
}

fn validate(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Bybit {
        return Err(OrderExecutionError::InvalidOrder(
            "Bybit adapter received an order for another venue".into(),
        ));
    }
    if !is_linear_market(order.market_type) {
        return Err(unsupported(order.market_type));
    }
    Ok(())
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Bybit || locator.instrument.trim().is_empty() {
        return Err(OrderExecutionError::InvalidOrder(
            "Bybit order locator has another venue or an empty instrument".into(),
        ));
    }
    if !is_linear_market(locator.market_type) {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: "bybit",
        market_type: market_type.as_str(),
        detail: "this Adapter only accepts swap and linear-futures market types",
    }
}

const fn is_linear_market(market_type: MarketType) -> bool {
    matches!(
        market_type,
        MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
    )
}

fn normalize_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let row = value
        .pointer("/result/list")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .ok_or_else(|| OrderExecutionError::InvalidOrder("Bybit query returned no order".into()))?;
    let status = match row.get("orderStatus").and_then(Value::as_str) {
        Some("New" | "Untriggered" | "Triggered") => OrderStatus::Open,
        Some("PartiallyFilled") => OrderStatus::PartiallyFilled,
        Some("Filled") => OrderStatus::Filled,
        Some("Cancelled" | "Deactivated" | "PartiallyFilledCanceled") => OrderStatus::Cancelled,
        Some("Rejected") => OrderStatus::Rejected,
        Some(other) => {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "unknown Bybit order status {other}"
            )));
        }
        None => OrderStatus::Pending,
    };
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: row
            .get("orderId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        status,
        requested_quantity: crate::shared::private::order_quantity(row, "qty")?,
        filled_quantity: crate::shared::private::order_quantity(row, "cumExecQty")?,
        average_fill_price: decimal(row, "avgPrice").filter(|price| !price.is_zero()),
        source_version: row
            .get("updatedTime")
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok()),
        observed_at_ns: unix_nanos(),
    })
}

fn decimal(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
}

fn unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::private::sign_payload;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::{
        Once,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncRead, AsyncWrite};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

    fn sample_order(market_type: MarketType) -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Bybit,
            market_type,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("futures-isolation").unwrap(),
        }
    }

    fn linear_order(
        client_order_id: &str,
        side: OrderSide,
        position_side: PositionSide,
        reduce_only: bool,
    ) -> SubmitOrder {
        let mut order = sample_order(MarketType::Futures);
        order.client_order_id = arb_domain::ClientOrderId::new(client_order_id).unwrap();
        order.side = side;
        order.position_side = position_side;
        order.reduce_only = reduce_only;
        order
    }

    fn install_rustls_provider() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
    }

    async fn next_text<S>(socket: &mut WebSocketStream<S>) -> Value
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(payload) => socket
                    .send(Message::Pong(payload))
                    .await
                    .expect("fake Bybit server should answer pings"),
                Message::Binary(bytes) => return serde_json::from_slice(&bytes).unwrap(),
                Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(frame) => panic!("unexpected close: {frame:?}"),
            }
        }
    }

    async fn accept_auth<S>(socket: &mut WebSocketStream<S>)
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let auth = next_text(socket).await;
        assert_eq!(auth["op"], "auth");
        let expires = auth["args"][1].as_u64().unwrap();
        let signature = auth["args"][2].as_str().unwrap();
        assert_eq!(auth["args"][0], "key");
        assert_eq!(
            signature,
            sign_payload("secret", &format!("GET/realtime{expires}")).unwrap()
        );
        let req_id = auth["reqId"].as_str().unwrap();
        socket
            .send(Message::Text(
                serde_json::json!({"reqId": req_id, "retCode": 0, "retMsg": "OK", "op": "auth"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
    }

    fn ws_adapter(url: String) -> BybitFuturesOrderAdapter {
        let mut adapter = BybitFuturesOrderAdapter::with_order_ws_url(
            BybitCredentials::new("key", "secret"),
            url,
        )
        .unwrap();
        adapter.hedge_modes = Arc::new(HashMap::from([(String::from("BTCUSDT"), true)]));
        adapter
    }

    #[test]
    fn exact_symbol_mode_distinguishes_flat_hedge_one_way_and_invalid_responses() {
        for rows in [
            serde_json::json!([{"symbol":"BTCUSDT", "positionIdx":1, "size":"0"}, {"symbol":"BTCUSDT", "positionIdx":2, "size":"0"}]),
            serde_json::json!([{"symbol":"BTCUSDT", "positionIdx":2, "size":"3"}]),
        ] {
            assert!(
                symbol_hedge_mode(&serde_json::json!({"result":{"list":rows}}), "BTCUSDT").unwrap()
            );
        }
        assert!(
            !symbol_hedge_mode(
                &serde_json::json!({"result":{"list":[{"symbol":"BTCUSDT", "positionIdx":0}]}}),
                "BTCUSDT",
            )
            .unwrap()
        );
        for rows in [
            serde_json::json!([{"symbol":"BTCUSDT", "positionIdx":0}, {"symbol":"BTCUSDT", "positionIdx":1}]),
            serde_json::json!([{"symbol":"ETHUSDT", "positionIdx":1}]),
            serde_json::json!([{"symbol":"BTCUSDT"}]),
            serde_json::json!([]),
        ] {
            assert!(
                symbol_hedge_mode(&serde_json::json!({"result":{"list":rows}}), "BTCUSDT").is_err()
            );
        }
    }

    #[tokio::test]
    async fn one_way_contract_does_not_block_hedge_contract_or_become_executable() {
        let (status, _) = tokio::sync::mpsc::channel(1);
        let _bootstrap = crate::market_data::futures::new(status);
        let mut adapter =
            BybitFuturesOrderAdapter::new(BybitCredentials::new("test", "test")).unwrap();
        let mut modes = HashMap::new();
        for (symbol, idx) in [("BTCUSDT", 1), ("TUSDT", 0)] {
            modes.insert(symbol.into(), symbol_hedge_mode(
                &serde_json::json!({"result":{"list":[{"symbol":symbol,"positionIdx":idx,"size":"0"}]}}),
                symbol,
            ).unwrap());
        }
        adapter.hedge_modes = Arc::new(modes);
        let mut order = sample_order(MarketType::Futures);
        order.position_side = PositionSide::Long;
        assert_eq!(adapter.position_index(&order).unwrap(), 1);
        assert!(adapter.instrument_execution_block("BTCUSDT").is_none());
        assert!(adapter.instrument_execution_block("UNKNOWNUSDT").is_some());
        order.instrument = "TUSDT".into();
        for (side, reducing) in [(OrderSide::Buy, false), (OrderSide::Sell, true)] {
            order.side = side;
            order.reduce_only = reducing;
            let preparation = PrepareOrder {
                order: order.clone(),
                current_quantity: Decimal::ONE,
                leverage: None,
                quantity_step: None,
                min_quantity: None,
                min_notional: None,
            };
            // Both entry points reject locally: this test must never issue an HTTP request.
            for error in [
                adapter.prepare_order(&preparation).await.unwrap_err(),
                adapter.submit_order(order.clone()).await.unwrap_err(),
            ] {
                assert!(matches!(error, OrderExecutionError::InvalidOrder(_)));
                assert!(error.to_string().contains("单向持仓"));
            }
        }
        // A newly verified snapshot replaces the old restriction; it does not change exchange mode.
        Arc::make_mut(&mut adapter.hedge_modes).insert("TUSDT".into(), true);
        assert_eq!(adapter.position_index(&order).unwrap(), 1);
    }

    #[tokio::test]
    async fn delivery_contract_uses_one_way_position_index() {
        let (status, _) = tokio::sync::mpsc::channel(1);
        let _bootstrap = crate::market_data::futures::new(status);
        let mut adapter =
            BybitFuturesOrderAdapter::new(BybitCredentials::new("test", "test")).unwrap();
        adapter.hedge_modes = Arc::new(HashMap::from([(String::from("BTCUSDT-30JUN27"), false)]));
        adapter.instrument_kinds = Arc::new(HashMap::from([(
            String::from("BTCUSDT-30JUN27"),
            InstrumentKind::Delivery,
        )]));
        let mut order = sample_order(MarketType::Futures);
        order.instrument = "BTCUSDT-30JUN27".into();
        order.position_side = PositionSide::OneWay;
        assert_eq!(adapter.position_index(&order).unwrap(), 0);
        assert!(
            adapter
                .instrument_execution_block(&order.instrument)
                .is_none()
        );
        let body: Value = serde_json::from_str(&order_body(&order, 0).unwrap()).unwrap();
        assert_eq!(body["positionIdx"], 0);
        // Delivery has no periodic funding bill; its dated symbol must not reach the perpetual
        // USDT/USDC suffix parser or trigger a private funding-history request.
        let funding = adapter
            .fetch_fundings(&ExecutionHistoryQuery {
                account: arb_domain::AccountScope {
                    venue: Venue::Bybit,
                    account_id: "fixture".into(),
                },
                market_type: MarketType::Futures,
                instrument: Some(order.instrument),
                window: arb_domain::HistoryWindow {
                    start_ns: 1_000_000_000,
                    end_ns: 2_000_000_000,
                },
                cursor: None,
                limit: 100,
            })
            .await
            .unwrap();
        assert!(funding.items.is_empty());
    }

    #[tokio::test]
    async fn hedge_orders_keep_position_index_and_explicit_reduce_only() {
        let (status, _) = tokio::sync::mpsc::channel(1);
        let _bootstrap = crate::market_data::futures::new(status);
        let mut adapter =
            BybitFuturesOrderAdapter::new(BybitCredentials::new("test", "test")).unwrap();
        let mut unverified = sample_order(MarketType::Futures);
        unverified.position_side = PositionSide::Long;
        assert!(
            adapter
                .position_index(&unverified)
                .unwrap_err()
                .to_string()
                .contains("初始化")
        );
        let preparation = PrepareOrder {
            order: unverified.clone(),
            current_quantity: Decimal::ZERO,
            leverage: None,
            quantity_step: None,
            min_quantity: None,
            min_notional: None,
        };
        assert!(
            adapter
                .prepare_order(&preparation)
                .await
                .unwrap_err()
                .to_string()
                .contains("初始化")
        );
        assert!(
            adapter
                .submit_order(unverified.clone())
                .await
                .unwrap_err()
                .to_string()
                .contains("初始化")
        );
        Arc::make_mut(&mut adapter.hedge_modes).insert("BTCUSDT".into(), true);
        unverified.instrument = "ETHUSDT".into();
        assert!(
            adapter
                .position_index(&unverified)
                .unwrap_err()
                .to_string()
                .contains("初始化")
        );
        for (side, position_side, reduce_only, expected_idx, expected_side) in [
            (OrderSide::Buy, PositionSide::Long, false, 1, "Buy"),
            (OrderSide::Sell, PositionSide::Long, true, 1, "Sell"),
            (OrderSide::Sell, PositionSide::Short, false, 2, "Sell"),
            (OrderSide::Buy, PositionSide::Short, true, 2, "Buy"),
        ] {
            let mut order = sample_order(MarketType::Futures);
            order.side = side;
            order.position_side = position_side;
            order.reduce_only = reduce_only;
            let idx = adapter.position_index(&order).unwrap();
            let body: Value = serde_json::from_str(&order_body(&order, idx).unwrap()).unwrap();
            assert_eq!(body["positionIdx"], expected_idx);
            assert_eq!(body["side"], expected_side);
            assert_eq!(body["reduceOnly"], reduce_only);
            order.reduce_only = !reduce_only;
            assert!(adapter.position_index(&order).is_err());
        }
        assert!(
            adapter
                .position_index(&sample_order(MarketType::Futures))
                .is_err()
        );
    }

    #[test]
    fn rejects_spot_orders_before_network_io() {
        assert!(matches!(
            validate(&sample_order(MarketType::Spot)),
            Err(OrderExecutionError::UnsupportedMarket { .. })
        ));
    }

    #[test]
    fn market_payload_omits_limit_fields_and_keeps_hedge_position_index() {
        let mut order = sample_order(MarketType::Futures);
        order.order_type = OrderType::Market;
        order.position_side = PositionSide::Short;
        order.reduce_only = true;
        let payload: Value = serde_json::from_str(&order_body(&order, 2).unwrap()).unwrap();
        assert_eq!(payload["orderType"], "Market");
        assert_eq!(payload["qty"], "1");
        assert_eq!(payload["positionIdx"], 2);
        assert_eq!(payload["reduceOnly"], true);
        assert!(payload.get("price").is_none());
        assert!(payload.get("timeInForce").is_none());
    }

    #[tokio::test]
    async fn places_linear_open_and_close_on_authenticated_ws() {
        install_rustls_provider();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            accept_auth(&mut socket).await;
            for (client_order_id, side, position_idx, reduce_only) in [
                ("futures-open", "Buy", 1, false),
                ("futures-close", "Sell", 1, true),
            ] {
                let request = next_text(&mut socket).await;
                assert_eq!(request["op"], "order.create");
                assert_eq!(request["args"][0]["category"], "linear");
                assert_eq!(request["args"][0]["side"], side);
                assert_eq!(request["args"][0]["positionIdx"], position_idx);
                assert_eq!(request["args"][0]["reduceOnly"], reduce_only);
                assert_eq!(request["args"][0]["orderLinkId"], client_order_id);
                let req_id = request["reqId"].as_str().unwrap();
                socket
                    .send(Message::Text(
                        serde_json::json!({
                            "reqId": req_id,
                            "retCode": 0,
                            "retMsg": "OK",
                            "op": "order.create",
                            "data": {"orderId": client_order_id, "orderLinkId": client_order_id}
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
            }
        });
        let adapter = ws_adapter(format!("ws://{address}"));
        let open = linear_order("futures-open", OrderSide::Buy, PositionSide::Long, false);
        let acknowledgement = adapter.submit_order(open).await.unwrap();
        assert_eq!(acknowledgement.venue_order_id, "futures-open");
        let close = linear_order("futures-close", OrderSide::Sell, PositionSide::Long, true);
        let acknowledgement = adapter.submit_order(close).await.unwrap();
        assert_eq!(acknowledgement.venue_order_id, "futures-close");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn sent_linear_order_disconnect_is_indeterminate_and_not_replayed() {
        install_rustls_provider();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let observed_requests = requests.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            accept_auth(&mut socket).await;
            let request = next_text(&mut socket).await;
            assert_eq!(request["op"], "order.create");
            observed_requests.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        });
        let adapter = ws_adapter(format!("ws://{address}"));
        let order = linear_order(
            "futures-disconnect",
            OrderSide::Buy,
            PositionSide::Long,
            false,
        );
        let error = adapter.submit_order(order).await.unwrap_err();
        assert!(matches!(
            error,
            OrderExecutionError::Indeterminate { client_order_id, .. }
                if client_order_id == "futures-disconnect"
        ));
        server.await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn normalizes_filled_order_state() {
        let locator = OrderLocator {
            venue: Venue::Bybit,
            market_type: MarketType::Futures,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({"result": {"list": [{
                "orderId": "42", "orderStatus": "Filled", "qty": "2",
                "cumExecQty": "2", "avgPrice": "100", "updatedTime": "12"
            }]}}),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Filled);
        assert_eq!(state.average_fill_price, Some(Decimal::new(100, 0)));
    }

    #[test]
    fn explicit_leverage_updates_only_selected_isolated_hedge_side() {
        let state = BybitLeverageState {
            buy: Some(Decimal::from(25_u32)),
            sell: Some(Decimal::from(50_u32)),
            isolated_hedge: true,
        };
        assert_eq!(
            bybit_leverage_request(Some(state), PositionSide::Long, Some(Decimal::ONE)),
            Some((Decimal::ONE, Decimal::from(50_u32)))
        );
        assert_eq!(
            bybit_leverage_request(
                Some(state),
                PositionSide::Short,
                Some(Decimal::from(25_u32))
            ),
            Some((Decimal::from(25_u32), Decimal::from(25_u32)))
        );
        assert_eq!(
            bybit_leverage_request(
                Some(state),
                PositionSide::Short,
                Some(Decimal::from(50_u32))
            ),
            None
        );
        assert_eq!(
            bybit_leverage_request(Some(state), PositionSide::Long, None),
            None
        );
    }

    #[test]
    fn parses_exchange_leverage_filter() {
        assert_eq!(
            parse_bybit_leverage_limits(&serde_json::json!({"result":{"list":[{
                "leverageFilter":{"minLeverage":"1","maxLeverage":"50","leverageStep":"0.01"}
            }]}}))
            .unwrap(),
            LeverageLimits {
                min: Decimal::ONE,
                max: Decimal::from(50_u32),
                step: Decimal::new(1, 2),
            }
        );
    }
}
