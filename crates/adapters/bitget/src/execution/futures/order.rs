//! 在 Bitget 执行域实现 Futures 的准备、提交、恢复和执行历史端口。
//! 签名 Classic/Unified REST 调用接收统一订单，并输出确认、状态、成交、资金费和杠杆数据。
//! 初始化按受管 instrument 检查 Classic 产品类别及 UTA 全局模式，恢复初始化只加载路由缓存而不要求双向持仓；任一校验失败都不会写入运行时缓存。
//! 准备与提交只接受交易所已处于双向持仓且订单显式声明 Long/Short；模式检查不会修改账户配置。
//! 本模块不推送账户事件、不轮询公开行情，也不实现 Spot 订单语义。
use crate::diagnostics::account::{BitgetAccountMode, BitgetConnectionDiagnosticsAdapter};
use crate::execution::open_orders;
use crate::shared::private::{
    BitgetCredentials, BitgetPrivateResponse, BitgetPrivateRest, BitgetPrivateRestError,
};
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LeverageLimits,
    LiquidityRole, MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState,
    OrderStatus, PositionSide, PrepareOrder, SubmitOrder, TimeInForce, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::{OnceCell, RwLock};

const BASE_URL: &str = "https://api.bitget.com";
const CLASSIC_CONTRACTS_PATH: &str = "/api/v2/mix/market/contracts";
const CLASSIC_ACCOUNT_PATH: &str = "/api/v2/mix/account/account";
const CLASSIC_POSITIONS_PATH: &str = "/api/v2/mix/position/all-position";
const CLASSIC_LEVERAGE_PATH: &str = "/api/v2/mix/account/set-leverage";
const CLASSIC_ORDER_PATH: &str = "/api/v2/mix/order/place-order";
const CLASSIC_ORDER_DETAIL_PATH: &str = "/api/v2/mix/order/detail";
const CLASSIC_CANCEL_PATH: &str = "/api/v2/mix/order/cancel-order";
const UTA_SETTINGS_PATH: &str = "/api/v3/account/settings";
const UTA_INSTRUMENTS_PATH: &str = "/api/v3/market/instruments";
const UTA_POSITIONS_PATH: &str = "/api/v3/position/current-position";
const UTA_LEVERAGE_PATH: &str = "/api/v3/account/set-leverage";
const UTA_ORDER_PATH: &str = "/api/v3/trade/place-order";
const UTA_ORDER_DETAIL_PATH: &str = "/api/v3/trade/order-info";
const UTA_CANCEL_PATH: &str = "/api/v3/trade/cancel-order";
const CLASSIC_FILLS_PATH: &str = "/api/v2/mix/order/fill-history";
const CLASSIC_BILLS_PATH: &str = "/api/v2/mix/account/bill";
const UTA_FILLS_PATH: &str = "/api/v3/trade/fills";
const UTA_FINANCIAL_PATH: &str = "/api/v3/account/financial-records";
const HISTORY_WINDOW_MS: u64 = 604_800_000;
const HISTORY_LIMIT: usize = 100;
const FUNDING_TYPES: [&str; 4] = [
    "CONTRACT_MAIN_SETTLE_FEE_USER_IN",
    "CONTRACT_MAIN_SETTLE_FEE_USER_OUT",
    "MARGIN_SETTLE_FEE_USER_IN",
    "MARGIN_SETTLE_FEE_USER_OUT",
];

#[derive(Debug)]
enum BitgetFuturesRuntime {
    Classic {
        hedge_by_product: HashMap<String, bool>,
        margin_by_symbol: RwLock<HashMap<String, String>>,
        leverage_by_symbol: RwLock<HashMap<(String, PositionSide), Decimal>>,
    },
    Unified {
        hedge_mode: bool,
        margin_by_symbol: RwLock<HashMap<String, String>>,
        leverage_by_symbol: RwLock<HashMap<(String, PositionSide), Decimal>>,
    },
}

struct ClassicHistoryRequest<'a> {
    path: &'a str,
    list_field: &'a str,
    cursor_field: &'a str,
    instrument: &'a str,
    start_ms: u64,
    end_ms: u64,
    extra: &'a [(&'a str, &'a str)],
}

#[derive(Clone)]
pub struct BitgetFuturesOrderAdapter {
    rest: BitgetPrivateRest,
    runtime: Arc<OnceCell<BitgetFuturesRuntime>>,
    leverage_limits: Arc<RwLock<HashMap<String, LeverageLimits>>>,
}

