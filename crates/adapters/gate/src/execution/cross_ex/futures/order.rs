//! 实现 Gate `CrossEx` Futures 的订单准备、签名提交、恢复查询、撤单和成交历史。
//! 输入统一订单/恢复/历史请求，按 `CrossEx` 风险档位、杠杆和持仓模式调用私有 REST 并输出统一结果。
//! 初始化要求 DUAL 双向持仓，由用户在交易所切换；不自动修改持仓模式。
//! 本模块不消费公共行情、不生成账户快照，也不管理私有 WebSocket 事件流。
//!

#![allow(clippy::missing_errors_doc)]

use crate::execution::shared::history::{
    CROSS_EX_ACCOUNT_BOOK_PATH, CROSS_EX_HISTORY_POSITIONS_PATH, CROSS_EX_POSITIONS_PATH,
    cross_ex_fills, cross_ex_pages, decimal as history_decimal, id as history_id, millis_to_nanos,
    signed_get as history_get, text as history_text, u64_value as history_u64, validate_history,
};
use crate::execution::shared::open_orders;
use crate::execution::shared::protocol::cross_ex_order_body;
use crate::shared::private::{
    BASE_URL, GateCredentials, GateCrossExContractSpec, GatePrivateRestError,
    gate_text_for_client_id, normalize_order_state, order_rejection, private_client,
    signed_request, value_as_string,
};
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LeverageLimits, MarketType,
    OrderAcknowledgement, OrderLocator, OrderState, PositionSide, PrepareOrder, SubmitOrder,
    TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::RwLock;

const ACCOUNTS_PATH: &str = "/crossex/accounts";
const POSITIONS_PATH: &str = "/crossex/positions";
const RISK_LIMITS_PATH: &str = "/crossex/rule/risk_limits";
const LEVERAGE_PATH: &str = "/crossex/positions/leverage";
const CLOSE_POSITION_PATH: &str = "/crossex/position";

#[derive(Clone)]
pub struct GateCrossExFuturesOrderAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
    expected_market_type: MarketType,
    dual_mode: Arc<RwLock<Option<bool>>>,
    risk_tiers: Arc<RwLock<HashMap<String, Vec<CrossExRiskTier>>>>,
    contracts: HashMap<String, GateCrossExContractSpec>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct CrossExRiskTier {
    _max_risk_limit_value: Decimal,
    _maintenance_rate: Decimal,
    leverage_max: Decimal,
}

