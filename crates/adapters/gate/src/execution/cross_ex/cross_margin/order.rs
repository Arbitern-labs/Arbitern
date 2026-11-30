//! 将 `CrossEx` Spot 订单实现固定适配为 Gate `CrossMargin` 的执行与恢复端口。
//! 输入 `CrossMargin` 统一订单或订单定位器，委托现货实现完成提交、查询和撤单，并保留产品边界。
//! 本模块不定义 `CrossMargin` 私有协议、不处理账户/行情流。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    execution::cross_ex::spot::GateCrossExSpotOrderAdapter, shared::private::GateCredentials,
};
use arb_domain::{MarketType, OrderAcknowledgement, OrderLocator, OrderState, SubmitOrder};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderRecoveryPort};
use async_trait::async_trait;

#[derive(Clone)]
pub struct GateCrossExCrossMarginOrderAdapter {
    inner: GateCrossExSpotOrderAdapter,
}

impl GateCrossExCrossMarginOrderAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, OrderExecutionError> {
        Ok(Self {
            inner: GateCrossExSpotOrderAdapter::new_for_market_type(
                credentials,
                MarketType::CrossMargin,
            )?,
        })
    }
}

#[async_trait]
impl OrderExecutionPort for GateCrossExCrossMarginOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderRecoveryPort for GateCrossExCrossMarginOrderAdapter {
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
