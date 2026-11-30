//! 为 OKX Spot 提供产品准入后的订单执行、恢复、历史查询和现货式准备语义。
//! 输入必须属于 Spot，输出统一订单与历史结果；通用签名传输委托 `shared`，Swap 合约与杠杆规则不在此处理。

use crate::execution::shared::history;
use crate::execution::shared::order::OkxPrivateOrderClient;
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, MarketType, OrderAcknowledgement,
    OrderLocator, OrderState, PrepareOrder, SubmitOrder, TradeFill,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use rust_decimal::Decimal;

#[derive(Clone)]
pub struct OkxSpotOrderAdapter {
    inner: OkxPrivateOrderClient,
}

impl OkxSpotOrderAdapter {
    /// Builds an isolated OKX Spot order adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the private HTTP client cannot be built.
    pub fn new(credentials: crate::OkxCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            inner: OkxPrivateOrderClient::new(credentials)?,
        })
    }
}

#[async_trait]
impl OrderExecutionPort for OkxSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderPreparationPort for OkxSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for OkxSpotOrderAdapter {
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
impl ExecutionHistoryPort for OkxSpotOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            history::validate_history(request, |market| market == MarketType::Spot)?;
        history::fills(
            &self.inner,
            request,
            history::FillHistorySpec {
                instrument_type: "SPOT",
                instrument: &instrument,
                start_ms,
                end_ms,
                multiplier: Decimal::ONE,
                source: "okx_spot_history",
            },
        )
        .await
    }

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let _ = history::validate_history(request, |market| market == MarketType::Spot)?;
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
            venue: "okx",
            market_type: market_type.as_str(),
            detail: "OKX Spot adapter accepts only spot orders",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_another_okx_product() {
        assert!(require_market(MarketType::Spot).is_ok());
        assert!(require_market(MarketType::Swap).is_err());
    }
}
