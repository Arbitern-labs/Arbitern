//! 实现 Gate Futures/Swap 双向持仓的手动杠杆准备、提交、恢复和成交历史，保留账户现有保证金模式。
//! 输入统一订单、合约规格及恢复/历史请求，调用签名 REST 并输出统一订单、成交或准备结果。
//! Gate 合约数量在查询恢复时按对应的 `quanto_multiplier` 还原为基础币数量。
//! 本模块不采集公共行情、不维护账户快照或私有事件流。
//! 初始化只检查双向持仓，不代替用户修改交易所持仓模式；定量平仓按 size 符号与 `reduce_only` 编码。

#![allow(clippy::missing_errors_doc)]

use crate::execution::shared::history::{
    PAGE_SIZE, decimal, futures_trade_fill, id, seconds_to_nanos, signed_get as history_get, text,
    validate_history, whole_seconds,
};
use crate::execution::shared::open_orders;
use crate::shared::private::{
    BASE_URL, GateContractSpec, GateCredentials, GatePrivateRestError, gate_text,
    normalize_order_state_with_multiplier, order_rejection, private_client, signed_request, tif,
    value_as_string,
};
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LeverageLimits, MarketType,
    OrderAcknowledgement, OrderLocator, OrderSide, OrderState, PositionSide, PrepareOrder,
    SubmitOrder, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::Serialize;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::RwLock;

const ACCOUNT_PATH: &str = "/futures/usdt/accounts";
const POSITIONS_PATH: &str = "/futures/usdt/positions";
const RISK_LIMIT_TIERS_PATH: &str = "/futures/usdt/risk_limit_tiers";
const DUAL_POSITION_PREFIX: &str = "/futures/usdt/dual_comp/positions/";
const LEVERAGE_SUFFIX: &str = "/leverage";
const RISK_LIMIT_SUFFIX: &str = "/risk_limit";
const UNIFIED_MARGIN_MODE: i64 = 2;
const MY_TRADES_PATH: &str = "/futures/usdt/my_trades";
const ACCOUNT_BOOK_PATH: &str = "/futures/usdt/account_book";

