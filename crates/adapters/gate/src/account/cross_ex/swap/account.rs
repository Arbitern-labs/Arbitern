//! 将 `CrossEx` Futures 账户实现固定适配为 Gate `CrossEx` Swap 的快照与私有事件端口。
//! 输入 Swap 账户请求、事件 sink 和取消令牌，输出统一账户模型并沿用 `CrossEx` 私流生命周期。
//! 本模块不解析公共行情、不执行订单，也不拥有独立 REST/WS 状态。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    account::cross_ex::futures::GateCrossExFuturesAccountAdapter, shared::private::GateCredentials,
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct GateCrossExSwapAccountAdapter {
    inner: GateCrossExFuturesAccountAdapter,
}

impl GateCrossExSwapAccountAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            inner: GateCrossExFuturesAccountAdapter::new_for_market_type(
                credentials,
                MarketType::Swap,
            )?,
        })
    }
}

#[async_trait]
impl AccountSnapshotPort for GateCrossExSwapAccountAdapter {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        self.inner.fetch_position_instruments().await
    }

    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        self.inner.fetch_snapshot(request).await
    }
}

#[async_trait]
impl AccountEventStreamPort for GateCrossExSwapAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        self.inner.run_private_stream(request, sink, shutdown).await
    }
}
