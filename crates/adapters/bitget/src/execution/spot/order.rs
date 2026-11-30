//! 在 Bitget 执行域实现 Spot 订单提交、恢复、准备和执行历史端口。
//! 签名 Classic/Unified REST 调用接收统一订单，并输出确认、状态、成交、费率和资金费事实。
//! 本模块不推送账户事件、不轮询公开行情，也不执行 Futures 订单。
use crate::diagnostics::account::{BitgetAccountMode, BitgetConnectionDiagnosticsAdapter};
use crate::execution::open_orders;
use crate::execution::shared::protocol::apply_order_style;
use crate::shared::order_units::is_spot_market_buy;
use crate::shared::private::{BitgetCredentials, BitgetPrivateRest, BitgetPrivateRestError};
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LiquidityRole,
    MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState, OrderStatus,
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

#[derive(Clone)]
pub struct BitgetSpotOrderAdapter {
    rest: BitgetPrivateRest,
    unified: bool,
}

impl BitgetSpotOrderAdapter {
    /// Builds a Bitget order client with a bounded request timeout.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] if the HTTP client cannot be built.
    pub fn new(credentials: BitgetCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            rest: BitgetPrivateRest::new(credentials)
                .map_err(BitgetPrivateRestError::into_order)?,
            unified: false,
        })
    }

    /// Captures `arbitern`'s Classic versus Unified Trading Account branch before registration.
    ///
    /// # Errors
    ///
    /// Returns an authentication or transport error when Bitget account-mode discovery fails.
    pub async fn initialize(mut self) -> Result<Self, OrderExecutionError> {
        self.unified = BitgetConnectionDiagnosticsAdapter::new(self.rest.credentials().clone())
            .map_err(|error| OrderExecutionError::Authentication(error.to_string()))?
            .account_mode()
            .await
            .map_err(OrderExecutionError::from_account_error)?
            == BitgetAccountMode::Unified;
        Ok(self)
    }
}

fn spot_order_body(order: &SubmitOrder, unified: bool) -> Value {
    let size = if order.order_type == arb_domain::OrderType::Market && order.side == OrderSide::Buy
    {
        order
            .quote_quantity
            .unwrap_or(order.quantity * order.limit_price)
    } else {
        order.quantity
    };
    let mut body = serde_json::json!({
        "symbol": order.instrument,
        "side": side(order.side),
        "orderType": "limit",
        "price": order.limit_price.normalize().to_string(),
        "clientOid": order.client_order_id.as_str(),
    });
    if unified {
        body["category"] = Value::String("SPOT".into());
        body["qty"] = Value::String(size.normalize().to_string());
        body["timeInForce"] = Value::String(force(order.time_in_force).into());
    } else {
        body["size"] = Value::String(size.normalize().to_string());
        body["force"] = Value::String(force(order.time_in_force).into());
    }
    apply_order_style(&mut body, order);
    body
}

