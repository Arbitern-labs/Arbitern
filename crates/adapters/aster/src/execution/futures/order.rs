//! Aster Futures 订单准备、执行、恢复与历史 Adapter 实现。
//!
//! 本模块接收统一 Futures 订单/历史请求，按杠杆档位和双向持仓模式调用签名 REST，并输出订单
//! 状态、成交及资金费；单向账户在初始化或执行前被阻断，且本模块不会切换交易所持仓模式。
//! 公共行情、账户实时事件和底层 EIP-712 请求工具分别由相邻模块负责。

use crate::{
    execution::shared::open_orders::parse_open_orders,
    execution::shared::order_identifier,
    shared::{
        AsterCredentials, AsterHistoryRequest, FUTURES_BASE, history_window, millis_to_nanos,
        order_client, signed_history_rows, signed_order_request, unix_nanos,
    },
};
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LeverageLimits,
    LiquidityRole, MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState,
    OrderStatus, OrderType, PositionSide, PrepareOrder, SubmitOrder, TimeInForce, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use reqwest::Method;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde_json::Value;
use std::{collections::HashMap, str::FromStr, sync::Arc, time::Duration};
use tokio::sync::{OnceCell, RwLock};

const POSITION_MODE_PATH: &str = "/fapi/v3/positionSide/dual";
const ACCOUNT_PATH: &str = "/fapi/v3/accountWithJoinMargin";
const LEVERAGE_BRACKET_PATH: &str = "/fapi/v3/leverageBracket";
const LEVERAGE_PATH: &str = "/fapi/v3/leverage";
const ORDER_PATH: &str = "/fapi/v3/order";
const OPEN_ORDERS_PATH: &str = "/fapi/v3/openOrders";
const USER_TRADES_PATH: &str = "/fapi/v3/userTrades";
const INCOME_PATH: &str = "/fapi/v3/income";
const OI_REMAINING_URL: &str =
    "https://www.asterdex.com/bapi/futures/v1/public/future/common/symbol/leverageoi/remaining";

#[derive(Debug, Clone, Eq, PartialEq)]
struct LeverageBracket {
    initial_leverage: u32,
    _notional_cap: Decimal,
}

struct FuturesRuntime {
    dual_side_position: bool,
    leverages: RwLock<HashMap<String, u32>>,
    brackets: HashMap<String, Vec<LeverageBracket>>,
}

#[derive(Clone)]
pub struct AsterFuturesOrderAdapter {
    client: reqwest::Client,
    credentials: AsterCredentials,
    runtime: Arc<OnceCell<FuturesRuntime>>,
}

