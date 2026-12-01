//! active 市场的最新 Tick/整帧 BBO 内存 Store、版本推进与 BBO 交易新鲜度校验。
//!
//! 输入是归一化 `MarketFrame` 和完整 active `PairId` 集合，输出原子市场快照、帧版本及两腿新鲜度诊断；
//! Adapter 队列、变化通知、参考数据、历史保留、事件时间重排、持久化和策略决策不属于本模块。

use crate::MarketUpdate;
use arb_domain::{MarketFrame, PairId, TICK_TYPE_COUNT, TickType, TickValue};
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};
use thiserror::Error;
use tokio::sync::RwLock;

/// Default maximum age of either BBO leg accepted by the strategy read boundary.
pub const DEFAULT_MARKET_FRESHNESS_NS: i64 = 2_000_000_000;

/// Selects one latest scalar value within the process-wide [`TickStore`].
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub struct TickKey {
    pub pair_id: PairId,
    pub tick_type: TickType,
}

impl TickKey {
    #[must_use]
    pub const fn new(pair_id: PairId, tick_type: TickType) -> Self {
        Self { pair_id, tick_type }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct LatestTickValue {
    pub pair_id: PairId,
    pub value: TickValue,
    pub time_ns: i64,
    pub timeliness_ns: i64,
    pub source_sequence: Option<u64>,
    pub frame_version: u64,
}

/// One atomic point-in-time view of every latest value for a market.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct MarketSnapshot {
    pub pair_id: PairId,
    pub frame_version: u64,
    values: [Option<LatestTickValue>; TICK_TYPE_COUNT],
}

impl MarketSnapshot {
    #[must_use]
    pub fn latest(&self, tick_type: TickType) -> Option<LatestTickValue> {
        self.values[tick_type.as_index()]
    }

    pub fn values(&self) -> impl Iterator<Item = LatestTickValue> + '_ {
        self.values.iter().flatten().copied()
    }

    /// Applies the trading TTL only to BBO fields; other fields retain their latest observation.
    /// Display projections use `latest` directly, including for BBO.
    #[must_use]
    pub fn fresh_latest(&self, tick_type: TickType, now_ns: i64) -> Option<LatestTickValue> {
        let value = self.latest(tick_type)?;
        if !matches!(
            tick_type,
            TickType::BidPrice | TickType::BidSize | TickType::AskPrice | TickType::AskSize
        ) {
            return Some(value);
        }
        let received_at_ns = value.time_ns.checked_add(value.timeliness_ns)?;
        let valid_until_ns = received_at_ns.checked_add(DEFAULT_MARKET_FRESHNESS_NS)?;
        (now_ns <= valid_until_ns).then_some(value)
    }
}

/// One complete, frame-consistent BBO that passed the default freshness gate.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct FreshBboSnapshot {
    pub pair_id: PairId,
    pub frame_version: u64,
    pub source_sequence: Option<u64>,
    pub bid_price: Decimal,
    pub bid_size: Decimal,
    pub ask_price: Decimal,
    pub ask_size: Decimal,
    pub source_at_ns: i64,
    pub received_at_ns: i64,
    pub valid_until_ns: i64,
}