#[async_trait]
impl OrderExecutionPort for BitgetSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        let path = if self.unified {
            "/api/v3/trade/place-order"
        } else {
            "/api/v2/spot/trade/place-order"
        };
        let body = spot_order_body(&order, self.unified).to_string();
        let value = self
            .rest
            .signed_request(Method::POST, path, "", &body, &[])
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
impl OrderPreparationPort for BitgetSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for BitgetSpotOrderAdapter {
    async fn list_open_orders(
        &self,
        _instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        open_orders::list(&self.rest, self.unified, MarketType::Spot, false).await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        if self.unified {
            let query = uta_order_query(locator);
            let value = self
                .signed_request(Method::GET, "/api/v3/trade/order-info", &query, "", locator)
                .await?;
            return normalize_uta_order_state(locator, &value);
        }
        let (path, mut fields) = recovery_request(locator.market_type, false)?;
        fields.push(("symbol", locator.instrument.clone()));
        if let Some(order_id) = locator.venue_order_id.as_deref() {
            fields.push(("orderId", order_id.to_owned()));
        } else {
            fields.push(("clientOid", locator.client_order_id.to_string()));
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        let value = self
            .signed_request(Method::GET, path, &query, "", locator)
            .await?;
        normalize_order_state(locator, &value)
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        if self.unified {
            let mut body = serde_json::json!({
                "category": "SPOT",
                "symbol": locator.instrument,
            });
            let (identity, identity_value) = order_identity(locator);
            body[identity] = Value::String(identity_value.to_owned());
            self.signed_request(
                Method::POST,
                "/api/v3/trade/cancel-order",
                "",
                &body.to_string(),
                locator,
            )
            .await?;
            return self.query_order(locator).await;
        }
        let (path, fields) = recovery_request(locator.market_type, true)?;
        let mut body = serde_json::json!({"symbol": locator.instrument});
        if locator.market_type != MarketType::Spot {
            body["productType"] = Value::String("USDT-FUTURES".into());
        }
        if let Some(order_id) = locator.venue_order_id.as_deref() {
            body["orderId"] = Value::String(order_id.to_owned());
        } else {
            body["clientOid"] = Value::String(locator.client_order_id.to_string());
        }
        debug_assert!(fields.is_empty());
        self.signed_request(Method::POST, path, "", &body.to_string(), locator)
            .await?;
        self.query_order(locator).await
    }
}

#[async_trait]
impl ExecutionHistoryPort for BitgetSpotOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = spot_history_request(request)?;
        let mut items = Vec::new();
        for (start, end) in spot_history_windows(start_ms, end_ms) {
            for row in self.spot_history_rows(&instrument, start, end).await? {
                let fill = if self.unified {
                    uta_spot_fill(&row, request, &instrument)?
                } else {
                    classic_spot_fill(&row, request, &instrument)?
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
        let _ = spot_history_request(request)?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

impl BitgetSpotOrderAdapter {
    async fn spot_history_rows(
        &self,
        instrument: &str,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<Vec<Value>, AccountDataError> {
        let mut output = Vec::new();
        let mut cursor = None::<String>;
        loop {
            let path = if self.unified {
                "/api/v3/trade/fills"
            } else {
                "/api/v2/spot/trade/fills"
            };
            let mut fields = vec![
                ("symbol", instrument.to_owned()),
                ("startTime", start_ms.to_string()),
                ("endTime", end_ms.to_string()),
                ("limit", "100".to_owned()),
            ];
            if self.unified {
                fields.push(("category", "SPOT".to_owned()));
                if let Some(value) = &cursor {
                    fields.push(("cursor", value.clone()));
                }
            } else if let Some(value) = &cursor {
                fields.push(("idLessThan", value.clone()));
            }
            let query = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(fields.iter().map(|(key, value)| (*key, value.as_str())))
                .finish();
            let value = self.signed_history_get(path, &query).await?;
            let rows = if self.unified {
                uta_spot_history_rows(&value, path)?
            } else {
                value
                    .get("data")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .ok_or_else(|| {
                        AccountDataError::Transport(format!(
                            "Bitget Spot history {path} omitted rows"
                        ))
                    })?
            };
            output.extend(rows.iter().cloned());
            let next = if self.unified {
                value.pointer("/data/cursor").and_then(Value::as_str)
            } else {
                rows.last()
                    .and_then(|row| row.get("tradeId"))
                    .and_then(Value::as_str)
            }
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
            if rows.is_empty() || next.is_none() || next == cursor {
                return Ok(output);
            }
            cursor = next;
        }
    }

    async fn signed_history_get(&self, path: &str, query: &str) -> Result<Value, AccountDataError> {
        self.rest
            .signed_request(Method::GET, path, query, "", &[])
            .await
            .and_then(|response| response.into_value("unknown Bitget history rejection"))
            .map_err(BitgetPrivateRestError::into_account)
    }
}

fn uta_spot_history_rows<'a>(
    value: &'a Value,
    path: &str,
) -> Result<&'a [Value], AccountDataError> {
    match value.pointer("/data/list") {
        Some(Value::Array(rows)) => Ok(rows),
        Some(Value::Null) => Ok(&[]),
        _ => Err(AccountDataError::Transport(format!(
            "Bitget Spot history {path} omitted rows"
        ))),
    }
}

fn spot_history_request(
    request: &ExecutionHistoryQuery,
) -> Result<(String, u64, u64), AccountDataError> {
    if !request.is_valid()
        || request.account.venue != Venue::Bitget
        || request.market_type != MarketType::Spot
        || request.cursor.is_some()
    {
        return Err(AccountDataError::InvalidRequest(
            "invalid Bitget Spot history query".into(),
        ));
    }
    let instrument = request
        .instrument
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::InvalidRequest("Bitget Spot history requires one instrument".into())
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

fn spot_history_windows(start: u64, end: u64) -> Vec<(u64, u64)> {
    if start > end {
        return Vec::new();
    }
    let mut output = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        let window_end = cursor.saturating_add(604_799_999).min(end);
        output.push((cursor, window_end));
        if window_end == u64::MAX {
            break;
        }
        cursor = window_end + 1;
    }
    output
}

fn classic_spot_fill(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = spot_history_decimal(row, "size")?;
    let fee = row.get("feeDetail").ok_or_else(|| {
        AccountDataError::Transport("Bitget Spot history omitted feeDetail".into())
    })?;
    Ok(TradeFill {
        account: request.account.clone(),
        market_type: MarketType::Spot,
        instrument: instrument.into(),
        fill_id: spot_history_text(row, "tradeId")?.into(),
        venue_order_id: spot_history_text(row, "orderId")?.into(),
        client_order_id: None,
        signed_quantity: if spot_history_text(row, "side")? == "sell" {
            -quantity
        } else {
            quantity
        },
        price: spot_history_decimal(row, "priceAvg")?,
        fee_asset: Some(spot_history_text(fee, "feeCoin")?.into()),
        fee: Some(spot_history_decimal(fee, "totalFee")?),
        liquidity: spot_liquidity(row),
        cause: AccountOrderCause::Regular,
        timestamp_ns: spot_millis_ns(spot_history_u64(row, "cTime")?)?,
        source: "bitget_spot_classic_history".into(),
    })
}

fn spot_liquidity(row: &Value) -> LiquidityRole {
    match row.get("tradeScope").and_then(Value::as_str) {
        Some("maker" | "M") => LiquidityRole::Maker,
        Some("taker" | "T") => LiquidityRole::Taker,
        _ => LiquidityRole::Unknown,
    }
}

fn uta_spot_fill(
    row: &Value,
    request: &ExecutionHistoryQuery,
    instrument: &str,
) -> Result<TradeFill, AccountDataError> {
    let quantity = spot_history_decimal(row, "execQty")?;
    let fees = row
        .get("feeDetail")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Bitget UTA fill omitted feeDetail".into()))?;
    let (fee, fee_asset) = spot_fee(fees)?;
    Ok(TradeFill {
        account: request.account.clone(),
        market_type: MarketType::Spot,
        instrument: instrument.into(),
        fill_id: spot_history_text(row, "execId")?.into(),
        venue_order_id: spot_history_text(row, "orderId")?.into(),
        client_order_id: None,
        signed_quantity: if spot_history_text(row, "side")? == "sell" {
            -quantity
        } else {
            quantity
        },
        price: spot_history_decimal(row, "execPrice")?,
        fee_asset,
        fee: Some(fee),
        liquidity: spot_liquidity(row),
        cause: AccountOrderCause::Regular,
        timestamp_ns: spot_millis_ns(spot_history_u64(row, "createdTime")?)?,
        source: "bitget_spot_uta_history".into(),
    })
}

fn spot_fee(entries: &[Value]) -> Result<(Decimal, Option<String>), AccountDataError> {
    let Some(first) = entries.first() else {
        return Ok((Decimal::ZERO, Some("USDT".into())));
    };
    let asset = spot_history_text(first, "feeCoin")?;
    let mut total = Decimal::ZERO;
    for entry in entries {
        if spot_history_text(entry, "feeCoin")? != asset {
            return Err(AccountDataError::Transport(
                "Bitget UTA Spot fill mixed fee assets".into(),
            ));
        }
        total += spot_history_decimal(entry, "fee")?;
    }
    Ok((-total, Some(asset.into())))
}

fn spot_history_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    row.get(field).and_then(Value::as_str).ok_or_else(|| {
        AccountDataError::Transport(format!("Bitget Spot history omitted string field {field}"))
    })
}

fn spot_history_decimal(row: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    spot_history_text(row, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!(
            "Bitget Spot history has invalid decimal field {field}"
        ))
    })
}