impl BitgetFuturesOrderAdapter {
    /// Builds the `arbitern` Bitget Futures product. Call [`Self::initialize`] before registering it.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error if the HTTP client cannot be built.
    pub fn new(credentials: BitgetCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            rest: BitgetPrivateRest::new(credentials)
                .map_err(BitgetPrivateRestError::into_order)?,
            runtime: Arc::new(OnceCell::new()),
            leverage_limits: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Captures the same account mode, position mode, margin mode and current leverage state as
    /// `arbitern`'s product `create()` path, then validates every managed product category.
    ///
    /// `instruments` is the static instrument scope owned by this account product. Classic
    /// position mode is checked only for categories present in that scope; UTA position mode is
    /// account-wide.
    ///
    /// # Errors
    ///
    /// Preserves Bitget protocol and authentication failures.
    pub async fn initialize(self, instruments: &[String]) -> Result<Self, OrderExecutionError> {
        let runtime = self.load_runtime().await?;
        validate_runtime(&runtime, instruments)?;
        self.set_runtime(runtime)?;
        Ok(self)
    }

    /// Loads the Classic/UTA route and caches the account state needed by recovery operations.
    ///
    /// Recovery may inspect or cancel existing orders while an account is in one-way mode, so it
    /// deliberately skips the normal dual-side initialization gate.  [`Self::prepare_order`] and
    /// [`Self::submit_order`] retain their independent hedge-mode checks.
    ///
    /// # Errors
    ///
    /// Preserves Bitget protocol and authentication failures, and rejects duplicate
    /// initialization just like [`Self::initialize`].
    pub async fn initialize_recovery(self) -> Result<Self, OrderExecutionError> {
        let runtime = self.load_runtime().await?;
        self.set_runtime(runtime)?;
        Ok(self)
    }

    fn set_runtime(&self, runtime: BitgetFuturesRuntime) -> Result<(), OrderExecutionError> {
        self.runtime.set(runtime).map_err(|_| {
            OrderExecutionError::InvalidOrder(
                "Bitget Futures execution product was initialized more than once".into(),
            )
        })
    }

    fn runtime(&self) -> Result<&BitgetFuturesRuntime, OrderExecutionError> {
        require_initialized_runtime(&self.runtime)
    }

    async fn load_runtime(&self) -> Result<BitgetFuturesRuntime, OrderExecutionError> {
        let mode = BitgetConnectionDiagnosticsAdapter::new(self.rest.credentials().clone())
            .map_err(|error| OrderExecutionError::Authentication(error.to_string()))?
            .account_mode()
            .await
            .map_err(OrderExecutionError::from_account_error)?;
        match mode {
            BitgetAccountMode::Classic => self.load_classic_runtime().await,
            BitgetAccountMode::Unified => self.load_unified_runtime().await,
        }
    }

    async fn load_classic_runtime(&self) -> Result<BitgetFuturesRuntime, OrderExecutionError> {
        let mut hedge_by_product = HashMap::new();
        let mut margin_by_symbol = HashMap::new();
        let mut leverage_by_symbol = HashMap::new();
        for (product_type, symbol, margin_coin) in [
            ("USDT-FUTURES", "BTCUSDT", "USDT"),
            ("USDC-FUTURES", "BTCPERP", "USDC"),
        ] {
            let account = self
                .signed_get(
                    CLASSIC_ACCOUNT_PATH,
                    &query(&[
                        ("productType", product_type),
                        ("symbol", symbol),
                        ("marginCoin", margin_coin),
                    ]),
                )
                .await?;
            let data = data_object(&account, "Bitget classic account")?;
            let hedge = parse_position_mode(data, "posMode", "Bitget classic account")?;
            hedge_by_product.insert(product_type.to_owned(), hedge);
            if let Some(margin_mode) = text(data, "marginMode") {
                margin_by_symbol.insert(symbol.to_owned(), margin_mode.to_owned());
            }
            let positions = self
                .signed_get(
                    CLASSIC_POSITIONS_PATH,
                    &query(&[("productType", product_type)]),
                )
                .await?;
            let hedge = classic_hedge_mode(&hedge_by_product, product_type)?;
            for row in data_array(&positions, "Bitget classic positions")? {
                let Some(symbol) = text(row, "symbol") else {
                    continue;
                };
                let margin_mode = text(row, "marginMode");
                if let Some(margin_mode) = margin_mode {
                    margin_by_symbol.insert(symbol.to_owned(), margin_mode.to_owned());
                }
                if let Some(leverage) = decimal(row, &["leverage"]) {
                    let side = cache_leverage_side(hedge, margin_mode, leverage_position_side(row));
                    leverage_by_symbol.insert((symbol.to_owned(), side), leverage);
                }
            }
        }
        Ok(BitgetFuturesRuntime::Classic {
            hedge_by_product,
            margin_by_symbol: RwLock::new(margin_by_symbol),
            leverage_by_symbol: RwLock::new(leverage_by_symbol),
        })
    }

    async fn load_unified_runtime(&self) -> Result<BitgetFuturesRuntime, OrderExecutionError> {
        let settings = self.signed_get(UTA_SETTINGS_PATH, "").await?;
        let data = data_object(&settings, "Bitget UTA settings")?;
        if text(data, "accountMode") != Some("unified") {
            return Err(OrderExecutionError::Protocol(
                "Bitget UTA settings changed during product initialization".into(),
            ));
        }
        let hedge_mode = parse_position_mode(data, "holdMode", "Bitget UTA settings")?;
        let mut margin_by_symbol = HashMap::new();
        let mut leverage_by_symbol = HashMap::new();
        if let Some(rows) = data.get("symbolConfigList").and_then(Value::as_array) {
            for row in rows {
                let Some(symbol) = text(row, "symbol") else {
                    continue;
                };
                let margin_mode = text(row, "marginMode");
                if let Some(margin_mode) = margin_mode {
                    margin_by_symbol.insert(symbol.to_owned(), margin_mode.to_owned());
                }
                let side =
                    cache_leverage_side(hedge_mode, margin_mode, leverage_position_side(row));
                if let Some(leverage) = decimal(row, &["longLeverage"]) {
                    leverage_by_symbol.insert((symbol.to_owned(), PositionSide::Long), leverage);
                }
                if let Some(leverage) = decimal(row, &["shortLeverage"]) {
                    leverage_by_symbol.insert((symbol.to_owned(), PositionSide::Short), leverage);
                }
                if let Some(leverage) = decimal(row, &["leverage"]) {
                    leverage_by_symbol.insert((symbol.to_owned(), side), leverage);
                }
            }
        }
        for category in ["USDT-FUTURES", "USDC-FUTURES"] {
            let positions = self
                .signed_get(UTA_POSITIONS_PATH, &query(&[("category", category)]))
                .await?;
            for row in data_list_array(&positions, "Bitget UTA positions")? {
                let Some(symbol) = text(row, "symbol") else {
                    continue;
                };
                let margin_mode = text(row, "marginMode");
                if let Some(margin_mode) = margin_mode {
                    margin_by_symbol.insert(symbol.to_owned(), margin_mode.to_owned());
                }
                if let Some(leverage) = decimal(row, &["leverage"]) {
                    let side =
                        cache_leverage_side(hedge_mode, margin_mode, leverage_position_side(row));
                    leverage_by_symbol.insert((symbol.to_owned(), side), leverage);
                }
            }
        }
        Ok(BitgetFuturesRuntime::Unified {
            hedge_mode,
            margin_by_symbol: RwLock::new(margin_by_symbol),
            leverage_by_symbol: RwLock::new(leverage_by_symbol),
        })
    }

    async fn classic_margin_mode(
        &self,
        symbol: &str,
        product_type: &str,
        margin_coin: &str,
        cache: &RwLock<HashMap<String, String>>,
    ) -> Result<String, OrderExecutionError> {
        if let Some(mode) = cache.read().await.get(symbol).cloned() {
            return Ok(mode);
        }
        let value = self
            .signed_get(
                CLASSIC_ACCOUNT_PATH,
                &query(&[
                    ("productType", product_type),
                    ("symbol", symbol),
                    ("marginCoin", margin_coin),
                ]),
            )
            .await?;
        let mode = text(data_object(&value, "Bitget classic account")?, "marginMode")
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Bitget classic account omitted marginMode".into())
            })?
            .to_owned();
        cache.write().await.insert(symbol.to_owned(), mode.clone());
        Ok(mode)
    }

    async fn prepare_classic_order(
        &self,
        preparation: &PrepareOrder,
        hedge_by_product: &HashMap<String, bool>,
        margin_by_symbol: &RwLock<HashMap<String, String>>,
        leverage_by_symbol: &RwLock<HashMap<(String, PositionSide), Decimal>>,
    ) -> Result<(), OrderExecutionError> {
        let symbol = preparation.order.instrument.as_str();
        let product_type = product_type(symbol);
        let margin_coin = margin_coin(symbol);
        let hedge = classic_hedge_mode(hedge_by_product, product_type)?;
        OrderExecutionError::require_hedge_mode(hedge, Venue::Bitget, "Classic Futures")?;
        OrderExecutionError::require_hedge_order(&preparation.order)?;
        let Some(requested_leverage) = preparation.leverage else {
            return Ok(());
        };
        let leverage = checked_leverage(
            Some(requested_leverage),
            self.cached_leverage_limits(symbol).await?,
            symbol,
        )?
        .expect("Some leverage was provided");
        let margin_mode = self
            .classic_margin_mode(symbol, product_type, margin_coin, margin_by_symbol)
            .await?;
        let selected_side = preparation.order.position_side;
        let cache_side = cache_leverage_side(hedge, Some(&margin_mode), selected_side);
        if leverage_by_symbol
            .read()
            .await
            .get(&(symbol.to_owned(), cache_side))
            == Some(&leverage)
            && !preparation.current_quantity.is_zero()
        {
            return Ok(());
        }
        let body = classic_leverage_body(
            product_type,
            symbol,
            margin_coin,
            &margin_mode,
            selected_side,
            leverage,
        )?;
        match self.signed_post(CLASSIC_LEVERAGE_PATH, &body).await {
            Ok(_) => {}
            Err(OrderExecutionError::Rejected { ref code, .. }) if code == "40814" => {}
            Err(error) => {
                return Err(error.during(&format!("设置杠杆 {}x", leverage.normalize())));
            }
        }
        leverage_by_symbol
            .write()
            .await
            .insert((symbol.to_owned(), cache_side), leverage);
        Ok(())
    }

    async fn prepare_unified_order(
        &self,
        preparation: &PrepareOrder,
        hedge_mode: bool,
        margin_by_symbol: &RwLock<HashMap<String, String>>,
        leverage_by_symbol: &RwLock<HashMap<(String, PositionSide), Decimal>>,
    ) -> Result<(), OrderExecutionError> {
        let symbol = preparation.order.instrument.as_str();
        let product_type = product_type(symbol);
        OrderExecutionError::require_hedge_mode(hedge_mode, Venue::Bitget, "Unified Futures")?;
        OrderExecutionError::require_hedge_order(&preparation.order)?;
        let Some(requested_leverage) = preparation.leverage else {
            return Ok(());
        };
        let leverage = checked_leverage(
            Some(requested_leverage),
            self.cached_leverage_limits(symbol).await?,
            symbol,
        )?
        .expect("Some leverage was provided");
        let margin_mode = margin_by_symbol
            .read()
            .await
            .get(symbol)
            .cloned()
            .unwrap_or_else(|| "crossed".into());
        let selected_side = preparation.order.position_side;
        let cache_side = cache_leverage_side(hedge_mode, Some(&margin_mode), selected_side);
        if leverage_by_symbol
            .read()
            .await
            .get(&(symbol.to_owned(), cache_side))
            == Some(&leverage)
            && !preparation.current_quantity.is_zero()
        {
            return Ok(());
        }
        let body =
            unified_leverage_body(product_type, symbol, &margin_mode, selected_side, leverage)?;
        self.signed_post(UTA_LEVERAGE_PATH, &body)
            .await
            .map_err(|error| error.during(&format!("设置杠杆 {}x", leverage.normalize())))?;
        leverage_by_symbol
            .write()
            .await
            .insert((symbol.to_owned(), cache_side), leverage);
        Ok(())
    }

    async fn signed_get(&self, path: &str, query: &str) -> Result<Value, OrderExecutionError> {
        self.signed_request(Method::GET, path, query, "").await
    }

    async fn signed_post(&self, path: &str, body: &Value) -> Result<Value, OrderExecutionError> {
        self.signed_request(Method::POST, path, "", &body.to_string())
            .await
    }

    async fn signed_request(
        &self,
        method: Method,
        path: &str,
        query: &str,
        body: &str,
    ) -> Result<Value, OrderExecutionError> {
        self.rest
            .signed_request(method, path, query, body, &[("locale", "en-US")])
            .await
            .and_then(|response| response.into_value("unknown Bitget rejection"))
            .map_err(BitgetPrivateRestError::into_order)
    }

    async fn public_get(&self, path: &str, query: &str) -> Result<Value, OrderExecutionError> {
        let response = self
            .rest
            .client()
            .get(format!("{BASE_URL}{path}?{query}"))
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        BitgetPrivateResponse::from_response(response)
            .await
            .and_then(|response| response.into_value("unknown Bitget rejection"))
            .map_err(BitgetPrivateRestError::into_order)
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
                "Bitget Futures leverage limits require an instrument".into(),
            ));
        }
        let classic = matches!(self.runtime()?, BitgetFuturesRuntime::Classic { .. });
        let (path, fields, min_field, max_field) = if classic {
            (
                CLASSIC_CONTRACTS_PATH,
                vec![
                    ("productType", product_type(instrument)),
                    ("symbol", instrument),
                ],
                "minLever",
                "maxLever",
            )
        } else {
            (
                UTA_INSTRUMENTS_PATH,
                vec![
                    ("category", product_type(instrument)),
                    ("symbol", instrument),
                ],
                "minLeverage",
                "maxLeverage",
            )
        };
        let limits = parse_bitget_leverage_limits(
            &self.public_get(path, &query(&fields)).await?,
            min_field,
            max_field,
        )?;
        self.leverage_limits
            .write()
            .await
            .insert(instrument.to_owned(), limits);
        Ok(limits)
    }
}