impl GateCrossExFuturesOrderAdapter {
    /// Builds a Gate `CrossEx` Futures order client.
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_order)?,
            credentials,
            expected_market_type: MarketType::Futures,
            dual_mode: Arc::new(RwLock::new(None)),
            risk_tiers: Arc::new(RwLock::new(HashMap::new())),
            contracts: HashMap::new(),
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
    pub fn with_contracts(
        mut self,
        contracts: impl IntoIterator<Item = GateCrossExContractSpec>,
    ) -> Self {
        self.contracts = contracts
            .into_iter()
            .map(|spec| (spec.instrument.clone(), spec))
            .collect();
        self
    }

    /// Captures `arbitern`'s `CrossEx` position mode before exposing live execution.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        let value = self.signed_get(ACCOUNTS_PATH, "").await?;
        let mode = account_value(&value)
            .get("position_mode")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Gate CrossEx account response omitted position_mode".into(),
                )
            })?;
        OrderExecutionError::require_hedge_mode(mode == "DUAL", Venue::GateCrossEx, "合约")?;
        *self.dual_mode.write().await = Some(true);
        Ok(self)
    }

    async fn signed_get(&self, path: &str, query: &str) -> Result<Value, OrderExecutionError> {
        let response = signed_request(
            &self.client,
            &self.credentials,
            reqwest::Method::GET,
            path,
            query,
            "",
            &[],
        )
        .await
        .map_err(GatePrivateRestError::into_order)?;
        normalize_response(response).await
    }

    async fn public_get(&self, path: &str, query: &str) -> Result<Value, OrderExecutionError> {
        let response = self
            .client
            .get(format!("{BASE_URL}{path}?{query}"))
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        normalize_response(response).await
    }

    async fn signed_post(&self, path: &str, body: &Value) -> Result<Value, OrderExecutionError> {
        let body = body.to_string();
        let response = signed_request(
            &self.client,
            &self.credentials,
            reqwest::Method::POST,
            path,
            "",
            &body,
            &[],
        )
        .await
        .map_err(GatePrivateRestError::into_order)?;
        normalize_response(response).await
    }

    async fn tiers_for(&self, symbol: &str) -> Result<Vec<CrossExRiskTier>, OrderExecutionError> {
        if let Some(tiers) = self.risk_tiers.read().await.get(symbol).cloned() {
            return Ok(tiers);
        }
        self.refresh_tiers_for(symbol).await
    }

    async fn refresh_tiers_for(
        &self,
        symbol: &str,
    ) -> Result<Vec<CrossExRiskTier>, OrderExecutionError> {
        let query = {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            serializer.append_pair("symbols", symbol);
            serializer.finish()
        };
        let value = self.public_get(RISK_LIMITS_PATH, &query).await?;
        let tiers = parse_risk_tiers(&value, symbol)?;
        self.risk_tiers
            .write()
            .await
            .insert(symbol.to_owned(), tiers.clone());
        Ok(tiers)
    }

    fn leverage_limits_from_tiers(
        tiers: &[CrossExRiskTier],
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let max = tiers
            .iter()
            .map(|tier| tier.leverage_max)
            .max()
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Gate CrossEx risk response returned no leverage tiers".into(),
                )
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
        Self::leverage_limits_from_tiers(&self.tiers_for(instrument).await?)
    }

    async fn position_rows(&self, symbol: &str) -> Result<Vec<Value>, OrderExecutionError> {
        let query = {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            serializer.append_pair("symbol", symbol);
            serializer.finish()
        };
        let value = self
            .signed_get(POSITIONS_PATH, &query)
            .await
            .map_err(|error| match error {
                OrderExecutionError::Protocol(_) => OrderExecutionError::DataParse(
                    arb_domain::data_anomaly::DataParseError::unparseable("positions"),
                ),
                error => error,
            })?;
        array_or_data(&value).map_err(|_| {
            OrderExecutionError::DataParse(arb_domain::data_anomaly::DataParseError::unparseable(
                "positions",
            ))
        })
    }
}

fn reducible_position_quantity(
    rows: &[Value],
    position_side: &str,
) -> Result<Decimal, OrderExecutionError> {
    use arb_domain::data_anomaly::DataParseError;
    for row in rows {
        let side = row.get("position_side").ok_or_else(|| {
            OrderExecutionError::DataParse(DataParseError::missing("position_side"))
        })?;
        let side = side
            .as_str()
            .filter(|side| matches!(*side, "SINGLE" | "LONG" | "SHORT"))
            .ok_or_else(|| {
                OrderExecutionError::DataParse(DataParseError::unparseable("position_side"))
            })?;
        if side == position_side {
            return crate::shared::private::required_decimal(row, &["position_qty"])
                .map(|quantity| quantity.abs())
                .map_err(OrderExecutionError::DataParse);
        }
    }
    // A complete response can omit a side with no position.
    Ok(Decimal::ZERO)
}

fn order_body(
    order: &SubmitOrder,
    position_side: &'static str,
) -> Result<String, OrderExecutionError> {
    cross_ex_order_body(order, position_side, false)
}

#[async_trait]
impl OrderExecutionPort for GateCrossExFuturesOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order, self.expected_market_type)?;
        let dual = self
            .dual_mode
            .read()
            .await
            .as_ref()
            .copied()
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(
                    "Gate CrossEx futures execution product was not initialized".into(),
                )
            })?;
        let position_side = position_side_for(order.position_side, dual)?;
        if order.reduce_only
            && let Some(spec) = self.contracts.get(&order.instrument)
            && below_minimum(spec, order.quantity, order.limit_price)
        {
            let rows = self.position_rows(&order.instrument).await?;
            let position_quantity = reducible_position_quantity(&rows, position_side)?;
            if !position_quantity.is_zero()
                && order.quantity >= position_quantity
                && below_minimum(spec, position_quantity, order.limit_price)
            {
                let value = self
                    .signed_post(
                        CLOSE_POSITION_PATH,
                        &serde_json::json!({
                            "symbol": order.instrument,
                            "position_side": position_side,
                        }),
                    )
                    .await
                    .map_err(|error| indeterminate_from_error(&order, error))?;
                return acknowledgement(&order, &value);
            }
        }
        let body = order_body(&order, position_side)?;
        submit(&self.client, &self.credentials, body, order).await
    }
}

