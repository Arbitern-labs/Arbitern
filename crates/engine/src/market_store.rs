//! instrument 元数据、闭合 K 线与历史费率的共享最新参考数据内存 Store。
//!
//! 输入是 Ports 写端提交的统一 `ReferenceData` 与 active `PairId` 集合，输出受上限和排序约束的快照；
//! REST 轮询、实时 BBO、磁盘持久化、事件历史、订阅 owner 和交易规则决策不属于本模块。

use arb_domain::{HistoricalRateType, InstrumentMetadata, ReferenceData};
use arb_ports::MarketStoreWriter;
use async_trait::async_trait;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio::sync::RwLock;

#[derive(Debug, Clone, Hash, Eq, PartialEq)]
pub enum MarketKey {
    Instrument(String),
    KlineSeries {
        pair: String,
        interval: String,
    },
    HistoricalRateSeries {
        pair: String,
        rate_type: HistoricalRateType,
    },
}

pub const KLINE_SERIES_LIMIT: usize = 100;
pub const HISTORICAL_RATE_SERIES_LIMIT: usize = 20;

impl MarketKey {
    #[must_use]
    pub fn from_event(event: &ReferenceData) -> Self {
        match event {
            ReferenceData::Instrument(item) => Self::Instrument(item.pair.clone()),
            ReferenceData::KlineSeries(item) => Self::KlineSeries {
                pair: item.pair.clone(),
                interval: item.interval.clone(),
            },
            ReferenceData::HistoricalRateSeries(item) => Self::HistoricalRateSeries {
                pair: item.pair.clone(),
                rate_type: item.r#type,
            },
        }
    }

    #[must_use]
    pub fn pair(&self) -> &str {
        match self {
            Self::Instrument(pair)
            | Self::KlineSeries { pair, .. }
            | Self::HistoricalRateSeries { pair, .. } => pair,
        }
    }
}

/// Process-wide latest market snapshot per instrument/series identity.
///
/// Historical points are carried as bounded series inside one event. Replacing a
/// series is intentional: this store is not a durable event archive. Every
/// Adapter publishes into the same store, while the venue and market type in
/// each event's pair identity prevent cross-market replacement.
#[derive(Default)]
struct MarketStoreState {
    active: HashSet<String>,
    latest: HashMap<MarketKey, Arc<ReferenceData>>,
}

pub struct MarketStore {
    state: RwLock<MarketStoreState>,
}

impl MarketStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: RwLock::new(MarketStoreState::default()),
        }
    }

    /// Clears all snapshots and installs the markets accepted after process startup.
    pub async fn reset(&self, active: HashSet<String>) {
        let mut state = self.state.write().await;
        state.latest.clear();
        state.active = active;
    }

    /// Applies a subscription change, preserving retained markets and purging removed ones.
    pub async fn reconcile_active(&self, active: HashSet<String>) {
        let mut state = self.state.write().await;
        state.latest.retain(|key, _| active.contains(key.pair()));
        state.active = active;
    }

    pub async fn apply(&self, mut event: ReferenceData) {
        normalize_series(&mut event);
        let key = MarketKey::from_event(&event);
        let mut state = self.state.write().await;
        if !state.active.contains(key.pair()) {
            return;
        }
        state.latest.insert(key, Arc::new(event));
    }

    pub async fn snapshot(&self) -> HashMap<MarketKey, Arc<ReferenceData>> {
        self.state.read().await.latest.clone()
    }

    /// Returns the latest catalog metadata for one normalized market identity.
    pub async fn instrument(&self, pair: &str) -> Option<Arc<InstrumentMetadata>> {
        self.state
            .read()
            .await
            .latest
            .get(&MarketKey::Instrument(pair.to_owned()))
            .and_then(|event| match event.as_ref() {
                ReferenceData::Instrument(metadata) => Some(Arc::new((**metadata).clone())),
                ReferenceData::KlineSeries(_) | ReferenceData::HistoricalRateSeries(_) => None,
            })
    }

    pub async fn len(&self) -> usize {
        self.state.read().await.latest.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.state.read().await.latest.is_empty()
    }

    /// True after Instrument metadata has arrived for every active market.
    pub async fn is_warm(&self) -> bool {
        let state = self.state.read().await;
        !state.active.is_empty()
            && state.active.iter().all(|pair| {
                state
                    .latest
                    .contains_key(&MarketKey::Instrument(pair.clone()))
            })
    }
}

fn normalize_series(event: &mut ReferenceData) {
    match event {
        ReferenceData::Instrument(_) => {}
        ReferenceData::KlineSeries(series) => {
            series.points.sort_by(|left, right| {
                right
                    .close_time
                    .cmp(&left.close_time)
                    .then_with(|| right.open_time.cmp(&left.open_time))
            });
            series.points.truncate(KLINE_SERIES_LIMIT);
        }
        ReferenceData::HistoricalRateSeries(series) => {
            series
                .points
                .sort_by_key(|point| std::cmp::Reverse(point.time));
            series.points.truncate(HISTORICAL_RATE_SERIES_LIMIT);
        }
    }
}

impl Default for MarketStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl MarketStoreWriter for MarketStore {
    async fn write(&self, event: ReferenceData) {
        self.apply(event).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        HistoricalRatePoint, HistoricalRateSeries, InstrumentKind, InstrumentMetadata, KlinePoint,
        KlineSeries, MarketType, RateSemantics, RiskLimitSource, Venue,
    };
    use rust_decimal::Decimal;