impl AsterFuturesOrderAdapter {
    /// Builds one account-local Aster Futures order product.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the HTTP client cannot be built.
    pub fn new(credentials: AsterCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: order_client()?,
            credentials,
            runtime: Arc::new(OnceCell::new()),
        })
    }

    /// Loads `arbitern`'s captured position mode, current leverage and leverage brackets before the
    /// product is admitted to the execution registry.
    ///
    /// # Errors
    ///
    /// Preserves Aster authentication, transport, rejection and response-shape failures.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        self.runtime().await?;
        Ok(self)
    }

    async fn runtime(&self) -> Result<&FuturesRuntime, OrderExecutionError> {
        self.runtime
            .get_or_try_init(|| async {
                let (mode, account, brackets) = tokio::try_join!(
                    signed_order_request(
                        &self.client,
                        &self.credentials,
                        Method::GET,
                        FUTURES_BASE,
                        POSITION_MODE_PATH,
                        &[],
                    ),
                    signed_order_request(
                        &self.client,
                        &self.credentials,
                        Method::GET,
                        FUTURES_BASE,
                        ACCOUNT_PATH,
                        &[],
                    ),
                    signed_order_request(
                        &self.client,
                        &self.credentials,
                        Method::GET,
                        FUTURES_BASE,
                        LEVERAGE_BRACKET_PATH,
                        &[],
                    ),
                )?;
                let dual_side_position = parse_dual_side_position(&mode)?;
                Ok(FuturesRuntime {
                    dual_side_position,
                    leverages: RwLock::new(parse_current_leverages(&account)?),
                    brackets: parse_leverage_brackets(&brackets)?,
                })
            })
            .await
    }

    async fn refresh_leverage_brackets(
        &self,
    ) -> Result<HashMap<String, Vec<LeverageBracket>>, OrderExecutionError> {
        let value = signed_order_request(
            &self.client,
            &self.credentials,
            Method::GET,
            FUTURES_BASE,
            LEVERAGE_BRACKET_PATH,
            &[],
        )
        .await?;
        parse_leverage_brackets(&value)
    }

    fn leverage_limits_from_brackets(
        brackets: &[LeverageBracket],
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let max = brackets
            .iter()
            .map(|bracket| Decimal::from(bracket.initial_leverage))
            .max()
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Aster leverage brackets returned no rows".into())
            })?;
        Ok(LeverageLimits {
            min: Decimal::ONE,
            max,
            step: Decimal::ONE,
        })
    }

    async fn cached_leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let runtime = self.runtime().await?;
        let brackets = runtime.brackets.get(instrument).ok_or_else(|| {
            OrderExecutionError::InvalidOrder(format!(
                "Aster Futures leverage metadata has no {instrument}"
            ))
        })?;
        Self::leverage_limits_from_brackets(brackets)
    }

    async fn oi_remaining(
        &self,
        instrument: &str,
    ) -> Result<HashMap<u32, Decimal>, OrderExecutionError> {
        let response = self
            .client
            .get(OI_REMAINING_URL)
            .query(&[("symbol", instrument)])
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
        if !(200..300).contains(&status)
            || value.get("success").and_then(Value::as_bool) != Some(true)
            || value.get("code").and_then(Value::as_str) != Some("000000")
        {
            return Err(OrderExecutionError::rejected(
                status,
                value
                    .get("code")
                    .map_or_else(|| "aster_oi_remaining".into(), value_string),
                value
                    .get("message")
                    .or_else(|| value.get("msg"))
                    .and_then(Value::as_str)
                    .unwrap_or("Aster leverage OI remaining request failed"),
            ));
        }
        parse_oi_remaining(&value)
    }
}

#[async_trait]
impl OrderPreparationPort for AsterFuturesOrderAdapter {
    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let brackets = self.refresh_leverage_brackets().await?;
        let brackets = brackets.get(instrument).ok_or_else(|| {
            OrderExecutionError::InvalidOrder(format!(
                "Aster Futures leverage metadata has no {instrument}"
            ))
        })?;
        Self::leverage_limits_from_brackets(brackets)
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        require_market(preparation.order.market_type)?;
        OrderExecutionError::require_hedge_order(&preparation.order)?;
        let runtime = self.runtime().await?;
        OrderExecutionError::require_hedge_mode(
            runtime.dual_side_position,
            Venue::Aster,
            "Futures",
        )?;
        let instrument = &preparation.order.instrument;
        let order_notional = preparation.order.quantity * preparation.order.limit_price;
        let oi_remaining = self.oi_remaining(instrument).await?;
        let current_leverage = runtime.leverages.read().await.get(instrument).copied();
        let Some(leverage) = requested_leverage(preparation)? else {
            if let Some(current) = current_leverage {
                ensure_oi_capacity(&oi_remaining, current, order_notional, instrument)?;
            }
            return Ok(());
        };
        if !self
            .cached_leverage_limits(instrument)
            .await?
            .contains(Decimal::from(leverage))
        {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Aster requested leverage {leverage} is outside the exchange range"
            )));
        }
        ensure_oi_capacity(&oi_remaining, leverage, order_notional, instrument)?;
        if current_leverage == Some(leverage) {
            return Ok(());
        }
        let leverage_text = leverage.to_string();
        let value = signed_order_request(
            &self.client,
            &self.credentials,
            Method::POST,
            FUTURES_BASE,
            LEVERAGE_PATH,
            &[("symbol", instrument), ("leverage", &leverage_text)],
        )
        .await
        .map_err(|error| error.during(&format!("设置杠杆 {leverage}x")))?;
        let confirmed = required_u32(&value, "leverage")?;
        if confirmed != leverage {
            return Err(OrderExecutionError::Protocol(format!(
                "Aster applied leverage {confirmed} instead of requested {leverage}"
            )));
        }
        runtime
            .leverages
            .write()
            .await
            .insert(instrument.clone(), confirmed);
        Ok(())
    }
}

