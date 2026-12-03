//! Binance USDⓈ-M Futures 订单准备、执行、恢复与历史 Adapter 实现。
//!
//! 本模块接收统一 Futures 订单和执行历史请求，处理杠杆档位、初始化期双向持仓模式校验、签名
//! REST 及成交/资金费映射；订单执行前必须已有成功初始化缓存。它不负责公共行情轮询、账户私有
//! 流或 Spot/Stock 产品规则，也不会切换交易所持仓模式。

use crate::execution::shared::history::{
    TimeSlicedHistoryRequest, fetch_time_sliced_rows, millis_to_nanos, validate_query, value_text,
};
use crate::execution::shared::open_orders::{
    parse_open_orders, reject_open_algo_orders, signed_open_orders,
};
use crate::shared::private::{
    BinanceCredentials, build_client, header, normalize_order_state, order_payload, sign,
    signed_order_query, unix_millis, validate_locator, validate_order, value_as_string,
};
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LeverageLimits,
    LiquidityRole, MarketType, OrderAcknowledgement, OrderLocator, OrderState, PositionSide,
    PrepareOrder, SubmitOrder, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;

const PORTFOLIO_MARGIN_LIQUIDITY_RETRY_CODE: &str = "-4131";

#[derive(Clone)]
pub struct BinanceUsdmFuturesOrderAdapter {
    client: reqwest::Client,
    credentials: BinanceCredentials,
    recv_window_ms: u64,
    portfolio_margin: bool,
    leverage: Arc<Mutex<HashMap<String, u32>>>,
    brackets: Arc<Mutex<HashMap<String, Vec<LeverageBracket>>>>,
    hedge_mode: Arc<Mutex<Option<bool>>>,
}

impl BinanceUsdmFuturesOrderAdapter {
    /// Builds a Binance USDⓈ-M order client with a bounded request timeout.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] if the HTTP client cannot be built.
    pub fn new(credentials: BinanceCredentials) -> Result<Self, OrderExecutionError> {
        let client = build_client().map_err(OrderExecutionError::Authentication)?;
        Ok(Self {
            client,
            credentials,
            recv_window_ms: 5_000,
            portfolio_margin: false,
            leverage: Arc::new(Mutex::new(HashMap::new())),
            brackets: Arc::new(Mutex::new(HashMap::new())),
            hedge_mode: Arc::new(Mutex::new(None)),
        })
    }

    /// Selects Binance Portfolio Margin UM endpoints, matching `arbitern`'s account-mode branch.
    #[must_use]
    pub fn with_portfolio_margin(mut self) -> Self {
        self.portfolio_margin = true;
        self
    }

