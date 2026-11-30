//! 将 Gate Futures 账户实现固定适配为 USDⓈ-M Futures 的快照与私有事件端口。
//! 输入 USDⓈ-M 账户请求、事件 sink 和取消令牌，委托核心账户实现输出统一账户数据。
//! 本模块不实现账户协议、不处理公共行情或订单执行。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    account::gate::futures::GateFuturesAccountAdapter,
    shared::private::{GateContractSpec, GateCredentials},
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct GateUsdmFuturesAccountAdapter {
    inner: GateFuturesAccountAdapter,
}

impl GateUsdmFuturesAccountAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            inner: GateFuturesAccountAdapter::new_for_market_type(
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
impl AccountSnapshotPort for GateUsdmFuturesAccountAdapter {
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
impl AccountEventStreamPort for GateUsdmFuturesAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        self.inner.run_private_stream(request, sink, shutdown).await
    }
}