#[derive(Clone)]
pub struct GateFuturesOrderAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
    contracts: HashMap<String, Decimal>,
    expected_market_type: MarketType,
    account_mode: Arc<RwLock<Option<GateAccountMode>>>,
    risk_tiers: Arc<RwLock<HashMap<String, Vec<GateRiskTier>>>>,
    leverage_limits: Arc<RwLock<HashMap<String, LeverageLimits>>>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct GateAccountMode {
    dual: bool,
    unified_margin: bool,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct GateRiskTier {
    risk_limit: Decimal,
    leverage_max: Decimal,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct GatePositionSettings {
    isolated: bool,
    leverage: Decimal,
    cross_leverage_limit: Decimal,
    risk_limit: Decimal,
}

impl GateFuturesOrderAdapter {
    /// Builds a Gate USDT Futures order client.
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_order)?,
            credentials,
            contracts: HashMap::new(),
            expected_market_type: MarketType::Futures,
            account_mode: Arc::new(RwLock::new(None)),
            risk_tiers: Arc::new(RwLock::new(HashMap::new())),
            leverage_limits: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    pub(crate) fn new_for_market_type(
        credentials: GateCredentials,
        market_type: MarketType,
    ) -> Result<Self, OrderExecutionError> {
        let mut adapter = Self::new(credentials)?;
        adapter.expected_market_type = market_type;
        Ok(adapter)
    }

    #[must_use]
    pub fn with_contracts(mut self, contracts: impl IntoIterator<Item = GateContractSpec>) -> Self {
        self.contracts = contracts
            .into_iter()
            .map(|spec| (spec.instrument, spec.quanto_multiplier))
            .collect();
        self
    }

    fn contract_multiplier(&self, locator: &OrderLocator) -> Result<Decimal, OrderExecutionError> {
        let multiplier = self
            .contracts
            .get(&locator.instrument)
            .copied()
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(format!(
                    "missing Gate contract multiplier for {}",
                    locator.instrument
                ))
            })?;
        if multiplier <= Decimal::ZERO {
            return Err(OrderExecutionError::InvalidOrder(
                "Gate contract multiplier must be positive".into(),
            ));
        }
        Ok(multiplier)
    }

    /// Captures Gate's position and margin mode before this product becomes executable.
    ///
    /// `arbitern` treats `dual_plus` as unsupported and keeps the captured mode for the product
    /// lifetime. The same boundary is used here instead of inferring mode from a submitted order.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        let value = self.signed_get(ACCOUNT_PATH, "").await?;
        let position_mode = value
            .get("position_mode")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Gate futures account response omitted position_mode".into(),
                )
            })?;
        if position_mode == "dual_plus" {
            return Err(OrderExecutionError::InvalidOrder(
                "Gate futures dual_plus position mode is unsupported by arbitern".into(),
            ));
        }
        OrderExecutionError::require_hedge_mode(position_mode == "dual", Venue::Gate, "USDT 合约")?;
        let margin_mode = value
            .get("margin_mode")
            .and_then(value_as_i64)
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Gate futures account response omitted margin_mode".into(),
                )
            })?;
        *self.account_mode.write().await = Some(GateAccountMode {
            dual: position_mode == "dual",
            unified_margin: margin_mode == UNIFIED_MARGIN_MODE,
        });
        Ok(self)
    }

    async fn checked_account_mode(&self) -> Result<GateAccountMode, OrderExecutionError> {
        let mode = self
            .account_mode
            .read()
            .await
            .as_ref()
            .copied()
            .ok_or_else(|| OrderExecutionError::InvalidOrder("Gate 合约账户尚未就绪。".into()))?;
        OrderExecutionError::require_hedge_mode(mode.dual, Venue::Gate, "USDT 合约")?;
        Ok(mode)
    }

    async fn signed_get(&self, path: &str, query: &str) -> Result<Value, OrderExecutionError> {
        let response = signed_request(
            &self.client,
            &self.credentials,
            reqwest::Method::GET,
            path,
            query,
            "",
            &[("X-Gate-Size-Decimal", "1")],
        )
        .await
        .map_err(GatePrivateRestError::into_order)?;
        normalize_response(response).await
    }

    async fn public_get(&self, path: &str, query: &str) -> Result<Value, OrderExecutionError> {
        let response = self
            .client
            .get(format!("{BASE_URL}{path}?{query}"))
            .header("X-Gate-Size-Decimal", "1")
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        normalize_response(response).await
    }

    async fn signed_post(&self, path: &str, query: &str) -> Result<Value, OrderExecutionError> {
        let response = signed_request(
            &self.client,
            &self.credentials,
            reqwest::Method::POST,
            path,
            query,
            "",
            &[("X-Gate-Size-Decimal", "1")],
        )
        .await
        .map_err(GatePrivateRestError::into_order)?;
        normalize_response(response).await
    }

    async fn tiers_for(&self, contract: &str) -> Result<Vec<GateRiskTier>, OrderExecutionError> {
        if let Some(tiers) = self.risk_tiers.read().await.get(contract).cloned() {
            return Ok(tiers);
        }
        let query = {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            serializer.append_pair("contract", contract);
            serializer.finish()
        };
        let value = self.public_get(RISK_LIMIT_TIERS_PATH, &query).await?;
        let tiers = parse_risk_tiers(&value)?;
        self.risk_tiers
            .write()
            .await
            .insert(contract.to_owned(), tiers.clone());
        Ok(tiers)
    }

    async fn current_settings(
        &self,
        instrument: &str,
        side: PositionSide,
        dual: bool,
    ) -> Result<Option<GatePositionSettings>, OrderExecutionError> {
        let value = self.signed_get(POSITIONS_PATH, "").await?;
        let rows = value.as_array().ok_or_else(|| {
            OrderExecutionError::Protocol("Gate futures positions response is not an array".into())
        })?;
        let expected_mode = gate_position_mode(side, dual)?;
        rows.iter()
            .find(|row| {
                row.get("contract").and_then(Value::as_str) == Some(instrument)
                    && row.get("mode").and_then(Value::as_str) == Some(expected_mode)
            })
            .map(parse_position_settings)
            .transpose()
    }
}