#[async_trait]
impl OrderPreparationPort for BitgetFuturesOrderAdapter {
    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        validate(&preparation.order)?;
        OrderExecutionError::require_hedge_order(&preparation.order)?;
        match self.runtime()? {
            BitgetFuturesRuntime::Classic {
                hedge_by_product,
                margin_by_symbol,
                leverage_by_symbol,
            } => {
                self.prepare_classic_order(
                    preparation,
                    hedge_by_product,
                    margin_by_symbol,
                    leverage_by_symbol,
                )
                .await?;
            }
            BitgetFuturesRuntime::Unified {
                hedge_mode,
                margin_by_symbol,
                leverage_by_symbol,
            } => {
                self.prepare_unified_order(
                    preparation,
                    *hedge_mode,
                    margin_by_symbol,
                    leverage_by_symbol,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        if instrument.trim().is_empty() {
            return Err(OrderExecutionError::InvalidOrder(
                "Bitget Futures leverage limits require an instrument".into(),
            ));
        }
        self.fetch_leverage_limits(instrument).await
    }
}

#[async_trait]
impl OrderExecutionPort for BitgetFuturesOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        OrderExecutionError::require_hedge_order(&order)?;
        let symbol = order.instrument.as_str();
        let category = product_type(symbol);
        let runtime = self.runtime()?;
        require_runtime_hedge_mode(runtime, category)?;
        let (path, mut body) = match runtime {
            BitgetFuturesRuntime::Classic {
                margin_by_symbol, ..
            } => {
                let margin_mode = self
                    .classic_margin_mode(symbol, category, margin_coin(symbol), margin_by_symbol)
                    .await?;
                let mut body = json!({
                    "productType": category,
                    "symbol": symbol,
                    "marginMode": margin_mode,
                    "marginCoin": margin_coin(symbol),
                    "size": order.quantity.normalize().to_string(),
                    "price": order.limit_price.normalize().to_string(),
                    "side": classic_side(order.position_side)?,
                    "orderType": "limit",
                    "force": force(order.time_in_force),
                    "clientOid": order.client_order_id.as_str(),
                });
                body["tradeSide"] = Value::String(classic_trade_side(order.reduce_only).into());
                (CLASSIC_ORDER_PATH, body)
            }
            BitgetFuturesRuntime::Unified {
                hedge_mode: _,
                margin_by_symbol,
                ..
            } => {
                let margin_mode = margin_by_symbol
                    .read()
                    .await
                    .get(symbol)
                    .cloned()
                    .unwrap_or_else(|| "crossed".into());
                let mut body = json!({
                    "category": category,
                    "symbol": symbol,
                    "qty": order.quantity.normalize().to_string(),
                    "side": side(order.side),
                    "orderType": "limit",
                    "timeInForce": force(order.time_in_force),
                    "price": order.limit_price.normalize().to_string(),
                    "marginMode": margin_mode,
                    "clientOid": order.client_order_id.as_str(),
                });
                body["posSide"] = Value::String(hedge_position_side(order.position_side)?.into());
                (UTA_ORDER_PATH, body)
            }
        };
        crate::execution::shared::protocol::apply_order_style(&mut body, &order);
        let value = self
            .rest
            .signed_request(
                Method::POST,
                path,
                "",
                &body.to_string(),
                &[("locale", "en-US")],
            )
            .await
            .and_then(|response| response.into_value("unknown Bitget rejection"))
            .map_err(|error| error.into_submit(&order))?;
        let venue_order_id = value
            .pointer("/data/orderId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::indeterminate(
                    &order,
                    "accepted response has no orderId; reconcile by clientOid",
                )
            })?
            .to_owned();
        Ok(OrderAcknowledgement {
            venue: Venue::Bitget,
            market_type: order.market_type,
            instrument: order.instrument,
            venue_order_id,
            client_order_id: order.client_order_id,
            immediately_filled: Decimal::ZERO,
        })
    }
}