#[async_trait]
impl OrderExecutionPort for AsterFuturesOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        validate_ioc(&order)?;
        OrderExecutionError::require_hedge_order(&order)?;
        let runtime = self.runtime().await?;
        OrderExecutionError::require_hedge_mode(
            runtime.dual_side_position,
            Venue::Aster,
            "Futures",
        )?;
        let quantity = order.quantity.to_string();
        let price = order.limit_price.to_string();
        let params = order_params(&order, quantity.as_str(), price.as_str())?;
        let value = signed_order_request(
            &self.client,
            &self.credentials,
            Method::POST,
            FUTURES_BASE,
            ORDER_PATH,
            &params,
        )
        .await?;
        Ok(OrderAcknowledgement {
            venue: Venue::Aster,
            market_type: MarketType::Futures,
            instrument: order.instrument,
            venue_order_id: required_id(&value, "orderId")?,
            client_order_id: order.client_order_id,
            immediately_filled: required_decimal(&value, "executedQty")?,
        })
    }
}

#[async_trait]
impl OrderRecoveryPort for AsterFuturesOrderAdapter {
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

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        let identity = order_identifier(locator);
        let value = signed_order_request(
            &self.client,
            &self.credentials,
            Method::GET,
            FUTURES_BASE,
            ORDER_PATH,
            &[("symbol", locator.instrument.as_str()), identity],
        )
        .await?;
        parse_order_state(locator, &value)
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        let identity = order_identifier(locator);
        let value = signed_order_request(
            &self.client,
            &self.credentials,
            Method::DELETE,
            FUTURES_BASE,
            ORDER_PATH,
            &[("symbol", locator.instrument.as_str()), identity],
        )
        .await?;
        parse_order_state(locator, &value)
    }
}

#[async_trait]
impl ExecutionHistoryPort for AsterFuturesOrderAdapter {
    async fn fetch_fills(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = history_window(query, MarketType::Futures)?;
        let mut items = signed_history_rows(
            &self.client,
            &self.credentials,
            AsterHistoryRequest {
                base: FUTURES_BASE,
                path: USER_TRADES_PATH,
                instrument: &instrument,
                start_ms,
                end_ms,
                extra: &[],
            },
        )
        .await?
        .into_iter()
        .map(|row| futures_fill(&row, query, &instrument))
        .collect::<Result<Vec<_>, _>>()?;
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let (instrument, start_ms, end_ms) = history_window(query, MarketType::Futures)?;
        let mut items = signed_history_rows(
            &self.client,
            &self.credentials,
            AsterHistoryRequest {
                base: FUTURES_BASE,
                path: INCOME_PATH,
                instrument: &instrument,
                start_ms,
                end_ms,
                extra: &[("incomeType", "FUNDING_FEE")],
            },
        )
        .await?
        .into_iter()
        .filter(|row| {
            row.get("incomeType").and_then(Value::as_str) == Some("FUNDING_FEE")
                && row.get("symbol").and_then(Value::as_str) == Some(instrument.as_str())
        })
        .map(|row| futures_funding(&row, query, &instrument))
        .collect::<Result<Vec<_>, _>>()?;
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }
}

fn futures_fill(
    row: &Value,
    query: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = account_decimal(row, "qty")?;
    Ok(TradeFill {
        account: query.account.clone(),
        market_type: MarketType::Futures,
        instrument: instrument.into(),
        fill_id: account_id(row, "id")?,
        venue_order_id: account_id(row, "orderId")?,
        client_order_id: None,
        signed_quantity: if account_text(row, "side")? == "SELL" {
            -quantity
        } else {
            quantity
        },
        price: account_decimal(row, "price")?,
        fee_asset: Some(account_text(row, "commissionAsset")?.into()),
        fee: Some(-account_decimal(row, "commission")?),
        liquidity: if row.get("maker").and_then(Value::as_bool) == Some(true) {
            LiquidityRole::Maker
        } else {
            LiquidityRole::Taker
        },
        cause: AccountOrderCause::Regular,
        timestamp_ns: millis_to_nanos(account_u64(row, "time")?)?,
        source: "aster_futures_history".into(),
    })
}

fn futures_funding(
    row: &Value,
    query: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<FundingPayment, AccountDataError> {
    Ok(FundingPayment {
        account: query.account.clone(),
        market_type: MarketType::Futures,
        instrument: instrument.into(),
        payment_id: account_id(row, "tranId")?,
        asset: account_text(row, "asset")?.into(),
        amount: account_decimal(row, "income")?,
        timestamp_ns: millis_to_nanos(account_u64(row, "time")?)?,
        source: "aster_futures_history".into(),
    })
}

fn account_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Aster history omitted string field {field}"))
    })
}