#[derive(Serialize)]
struct FuturesOrder<'a> {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    order_type: Option<&'static str>,
    contract: &'a str,
    size: i64,
    price: String,
    tif: &'static str,
    reduce_only: bool,
    text: String,
}

fn futures_order_body(
    order: &SubmitOrder,
    multiplier: Decimal,
) -> Result<String, OrderExecutionError> {
    OrderExecutionError::require_hedge_order(order)?;
    if multiplier <= Decimal::ZERO {
        return Err(OrderExecutionError::InvalidOrder(
            "Gate contract multiplier must be positive".into(),
        ));
    }
    let contracts = order.quantity / multiplier;
    if !contracts.fract().is_zero() {
        return Err(OrderExecutionError::InvalidOrder(format!(
            "quantity {} is not an integer multiple of Gate contract size {}",
            order.quantity, multiplier
        )));
    }
    let unsigned = contracts.to_i64().ok_or_else(|| {
        OrderExecutionError::InvalidOrder("Gate contract count is out of range".into())
    })?;
    // Gate dual mode: positive reduce-only closes Short; negative reduce-only closes Long.
    // Keep the planned quantity even for a final close; size=0 + auto_size would close beyond this batch.
    serde_json::to_string(&FuturesOrder {
        order_type: (order.order_type == arb_domain::OrderType::Market).then_some("market"),
        contract: &order.instrument,
        size: if order.side == OrderSide::Buy {
            unsigned
        } else {
            -unsigned
        },
        price: if order.order_type == arb_domain::OrderType::Market {
            "0".into()
        } else {
            order.limit_price.normalize().to_string()
        },
        tif: if order.order_type == arb_domain::OrderType::Market {
            "ioc"
        } else {
            tif(order.time_in_force)
        },
        reduce_only: order.reduce_only,
        text: gate_text(order)?,
    })
    .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))
}

#[async_trait]
impl OrderExecutionPort for GateFuturesOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order, self.expected_market_type)?;
        self.checked_account_mode().await?;
        let multiplier = self.contracts.get(&order.instrument).ok_or_else(|| {
            OrderExecutionError::InvalidOrder(format!(
                "missing Gate contract multiplier for {}",
                order.instrument
            ))
        })?;
        let body = futures_order_body(&order, *multiplier)?;
        submit(&self.client, &self.credentials, body, order).await
    }
}

#[async_trait]
impl OrderPreparationPort for GateFuturesOrderAdapter {
    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let mode = self.checked_account_mode().await?;
        if mode.unified_margin {
            return Err(OrderExecutionError::InvalidOrder(
                "Gate 组合保证金模式不支持固定杠杆。".into(),
            ));
        }
        // Contract identities come from the exchange catalogue, not arbitrary URL fragments.
        let contract =
            url::form_urlencoded::byte_serialize(instrument.as_bytes()).collect::<String>();
        let value = self
            .public_get(&format!("/futures/usdt/contracts/{contract}"), "")
            .await?;
        let limits = parse_leverage_limits(&value)?;
        self.leverage_limits
            .write()
            .await
            .insert(instrument.to_owned(), limits);
        Ok(limits)
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        validate(&preparation.order, self.expected_market_type)?;
        let mode = self.checked_account_mode().await?;
        let Some(leverage) = preparation.leverage else {
            return Ok(());
        };
        let cached_limits = self
            .leverage_limits
            .read()
            .await
            .get(&preparation.order.instrument)
            .copied();
        let limits = match cached_limits {
            Some(limits) => limits,
            None => self.leverage_limits(&preparation.order.instrument).await?,
        };
        if !limits.contains(leverage) {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Gate 杠杆必须在 {}–{}× 范围内，步长 {}。",
                limits.min, limits.max, limits.step
            )));
        }
        let projected_notional = preparation.projected_notional();
        let tier = self
            .tiers_for(&preparation.order.instrument)
            .await?
            .into_iter()
            .find(|tier| projected_notional <= tier.risk_limit)
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(format!(
                    "Gate has no risk tier covering projected notional {} for {}",
                    projected_notional, preparation.order.instrument
                ))
            })?;
        if leverage > tier.leverage_max {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Gate 当前仓位档位最多允许 {}×，不会自动修改所选杠杆。",
                tier.leverage_max
            )));
        }
        let settings = self
            .current_settings(
                &preparation.order.instrument,
                preparation.order.position_side,
                mode.dual,
            )
            .await?;
        let isolated = settings.is_some_and(|settings| settings.isolated);
        let current_leverage = settings.map(|settings| {
            if settings.isolated {
                settings.leverage
            } else {
                settings.cross_leverage_limit
            }
        });
        let prefix = DUAL_POSITION_PREFIX;
        if current_leverage != Some(leverage) {
            let path = format!("{prefix}{}{LEVERAGE_SUFFIX}", preparation.order.instrument);
            let query = leverage_query(isolated, leverage);
            self.signed_post(&path, &query)
                .await
                .map_err(|error| error.during(&format!("设置杠杆 {}x", leverage.normalize())))?;
        }
        if settings.is_none_or(|settings| settings.risk_limit < tier.risk_limit) {
            let path = format!(
                "{prefix}{}{RISK_LIMIT_SUFFIX}",
                preparation.order.instrument
            );
            self.signed_post(
                &path,
                &format!("risk_limit={}", tier.risk_limit.normalize()),
            )
            .await
            .map_err(|error| {
                error.during(&format!("设置风险限额 {}", tier.risk_limit.normalize()))
            })?;
        }
        Ok(())
    }
}

