//! 实现 OKX Swap/Futures 合约换算、双向仓位模式、风险档位、杠杆准备及订单执行、恢复和历史端口。
//! 输入是衍生品订单与账户查询，输出统一结果；启动时必须确认账户为双向模式且订单保留 Long/Short，通用签名传输委托 `shared`，现货语义不在本模块处理。

use crate::execution::shared::history;
use crate::execution::shared::order::OkxPrivateOrderClient;
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LeverageLimits, MarketType,
    OrderAcknowledgement, OrderLocator, OrderState, PrepareOrder, SubmitOrder, TradeFill, Venue,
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

const ACCOUNT_CONFIG_PATH: &str = "/api/v5/account/config";
const ACCOUNT_POSITIONS_PATH: &str = "/api/v5/account/positions?instType=SWAP";
const POSITION_TIERS_PATH: &str = "/api/v5/public/position-tiers";
const SET_LEVERAGE_PATH: &str = "/api/v5/account/set-leverage";

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct OkxSwapContractSpec {
    pub instrument: String,
    pub instrument_family: String,
    pub contract_multiplier: Decimal,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct OkxRiskTier {
    max_size: Decimal,
    _maintenance_margin: Decimal,
    max_leverage: Decimal,
}

#[derive(Clone)]
pub struct OkxSwapOrderAdapter {
    inner: OkxPrivateOrderClient,
    contracts: HashMap<String, OkxSwapContractSpec>,
    dual_mode: Arc<RwLock<Option<bool>>>,
    leverage: Arc<RwLock<HashMap<String, Decimal>>>,
    risk_tiers: Arc<RwLock<HashMap<String, Vec<OkxRiskTier>>>>,
}

impl OkxSwapOrderAdapter {
    /// Builds an isolated OKX Swap order adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the private HTTP client cannot be built.
    pub fn new(credentials: crate::OkxCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            inner: OkxPrivateOrderClient::new(credentials)?,
            contracts: HashMap::new(),
            dual_mode: Arc::new(RwLock::new(None)),
            leverage: Arc::new(RwLock::new(HashMap::new())),
            risk_tiers: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    #[must_use]
    pub fn with_contracts(
        mut self,
        contracts: impl IntoIterator<Item = OkxSwapContractSpec>,
    ) -> Self {
        self.contracts = contracts
            .into_iter()
            .map(|spec| (spec.instrument.clone(), spec))
            .collect();
        self
    }

    /// Loads the position mode and current cross leverage captured by arbitern at product creation.
    ///
    /// # Errors
    ///
    /// Returns a protocol or transport error when OKX does not provide a valid account mode,
    /// position snapshot, or leverage response.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        let config = self
            .inner
            .prepare_request("GET", ACCOUNT_CONFIG_PATH, "")
            .await?;
        let row = first_data(&config, "OKX account config")?;
        let position_mode = row.get("posMode").and_then(Value::as_str).ok_or_else(|| {
            OrderExecutionError::Protocol("OKX account config omitted posMode".into())
        })?;
        require_dual_position_mode(position_mode)?;
        *self.dual_mode.write().await = Some(true);

        let positions = self
            .inner
            .prepare_request("GET", ACCOUNT_POSITIONS_PATH, "")
            .await?;
        let mut leverage = HashMap::new();
        for row in data_rows(&positions, "OKX positions")? {
            if row.get("mgnMode").and_then(Value::as_str) != Some("cross") {
                continue;
            }
            let Some(instrument) = row.get("instId").and_then(Value::as_str) else {
                continue;
            };
            if let Some(value) = decimal(row, "lever") {
                leverage.insert(instrument.to_owned(), value);
            }
        }
        *self.leverage.write().await = leverage;
        Ok(self)
    }

    async fn tiers_for(
        &self,
        instrument: &str,
        instrument_family: &str,
    ) -> Result<Vec<OkxRiskTier>, OrderExecutionError> {
        if let Some(tiers) = self.risk_tiers.read().await.get(instrument).cloned() {
            return Ok(tiers);
        }
        self.refresh_tiers_for(instrument, instrument_family).await
    }

    async fn refresh_tiers_for(
        &self,
        instrument: &str,
        instrument_family: &str,
    ) -> Result<Vec<OkxRiskTier>, OrderExecutionError> {
        let query = {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            serializer.append_pair("instType", "SWAP");
            serializer.append_pair("tdMode", "cross");
            serializer.append_pair("instFamily", instrument_family);
            serializer.finish()
        };
        let value = self
            .inner
            .prepare_public_get(&format!("{POSITION_TIERS_PATH}?{query}"))
            .await?;
        let mut tiers = parse_risk_tiers(&value)?;
        tiers.sort_by_key(|left| left.max_size);
        self.risk_tiers
            .write()
            .await
            .insert(instrument.to_owned(), tiers.clone());
        Ok(tiers)
    }

    fn leverage_limits_from_tiers(
        tiers: &[OkxRiskTier],
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let max = tiers
            .iter()
            .map(|tier| tier.max_leverage)
            .max()
            .ok_or_else(|| {
                OrderExecutionError::Protocol("OKX position tiers returned no rows".into())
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
        instrument_family: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        Self::leverage_limits_from_tiers(&self.tiers_for(instrument, instrument_family).await?)
    }

    async fn require_dual_mode(&self) -> Result<(), OrderExecutionError> {
        require_initialized_dual_mode(*self.dual_mode.read().await)
    }
}

#[async_trait]
impl OrderExecutionPort for OkxSwapOrderAdapter {
    async fn submit_order(
        &self,
        mut order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        let spec = self.contracts.get(&order.instrument).ok_or_else(|| {
            OrderExecutionError::InvalidOrder(format!(
                "missing OKX contract metadata for {}",
                order.instrument
            ))
        })?;
        self.require_dual_mode().await?;
        OrderExecutionError::require_hedge_order(&order)?;
        order.quantity = base_to_contracts(order.quantity, spec.contract_multiplier)?;
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderPreparationPort for OkxSwapOrderAdapter {
    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let instrument_family = okx_instrument_family(instrument).ok_or_else(|| {
            OrderExecutionError::InvalidOrder(format!("invalid OKX swap instrument {instrument}"))
        })?;
        let tiers = self
            .refresh_tiers_for(instrument, &instrument_family)
            .await?;
        Self::leverage_limits_from_tiers(&tiers)
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        require_market(preparation.order.market_type)?;
        self.require_dual_mode().await?;
        OrderExecutionError::require_hedge_order(&preparation.order)?;
        let spec = self
            .contracts
            .get(&preparation.order.instrument)
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(format!(
                    "missing OKX contract metadata for {}",
                    preparation.order.instrument
                ))
            })?;
        let Some(leverage) = requested_leverage(preparation) else {
            return Ok(());
        };
        if !self
            .cached_leverage_limits(&spec.instrument, &spec.instrument_family)
            .await?
            .contains(leverage)
        {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "OKX requested leverage {leverage} is outside the exchange range"
            )));
        }
        if self
            .leverage
            .read()
            .await
            .get(&preparation.order.instrument)
            == Some(&leverage)
        {
            return Ok(());
        }
        let body = serde_json::json!({
            "instId": preparation.order.instrument,
            "lever": leverage.normalize().to_string(),
            "mgnMode": "cross",
        })
        .to_string();
        let value = self
            .inner
            .prepare_request("POST", SET_LEVERAGE_PATH, &body)
            .await
            .map_err(|error| error.during(&format!("设置杠杆 {}x", leverage.normalize())))?;
        let applied = value
            .get("data")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .and_then(|row| decimal(row, "lever"))
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "OKX leverage response omitted the applied leverage".into(),
                )
            })?;
        if applied != leverage {
            return Err(OrderExecutionError::Protocol(format!(
                "OKX applied leverage {applied} instead of requested {leverage}"
            )));
        }
        self.leverage
            .write()
            .await
            .insert(preparation.order.instrument.clone(), applied);
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for OkxSwapOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.inner
            .list_open_orders(MarketType::Swap, instruments)
            .await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        normalize_contract_state(self.inner.query_order(locator).await?, &self.contracts)
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        normalize_contract_state(self.inner.cancel_order(locator).await?, &self.contracts)
    }
}

