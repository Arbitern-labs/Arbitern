//! 实现 Kraken Futures 账户快照和私有事件端口。
//! Futures 范围请求委托给共享签名客户端，账户流持续输出统一账户事件，直到收到取消信号。
//! 订单执行、历史分页和公开 Futures 行情轮询不属于本模块。
use crate::account::shared::account::KrakenPrivateAccountClient;
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct KrakenFuturesAccountAdapter {
    inner: KrakenPrivateAccountClient,
}

impl KrakenFuturesAccountAdapter {
    /// Builds an isolated Kraken Futures account adapter.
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
impl AccountSnapshotPort for KrakenFuturesAccountAdapter {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        self.inner.position_instruments().await
    }

    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request.instruments.iter().all(|instrument| {
            matches!(
                instrument.key.market_type,
                MarketType::Swap | MarketType::Futures
            )
        }) {
            self.inner
                .fetch_snapshot(request, MarketType::Futures)
                .await
        } else {
            Err(AccountDataError::InvalidRequest(
                "Kraken Futures account adapter accepts only swap/futures instruments".into(),
            ))
        }
    }
}

#[async_trait]
impl AccountEventStreamPort for KrakenFuturesAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        let market_type = request
            .instruments
            .first()
            .map_or(MarketType::Futures, |item| item.key.market_type);
        crate::account::shared::account_stream::run(
            &self.inner,
            market_type,
            request,
            sink,
            shutdown,
        )
        .await
    }
}
