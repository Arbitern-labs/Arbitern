//! Aster Spot 订单准备、执行、恢复与历史 Adapter 实现。
//!
//! 本模块接收统一 Spot 订单/历史请求，调用 Aster 签名 REST 并将订单与成交映射为领域类型；不
//! 负责 Futures 杠杆语义、公共行情订阅或账户 WebSocket 会话。

use crate::{
    execution::shared::open_orders::parse_open_orders,
    execution::shared::order_identifier,
    shared::{
        AsterCredentials, AsterHistoryRequest, SPOT_BASE, history_window, millis_to_nanos,
        order_client, signed_history_rows, signed_order_request, unix_nanos,
    },
};
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LiquidityRole,
    MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState, OrderStatus, OrderType,
    PrepareOrder, SubmitOrder, TimeInForce, TradeFill, Venue,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;

const ACCOUNT_PATH: &str = "/api/v3/account";
const ORDER_PATH: &str = "/api/v3/order";
const OPEN_ORDERS_PATH: &str = "/api/v3/openOrders";
const USER_TRADES_PATH: &str = "/api/v3/userTrades";

#[derive(Clone)]
pub struct AsterSpotOrderAdapter {
    client: reqwest::Client,
    credentials: AsterCredentials,
}

impl AsterSpotOrderAdapter {
    /// Builds one account-local Aster Spot order product.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the HTTP client cannot be built.
    pub fn new(credentials: AsterCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            client: order_client()?,
            credentials,
        })
    }

    /// Repeats `arbitern`'s product-create `canTrade` validation before this execution route is
    /// registered. Account persistence verifies both Futures balance and Spot account first.
    ///
    /// # Errors
    ///
    /// Preserves Aster authentication, transport, rejection and product-disable failures.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        let value = signed_order_request(
            &self.client,
            &self.credentials,
            Method::GET,
            SPOT_BASE,
            ACCOUNT_PATH,
            &[],
        )
        .await?;
        if value.get("canTrade").and_then(Value::as_bool) != Some(true) {
            return Err(OrderExecutionError::Rejected {
                status: 200,
                code: "aster_spot_trade_disabled".into(),
                message: "Aster Spot account has canTrade=false".into(),
            });
        }
        Ok(self)
    }
}

#[async_trait]
impl OrderPreparationPort for AsterSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderExecutionPort for AsterSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        validate_ioc(&order)?;
        let quantity = order.quantity.to_string();
        let price = order.limit_price.to_string();
        let params = order_params(&order, quantity.as_str(), price.as_str());
        let value = signed_order_request(
            &self.client,
            &self.credentials,
            Method::POST,
            SPOT_BASE,
            ORDER_PATH,
            &params,
        )
        .await?;
        Ok(OrderAcknowledgement {
            venue: Venue::Aster,
            market_type: MarketType::Spot,
            instrument: order.instrument,
            venue_order_id: required_id(&value, "orderId")?,
            client_order_id: order.client_order_id,
            immediately_filled: Decimal::ZERO,
        })
    }
}

#[async_trait]
impl OrderRecoveryPort for AsterSpotOrderAdapter {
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
            SPOT_BASE,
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
            SPOT_BASE,
            ORDER_PATH,
            &[("symbol", locator.instrument.as_str()), identity],
        )
        .await?;
        parse_order_state(locator, &value)
    }
}