#[async_trait]
impl OrderPreparationPort for GateCrossExFuturesOrderAdapter {
    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let tiers = self.refresh_tiers_for(instrument).await?;
        Self::leverage_limits_from_tiers(&tiers)
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        validate(&preparation.order, self.expected_market_type)?;
        let dual = self
            .dual_mode
            .read()
            .await
            .as_ref()
            .copied()
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(
                    "Gate CrossEx futures execution product was not initialized".into(),
                )
            })?;
        OrderExecutionError::require_hedge_mode(
            dual,
            Venue::GateCrossEx,
            &preparation.order.instrument,
        )?;
        let Some(leverage) = preparation.leverage else {
            return Ok(());
        };
        if !self
            .cached_leverage_limits(&preparation.order.instrument)
            .await?
            .contains(leverage)
        {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Gate CrossEx requested leverage {leverage} is outside the exchange range"
            )));
        }
        let position_side = position_side_for(preparation.order.position_side, dual)?;
        let current_leverage = self
            .position_rows(&preparation.order.instrument)
            .await?
            .iter()
            .find(|row| row.get("position_side").and_then(Value::as_str) == Some(position_side))
            .and_then(|row| decimal(row, "leverage"));
        if current_leverage == Some(leverage) {
            return Ok(());
        }
        self.signed_post(
            LEVERAGE_PATH,
            &serde_json::json!({
                "symbol": preparation.order.instrument,
                "leverage": leverage.normalize().to_string(),
            }),
        )
        .await
        .map_err(|error| error.during(&format!("设置杠杆 {}x", leverage.normalize())))?;
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for GateCrossExFuturesOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        open_orders::cross_ex(
            &self.client,
            &self.credentials,
            self.expected_market_type,
            instruments,
        )
        .await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        recover(
            &self.client,
            &self.credentials,
            reqwest::Method::GET,
            locator,
            self.expected_market_type,
        )
        .await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        recover(
            &self.client,
            &self.credentials,
            reqwest::Method::DELETE,
            locator,
            self.expected_market_type,
        )
        .await
    }
}

#[async_trait]
impl ExecutionHistoryPort for GateCrossExFuturesOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, Venue::GateCrossEx, |market| {
                market == self.expected_market_type
            })?;
        Ok(ExecutionHistoryPage {
            items: cross_ex_fills(
                &self.client,
                &self.credentials,
                request,
                &instrument,
                start_ms,
                end_ms,
                "gate_cross_ex_futures_history",
            )
            .await?,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, Venue::GateCrossEx, |market| {
                market == self.expected_market_type
            })?;
        let current = history_get(
            &self.client,
            &self.credentials,
            CROSS_EX_POSITIONS_PATH,
            &[("symbol", instrument.clone())],
        )
        .await?;
        let current_rows = current
            .as_array()
            .or_else(|| current.get("data").and_then(Value::as_array))
            .ok_or_else(|| {
                AccountDataError::Transport("Gate CrossEx current positions is not an array".into())
            })?;
        let historical = cross_ex_pages(
            &self.client,
            &self.credentials,
            CROSS_EX_HISTORY_POSITIONS_PATH,
            &[("symbol", instrument.clone()), ("to", end_ms.to_string())],
        )
        .await?;
        let position_ids = current_rows
            .iter()
            .chain(historical.iter())
            .filter_map(|row| history_id(row, "position_id").ok())
            .collect::<std::collections::HashSet<_>>();
        let rows = cross_ex_pages(
            &self.client,
            &self.credentials,
            CROSS_EX_ACCOUNT_BOOK_PATH,
            &[
                ("from", start_ms.to_string()),
                ("to", end_ms.to_string()),
                ("statementType", "FUNDING_FEE".to_owned()),
            ],
        )
        .await?;
        let mut items = Vec::new();
        for row in rows {
            if history_text(&row, "statement_type")? != "FUNDING_FEE" {
                continue;
            }
            let business_id = history_text(&row, "business_id")?;
            let position_id = funding_position_id(business_id).ok_or_else(|| {
                AccountDataError::Transport(format!(
                    "Gate CrossEx FUNDING_FEE business_id is not position_id_timestamp: {business_id}"
                ))
            })?;
            if !position_ids.contains(position_id) {
                continue;
            }
            let timestamp_ns = millis_to_nanos(history_u64(&row, "create_time")?)?;
            if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                continue;
            }
            items.push(FundingPayment {
                account: request.account.clone(),
                market_type: request.market_type,
                instrument: instrument.clone(),
                payment_id: history_id(&row, "id")?,
                asset: history_text(&row, "coin")?.into(),
                amount: history_decimal(&row, "change")?,
                timestamp_ns,
                source: "gate_cross_ex_futures_history".into(),
            });
        }
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }
}

