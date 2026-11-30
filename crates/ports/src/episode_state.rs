//! Episode 聚合及其 Fill/Funding 历史投影的持久化、查询与按 Hedging 计数契约。
//! 输入是幂等事件、Settling 阶段的权威历史重建和筛选查询，输出是 Open→Settling→Closed 生命周期状态、页面或错误。
//! Episode 的归属与结算调度、交易策略计算、交易所历史协议和具体存储实现不属于本模块。

use arb_domain::{
    Episode, EpisodeEventQuery, EpisodeFill, EpisodeFillPage, EpisodeFunding, EpisodeFundingPage,
    EpisodePage, EpisodeQuery, EpisodeStatus,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use thiserror::Error;

#[async_trait]
pub trait EpisodeStatePort: Send + Sync {
    /// Idempotently associates one fill with an open episode and folds its accounting totals.
    /// Fills at or before the latest Settling/Closed boundary are historical replays, even when a
    /// new Open exists. `seed` is inserted only when no Open exists; `None` means duplicate/replay.
    async fn record_episode_fill(
        &self,
        seed: Episode,
        fill: EpisodeFill,
    ) -> Result<Option<Episode>, EpisodeStateError>;

    /// Upserts a bill's latest allocation revision in its original episode, including Closed.
    /// Recomputes funding totals atomically without changing status, fills or other accounting.
    /// Older/repeated revisions and payments outside the episode window return `None`.
    async fn record_episode_funding(
        &self,
        funding: EpisodeFunding,
    ) -> Result<Option<Episode>, EpisodeStateError>;

    async fn begin_episode_settling(
        &self,
        id: &str,
        close_time_ns: i64,
    ) -> Result<Option<Episode>, EpisodeStateError>;

    /// Idempotently appends one already-authoritative history batch while an Episode is Settling.
    /// The aggregate is deliberately not folded yet; `arbitern` exposes successfully fetched first-leg
    /// facts even when the other leg fails, then rebuilds the aggregate after both legs complete.
    async fn append_settling_history(
        &self,
        episode: &str,
        fills: Vec<EpisodeFill>,
        fundings: Vec<EpisodeFunding>,
    ) -> Result<(), EpisodeStateError>;

    async fn close_episode(
        &self,
        id: &str,
        long_last_price: Decimal,
        short_last_price: Decimal,
    ) -> Result<Option<Episode>, EpisodeStateError>;

    /// Atomically replaces a Settling episode's projected events with one complete authoritative
    /// history reconstruction and publishes the supplied Closed aggregate.
    async fn finalize_episode(
        &self,
        episode: Episode,
        fills: Vec<EpisodeFill>,
        fundings: Vec<EpisodeFunding>,
    ) -> Result<Option<Episode>, EpisodeStateError>;

    async fn delete_empty_episode(&self, id: &str) -> Result<bool, EpisodeStateError>;

    async fn get_episode(&self, id: &str) -> Result<Option<Episode>, EpisodeStateError>;

    async fn latest_episode(&self, hedging: &str) -> Result<Option<Episode>, EpisodeStateError>;

    /// Counts all retained Open, Settling, and Closed Episodes for this exact Hedging ID.
    async fn count_episodes(&self, hedging: &str) -> Result<u64, EpisodeStateError>;

    async fn list_episodes(
        &self,
        hedging: Option<&str>,
        statuses: &[EpisodeStatus],
        limit: u32,
    ) -> Result<Vec<Episode>, EpisodeStateError>;

    async fn list_episode_fills(
        &self,
        episode: &str,
        limit: u32,
    ) -> Result<Vec<EpisodeFill>, EpisodeStateError>;

    async fn list_episode_fundings(
        &self,
        episode: &str,
        limit: u32,
    ) -> Result<Vec<EpisodeFunding>, EpisodeStateError>;

    /// `arbitern`-compatible filtered episode page ordered by open time descending and id ascending.
    async fn query_episodes(&self, query: EpisodeQuery) -> Result<EpisodePage, EpisodeStateError>;

    /// `arbitern`-compatible fill page ordered by timestamp descending, leg and native fill id ascending.
    async fn query_episode_fills(
        &self,
        episode: &str,
        query: EpisodeEventQuery,
    ) -> Result<EpisodeFillPage, EpisodeStateError>;

    /// `arbitern`-compatible funding page ordered by timestamp descending, leg and native payment id ascending.
    async fn query_episode_fundings(
        &self,
        episode: &str,
        query: EpisodeEventQuery,
    ) -> Result<EpisodeFundingPage, EpisodeStateError>;

    /// `arbitern` Hedging-level fill history across every Episode in the Hedging lifetime.
    async fn query_hedging_fills(
        &self,
        hedging: &str,
        query: EpisodeEventQuery,
    ) -> Result<EpisodeFillPage, EpisodeStateError>;

    /// `arbitern` Hedging-level funding history across every Episode in the Hedging lifetime.
    async fn query_hedging_fundings(
        &self,
        hedging: &str,
        query: EpisodeEventQuery,
    ) -> Result<EpisodeFundingPage, EpisodeStateError>;
}

#[derive(Debug, Error)]
pub enum EpisodeStateError {
    #[error("invalid episode-state request: {0}")]
    InvalidRequest(String),
    #[error("episode-state conflict: {0}")]
    Conflict(String),
    #[error("episode-state storage error: {0}")]
    Storage(String),
    #[error("episode-state contains invalid persisted data: {0}")]
    CorruptData(String),
}
