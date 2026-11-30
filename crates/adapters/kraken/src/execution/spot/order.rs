//! 实现 Kraken Spot 的准备、提交、恢复和执行历史端口。
//! 签名 Spot 调用将确认、订单状态、成交、费率和资金费归一化到统一领域模型。
//! 本模块不推送账户事件、不轮询公开行情，也不执行 Futures 订单。
use crate::{
    execution::shared::history::{
        decimal as history_decimal, seconds_to_nanos, spot_quote_asset, spot_trades_page,
        text as history_text, validate_history,
    },
    execution::shared::order::KrakenPrivateOrderClient,
};
use arb_domain::{
    AccountOrderCause, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LiquidityRole,
    MarketType, OrderAcknowledgement, OrderLocator, OrderState, PrepareOrder, SubmitOrder,
    TradeFill,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use serde_json::Value;

#[derive(Clone)]
pub struct KrakenSpotOrderAdapter {
    inner: KrakenPrivateOrderClient,
}

impl KrakenSpotOrderAdapter {
    /// Builds an isolated Kraken Spot order adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the private HTTP client cannot be built.
    pub fn new(credentials: crate::KrakenCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            inner: KrakenPrivateOrderClient::new(credentials)?,
        })
    }
}

#[async_trait]
impl OrderExecutionPort for KrakenSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderPreparationPort for KrakenSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for KrakenSpotOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.inner
            .list_open_orders(MarketType::Spot, instruments)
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
impl ExecutionHistoryPort for KrakenSpotOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, |market| market == MarketType::Spot)?;
        let quote_asset = spot_quote_asset(self.inner.http_client(), &instrument).await?;
        let start_seconds = start_ms.div_euclid(1_000);
        let end_seconds = end_ms.saturating_add(999).div_euclid(1_000);
        let mut items = Vec::new();
        let mut offset = 0_usize;
        loop {
            let result = spot_trades_page(
                self.inner.http_client(),
                self.inner.credentials(),
                start_seconds,
                end_seconds,
                offset,
            )
            .await?;
            let trades = result
                .get("trades")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    AccountDataError::Transport("Kraken Spot history omitted trades".into())
                })?;
            for (fill_id, row) in trades {
                if history_text(row, "pair")? != instrument {
                    continue;
                }
                let timestamp_ns = seconds_to_nanos(row, "time")?;
                if timestamp_ns < request.window.start_ns || timestamp_ns >= request.window.end_ns {
                    continue;
                }
                let quantity = history_decimal(row, "vol")?;
                items.push(TradeFill {
                    account: request.account.clone(),
                    market_type: MarketType::Spot,
                    instrument: instrument.clone(),
                    fill_id: fill_id.clone(),
                    venue_order_id: history_text(row, "ordertxid")?.into(),
                    client_order_id: None,
                    signed_quantity: if history_text(row, "type")? == "sell" {
                        -quantity
                    } else {
                        quantity
                    },
                    price: history_decimal(row, "price")?,
                    fee_asset: Some(quote_asset.clone()),
                    fee: Some(-history_decimal(row, "fee")?),
                    liquidity: LiquidityRole::Unknown,
                    cause: AccountOrderCause::Regular,
                    timestamp_ns,
                    source: "kraken_spot_history".into(),
                });
            }
            let total = result
                .get("count")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| {
                    AccountDataError::Transport("Kraken Spot history omitted count".into())
                })?;
            if trades.is_empty() {
                break;
            }
            offset = offset.saturating_add(trades.len());
            if offset >= total {
                break;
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
        let _ = validate_history(request, |market| market == MarketType::Spot)?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if market_type == MarketType::Spot {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "kraken",
            market_type: market_type.as_str(),
            detail: "Kraken Spot adapter accepts only spot orders",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_the_futures_plane() {
        assert!(require_market(MarketType::Spot).is_ok());
        assert!(require_market(MarketType::Futures).is_err());
    }
}