fn account_id(row: &Value, field: &str) -> Result<String, AccountDataError> {
    row.get(field)
        .map(value_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Aster history omitted id field {field}"))
        })
}

fn account_decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    account_text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!("Aster history has invalid decimal field {field}"))
    })
}

fn account_u64(row: &Value, field: &str) -> Result<u64, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Aster history has invalid integer field {field}"))
        })
}

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if market_type == MarketType::Futures {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "aster",
            market_type: market_type.as_str(),
            detail: "Aster Futures adapter accepts only futures orders",
        })
    }
}

fn validate_ioc(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.order_type == OrderType::Limit && order.time_in_force != TimeInForce::Ioc {
        return Err(OrderExecutionError::InvalidOrder(
            "arbitern Aster Futures execution requires IOC".into(),
        ));
    }
    Ok(())
}

const fn side_text(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    }
}

fn position_side_text(side: PositionSide) -> Result<&'static str, OrderExecutionError> {
    match side {
        PositionSide::Long => Ok("LONG"),
        PositionSide::Short => Ok("SHORT"),
        PositionSide::OneWay => Err(OrderExecutionError::InvalidOrder(
            "Aster hedge mode requires a long or short leg role".into(),
        )),
    }
}

fn order_params<'a>(
    order: &'a SubmitOrder,
    quantity: &'a str,
    price: &'a str,
) -> Result<Vec<(&'a str, &'a str)>, OrderExecutionError> {
    let mut params = vec![
        ("symbol", order.instrument.as_str()),
        ("side", side_text(order.side)),
        (
            "type",
            match order.order_type {
                OrderType::Limit => "LIMIT",
                OrderType::Market => "MARKET",
            },
        ),
    ];
    if order.order_type == OrderType::Limit {
        params.extend([
            ("timeInForce", "IOC"),
            ("quantity", quantity),
            ("price", price),
        ]);
    } else {
        params.push(("quantity", quantity));
    }
    params.extend([
        ("newClientOrderId", order.client_order_id.as_str()),
        ("newOrderRespType", "RESULT"),
        ("positionSide", position_side_text(order.position_side)?),
    ]);
    Ok(params)
}

fn parse_dual_side_position(value: &Value) -> Result<bool, OrderExecutionError> {
    let enabled = required_bool(value, "dualSidePosition")?;
    OrderExecutionError::require_hedge_mode(enabled, Venue::Aster, "Futures")?;
    Ok(enabled)
}

fn parse_current_leverages(value: &Value) -> Result<HashMap<String, u32>, OrderExecutionError> {
    value
        .get("positions")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Aster accountWithJoinMargin omitted positions".into())
        })?
        .iter()
        .map(|row| {
            Ok((
                required_text(row, "symbol")?.to_owned(),
                required_u32(row, "leverage")?,
            ))
        })
        .collect()
}

fn parse_leverage_brackets(
    value: &Value,
) -> Result<HashMap<String, Vec<LeverageBracket>>, OrderExecutionError> {
    value
        .as_array()
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Aster leverageBracket is not an array".into())
        })?
        .iter()
        .map(|row| {
            let brackets = row
                .get("brackets")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Aster leverageBracket row omitted brackets".into(),
                    )
                })?
                .iter()
                .map(|bracket| {
                    Ok(LeverageBracket {
                        initial_leverage: required_u32(bracket, "initialLeverage")?,
                        _notional_cap: required_decimal(bracket, "notionalCap")?,
                    })
                })
                .collect::<Result<Vec<_>, OrderExecutionError>>()?;
            Ok((required_text(row, "symbol")?.to_owned(), brackets))
        })
        .collect()
}

fn parse_oi_remaining(value: &Value) -> Result<HashMap<u32, Decimal>, OrderExecutionError> {
    value
        .get("data")
        .and_then(|data| data.get("leverageOiRemainingMap"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Aster leverage OI response omitted leverageOiRemainingMap".into(),
            )
        })?
        .iter()
        .map(|(leverage, remaining)| {
            let leverage = leverage.parse::<u32>().map_err(|_| {
                OrderExecutionError::Protocol(
                    "Aster leverage OI map contains an invalid leverage key".into(),
                )
            })?;
            Ok((leverage, decimal_value(remaining)?))
        })
        .collect()
}