fn leverage_query(isolated: bool, leverage: Decimal) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair(
        "leverage",
        &(if isolated { leverage } else { Decimal::ZERO })
            .normalize()
            .to_string(),
    );
    if !isolated {
        query.append_pair("cross_leverage_limit", &leverage.normalize().to_string());
    }
    query.finish()
}

fn gate_position_mode(side: PositionSide, dual: bool) -> Result<&'static str, OrderExecutionError> {
    OrderExecutionError::require_hedge_mode(dual, Venue::Gate, "USDT 合约")?;
    match side {
        PositionSide::Short => Ok("dual_short"),
        PositionSide::Long => Ok("dual_long"),
        PositionSide::OneWay => Err(OrderExecutionError::InvalidOrder(
            "Gate 合约方向必须为 Long 或 Short，不支持 OneWay。".into(),
        )),
    }
}

fn parse_position_settings(value: &Value) -> Result<GatePositionSettings, OrderExecutionError> {
    let leverage = required_decimal(value, "leverage")?;
    Ok(GatePositionSettings {
        isolated: !leverage.is_zero(),
        leverage,
        cross_leverage_limit: required_decimal(value, "cross_leverage_limit")?,
        risk_limit: required_decimal(value, "risk_limit")?,
    })
}

fn parse_risk_tiers(value: &Value) -> Result<Vec<GateRiskTier>, OrderExecutionError> {
    let rows = value.as_array().ok_or_else(|| {
        OrderExecutionError::Protocol("Gate risk-limit tiers response is not an array".into())
    })?;
    if rows.is_empty() {
        return Err(OrderExecutionError::Protocol(
            "Gate risk-limit tiers response is empty".into(),
        ));
    }
    rows.iter()
        .map(|row| {
            Ok(GateRiskTier {
                risk_limit: required_decimal(row, "risk_limit")?,
                leverage_max: required_decimal(row, "leverage_max")?,
            })
        })
        .collect()
}

fn parse_leverage_limits(value: &Value) -> Result<LeverageLimits, OrderExecutionError> {
    let limits = LeverageLimits {
        min: required_decimal(value, "leverage_min")?,
        max: required_decimal(value, "leverage_max")?,
        step: Decimal::ONE,
    };
    if !limits.is_valid() {
        return Err(OrderExecutionError::Protocol(
            "Gate 合约杠杆范围无效。".into(),
        ));
    }
    Ok(limits)
}

fn required_decimal(value: &Value, field: &'static str) -> Result<Decimal, OrderExecutionError> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_str()
                .and_then(|value| value.parse().ok())
                .or_else(|| value.as_i64().map(Decimal::from))
                .or_else(|| value.as_u64().map(Decimal::from))
        })
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Gate response omitted decimal {field}"))
        })
}

fn value_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