#[async_trait]
impl OrderRecoveryPort for BitgetFuturesOrderAdapter {
    async fn list_open_orders(
        &self,
        _instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        let unified = matches!(self.runtime()?, BitgetFuturesRuntime::Unified { .. });
        open_orders::list(&self.rest, unified, MarketType::Futures, true).await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let (value, unified) = match self.runtime()? {
            BitgetFuturesRuntime::Classic { .. } => {
                let mut fields = vec![
                    ("productType", product_type(&locator.instrument)),
                    ("symbol", locator.instrument.as_str()),
                ];
                if let Some(order_id) = locator.venue_order_id.as_deref() {
                    fields.push(("orderId", order_id));
                } else {
                    fields.push(("clientOid", locator.client_order_id.as_str()));
                }
                (
                    self.signed_get(CLASSIC_ORDER_DETAIL_PATH, &query(&fields))
                        .await?,
                    false,
                )
            }
            BitgetFuturesRuntime::Unified { .. } => {
                let identity = locator.venue_order_id.as_deref().map_or(
                    ("clientOid", locator.client_order_id.as_str()),
                    |order_id| ("orderId", order_id),
                );
                (
                    self.signed_get(UTA_ORDER_DETAIL_PATH, &query(&[identity]))
                        .await?,
                    true,
                )
            }
        };
        normalize_order_state(locator, &value, unified)
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let (path, mut body) = match self.runtime()? {
            BitgetFuturesRuntime::Classic { .. } => (
                CLASSIC_CANCEL_PATH,
                json!({
                    "productType": product_type(&locator.instrument),
                    "symbol": locator.instrument,
                }),
            ),
            BitgetFuturesRuntime::Unified { .. } => (
                UTA_CANCEL_PATH,
                json!({
                    "category": product_type(&locator.instrument),
                }),
            ),
        };
        if let Some(order_id) = locator.venue_order_id.as_deref() {
            body["orderId"] = Value::String(order_id.into());
        } else {
            body["clientOid"] = Value::String(locator.client_order_id.to_string());
        }
        self.signed_post(path, &body).await?;
        self.query_order(locator).await
    }
}

#[async_trait]
impl ExecutionHistoryPort for BitgetFuturesOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = history_request(request)?;
        let mut items = Vec::new();
        for (start, end) in history_windows(start_ms, end_ms) {
            let rows = match self.runtime().map_err(account_error)? {
                BitgetFuturesRuntime::Classic { .. } => {
                    self.classic_history_rows(ClassicHistoryRequest {
                        path: CLASSIC_FILLS_PATH,
                        list_field: "fillList",
                        cursor_field: "endId",
                        instrument: &instrument,
                        start_ms: start,
                        end_ms: end,
                        extra: &[],
                    })
                    .await?
                }
                BitgetFuturesRuntime::Unified { .. } => {
                    self.uta_history_rows(UTA_FILLS_PATH, &instrument, start, end, &[])
                        .await?
                }
            };
            for row in rows {
                let fill = if row.get("execId").is_some() {
                    uta_fill(&row, request, &instrument)?
                } else {
                    classic_fill(&row, request, &instrument)?
                };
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
        let (instrument, start_ms, end_ms) = history_request(request)?;
        let mut items = Vec::new();
        for (start, end) in history_windows(start_ms, end_ms) {
            match self.runtime().map_err(account_error)? {
                BitgetFuturesRuntime::Classic { .. } => {
                    for row in self
                        .classic_history_rows(ClassicHistoryRequest {
                            path: CLASSIC_BILLS_PATH,
                            list_field: "bills",
                            cursor_field: "endId",
                            instrument: &instrument,
                            start_ms: start,
                            end_ms: end,
                            extra: &[("businessType", "contract_settle_fee")],
                        })
                        .await?
                    {
                        if history_text(&row, "symbol")? == instrument {
                            items.push(classic_funding(&row, request, &instrument)?);
                        }
                    }
                }
                BitgetFuturesRuntime::Unified { .. } => {
                    for funding_type in FUNDING_TYPES {
                        for row in self
                            .uta_history_rows(
                                UTA_FINANCIAL_PATH,
                                &instrument,
                                start,
                                end,
                                &[("type", funding_type)],
                            )
                            .await?
                        {
                            if history_text(&row, "type")? == funding_type
                                && history_text(&row, "symbol")? == instrument
                            {
                                items.push(uta_funding(&row, request, &instrument)?);
                            }
                        }
                    }
                }
            }
        }
        items.retain(|item| {
            item.timestamp_ns >= request.window.start_ns
                && item.timestamp_ns < request.window.end_ns
        });
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }
}