#[async_trait]
impl ExecutionHistoryPort for OkxSwapOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = history::validate_history(request, |market| {
            matches!(market, MarketType::Swap | MarketType::Futures)
        })?;
        let multiplier = self
            .contracts
            .get(&instrument)
            .map(|spec| spec.contract_multiplier)
            .ok_or_else(|| {
                AccountDataError::InvalidRequest(format!(
                    "missing OKX contract metadata for {instrument}"
                ))
            })?;
        history::fills(
            &self.inner,
            request,
            history::FillHistorySpec {
                instrument_type: "SWAP",
                instrument: &instrument,
                start_ms,
                end_ms,
                multiplier,
                source: "okx_swap_history",
            },
        )
        .await
    }

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let (instrument, start_ms, end_ms) = history::validate_history(request, |market| {
            matches!(market, MarketType::Swap | MarketType::Futures)
        })?;
        history::fundings(&self.inner, request, &instrument, start_ms, end_ms).await
    }
}

fn base_to_contracts(
    quantity: Decimal,
    multiplier: Decimal,
) -> Result<Decimal, OrderExecutionError> {
    if multiplier <= Decimal::ZERO {
        return Err(OrderExecutionError::InvalidOrder(
            "OKX contract multiplier must be positive".into(),
        ));
    }
    quantity
        .checked_div(multiplier)
        .ok_or_else(|| OrderExecutionError::InvalidOrder("OKX contract conversion overflow".into()))
}

