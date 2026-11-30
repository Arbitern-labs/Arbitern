//! 实现 Gate Stock 的账户初始化、股票规则缓存、下单、恢复、撤单和历史成交查询。
//! 输入凭据与统一订单/历史请求，按 Gate Stock 规则和签名 REST 返回统一执行、准备、状态与成交结果。
//! 本模块不消费公共行情、不运行账户私流，也不负责产品目录的公共刷新。
//!

use crate::execution::shared::history::{
    id as history_id, map_order_error, signed_get as history_get, text as history_text,
    u64_value as history_u64, validate_history, whole_seconds,
};
use crate::execution::shared::open_orders;
use crate::shared::private::{
    BASE_URL, GateCredentials, GatePrivateRestError, private_client, signed_request,
};
use arb_domain::{
    AccountOrderCause, AccountScope, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment,
    LiquidityRole, MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState,
    OrderStatus, PrepareOrder, SubmitOrder, TimeInForce, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
    sync::Arc,
};
use tokio::sync::{OnceCell, RwLock};

const USER_ASSETS_PATH: &str = "/stock/users/assets";
const ORDERS_PATH: &str = "/stock/orders";
const ORDER_HISTORY_PATH: &str = "/stock/orders/history";
const SYMBOL_DETAILS_PATH: &str = "/stock/symbols/detail";
const RULE_REFRESH_MILLIS: u64 = 300_000;
const HISTORY_PAGE_SIZE: u16 = 100;

#[derive(Debug, Clone, Eq, PartialEq)]
struct StockRule {
    commission_rate: Decimal,
    tradable: bool,
}

struct StockRuntime {
    rules: RwLock<HashMap<String, StockRule>>,
    rules_refreshed_at: RwLock<u64>,
}

#[derive(Clone)]
pub struct GateStockOrderAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
    runtime: Arc<OnceCell<StockRuntime>>,
}

