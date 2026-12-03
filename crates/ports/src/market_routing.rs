//! 行情订阅协调与派生路由契约，接受统一订阅、目录和行情帧。
//! 协调端口更新目标订阅，派生端口提供同步内存映射；管线装配、协议解析与帧发布由调用者负责。

use anyhow::Result;
use arb_domain::{MarketFrame, MarketType, PairCatalogEntry, Subscription, Venue};
use async_trait::async_trait;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub const MARKET_LEASE_TTL: Duration = Duration::from_secs(30);
pub const MARKET_LEASE_SYMBOL_LIMIT: usize = 64;
static NEXT_MARKET_LEASE: AtomicU64 = AtomicU64::new(1);

/// Allocates an owner ID shared by Core streams and internal market probes.
#[must_use]
pub fn next_market_lease_id() -> u64 {
    NEXT_MARKET_LEASE.fetch_add(1, Ordering::Relaxed)
}

/// Retries a rolled-back lease release while the market service is running.
///
/// # Errors
/// Returns the last release error if the service is shutting down.
pub async fn release_market_lease(
    subscriptions: &dyn SubscriptionCoordinator,
    id: u64,
    shutdown: &CancellationToken,
) -> Result<()> {
    loop {
        let Err(error) = subscriptions.release_bbo_lease(id).await else {
            return Ok(());
        };
        tokio::select! {
            () = shutdown.cancelled() => return Err(error),
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

pub type MarketRoute = (Venue, MarketType);

/// Registry 声明每条物理路由的完整目标状态，应用负责 Adapter 生命周期。
#[async_trait]
pub trait MarketPipelineControl: Send + Sync {
    fn supports(&self, route: MarketRoute) -> bool;

    async fn reconcile(&self, route: MarketRoute, desired: HashSet<Subscription>) -> Result<()>;
}

/// 协调运行期 BBO 订阅；watched 和租约各自替换，保留独立的配置 owner。
#[async_trait]
pub trait SubscriptionCoordinator: Send + Sync {
    async fn ensure_bbo(&self, entry: &PairCatalogEntry) -> Result<()> {
        self.ensure_bbo_many(std::slice::from_ref(entry)).await
    }

    async fn ensure_bbo_many(&self, entries: &[PairCatalogEntry]) -> Result<()>;

    async fn reconcile_watched_catalog(&self, entries: &[PairCatalogEntry]) -> Result<()>;

    /// Atomically replaces one connection's complete BBO scope.
    async fn replace_bbo_lease(&self, lease_id: u64, entries: &[PairCatalogEntry]) -> Result<()>;

    /// Releases one connection's BBO scope. Repeated releases have the same effect.
    async fn release_bbo_lease(&self, lease_id: u64) -> Result<()> {
        self.replace_bbo_lease(lease_id, &[]).await
    }
}

/// 由目录重建的进程内派生关系。帧查找必须同步完成，只访问内存。
pub trait DerivedMarketRouter: Send + Sync {
    /// 更新路由并返回需要回写目录的修正条目。
    fn reconcile(&self, entries: &[PairCatalogEntry]) -> Vec<PairCatalogEntry>;

    fn route(&self, frame: MarketFrame) -> Vec<MarketFrame>;
}
