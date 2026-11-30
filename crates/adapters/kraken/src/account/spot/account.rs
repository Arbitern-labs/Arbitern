//! 实现 Kraken Spot 账户快照和私有事件端口。
//! Spot 范围请求委托给共享签名客户端，账户流持续输出统一账户事件，直到收到取消信号。
//! 订单执行、历史分页和公开 Spot 行情轮询不属于本模块。
use crate::account::shared::account::KrakenPrivateAccountClient;
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct KrakenSpotAccountAdapter {
    inner: KrakenPrivateAccountClient,
}

impl KrakenSpotAccountAdapter {
    /// Builds an isolated Kraken Spot account adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the private HTTP client cannot be built.
    pub fn new(credentials: crate::KrakenCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            inner: KrakenPrivateAccountClient::new(credentials)?,
        })
    }
}

#[async_trait]
impl AccountSnapshotPort for KrakenSpotAccountAdapter {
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
                "Kraken Spot account adapter accepts only spot instruments".into(),
            ))
        }
    }
}

#[async_trait]
impl AccountEventStreamPort for KrakenSpotAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        crate::account::shared::account_stream::run(
            &self.inner,
            MarketType::Spot,
            request,
            sink,
            shutdown,
        )
        .await
    }
}