fn normalize_contract_state(
    mut state: OrderState,
    contracts: &HashMap<String, OkxSwapContractSpec>,
) -> Result<OrderState, OrderExecutionError> {
    let spec = contracts.get(&state.locator.instrument).ok_or_else(|| {
        OrderExecutionError::InvalidOrder(format!(
            "missing OKX contract metadata for {}",
            state.locator.instrument
        ))
    })?;
    state.requested_quantity *= spec.contract_multiplier;
    state.filled_quantity *= spec.contract_multiplier;
    Ok(state)
}

fn first_data<'a>(value: &'a Value, context: &str) -> Result<&'a Value, OrderExecutionError> {
    data_rows(value, context)?
        .first()
        .copied()
        .ok_or_else(|| OrderExecutionError::Protocol(format!("{context} returned no rows")))
}

fn data_rows<'a>(value: &'a Value, context: &str) -> Result<Vec<&'a Value>, OrderExecutionError> {
    value
        .get("data")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().collect())
        .ok_or_else(|| OrderExecutionError::Protocol(format!("{context} omitted data")))
}

fn decimal(value: &Value, field: &'static str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
}

fn parse_risk_tiers(value: &Value) -> Result<Vec<OkxRiskTier>, OrderExecutionError> {
    data_rows(value, "OKX position tiers")?
        .iter()
        .map(|row| {
            Ok(OkxRiskTier {
                max_size: required_decimal(row, "maxSz")?,
                _maintenance_margin: required_decimal(row, "mmr")?,
                max_leverage: required_decimal(row, "maxLever")?,
            })
        })
        .collect()
}

fn required_decimal(value: &Value, field: &'static str) -> Result<Decimal, OrderExecutionError> {
    decimal(value, field).ok_or_else(|| {
        OrderExecutionError::Protocol(format!("OKX response omitted decimal {field}"))
    })
}

fn requested_leverage(preparation: &PrepareOrder) -> Option<Decimal> {
    preparation.leverage
}

fn okx_instrument_family(instrument: &str) -> Option<String> {
    instrument
        .strip_suffix("-SWAP")
        .filter(|family| !family.is_empty())
        .map(str::to_owned)
}

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if matches!(market_type, MarketType::Swap | MarketType::Futures) {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "okx",
            market_type: market_type.as_str(),
            detail: "OKX Swap adapter accepts only swap/futures orders",
        })
    }
}

fn require_dual_position_mode(position_mode: &str) -> Result<(), OrderExecutionError> {
    OrderExecutionError::require_hedge_mode(
        position_mode == "long_short_mode",
        Venue::Okx,
        "Swap/Futures 合约",
    )
}