    fn rate_series(
        pair: &str,
        event_time: i64,
        point_times: impl IntoIterator<Item = i64>,
    ) -> ReferenceData {
        ReferenceData::HistoricalRateSeries(HistoricalRateSeries {
            pair: pair.into(),
            r#type: HistoricalRateType::Funding,
            semantics: RateSemantics::PositiveLongPaysShort,
            period_ns: None,
            points: point_times
                .into_iter()
                .map(|time| HistoricalRatePoint {
                    time,
                    value: Decimal::new(time, 4),
                })
                .collect(),
            time: event_time,
            timeliness: 0,
            source: "REST /fapi/v1/fundingRate".into(),
        })
    }

    fn kline_series(pair: &str, point_times: impl IntoIterator<Item = i64>) -> ReferenceData {
        ReferenceData::KlineSeries(KlineSeries {
            pair: pair.into(),
            interval: "1m".into(),
            interval_ns: 60_000_000_000,
            points: point_times
                .into_iter()
                .map(|time| KlinePoint {
                    open_time: time - 1,
                    close_time: time,
                    open: Decimal::ONE,
                    high: Decimal::ONE,
                    low: Decimal::ONE,
                    close: Decimal::ONE,
                    base_volume: Decimal::ONE,
                    quote_volume: Decimal::ONE,
                    trade_count: None,
                })
                .collect(),
            time: 1,
            timeliness: 0,
            source: "test".into(),
        })
    }

    fn instrument(pair: &str) -> ReferenceData {
        ReferenceData::Instrument(Box::new(InstrumentMetadata {
            pair: pair.into(),
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
            instrument_kind: InstrumentKind::Perpetual,
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: None,
            quantity_step: None,
            min_quantity: None,
            max_market_quantity: None,
            min_notional: None,
            status: "TRADING".into(),
            trading_status: arb_domain::InstrumentTradingStatus::Trading,
            maintenance_margin_tiers: None,
            risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
            time: 1,
            timeliness: 0,
            source: "test".into(),
        }))
    }

    #[tokio::test]
    async fn replaces_a_reference_series_as_one_snapshot() {
        let store = MarketStore::new();
        store
            .reset(HashSet::from(["binance:usdm_futures:BTCUSDT".into()]))
            .await;
        store
            .apply(rate_series("binance:usdm_futures:BTCUSDT", 2, [2]))
            .await;
        store
            .apply(rate_series("binance:usdm_futures:BTCUSDT", 1, [1]))
            .await;

        assert_eq!(store.len().await, 1);
        let snapshot = store.snapshot().await;
        let event = snapshot.values().next().unwrap();
        let ReferenceData::HistoricalRateSeries(series) = event.as_ref() else {
            panic!("expected rate series");
        };
        assert_eq!(
            series.time, 1,
            "the last arrival wins even when its event time is older"
        );
    }

    #[tokio::test]
    async fn keeps_same_symbol_from_different_markets_separate() {
        let store = MarketStore::new();
        store
            .reset(HashSet::from([
                "binance:usdm_futures:BTCUSDT".into(),
                "bybit:futures:BTCUSDT".into(),
            ]))
            .await;
        store
            .apply(rate_series("binance:usdm_futures:BTCUSDT", 1, [1]))
            .await;
        store
            .apply(rate_series("bybit:futures:BTCUSDT", 2, [2]))
            .await;

        assert_eq!(store.len().await, 2);
    }

    #[tokio::test]
    async fn sorts_newest_first_and_enforces_series_limits() {
        let pair = "binance:usdm_futures:BTCUSDT";
        let store = MarketStore::new();
        store.reset(HashSet::from([pair.into()])).await;

        store.apply(kline_series(pair, 0..150)).await;
        store.apply(rate_series(pair, 1, (0..40).rev())).await;

        let snapshot = store.snapshot().await;
        let ReferenceData::KlineSeries(klines) = snapshot
            .get(&MarketKey::KlineSeries {
                pair: pair.into(),
                interval: "1m".into(),
            })
            .unwrap()
            .as_ref()
        else {
            panic!("expected klines");
        };
        assert_eq!(klines.points.len(), KLINE_SERIES_LIMIT);
        assert_eq!(klines.points.first().unwrap().close_time, 149);
        assert_eq!(klines.points.last().unwrap().close_time, 50);

        let ReferenceData::HistoricalRateSeries(rates) = snapshot
            .get(&MarketKey::HistoricalRateSeries {
                pair: pair.into(),
                rate_type: HistoricalRateType::Funding,
            })
            .unwrap()
            .as_ref()
        else {
            panic!("expected rates");
        };
        assert_eq!(rates.points.len(), HISTORICAL_RATE_SERIES_LIMIT);
        assert_eq!(rates.points.first().unwrap().time, 39);
        assert_eq!(rates.points.last().unwrap().time, 20);
    }

    #[tokio::test]
    async fn unsubscribe_purges_snapshots_and_blocks_late_arrivals() {
        let pair = "binance:usdm_futures:BTCUSDT";
        let store = MarketStore::new();
        store.reset(HashSet::from([pair.into()])).await;
        store.apply(rate_series(pair, 1, [1])).await;

        store.reconcile_active(HashSet::new()).await;
        store.apply(rate_series(pair, 2, [2])).await;

        assert!(store.is_empty().await);
        assert!(!store.is_warm().await);
    }

    #[tokio::test]
    async fn process_reset_clears_snapshots_and_requires_metadata_warmup_again() {
        let pair = "binance:usdm_futures:BTCUSDT";
        let store = MarketStore::new();
        store.reset(HashSet::from([pair.into()])).await;
        store.apply(instrument(pair)).await;
        assert!(store.is_warm().await);

        store.reset(HashSet::from([pair.into()])).await;

        assert!(store.is_empty().await);
        assert!(!store.is_warm().await);
    }
}