fn spot_history_u64(row: &Value, field: &str) -> Result<u64, AccountDataError> {
    row.get(field)
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!(
                "Bitget Spot history has invalid integer field {field}"
            ))
        })
}

fn spot_millis_ns(value: u64) -> Result<i64, AccountDataError> {
    i64::try_from(value)
        .ok()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or_else(|| AccountDataError::Transport("Bitget timestamp is out of range".into()))
}

fn normalize_uta_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let row = single_order_row(value)?;
    let status = bitget_spot_status(row)?;
    let quote_market_buy = is_spot_market_buy(row);
    let filled = decimal(
        row,
        &["cumExecQty", "baseVolume", "fillQuantity", "filledQty"],
    );
    if quote_market_buy && filled.is_none() {
        return Err(OrderExecutionError::Protocol(
            "Bitget Spot market buy has no explicit base fill quantity".into(),
        ));
    }
    let filled = filled.unwrap_or(Decimal::ZERO);
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: row
            .get("orderId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        status,
        requested_quantity: if quote_market_buy {
            filled
        } else {
            decimal(row, &["qty", "size", "quantity"]).unwrap_or(Decimal::ZERO)
        },
        filled_quantity: filled,
        average_fill_price: decimal(row, &["avgPrice"]).filter(|value| !value.is_zero()),
        source_version: row
            .get("createdTime")
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok()),
        observed_at_ns: unix_nanos(),
    })
}

