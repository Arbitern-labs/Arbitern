//! 将 Gate `CrossEx` Spot 账户实现固定适配为 Gate `CrossMargin` 的账户快照和私有事件端口。
//! 输入 `CrossMargin` 账户请求、事件 sink 与取消令牌，输出经过市场类型校验的统一账户数据。
//! 本模块不重复解析 Gate JSON、不执行订单，也不维护独立连接。

#![allow(clippy::missing_errors_doc)]

use crate::{
    account::cross_ex::spot::GateCrossExSpotAccountAdapter, shared::private::GateCredentials,
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct GateCrossExCrossMarginAccountAdapter {
    inner: GateCrossExSpotAccountAdapter,
}

impl GateCrossExCrossMarginAccountAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            inner: GateCrossExSpotAccountAdapter::new_for_market_type(
                credentials,
                MarketType::CrossMargin,
            )?,
        })
    }
}

#[async_trait]
impl AccountSnapshotPort for GateCrossExCrossMarginAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        self.inner.fetch_snapshot(request).await
    }
}

#[async_trait]
impl AccountEventStreamPort for GateCrossExCrossMarginAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        self.inner.run_private_stream(request, sink, shutdown).await
    }
}