fn funding_position_id(value: &str) -> Option<&str> {
    let (position_id, timestamp) = value.split_once('_')?;
    (!position_id.is_empty()
        && position_id.bytes().all(|byte| byte.is_ascii_digit())
        && !timestamp.is_empty()
        && timestamp.bytes().all(|byte| byte.is_ascii_digit()))
    .then_some(position_id)
}

async fn submit(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    body: String,
    order: SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let path = "/crossex/orders";
    let response = signed_request(
        client,
        credentials,
        reqwest::Method::POST,
        path,
        "",
        &body,
        &[],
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
    acknowledgement(&order, &value)
}

fn acknowledgement(
    order: &SubmitOrder,
    value: &Value,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let venue_order_id = value
        .get("order_id")
        .or_else(|| value.get("id"))
        .and_then(value_as_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(order, "success response has no order id")
        })?;
    Ok(OrderAcknowledgement {
        venue: Venue::GateCrossEx,
        market_type: order.market_type,
        instrument: order.instrument.clone(),
        venue_order_id,
        client_order_id: order.client_order_id.clone(),
        immediately_filled: Decimal::ZERO,
    })
}

fn indeterminate_from_error(
    order: &SubmitOrder,
    error: OrderExecutionError,
) -> OrderExecutionError {
    match error {
        OrderExecutionError::Transport(detail) | OrderExecutionError::Protocol(detail) => {
            OrderExecutionError::indeterminate(order, detail)
        }
        error => error,
    }
}

fn position_side_for(side: PositionSide, dual: bool) -> Result<&'static str, OrderExecutionError> {
    OrderExecutionError::require_hedge_mode(dual, Venue::GateCrossEx, "合约")?;
    match side {
        PositionSide::Short => Ok("SHORT"),
        PositionSide::Long => Ok("LONG"),
        PositionSide::OneWay => Err(OrderExecutionError::InvalidOrder(
            "Gate CrossEx 合约方向必须为 Long 或 Short，不支持 OneWay。".into(),
        )),
    }
}

fn account_value(value: &Value) -> &Value {
    value
        .get("data")
        .and_then(|value| {
            value
                .as_array()
                .and_then(|rows| rows.first())
                .or_else(|| value.as_object().map(|_| value))
        })
        .or_else(|| value.as_array().and_then(|rows| rows.first()))
        .unwrap_or(value)
}

fn array_or_data(value: &Value) -> Result<Vec<Value>, OrderExecutionError> {
    value
        .as_array()
        .or_else(|| value.get("data").and_then(Value::as_array))
        .cloned()
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Gate CrossEx response is not an array".into())
        })
}

fn parse_risk_tiers(
    value: &Value,
    symbol: &str,
) -> Result<Vec<CrossExRiskTier>, OrderExecutionError> {
    let rows = value
        .as_array()
        .or_else(|| value.get("data").and_then(Value::as_array))
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Gate CrossEx risk response is not an array".into())
        })?;
    let tiers = rows
        .iter()
        .find(|row| row.get("symbol").and_then(Value::as_str) == Some(symbol))
        .and_then(|row| row.get("tiers"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!(
                "Gate CrossEx risk response omitted tiers for {symbol}"
            ))
        })?;
    if tiers.is_empty() {
        return Err(OrderExecutionError::Protocol(format!(
            "Gate CrossEx risk response returned no tiers for {symbol}"
        )));
    }
    tiers
        .iter()
        .map(|tier| {
            Ok(CrossExRiskTier {
                _max_risk_limit_value: required_decimal(tier, "max_risk_limit_value")?,
                _maintenance_rate: required_decimal(tier, "maintenance_rate")?,
                leverage_max: required_decimal(tier, "leverage_max")?,
            })
        })
        .collect()
}