impl BitgetSpotOrderAdapter {
    async fn signed_request(
        &self,
        method: Method,
        path: &str,
        query: &str,
        body: &str,
        locator: &OrderLocator,
    ) -> Result<Value, OrderExecutionError> {
        self.rest
            .signed_request(method, path, query, body, &[])
            .await
            .and_then(|response| response.into_value("unknown Bitget recovery rejection"))
            .map_err(|error| error.into_recovery(locator))
    }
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
    if order.market_type != MarketType::Spot {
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
    if locator.market_type != MarketType::Spot {
        return Err(unsupported(locator.market_type));
    }
    Ok(())
}

fn recovery_request(
    market_type: MarketType,
    cancel: bool,
) -> Result<RecoveryRequest, OrderExecutionError> {
    match market_type {
        MarketType::Spot => Ok((
            if cancel {
                "/api/v2/spot/trade/cancel-order"
            } else {
                "/api/v2/spot/trade/orderInfo"
            },
            Vec::new(),
        )),
        _ => Err(unsupported(market_type)),
    }
}

type RecoveryRequest = (&'static str, Vec<(&'static str, String)>);

fn unsupported(market_type: MarketType) -> OrderExecutionError {
    OrderExecutionError::UnsupportedMarket {
        venue: "bitget",
        market_type: market_type.as_str(),
        detail: "this Adapter only accepts the Spot market type",
    }
}

