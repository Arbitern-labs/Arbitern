//! 实现 Kraken Futures 的准备、提交、恢复和执行历史端口。
//! 签名 Futures 调用归一化确认、订单状态、成交、资金费和产品杠杆偏好。
//! 本模块不推送账户事件、不轮询公开行情，也不执行 Spot 订单。
use crate::{
    execution::shared::history::{
        PAGE_SIZE, decimal as history_decimal, futures_fill, futures_get, rfc3339_to_nanos,
        text as history_text, validate_history,
    },
    execution::shared::order::KrakenPrivateOrderClient,
};
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, MarketType, OrderAcknowledgement,
    OrderLocator, OrderState, PrepareOrder, SubmitOrder, TradeFill,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::RwLock;

#[derive(Clone)]
pub struct KrakenFuturesOrderAdapter {
    inner: KrakenPrivateOrderClient,
    leverage_preferences: Arc<RwLock<Option<HashSet<String>>>>,
}

impl KrakenFuturesOrderAdapter {
    /// Builds an isolated Kraken Futures order adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the private HTTP client cannot be built.
    pub fn new(credentials: crate::KrakenCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            inner: KrakenPrivateOrderClient::new(credentials)?,
            leverage_preferences: Arc::new(RwLock::new(None)),
        })
    }

    /// Loads the product-level leverage preferences required by `arbitern` before the product becomes
    /// executable. A configured symbol denotes isolated/custom leverage and must not be opened.
    ///
    /// # Errors
    ///
    /// Returns a transport, rejection, or protocol error when Kraken cannot provide valid
    /// leverage preferences.
    pub async fn initialize(self) -> Result<Self, OrderExecutionError> {
        self.refresh_leverage_preferences().await?;
        Ok(self)
    }

    async fn refresh_leverage_preferences(&self) -> Result<(), OrderExecutionError> {
        let value = self.inner.futures_leverage_preferences().await?;
        *self.leverage_preferences.write().await = Some(parse_leverage_preferences(&value)?);
        Ok(())
    }
}

#[async_trait]
impl OrderPreparationPort for KrakenFuturesOrderAdapter {
    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        require_market(preparation.order.market_type)?;
        if preparation.leverage.is_some() {
            return Err(OrderExecutionError::InvalidOrder(
                "Kraken 当前全仓执行模式不支持固定杠杆；不会自动切换为逐仓。".into(),
            ));
        }
        if self.leverage_preferences.read().await.is_none() {
            self.refresh_leverage_preferences().await?;
        }
        if self
            .leverage_preferences
            .read()
            .await
            .as_ref()
            .is_some_and(|symbols| symbols.contains(&preparation.order.instrument))
        {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Kraken Futures {} has an isolated/custom leverage preference; arbitern blocks opening until it is returned to cross margin",
                preparation.order.instrument
            )));
        }
        Ok(())
    }

    async fn leverage_limits(
        &self,
        _instrument: &str,
    ) -> Result<arb_domain::LeverageLimits, OrderExecutionError> {
        Err(OrderExecutionError::InvalidOrder(
            "Kraken 当前全仓执行模式不支持固定杠杆；不会自动切换为逐仓。".into(),
        ))
    }
}

#[async_trait]
impl OrderExecutionPort for KrakenFuturesOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderRecoveryPort for KrakenFuturesOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.inner
            .list_open_orders(MarketType::Futures, instruments)
            .await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        self.inner.query_order(locator).await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        self.inner.cancel_order(locator).await
    }
}