fn require_initialized_dual_mode(dual_mode: Option<bool>) -> Result<(), OrderExecutionError> {
    let dual_mode = dual_mode.ok_or_else(|| {
        OrderExecutionError::InvalidOrder("OKX swap execution product was not initialized".into())
    })?;
    OrderExecutionError::require_hedge_mode(dual_mode, Venue::Okx, "Swap/Futures 合约")
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::PositionSide;

    #[test]
    fn rejects_another_okx_product() {
        assert!(require_market(MarketType::Swap).is_ok());
        assert!(require_market(MarketType::Spot).is_err());
    }

    #[test]
    fn requires_dual_position_mode_for_swap_and_futures() {
        assert!(require_dual_position_mode("long_short_mode").is_ok());
        let error = require_dual_position_mode("net_mode").unwrap_err();
        assert!(error.to_string().contains("双向持仓"));
        assert!(error.to_string().contains("停用再启用"));
    }

    #[test]
    fn prepare_mode_guard_rejects_uninitialized_and_one_way_before_noop() {
        let error = require_initialized_dual_mode(None).unwrap_err();
        assert!(error.to_string().contains("not initialized"));
        let error = require_initialized_dual_mode(Some(false)).unwrap_err();
        assert!(error.to_string().contains("双向持仓"));
    }

    #[test]
    fn converts_base_quantity_to_okx_contracts_and_back() {
        assert_eq!(
            base_to_contracts(Decimal::from(2), Decimal::new(1, 1)).unwrap(),
            Decimal::from(20)
        );
        let locator = OrderLocator {
            venue: arb_domain::Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            venue_order_id: Some("1".into()),
            client_order_id: arb_domain::ClientOrderId::new("okx-contract-test").unwrap(),
        };
        let state = OrderState {
            locator,
            venue_order_id: Some("1".into()),
            status: arb_domain::OrderStatus::Filled,
            requested_quantity: Decimal::from(20),
            filled_quantity: Decimal::from(15),
            average_fill_price: Some(Decimal::from(100)),
            source_version: Some(1),
            observed_at_ns: 1,
        };
        let normalized = normalize_contract_state(
            state,
            &HashMap::from([(
                "BTC-USDT-SWAP".into(),
                OkxSwapContractSpec {
                    instrument: "BTC-USDT-SWAP".into(),
                    instrument_family: "BTC-USDT".into(),
                    contract_multiplier: Decimal::new(1, 1),
                },
            )]),
        )
        .unwrap();
        assert_eq!(normalized.requested_quantity, Decimal::from(2));
        assert_eq!(normalized.filled_quantity, Decimal::new(15, 1));
    }

    #[test]
    fn explicit_leverage_is_not_replaced_and_none_preserves_exchange_state() {
        let mut preparation = PrepareOrder {
            order: SubmitOrder {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                venue: arb_domain::Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                side: arb_domain::OrderSide::Buy,
                position_side: PositionSide::OneWay,
                quantity: Decimal::ONE,
                limit_price: Decimal::from(100),
                time_in_force: arb_domain::TimeInForce::Ioc,
                reduce_only: false,
                client_order_id: arb_domain::ClientOrderId::new("okx-lev-test").unwrap(),
            },
            current_quantity: Decimal::ZERO,
            quantity_step: None,
            min_quantity: None,
            min_notional: None,
            leverage: Some(Decimal::from(3)),
        };
        assert_eq!(requested_leverage(&preparation), Some(Decimal::from(3)));
        preparation.leverage = None;
        assert_eq!(requested_leverage(&preparation), None);
    }

    #[test]
    fn parses_exchange_leverage_limit_from_position_tiers() {
        assert_eq!(
            okx_instrument_family("BTC-USDT-SWAP").as_deref(),
            Some("BTC-USDT")
        );
        let tiers = parse_risk_tiers(&serde_json::json!({
            "data": [
                {"maxSz":"100","mmr":"0.005","maxLever":"50"},
                {"maxSz":"1000","mmr":"0.01","maxLever":"20"}
            ]
        }))
        .unwrap();
        assert_eq!(
            tiers.iter().map(|tier| tier.max_leverage).max(),
            Some(Decimal::from(50))
        );
    }
}
