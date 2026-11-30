//! 将共享 OKX 账户客户端限制为 Spot 市场，并实现现货账户同步快照与私有事件流端口。
//! 输入必须属于 OKX Spot，输出统一账户事实；签名协议、重连监督和持久化不在此包装层处理。

use crate::account::shared::session::OkxPrivateAccountClient;
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct OkxSpotAccountAdapter {
    inner: OkxPrivateAccountClient,
}

impl OkxSpotAccountAdapter {
    /// Builds an isolated OKX Spot account adapter.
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
impl AccountSnapshotPort for OkxSpotAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request
            .instruments
            .iter()
            .all(|instrument| instrument.key.market_type == MarketType::Spot)
        {
            self.inner.fetch_snapshot(request, MarketType::Spot).await
        } else {
            Err(AccountDataError::InvalidRequest(
                "OKX Spot account adapter accepts only spot instruments".into(),
            ))
        }
    }
}

#[async_trait]
impl AccountEventStreamPort for OkxSpotAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        if request
            .instruments
            .iter()
            .any(|instrument| instrument.key.market_type != MarketType::Spot)
        {
            return Err(AccountDataError::InvalidRequest(
                "OKX Spot account stream accepts only spot instruments".into(),
            ));
        }
        self.inner
            .run_private_stream(request, MarketType::Spot, sink, shutdown)
            .await
    }
}