fn requested_leverage(preparation: &PrepareOrder) -> Result<Option<u32>, OrderExecutionError> {
    preparation
        .leverage
        .map(|value| {
            value.to_u32().ok_or_else(|| {
                OrderExecutionError::InvalidOrder("Aster leverage is out of range".into())
            })
        })
        .transpose()
}

fn ensure_oi_capacity(
    oi_remaining: &HashMap<u32, Decimal>,
    leverage: u32,
    order_notional: Decimal,
    instrument: &str,
) -> Result<(), OrderExecutionError> {
    let remaining = oi_remaining.get(&leverage).ok_or_else(|| {
        OrderExecutionError::InvalidOrder(format!(
            "Aster Futures {instrument} has no OI remaining value for leverage {leverage}"
        ))
    })?;
    if order_notional > *remaining {
        return Err(OrderExecutionError::InvalidOrder(format!(
            "Aster Futures {instrument} OI remaining is insufficient for leverage {leverage}"
        )));
    }
    Ok(())
}

fn parse_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: Some(required_id(value, "orderId")?),
        status: parse_status(required_text(value, "status")?)?,
        requested_quantity: required_decimal(value, "origQty")?,
        filled_quantity: required_decimal(value, "executedQty")?,
        average_fill_price: optional_decimal(value, "avgPrice")?,
        source_version: value.get("updateTime").and_then(Value::as_u64),
        observed_at_ns: unix_nanos().map_err(crate::shared::account_to_order_error)?,
    })
}

fn parse_status(value: &str) -> Result<OrderStatus, OrderExecutionError> {
    match value {
        "NEW" => Ok(OrderStatus::Open),
        "PARTIALLY_FILLED" => Ok(OrderStatus::PartiallyFilled),
        "FILLED" => Ok(OrderStatus::Filled),
        "CANCELED" => Ok(OrderStatus::Cancelled),
        "REJECTED" => Ok(OrderStatus::Rejected),
        "EXPIRED" => Ok(OrderStatus::Expired),
        other => Err(OrderExecutionError::Protocol(format!(
            "unknown Aster Futures order status {other}"
        ))),
    }
}

fn required_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Aster response omitted {field}")))
}

fn required_bool(value: &Value, field: &str) -> Result<bool, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_bool)
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Aster response omitted {field}")))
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
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Aster response omitted {field}")))
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, OrderExecutionError> {
    value
        .get(field)
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Aster response omitted {field}")))
        .and_then(decimal_value)
}

fn optional_decimal(value: &Value, field: &str) -> Result<Option<Decimal>, OrderExecutionError> {
    value.get(field).map(decimal_value).transpose()
}

fn decimal_value(value: &Value) -> Result<Decimal, OrderExecutionError> {
    value
        .as_str()
        .and_then(|value| Decimal::from_str(value).ok())
        .or_else(|| value.as_i64().map(Decimal::from))
        .or_else(|| value.as_u64().map(Decimal::from))
        .ok_or_else(|| OrderExecutionError::Protocol("Aster decimal field is invalid".into()))
}

fn required_id(value: &Value, field: &str) -> Result<String, OrderExecutionError> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_u64().map(|value| value.to_string()))
                .or_else(|| value.as_i64().map(|value| value.to_string()))
        })
        .filter(|value| !value.is_empty())
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Aster response omitted {field}")))
}

