//! 为 OKX Cross Margin 提供产品准入后的订单执行、恢复和现货式准备语义。
//! 输入必须属于 Cross Margin，输出统一订单结果；通用签名传输委托 `shared`，Swap 合约与杠杆规则不在此处理。

use crate::execution::shared::order::OkxPrivateOrderClient;
use arb_domain::{MarketType, OrderAcknowledgement, OrderLocator, OrderState, SubmitOrder};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderRecoveryPort};
use async_trait::async_trait;

#[derive(Clone)]
pub struct OkxCrossMarginOrderAdapter {
    inner: OkxPrivateOrderClient,
}

impl OkxCrossMarginOrderAdapter {
    /// Builds an isolated OKX Cross Margin order adapter.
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
impl OrderExecutionPort for OkxCrossMarginOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderRecoveryPort for OkxCrossMarginOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.inner
            .list_open_orders(MarketType::CrossMargin, instruments)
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

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if market_type == MarketType::CrossMargin {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "okx",
            market_type: market_type.as_str(),
            detail: "OKX Cross Margin adapter accepts only cross-margin orders",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_another_okx_product() {
        assert!(require_market(MarketType::CrossMargin).is_ok());
        assert!(require_market(MarketType::Spot).is_err());
    }
}