async fn normalize_response(response: reqwest::Response) -> Result<Value, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| OrderExecutionError::Protocol(format!("invalid Gate JSON: {error}")))?;
    if !(200..300).contains(&status) {
        return Err(rejected(status, &value));
    }
    Ok(value)
}

#[async_trait]
impl OrderRecoveryPort for GateFuturesOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        open_orders::futures(
            &self.client,
            &self.credentials,
            Venue::Gate,
            self.expected_market_type,
            instruments,
        )
        .await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator, self.expected_market_type)?;
        let multiplier = self.contract_multiplier(locator)?;
        recover(
            &self.client,
            &self.credentials,
            reqwest::Method::GET,
            locator,
            self.expected_market_type,
            multiplier,
        )
        .await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator, self.expected_market_type)?;
        let multiplier = self.contract_multiplier(locator)?;
        recover(
            &self.client,
            &self.credentials,
            reqwest::Method::DELETE,
            locator,
            self.expected_market_type,
            multiplier,
        )
        .await
    }
}

#[async_trait]
impl ExecutionHistoryPort for GateFuturesOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, Venue::Gate, |market| market == MarketType::Futures)?;
        let multiplier = self.contracts.get(&instrument).copied().ok_or_else(|| {
            AccountDataError::InvalidRequest(format!(
                "missing Gate contract multiplier for {instrument}"
            ))
        })?;
        let (from, to) = whole_seconds(start_ms, end_ms);
        let mut page = 0_u64;
        let mut items = Vec::new();
        loop {
            let fields = [
                ("contract", instrument.clone()),
                ("from", from.to_string()),
                ("to", to.to_string()),
                ("limit", PAGE_SIZE.to_string()),
                (
                    "offset",
                    page.saturating_mul(u64::from(PAGE_SIZE)).to_string(),
                ),
            ];
            let value =
                history_get(&self.client, &self.credentials, MY_TRADES_PATH, &fields).await?;
            let rows = value.as_array().ok_or_else(|| {
                AccountDataError::Transport("Gate futures my_trades is not an array".into())
            })?;
            for row in rows {
                if text(row, "contract")? != instrument {
                    continue;
                }
                let timestamp_ns = seconds_to_nanos(row.get("create_time").ok_or_else(|| {
                    AccountDataError::Transport("Gate futures history omitted create_time".into())
                })?)?;
                if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                    continue;
                }
                items.push(futures_trade_fill(
                    row,
                    request.account.clone(),
                    request.market_type,
                    instrument.clone(),
                    multiplier,
                    timestamp_ns,
                    "gate_futures_history",
                )?);
            }
            if rows.len() < usize::from(PAGE_SIZE) {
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

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, Venue::Gate, |market| market == MarketType::Futures)?;
        let (from, to) = whole_seconds(start_ms, end_ms);
        let mut page = 0_u64;
        let mut items = Vec::new();
        loop {
            let fields = [
                ("type", "fund".to_owned()),
                ("contract", instrument.clone()),
                ("from", from.to_string()),
                ("to", to.to_string()),
                ("limit", PAGE_SIZE.to_string()),
                (
                    "offset",
                    page.saturating_mul(u64::from(PAGE_SIZE)).to_string(),
                ),
            ];
            let value =
                history_get(&self.client, &self.credentials, ACCOUNT_BOOK_PATH, &fields).await?;
            let rows = value.as_array().ok_or_else(|| {
                AccountDataError::Transport("Gate futures account_book is not an array".into())
            })?;
            for row in rows {
                if text(row, "type")? != "fund" || text(row, "contract")? != instrument {
                    continue;
                }
                let timestamp_ns = funding_history_timestamp(row)?;
                if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                    continue;
                }
                items.push(FundingPayment {
                    account: request.account.clone(),
                    market_type: request.market_type,
                    instrument: instrument.clone(),
                    payment_id: id(row, "id")?,
                    asset: "USDT".into(),
                    amount: decimal(row, "change")?,
                    timestamp_ns,
                    source: "gate_futures_history".into(),
                });
            }
            if rows.len() < usize::from(PAGE_SIZE) {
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
}