impl BitgetFuturesOrderAdapter {
    async fn classic_history_rows(
        &self,
        request: ClassicHistoryRequest<'_>,
    ) -> Result<Vec<Value>, AccountDataError> {
        let mut output = Vec::new();
        let mut cursor = None::<String>;
        loop {
            let mut fields = vec![
                ("productType", product_type(request.instrument).to_owned()),
                ("symbol", request.instrument.to_owned()),
                ("startTime", request.start_ms.to_string()),
                ("endTime", request.end_ms.to_string()),
                ("limit", HISTORY_LIMIT.to_string()),
            ];
            fields.extend(
                request
                    .extra
                    .iter()
                    .map(|(key, value)| (*key, (*value).to_owned())),
            );
            if let Some(value) = &cursor {
                fields.push(("idLessThan", value.clone()));
            }
            let query = encoded_query(&fields);
            let value = self
                .signed_get(request.path, &query)
                .await
                .map_err(account_error)?;
            let data = value.get("data").ok_or_else(|| {
                AccountDataError::Transport(format!("Bitget history {} omitted data", request.path))
            })?;
            let rows = data
                .get(request.list_field)
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AccountDataError::Transport(format!(
                        "Bitget history {} omitted {}",
                        request.path, request.list_field
                    ))
                })?;
            output.extend(rows.iter().cloned());
            let next = data
                .get(request.cursor_field)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if rows.is_empty() || next.is_none() || next == cursor {
                return Ok(output);
            }
            cursor = next;
        }
    }

    async fn uta_history_rows(
        &self,
        path: &str,
        instrument: &str,
        start_ms: u64,
        end_ms: u64,
        extra: &[(&str, &str)],
    ) -> Result<Vec<Value>, AccountDataError> {
        let mut output = Vec::new();
        let mut cursor = None::<String>;
        loop {
            let mut fields = vec![
                ("category", product_type(instrument).to_owned()),
                ("symbol", instrument.to_owned()),
                ("startTime", start_ms.to_string()),
                ("endTime", end_ms.to_string()),
                ("limit", HISTORY_LIMIT.to_string()),
            ];
            fields.extend(extra.iter().map(|(key, value)| (*key, (*value).to_owned())));
            if let Some(value) = &cursor {
                fields.push(("cursor", value.clone()));
            }
            let query = encoded_query(&fields);
            let value = self.signed_get(path, &query).await.map_err(account_error)?;
            let data = value.get("data").ok_or_else(|| {
                AccountDataError::Transport(format!("Bitget history {path} omitted data"))
            })?;
            let rows = uta_history_list(data, path)?;
            output.extend(rows.iter().cloned());
            let next = data
                .get("cursor")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if rows.is_empty() || next.is_none() || next == cursor {
                return Ok(output);
            }
            cursor = next;
        }
    }
}

fn uta_history_list<'a>(data: &'a Value, path: &str) -> Result<&'a [Value], AccountDataError> {
    match data.get("list") {
        Some(Value::Array(rows)) => Ok(rows),
        Some(Value::Null) => Ok(&[]),
        _ => Err(AccountDataError::Transport(format!(
            "Bitget history {path} omitted list"
        ))),
    }
}

fn history_request(
    request: &ExecutionHistoryQuery,
) -> Result<(String, u64, u64), AccountDataError> {
    if !request.is_valid()
        || request.account.venue != Venue::Bitget
        || !is_futures_market(request.market_type)
        || request.cursor.is_some()
    {
        return Err(AccountDataError::InvalidRequest(
            "invalid Bitget Futures history query".into(),
        ));
    }
    let instrument = request
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest("Bitget history requires one instrument".into())
        })?
        .to_owned();
    let start = u64::try_from(
        request
            .window
            .start_ns
            .saturating_add(999_999)
            .div_euclid(1_000_000),
    )
    .map_err(|_| AccountDataError::InvalidRequest("history start is out of range".into()))?;
    let end = u64::try_from(
        request
            .window
            .end_ns
            .saturating_sub(1)
            .div_euclid(1_000_000),
    )
    .map_err(|_| AccountDataError::InvalidRequest("history end is out of range".into()))?;
    Ok((instrument, start, end))
}

fn history_windows(start: u64, end: u64) -> Vec<(u64, u64)> {
    if start > end {
        return Vec::new();
    }
    let mut output = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        let window_end = cursor.saturating_add(HISTORY_WINDOW_MS - 1).min(end);
        output.push((cursor, window_end));
        if window_end == u64::MAX {
            break;
        }
        cursor = window_end + 1;
    }
    output
}

fn encoded_query(fields: &[(&str, String)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().map(|(key, value)| (*key, value.as_str())))
        .finish()
}

fn classic_fill(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = history_decimal(row, "baseVolume")?;
    Ok(TradeFill {
        account: request.account.clone(),
        market_type: request.market_type,
        instrument: instrument.into(),
        fill_id: history_text(row, "tradeId")?.into(),
        venue_order_id: history_text(row, "orderId")?.into(),
        client_order_id: None,
        signed_quantity: if history_text(row, "side")? == "sell" {
            -quantity
        } else {
            quantity
        },
        price: history_decimal(row, "price")?,
        fee_asset: fee_detail(row, "totalFee", margin_coin(instrument))?.1,
        fee: Some(fee_detail(row, "totalFee", margin_coin(instrument))?.0),
        liquidity: history_liquidity(row),
        cause: bitget_cause(history_text(row, "tradeSide")?),
        timestamp_ns: millis_ns(history_u64(row, "cTime")?)?,
        source: "bitget_futures_classic_history".into(),
    })
}

fn history_liquidity(row: &Value) -> LiquidityRole {
    match row.get("tradeScope").and_then(Value::as_str) {
        Some("maker" | "M") => LiquidityRole::Maker,
        Some("taker" | "T") => LiquidityRole::Taker,
        _ => LiquidityRole::Unknown,
    }
}

fn uta_fill(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = history_decimal(row, "execQty")?;
    let (fee, fee_asset) = fee_detail(row, "fee", margin_coin(instrument))?;
    Ok(TradeFill {
        account: request.account.clone(),
        market_type: request.market_type,
        instrument: instrument.into(),
        fill_id: history_text(row, "execId")?.into(),
        venue_order_id: history_text(row, "orderId")?.into(),
        client_order_id: None,
        signed_quantity: if history_text(row, "side")? == "sell" {
            -quantity
        } else {
            quantity
        },
        price: history_decimal(row, "execPrice")?,
        fee_asset,
        fee: Some(fee),
        liquidity: history_liquidity(row),
        cause: bitget_cause(history_text(row, "tradeSide")?),
        timestamp_ns: millis_ns(history_u64(row, "createdTime")?)?,
        source: "bitget_futures_uta_history".into(),
    })
}

fn classic_funding(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<FundingPayment, AccountDataError> {
    Ok(FundingPayment {
        account: request.account.clone(),
        market_type: request.market_type,
        instrument: instrument.into(),
        payment_id: history_text(row, "billId")?.into(),
        asset: history_text(row, "coin")?.into(),
        amount: history_decimal(row, "amount")?,
        timestamp_ns: millis_ns(history_u64(row, "cTime")?)?,
        source: "bitget_futures_classic_history".into(),
    })
}

fn uta_funding(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<FundingPayment, AccountDataError> {
    Ok(FundingPayment {
        account: request.account.clone(),
        market_type: request.market_type,
        instrument: instrument.into(),
        payment_id: history_text(row, "id")?.into(),
        asset: history_text(row, "coin")?.into(),
        amount: history_decimal(row, "amount")?,
        timestamp_ns: millis_ns(history_u64(row, "ts")?)?,
        source: "bitget_futures_uta_history".into(),
    })
}

fn fee_detail(
    row: &Value,
    amount_field: &str,
    default_asset: &str,
) -> Result<(Decimal, Option<String>), AccountDataError> {
    let entries = row
        .get("feeDetail")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Bitget fill omitted feeDetail".into()))?;
    let Some(first) = entries.first() else {
        return Ok((Decimal::ZERO, Some(default_asset.into())));
    };
    let asset = history_text(first, "feeCoin")?;
    let mut total = Decimal::ZERO;
    for entry in entries {
        if history_text(entry, "feeCoin")? != asset {
            return Err(AccountDataError::Transport(
                "Bitget fill mixed multiple fee assets".into(),
            ));
        }
        total += history_decimal(entry, amount_field)?;
    }
    Ok((-total, Some(asset.into())))
}

fn bitget_cause(value: &str) -> AccountOrderCause {
    if value.starts_with("burst_") || value.starts_with("reduce_") {
        AccountOrderCause::Liquidation
    } else if value.starts_with("dte_sys_adl_") {
        AccountOrderCause::AutoDeleveraging
    } else {
        AccountOrderCause::Regular
    }
}

fn history_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Bitget history omitted string field {field}"))
    })
}