impl GateStockOrderAdapter {
    /// Builds one account-local Gate Stock order product.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the HTTP client cannot be built.
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_order)?,
            credentials,
            runtime: Arc::new(OnceCell::new()),
        })
    }

    /// Loads `arbitern`'s `user_exists` product gate and all US stock symbol rules before registration.
    ///
    /// # Errors
    ///
    /// Preserves Gate authentication, transport, rejection and protocol failures.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        self.runtime().await?;
        Ok(self)
    }

    async fn runtime(&self) -> Result<&StockRuntime, OrderExecutionError> {
        self.runtime
            .get_or_try_init(|| async {
                let assets = self
                    .private_request(Method::GET, USER_ASSETS_PATH, "", None)
                    .await?;
                if assets.get("user_exists").and_then(Value::as_bool) != Some(true) {
                    return Err(OrderExecutionError::Rejected {
                        status: 200,
                        code: "gate_stock_account_not_open".into(),
                        message: "Gate Stock user_exists=false".into(),
                    });
                }
                Ok(StockRuntime {
                    rules: RwLock::new(self.fetch_rules().await?),
                    rules_refreshed_at: RwLock::new(unix_millis()?),
                })
            })
            .await
    }

    async fn refresh_rules_if_due(
        &self,
        runtime: &StockRuntime,
    ) -> Result<(), OrderExecutionError> {
        let now = unix_millis()?;
        if now.saturating_sub(*runtime.rules_refreshed_at.read().await) < RULE_REFRESH_MILLIS {
            return Ok(());
        }
        *runtime.rules.write().await = self.fetch_rules().await?;
        *runtime.rules_refreshed_at.write().await = now;
        Ok(())
    }

    async fn fetch_rules(&self) -> Result<HashMap<String, StockRule>, OrderExecutionError> {
        let mut page = 1_u32;
        let mut rules = HashMap::new();
        loop {
            let value = self
                .public_request(
                    SYMBOL_DETAILS_PATH,
                    &[
                        ("exchange", "us".into()),
                        ("page", page.to_string()),
                        ("page_size", "500".into()),
                    ],
                )
                .await?;
            let rows = value.get("list").and_then(Value::as_array).ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Gate Stock symbol details response omitted list".into(),
                )
            })?;
            for row in rows {
                rules.insert(
                    required_text(row, "symbol")?.to_owned(),
                    StockRule {
                        commission_rate: required_decimal(row, "commission_rate")?,
                        tradable: gate_stock_tradable(row)?,
                    },
                );
            }
            let total_pages = required_u32(&value, "total_page")?;
            if page >= total_pages || rows.is_empty() {
                break;
            }
            page = page.saturating_add(1);
        }
        Ok(rules)
    }

    async fn active_symbols(&self) -> Result<Vec<String>, OrderExecutionError> {
        let value = self
            .private_request(Method::GET, ORDERS_PATH, "", None)
            .await?;
        Ok(value
            .get("list")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Gate Stock active orders omitted list".into())
            })?
            .iter()
            .filter_map(|row| row.get("symbol").and_then(Value::as_str).map(str::to_owned))
            .collect())
    }

    async fn private_request(
        &self,
        method: Method,
        path: &str,
        query: &str,
        body: Option<&Value>,
    ) -> Result<Value, OrderExecutionError> {
        let body_text = body.map_or_else(String::new, Value::to_string);
        let response = signed_request(
            &self.client,
            &self.credentials,
            method,
            path,
            query,
            &body_text,
            &[("X-Gate-Size-Decimal", "1")],
        )
        .await
        .map_err(GatePrivateRestError::into_order)?;
        consume_response(Ok::<_, reqwest::Error>(response), "gate_stock_private").await
    }

    async fn submit_request(
        &self,
        order: &SubmitOrder,
        body: &Value,
    ) -> Result<Value, OrderExecutionError> {
        let body_text = body.to_string();
        let response = signed_request(
            &self.client,
            &self.credentials,
            Method::POST,
            ORDERS_PATH,
            "",
            &body_text,
            &[("X-Gate-Size-Decimal", "1")],
        )
        .await
        .map_err(|error| error.into_submit(order))?;
        consume_submit_response(response, order).await
    }

    async fn public_request(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Value, OrderExecutionError> {
        consume_response(
            self.client
                .get(format!("{BASE_URL}{path}"))
                .query(query)
                .send()
                .await,
            "gate_stock_public",
        )
        .await
    }

    async fn history_context(
        &self,
        instrument: &str,
    ) -> Result<(Decimal, HashSet<String>), AccountDataError> {
        let runtime = self.runtime().await.map_err(map_order_error)?;
        self.refresh_rules_if_due(runtime)
            .await
            .map_err(map_order_error)?;
        let commission_rate = runtime
            .rules
            .read()
            .await
            .get(instrument)
            .map(|rule| rule.commission_rate)
            .ok_or_else(|| {
                AccountDataError::InvalidRequest(format!(
                    "Gate Stock {instrument} is absent from the current symbol rules"
                ))
            })?;
        let active = history_get(&self.client, &self.credentials, ORDERS_PATH, &[]).await?;
        let active_order_ids = active
            .get("list")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AccountDataError::Transport("Gate Stock active orders omitted list".into())
            })?
            .iter()
            .filter_map(|row| row.get("order_id").and_then(value_string))
            .collect();
        Ok((commission_rate, active_order_ids))
    }

    async fn fetch_history_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, Venue::Gate, |market| market == MarketType::Stock)?;
        let (commission_rate, active_order_ids) = self.history_context(&instrument).await?;
        let (from, to) = whole_seconds(start_ms, end_ms);
        let mut page = 1_u64;
        let mut items = Vec::new();
        loop {
            let fields = [
                ("symbol", instrument.clone()),
                ("begin_time", from.to_string()),
                ("end_time", to.to_string()),
                ("page", page.to_string()),
                ("page_size", HISTORY_PAGE_SIZE.to_string()),
            ];
            let value =
                history_get(&self.client, &self.credentials, ORDER_HISTORY_PATH, &fields).await?;
            let rows = value.get("list").and_then(Value::as_array).ok_or_else(|| {
                AccountDataError::Transport("Gate Stock order history omitted list".into())
            })?;
            for row in rows {
                if let Some(fill) = gate_stock_history_fill(
                    row,
                    request,
                    &instrument,
                    &active_order_ids,
                    commission_rate,
                )? {
                    items.push(fill);
                }
            }
            let total_pages = value
                .get("total_page")
                .and_then(|value| {
                    value
                        .as_u64()
                        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
                })
                .unwrap_or(page);
            if rows.is_empty() || rows.len() < usize::from(HISTORY_PAGE_SIZE) || page >= total_pages
            {
                break;
            }
            page = page.saturating_add(1);
        }
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }

    /// `arbitern`'s three-second Gate Stock fill poll. It reads one 100-row terminal history page and
    /// one active-order set; the account stream owns initial seeding and bounded deduplication.
    pub(crate) async fn poll_terminal_fills(
        &self,
        account: &AccountScope,
    ) -> Result<Vec<TradeFill>, AccountDataError> {
        let runtime = self.runtime().await.map_err(map_order_error)?;
        self.refresh_rules_if_due(runtime)
            .await
            .map_err(map_order_error)?;
        let (active, history) = tokio::try_join!(
            async {
                self.private_request(Method::GET, ORDERS_PATH, "", None)
                    .await
                    .map_err(map_order_error)
            },
            async {
                self.private_request(
                    Method::GET,
                    ORDER_HISTORY_PATH,
                    &format!("page_size={HISTORY_PAGE_SIZE}"),
                    None,
                )
                .await
                .map_err(map_order_error)
            },
        )?;
        let active_order_ids = active
            .get("list")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AccountDataError::Transport("Gate Stock active orders omitted list".into())
            })?
            .iter()
            .filter_map(|row| row.get("order_id").and_then(value_string))
            .collect::<HashSet<_>>();
        let history_rows = history
            .get("list")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AccountDataError::Transport("Gate Stock order history omitted list".into())
            })?;
        let rules = runtime.rules.read().await;
        let mut fills = Vec::new();
        for row in history_rows {
            let symbol = history_text(row, "symbol")?;
            let commission_rate = rules
                .get(symbol)
                .map(|rule| rule.commission_rate)
                .ok_or_else(|| {
                    AccountDataError::Transport(format!(
                        "Gate Stock {symbol} is absent from the current symbol rules"
                    ))
                })?;
            if let Some(fill) = gate_stock_fill(row, account, &active_order_ids, commission_rate)? {
                fills.push(fill);
            }
        }
        fills.sort_by_key(|fill| fill.timestamp_ns);
        Ok(fills)
    }
}

