//! 将 Gate Futures 订单实现固定适配为 USDⓈ-M Futures 的提交、查询和撤单端口。
//! 输入 USDⓈ-M 统一订单或定位器，委托核心订单实现并固定 `Venue::Gate`/市场类型契约。
//! 本模块不维护账户、行情或独立订单协议。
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
pub struct GateUsdmFuturesOrderAdapter {
    inner: GateFuturesOrderAdapter,
}

impl GateUsdmFuturesOrderAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            inner: GateFuturesOrderAdapter::new_for_market_type(
                credentials,
                MarketType::UsdmFutures,
            )?,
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
impl OrderExecutionPort for GateUsdmFuturesOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderRecoveryPort for GateUsdmFuturesOrderAdapter {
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

const _: (Venue, MarketType) = (Venue::Gate, MarketType::UsdmFutures);
