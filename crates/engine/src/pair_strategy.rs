//! 显式双市场策略的 BBO 读取、版本/TTL 门禁、毛价差与可选固定目标 Worker。
//!
//! 输入是策略规格、两腿行情变化 watch 和共享 `TickStore`，输出价差评估及按 entry/exit 滞回生成的
//! revisioned `PairTarget`；Formula Strategy 的 Hedging 目标、订阅 owner、持久化和下单不属于本模块。

use crate::{
    FreshPairBboSnapshot, PairBboSnapshotError, TickStore, spread_math::symmetric_spread_ratio,
};
use arb_domain::PairId;
use rust_decimal::Decimal;
use std::{sync::Arc, time::SystemTime};
use thiserror::Error;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub const DEFAULT_SLIPPAGE_TICKS: u32 = 5;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct PairStrategyThresholds {
    pub entry_bps: Decimal,
    pub exit_bps: Decimal,
}

impl PairStrategyThresholds {
    /// Creates a hysteresis band for opening and closing a target.
    ///
    /// # Errors
    ///
    /// Returns [`PairStrategySpecError::InvalidThresholds`] unless entry is strictly above exit.
    pub fn new(entry_bps: Decimal, exit_bps: Decimal) -> Result<Self, PairStrategySpecError> {
        if entry_bps <= exit_bps {
            return Err(PairStrategySpecError::InvalidThresholds);
        }
        Ok(Self {
            entry_bps,
            exit_bps,
        })
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct PairStrategySpec {
    pub opportunity_id: String,
    pub first_pair_id: PairId,
    pub second_pair_id: PairId,
    /// Desired absolute position quantity for the A leg. Zero keeps the strategy observational.
    pub target_position: Decimal,
    pub first_slippage_ticks: u32,
    pub second_slippage_ticks: u32,
    pub thresholds: Option<PairStrategyThresholds>,
}

impl PairStrategySpec {
    /// Creates one fixed two-market strategy route.
    ///
    /// # Errors
    ///
    /// Returns [`PairStrategySpecError`] when the identity is blank or both legs resolve to the
    /// same market.
    pub fn new(
        opportunity_id: impl Into<String>,
        first_pair_id: PairId,
        second_pair_id: PairId,
    ) -> Result<Self, PairStrategySpecError> {
        let opportunity_id = opportunity_id.into();
        if opportunity_id.trim().is_empty() {
            return Err(PairStrategySpecError::EmptyOpportunityId);
        }
        if first_pair_id == second_pair_id {
            return Err(PairStrategySpecError::DuplicateLeg);
        }
        Ok(Self {
            opportunity_id,
            first_pair_id,
            second_pair_id,
            target_position: Decimal::ZERO,
            first_slippage_ticks: DEFAULT_SLIPPAGE_TICKS,
            second_slippage_ticks: DEFAULT_SLIPPAGE_TICKS,
            thresholds: None,
        })
    }

    /// Stores the operator-defined A-leg target quantity for later execution planning.
    #[must_use]
    pub const fn with_target_position(mut self, target_position: Decimal) -> Self {
        self.target_position = target_position;
        self
    }

    /// Overrides the default execution-price tolerance for each leg.
    #[must_use]
    pub const fn with_slippage_ticks(
        mut self,
        first_slippage_ticks: u32,
        second_slippage_ticks: u32,
    ) -> Self {
        self.first_slippage_ticks = first_slippage_ticks;
        self.second_slippage_ticks = second_slippage_ticks;
        self
    }

    /// Enables fixed-size target generation with entry/exit hysteresis.
    #[must_use]
    pub const fn with_thresholds(mut self, thresholds: PairStrategyThresholds) -> Self {
        self.thresholds = Some(thresholds);
        self
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Error)]
pub enum PairStrategySpecError {
    #[error("opportunity id must not be blank")]
    EmptyOpportunityId,
    #[error("a pair strategy requires two different market identities")]
    DuplicateLeg,
    #[error("entry threshold must be greater than exit threshold")]
    InvalidThresholds,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum PairTradeDirection {
    SellFirstBuySecond,
    BuyFirstSellSecond,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct PairTarget {
    pub revision: u64,
    pub direction: Option<PairTradeDirection>,
    /// Non-negative desired magnitude for the A leg; `direction` carries its trade direction.
    pub first_quantity: Decimal,
    /// Non-negative desired magnitude for the B leg; `direction` carries its trade direction.
    pub second_quantity: Decimal,
    pub changed: bool,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct PairStrategyEvaluation {
    pub opportunity_id: String,
    pub quotes: FreshPairBboSnapshot,
    pub evaluated_at_ns: i64,
    /// Gross executable edge before fees, slippage, funding, borrow cost, and risk limits.
    pub sell_first_buy_second_edge: Decimal,
    /// Gross executable edge before fees, slippage, funding, borrow cost, and risk limits.
    pub buy_first_sell_second_edge: Decimal,
    pub preferred_direction: PairTradeDirection,
    pub preferred_gross_edge: Decimal,
    /// Present only for a configured strategy; anonymous opportunities remain observational.
    pub target: Option<PairTarget>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum PairStrategyState {
    WaitingForMarketData,
    Blocked(PairBboSnapshotError),
    Evaluated(Box<PairStrategyEvaluation>),
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Error)]
pub enum PairStrategyWorkerError {
    #[error("first market watch closed")]
    FirstMarketWatchClosed,
    #[error("second market watch closed")]
    SecondMarketWatchClosed,
    #[error("system time cannot be represented as Unix nanoseconds")]
    Clock,
}

/// Serial, latest-state worker for one configured pair of markets.
///
/// Either market watch wakes the worker. It then reads both BBO legs together from [`TickStore`],
/// applies the store's TTL gate, skips an already evaluated version pair, and publishes one latest
/// gross-spread evaluation. Configured strategies also emit revisioned targets using entry/exit
/// hysteresis; anonymous opportunities remain observational. The worker never submits orders.
pub struct PairStrategyWorker {
    spec: PairStrategySpec,
    store: Arc<TickStore>,
    first_updates: watch::Receiver<crate::MarketUpdate>,
    second_updates: watch::Receiver<crate::MarketUpdate>,
    state: watch::Sender<PairStrategyState>,
    last_evaluated_versions: Option<(u64, u64)>,
    next_expiry_ns: Option<i64>,
    active_direction: Option<PairTradeDirection>,
    target_revision: u64,
}

impl PairStrategyWorker {
    #[must_use]
    pub fn new(
        spec: PairStrategySpec,
        store: Arc<TickStore>,
        first_updates: watch::Receiver<crate::MarketUpdate>,
        second_updates: watch::Receiver<crate::MarketUpdate>,
        state: watch::Sender<PairStrategyState>,
    ) -> Self {
        Self {
            spec,
            store,
            first_updates,
            second_updates,
            state,
            last_evaluated_versions: None,
            next_expiry_ns: None,
            active_direction: None,
            target_revision: 0,
        }
    }

    /// Restores the last durable control target before the worker begins evaluating new ticks.
    #[must_use]
    pub const fn with_initial_target(
        mut self,
        direction: Option<PairTradeDirection>,
        revision: u64,
    ) -> Self {
        self.active_direction = direction;
        self.target_revision = revision;
        self
    }

    /// Runs until cancellation or until either registered market watch closes.
    ///
    /// # Errors
    ///
    /// Returns [`PairStrategyWorkerError`] when the system clock is unavailable or one of the
    /// fixed market watches closes before shutdown.
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), PairStrategyWorkerError> {
        self.evaluate_latest(unix_timestamp_ns()?).await;
        loop {
            let now_ns = unix_timestamp_ns()?;
            let expiry_delay = self.next_expiry_ns.map(|expiry_ns| {
                let remaining_ns = expiry_ns.saturating_sub(now_ns).max(0);
                std::time::Duration::from_nanos(u64::try_from(remaining_ns).unwrap_or(0))
            });
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                changed = self.first_updates.changed() => {
                    changed.map_err(|_| PairStrategyWorkerError::FirstMarketWatchClosed)?;
                }
                changed = self.second_updates.changed() => {
                    changed.map_err(|_| PairStrategyWorkerError::SecondMarketWatchClosed)?;
                }
                () = tokio::time::sleep(expiry_delay.unwrap_or_default()), if expiry_delay.is_some() => {}
            }
            self.evaluate_latest(unix_timestamp_ns()?).await;
        }
    }

    async fn evaluate_latest(&mut self, now_ns: i64) {
        let quotes = match self
            .store
            .fresh_pair_bbo(self.spec.first_pair_id, self.spec.second_pair_id, now_ns)
            .await
        {
            Ok(quotes) => quotes,
            Err(error) => {
                self.next_expiry_ns = None;
                self.state.send_replace(PairStrategyState::Blocked(error));
                return;
            }
        };
        let versions = (quotes.first.frame_version, quotes.second.frame_version);
        if self.last_evaluated_versions == Some(versions) {
            return;
        }
        self.last_evaluated_versions = Some(versions);
        self.next_expiry_ns = Some(
            quotes
                .first
                .valid_until_ns
                .min(quotes.second.valid_until_ns)
                .saturating_add(1),
        );
        let mut evaluation = evaluate_gross_spread(&self.spec, quotes, now_ns);
        evaluation.target = self.evaluate_target(&evaluation);
        self.state
            .send_replace(PairStrategyState::Evaluated(Box::new(evaluation)));
    }

    fn evaluate_target(&mut self, evaluation: &PairStrategyEvaluation) -> Option<PairTarget> {
        let thresholds = self.spec.thresholds?;
        let next_direction = match self.active_direction {
            Some(direction) => (direction_edge_bps(evaluation, direction) > thresholds.exit_bps)
                .then_some(direction),
            None => (self.spec.target_position > Decimal::ZERO
                && evaluation.preferred_gross_edge * Decimal::from(10_000_u32)
                    >= thresholds.entry_bps)
                .then_some(evaluation.preferred_direction),
        };
        let changed = next_direction != self.active_direction;
        if changed {
            self.target_revision = self.target_revision.saturating_add(1);
            self.active_direction = next_direction;
        }
        let (first_quantity, second_quantity) = match next_direction {
            Some(
                PairTradeDirection::BuyFirstSellSecond | PairTradeDirection::SellFirstBuySecond,
            ) => (self.spec.target_position, self.spec.target_position),
            None => (Decimal::ZERO, Decimal::ZERO),
        };
        Some(PairTarget {
            revision: self.target_revision,
            direction: next_direction,
            first_quantity,
            second_quantity,
            changed,
        })
    }
}

fn evaluate_gross_spread(
    spec: &PairStrategySpec,
    quotes: FreshPairBboSnapshot,
    evaluated_at_ns: i64,
) -> PairStrategyEvaluation {
    let sell_first_buy_second_edge =
        symmetric_spread_ratio(quotes.first.bid_price, quotes.second.ask_price)
            .expect("fresh BBO prices must be positive");
    let buy_first_sell_second_edge =
        symmetric_spread_ratio(quotes.second.bid_price, quotes.first.ask_price)
            .expect("fresh BBO prices must be positive");
    let (preferred_direction, preferred_gross_edge) =
        if sell_first_buy_second_edge >= buy_first_sell_second_edge {
            (
                PairTradeDirection::SellFirstBuySecond,
                sell_first_buy_second_edge,
            )
        } else {
            (
                PairTradeDirection::BuyFirstSellSecond,
                buy_first_sell_second_edge,
            )
        };
    PairStrategyEvaluation {
        opportunity_id: spec.opportunity_id.clone(),
        quotes,
        evaluated_at_ns,
        sell_first_buy_second_edge,
        buy_first_sell_second_edge,
        preferred_direction,
        preferred_gross_edge,
        target: None,
    }
}

fn direction_edge_bps(
    evaluation: &PairStrategyEvaluation,
    direction: PairTradeDirection,
) -> Decimal {
    let edge = match direction {
        PairTradeDirection::SellFirstBuySecond => evaluation.sell_first_buy_second_edge,
        PairTradeDirection::BuyFirstSellSecond => evaluation.buy_first_sell_second_edge,
    };
    edge * Decimal::from(10_000_u32)
}

fn unix_timestamp_ns() -> Result<i64, PairStrategyWorkerError> {
    let duration = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| PairStrategyWorkerError::Clock)?;
    i64::try_from(duration.as_nanos()).map_err(|_| PairStrategyWorkerError::Clock)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MarketChangeHub, MarketIngestor, build_spread_history_sample};
    use arb_domain::{MarketFrame, TickType};
    use std::collections::HashSet;
    use tokio::time::{Duration, timeout};

    fn bbo(pair_id: PairId, received_at_ns: i64, bid: i64, ask: i64) -> MarketFrame {
        MarketFrame::new(
            pair_id,
            None,
            received_at_ns,
            0,
            [
                (TickType::BidPrice, Decimal::new(bid, 0)),
                (TickType::BidSize, Decimal::ONE),
                (TickType::AskPrice, Decimal::new(ask, 0)),
                (TickType::AskSize, Decimal::ONE),
            ],
        )
        .unwrap()
    }

    fn snapshot(first_bid: Decimal, second_ask: Decimal) -> FreshPairBboSnapshot {
        snapshot_from_prices(
            first_bid,
            first_bid + Decimal::ONE,
            second_ask - Decimal::ONE,
            second_ask,
        )
    }

    fn snapshot_from_prices(
        first_bid: Decimal,
        first_ask: Decimal,
        second_bid: Decimal,
        second_ask: Decimal,
    ) -> FreshPairBboSnapshot {
        FreshPairBboSnapshot {
            first: crate::FreshBboSnapshot {
                pair_id: PairId(1),
                bid_price: first_bid,
                bid_size: Decimal::ONE,
                ask_price: first_ask,
                ask_size: Decimal::ONE,
                frame_version: 1,
                source_sequence: None,
                source_at_ns: 1,
                received_at_ns: 1,
                valid_until_ns: 10,
            },
            second: crate::FreshBboSnapshot {
                pair_id: PairId(2),
                bid_price: second_bid,
                bid_size: Decimal::ONE,
                ask_price: second_ask,
                ask_size: Decimal::ONE,
                frame_version: 1,
                source_sequence: None,
                source_at_ns: 1,
                received_at_ns: 1,
                valid_until_ns: 10,
            },
        }
    }

    async fn worker_fixture() -> (
        PairStrategySpec,
        Arc<TickStore>,
        Arc<MarketIngestor>,
        PairStrategyWorker,
        watch::Receiver<PairStrategyState>,
    ) {
        let spec = PairStrategySpec::new("btc-test", PairId(1), PairId(2)).unwrap();
        let store = Arc::new(TickStore::new());
        let changes = Arc::new(MarketChangeHub::new());
        let active = HashSet::from([spec.first_pair_id, spec.second_pair_id]);
        store.reset(active.clone()).await;
        changes.reset(active).await;
        let first_updates = changes.subscribe(spec.first_pair_id).await.unwrap();
        let second_updates = changes.subscribe(spec.second_pair_id).await.unwrap();
        let (state_tx, state_rx) = watch::channel(PairStrategyState::WaitingForMarketData);
        let worker = PairStrategyWorker::new(
            spec.clone(),
            Arc::clone(&store),
            first_updates,
            second_updates,
            state_tx,
        );
        let ingestor = Arc::new(MarketIngestor::new(Arc::clone(&store), changes));
        (spec, store, ingestor, worker, state_rx)
    }

    #[test]
    fn rejects_an_invalid_fixed_pair_route() {
        assert_eq!(
            PairStrategySpec::new("", PairId(1), PairId(2)),
            Err(PairStrategySpecError::EmptyOpportunityId)
        );
        assert_eq!(
            PairStrategySpec::new("same", PairId(1), PairId(1)),
            Err(PairStrategySpecError::DuplicateLeg)
        );
    }

    #[test]
    fn defaults_and_overrides_execution_slippage_ticks() {
        let default = PairStrategySpec::new("default", PairId(1), PairId(2)).unwrap();
        assert_eq!(default.target_position, Decimal::ZERO);
        assert_eq!(default.first_slippage_ticks, DEFAULT_SLIPPAGE_TICKS);
        assert_eq!(default.second_slippage_ticks, DEFAULT_SLIPPAGE_TICKS);

        let overridden = default.with_slippage_ticks(2, 8);
        assert_eq!(overridden.first_slippage_ticks, 2);
        assert_eq!(overridden.second_slippage_ticks, 8);
    }

    #[test]
    fn stores_target_position_for_later_execution_planning() {
        let spec = PairStrategySpec::new("btc", PairId(1), PairId(2))
            .unwrap()
            .with_target_position(Decimal::new(125, 2));

        assert_eq!(spec.target_position, Decimal::new(125, 2));
    }

    #[test]
    fn threshold_band_must_have_hysteresis() {
        assert_eq!(
            PairStrategyThresholds::new(Decimal::ONE, Decimal::ONE),
            Err(PairStrategySpecError::InvalidThresholds)
        );
    }

    #[test]
    fn monitor_and_history_use_the_same_symmetric_bps() {
        let spec = PairStrategySpec::new("same-spread", PairId(1), PairId(2)).unwrap();
        let quotes = snapshot_from_prices(
            Decimal::from(100),
            Decimal::from(101),
            Decimal::from(103),
            Decimal::from(104),
        );
        let evaluation = evaluate_gross_spread(&spec, quotes, 1);
        let monitor_bps = evaluation.buy_first_sell_second_edge * Decimal::from(10_000);
        let history = build_spread_history_sample("pair".into(), quotes, Decimal::ONE, 1);
        assert_eq!(monitor_bps, history.buy_first_sell_second_bps);
        assert_eq!(
            monitor_bps.round_dp(10),
            Decimal::new(1_960_784_313_725, 10)
        );
    }

    #[tokio::test]
    async fn threshold_policy_opens_holds_and_closes_one_versioned_pair_target() {
        let (spec, _store, _ingestor, mut worker, _state_rx) = worker_fixture().await;
        worker.spec = spec
            .with_target_position(Decimal::new(125, 2))
            .with_thresholds(
                PairStrategyThresholds::new(Decimal::new(50, 0), Decimal::new(20, 0)).unwrap(),
            );

        let open_evaluation = evaluate_gross_spread(
            &worker.spec,
            snapshot(Decimal::new(101, 0), Decimal::new(100, 0)),
            1,
        );
        let opened = worker.evaluate_target(&open_evaluation).unwrap();
        assert_eq!(
            opened.direction,
            Some(PairTradeDirection::SellFirstBuySecond)
        );
        assert_eq!(opened.first_quantity, Decimal::new(125, 2));
        assert_eq!(opened.second_quantity, Decimal::new(125, 2));
        assert_eq!(opened.revision, 1);
        assert!(opened.changed);

        let hold_evaluation = evaluate_gross_spread(
            &worker.spec,
            snapshot(Decimal::new(1004, 1), Decimal::new(100, 0)),
            2,
        );
        let held = worker.evaluate_target(&hold_evaluation).unwrap();
        assert_eq!(held.direction, opened.direction);
        assert_eq!(held.revision, 1);
        assert!(!held.changed);

        let close_evaluation = evaluate_gross_spread(
            &worker.spec,
            snapshot(Decimal::new(1001, 1), Decimal::new(100, 0)),
            3,
        );
        let closed = worker.evaluate_target(&close_evaluation).unwrap();
        assert_eq!(closed.direction, None);
        assert_eq!(closed.first_quantity, Decimal::ZERO);
        assert_eq!(closed.second_quantity, Decimal::ZERO);
        assert_eq!(closed.revision, 2);
        assert!(closed.changed);
    }

    #[tokio::test]
    async fn either_leg_wakes_one_serial_pair_evaluation() {
        let (spec, _store, ingestor, worker, mut state_rx) = worker_fixture().await;
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(worker.run(shutdown.clone()));
        let now_ns = unix_timestamp_ns().unwrap();

        let _ = ingestor
            .handle(bbo(spec.first_pair_id, now_ns, 101, 102))
            .await;
        let _ = ingestor
            .handle(bbo(spec.second_pair_id, now_ns, 99, 100))
            .await;

        timeout(Duration::from_secs(1), async {
            loop {
                state_rx.changed().await.unwrap();
                if matches!(&*state_rx.borrow(), PairStrategyState::Evaluated(_)) {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let PairStrategyState::Evaluated(evaluation) = state_rx.borrow().clone() else {
            panic!("expected evaluated strategy state");
        };
        assert_eq!(evaluation.opportunity_id, "btc-test");
        assert_eq!(
            evaluation.sell_first_buy_second_edge,
            Decimal::TWO / Decimal::from(201)
        );
        assert_eq!(
            evaluation.preferred_direction,
            PairTradeDirection::SellFirstBuySecond
        );
        assert_eq!(
            evaluation.quotes.first.frame_version,
            evaluation.quotes.second.frame_version
        );

        let _ = ingestor
            .handle(bbo(spec.second_pair_id, now_ns + 1, 102, 103))
            .await;
        timeout(Duration::from_secs(1), state_rx.changed())
            .await
            .unwrap()
            .unwrap();
        let PairStrategyState::Evaluated(evaluation) = state_rx.borrow().clone() else {
            panic!("expected second evaluation");
        };
        assert_eq!(evaluation.quotes.first.frame_version, 1);
        assert_eq!(evaluation.quotes.second.frame_version, 2);

        shutdown.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn ttl_blocks_the_pair_without_a_skew_check() {
        let (spec, _store, ingestor, worker, mut state_rx) = worker_fixture().await;
        let shutdown = CancellationToken::new();
        let now_ns = unix_timestamp_ns().unwrap();
        let _ = ingestor
            .handle(bbo(
                spec.first_pair_id,
                now_ns - crate::DEFAULT_MARKET_FRESHNESS_NS - 1,
                101,
                102,
            ))
            .await;
        let _ = ingestor
            .handle(bbo(spec.second_pair_id, now_ns, 99, 100))
            .await;
        let task = tokio::spawn(worker.run(shutdown.clone()));

        timeout(Duration::from_secs(1), state_rx.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            &*state_rx.borrow(),
            PairStrategyState::Blocked(PairBboSnapshotError::Stale { pair_id, .. })
                if *pair_id == spec.first_pair_id
        ));

        shutdown.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn evaluated_state_expires_without_another_market_update() {
        let (spec, _store, ingestor, worker, mut state_rx) = worker_fixture().await;
        let shutdown = CancellationToken::new();
        let now_ns = unix_timestamp_ns().unwrap();
        let received_at_ns = now_ns - crate::DEFAULT_MARKET_FRESHNESS_NS + 200_000_000;
        let _ = ingestor
            .handle(bbo(spec.first_pair_id, received_at_ns, 101, 102))
            .await;
        let _ = ingestor
            .handle(bbo(spec.second_pair_id, received_at_ns, 99, 100))
            .await;
        let task = tokio::spawn(worker.run(shutdown.clone()));

        timeout(Duration::from_secs(1), async {
            loop {
                state_rx.changed().await.unwrap();
                if matches!(&*state_rx.borrow(), PairStrategyState::Evaluated(_)) {
                    break;
                }
            }
        })
        .await
        .unwrap();
        timeout(Duration::from_secs(1), async {
            loop {
                state_rx.changed().await.unwrap();
                if matches!(
                    &*state_rx.borrow(),
                    PairStrategyState::Blocked(PairBboSnapshotError::Stale { .. })
                ) {
                    break;
                }
            }
        })
        .await
        .unwrap();

        shutdown.cancel();
        task.await.unwrap().unwrap();
    }
}