    /// Verifies Binance's configured UM position mode before exposing this adapter for execution.
    ///
    /// # Errors
    ///
    /// Returns the read, authentication, transport or response-shape error from Binance. A
    /// one-way account is rejected and is never changed by this adapter.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        let (base, path) = self.position_mode_path();
        let value = self
            .signed_parameter_request(reqwest::Method::GET, base, path, &[])
            .await?;
        let mode = parse_hedge_mode(&value)?;
        validate_hedge_mode(mode)?;
        *self.hedge_mode.lock().await = Some(mode);
        Ok(self)
    }

    const fn base_and_order_path(&self) -> (&'static str, &'static str) {
        if self.portfolio_margin {
            ("https://papi.binance.com", "/papi/v1/um/order")
        } else {
            ("https://fapi.binance.com", "/fapi/v1/order")
        }
    }

    const fn history_paths(&self) -> (&'static str, &'static str, &'static str) {
        if self.portfolio_margin {
            (
                "https://papi.binance.com",
                "/papi/v1/um/userTrades",
                "/papi/v1/um/income",
            )
        } else {
            (
                "https://fapi.binance.com",
                "/fapi/v1/userTrades",
                "/fapi/v1/income",
            )
        }
    }

    const fn leverage_paths(&self) -> (&'static str, &'static str, &'static str) {
        if self.portfolio_margin {
            (
                "https://papi.binance.com",
                "/papi/v1/um/leverageBracket",
                "/papi/v1/um/leverage",
            )
        } else {
            (
                "https://fapi.binance.com",
                "/fapi/v1/leverageBracket",
                "/fapi/v1/leverage",
            )
        }
    }

    async fn leverage_brackets(
        &self,
        instrument: &str,
    ) -> Result<Vec<LeverageBracket>, OrderExecutionError> {
        if let Some(brackets) = self.brackets.lock().await.get(instrument).cloned() {
            return Ok(brackets);
        }
        self.refresh_leverage_brackets(instrument).await
    }

    async fn refresh_leverage_brackets(
        &self,
        instrument: &str,
    ) -> Result<Vec<LeverageBracket>, OrderExecutionError> {
        let (base, bracket_path, _) = self.leverage_paths();
        let value = self
            .signed_parameter_request(
                reqwest::Method::GET,
                base,
                bracket_path,
                &[("symbol", instrument.to_owned())],
            )
            .await?;
        let row = value
            .as_array()
            .and_then(|rows| rows.first())
            .unwrap_or(&value);
        let brackets = row
            .get("brackets")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Binance leverage bracket response omitted brackets".into(),
                )
            })?;
        let brackets = brackets
            .iter()
            .map(|bracket| {
                Ok(LeverageBracket {
                    leverage: bracket
                        .get("initialLeverage")
                        .and_then(Value::as_u64)
                        .and_then(|value| u32::try_from(value).ok())
                        .ok_or_else(|| {
                            OrderExecutionError::Protocol(
                                "Binance leverage bracket omitted initialLeverage".into(),
                            )
                        })?,
                    _notional_cap: decimal_value(bracket.get("notionalCap")).ok_or_else(|| {
                        OrderExecutionError::Protocol(
                            "Binance leverage bracket omitted notionalCap".into(),
                        )
                    })?,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.brackets
            .lock()
            .await
            .insert(instrument.to_owned(), brackets.clone());
        Ok(brackets)
    }

    fn leverage_limits_from_brackets(
        brackets: &[LeverageBracket],
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let max = brackets
            .iter()
            .map(|bracket| Decimal::from(bracket.leverage))
            .max()
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Binance leverage bracket response is empty".into())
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
        Self::leverage_limits_from_brackets(&self.leverage_brackets(instrument).await?)
    }

    const fn position_mode_path(&self) -> (&'static str, &'static str) {
        if self.portfolio_margin {
            ("https://papi.binance.com", "/papi/v1/um/positionSide/dual")
        } else {
            ("https://fapi.binance.com", "/fapi/v1/positionSide/dual")
        }
    }

    async fn signed_parameter_request(
        &self,
        method: reqwest::Method,
        base: &str,
        path: &str,
        parameters: &[(&str, String)],
    ) -> Result<Value, OrderExecutionError> {
        let timestamp = unix_millis().map_err(OrderExecutionError::Authentication)?;
        let payload = {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (key, value) in parameters {
                serializer.append_pair(key, value);
            }
            serializer.append_pair("recvWindow", &self.recv_window_ms.to_string());
            serializer.append_pair("timestamp", &timestamp.to_string());
            serializer.finish()
        };
        let signature = sign(self.credentials.api_secret(), &payload)
            .map_err(OrderExecutionError::Authentication)?;
        let query = format!("{payload}&signature={signature}");
        let response = self
            .client
            .request(method, format!("{base}{path}?{query}"))
            .header(
                "X-MBX-APIKEY",
                header(self.credentials.api_key()).map_err(OrderExecutionError::Authentication)?,
            )
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| {
            OrderExecutionError::Protocol(format!("invalid Binance JSON: {error}"))
        })?;
        if !(200..300).contains(&status) || value.get("code").is_some() {
            let code = value.get("code").and_then(Value::as_i64).ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Binance preparation rejection omitted a valid code".into(),
                )
            })?;
            let message = value
                .get("msg")
                .and_then(Value::as_str)
                .filter(|message| !message.is_empty())
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Binance preparation rejection omitted a valid message".into(),
                    )
                })?;
            return Err(crate::shared::private::order_rejection(
                status,
                code.to_string(),
                message,
            ));
        }
        Ok(value)
    }

    async fn hedge_mode(&self) -> Result<bool, OrderExecutionError> {
        cached_hedge_mode(*self.hedge_mode.lock().await)
    }

    async fn set_leverage(
        &self,
        instrument: &str,
        leverage: u32,
    ) -> Result<u32, OrderExecutionError> {
        let (base, _, leverage_path) = self.leverage_paths();
        let value = self
            .signed_parameter_request(
                reqwest::Method::POST,
                base,
                leverage_path,
                &[
                    ("symbol", instrument.to_owned()),
                    ("leverage", leverage.to_string()),
                ],
            )
            .await?;
        let actual = value
            .get("leverage")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Binance leverage response omitted the applied leverage".into(),
                )
            })?;
        if actual != leverage {
            return Err(OrderExecutionError::Protocol(format!(
                "Binance applied leverage {actual} instead of requested {leverage}"
            )));
        }
        Ok(actual)
    }

    async fn submit_once(
        &self,
        order: &SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        let timestamp = unix_millis().map_err(OrderExecutionError::Authentication)?;
        let payload = order_payload(order, timestamp, self.recv_window_ms);
        let signature = sign(self.credentials.api_secret(), &payload)
            .map_err(OrderExecutionError::Authentication)?;
        let body = format!("{payload}&signature={signature}");
        let (base, order_path) = self.base_and_order_path();
        let response = self
            .client
            .post(format!("{base}{order_path}"))
            .header(
                "X-MBX-APIKEY",
                header(self.credentials.api_key()).map_err(OrderExecutionError::Authentication)?,
            )
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|error| OrderExecutionError::indeterminate(order, error.to_string()))?;
        let status = response.status().as_u16();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| OrderExecutionError::indeterminate(order, error.to_string()))?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
            OrderExecutionError::indeterminate(order, format!("invalid JSON response: {error}"))
        })?;
        parse_order_response(status, &value, order)
    }
}