#[async_trait]
impl ExecutionHistoryPort for KrakenFuturesOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = validate_history(request, |market| {
            matches!(market, MarketType::Swap | MarketType::Futures)
        })?;
        let mut items = Vec::new();
        let mut continuation_token: Option<String> = None;
        loop {
            let mut fields = vec![
                ("since", start_ms.to_string()),
                ("before", end_ms.to_string()),
                ("sort", "asc".to_owned()),
                ("count", PAGE_SIZE.to_string()),
            ];
            if let Some(token) = continuation_token.as_ref() {
                fields.push(("continuationToken", token.clone()));
            }
            let value = futures_get(
                self.inner.http_client(),
                self.inner.credentials(),
                "/api/history/v3/executions",
                "/derivatives/api/history/v3/executions",
                &fields,
            )
            .await?;
            let rows = value
                .get("elements")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AccountDataError::Transport("Kraken Futures executions omitted elements".into())
                })?;
            for row in rows {
                let execution = row.pointer("/event/execution/execution").ok_or_else(|| {
                    AccountDataError::Transport(
                        "Kraken Futures execution omitted event.execution.execution".into(),
                    )
                })?;
                let order = execution.get("order").ok_or_else(|| {
                    AccountDataError::Transport("Kraken Futures execution omitted order".into())
                })?;
                if history_text(order, "tradeable")? != instrument {
                    continue;
                }
                let fill = futures_fill(execution, request, &instrument)?;
                if fill.timestamp_ns >= request.window.start_ns
                    && fill.timestamp_ns < request.window.end_ns
                {
                    items.push(fill);
                }
            }
            let next = value
                .get("continuationToken")
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
                .map(str::to_owned);
            if rows.len() < PAGE_SIZE || next.is_none() || next == continuation_token {
                break;
            }
            continuation_token = next;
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
        let (instrument, start_ms, end_ms) = validate_history(request, |market| {
            matches!(market, MarketType::Swap | MarketType::Futures)
        })?;
        let mut items = Vec::new();
        let mut from: Option<u64> = None;
        loop {
            let mut fields = vec![
                ("info", "funding rate change".to_owned()),
                ("since", start_ms.to_string()),
                ("before", end_ms.to_string()),
                ("sort", "asc".to_owned()),
                ("count", PAGE_SIZE.to_string()),
            ];
            if let Some(value) = from {
                fields.push(("from", value.to_string()));
            }
            let value = futures_get(
                self.inner.http_client(),
                self.inner.credentials(),
                "/api/history/v3/account-log",
                "/derivatives/api/history/v3/account-log",
                &fields,
            )
            .await?;
            let rows = value.get("logs").and_then(Value::as_array).ok_or_else(|| {
                AccountDataError::Transport("Kraken Futures account log omitted logs".into())
            })?;
            for row in rows {
                if history_text(row, "info")? != "funding rate change"
                    || history_text(row, "contract")?.to_lowercase() != instrument.to_lowercase()
                    || row.get("realized_funding").is_none_or(Value::is_null)
                {
                    continue;
                }
                let timestamp_ns = rfc3339_to_nanos(history_text(row, "date")?)?;
                if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                    continue;
                }
                items.push(FundingPayment {
                    account: request.account.clone(),
                    market_type: request.market_type,
                    instrument: instrument.clone(),
                    payment_id: crate::execution::shared::history::id(row, "id")?,
                    asset: "USD".into(),
                    amount: history_decimal(row, "realized_funding")?,
                    timestamp_ns,
                    source: "kraken_futures_history".into(),
                });
            }
            if rows.len() < PAGE_SIZE {
                break;
            }
            let next = rows
                .last()
                .map(|row| crate::execution::shared::history::u64_value(row, "id"))
                .transpose()?
                .and_then(|id| id.checked_add(1));
            if next.is_none() || next == from {
                break;
            }
            from = next;
        }
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }
}

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if matches!(market_type, MarketType::Swap | MarketType::Futures) {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "kraken",
            market_type: market_type.as_str(),
            detail: "Kraken Futures adapter accepts only swap/futures orders",
        })
    }
}

fn parse_leverage_preferences(value: &Value) -> Result<HashSet<String>, OrderExecutionError> {
    value
        .get("leveragePreferences")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Kraken Futures leverage preferences response omitted leveragePreferences".into(),
            )
        })?
        .iter()
        .map(|row| {
            row.get("symbol")
                .and_then(Value::as_str)
                .filter(|symbol| !symbol.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Kraken Futures leverage preference omitted symbol".into(),
                    )
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_the_spot_plane() {
        assert!(require_market(MarketType::Futures).is_ok());
        assert!(require_market(MarketType::Spot).is_err());
    }

    #[test]
    fn parses_arbitern_leverage_preference_symbols() {
        let symbols = parse_leverage_preferences(&serde_json::json!({
            "leveragePreferences": [
                {"symbol":"PI_XBTUSD", "maxLeverage":5},
                {"symbol":"PF_ETHUSD"}
            ]
        }))
        .unwrap();
        assert_eq!(symbols.len(), 2);
        assert!(symbols.contains("PI_XBTUSD"));
        assert!(symbols.contains("PF_ETHUSD"));
    }
}