impl FreshBboSnapshot {
    /// Reconstructs the exact BBO carried by one frame after it has been committed.
    ///
    /// # Errors
    ///
    /// Returns [`PairBboSnapshotError`] when the frame lacks a complete valid BBO, timestamp
    /// arithmetic overflows, or the frame has already exceeded the standard two-second TTL.
    pub fn from_committed_frame(
        frame: MarketFrame,
        frame_version: u64,
        now_ns: i64,
    ) -> Result<Self, PairBboSnapshotError> {
        let pair_id = frame.pair_id;
        let value = |tick_type| {
            frame
                .values()
                .iter()
                .find(|value| value.kind == tick_type)
                .copied()
                .ok_or(PairBboSnapshotError::MissingBboField { pair_id, tick_type })
        };
        let bid_price = value(TickType::BidPrice)?.value();
        let bid_size = value(TickType::BidSize)?.value();
        let ask_price = value(TickType::AskPrice)?.value();
        let ask_size = value(TickType::AskSize)?.value();
        if bid_price <= Decimal::ZERO
            || bid_size <= Decimal::ZERO
            || ask_price <= Decimal::ZERO
            || ask_size <= Decimal::ZERO
            || ask_price < bid_price
        {
            return Err(PairBboSnapshotError::InvalidBbo { pair_id });
        }
        let received_at_ns = frame
            .time_ns
            .checked_add(frame.timeliness_ns)
            .ok_or(PairBboSnapshotError::TimestampOverflow { pair_id })?;
        let valid_until_ns = received_at_ns
            .checked_add(DEFAULT_MARKET_FRESHNESS_NS)
            .ok_or(PairBboSnapshotError::TimestampOverflow { pair_id })?;
        if now_ns > valid_until_ns {
            return Err(PairBboSnapshotError::Stale {
                pair_id,
                valid_until_ns,
                now_ns,
            });
        }
        Ok(Self {
            pair_id,
            frame_version,
            source_sequence: frame.source_sequence(),
            bid_price,
            bid_size,
            ask_price,
            ask_size,
            source_at_ns: frame.time_ns,
            received_at_ns,
            valid_until_ns,
        })
    }

    #[must_use]
    pub const fn is_fresh_at(self, now_ns: i64) -> bool {
        now_ns <= self.valid_until_ns
    }
}

/// Two BBO legs captured under the same [`TickStore`] read lock.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct FreshPairBboSnapshot {
    pub first: FreshBboSnapshot,
    pub second: FreshBboSnapshot,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Error)]
pub enum PairBboSnapshotError {
    #[error("market {pair_id:?} has no realtime snapshot")]
    MissingMarket { pair_id: PairId },
    #[error("market {pair_id:?} BBO is missing {tick_type:?}")]
    MissingBboField {
        pair_id: PairId,
        tick_type: TickType,
    },
    #[error("market {pair_id:?} BBO fields do not share one frame version")]
    MixedFrameVersion { pair_id: PairId },
    #[error("market {pair_id:?} BBO contains a non-positive or crossed quote")]
    InvalidBbo { pair_id: PairId },
    #[error("market {pair_id:?} receive or expiry timestamp overflows i64")]
    TimestampOverflow { pair_id: PairId },
    #[error("market {pair_id:?} BBO expired at {valid_until_ns}; evaluation time is {now_ns}")]
    Stale {
        pair_id: PairId,
        valid_until_ns: i64,
        now_ns: i64,
    },
}

#[derive(Debug, Clone)]
struct MarketState {
    frame_version: u64,
    values: [Option<LatestTickValue>; TICK_TYPE_COUNT],
}

impl Default for MarketState {
    fn default() -> Self {
        Self {
            frame_version: 0,
            values: [None; TICK_TYPE_COUNT],
        }
    }
}

/// Process-wide latest-value store with frame-atomic writes and reads.
///
/// [`PairId`] includes venue, market type, and native instrument identity, so
/// frames from every Adapter can safely share this store without collisions.
#[derive(Default)]
struct TickStoreState {
    active: HashSet<PairId>,
    latest: HashMap<PairId, MarketState>,
}

pub struct TickStore {
    state: RwLock<TickStoreState>,
}