fn history_decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    history_text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!("Bitget history has invalid decimal field {field}"))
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
            AccountDataError::Transport(format!("Bitget history has invalid integer field {field}"))
        })
}

fn millis_ns(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("Bitget timestamp is out of range".into()))
}

fn account_error(error: OrderExecutionError) -> AccountDataError {
    error.into()
}

fn validate(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Bitget {
        return Err(OrderExecutionError::InvalidOrder(
            "Bitget adapter received an order for another venue".into(),
        ));
    }
    if !is_futures_market(order.market_type) {
        return Err(unsupported(order.market_type));
    }
    Ok(())
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Bitget || locator.instrument.trim().is_empty() {
        return Err(OrderExecutionError::InvalidOrder(
            "Bitget order locator has another venue or an empty instrument".into(),
        ));
    }
    if !is_futures_market(locator.market_type) {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: "bitget",
        market_type: market_type.as_str(),
        detail: "this Adapter only accepts the arbitern Bitget Futures product",
    }
}

const fn is_futures_market(market_type: MarketType) -> bool {
    matches!(
        market_type,
        MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
    )
}

fn product_type(symbol: &str) -> &'static str {
    if symbol.ends_with("PERP") {
        "USDC-FUTURES"
    } else {
        "USDT-FUTURES"
    }
}

fn margin_coin(symbol: &str) -> &'static str {
    if symbol.ends_with("PERP") {
        "USDC"
    } else {
        "USDT"
    }
}

const fn side(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "buy",
        OrderSide::Sell => "sell",
    }
}

fn classic_side(position_side: PositionSide) -> Result<&'static str, OrderExecutionError> {
    match position_side {
        PositionSide::Long => Ok("buy"),
        PositionSide::Short => Ok("sell"),
        PositionSide::OneWay => Err(OrderExecutionError::InvalidOrder(
            "Bitget Futures orders require an explicit long or short position side".into(),
        )),
    }
}

const fn classic_trade_side(reduce_only: bool) -> &'static str {
    if reduce_only { "close" } else { "open" }
}

fn leverage_position_side(value: &Value) -> PositionSide {
    match text(value, "holdSide").or_else(|| text(value, "posSide")) {
        Some("long") => PositionSide::Long,
        Some("short") => PositionSide::Short,
        _ => PositionSide::OneWay,
    }
}

fn cache_leverage_side(
    hedge_mode: bool,
    margin_mode: Option<&str>,
    selected: PositionSide,
) -> PositionSide {
    if hedge_mode && margin_mode == Some("isolated") {
        selected
    } else {
        PositionSide::OneWay
    }
}

fn classic_leverage_body(
    product_type: &str,
    symbol: &str,
    margin_coin: &str,
    margin_mode: &str,
    selected_side: PositionSide,
    leverage: Decimal,
) -> Result<Value, OrderExecutionError> {
    let mut body = json!({
        "productType": product_type,
        "symbol": symbol,
        "marginCoin": margin_coin,
        "leverage": leverage.normalize().to_string(),
    });
    if margin_mode == "isolated" {
        body["holdSide"] = Value::String(hedge_position_side(selected_side)?.into());
    }
    Ok(body)
}

fn unified_leverage_body(
    category: &str,
    symbol: &str,
    margin_mode: &str,
    selected_side: PositionSide,
    leverage: Decimal,
) -> Result<Value, OrderExecutionError> {
    let mut body = json!({
        "category": category,
        "symbol": symbol,
        "marginMode": margin_mode,
        "leverage": leverage.normalize().to_string(),
    });
    if margin_mode == "isolated" {
        body["posSide"] = Value::String(hedge_position_side(selected_side)?.into());
    }
    Ok(body)
}

fn hedge_position_side(position_side: PositionSide) -> Result<&'static str, OrderExecutionError> {
    match position_side {
        PositionSide::Long => Ok("long"),
        PositionSide::Short => Ok("short"),
        PositionSide::OneWay => Err(OrderExecutionError::InvalidOrder(
            "Bitget Futures orders require an explicit long or short position side".into(),
        )),
    }
}

const fn force(time_in_force: TimeInForce) -> &'static str {
    match time_in_force {
        TimeInForce::Gtc => "gtc",
        TimeInForce::Ioc => "ioc",
        TimeInForce::Fok => "fok",
        TimeInForce::PostOnly => "post_only",
    }
}

fn parse_bitget_leverage_limits(
    value: &Value,
    min_field: &str,
    max_field: &str,
) -> Result<LeverageLimits, OrderExecutionError> {
    let row = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .or_else(|| value.pointer("/data/list/0"))
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Bitget instruments response omitted data".into())
        })?;
    let limits = LeverageLimits {
        min: required_decimal(row, min_field)?,
        max: required_decimal(row, max_field)?,
        step: Decimal::ONE,
    };
    if !limits.is_valid() {
        return Err(OrderExecutionError::Protocol(
            "Bitget instruments response contains invalid leverage limits".into(),
        ));
    }
    Ok(limits)
}

fn checked_leverage(
    desired: Option<Decimal>,
    limits: LeverageLimits,
    symbol: &str,
) -> Result<Option<Decimal>, OrderExecutionError> {
    let Some(value) = desired else {
        return Ok(None);
    };
    if !limits.contains(value) {
        return Err(OrderExecutionError::InvalidOrder(format!(
            "Bitget leverage {value} is outside {}..={} (step {}) for {symbol}",
            limits.min, limits.max, limits.step
        )));
    }
    Ok(Some(value))
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, OrderExecutionError> {
    decimal(value, &[field]).ok_or_else(|| {
        OrderExecutionError::Protocol(format!("Bitget response omitted decimal {field}"))
    })
}

fn normalize_order_state(
    locator: &OrderLocator,
    value: &Value,
    unified: bool,
) -> Result<OrderState, OrderExecutionError> {
    let row = data_object(value, "Bitget order detail")?;
    let status_text = row
        .get(if unified { "orderStatus" } else { "state" })
        .and_then(Value::as_str);
    let status = match status_text {
        Some("live" | "new" | "not_trigger" | "pending") => OrderStatus::Open,
        Some("partially_filled" | "partial_fill") => OrderStatus::PartiallyFilled,
        Some("filled" | "full_fill") => OrderStatus::Filled,
        Some("cancelled" | "canceled") => OrderStatus::Cancelled,
        Some("rejected" | "fail") => OrderStatus::Rejected,
        Some(other) => {
            return Err(OrderExecutionError::Protocol(format!(
                "unknown Bitget order status {other}"
            )));
        }
        None => OrderStatus::Pending,
    };
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: text(row, "orderId").map(str::to_owned),
        status,
        requested_quantity: crate::shared::private::order_quantity(row, &["qty", "size"])
            .map_err(OrderExecutionError::DataParse)?,
        filled_quantity: crate::shared::private::order_quantity(row, &["cumExecQty", "baseVolume"])
            .map_err(OrderExecutionError::DataParse)?,
        average_fill_price: decimal(row, &["avgPrice", "priceAvg", "fillPrice"])
            .filter(|price| !price.is_zero()),
        source_version: row
            .get("updatedTime")
            .or_else(|| row.get("uTime"))
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok()),
        observed_at_ns: unix_nanos(),
    })
}