#[async_trait]
impl OrderPreparationPort for GateStockOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderExecutionPort for GateStockOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        validate_day_order(&order)?;
        let runtime = self.runtime().await?;
        self.refresh_rules_if_due(runtime).await?;
        let rule = runtime
            .rules
            .read()
            .await
            .get(&order.instrument)
            .cloned()
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(format!(
                    "Gate Stock {} is absent from the current symbol rules",
                    order.instrument
                ))
            })?;
        if !rule.tradable {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Gate Stock {} is not fully tradable",
                order.instrument
            )));
        }
        let _commission_rate = rule.commission_rate;
        if self.active_symbols().await?.contains(&order.instrument) {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Gate Stock {} already has an active order",
                order.instrument
            )));
        }
        let body = stock_order_body(&order);
        let value = self.submit_request(&order, &body).await?;
        acknowledgement_from_response(order, &value)
    }
}

fn stock_order_body(order: &SubmitOrder) -> Value {
    let side = match order.side {
        OrderSide::Buy => 2,
        OrderSide::Sell => 1,
    };
    json!({
            "symbol": order.instrument,
            "side": side,
            "volume": order.quantity.to_string(),
            "price_type": "market",
            "trading_session": "regular",
            "time_in_force": "day",
            "client_order_id": order.client_order_id.as_str(),
    })
}

