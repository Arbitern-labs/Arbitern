//! 将共享 Hyperliquid 账户客户端限制在永续产品边界，并实现 Futures 快照与私有事件流端口。
//! 输入必须属于 Hyperliquid Futures，输出统一账户事实；协议解析、重连监督和持久化不在此包装层处理。

use crate::account::shared::account::HyperliquidPrivateAccountClient;
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct HyperliquidFuturesAccountAdapter {
    inner: HyperliquidPrivateAccountClient,
}

impl HyperliquidFuturesAccountAdapter {
    /// Builds an isolated Hyperliquid Futures account adapter.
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
impl AccountSnapshotPort for HyperliquidFuturesAccountAdapter {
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
                MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
            )
        }) {
            let market_type = request
                .instruments
                .first()
                .map_or(MarketType::Futures, |item| item.key.market_type);
            self.inner.fetch_snapshot(request, market_type).await
        } else {
            Err(AccountDataError::InvalidRequest(
                "Hyperliquid Futures account adapter accepts only derivative instruments".into(),
            ))
        }
    }
}

#[async_trait]
impl AccountEventStreamPort for HyperliquidFuturesAccountAdapter {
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