#[async_trait]
impl ExecutionHistoryPort for AsterSpotOrderAdapter {
    async fn fetch_fills(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = history_window(query, MarketType::Spot)?;
        let mut items = signed_history_rows(
            &self.client,
            &self.credentials,
            AsterHistoryRequest {
                base: SPOT_BASE,
                path: USER_TRADES_PATH,
                instrument: &instrument,
                start_ms,
                end_ms,
                extra: &[],
            },
        )
        .await?
        .into_iter()
        .map(|row| spot_fill(&row, query, &instrument))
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
        let _ = history_window(query, MarketType::Spot)?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

fn spot_fill(
    row: &Value,
    query: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = spot_account_decimal(row, "qty")?;
    Ok(TradeFill {
        account: query.account.clone(),
        market_type: MarketType::Spot,
        instrument: instrument.into(),
        fill_id: spot_account_id(row, "id")?,
        venue_order_id: spot_account_id(row, "orderId")?,
        client_order_id: None,
        signed_quantity: if spot_account_text(row, "side")? == "SELL" {
            -quantity
        } else {
            quantity
        },
        price: spot_account_decimal(row, "price")?,
        fee_asset: Some(spot_account_text(row, "commissionAsset")?.into()),
        fee: Some(-spot_account_decimal(row, "commission")?),
        liquidity: if row.get("maker").and_then(Value::as_bool) == Some(true) {
            LiquidityRole::Maker
        } else {
            LiquidityRole::Taker
        },
        cause: AccountOrderCause::Regular,
        timestamp_ns: millis_to_nanos(spot_account_u64(row, "time")?)?,
        source: "aster_spot_history".into(),
    })
}

fn spot_account_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Aster Spot history omitted string field {field}"))
    })
}

fn spot_account_id(row: &Value, field: &str) -> Result<String, AccountDataError> {
    row.get(field)
        .map(spot_value_string)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Aster Spot history omitted id field {field}"))
        })
}

fn spot_value_string(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
        .unwrap_or_else(|| value.to_string())
}

fn spot_account_decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    spot_account_text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!(
            "Aster Spot history has invalid decimal field {field}"
        ))
    })
}

fn spot_account_u64(row: &Value, field: &str) -> Result<u64, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!(
                "Aster Spot history has invalid integer field {field}"
            ))
        })
}

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if market_type == MarketType::Spot {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "aster",
            market_type: market_type.as_str(),
            detail: "Aster Spot adapter accepts only spot orders",
        })
    }
}

fn validate_ioc(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.order_type == OrderType::Limit && order.time_in_force != TimeInForce::Ioc {
        return Err(OrderExecutionError::InvalidOrder(
            "arbitern Aster Spot execution requires IOC".into(),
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

fn order_params<'a>(
    order: &'a SubmitOrder,
    quantity: &'a str,
    price: &'a str,
) -> Vec<(&'static str, &'a str)> {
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
    params.extend([("newClientOrderId", order.client_order_id.as_str())]);
    params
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
            "unknown Aster Spot order status {other}"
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

impl AsterSpotOrderAdapter {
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
            SPOT_BASE,
            OPEN_ORDERS_PATH,
            &[],
        )
        .await?;
        parse_open_orders(&value, MarketType::Spot, scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arbitern_terminal_spot_order_for_poll_confirmation() {
        let locator = OrderLocator {
            venue: Venue::Aster,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("aster-spot-1").unwrap(),
        };
        let state = parse_order_state(
            &locator,
            &serde_json::json!({
                "orderId":42,
                "status":"CANCELED",
                "origQty":"1",
                "executedQty":"0.5",
                "avgPrice":"100",
                "updateTime":1
            }),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Cancelled);
        assert_eq!(state.filled_quantity, Decimal::new(5, 1));
    }

    #[test]
    fn rejects_the_futures_plane() {
        assert!(require_market(MarketType::Spot).is_ok());
        assert!(require_market(MarketType::Futures).is_err());
    }

    #[test]
    fn order_params_include_client_id() {
        let order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Aster,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: arb_domain::PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(100),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("aster-spot-client").unwrap(),
        };
        let params = order_params(&order, "1", "100");
        assert!(params.contains(&("newClientOrderId", "aster-spot-client")));
    }

    #[test]
    fn market_order_params_omit_price_and_time_in_force() {
        let order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: None,
            venue: Venue::Aster,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: arb_domain::PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(100),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("aster-market").unwrap(),
        };
        let params = order_params(&order, "1", "100");
        assert!(params.contains(&("type", "MARKET")));
        assert!(params.contains(&("quantity", "1")));
        assert!(!params.iter().any(|(key, _)| *key == "price"));
        assert!(!params.iter().any(|(key, _)| *key == "timeInForce"));
    }
}