impl TickStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: RwLock::new(TickStoreState::default()),
        }
    }

    /// Clears all values and installs the markets accepted after process startup.
    pub async fn reset(&self, active: HashSet<PairId>) {
        let mut state = self.state.write().await;
        state.latest.clear();
        state.active = active;
    }

    /// Applies a subscription change, preserving retained markets and purging removed ones.
    pub async fn reconcile_active(&self, active: HashSet<PairId>) {
        let mut state = self.state.write().await;
        state.latest.retain(|pair_id, _| active.contains(pair_id));
        state.active = active;
    }

    /// Applies every value in a frame under one write lock.
    pub async fn apply(&self, frame: MarketFrame) -> Option<MarketUpdate> {
        let mut store = self.state.write().await;
        if !store.active.contains(&frame.pair_id) {
            return None;
        }
        let market = store.latest.entry(frame.pair_id).or_default();
        market.frame_version = market.frame_version.wrapping_add(1);
        let frame_version = market.frame_version;
        for value in frame.values() {
            market.values[value.kind.as_index()] = Some(LatestTickValue {
                pair_id: frame.pair_id,
                value: *value,
                time_ns: frame.time_ns,
                timeliness_ns: frame.timeliness_ns,
                source_sequence: frame.source_sequence(),
                frame_version,
            });
        }
        Some(MarketUpdate::applied(frame.pair_id, frame_version))
    }

    #[must_use]
    pub async fn latest(&self, pair_id: PairId, tick_type: TickType) -> Option<LatestTickValue> {
        self.state
            .read()
            .await
            .latest
            .get(&pair_id)
            .and_then(|market| market.values[tick_type.as_index()])
    }

    /// Reads all fields for one market under one read lock.
    #[must_use]
    pub async fn market_snapshot(&self, pair_id: PairId) -> Option<MarketSnapshot> {
        self.state
            .read()
            .await
            .latest
            .get(&pair_id)
            .map(|market| MarketSnapshot {
                pair_id,
                frame_version: market.frame_version,
                values: market.values,
            })
    }

    /// Reads two complete market snapshots under one lock without imposing a skew check.
    #[must_use]
    pub async fn pair_market_snapshots(
        &self,
        first_pair_id: PairId,
        second_pair_id: PairId,
    ) -> (Option<MarketSnapshot>, Option<MarketSnapshot>) {
        let state = self.state.read().await;
        let snapshot = |pair_id| {
            state.latest.get(&pair_id).map(|market| MarketSnapshot {
                pair_id,
                frame_version: market.frame_version,
                values: market.values,
            })
        };
        (snapshot(first_pair_id), snapshot(second_pair_id))
    }

    /// Reads the requested market snapshots under one lock for query-wide consistency.
    #[must_use]
    pub async fn market_snapshots(
        &self,
        pair_ids: &HashSet<PairId>,
    ) -> HashMap<PairId, MarketSnapshot> {
        let state = self.state.read().await;
        pair_ids
            .iter()
            .filter_map(|pair_id| {
                state.latest.get(pair_id).map(|market| {
                    (
                        *pair_id,
                        MarketSnapshot {
                            pair_id: *pair_id,
                            frame_version: market.frame_version,
                            values: market.values,
                        },
                    )
                })
            })
            .collect()
    }

    /// Reads two complete BBOs under one lock and applies the default two-second TTL.
    ///
    /// This deliberately does not compare arrival-time skew between legs. A quote exactly on the
    /// TTL boundary is accepted; it becomes stale only when `now_ns > valid_until_ns`.
    ///
    /// # Errors
    ///
    /// Returns [`PairBboSnapshotError`] when either market or BBO field is missing, one leg mixes
    /// frame versions, timestamp arithmetic overflows, or either leg has exceeded its TTL.
    pub async fn fresh_pair_bbo(
        &self,
        first_pair_id: PairId,
        second_pair_id: PairId,
        now_ns: i64,
    ) -> Result<FreshPairBboSnapshot, PairBboSnapshotError> {
        let state = self.state.read().await;
        let first = fresh_bbo(&state, first_pair_id, Some(now_ns))?;
        let second = fresh_bbo(&state, second_pair_id, Some(now_ns))?;
        Ok(FreshPairBboSnapshot { first, second })
    }

    /// Reads complete, frame-consistent books for a caller owning its freshness policy.
    /// Strategy execution checks source timestamps and cadence; display/history may still use TTL.
    ///
    /// # Errors
    /// Returns the same structural/price errors as `fresh_pair_bbo`, without its receipt TTL gate.
    pub async fn latest_pair_bbo(
        &self,
        first_pair_id: PairId,
        second_pair_id: PairId,
    ) -> Result<FreshPairBboSnapshot, PairBboSnapshotError> {
        let state = self.state.read().await;
        Ok(FreshPairBboSnapshot {
            first: fresh_bbo(&state, first_pair_id, None)?,
            second: fresh_bbo(&state, second_pair_id, None)?,
        })
    }

    /// Reads valid whole-frame quotes, including stale quotes, in input order.
    pub async fn latest_bbos(&self, pairs: &[PairId]) -> Vec<Option<FreshBboSnapshot>> {
        let state = self.state.read().await;
        pairs
            .iter()
            .map(|&pair_id| fresh_bbo(&state, pair_id, None).ok())
            .collect()
    }

    /// Reads both markets atomically but retains each leg's freshness result independently.
    /// Normal pair execution still uses `fresh_pair_bbo`; only risk repair may use a healthy leg
    /// when the unrelated peer quote is unavailable.
    pub async fn pair_bbo_results(
        &self,
        first_pair_id: PairId,
        second_pair_id: PairId,
        now_ns: i64,
    ) -> (
        Result<FreshBboSnapshot, PairBboSnapshotError>,
        Result<FreshBboSnapshot, PairBboSnapshotError>,
    ) {
        let state = self.state.read().await;
        (
            fresh_bbo(&state, first_pair_id, Some(now_ns)),
            fresh_bbo(&state, second_pair_id, Some(now_ns)),
        )
    }

    #[must_use]
    pub async fn snapshot(&self) -> HashMap<TickKey, LatestTickValue> {
        self.state
            .read()
            .await
            .latest
            .iter()
            .flat_map(|(pair_id, market)| {
                market
                    .values
                    .iter()
                    .flatten()
                    .map(|value| (TickKey::new(*pair_id, value.value.kind), *value))
            })
            .collect()
    }

    /// Returns the total number of latest scalar values across all markets.
    pub async fn len(&self) -> usize {
        self.state
            .read()
            .await
            .latest
            .values()
            .map(|market| market.values.iter().flatten().count())
            .sum()
    }

    pub async fn is_empty(&self) -> bool {
        self.state.read().await.latest.is_empty()
    }

    /// True after at least one realtime scalar has arrived for every active market.
    pub async fn is_warm(&self) -> bool {
        let state = self.state.read().await;
        !state.active.is_empty()
            && state
                .active
                .iter()
                .all(|pair_id| state.latest.contains_key(pair_id))
    }
}