const fn side(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "buy",
        OrderSide::Sell => "sell",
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

fn normalize_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let row = single_order_row(value)?;
    let status = bitget_spot_status(row)?;
    let quote_market_buy = is_spot_market_buy(row);
    let filled = decimal(
        row,
        &["fillQuantity", "baseVolume", "cumExecQty", "filledQty"],
    );
    if quote_market_buy && filled.is_none() {
        return Err(OrderExecutionError::Protocol(
            "Bitget Spot market buy has no explicit base fill quantity".into(),
        ));
    }
    let filled = filled.unwrap_or(Decimal::ZERO);
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: row
            .get("orderId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        status,
        requested_quantity: if quote_market_buy {
            filled
        } else {
            decimal(row, &["quantity", "size", "qty"]).unwrap_or(Decimal::ZERO)
        },
        filled_quantity: filled,
        average_fill_price: decimal(row, &["fillPrice", "priceAvg", "avgPrice"])
            .filter(|price| !price.is_zero()),
        source_version: row
            .get("cTime")
            .or_else(|| row.get("uTime"))
            .or_else(|| row.get("updatedTime"))
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok()),
        observed_at_ns: unix_nanos(),
    })
}

fn single_order_row(value: &Value) -> Result<&Value, OrderExecutionError> {
    let data = value.get("data").ok_or_else(|| {
        OrderExecutionError::Protocol("Bitget Spot order response has no data row".into())
    })?;
    match data {
        Value::Object(_) => Ok(data),
        Value::Array(rows) if rows.len() == 1 => Ok(&rows[0]),
        Value::Array(_) => Err(OrderExecutionError::Protocol(
            "Bitget Spot order data must contain exactly one row".into(),
        )),
        _ => Err(OrderExecutionError::Protocol(
            "Bitget Spot order response has no data row".into(),
        )),
    }
}