fn below_minimum(spec: &GateCrossExContractSpec, quantity: Decimal, price: Decimal) -> bool {
    spec.min_quantity.is_some_and(|minimum| quantity < minimum)
        || spec
            .min_notional
            .is_some_and(|minimum| quantity * price < minimum)
}

fn decimal(value: &Value, field: &'static str) -> Option<Decimal> {
    value.get(field).and_then(|value| {
        value
            .as_str()
            .and_then(|value| value.parse().ok())
            .or_else(|| value.as_i64().map(Decimal::from))
            .or_else(|| value.as_u64().map(Decimal::from))
    })
}

fn required_decimal(value: &Value, field: &'static str) -> Result<Decimal, OrderExecutionError> {
    decimal(value, field).ok_or_else(|| {
        OrderExecutionError::Protocol(format!("Gate CrossEx response omitted decimal {field}"))
    })
}

async fn normalize_response(response: reqwest::Response) -> Result<Value, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        OrderExecutionError::Protocol(format!("invalid Gate CrossEx JSON: {error}"))
    })?;
    if !(200..300).contains(&status) {
        return Err(rejected(status, &value));
    }
    Ok(value)
}

async fn recover(
    client: &reqwest::Client,
    credentials: &GateCredentials,
    method: reqwest::Method,
    locator: &OrderLocator,
    expected_market_type: MarketType,
) -> Result<OrderState, OrderExecutionError> {
    validate_locator(locator, expected_market_type)?;
    let order_id = match locator.venue_order_id.clone() {
        Some(order_id) => order_id,
        None => gate_text_for_client_id(&locator.client_order_id)?,
    };
    let path = format!("/crossex/orders/{order_id}");
    let response = signed_request(client, credentials, method, &path, "", "", &[])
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
    normalize_order_state(locator, &value)
}

fn validate(
    order: &SubmitOrder,
    expected_market_type: MarketType,
) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::GateCrossEx || order.market_type != expected_market_type {
        return Err(unsupported(order.market_type));
    }
    OrderExecutionError::require_hedge_order(order)
}

fn validate_locator(
    locator: &OrderLocator,
    expected_market_type: MarketType,
) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::GateCrossEx
        || locator.market_type != expected_market_type
        || locator.instrument.trim().is_empty()
    {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: Venue::GateCrossEx.as_str(),
        market_type: market_type.as_str(),
        detail: "Gate CrossEx Futures order Adapter only implements Gate CrossEx futures",
    }
}

