//! 明确监控和 active Hedging 的双腿价差历史生命周期编排。
//!
//! 本模块每秒从控制状态重建 owner 集合，为每个唯一两腿+scale 组合持有一个按需逐帧 Worker，
//! 并定期执行 30 天保留清理；采样数学由价差计算模块提供，SQLite schema 与 HTTP 查询不在本模块。

use crate::runtime_support::{unix_timestamp_ns, wait_or_cancel};
use crate::{
    CommittedMarketFrame, FreshBboSnapshot, FreshPairBboSnapshot, MarketChangeHub,
    SpreadKeyPointDetector, TickStore, build_spread_history_sample,
};
use anyhow::{Result, anyhow};
use arb_domain::{
    MarketType, PairDefinitionKind, SPREAD_HISTORY_RETENTION_NS, SpreadDirection, SpreadHistoryLeg,
    SpreadHistoryOwner, SpreadHistorySample, SpreadHistorySource, Venue, market_pair_id,
};
use arb_ports::{ControlStatePort, SpreadHistoryPort};
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::broadcast, task::JoinHandle};
use tokio_util::sync::CancellationToken;

// 保留原有日志过滤目标和未指定 event 的默认标识。
const LOG_TARGET: &str = "arb_engine::spread_history_runtime";

const RECONCILE_INTERVAL: Duration = Duration::from_secs(1);
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const PRUNE_INTERVAL_NS: i64 = 60 * 60 * 1_000_000_000;

#[derive(Debug, Clone, Eq, PartialEq)]
struct CombinationRoute {
    combination_key: String,
    first: SpreadHistoryLeg,
    second: SpreadHistoryLeg,
    scale: Decimal,
    key_threshold_bps: Option<Decimal>,
}