fn bitget_spot_status(row: &Value) -> Result<OrderStatus, OrderExecutionError> {
    let status = row
        .get("orderStatus")
        .or_else(|| row.get("status"))
        .or_else(|| row.get("state"))
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    match status.as_deref() {
        Some("live" | "new" | "pending" | "init" | "not_trigger") => Ok(OrderStatus::Open),
        Some("partially_filled" | "partial_fill") => Ok(OrderStatus::PartiallyFilled),
        Some("filled" | "full_fill") => Ok(OrderStatus::Filled),
        Some("cancelled" | "canceled" | "cancel") => Ok(OrderStatus::Cancelled),
        Some("rejected" | "fail") => Ok(OrderStatus::Rejected),
        Some(other) => Err(OrderExecutionError::Protocol(format!(
            "unknown Bitget Spot order status {other}"
        ))),
        None => Ok(OrderStatus::Pending),
    }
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

fn order_identity(locator: &OrderLocator) -> (&'static str, &str) {
    locator.venue_order_id.as_deref().map_or(
        ("clientOid", locator.client_order_id.as_str()),
        |order_id| ("orderId", order_id),
    )
}

fn uta_order_query(locator: &OrderLocator) -> String {
    let (identity, value) = order_identity(locator);
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair(identity, value)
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
    use arb_domain::PositionSide;

    fn sample_order(market_type: MarketType) -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Bitget,
            market_type,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("spot-isolation").unwrap(),
        }
    }

    #[test]
    fn market_spot_buy_uses_quote_budget_and_sell_uses_base_for_classic_and_uta() {
        let mut order = sample_order(MarketType::Spot);
        order.order_type = arb_domain::OrderType::Market;
        order.quote_quantity = Some(Decimal::new(10016, 2));
        for unified in [false, true] {
            let body = spot_order_body(&order, unified);
            let amount = if unified { "qty" } else { "size" };
            assert_eq!(body[amount], "100.16");
            assert_eq!(body["orderType"], "market");
            for field in ["price", "timeInForce", "force", "loanType", "isLeverage"] {
                assert!(body.get(field).is_none());
            }
            order.side = OrderSide::Sell;
            order.quote_quantity = None;
            let body = spot_order_body(&order, unified);
            assert_eq!(body[amount], order.quantity.normalize().to_string());
            order.side = OrderSide::Buy;
            order.quote_quantity = Some(Decimal::new(10016, 2));
        }
    }

    #[test]
    fn rejects_futures_orders_before_network_io() {
        assert!(matches!(
            validate(&sample_order(MarketType::Futures)),
            Err(OrderExecutionError::UnsupportedMarket { .. })
        ));
    }

    #[test]
    fn accepts_hedging_role_fields_for_plain_spot_wire_orders() {
        let mut order = sample_order(MarketType::Spot);
        order.side = OrderSide::Sell;
        order.position_side = PositionSide::Long;
        order.reduce_only = true;

        validate(&order).unwrap();
    }

    #[test]
    fn accepts_uta_null_fill_list_as_an_empty_history_page() {
        assert!(
            uta_spot_history_rows(
                &serde_json::json!({"data":{"list":null,"cursor":""}}),
                "/api/v3/trade/fills"
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn uta_history_liquidity_matches_private_fill_semantics() {
        assert_eq!(
            spot_liquidity(&serde_json::json!({"tradeScope":"taker"})),
            LiquidityRole::Taker
        );
        assert_eq!(
            spot_liquidity(&serde_json::json!({"tradeScope":"maker"})),
            LiquidityRole::Maker
        );
    }

    #[test]
    fn normalizes_partial_futures_order() {
        let locator = OrderLocator {
            venue: Venue::Bitget,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({"data": {
                "orderId": "42", "status": "partially_filled", "size": "2",
                "baseVolume": "0.5", "priceAvg": "100", "uTime": "12"
            }}),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::PartiallyFilled);
        assert_eq!(state.filled_quantity, Decimal::new(5, 1));
    }

    #[test]
    fn normalizes_uta_market_buy_from_cumulative_base_fill() {
        let locator = OrderLocator {
            venue: Venue::Bitget,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_uta_order_state(
            &locator,
            &serde_json::json!({"data": {
                "orderId": "42", "orderType": "market", "side": "buy",
                "orderStatus": "filled", "qty": "0", "amount": "70",
                "cumExecQty": "0.00299", "avgPrice": "23410"
            }}),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Filled);
        assert_eq!(state.requested_quantity, Decimal::new(299, 5));
        assert_eq!(state.filled_quantity, Decimal::new(299, 5));
    }

    #[test]
    fn normalizes_classic_v2_market_buy_singleton_array() {
        let locator = OrderLocator {
            venue: Venue::Bitget,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-42").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({"data": [{
                "orderId": "42", "orderType": "market", "side": "buy",
                "status": "full_fill", "quantity": "70",
                "fillQuantity": "0.00299", "fillPrice": "23410", "cTime": "12"
            }]}),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::Filled);
        assert_eq!(state.requested_quantity, Decimal::new(299, 5));
        assert_eq!(state.filled_quantity, Decimal::new(299, 5));
        assert_eq!(state.average_fill_price, Some(Decimal::from(23410)));
    }

    #[test]
    fn rejects_market_buy_query_without_explicit_base_fill() {
        let locator = OrderLocator {
            venue: Venue::Bitget,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("arb-42").unwrap(),
        };
        let error = normalize_order_state(
            &locator,
            &serde_json::json!({"data": [{
                "orderId": "42", "orderType": "market", "side": "buy",
                "status": "full_fill", "quantity": "70"
            }]}),
        )
        .unwrap_err();
        assert!(
            matches!(error, OrderExecutionError::Protocol(message) if message.contains("base fill"))
        );
    }

    #[test]
    fn uta_order_requests_prefer_order_id_and_fall_back_to_client_oid() {
        let mut locator = OrderLocator {
            venue: Venue::Bitget,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: arb_domain::ClientOrderId::new("bitget-spot-client").unwrap(),
        };
        assert_eq!(uta_order_query(&locator), "orderId=42");
        locator.venue_order_id = None;
        assert_eq!(uta_order_query(&locator), "clientOid=bitget-spot-client");
        assert_eq!(
            order_identity(&locator),
            ("clientOid", "bitget-spot-client")
        );
    }
}
