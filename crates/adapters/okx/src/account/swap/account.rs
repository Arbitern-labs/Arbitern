//! 将共享 OKX 账户客户端限制为线性 Swap/Futures 边界，并实现账户同步快照与私有事件流端口。
//! 输入必须属于 OKX 衍生品，输出统一账户事实；签名协议、重连监督和持久化不在此包装层处理。

use crate::{
    account::shared::session::OkxPrivateAccountClient, execution::swap::OkxSwapContractSpec,
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct OkxSwapAccountAdapter {
    inner: OkxPrivateAccountClient,
}

impl OkxSwapAccountAdapter {
    /// Builds an isolated OKX Swap account adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication error when the private HTTP client cannot be built.
    pub fn new(credentials: crate::OkxCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            inner: OkxPrivateAccountClient::new(credentials)?,
        })
    }

    #[must_use]
    pub fn with_contracts(self, contracts: impl IntoIterator<Item = OkxSwapContractSpec>) -> Self {
        Self {
            inner: self.inner.with_contracts(contracts),
        }
    }
}

#[async_trait]
impl AccountSnapshotPort for OkxSwapAccountAdapter {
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
            self.inner.fetch_snapshot(request, MarketType::Swap).await
        } else {
            Err(AccountDataError::InvalidRequest(
                "OKX Swap account adapter accepts only swap/futures instruments".into(),
            ))
        }
    }
}

#[async_trait]
impl AccountEventStreamPort for OkxSwapAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        if request.instruments.iter().any(|instrument| {
            !matches!(
                instrument.key.market_type,
                MarketType::Swap | MarketType::Futures
            )
        }) {
            return Err(AccountDataError::InvalidRequest(
                "OKX Swap account stream accepts only swap/futures instruments".into(),
            ));
        }
        let market_type = request
            .instruments
            .first()
            .map_or(MarketType::Swap, |instrument| instrument.key.market_type);
        self.inner
            .run_private_stream(request, market_type, sink, shutdown)
            .await
    }
}