#[async_trait]
impl ExecutionHistoryPort for BinanceUsdmFuturesOrderAdapter {
    async fn fetch_fills(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = validate_query(query, accepts_usdm)?;
        let (base, fills_path, _) = self.history_paths();
        let mut fills = fetch_time_sliced_rows(
            &self.client,
            &self.credentials,
            TimeSlicedHistoryRequest {
                base,
                path: fills_path,
                recv_window_ms: self.recv_window_ms,
                instrument: &instrument,
                start_ms,
                end_ms,
                outer_window_ms: 604_800_000,
                extra: &[],
            },
        )
        .await?
        .into_iter()
        .map(|row| parse_usdm_fill(&row, query, &instrument))
        .collect::<Result<Vec<_>, _>>()?;
        fills.sort_by_key(|left| left.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items: fills,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let (instrument, start_ms, end_ms) = validate_query(query, accepts_usdm)?;
        let (base, _, funding_path) = self.history_paths();
        let mut fundings = fetch_time_sliced_rows(
            &self.client,
            &self.credentials,
            TimeSlicedHistoryRequest {
                base,
                path: funding_path,
                recv_window_ms: self.recv_window_ms,
                instrument: &instrument,
                start_ms,
                end_ms,
                outer_window_ms: 604_800_000,
                extra: &[("incomeType", "FUNDING_FEE")],
            },
        )
        .await?
        .into_iter()
        .filter(|row| {
            row.get("incomeType").and_then(Value::as_str) == Some("FUNDING_FEE")
                && row.get("symbol").and_then(Value::as_str) == Some(instrument.as_str())
        })
        .map(|row| parse_usdm_funding(&row, query, &instrument))
        .collect::<Result<Vec<_>, _>>()?;
        fundings.sort_by_key(|left| left.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items: fundings,
            next_cursor: None,
        })
    }
}

