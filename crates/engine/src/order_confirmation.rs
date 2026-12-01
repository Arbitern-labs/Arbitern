//! 原单查询间隔及无需准备产品的统一空操作。
//!
//! 后台恢复每隔至少 4.8s（CrossEx 600ms）查询原单，Apps 用 333ms 巡检；卡片超时重调由 Tick 运行时独立负责。
//! 订单身份与事实保存在 AccountMirror，组合锁与后台调度由 Apps 持有，本模块不进行 I/O。

use arb_domain::{MarketType, PrepareOrder, Venue, product_execution_policy};
use arb_ports::{OrderExecutionError, OrderPreparationPort};
use async_trait::async_trait;
use std::time::Duration;

pub const CARD_ORDER_CHECK_DELAY: Duration = Duration::from_millis(4800);

#[must_use]
pub const fn card_order_check_delay(venue: Venue, market: MarketType) -> Duration {
    product_execution_policy(venue, market).order_check_delay
}

/// `arbitern`'s eleven Spot/Stock products expose an explicit no-op `prepare` implementation.
#[derive(Debug, Default)]
pub struct ArbiternNoopOrderPreparation;

#[async_trait]
impl OrderPreparationPort for ArbiternNoopOrderPreparation {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}
