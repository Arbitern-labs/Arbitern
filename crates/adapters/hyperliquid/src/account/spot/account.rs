//! 将共享 Hyperliquid 账户客户端限制在 Spot 产品边界，并实现现货快照与私有事件流端口。
//! 输入必须属于 Hyperliquid Spot，输出统一账户事实；协议解析、重连监督和持久化不在此包装层处理。

use crate::account::shared::account::HyperliquidPrivateAccountClient;
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct HyperliquidSpotAccountAdapter {
    inner: HyperliquidPrivateAccountClient,
}

impl HyperliquidSpotAccountAdapter {
    /// Builds an isolated Hyperliquid Spot account adapter.
    ///
    /// # Errors
    ///
    /// Returns an account authentication error for an invalid address or HTTP setup.
    pub fn new(
        credentials: &crate::HyperliquidCredentials,
        user_address: impl Into<String>,
    ) -> Result<Self, AccountDataError> {
        Ok(Self {
            inner: HyperliquidPrivateAccountClient::new(credentials, user_address)?,
        })
    }
}

#[async_trait]
impl AccountSnapshotPort for HyperliquidSpotAccountAdapter {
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
                "Hyperliquid Spot account adapter accepts only spot instruments".into(),
            ))
        }
    }
}

#[async_trait]
impl AccountEventStreamPort for HyperliquidSpotAccountAdapter {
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