fn funding_history_timestamp(row: &Value) -> Result<i64, AccountDataError> {
    let time = row.get("time").ok_or_else(|| {
        AccountDataError::Transport("Gate futures account_book omitted time".into())
    })?;
    seconds_to_nanos(time)
}

async fn submit(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    body: String,
    order: SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let path = "/futures/usdt/orders";
    let response = signed_request(
        client,
        credentials,
        reqwest::Method::POST,
        path,
        "",
        &body,
        &[("X-Gate-Size-Decimal", "1")],
    )
    .await
    .map_err(|error| error.into_submit(&order))?;
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        OrderExecutionError::indeterminate(&order, format!("invalid JSON response: {error}"))
    })?;
    if !(200..300).contains(&status) {
        return Err(rejected(status, &value));
    }
    let venue_order_id = value
        .get("id")
        .and_then(value_as_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(&order, "success response has no order id")
        })?;
    Ok(OrderAcknowledgement {
        venue: Venue::Gate,
        market_type: order.market_type,
        instrument: order.instrument,
        venue_order_id,
        client_order_id: order.client_order_id,
        immediately_filled: Decimal::ZERO,
    })
}

async fn recover(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    method: reqwest::Method,
    locator: &OrderLocator,
    expected_market_type: MarketType,
    multiplier: Decimal,
) -> Result<OrderState, OrderExecutionError> {
    validate_locator(locator, expected_market_type)?;
    let order_id = locator
        .venue_order_id
        .clone()
        .unwrap_or_else(|| format!("t-{}", locator.client_order_id));
    let path = format!("/futures/usdt/orders/{order_id}");
    let response = signed_request(
        client,
        credentials,
        method,
        &path,
        "",
        "",
        &[("X-Gate-Size-Decimal", "1")],
    )
    .await
    .map_err(|error| error.into_recovery(locator))?;
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        OrderExecutionError::indeterminate_locator(
            locator,
            format!("invalid JSON response: {error}"),
        )
    })?;
    if !(200..300).contains(&status) {
        return Err(rejected(status, &value));
    }
    normalize_order_state_with_multiplier(locator, &value, multiplier)
}

fn validate(
    order: &SubmitOrder,
    expected_market_type: MarketType,
) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Gate || order.market_type != expected_market_type {
        return Err(unsupported(order.market_type));
    }
    OrderExecutionError::require_hedge_order(order)
}

fn validate_locator(
    locator: &OrderLocator,
    expected_market_type: MarketType,
) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Gate
        || locator.market_type != expected_market_type
        || locator.instrument.trim().is_empty()
    {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: Venue::Gate.as_str(),
        market_type: market_type.as_str(),
        detail: "Gate Futures order Adapter only implements Gate futures",
    }
}