struct RunningCombination {
    route: CombinationRoute,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl RunningCombination {
    async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

/// 价差历史协调任务的句柄。
pub struct SpreadHistoryRuntime {
    task: JoinHandle<()>,
}

impl SpreadHistoryRuntime {
    #[must_use]
    pub fn start(
        control: Arc<dyn ControlStatePort>,
        history: Arc<dyn SpreadHistoryPort>,
        ticks: Arc<TickStore>,
        changes: Arc<MarketChangeHub>,
        shutdown: CancellationToken,
    ) -> Self {
        let task = tokio::spawn(async move {
            let mut workers = HashMap::new();
            let mut last_pruned_at_ns = 0;
            loop {
                if let Err(error) = reconcile(
                    control.as_ref(),
                    Arc::clone(&history),
                    Arc::clone(&ticks),
                    Arc::clone(&changes),
                    &shutdown,
                    &mut workers,
                )
                .await
                {
                    tracing::warn!(target: LOG_TARGET, %error, "价差历史 owner 协调失败，将在下一周期重试");
                }
                if let Ok(now_ns) = unix_timestamp_ns()
                    && now_ns.saturating_sub(last_pruned_at_ns) >= PRUNE_INTERVAL_NS
                {
                    let cutoff_ns = now_ns.saturating_sub(SPREAD_HISTORY_RETENTION_NS);
                    match history.prune_before(cutoff_ns).await {
                        Ok(removed) => {
                            last_pruned_at_ns = now_ns;
                            if removed > 0 {
                                tracing::info!(target: LOG_TARGET, removed, "已清理超过 30 天的价差历史");
                            }
                        }
                        Err(error) => {
                            tracing::warn!(target: LOG_TARGET, %error, "价差历史保留清理失败");
                        }
                    }
                }
                if !wait_or_cancel(&shutdown, RECONCILE_INTERVAL).await {
                    break;
                }
            }
            for (_, worker) in workers {
                worker.stop().await;
            }
        });
        Self { task }
    }

    pub async fn join(self) {
        let _ = self.task.await;
    }
}

#[allow(clippy::too_many_lines)]
async fn reconcile(
    control: &dyn ControlStatePort,
    history: Arc<dyn SpreadHistoryPort>,
    ticks: Arc<TickStore>,
    changes: Arc<MarketChangeHub>,
    shutdown: &CancellationToken,
    workers: &mut HashMap<String, RunningCombination>,
) -> Result<()> {
    let definitions = control
        .list_pair_definitions()
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    let hedgings = control
        .list_hedgings()
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    let mut owners = definitions
        .into_iter()
        .filter(|definition| definition.kind == PairDefinitionKind::Opportunity)
        .map(|definition| SpreadHistoryOwner {
            source: SpreadHistorySource::Opportunity,
            owner_id: definition.id,
            first: history_leg(
                definition.first.venue,
                definition.first.market_type,
                definition.first.instrument,
            ),
            second: history_leg(
                definition.second.venue,
                definition.second.market_type,
                definition.second.instrument,
            ),
            scale: Decimal::ONE,
            key_threshold_bps: definition.key_spread_threshold_bps,
        })
        .collect::<Vec<_>>();
    owners.extend(
        hedgings
            .into_iter()
            .filter(|record| record.state.hedging.status.is_active())
            .map(|record| {
                let hedging = record.state.hedging;
                SpreadHistoryOwner {
                    source: SpreadHistorySource::Hedging,
                    owner_id: hedging.id,
                    first: history_leg(
                        hedging.long.venue,
                        hedging.long.market_type,
                        hedging.long.instrument,
                    ),
                    second: history_leg(
                        hedging.short.venue,
                        hedging.short.market_type,
                        hedging.short.instrument,
                    ),
                    scale: hedging.scale,
                    key_threshold_bps: None,
                }
            }),
    );
    history.register_owners(owners.clone()).await?;

    let mut desired = HashMap::<String, CombinationRoute>::new();
    for owner in owners {
        let combination_key = owner.combination_key();
        desired
            .entry(combination_key.clone())
            .and_modify(|route| {
                route.key_threshold_bps =
                    minimum_threshold(route.key_threshold_bps, owner.key_threshold_bps);
            })
            .or_insert(CombinationRoute {
                combination_key,
                first: owner.first,
                second: owner.second,
                scale: owner.scale,
                key_threshold_bps: owner.key_threshold_bps,
            });
    }

    let stale = workers
        .iter()
        .filter(|(key, running)| {
            running.task.is_finished() || desired.get(*key) != Some(&running.route)
        })
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    for key in stale {
        if let Some(worker) = workers.remove(&key) {
            worker.stop().await;
        }
    }
    for (key, route) in desired {
        if workers.contains_key(&key) {
            continue;
        }
        let first_pair_id = market_pair_id(
            route.first.venue,
            route.first.market_type,
            &route.first.instrument,
        );
        let second_pair_id = market_pair_id(
            route.second.venue,
            route.second.market_type,
            &route.second.instrument,
        );
        let Some(first_updates) = changes.subscribe_frames(first_pair_id).await else {
            continue;
        };
        let Some(second_updates) = changes.subscribe_frames(second_pair_id).await else {
            continue;
        };
        let cancel = shutdown.child_token();
        let task = tokio::spawn(run_combination(
            route.clone(),
            first_pair_id,
            second_pair_id,
            ticks.clone(),
            first_updates,
            second_updates,
            history.clone(),
            cancel.clone(),
        ));
        workers.insert(
            key,
            RunningCombination {
                route,
                cancel,
                task,
            },
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_combination(
    route: CombinationRoute,
    first_pair_id: arb_domain::PairId,
    second_pair_id: arb_domain::PairId,
    ticks: Arc<TickStore>,
    mut first_updates: broadcast::Receiver<CommittedMarketFrame>,
    mut second_updates: broadcast::Receiver<CommittedMarketFrame>,
    history: Arc<dyn SpreadHistoryPort>,
    shutdown: CancellationToken,
) {
    let mut detector = SpreadKeyPointDetector::new(route.key_threshold_bps);
    let mut buffer = SampleBuffer::default();
    let mut first = None;
    let mut second = None;
    if let Ok(now_ns) = unix_timestamp_ns()
        && let Ok(quotes) = ticks
            .fresh_pair_bbo(first_pair_id, second_pair_id, now_ns)
            .await
    {
        first = Some(quotes.first);
        second = Some(quotes.second);
        push_current_sample(&route, &mut detector, &mut buffer, first, second, now_ns);
    }
    let mut flush = tokio::time::interval(FLUSH_INTERVAL);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    flush.tick().await;
    loop {
        enum Event {
            Shutdown,
            Flush,
            First(Result<CommittedMarketFrame, broadcast::error::RecvError>),
            Second(Result<CommittedMarketFrame, broadcast::error::RecvError>),
        }
        let event = tokio::select! {
            () = shutdown.cancelled() => Event::Shutdown,
            _ = flush.tick() => Event::Flush,
            frame = first_updates.recv() => Event::First(frame),
            frame = second_updates.recv() => Event::Second(frame),
        };
        match event {
            Event::Shutdown => {
                flush_buffer(&history, &route.combination_key, &mut buffer).await;
                break;
            }
            Event::Flush => flush_buffer(&history, &route.combination_key, &mut buffer).await,
            Event::First(frame) => match frame {
                Ok(frame) => update_leg_and_sample(
                    &route,
                    &mut detector,
                    &mut buffer,
                    frame,
                    true,
                    &mut first,
                    &mut second,
                ),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(target: LOG_TARGET, combination = %route.combination_key, skipped, "价差历史逐帧通道滞后，回退到最新原子 BBO");
                    resync_latest(
                        &route,
                        &ticks,
                        first_pair_id,
                        second_pair_id,
                        &mut detector,
                        &mut buffer,
                        &mut first,
                        &mut second,
                    )
                    .await;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    flush_buffer(&history, &route.combination_key, &mut buffer).await;
                    break;
                }
            },
            Event::Second(frame) => match frame {
                Ok(frame) => update_leg_and_sample(
                    &route,
                    &mut detector,
                    &mut buffer,
                    frame,
                    false,
                    &mut first,
                    &mut second,
                ),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(target: LOG_TARGET, combination = %route.combination_key, skipped, "价差历史逐帧通道滞后，回退到最新原子 BBO");
                    resync_latest(
                        &route,
                        &ticks,
                        first_pair_id,
                        second_pair_id,
                        &mut detector,
                        &mut buffer,
                        &mut first,
                        &mut second,
                    )
                    .await;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    flush_buffer(&history, &route.combination_key, &mut buffer).await;
                    break;
                }
            },
        }
    }
}

fn update_leg_and_sample(
    route: &CombinationRoute,
    detector: &mut SpreadKeyPointDetector,
    buffer: &mut SampleBuffer,
    frame: CommittedMarketFrame,
    is_first: bool,
    first: &mut Option<FreshBboSnapshot>,
    second: &mut Option<FreshBboSnapshot>,
) {
    let Ok(now_ns) = unix_timestamp_ns() else {
        return;
    };
    let Ok(snapshot) = FreshBboSnapshot::from_committed_frame(
        frame.frame(),
        frame.update().frame_version(),
        now_ns,
    ) else {
        return;
    };
    if is_first {
        if first.is_some_and(|current| current.frame_version >= snapshot.frame_version) {
            return;
        }
        *first = Some(snapshot);
    } else {
        if second.is_some_and(|current| current.frame_version >= snapshot.frame_version) {
            return;
        }
        *second = Some(snapshot);
    }
    push_current_sample(route, detector, buffer, *first, *second, now_ns);
}

#[allow(clippy::too_many_arguments)]
async fn resync_latest(
    route: &CombinationRoute,
    ticks: &TickStore,
    first_pair_id: arb_domain::PairId,
    second_pair_id: arb_domain::PairId,
    detector: &mut SpreadKeyPointDetector,
    buffer: &mut SampleBuffer,
    first: &mut Option<FreshBboSnapshot>,
    second: &mut Option<FreshBboSnapshot>,
) {
    let Ok(now_ns) = unix_timestamp_ns() else {
        return;
    };
    let Ok(quotes) = ticks
        .fresh_pair_bbo(first_pair_id, second_pair_id, now_ns)
        .await
    else {
        return;
    };
    *first = Some(quotes.first);
    *second = Some(quotes.second);
    push_current_sample(route, detector, buffer, *first, *second, now_ns);
}

fn push_current_sample(
    route: &CombinationRoute,
    detector: &mut SpreadKeyPointDetector,
    buffer: &mut SampleBuffer,
    first: Option<FreshBboSnapshot>,
    second: Option<FreshBboSnapshot>,
    now_ns: i64,
) {
    let (Some(first), Some(second)) = (first, second) else {
        return;
    };
    if !first.is_fresh_at(now_ns) || !second.is_fresh_at(now_ns) {
        return;
    }
    let observed_at_ns = first.received_at_ns.max(second.received_at_ns);
    let mut sample = build_spread_history_sample(
        route.combination_key.clone(),
        FreshPairBboSnapshot { first, second },
        route.scale,
        observed_at_ns,
    );
    sample.key_directions = detector.detect(&sample);
    buffer.push(sample);
}

#[derive(Default)]
struct SampleBuffer {
    samples: Vec<SpreadHistorySample>,
}

impl SampleBuffer {
    fn push(&mut self, sample: SpreadHistorySample) {
        self.samples.push(sample);
    }

    fn drain_key_samples(&mut self) -> Vec<SpreadHistorySample> {
        let samples = std::mem::take(&mut self.samples);
        if samples.len() <= 2 {
            return samples;
        }
        let mut selected = HashSet::from([0, samples.len() - 1]);
        for direction in SpreadDirection::ALL {
            let mut high = 0;
            let mut low = 0;
            for index in 1..samples.len() {
                if samples[index].spread(direction) > samples[high].spread(direction) {
                    high = index;
                }
                if samples[index].spread(direction) < samples[low].spread(direction) {
                    low = index;
                }
            }
            selected.insert(high);
            selected.insert(low);
        }
        for (index, sample) in samples.iter().enumerate() {
            if !sample.key_directions.is_empty() {
                selected.insert(index);
            }
        }
        samples
            .into_iter()
            .enumerate()
            .filter_map(|(index, sample)| selected.contains(&index).then_some(sample))
            .collect()
    }
}

async fn flush_buffer(
    history: &Arc<dyn SpreadHistoryPort>,
    combination_key: &str,
    buffer: &mut SampleBuffer,
) {
    let samples = buffer.drain_key_samples();
    if samples.is_empty() {
        return;
    }
    if let Err(error) = history.record_samples(samples).await {
        tracing::warn!(target: LOG_TARGET, combination = %combination_key, %error, "价差历史样本批量写入失败");
    }
}

fn history_leg(venue: Venue, market_type: MarketType, instrument: String) -> SpreadHistoryLeg {
    let (venue, market_type) = match (venue, market_type) {
        (Venue::Gate, MarketType::CrossExFutures) => (Venue::GateCrossEx, MarketType::Futures),
        (Venue::Gate, MarketType::CrossExSpot) => (Venue::GateCrossEx, MarketType::Spot),
        route => route,
    };
    SpreadHistoryLeg {
        venue,
        market_type,
        instrument,
    }
}

fn minimum_threshold(left: Option<Decimal>, right: Option<Decimal>) -> Option<Decimal> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::SpreadBboSnapshot;

    fn sample(
        observed_at_ns: i64,
        sell_bps: i64,
        buy_bps: i64,
        key_directions: Vec<SpreadDirection>,
    ) -> SpreadHistorySample {
        let bbo = SpreadBboSnapshot {
            bid_price: Decimal::from(100),
            bid_size: Decimal::ONE,
            ask_price: Decimal::from(101),
            ask_size: Decimal::ONE,
            source_at_ns: observed_at_ns,
            received_at_ns: observed_at_ns,
            source_sequence: Some(u64::try_from(observed_at_ns).unwrap()),
        };
        SpreadHistorySample {
            combination_key: "combination".into(),
            observed_at_ns,
            first: bbo.clone(),
            second: bbo,
            sell_first_buy_second_bps: Decimal::from(sell_bps),
            buy_first_sell_second_bps: Decimal::from(buy_bps),
            key_directions,
        }
    }

    #[test]
    fn one_second_buffer_keeps_endpoints_both_extrema_and_threshold_crossing() {
        let mut buffer = SampleBuffer::default();
        buffer.push(sample(1, 1, 0, Vec::new()));
        buffer.push(sample(2, 2, -50, Vec::new()));
        buffer.push(sample(3, 100, 1, Vec::new()));
        buffer.push(sample(4, 3, 2, vec![SpreadDirection::SellFirstBuySecond]));
        buffer.push(sample(5, 4, 3, Vec::new()));
        buffer.push(sample(6, 5, 4, Vec::new()));
        buffer.push(sample(7, 6, 30, Vec::new()));

        let observed = buffer
            .drain_key_samples()
            .into_iter()
            .map(|sample| sample.observed_at_ns)
            .collect::<Vec<_>>();
        assert_eq!(observed, vec![1, 2, 3, 4, 7]);
        assert!(buffer.drain_key_samples().is_empty());
    }
}