fn data_object<'a>(value: &'a Value, label: &str) -> Result<&'a Value, OrderExecutionError> {
    value
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| OrderExecutionError::Protocol(format!("{label} has no data object")))
}

fn data_array<'a>(value: &'a Value, label: &str) -> Result<&'a [Value], OrderExecutionError> {
    value
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| OrderExecutionError::Protocol(format!("{label} has no data array")))
}

fn data_list_array<'a>(value: &'a Value, label: &str) -> Result<&'a [Value], OrderExecutionError> {
    match value.pointer("/data/list") {
        Some(Value::Array(rows)) => Ok(rows),
        Some(Value::Null) => Ok(&[]),
        _ => Err(OrderExecutionError::Protocol(format!(
            "{label} has no data.list array or null empty-set marker"
        ))),
    }
}

fn text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

fn parse_position_mode(
    value: &Value,
    field: &str,
    context: &str,
) -> Result<bool, OrderExecutionError> {
    let mode = text(value, field)
        .ok_or_else(|| OrderExecutionError::Protocol(format!("{context} omitted {field}")))?;
    match mode {
        "hedge_mode" => Ok(true),
        "one_way_mode" => Ok(false),
        other => Err(OrderExecutionError::Protocol(format!(
            "{context} has unsupported {field} {other}"
        ))),
    }
}

fn classic_hedge_mode(
    modes: &HashMap<String, bool>,
    product_type: &str,
) -> Result<bool, OrderExecutionError> {
    modes.get(product_type).copied().ok_or_else(|| {
        OrderExecutionError::Protocol(format!(
            "Bitget classic account omitted position mode for {product_type}"
        ))
    })
}

fn require_runtime_hedge_mode(
    runtime: &BitgetFuturesRuntime,
    product_type: &str,
) -> Result<(), OrderExecutionError> {
    match runtime {
        BitgetFuturesRuntime::Classic {
            hedge_by_product, ..
        } => {
            let hedge = classic_hedge_mode(hedge_by_product, product_type)?;
            OrderExecutionError::require_hedge_mode(hedge, Venue::Bitget, "Classic Futures")
        }
        BitgetFuturesRuntime::Unified { hedge_mode, .. } => {
            OrderExecutionError::require_hedge_mode(*hedge_mode, Venue::Bitget, "Unified Futures")
        }
    }
}

fn validate_runtime(
    runtime: &BitgetFuturesRuntime,
    instruments: &[String],
) -> Result<(), OrderExecutionError> {
    match runtime {
        BitgetFuturesRuntime::Classic {
            hedge_by_product, ..
        } => {
            for instrument in instruments {
                let category = product_type(instrument);
                let hedge = classic_hedge_mode(hedge_by_product, category)?;
                OrderExecutionError::require_hedge_mode(hedge, Venue::Bitget, category)?;
            }
        }
        BitgetFuturesRuntime::Unified { hedge_mode, .. } => {
            OrderExecutionError::require_hedge_mode(*hedge_mode, Venue::Bitget, "Unified Futures")?;
        }
    }
    Ok(())
}

fn require_initialized_runtime(
    runtime: &OnceCell<BitgetFuturesRuntime>,
) -> Result<&BitgetFuturesRuntime, OrderExecutionError> {
    runtime.get().ok_or_else(|| {
        OrderExecutionError::InvalidOrder(
            "Bitget Futures execution product was not initialized".into(),
        )
    })
}

fn decimal(value: &Value, fields: &[&str]) -> Option<Decimal> {
    fields.iter().find_map(|field| {
        value
            .get(*field)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .and_then(|value| value.parse().ok())
    })
}