fn parse_usdm_fill(
    row: &Value,
    query: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let side = history_text(row, "side")?;
    let quantity = history_decimal(row, "qty")?;
    let commission = history_decimal(row, "commission")?;
    Ok(TradeFill {
        account: query.account.clone(),
        market_type: query.market_type,
        instrument: instrument.into(),
        fill_id: history_id(row, "id")?,
        venue_order_id: history_id(row, "orderId")?,
        client_order_id: None,
        signed_quantity: if side == "SELL" { -quantity } else { quantity },
        price: history_decimal(row, "price")?,
        fee_asset: Some(history_text(row, "commissionAsset")?.into()),
        fee: Some(-commission),
        liquidity: if row.get("maker").and_then(Value::as_bool) == Some(true) {
            LiquidityRole::Maker
        } else {
            LiquidityRole::Taker
        },
        cause: AccountOrderCause::Regular,
        timestamp_ns: millis_to_nanos(history_u64(row, "time")?)?,
        source: "binance_usdm_history".into(),
    })
}

fn parse_usdm_funding(
    row: &Value,
    query: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<FundingPayment, AccountDataError> {
    Ok(FundingPayment {
        account: query.account.clone(),
        market_type: query.market_type,
        instrument: instrument.into(),
        payment_id: history_id(row, "tranId")?,
        asset: history_text(row, "asset")?.into(),
        amount: history_decimal(row, "income")?,
        timestamp_ns: millis_to_nanos(history_u64(row, "time")?)?,
        source: "binance_usdm_history".into(),
    })
}

fn history_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Binance history omitted string field {field}"))
    })
}

fn history_id(row: &Value, field: &str) -> Result<String, AccountDataError> {
    row.get(field).map(value_text).ok_or_else(|| {
        AccountDataError::Transport(format!("Binance history omitted id field {field}"))
    })
}

fn history_decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    history_text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!("Binance history has invalid decimal field {field}"))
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
            AccountDataError::Transport(format!(
                "Binance history has invalid integer field {field}"
            ))
        })
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct LeverageBracket {
    leverage: u32,
    _notional_cap: Decimal,
}

const fn accepts_usdm(market: MarketType) -> bool {
    matches!(
        market,
        MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
    )
}

fn decimal_value(value: Option<&Value>) -> Option<Decimal> {
    value.and_then(|value| {
        value
            .as_str()
            .and_then(|value| value.parse().ok())
            .or_else(|| value.to_string().parse().ok())
    })
}

#[async_trait]
impl OrderExecutionPort for BinanceUsdmFuturesOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate_order(&order, accepts_usdm)?;
        OrderExecutionError::require_hedge_order(&order)?;
        validate_position_mode(order.position_side, self.hedge_mode().await?)?;
        let mut retried_4131 = false;
        loop {
            match self.submit_once(&order).await {
                Err(error)
                    if should_retry_portfolio_margin_4131(
                        &error,
                        self.portfolio_margin,
                        retried_4131,
                    ) =>
                {
                    retried_4131 = true;
                }
                result => return result,
            }
        }
    }
}

fn parse_order_response(
    status: u16,
    value: &Value,
    order: &SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    if !(200..300).contains(&status) || value.get("code").is_some() {
        let code = value.get("code").and_then(Value::as_i64).ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "rejection response has invalid code")
        })?;
        let message = value
            .get("msg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .ok_or_else(|| {
                OrderExecutionError::indeterminate(order, "rejection response has invalid message")
            })?;
        return Err(crate::shared::private::order_rejection(
            status,
            code.to_string(),
            message,
        ));
    }
    let venue_order_id = value
        .get("orderId")
        .and_then(value_as_string)
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "success response has no orderId")
        })?;
    let immediately_filled = value
        .get("executedQty")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "success response has invalid executedQty")
        })?;
    Ok(OrderAcknowledgement {
        venue: Venue::Binance,
        market_type: order.market_type,
        instrument: order.instrument.clone(),
        venue_order_id,
        client_order_id: order.client_order_id.clone(),
        immediately_filled,
    })
}

fn should_retry_portfolio_margin_4131(
    error: &OrderExecutionError,
    portfolio_margin: bool,
    already_retried: bool,
) -> bool {
    portfolio_margin
        && !already_retried
        && matches!(
            error,
            OrderExecutionError::Rejected { code, .. }
                if code == PORTFOLIO_MARGIN_LIQUIDITY_RETRY_CODE
        )
}

