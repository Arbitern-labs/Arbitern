//! 将 `CrossEx` Futures 订单实现固定适配为 Gate `CrossEx` Swap 的订单执行与恢复端口。
//! 输入 Swap 订单或定位器，委托共享 Futures 实现调用 `CrossEx` 私有 API 并返回统一结果。
//! 本模块不管理账户快照、行情订阅或 `CrossEx` 路由。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    execution::cross_ex::futures::GateCrossExFuturesOrderAdapter, shared::private::GateCredentials,
};
use arb_domain::{MarketType, OrderAcknowledgement, OrderLocator, OrderState, SubmitOrder};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderRecoveryPort};
use async_trait::async_trait;

#[derive(Clone)]
pub struct GateCrossExSwapOrderAdapter {
    inner: GateCrossExFuturesOrderAdapter,
}

impl GateCrossExSwapOrderAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            inner: GateCrossExFuturesOrderAdapter::new_for_market_type(
                credentials,
                MarketType::Swap,
            )?,
        })
    }
}

#[async_trait]
impl OrderExecutionPort for GateCrossExSwapOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderRecoveryPort for GateCrossExSwapOrderAdapter {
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