fn value_string(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

impl AsterFuturesOrderAdapter {
    /// `scope` is `None` for whole-product enumeration and the card leg instrument for
    /// single-card liquidation, where unsupported orders elsewhere must not block.
    async fn open_order_locators(
        &self,
        scope: Option<&str>,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        let value = signed_order_request(
            &self.client,
            &self.credentials,
            Method::GET,
            FUTURES_BASE,
            OPEN_ORDERS_PATH,
            &[],
        )
        .await?;
        parse_open_orders(&value, MarketType::Futures, scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hedge_orders_use_position_side_without_reduce_only() {
        assert_eq!(position_side_text(PositionSide::Long).unwrap(), "LONG");
        assert_eq!(position_side_text(PositionSide::Short).unwrap(), "SHORT");
        assert!(position_side_text(PositionSide::OneWay).is_err());
    }

    #[test]
    fn one_way_position_mode_is_rejected_before_runtime_publication() {
        assert!(
            parse_dual_side_position(&serde_json::json!({
                "dualSidePosition": false
            }))
            .is_err()
        );
        assert!(
            parse_dual_side_position(&serde_json::json!({
                "dualSidePosition": true
            }))
            .unwrap()
        );
    }

    #[test]
    fn hedge_order_params_encode_all_open_close_roles_without_reduce_only() {
        let cases = [
            (PositionSide::Long, OrderSide::Buy, false, "BUY", "LONG"),
            (PositionSide::Long, OrderSide::Sell, true, "SELL", "LONG"),
            (PositionSide::Short, OrderSide::Sell, false, "SELL", "SHORT"),
            (PositionSide::Short, OrderSide::Buy, true, "BUY", "SHORT"),
        ];
        for (position_side, side, reduce_only, expected_side, expected_position_side) in cases {
            let mut order = SubmitOrder {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                venue: Venue::Aster,
                market_type: MarketType::Futures,
                instrument: "BTCUSDT".into(),
                side,
                position_side,
                quantity: Decimal::ONE,
                limit_price: Decimal::from(100),
                time_in_force: TimeInForce::Ioc,
                reduce_only,
                client_order_id: arb_domain::ClientOrderId::new("aster-hedge-test").unwrap(),
            };
            OrderExecutionError::require_hedge_order(&order).unwrap();
            let params = order_params(&order, "1", "100").unwrap();
            assert_eq!(
                params
                    .iter()
                    .find(|(key, _)| *key == "side")
                    .map(|(_, value)| *value),
                Some(expected_side)
            );
            assert_eq!(
                params
                    .iter()
                    .find(|(key, _)| *key == "positionSide")
                    .map(|(_, value)| *value),
                Some(expected_position_side)
            );
            assert!(params.iter().all(|(key, _)| *key != "reduceOnly"));
            assert_eq!(
                params
                    .iter()
                    .find(|(key, _)| *key == "newClientOrderId")
                    .map(|(_, value)| *value),
                Some("aster-hedge-test")
            );
            order.reduce_only = !reduce_only;
            assert!(OrderExecutionError::require_hedge_order(&order).is_err());
        }
    }

    #[test]
    fn market_order_params_keep_position_side_without_limit_fields() {
        let mut order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: None,
            venue: Venue::Aster,
            market_type: MarketType::Futures,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(100),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("aster-market").unwrap(),
        };
        OrderExecutionError::require_hedge_order(&order).unwrap();
        let params = order_params(&order, "1", "100").unwrap();
        assert!(params.contains(&("type", "MARKET")));
        assert!(params.contains(&("positionSide", "LONG")));
        assert!(!params.iter().any(|(key, _)| *key == "price"));
        assert!(!params.iter().any(|(key, _)| *key == "timeInForce"));
        order.time_in_force = TimeInForce::PostOnly;
        assert!(validate_ioc(&order).is_ok());
    }

    #[test]
    fn parses_aster_brackets_and_current_leverages() {
        let brackets = parse_leverage_brackets(&serde_json::json!([{
            "symbol":"BTCUSDT",
            "brackets":[{"initialLeverage":20,"notionalCap":"50000"}]
        }]))
        .unwrap();
        assert_eq!(brackets["BTCUSDT"][0].initial_leverage, 20);
        let leverage = parse_current_leverages(&serde_json::json!({
            "positions":[{"symbol":"BTCUSDT","leverage":"20","positionSide":"BOTH"}]
        }))
        .unwrap();
        assert_eq!(leverage["BTCUSDT"], 20);
    }

    #[test]
    fn explicit_leverage_is_used_as_is_and_none_preserves_exchange_state() {
        let mut preparation = PrepareOrder {
            order: SubmitOrder {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                venue: Venue::Aster,
                market_type: MarketType::Futures,
                instrument: "BTCUSDT".into(),
                side: OrderSide::Buy,
                position_side: PositionSide::Long,
                quantity: Decimal::ONE,
                limit_price: Decimal::from(100),
                time_in_force: TimeInForce::Ioc,
                reduce_only: false,
                client_order_id: arb_domain::ClientOrderId::new("aster-lev-test").unwrap(),
            },
            current_quantity: Decimal::ZERO,
            leverage: Some(Decimal::ONE),
            quantity_step: None,
            min_quantity: None,
            min_notional: None,
        };
        assert_eq!(requested_leverage(&preparation).unwrap(), Some(1));
        preparation.leverage = Some(Decimal::from(7));
        assert_eq!(requested_leverage(&preparation).unwrap(), Some(7));
        preparation.leverage = None;
        assert_eq!(requested_leverage(&preparation).unwrap(), None);
    }
}
