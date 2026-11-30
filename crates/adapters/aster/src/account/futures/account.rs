//! Aster Futures 账户 Adapter 与产品生命周期实现。
//! 本模块拥有 Futures 产品实例并实现快照和私有流端口；通用请求和解析委托给共享会话机制。

use crate::AsterCredentials;
use crate::account::shared::session::AsterAccountSession;
use arb_domain::{AccountSnapshot, AccountSnapshotRequest};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct AsterFuturesAccountAdapter {
    session: AsterAccountSession,
}

impl AsterFuturesAccountAdapter {
    /// 创建 `arbitern` Aster Futures 账户适配器。
    ///
    /// # Errors
    ///
    /// 当底层 HTTP client 无法初始化时返回账户数据错误。
    pub fn new(credentials: AsterCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            session: AsterAccountSession::new(credentials)?,
        })
    }
}

#[async_trait]
impl AccountSnapshotPort for AsterFuturesAccountAdapter {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        self.session.futures_position_instruments().await
    }

    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        self.session.fetch_futures_snapshot(request).await
    }
}

#[async_trait]
impl AccountEventStreamPort for AsterFuturesAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        self.session
            .run_futures_stream(request, sink, shutdown)
            .await
    }
}
