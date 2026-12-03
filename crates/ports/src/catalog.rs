//! 交易所公开币对目录与本地目录快照的出站契约。
//!
//! 输入是独立可刷新子市场或已经标准化的目录条目，输出是交易所目录结果、选品用 24h 统计或持久化快照；
//! 具体 HTTP 协议、SQLite 表结构、刷新调度和实时行情准入不属于本模块。

use arb_domain::{MarketStats, MarketType, PairCatalogEntry, Venue};
use async_trait::async_trait;
use thiserror::Error;

/// One independently refreshable catalog slice owned by a venue Adapter.
///
/// A scope is intentionally smaller than a venue: when one upstream endpoint fails, the
/// application can retain and retry only that submarket without discarding successful siblings.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct PairCatalogScope {
    pub id: &'static str,
    pub label: &'static str,
    pub endpoint: &'static str,
    pub market_types: &'static [MarketType],
}

/// Outbound public-data port implemented once per venue.
#[async_trait]
pub trait PairCatalogPort: Send + Sync {
    fn venue(&self) -> Venue;

    /// Lists the independently refreshable public catalog slices exposed by this Adapter.
    fn scopes(&self) -> &'static [PairCatalogScope];

    /// Returns a complete snapshot for exactly one declared scope.
    async fn fetch_catalog(
        &self,
        scope: PairCatalogScope,
    ) -> Result<Vec<PairCatalogEntry>, PairCatalogError>;

    /// Returns summaries for ranking a catalog without per-symbol open-interest fanout.
    async fn fetch_liquidity_stats(
        &self,
        scope: PairCatalogScope,
        instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        self.fetch_market_stats(scope, instruments).await
    }

    /// Returns 24h volume/turnover and open-interest summaries for one declared scope.
    ///
    /// Bulk endpoints may return every instrument of the scope; venues without a bulk
    /// open-interest endpoint fetch it only for `instruments`. Values are display-only and
    /// never feed trading decisions. The default reports nothing (venue not supported).
    async fn fetch_market_stats(
        &self,
        _scope: PairCatalogScope,
        _instruments: &[String],
    ) -> Result<Vec<MarketStats>, PairCatalogError> {
        Ok(Vec::new())
    }
}

/// Database-neutral last-known-good storage for public pair catalogs.
///
/// Implementations must upsert supplied entries without deleting rows omitted from a refresh.
/// Catalog absence is deliberately not a trading-state signal; realtime market freshness remains
/// responsible for deciding whether an order-producing worker can run.
#[async_trait]
pub trait PairCatalogStatePort: Send + Sync {
    async fn load_pair_catalog(&self) -> Result<Vec<PairCatalogEntry>, PairCatalogStateError>;

    async fn upsert_pair_catalog(
        &self,
        entries: Vec<PairCatalogEntry>,
        refreshed_at_ms: i64,
    ) -> Result<(), PairCatalogStateError>;
}

#[derive(Debug, Error)]
pub enum PairCatalogError {
    #[error("pair catalog transport error: {0}")]
    Transport(String),
    #[error("pair catalog protocol error: {0}")]
    Protocol(String),
}

#[derive(Debug, Error)]
pub enum PairCatalogStateError {
    #[error("pair catalog state storage error: {0}")]
    Storage(String),
    #[error("pair catalog state contains invalid persisted data: {0}")]
    CorruptData(String),
    #[error("invalid pair catalog state request: {0}")]
    InvalidRequest(String),
}
