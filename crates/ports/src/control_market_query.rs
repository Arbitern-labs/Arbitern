//! Route-aware public market reads for control-plane previews and charts.
//!
//! The caller supplies an exact market subscription and history window. Implementations own
//! product routing and request cancellation, independently of live subscription ownership.

use arb_domain::{HistoricalRatePoint, InstrumentMetadata, KlinePoint, Subscription};
use async_trait::async_trait;
use rust_decimal::Decimal;

use crate::RateHistoryKind;

#[async_trait]
pub trait ControlMarketQuery: Send + Sync {
    /// Native backing market for a derived product, as reconciled by the catalog runtime.
    fn native_history_subscription(&self, _subscription: &Subscription) -> Option<Subscription> {
        None
    }

    /// Fetches and parses the public trading specification for one instrument without starting
    /// a realtime producer or writing a market store.
    ///
    /// # Errors
    ///
    /// The default implementation reports that the query is unavailable; market pipeline
    /// implementations should provide the public adapter read.
    async fn fetch_instrument_metadata(
        &self,
        subscription: &Subscription,
    ) -> anyhow::Result<InstrumentMetadata> {
        let _ = subscription;
        anyhow::bail!("instrument metadata query is unavailable")
    }

    async fn fetch_rest_snapshot(
        &self,
        subscription: &Subscription,
    ) -> anyhow::Result<(InstrumentMetadata, Decimal)>;

    async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> anyhow::Result<Vec<KlinePoint>>;

    async fn fetch_rate_history(
        &self,
        subscription: &Subscription,
        kind: RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> anyhow::Result<Vec<HistoricalRatePoint>>;
}