fn fresh_bbo(
    state: &TickStoreState,
    pair_id: PairId,
    now_ns: Option<i64>,
) -> Result<FreshBboSnapshot, PairBboSnapshotError> {
    let market = state
        .latest
        .get(&pair_id)
        .ok_or(PairBboSnapshotError::MissingMarket { pair_id })?;
    let bid_price = required_bbo_value(market, pair_id, TickType::BidPrice)?;
    let bid_size = required_bbo_value(market, pair_id, TickType::BidSize)?;
    let ask_price = required_bbo_value(market, pair_id, TickType::AskPrice)?;
    let ask_size = required_bbo_value(market, pair_id, TickType::AskSize)?;
    let values = [bid_price, bid_size, ask_price, ask_size];

    if values
        .iter()
        .any(|value| value.frame_version != bid_price.frame_version)
    {
        return Err(PairBboSnapshotError::MixedFrameVersion { pair_id });
    }
    if bid_price.value.value() <= Decimal::ZERO
        || bid_size.value.value() <= Decimal::ZERO
        || ask_price.value.value() <= Decimal::ZERO
        || ask_size.value.value() <= Decimal::ZERO
        || ask_price.value.value() < bid_price.value.value()
    {
        return Err(PairBboSnapshotError::InvalidBbo { pair_id });
    }

    let received_at_ns = bid_price
        .time_ns
        .checked_add(bid_price.timeliness_ns)
        .ok_or(PairBboSnapshotError::TimestampOverflow { pair_id })?;
    let valid_until_ns = received_at_ns
        .checked_add(DEFAULT_MARKET_FRESHNESS_NS)
        .ok_or(PairBboSnapshotError::TimestampOverflow { pair_id })?;
    if let Some(now_ns) = now_ns
        && now_ns > valid_until_ns
    {
        return Err(PairBboSnapshotError::Stale {
            pair_id,
            valid_until_ns,
            now_ns,
        });
    }

    Ok(FreshBboSnapshot {
        pair_id,
        frame_version: bid_price.frame_version,
        source_sequence: bid_price.source_sequence,
        bid_price: bid_price.value.value(),
        bid_size: bid_size.value.value(),
        ask_price: ask_price.value.value(),
        ask_size: ask_size.value.value(),
        source_at_ns: bid_price.time_ns,
        received_at_ns,
        valid_until_ns,
    })
}