#[async_trait]
impl OrderRecoveryPort for GateStockOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        let value = self
            .private_request(Method::GET, ORDERS_PATH, "", None)
            .await?;
        open_orders::stock(&value, instruments)
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        let order_id = locator.venue_order_id.as_deref().ok_or_else(|| {
            OrderExecutionError::InvalidOrder(
                "Gate Stock recovery requires a venue order id".into(),
            )
        })?;
        let query = format!("order_ids={order_id}");
        let history = self
            .private_request(Method::GET, ORDER_HISTORY_PATH, &query, None)
            .await?;
        if let Some(row) = history
            .get("list")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter().find(|row| {
                    row.get("order_id").and_then(value_string).as_deref() == Some(order_id)
                })
            })
        {
            return terminal_state(locator, row);
        }
        let active = self
            .private_request(Method::GET, ORDERS_PATH, "", None)
            .await?;
        let pending = active
            .get("list")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.get("order_id").and_then(value_string).as_deref() == Some(order_id)
                })
            });
        Ok(OrderState {
            locator: locator.clone(),
            venue_order_id: Some(order_id.into()),
            status: if pending {
                OrderStatus::Open
            } else {
                OrderStatus::Pending
            },
            requested_quantity: Decimal::ZERO,
            filled_quantity: Decimal::ZERO,
            average_fill_price: None,
            source_version: None,
            observed_at_ns: unix_nanos()?,
        })
    }

    async fn cancel_order(
        &self,
        _locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        Err(OrderExecutionError::InvalidOrder(
            "arbitern Gate Stock product does not expose a cancellation path".into(),
        ))
    }
}

#[async_trait]
impl ExecutionHistoryPort for GateStockOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        self.fetch_history_fills(request).await
    }

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let _ = validate_history(request, Venue::Gate, |market| market == MarketType::Stock)?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

fn gate_stock_history_fill(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
    active_order_ids: &HashSet<String>,
    commission_rate: Decimal,
) -> Result<Option<TradeFill>, AccountDataError> {
    if history_text(row, "symbol")? != instrument {
        return Ok(None);
    }
    let Some(fill) = gate_stock_fill(row, &request.account, active_order_ids, commission_rate)?
    else {
        return Ok(None);
    };
    let timestamp_ns = fill.timestamp_ns;
    if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
        return Ok(None);
    }
    Ok(Some(fill))
}

fn gate_stock_fill(
    row: &Value,
    account: &AccountScope,
    active_order_ids: &HashSet<String>,
    commission_rate: Decimal,
) -> Result<Option<TradeFill>, AccountDataError> {
    let order_id = history_id(row, "order_id")?;
    if active_order_ids.contains(&order_id) {
        return Ok(None);
    }
    let filled = required_decimal(row, "fill_volume").map_err(map_order_error)?;
    if filled.is_zero() {
        return Ok(None);
    }
    let timestamp_seconds = history_u64(row, "time_done")?;
    let timestamp_ms = timestamp_seconds.checked_mul(1_000).ok_or_else(|| {
        AccountDataError::Transport("Gate Stock time_done is out of range".into())
    })?;
    let observed_at_ns = crate::execution::shared::history::millis_to_nanos(timestamp_ms)?;
    let price = row
        .get("avg_fill_price")
        .filter(|value| !value.is_null())
        .map(|_| required_decimal(row, "avg_fill_price"))
        .transpose()
        .map_err(map_order_error)?
        .unwrap_or_default();
    let signed_quantity = if required_u32(row, "side").map_err(map_order_error)? == 1 {
        -filled
    } else {
        filled
    };
    Ok(Some(TradeFill {
        account: account.clone(),
        market_type: MarketType::Stock,
        instrument: history_text(row, "symbol")?.into(),
        fill_id: format!("{order_id}:{timestamp_ms}"),
        venue_order_id: order_id,
        client_order_id: None,
        signed_quantity,
        price,
        fee_asset: Some("USDT".into()),
        fee: Some(-(filled * price * commission_rate)),
        liquidity: LiquidityRole::Unknown,
        cause: AccountOrderCause::Regular,
        timestamp_ns: observed_at_ns,
        source: "gate_stock_history".into(),
    }))
}

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if market_type == MarketType::Stock {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "gate",
            market_type: market_type.as_str(),
            detail: "Gate Stock adapter accepts only stock orders",
        })
    }
}