fn query(fields: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish()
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

    fn sample_order(market_type: MarketType) -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Bitget,
            market_type,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Sell,
            position_side: PositionSide::Long,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: true,
            client_order_id: arb_domain::ClientOrderId::new("futures-isolation").unwrap(),
        }
    }

    fn classic_runtime(modes: [(&str, bool); 2]) -> BitgetFuturesRuntime {
        BitgetFuturesRuntime::Classic {
            hedge_by_product: modes
                .into_iter()
                .map(|(category, hedge)| (category.to_owned(), hedge))
                .collect(),
            margin_by_symbol: RwLock::new(HashMap::new()),
            leverage_by_symbol: RwLock::new(HashMap::new()),
        }
    }

    #[test]
    fn market_futures_omit_limit_fields_in_both_account_modes() {
        let mut order = sample_order(MarketType::Futures);
        order.order_type = arb_domain::OrderType::Market;
        for tif_field in ["force", "timeInForce"] {
            let mut body = json!({"orderType":"limit", "price":"100", tif_field:"ioc", "posSide":"long", "qty":"2"});
            crate::execution::shared::protocol::apply_order_style(&mut body, &order);
            assert_eq!(body["orderType"], "market");
            assert!(body.get("price").is_none());
            assert!(body.get(tif_field).is_none());
            assert_eq!(body["qty"], "2");
            assert_eq!(body["posSide"], "long");
        }
    }

    #[test]
    fn rejects_spot_orders_before_network_io() {
        assert!(matches!(
            validate(&sample_order(MarketType::Spot)),
            Err(OrderExecutionError::UnsupportedMarket { .. })
        ));
    }

    #[test]
    fn arbitern_routes_perp_symbols_to_usdc_futures() {
        assert_eq!(product_type("BTCPERP"), "USDC-FUTURES");
        assert_eq!(margin_coin("BTCPERP"), "USDC");
        assert_eq!(product_type("BTCUSDT"), "USDT-FUTURES");
    }

    #[test]
    fn encodes_classic_and_uta_hedge_open_close_sides() {
        for (position_side, order_side, reduce_only, classic, trade_side, uta) in [
            (
                PositionSide::Long,
                OrderSide::Buy,
                false,
                "buy",
                "open",
                "long",
            ),
            (
                PositionSide::Long,
                OrderSide::Sell,
                true,
                "buy",
                "close",
                "long",
            ),
            (
                PositionSide::Short,
                OrderSide::Sell,
                false,
                "sell",
                "open",
                "short",
            ),
            (
                PositionSide::Short,
                OrderSide::Buy,
                true,
                "sell",
                "close",
                "short",
            ),
        ] {
            assert_eq!(classic_side(position_side).unwrap(), classic);
            assert_eq!(classic_trade_side(reduce_only), trade_side);
            assert_eq!(
                side(order_side),
                if order_side == OrderSide::Buy {
                    "buy"
                } else {
                    "sell"
                }
            );
            assert_eq!(hedge_position_side(position_side).unwrap(), uta);
        }
    }

    #[test]
    fn refuses_one_way_mode_and_one_way_orders() {
        let mode = parse_position_mode(
            &serde_json::json!({"posMode": "one_way_mode"}),
            "posMode",
            "Bitget classic account",
        )
        .unwrap();
        assert!(!mode);
        assert!(
            OrderExecutionError::require_hedge_mode(mode, Venue::Bitget, "Classic Futures",)
                .is_err()
        );

        let mut order = sample_order(MarketType::Futures);
        order.position_side = PositionSide::OneWay;
        assert!(OrderExecutionError::require_hedge_order(&order).is_err());
        assert!(
            classic_leverage_body(
                "USDT-FUTURES",
                "BTCUSDT",
                "USDT",
                "isolated",
                PositionSide::OneWay,
                Decimal::TEN,
            )
            .is_err()
        );
        assert!(
            unified_leverage_body(
                "USDT-FUTURES",
                "BTCUSDT",
                "isolated",
                PositionSide::OneWay,
                Decimal::TEN,
            )
            .is_err()
        );
    }

    #[test]
    fn missing_position_mode_is_a_protocol_error() {
        assert!(matches!(
            parse_position_mode(
                &serde_json::json!({}),
                "holdMode",
                "Bitget UTA settings",
            ),
            Err(OrderExecutionError::Protocol(message)) if message.contains("omitted holdMode")
        ));
    }

    #[test]
    fn classic_initialization_checks_only_managed_categories() {
        let runtime = classic_runtime([("USDT-FUTURES", false), ("USDC-FUTURES", true)]);
        let managed_perp = vec!["BTCPERP".to_owned()];
        assert!(validate_runtime(&runtime, &managed_perp).is_ok());

        let managed_usdt = vec!["BTCUSDT".to_owned()];
        assert!(matches!(
            validate_runtime(&runtime, &managed_usdt),
            Err(OrderExecutionError::InvalidOrder(_))
        ));
    }

    #[test]
    fn uta_initialization_requires_hedge_mode() {
        let runtime = BitgetFuturesRuntime::Unified {
            hedge_mode: false,
            margin_by_symbol: RwLock::new(HashMap::new()),
            leverage_by_symbol: RwLock::new(HashMap::new()),
        };
        assert!(matches!(
            validate_runtime(&runtime, &[]),
            Err(OrderExecutionError::InvalidOrder(_))
        ));
    }

    #[test]
    fn recovery_runtime_submission_guard_rejects_one_way_mode_before_network_io() {
        let runtime = BitgetFuturesRuntime::Unified {
            hedge_mode: false,
            margin_by_symbol: RwLock::new(HashMap::new()),
            leverage_by_symbol: RwLock::new(HashMap::new()),
        };
        let result = require_runtime_hedge_mode(&runtime, product_type("BTCUSDT"));
        assert!(matches!(
            result,
            Err(OrderExecutionError::InvalidOrder(message))
                if message.contains("双向持仓")
        ));
    }

    #[test]
    fn refuses_runtime_use_before_initialization() {
        let runtime = OnceCell::new();
        assert!(matches!(
            require_initialized_runtime(&runtime),
            Err(OrderExecutionError::InvalidOrder(message))
                if message.contains("not initialized")
        ));
    }

    #[test]
    fn explicit_leverage_uses_exchange_limits_without_clamping_or_autoselection() {
        let limits = LeverageLimits {
            min: Decimal::ONE,
            max: Decimal::from(50_u32),
            step: Decimal::ONE,
        };
        assert_eq!(
            checked_leverage(Some(Decimal::ONE), limits, "BTCUSDT").unwrap(),
            Some(Decimal::ONE)
        );
        assert_eq!(
            checked_leverage(Some(Decimal::from(25_u32)), limits, "BTCUSDT").unwrap(),
            Some(Decimal::from(25_u32))
        );
        assert_eq!(
            checked_leverage(Some(Decimal::from(50_u32)), limits, "BTCUSDT").unwrap(),
            Some(Decimal::from(50_u32))
        );
        assert_eq!(checked_leverage(None, limits, "BTCUSDT").unwrap(), None);
        assert!(checked_leverage(Some(Decimal::from(51_u32)), limits, "BTCUSDT").is_err());
    }

    #[test]
    fn parses_classic_integer_leverage_limits() {
        assert_eq!(
            parse_bitget_leverage_limits(
                &serde_json::json!({"data":[{"minLever":"1","maxLever":"50"}]}),
                "minLever",
                "maxLever",
            )
            .unwrap(),
            LeverageLimits {
                min: Decimal::ONE,
                max: Decimal::from(50_u32),
                step: Decimal::ONE,
            }
        );
    }

    #[test]
    fn encodes_selected_direction_for_isolated_hedge_leverage() {
        let classic = classic_leverage_body(
            "USDT-FUTURES",
            "BTCUSDT",
            "USDT",
            "isolated",
            PositionSide::Short,
            Decimal::from(25_u32),
        )
        .unwrap();
        assert_eq!(classic["leverage"], "25");
        assert_eq!(classic["holdSide"], "short");
        assert!(classic["longLeverage"].is_null());
        assert!(classic["shortLeverage"].is_null());

        let unified = unified_leverage_body(
            "USDT-FUTURES",
            "BTCUSDT",
            "isolated",
            PositionSide::Long,
            Decimal::from(50_u32),
        )
        .unwrap();
        assert_eq!(unified["leverage"], "50");
        assert_eq!(unified["posSide"], "long");
        assert!(unified["longLeverage"].is_null());
        assert!(unified["shortLeverage"].is_null());
    }

    #[test]
    fn normalizes_uta_partial_futures_order() {
        let locator = OrderLocator {
            venue: Venue::Bitget,
            market_type: MarketType::Futures,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({"data": {
                "orderId": "42", "orderStatus": "partially_filled", "qty": "2",
                "cumExecQty": "0.5", "avgPrice": "100", "updatedTime": "12"
            }}),
            true,
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::PartiallyFilled);
        assert_eq!(state.filled_quantity, Decimal::new(5, 1));
    }

    #[test]
    fn accepts_uta_null_position_list_during_execution_initialization() {
        let value = serde_json::json!({"data":{"list":null}});

        assert!(
            data_list_array(&value, "Bitget UTA positions")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn accepts_uta_null_list_as_an_empty_history_page() {
        assert!(
            uta_history_list(
                &serde_json::json!({"list":null,"cursor":""}),
                "/api/v3/trade/fills"
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn uta_history_liquidity_matches_private_fill_semantics() {
        assert_eq!(
            history_liquidity(&serde_json::json!({"tradeScope":"taker"})),
            LiquidityRole::Taker
        );
        assert_eq!(
            history_liquidity(&serde_json::json!({"tradeScope":"maker"})),
            LiquidityRole::Maker
        );
    }
}