fn required_bbo_value(
    market: &MarketState,
    pair_id: PairId,
    tick_type: TickType,
) -> Result<LatestTickValue, PairBboSnapshotError> {
    market.values[tick_type.as_index()]
        .ok_or(PairBboSnapshotError::MissingBboField { pair_id, tick_type })
}

impl Default for TickStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::MarketFrame;
    use rust_decimal::Decimal;

    fn frame(pair_id: PairId, time_ns: i64, bid: i64, size: i64) -> MarketFrame {
        MarketFrame::new(
            pair_id,
            Some(u64::try_from(time_ns).unwrap()),
            time_ns,
            1,
            [
                (TickType::BidPrice, Decimal::new(bid, 1)),
                (TickType::BidSize, Decimal::new(size, 1)),
                (TickType::AskPrice, Decimal::new(bid + 1, 1)),
                (TickType::AskSize, Decimal::new(size + 1, 1)),
            ],
        )
        .unwrap()
    }

    #[test]
    fn reconstructs_exact_fresh_bbo_from_a_committed_frame() {
        let snapshot =
            FreshBboSnapshot::from_committed_frame(frame(PairId(7), 100, 10, 2), 9, 101).unwrap();
        assert_eq!(snapshot.pair_id, PairId(7));
        assert_eq!(snapshot.frame_version, 9);
        assert_eq!(snapshot.source_sequence, Some(100));
        assert_eq!(snapshot.bid_price, Decimal::new(10, 1));
        assert_eq!(snapshot.ask_price, Decimal::new(11, 1));
        assert_eq!(snapshot.received_at_ns, 101);
    }

    #[tokio::test]
    async fn replaces_an_entire_bbo_as_one_version() {
        let store = TickStore::new();
        let pair_id = PairId(17);
        store.reset(HashSet::from([pair_id])).await;
        let _ = store.apply(frame(pair_id, 100, 1_000, 50)).await;
        let _ = store.apply(frame(pair_id, 200, 1_010, 20)).await;

        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        let bid = snapshot.latest(TickType::BidPrice).unwrap();
        let bid_size = snapshot.latest(TickType::BidSize).unwrap();
        let ask = snapshot.latest(TickType::AskPrice).unwrap();
        let ask_size = snapshot.latest(TickType::AskSize).unwrap();
        assert_eq!(snapshot.frame_version, 2);
        assert_eq!(bid.frame_version, 2);
        assert_eq!(bid_size.frame_version, 2);
        assert_eq!(ask.frame_version, 2);
        assert_eq!(ask_size.frame_version, 2);
        assert_eq!(bid.value.value(), Decimal::new(1_010, 1));
        assert_eq!(bid_size.value.value(), Decimal::new(20, 1));
    }

    #[tokio::test]
    async fn reads_two_bbos_under_one_ttl_gate_without_a_skew_limit() {
        let store = TickStore::new();
        let first = PairId(17);
        let second = PairId(23);
        store.reset(HashSet::from([first, second])).await;
        let _ = store.apply(frame(first, 100, 1_000, 50)).await;
        let _ = store.apply(frame(second, 1_000, 2_000, 60)).await;

        let snapshot = store
            .fresh_pair_bbo(first, second, 100 + 1 + DEFAULT_MARKET_FRESHNESS_NS)
            .await
            .unwrap();

        assert_eq!(snapshot.first.received_at_ns, 101);
        assert_eq!(
            snapshot.first.valid_until_ns,
            101 + DEFAULT_MARKET_FRESHNESS_NS
        );
        assert_eq!(snapshot.second.received_at_ns, 1_001);
        assert_eq!(snapshot.first.frame_version, 1);
        assert_eq!(snapshot.second.frame_version, 1);
    }

    #[tokio::test]
    async fn rejects_the_pair_when_either_bbo_exceeds_the_ttl() {
        let store = TickStore::new();
        let first = PairId(17);
        let second = PairId(23);
        store.reset(HashSet::from([first, second])).await;
        let _ = store.apply(frame(first, 100, 1_000, 50)).await;
        let _ = store.apply(frame(second, 200, 2_000, 60)).await;
        let now_ns = 101 + DEFAULT_MARKET_FRESHNESS_NS + 1;

        // REST auxiliary traffic must not renew an expired WS book.
        let _ = store
            .apply(
                MarketFrame::new(
                    first,
                    None,
                    now_ns,
                    0,
                    [(TickType::LastPrice, Decimal::from(100))],
                )
                .unwrap(),
            )
            .await;

        assert_eq!(
            store.fresh_pair_bbo(first, second, now_ns).await,
            Err(PairBboSnapshotError::Stale {
                pair_id: first,
                valid_until_ns: 101 + DEFAULT_MARKET_FRESHNESS_NS,
                now_ns,
            })
        );
        let (first_result, second_result) = store.pair_bbo_results(first, second, now_ns).await;
        assert!(matches!(
            first_result,
            Err(PairBboSnapshotError::Stale { .. })
        ));
        assert_eq!(second_result.unwrap().received_at_ns, 201);
        let _ = store.apply(frame(first, now_ns, 1_010, 50)).await;
        assert!(
            store
                .fresh_pair_bbo(first, second, now_ns + 1)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn rejects_bbo_fields_from_different_frames() {
        let store = TickStore::new();
        let first = PairId(17);
        let second = PairId(23);
        store.reset(HashSet::from([first, second])).await;
        let _ = store.apply(frame(first, 100, 1_000, 50)).await;
        let _ = store.apply(frame(second, 100, 2_000, 60)).await;
        let _ = store
            .apply(
                MarketFrame::new(
                    first,
                    Some(2),
                    200,
                    0,
                    [(TickType::BidPrice, Decimal::new(1_010, 1))],
                )
                .unwrap(),
            )
            .await;

        assert_eq!(
            store.fresh_pair_bbo(first, second, 200).await,
            Err(PairBboSnapshotError::MixedFrameVersion { pair_id: first })
        );
    }

    #[tokio::test]
    async fn rejects_a_crossed_bbo_before_strategy_math() {
        let store = TickStore::new();
        let first = PairId(17);
        let second = PairId(23);
        store.reset(HashSet::from([first, second])).await;
        let _ = store
            .apply(
                MarketFrame::new(
                    first,
                    None,
                    100,
                    0,
                    [
                        (TickType::BidPrice, Decimal::new(1_010, 1)),
                        (TickType::BidSize, Decimal::ONE),
                        (TickType::AskPrice, Decimal::new(1_000, 1)),
                        (TickType::AskSize, Decimal::ONE),
                    ],
                )
                .unwrap(),
            )
            .await;
        let _ = store.apply(frame(second, 100, 2_000, 60)).await;

        assert_eq!(
            store.fresh_pair_bbo(first, second, 200).await,
            Err(PairBboSnapshotError::InvalidBbo { pair_id: first })
        );
    }

    #[tokio::test]
    async fn latest_values_remain_available_while_trading_bbo_expires() {
        let store = TickStore::new();
        let pair_id = PairId(23);
        store.reset(HashSet::from([pair_id])).await;
        let interval = Decimal::from(28_800_000_000_000_i64);
        for value in [
            (TickType::SettleInterval, interval),
            (
                TickType::SettleTimeNext,
                Decimal::from(1_800_000_000_000_000_000_i64),
            ),
            (TickType::FundingRateNext, Decimal::new(1, 4)),
            (TickType::PremiumIndex, Decimal::new(2, 4)),
            (TickType::LastPrice, Decimal::from(100)),
            (TickType::MarkPrice, Decimal::from(100)),
            (TickType::IndexPrice, Decimal::from(100)),
        ] {
            let _ = store
                .apply(MarketFrame::new(pair_id, None, 100, 1, [value]).unwrap())
                .await;
        }
        let _ = store.apply(frame(pair_id, 100, 1_000, 50)).await;
        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        for kind in [
            TickType::BidPrice,
            TickType::AskPrice,
            TickType::BidSize,
            TickType::AskSize,
        ] {
            assert!(
                snapshot
                    .fresh_latest(kind, 101 + DEFAULT_MARKET_FRESHNESS_NS)
                    .is_some()
            );
            assert!(
                snapshot
                    .fresh_latest(kind, 102 + DEFAULT_MARKET_FRESHNESS_NS)
                    .is_none()
            );
        }
        for kind in [
            TickType::SettleInterval,
            TickType::SettleTimeNext,
            TickType::FundingRateNext,
            TickType::PremiumIndex,
            TickType::LastPrice,
            TickType::MarkPrice,
            TickType::IndexPrice,
        ] {
            assert_eq!(snapshot.fresh_latest(kind, i64::MAX), snapshot.latest(kind));
        }
        assert_eq!(
            snapshot
                .fresh_latest(TickType::SettleInterval, 30_000_000_000)
                .unwrap()
                .value
                .value(),
            interval
        );
        assert!(snapshot.latest(TickType::BidPrice).is_some());
        assert!(matches!(
            store.fresh_pair_bbo(pair_id, pair_id, 30_000_000_000).await,
            Err(PairBboSnapshotError::Stale { .. })
        ));
    }

    #[tokio::test]
    async fn keeps_independent_scalar_types_in_one_market_state() {
        let store = TickStore::new();
        let pair_id = PairId(23);
        store.reset(HashSet::from([pair_id])).await;
        let _ = store
            .apply(
                MarketFrame::new(
                    pair_id,
                    None,
                    100,
                    0,
                    [(TickType::MarkPrice, Decimal::new(60_000, 0))],
                )
                .unwrap(),
            )
            .await;
        let _ = store.apply(frame(pair_id, 200, 600_000, 25)).await;

        assert_eq!(store.len().await, 5);
        assert!(store.latest(pair_id, TickType::MarkPrice).await.is_some());
        assert!(store.latest(pair_id, TickType::BidPrice).await.is_some());
    }

    #[tokio::test]
    async fn later_arrival_overwrites_even_with_an_older_event_time() {
        let store = TickStore::new();
        let pair_id = PairId(23);
        store.reset(HashSet::from([pair_id])).await;

        let _ = store.apply(frame(pair_id, 200, 2_000, 20)).await;
        let _ = store.apply(frame(pair_id, 100, 1_000, 10)).await;

        let bid = store.latest(pair_id, TickType::BidPrice).await.unwrap();
        assert_eq!(bid.time_ns, 100);
        assert_eq!(bid.value.value(), Decimal::new(1_000, 1));
        assert_eq!(bid.frame_version, 2);
    }

    #[tokio::test]
    async fn one_store_keeps_markets_from_different_adapters_separate() {
        let store = TickStore::new();
        let spot = PairId::from_parts("binance", "spot", "BTCUSDT");
        let margin = PairId::from_parts("binance", "cross_margin", "BTCUSDT");
        store.reset(HashSet::from([spot, margin])).await;

        let _ = store.apply(frame(spot, 100, 1_000, 10)).await;
        let _ = store.apply(frame(margin, 200, 2_000, 20)).await;

        assert_ne!(spot, margin);
        assert_eq!(
            store
                .latest(spot, TickType::BidPrice)
                .await
                .unwrap()
                .value
                .value(),
            Decimal::new(1_000, 1)
        );
        assert_eq!(
            store
                .latest(margin, TickType::BidPrice)
                .await
                .unwrap()
                .value
                .value(),
            Decimal::new(2_000, 1)
        );
    }

    #[tokio::test]
    async fn unsubscribe_purges_ticks_and_blocks_late_frames() {
        let store = TickStore::new();
        let pair_id = PairId(17);
        store.reset(HashSet::from([pair_id])).await;
        let _ = store.apply(frame(pair_id, 100, 1_000, 10)).await;
        assert!(store.is_warm().await);

        store.reconcile_active(HashSet::new()).await;
        let _ = store.apply(frame(pair_id, 200, 2_000, 20)).await;

        assert!(store.is_empty().await);
        assert!(!store.is_warm().await);
    }

    #[tokio::test]
    async fn process_reset_clears_values_and_requires_warmup_again() {
        let store = TickStore::new();
        let pair_id = PairId(17);
        store.reset(HashSet::from([pair_id])).await;
        let _ = store.apply(frame(pair_id, 100, 1_000, 10)).await;
        assert!(store.is_warm().await);

        store.reset(HashSet::from([pair_id])).await;

        assert!(store.is_empty().await);
        assert!(!store.is_warm().await);
    }
}