#[async_trait]
impl OrderPreparationPort for BinanceUsdmFuturesOrderAdapter {
    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let brackets = self.refresh_leverage_brackets(instrument).await?;
        Self::leverage_limits_from_brackets(&brackets)
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        validate_order(&preparation.order, accepts_usdm)?;
        OrderExecutionError::require_hedge_order(&preparation.order)?;
        validate_position_mode(preparation.order.position_side, self.hedge_mode().await?)?;
        let Some(leverage) = requested_leverage(preparation)? else {
            return Ok(());
        };
        if !self
            .cached_leverage_limits(&preparation.order.instrument)
            .await?
            .contains(Decimal::from(leverage))
        {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Binance requested leverage {leverage} is outside the exchange range"
            )));
        }
        if self
            .leverage
            .lock()
            .await
            .get(&preparation.order.instrument)
            .copied()
            == Some(leverage)
        {
            return Ok(());
        }
        let actual = self
            .set_leverage(&preparation.order.instrument, leverage)
            .await
            .map_err(|error| error.during(&format!("设置杠杆 {leverage}x")))?;
        self.leverage
            .lock()
            .await
            .insert(preparation.order.instrument.clone(), actual);
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for BinanceUsdmFuturesOrderAdapter {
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
        self.recover_order(reqwest::Method::GET, locator).await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        self.recover_order(reqwest::Method::DELETE, locator).await
    }
}

impl BinanceUsdmFuturesOrderAdapter {
    async fn recover_order(
        &self,
        method: reqwest::Method,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator, accepts_usdm)?;
        let timestamp = unix_millis().map_err(OrderExecutionError::Authentication)?;
        let query = signed_order_query(locator, timestamp, self.recv_window_ms, &self.credentials)?;
        let response = self
            .client
            .request(method, {
                let (base, order_path) = self.base_and_order_path();
                format!("{base}{order_path}?{query}")
            })
            .header(
                "X-MBX-APIKEY",
                header(self.credentials.api_key()).map_err(OrderExecutionError::Authentication)?,
            )
            .send()
            .await
            .map_err(|error| {
                OrderExecutionError::indeterminate_locator(locator, error.to_string())
            })?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| {
            OrderExecutionError::indeterminate_locator(
                locator,
                format!("invalid JSON response: {error}"),
            )
        })?;
        if !(200..300).contains(&status) || value.get("code").is_some() {
            let code = value.get("code").and_then(Value::as_i64).ok_or_else(|| {
                OrderExecutionError::indeterminate_locator(
                    locator,
                    "recovery response has invalid code",
                )
            })?;
            let message = value
                .get("msg")
                .and_then(Value::as_str)
                .filter(|message| !message.is_empty())
                .ok_or_else(|| {
                    OrderExecutionError::indeterminate_locator(
                        locator,
                        "recovery response has invalid message",
                    )
                })?;
            return Err(crate::shared::private::order_rejection(
                status,
                code.to_string(),
                message,
            ));
        }
        normalize_order_state(locator, &value)
    }
}

fn requested_leverage(preparation: &PrepareOrder) -> Result<Option<u32>, OrderExecutionError> {
    preparation
        .leverage
        .map(|value| {
            value.to_u32().ok_or_else(|| {
                OrderExecutionError::InvalidOrder("Binance leverage is out of range".into())
            })
        })
        .transpose()
}

fn parse_hedge_mode(value: &Value) -> Result<bool, OrderExecutionError> {
    value
        .get("dualSidePosition")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Binance position mode omitted dualSidePosition".into())
        })
}

fn validate_hedge_mode(hedge_mode: bool) -> Result<(), OrderExecutionError> {
    OrderExecutionError::require_hedge_mode(hedge_mode, Venue::Binance, "USDⓈ-M Futures")
}

