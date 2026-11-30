//! 实现 Gate `CrossEx` Spot 的现货下单、准备、查询、撤单和成交历史适配。
//! 输入统一订单/历史请求，编码 `CrossEx` 私有 REST 并输出 `OrderAcknowledgement`、`OrderState` 或 `TradeFill`；
//! 纯资产映射把币种转换为精确 `exchange:coin` 现金身份，不读取或合并其他交易所余额。
//! 本模块不管理市场 WebSocket、账户快照或 `CrossEx` 路由扫描。
//!

#![allow(clippy::missing_errors_doc)]

use crate::execution::shared::history::{cross_ex_fills, validate_history};
use crate::execution::shared::open_orders;
use crate::execution::shared::protocol::cross_ex_order_body;
use crate::market_data::cross_ex::router::{CrossExBusiness, parse_cross_ex_symbol};
use crate::shared::private::{
    GateCredentials, GatePrivateRestError, gate_text_for_client_id, normalize_order_state,
    order_rejection, private_client, signed_request, value_as_string,
};
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, MarketType, OrderAcknowledgement,
    OrderLocator, OrderState, PositionSide, PrepareOrder, SubmitOrder, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use serde_json::Value;
use std::borrow::Cow;

#[derive(Clone)]
pub struct GateCrossExSpotOrderAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
    expected_market_type: MarketType,
}

impl GateCrossExSpotOrderAdapter {
    /// Builds a Gate `CrossEx` Spot order client.
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_order)?,
            credentials,
            expected_market_type: MarketType::Spot,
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
}

#[async_trait]
impl OrderExecutionPort for GateCrossExSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order, self.expected_market_type)?;
        let body = cross_ex_order_body(&order, "BOTH", true)?;
        submit(&self.client, &self.credentials, body, order).await
    }
}

#[async_trait]
impl OrderPreparationPort for GateCrossExSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }

    fn cash_balance_asset<'a>(&self, instrument: &str, asset: &'a str) -> Option<Cow<'a, str>> {
        cross_ex_cash_balance_asset(instrument, asset)
    }
}

#[async_trait]
impl OrderRecoveryPort for GateCrossExSpotOrderAdapter {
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
impl ExecutionHistoryPort for GateCrossExSpotOrderAdapter {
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
                "gate_cross_ex_spot_history",
            )
            .await?,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let _ = validate_history(request, Venue::GateCrossEx, |market| {
            market == self.expected_market_type
        })?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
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
    let venue_order_id = value
        .get("order_id")
        .or_else(|| value.get("id"))
        .and_then(value_as_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::indeterminate(&order, "success response has no order id")
        })?;
    Ok(OrderAcknowledgement {
        venue: Venue::GateCrossEx,
        market_type: order.market_type,
        instrument: order.instrument,
        venue_order_id,
        client_order_id: order.client_order_id,
        immediately_filled: rust_decimal::Decimal::ZERO,
    })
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
    if order.position_side != PositionSide::OneWay || order.reduce_only {
        return Err(OrderExecutionError::InvalidOrder(
            "Gate CrossEx spot orders do not use derivative position semantics".into(),
        ));
    }
    Ok(())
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

fn cross_ex_cash_balance_asset<'a>(instrument: &str, asset: &'a str) -> Option<Cow<'a, str>> {
    let parts = parse_cross_ex_symbol(instrument)?;
    if parts.business != CrossExBusiness::Spot
        || (!asset.eq_ignore_ascii_case(parts.base) && !asset.eq_ignore_ascii_case(parts.quote))
    {
        return None;
    }
    Some(Cow::Owned(format!("{}:{asset}", parts.exchange)))
}

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: Venue::GateCrossEx.as_str(),
        market_type: market_type.as_str(),
        detail: "Gate CrossEx Spot order Adapter only implements Gate CrossEx spot",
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
    use arb_domain::TimeInForce;

    struct DefaultPreparation;

    #[async_trait]
    impl OrderPreparationPort for DefaultPreparation {
        async fn prepare_order(
            &self,
            _preparation: &PrepareOrder,
        ) -> Result<(), OrderExecutionError> {
            Ok(())
        }
    }

    #[test]
    fn default_cash_balance_asset_keeps_plain_identity() {
        let preparation = DefaultPreparation;
        assert_eq!(
            preparation.cash_balance_asset("ignored", "USDT").as_deref(),
            Some("USDT")
        );
    }

    #[test]
    fn cross_ex_cash_balance_asset_namespaces_matching_spot_assets() {
        assert_eq!(
            cross_ex_cash_balance_asset("BINANCE_SPOT_BTC_USDT", "BTC").as_deref(),
            Some("BINANCE:BTC")
        );
        assert_eq!(
            cross_ex_cash_balance_asset("BINANCE_SPOT_BTC_USDT", "USDT").as_deref(),
            Some("BINANCE:USDT")
        );
        assert_eq!(
            cross_ex_cash_balance_asset("OKX_SPOT_BTC_USDT", "USDT").as_deref(),
            Some("OKX:USDT")
        );
        assert_ne!(
            cross_ex_cash_balance_asset("BINANCE_SPOT_BTC_USDT", "USDT").as_deref(),
            cross_ex_cash_balance_asset("OKX_SPOT_BTC_USDT", "USDT").as_deref()
        );
    }

    #[test]
    fn cross_ex_cash_balance_asset_rejects_invalid_nonspot_or_mismatched_assets() {
        assert!(cross_ex_cash_balance_asset("not-a-cross-ex-symbol", "USDT").is_none());
        assert!(cross_ex_cash_balance_asset("BINANCE_FUTURE_BTC_USDT", "USDT").is_none());
        assert!(cross_ex_cash_balance_asset("BINANCE_SPOT_BTC_USDT", "ETH").is_none());
    }

    #[test]
    fn spot_plane_rejects_futures_market_type() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::GateCrossEx,
            market_type: MarketType::Futures,
            instrument: "BTC_USDT".into(),
            side: arb_domain::OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: rust_decimal::Decimal::ONE,
            limit_price: rust_decimal::Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("cross-spot-test").unwrap(),
        };
        assert!(validate(&order, MarketType::Spot).is_err());
        assert!(validate(&order, MarketType::CrossMargin).is_err());
    }
}