fn validate_day_order(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.time_in_force != TimeInForce::Ioc {
        return Err(OrderExecutionError::InvalidOrder(
            "arbitern Engine must submit IOC intent before Gate Stock maps it to day".into(),
        ));
    }
    Ok(())
}

fn gate_stock_tradable(value: &Value) -> Result<bool, OrderExecutionError> {
    let status = required_text(value, "trade_status")?;
    let mode = required_u32(value, "trade_mode")?;
    Ok(status != "closed" && ((mode & 4) != 0 || (mode & 3) == 3))
}

fn terminal_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let filled = required_decimal(value, "fill_volume")?.abs();
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: Some(required_id(value, "order_id")?),
        status: if filled.is_zero() {
            OrderStatus::Cancelled
        } else {
            OrderStatus::Filled
        },
        requested_quantity: filled,
        filled_quantity: filled,
        average_fill_price: optional_decimal(value, "avg_fill_price")?,
        source_version: value.get("time_done").and_then(Value::as_u64),
        observed_at_ns: unix_nanos()?,
    })
}

async fn consume_response(
    response: Result<reqwest::Response, reqwest::Error>,
    fallback_code: &str,
) -> Result<Value, OrderExecutionError> {
    let response = response.map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
    normalize_response(status, value, fallback_code)
}

async fn consume_submit_response(
    response: reqwest::Response,
    order: &SubmitOrder,
) -> Result<Value, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| OrderExecutionError::indeterminate(order, error.to_string()))?;
    normalize_response(status, value, "gate_stock_private")
}

fn normalize_response(
    status: u16,
    value: Value,
    fallback_code: &str,
) -> Result<Value, OrderExecutionError> {
    if !(200..300).contains(&status) {
        return Err(OrderExecutionError::rejected(
            status,
            value
                .get("label")
                .map_or_else(|| fallback_code.into(), value_string_owned),
            value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Gate Stock request rejected"),
        ));
    }
    if let Some(label) = value.get("label").and_then(Value::as_str) {
        if !label.is_empty() {
            return Err(OrderExecutionError::rejected(
                status,
                label,
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Gate Stock request rejected"),
            ));
        }
        return value.get("data").cloned().ok_or_else(|| {
            OrderExecutionError::Protocol("Gate Stock response omitted data".into())
        });
    }
    Ok(value)
}

fn acknowledgement_from_response(
    order: SubmitOrder,
    value: &Value,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let venue_order_id = value
        .get("id")
        .and_then(value_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(
                &order,
                "Gate Stock accepted response omitted a queryable order id",
            )
        })?;
    Ok(OrderAcknowledgement {
        venue: Venue::Gate,
        market_type: MarketType::Stock,
        instrument: order.instrument,
        venue_order_id,
        client_order_id: order.client_order_id,
        immediately_filled: Decimal::ZERO,
    })
}

fn required_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Gate Stock response omitted {field}"))
        })
}

fn required_u32(value: &Value, field: &str) -> Result<u32, OrderExecutionError> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Gate Stock response omitted {field}"))
        })
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, OrderExecutionError> {
    value
        .get(field)
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Gate Stock response omitted {field}"))
        })
        .and_then(decimal_value)
}

fn optional_decimal(value: &Value, field: &str) -> Result<Option<Decimal>, OrderExecutionError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => decimal_value(value).map(Some),
    }
}

