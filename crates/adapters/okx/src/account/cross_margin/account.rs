//! 将共享 OKX 账户客户端限制为 Cross Margin 市场，并实现该产品的账户同步快照与私有事件流端口。
//! 输入必须属于 OKX Cross Margin，输出统一账户事实；签名协议、重连监督和持久化不在此包装层处理。

use crate::account::shared::session::OkxPrivateAccountClient;
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct OkxCrossMarginAccountAdapter {
    inner: OkxPrivateAccountClient,
}

impl OkxCrossMarginAccountAdapter {
    /// Builds an isolated OKX Cross Margin account adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the private HTTP client cannot be built.
    pub fn new(credentials: crate::OkxCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            inner: OkxPrivateAccountClient::new(credentials)?,
        })
    }
}

#[async_trait]
impl AccountSnapshotPort for OkxCrossMarginAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request
            .instruments
            .iter()
            .all(|instrument| instrument.key.market_type == MarketType::CrossMargin)
        {
            self.inner
                .fetch_snapshot(request, MarketType::CrossMargin)
                .await
        } else {
            Err(AccountDataError::InvalidRequest(
                "OKX Cross Margin account adapter accepts only cross-margin instruments".into(),
            ))
        }
    }
}

#[async_trait]
impl AccountEventStreamPort for OkxCrossMarginAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        if request
            .instruments
            .iter()
            .any(|instrument| instrument.key.market_type != MarketType::CrossMargin)
        {
            return Err(AccountDataError::InvalidRequest(
                "OKX Cross Margin account stream accepts only cross-margin instruments".into(),
            ));
        }
        self.inner
            .run_private_stream(request, MarketType::CrossMargin, sink, shutdown)
            .await
    }
}
