//! 将 Gate Futures 订单实现固定适配为 Gate Swap 的提交、查询与撤单端口。
//! 输入 Swap 统一订单或定位器，委托核心订单实现并保持市场类型边界。
//! 本模块不处理行情、账户快照或订单历史的独立协议。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    execution::gate::futures::GateFuturesOrderAdapter,
    shared::private::{GateContractSpec, GateCredentials},
};
use arb_domain::{MarketType, OrderAcknowledgement, OrderLocator, OrderState, SubmitOrder, Venue};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderRecoveryPort};
use async_trait::async_trait;

#[derive(Clone)]
pub struct GateSwapOrderAdapter {
    inner: GateFuturesOrderAdapter,
}

impl GateSwapOrderAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            inner: GateFuturesOrderAdapter::new_for_market_type(credentials, MarketType::Swap)?,
        })
    }

    #[must_use]
    pub fn with_contracts(self, contracts: impl IntoIterator<Item = GateContractSpec>) -> Self {
        Self {
            inner: self.inner.with_contracts(contracts),
        }
    }
}

#[async_trait]
impl OrderExecutionPort for GateSwapOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderRecoveryPort for GateSwapOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.inner.list_open_orders(instruments).await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        self.inner.query_order(locator).await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        self.inner.cancel_order(locator).await
    }
}

const _: (Venue, MarketType) = (Venue::Gate, MarketType::Swap);