fn decimal_value(value: &Value) -> Result<Decimal, OrderExecutionError> {
    value
        .as_str()
        .and_then(|value| Decimal::from_str(value).ok())
        .or_else(|| value.as_i64().map(Decimal::from))
        .or_else(|| value.as_u64().map(Decimal::from))
        .ok_or_else(|| OrderExecutionError::Protocol("Gate Stock decimal is invalid".into()))
}

fn required_id(value: &Value, field: &str) -> Result<String, OrderExecutionError> {
    value
        .get(field)
        .and_then(value_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Gate Stock response omitted {field}"))
        })
}

fn value_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
}

fn value_string_owned(value: &Value) -> String {
    value_string(value).unwrap_or_else(|| value.to_string())
}

fn unix_millis() -> Result<u64, OrderExecutionError> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| OrderExecutionError::Authentication("system clock before Unix epoch".into()))?
        .as_millis();
    u64::try_from(millis)
        .map_err(|_| OrderExecutionError::Authentication("system clock is out of range".into()))
}

fn unix_nanos() -> Result<i64, OrderExecutionError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| OrderExecutionError::Authentication("system clock before Unix epoch".into()))?
        .as_nanos();
    i64::try_from(nanos)
        .map_err(|_| OrderExecutionError::Authentication("system clock is out of range".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::AccountScope;

    fn sample_order() -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Gate,
            market_type: MarketType::Stock,
            instrument: "AAPL_US".into(),
            side: OrderSide::Buy,
            position_side: arb_domain::PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("gate-stock-submit").unwrap(),
        }
    }

    #[test]
    fn arbitern_gate_stock_requires_full_buy_and_sell_mode() {
        assert!(gate_stock_tradable(&json!({"trade_status":"open","trade_mode":3})).unwrap());
        assert!(gate_stock_tradable(&json!({"trade_status":"pre_market","trade_mode":4})).unwrap());
        assert!(!gate_stock_tradable(&json!({"trade_status":"open","trade_mode":1})).unwrap());
        assert!(!gate_stock_tradable(&json!({"trade_status":"closed","trade_mode":4})).unwrap());
    }

    #[test]
    fn arbitern_gate_stock_zero_fill_is_terminal_rejection() {
        let locator = OrderLocator {
            venue: Venue::Gate,
            market_type: MarketType::Stock,
            instrument: "AAPL_US".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("gate-stock-1").unwrap(),
        };
        let state = terminal_state(
            &locator,
            &json!({
                "order_id":"42","fill_volume":"0","avg_fill_price":null,"time_done":1
            }),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Cancelled);
        assert!(state.filled_quantity.is_zero());
    }

    #[test]
    fn accepted_response_without_order_id_is_indeterminate() {
        assert!(matches!(
            acknowledgement_from_response(
                sample_order(),
                &serde_json::json!({"status":"accepted"})
            ),
            Err(OrderExecutionError::Indeterminate { .. })
        ));
    }

    #[test]
    fn stock_submit_body_carries_the_client_order_id() {
        assert_eq!(
            stock_order_body(&sample_order())["client_order_id"],
            "gate-stock-submit"
        );
    }

    #[test]
    fn arbitern_gate_stock_fill_converts_time_done_seconds_and_uses_timestamp_id() {
        let fill = gate_stock_fill(
            &json!({
                "order_id":"42","symbol":"arbitern_US","side":1,"fill_volume":"2",
                "avg_fill_price":"500","time_done":1234
            }),
            &AccountScope {
                venue: Venue::Gate,
                account_id: "main".into(),
            },
            &HashSet::new(),
            Decimal::new(2, 3),
        )
        .unwrap()
        .unwrap();
        assert_eq!(fill.fill_id, "42:1234000");
        assert_eq!(fill.signed_quantity, Decimal::from(-2));
        assert_eq!(fill.fee, Some(Decimal::from(-2)));
        assert_eq!(fill.timestamp_ns, 1_234_000_000_000);
    }
}