fn cached_hedge_mode(mode: Option<bool>) -> Result<bool, OrderExecutionError> {
    let mode = mode.ok_or_else(|| {
        OrderExecutionError::InvalidOrder(
            "Binance USDⓈ-M Futures order adapter must be initialized before execution".into(),
        )
    })?;
    validate_hedge_mode(mode)?;
    Ok(mode)
}

fn validate_position_mode(
    position_side: PositionSide,
    hedge_mode: bool,
) -> Result<(), OrderExecutionError> {
    OrderExecutionError::require_hedge_mode(hedge_mode, Venue::Binance, "USDⓈ-M Futures")?;
    match position_side {
        PositionSide::Long | PositionSide::Short => Ok(()),
        PositionSide::OneWay => Err(OrderExecutionError::InvalidOrder(
            "Binance USDⓈ-M Futures requires a long or short hedge leg".into(),
        )),
    }
}

impl BinanceUsdmFuturesOrderAdapter {
    /// `scope` is `None` for whole-product enumeration and the card leg instrument for
    /// single-card liquidation, where unsupported orders elsewhere must not block.
    async fn open_order_locators(
        &self,
        scope: Option<&str>,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        let (base, path) = if self.portfolio_margin {
            ("https://papi.binance.com", "/papi/v1/um/openOrders")
        } else {
            ("https://fapi.binance.com", "/fapi/v1/openOrders")
        };
        let value = signed_open_orders(
            &self.client,
            &self.credentials,
            base,
            path,
            self.recv_window_ms,
        )
        .await?;
        let orders = parse_open_orders(&value, MarketType::UsdmFutures, scope)?;
        let algo_path = if self.portfolio_margin {
            "/papi/v1/um/algo/openAlgoOrders"
        } else {
            "/fapi/v1/openAlgoOrders"
        };
        let algo_orders = signed_open_orders(
            &self.client,
            &self.credentials,
            base,
            algo_path,
            self.recv_window_ms,
        )
        .await?;
        reject_open_algo_orders(&algo_orders, scope)?;
        Ok(orders)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{OrderSide, PositionSide, TimeInForce};

    fn order(market_type: MarketType) -> SubmitOrder {
        let mut order = arb_adapter_testkit::submit_order_with_client_order_id(
            Venue::Binance,
            market_type,
            "arb-1",
        );
        order.position_side = PositionSide::Long;
        order.time_in_force = TimeInForce::Gtc;
        order
    }

    #[test]
    fn accepts_usdm_compatibility_market_names() {
        for market in [
            MarketType::Swap,
            MarketType::UsdmFutures,
            MarketType::Futures,
        ] {
            assert!(validate_order(&order(market), accepts_usdm).is_ok());
        }
    }

    #[test]
    fn rejects_spot_market() {
        assert!(matches!(
            validate_order(&order(MarketType::Spot), accepts_usdm),
            Err(OrderExecutionError::UnsupportedMarket { .. })
        ));
    }

    #[test]
    fn hedge_mode_encodes_all_open_close_roles_without_reduce_only() {
        let cases = [
            (PositionSide::Long, OrderSide::Buy, false, "BUY", "LONG"),
            (PositionSide::Long, OrderSide::Sell, true, "SELL", "LONG"),
            (PositionSide::Short, OrderSide::Sell, false, "SELL", "SHORT"),
            (PositionSide::Short, OrderSide::Buy, true, "BUY", "SHORT"),
        ];
        for (position_side, side, reduce_only, expected_side, expected_position_side) in cases {
            let mut order = order(MarketType::UsdmFutures);
            order.position_side = position_side;
            order.side = side;
            order.reduce_only = reduce_only;
            assert!(validate_order(&order, accepts_usdm).is_ok());
            OrderExecutionError::require_hedge_order(&order).unwrap();
            let encoded = order_payload(&order, 1_700_000_000_000, 5_000);
            assert!(encoded.contains(&format!("side={expected_side}")));
            assert!(encoded.contains(&format!("positionSide={expected_position_side}")));
            assert!(!encoded.contains("reduceOnly"));
        }
    }

    #[test]
    fn futures_market_keeps_position_side_without_limit_fields() {
        let mut order = order(MarketType::UsdmFutures);
        order.order_type = arb_domain::OrderType::Market;
        order.time_in_force = TimeInForce::Gtc;
        let encoded = order_payload(&order, 1_700_000_000_000, 5_000);
        assert!(encoded.contains("type=MARKET"));
        assert!(encoded.contains("positionSide=LONG"));
        assert!(encoded.contains("newClientOrderId=x-aG7DMMNcarb-1"));
        assert!(!encoded.contains("price="));
        assert!(!encoded.contains("timeInForce="));
    }

    #[test]
    fn position_mode_validation_rejects_mismatched_order_side() {
        assert!(validate_position_mode(PositionSide::Long, true).is_ok());
        assert!(validate_position_mode(PositionSide::Short, true).is_ok());
        assert!(validate_position_mode(PositionSide::OneWay, false).is_err());
        assert!(validate_position_mode(PositionSide::OneWay, true).is_err());
        assert!(validate_position_mode(PositionSide::Long, false).is_err());
    }

    #[test]
    fn one_way_position_mode_response_is_rejected() {
        assert!(validate_hedge_mode(false).is_err());
        assert!(parse_hedge_mode(&serde_json::json!({})).is_err());
        assert!(parse_hedge_mode(&serde_json::json!({"dualSidePosition": true})).unwrap());
    }

    #[test]
    fn execution_mode_guard_requires_successful_initialization() {
        assert!(cached_hedge_mode(None).is_err());
        assert!(cached_hedge_mode(Some(false)).is_err());
        assert!(cached_hedge_mode(Some(true)).unwrap());
    }

    #[test]
    fn portfolio_margin_4131_is_bounded_to_one_retry() {
        let order = order(MarketType::UsdmFutures);
        let error = parse_order_response(
            400,
            &serde_json::json!({"code": -4131, "msg": "insufficient liquidity"}),
            &order,
        )
        .unwrap_err();

        assert!(should_retry_portfolio_margin_4131(&error, true, false));
        assert!(!should_retry_portfolio_margin_4131(&error, true, true));
        assert!(!should_retry_portfolio_margin_4131(&error, false, false));

        let other_error = parse_order_response(
            400,
            &serde_json::json!({"code": -2019, "msg": "margin is insufficient"}),
            &order,
        )
        .unwrap_err();
        assert!(!should_retry_portfolio_margin_4131(
            &other_error,
            true,
            false
        ));
    }

    #[test]
    fn retry_response_parser_keeps_original_client_identity() {
        let order = order(MarketType::UsdmFutures);
        let acknowledgement = parse_order_response(
            200,
            &serde_json::json!({"orderId": 17, "executedQty": "0"}),
            &order,
        )
        .unwrap();
        assert_eq!(
            acknowledgement.client_order_id, order.client_order_id,
            "a retry must keep the caller's client id"
        );
    }

    #[test]
    fn malformed_order_response_is_indeterminate() {
        let order = order(MarketType::UsdmFutures);
        for (status, value) in [
            (500, serde_json::json!({"message": "gateway failure"})),
            (400, serde_json::json!({"code": -2010})),
            (
                200,
                serde_json::json!({"orderId": 17, "executedQty": "bad"}),
            ),
        ] {
            assert!(matches!(
                parse_order_response(status, &value, &order),
                Err(OrderExecutionError::Indeterminate { .. })
            ));
        }
    }

    #[test]
    fn explicit_leverage_is_used_as_is_and_none_preserves_exchange_state() {
        let mut preparation = PrepareOrder {
            order: order(MarketType::UsdmFutures),
            current_quantity: Decimal::ZERO,
            quantity_step: None,
            min_quantity: None,
            min_notional: None,
            leverage: Some(Decimal::ONE),
        };
        assert_eq!(requested_leverage(&preparation).unwrap(), Some(1));
        preparation.leverage = Some(Decimal::from(7));
        assert_eq!(requested_leverage(&preparation).unwrap(), Some(7));
        preparation.leverage = None;
        assert_eq!(requested_leverage(&preparation).unwrap(), None);
    }
}