fn rejected(status: u16, value: &Value) -> OrderExecutionError {
    order_rejection(
        status,
        value
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("gate_error"),
        value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Gate rejection"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_book_time_is_decimal_seconds() {
        let row: Value = serde_json::from_str(r#"{"time":1682294400.123456}"#).unwrap();
        assert_eq!(
            funding_history_timestamp(&row).unwrap(),
            1_682_294_400_123_000_000
        );
    }

    fn hedge_order(side: OrderSide, position_side: PositionSide, reduce_only: bool) -> SubmitOrder {
        let mut order = arb_adapter_testkit::submit_order_with_client_order_id(
            Venue::Gate,
            MarketType::Futures,
            "hedge-test",
        );
        order.instrument = "BTC_USDT".into();
        order.side = side;
        order.position_side = position_side;
        order.quantity = Decimal::new(2, 2);
        order.reduce_only = reduce_only;
        order
    }

    #[test]
    fn market_futures_keep_signed_contract_quantity_and_use_zero_price_ioc() {
        let mut order = hedge_order(OrderSide::Sell, PositionSide::Long, true);
        order.order_type = arb_domain::OrderType::Market;
        let body: Value =
            serde_json::from_str(&futures_order_body(&order, Decimal::new(1, 2)).unwrap()).unwrap();
        assert_eq!(body["type"], "market");
        assert_eq!(body["price"], "0");
        assert_eq!(body["tif"], "ioc");
        assert_eq!(body["size"], -2);
        assert_eq!(body["reduce_only"], true);
    }

    #[test]
    fn dual_mode_encodes_bounded_open_and_close_for_both_sides() {
        for (side, position_side, reduce_only, size) in [
            (OrderSide::Buy, PositionSide::Long, false, 2),
            (OrderSide::Sell, PositionSide::Long, true, -2),
            (OrderSide::Sell, PositionSide::Short, false, -2),
            (OrderSide::Buy, PositionSide::Short, true, 2),
        ] {
            let mut order = hedge_order(side, position_side, reduce_only);
            for market in [
                MarketType::Futures,
                MarketType::Swap,
                MarketType::UsdmFutures,
            ] {
                order.market_type = market;
                validate(&order, market).unwrap();
                let body: Value =
                    serde_json::from_str(&futures_order_body(&order, Decimal::new(1, 2)).unwrap())
                        .unwrap();
                assert_eq!(body["size"], size);
                assert_eq!(body["reduce_only"], reduce_only);
                assert!(body.get("auto_size").is_none());
            }
            order.reduce_only = !reduce_only;
            assert!(validate(&order, order.market_type).is_err());
        }
        assert!(
            validate(
                &hedge_order(OrderSide::Buy, PositionSide::OneWay, false),
                MarketType::Futures
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn prepare_without_leverage_still_requires_initialized_dual_mode() {
        let (status, _) = tokio::sync::mpsc::channel(1);
        let _bootstrap = adapter_polling::PollingAdapter::new(
            crate::market_data::gate::spot::GateSpotSource,
            status,
        );
        let adapter = GateFuturesOrderAdapter::new(GateCredentials::new("test", "test")).unwrap();
        let preparation = PrepareOrder {
            order: hedge_order(OrderSide::Buy, PositionSide::Long, false),
            current_quantity: Decimal::ZERO,
            leverage: None,
            quantity_step: None,
            min_quantity: None,
            min_notional: None,
        };
        assert!(adapter.prepare_order(&preparation).await.is_err());
        for dual in [false, true] {
            *adapter.account_mode.write().await = Some(GateAccountMode {
                dual,
                unified_margin: false,
            });
            assert_eq!(adapter.prepare_order(&preparation).await.is_ok(), dual);
            if !dual {
                assert!(
                    adapter
                        .submit_order(preparation.order.clone())
                        .await
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn futures_plane_rejects_spot_market_type() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: arb_domain::TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("futures-test").unwrap(),
        };
        assert!(validate(&order, MarketType::Futures).is_err());
        assert!(validate(&order, MarketType::Swap).is_err());
    }

    #[test]
    fn leverage_range_comes_from_contract_instead_of_automatic_maintenance_cap() {
        let limits = parse_leverage_limits(&serde_json::json!({
            "leverage_min": "1", "leverage_max": "20"
        }))
        .unwrap();
        assert!(limits.contains(Decimal::ONE));
        assert!(limits.contains(Decimal::from(20)));
        assert!(!limits.contains(Decimal::from(21)));
        assert!(parse_leverage_limits(&serde_json::json!({"leverage_min":"1"})).is_err());
        assert_eq!(
            leverage_query(false, Decimal::from(3)),
            "leverage=0&cross_leverage_limit=3"
        );
        assert_eq!(leverage_query(true, Decimal::from(3)), "leverage=3");
    }

    #[test]
    fn parses_arbitern_gate_risk_tier_fields() {
        let tiers = parse_risk_tiers(&serde_json::json!([{
            "risk_limit": "100000",
            "maintenance_rate": "0.005",
            "leverage_max": "50"
        }]))
        .unwrap();
        assert_eq!(tiers[0].risk_limit, Decimal::from(100_000));
        assert_eq!(tiers[0].leverage_max, Decimal::from(50));
    }

    #[test]
    fn maps_logical_role_to_captured_gate_position_mode() {
        assert!(gate_position_mode(PositionSide::Long, false).is_err());
        assert_eq!(
            gate_position_mode(PositionSide::Short, true).unwrap(),
            "dual_short"
        );
        assert_eq!(
            gate_position_mode(PositionSide::Long, true).unwrap(),
            "dual_long"
        );
        assert!(gate_position_mode(PositionSide::OneWay, true).is_err());
    }
}