fn rejected(status: u16, value: &Value) -> OrderExecutionError {
    order_rejection(
        status,
        value
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("gate_cross_ex_error"),
        value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Gate CrossEx rejection"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{OrderSide, TimeInForce};

    #[tokio::test]
    async fn dual_mode_is_required_and_preserves_all_four_order_directions() {
        let (status, _) = tokio::sync::mpsc::channel(1);
        let _bootstrap = adapter_polling::PollingAdapter::new(
            crate::market_data::gate::spot::GateSpotSource,
            status,
        );
        let adapter =
            GateCrossExFuturesOrderAdapter::new(GateCredentials::new("test", "test")).unwrap();
        for (side, position_side, reduce_only, wire_side, wire_position) in [
            (OrderSide::Buy, PositionSide::Long, false, "BUY", "LONG"),
            (OrderSide::Sell, PositionSide::Long, true, "SELL", "LONG"),
            (OrderSide::Sell, PositionSide::Short, false, "SELL", "SHORT"),
            (OrderSide::Buy, PositionSide::Short, true, "BUY", "SHORT"),
        ] {
            let mut order = SubmitOrder {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                venue: Venue::GateCrossEx,
                market_type: MarketType::Futures,
                instrument: "BTC_USDT".into(),
                side,
                position_side,
                reduce_only,
                quantity: Decimal::ONE,
                limit_price: Decimal::from(100),
                time_in_force: TimeInForce::Ioc,
                client_order_id: arb_domain::ClientOrderId::new("hedge-test").unwrap(),
            };
            validate(&order, MarketType::Futures).unwrap();
            let body: Value = serde_json::from_str(
                &order_body(&order, position_side_for(position_side, true).unwrap()).unwrap(),
            )
            .unwrap();
            assert_eq!(body["side"], wire_side);
            assert_eq!(body["position_side"], wire_position);
            assert_eq!(body["reduce_only"], reduce_only.to_string());
            let preparation = PrepareOrder {
                order: order.clone(),
                current_quantity: Decimal::ZERO,
                leverage: None,
                quantity_step: None,
                min_quantity: None,
                min_notional: None,
            };
            *adapter.dual_mode.write().await = None;
            assert!(adapter.prepare_order(&preparation).await.is_err());
            *adapter.dual_mode.write().await = Some(false);
            assert!(adapter.prepare_order(&preparation).await.is_err());
            assert!(adapter.submit_order(order.clone()).await.is_err());
            *adapter.dual_mode.write().await = Some(true);
            adapter.prepare_order(&preparation).await.unwrap();
            order.reduce_only = !reduce_only;
            assert!(validate(&order, MarketType::Futures).is_err());
            order.position_side = PositionSide::OneWay;
            assert!(validate(&order, MarketType::Futures).is_err());
        }
    }

    #[test]
    fn dust_reduction_requires_a_valid_matching_position_quantity() {
        use arb_domain::data_anomaly::DataParseError;
        use serde_json::json;

        for (row, expected) in [
            (
                json!({"position_side": "LONG"}),
                DataParseError::missing("position_qty"),
            ),
            (
                json!({"position_side": "LONG", "position_qty": "unavailable"}),
                DataParseError::unparseable("position_qty"),
            ),
        ] {
            assert!(matches!(reducible_position_quantity(&[row], "LONG"),
                Err(OrderExecutionError::DataParse(error)) if error == expected));
        }
        assert_eq!(
            reducible_position_quantity(&[], "LONG").unwrap(),
            Decimal::ZERO
        );
        assert_eq!(
            reducible_position_quantity(
                &[json!({"position_side": "SHORT", "position_qty": "-0.002"})],
                "SHORT"
            )
            .unwrap(),
            Decimal::new(2, 3)
        );
    }

    #[test]
    fn futures_plane_rejects_spot_market_type() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::GateCrossEx,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            side: arb_domain::OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: rust_decimal::Decimal::ONE,
            limit_price: rust_decimal::Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("cross-futures-test").unwrap(),
        };
        assert!(validate(&order, MarketType::Futures).is_err());
        assert!(validate(&order, MarketType::Swap).is_err());
    }

    #[test]
    fn parses_cross_ex_tiers_and_exposes_exchange_leverage_max() {
        let tiers = parse_risk_tiers(
            &serde_json::json!([{
                "symbol": "BTC_USDT",
                "tiers": [{
                    "max_risk_limit_value": "100000",
                    "maintenance_rate": "0.005",
                    "leverage_max": "50"
                }]
            }]),
            "BTC_USDT",
        )
        .unwrap();
        assert_eq!(tiers[0].leverage_max, Decimal::from(50));
    }

    #[test]
    fn explicit_leverage_is_not_auto_selected_and_none_preserves_exchange_state() {
        let limits = LeverageLimits {
            min: Decimal::ONE,
            max: Decimal::from(50),
            step: Decimal::ONE,
        };
        assert!(limits.contains(Decimal::ONE));
        assert!(limits.contains(Decimal::from(7)));
        assert!(!limits.contains(Decimal::from(51)));
    }

    #[test]
    fn arbitern_dust_close_requires_quantity_or_notional_below_minimum() {
        let spec = GateCrossExContractSpec {
            instrument: "BTC_USDT".into(),
            min_quantity: Some(Decimal::new(1, 2)),
            min_notional: Some(Decimal::from(10)),
        };
        assert!(below_minimum(
            &spec,
            Decimal::new(5, 3),
            Decimal::from(1_000)
        ));
        assert!(below_minimum(&spec, Decimal::new(2, 2), Decimal::from(100)));
        assert!(!below_minimum(
            &spec,
            Decimal::new(2, 2),
            Decimal::from(1_000)
        ));
    }

    #[test]
    fn captured_cross_ex_mode_controls_wire_position_side() {
        assert!(position_side_for(PositionSide::Short, false).is_err());
        assert_eq!(
            position_side_for(PositionSide::Short, true).unwrap(),
            "SHORT"
        );
        assert_eq!(position_side_for(PositionSide::Long, true).unwrap(), "LONG");
        assert!(position_side_for(PositionSide::OneWay, true).is_err());
    }
}
