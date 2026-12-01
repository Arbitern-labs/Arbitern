//! Collects process-local latency and freshness samples in fixed atomic buckets.
//!
//! Writers record numeric samples by market or execution route. Readers merge the buckets and
//! summarize them on demand. Trading decisions, transport and persistent logging stay with callers.

use serde::Serialize;
use std::{
    cell::Cell,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

const GROUPS: usize = 16;
const MIN_POWER: u32 = 6;
const MAX_POWER: u32 = 34;
const STEPS: usize = 8;
const BUCKETS: usize = 2 + (MAX_POWER - MIN_POWER + 1) as usize * STEPS;

#[derive(Clone, Copy)]
pub(crate) enum Metric {
    DequeueToWrite,
    DerivedDequeueToWrite,
    WakeToFirstPlace,
    WakeToLastPlace,
    AckSuccess,
    AckRejected,
    AckUncertain,
    AckLocalFailure,
    AckFailed,
    LongReceiptAge,
    ShortReceiptAge,
    OlderReceiptAge,
    LongSourceAge,
    ShortSourceAge,
    OlderSourceAge,
}

const METRICS: [(Metric, &str); 15] = [
    (Metric::DequeueToWrite, "dequeue_to_write"),
    (Metric::DerivedDequeueToWrite, "derived_dequeue_to_write"),
    (Metric::WakeToFirstPlace, "wake_to_first_place"),
    (Metric::WakeToLastPlace, "wake_to_last_place"),
    (Metric::AckSuccess, "ack_success"),
    (Metric::AckRejected, "ack_rejected"),
    (Metric::AckUncertain, "ack_uncertain"),
    (Metric::AckLocalFailure, "ack_local_failure"),
    (Metric::AckFailed, "ack_failed"),
    (Metric::LongReceiptAge, "long_receipt_age"),
    (Metric::ShortReceiptAge, "short_receipt_age"),
    (Metric::OlderReceiptAge, "older_receipt_age"),
    (Metric::LongSourceAge, "long_source_age"),
    (Metric::ShortSourceAge, "short_source_age"),
    (Metric::OlderSourceAge, "older_source_age"),
];

#[derive(Clone, Copy)]
pub(crate) enum Counter {
    NativeAttempts,
    DerivedAttempts,
    NativeInactive,
    DerivedInactive,
    WakeRounds,
    StartupRounds,
    WakeNoSubmit,
    StartupNoSubmit,
    FirstPlaceEligible,
    LastPlaceEligible,
    AckAttempts,
    FreshnessChecks,
    FreshnessRejected,
    FreshnessClockAnomalies,
}

const COUNTERS: &[(Counter, &str)] = &[
    (Counter::NativeAttempts, "native_attempts"),
    (Counter::DerivedAttempts, "derived_attempts"),
    (Counter::NativeInactive, "native_inactive"),
    (Counter::DerivedInactive, "derived_inactive"),
    (Counter::WakeRounds, "wake_rounds"),
    (Counter::StartupRounds, "startup_rounds"),
    (Counter::WakeNoSubmit, "wake_no_submit"),
    (Counter::StartupNoSubmit, "startup_no_submit"),
    (Counter::FirstPlaceEligible, "first_place_eligible"),
    (Counter::LastPlaceEligible, "last_place_eligible"),
    (Counter::AckAttempts, "ack_attempts"),
    (Counter::FreshnessChecks, "freshness_checks"),
    (Counter::FreshnessRejected, "freshness_rejected"),
    (
        Counter::FreshnessClockAnomalies,
        "freshness_clock_anomalies",
    ),
];

#[repr(align(64))]
struct Group {
    buckets: [[AtomicU64; BUCKETS]; METRICS.len()],
    counters: [AtomicU64; COUNTERS.len()],
}

static DATA: [Group; GROUPS] = [const {
    Group {
        buckets: [const { [const { AtomicU64::new(0) }; BUCKETS] }; METRICS.len()],
        counters: [const { AtomicU64::new(0) }; COUNTERS.len()],
    }
}; GROUPS];

#[allow(clippy::cast_possible_truncation)] // Only the low bits select a power-of-two group.
fn metric_group(id: u64) -> &'static Group {
    &DATA[id as usize % GROUPS]
}

pub(crate) fn count(group: u64, counter: Counter) {
    metric_group(group).counters[counter as usize].fetch_add(1, Relaxed);
}

fn bucket(ns: u64) -> usize {
    let power = ns.ilog2();
    if power < MIN_POWER {
        return 0;
    }
    if power > MAX_POWER {
        return BUCKETS - 1;
    }
    #[allow(clippy::cast_possible_truncation)] // The shifted value has at most four bits.
    let step = (ns >> (power - STEPS.ilog2())) as usize % STEPS;
    1 + (power - MIN_POWER) as usize * STEPS + step
}

pub(crate) fn record_duration(group: u64, metric: Metric, duration: Duration) {
    record(
        group,
        metric,
        u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX),
    );
}

fn record(group: u64, metric: Metric, ns: u64) {
    let index = if ns == 0 { 0 } else { bucket(ns) };
    metric_group(group).buckets[metric as usize][index].fetch_add(1, Relaxed);
}

#[derive(Debug, Serialize)]
pub struct LatencyDistribution {
    pub samples: u64,
    pub underflow: u64,
    pub overflow: u64,
    pub p50_ns: Option<u64>,
    pub p95_ns: Option<u64>,
    pub p99_ns: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct LatencySnapshot {
    pub distributions: std::collections::BTreeMap<&'static str, LatencyDistribution>,
    pub counters: std::collections::BTreeMap<&'static str, u64>,
}

fn bucket_upper(index: usize) -> u64 {
    if index == 0 {
        return (1 << MIN_POWER) - 1;
    }
    let power = MIN_POWER + u32::try_from((index - 1) / STEPS).unwrap();
    ((((index - 1) % STEPS + STEPS + 1) as u64) << (power - STEPS.ilog2())) - 1
}

/// Returns cumulative, approximate diagnostics. Samples in flight may appear on later reads.
/// Percentiles are bucket upper bounds. An empty series or a rank in overflow yields `None`.
#[must_use]
pub fn latency_snapshot() -> LatencySnapshot {
    LatencySnapshot {
        distributions: METRICS
            .into_iter()
            .map(|(metric, name)| {
                let buckets: [u64; BUCKETS] = std::array::from_fn(|i| {
                    DATA.iter()
                        .map(|group| group.buckets[metric as usize][i].load(Relaxed))
                        .sum()
                });
                let samples: u64 = buckets.iter().sum();
                let percentile = |percent: u128| {
                    if samples == 0 {
                        return None;
                    }
                    let rank = (u128::from(samples) * percent).div_ceil(100);
                    let mut cumulative = 0;
                    buckets[..BUCKETS - 1]
                        .iter()
                        .position(|n| {
                            cumulative += u128::from(*n);
                            cumulative >= rank
                        })
                        .map(bucket_upper)
                };
                (
                    name,
                    LatencyDistribution {
                        samples,
                        underflow: buckets[0],
                        overflow: buckets[BUCKETS - 1],
                        p50_ns: percentile(50),
                        p95_ns: percentile(95),
                        p99_ns: percentile(99),
                    },
                )
            })
            .collect(),
        counters: COUNTERS
            .iter()
            .map(|&(counter, name)| {
                (
                    name,
                    DATA.iter()
                        .map(|group| group.counters[counter as usize].load(Relaxed))
                        .sum(),
                )
            })
            .collect(),
    }
}

pub(crate) struct RoundSamples {
    group: u64,
    wake: Option<Instant>,
    places: Cell<(Option<Instant>, Option<Instant>)>,
    freshness: Cell<Option<Freshness>>,
}

#[derive(Clone, Copy)]
pub(crate) struct Freshness {
    pub receipt: [Option<u64>; 2],
    pub source: [Option<u64>; 2],
    pub rejected: bool,
}

tokio::task_local! {
    pub(crate) static ROUND: RoundSamples;
}

pub(crate) fn place_started() {
    let _ = ROUND.try_with(|round| {
        let now = Instant::now();
        let (first, last) = round.places.get();
        round.places.set(match first {
            None => (Some(now), None),
            Some(_) => (first, Some(last.map_or(now, |last| last.max(now)))),
        });
    });
}

pub(crate) fn save_freshness(sample: Freshness) {
    let _ = ROUND.try_with(|round| round.freshness.set(Some(sample)));
}

impl RoundSamples {
    pub(crate) const fn new(group: u64, wake: Option<Instant>) -> Self {
        Self {
            group,
            wake,
            places: Cell::new((None, None)),
            freshness: Cell::new(None),
        }
    }

    pub(crate) fn finish(&self) {
        let group = self.group;
        let (first, last) = self.places.take();
        match (self.wake, first) {
            (Some(wake), Some(first)) => {
                count(group, Counter::FirstPlaceEligible);
                record_duration(group, Metric::WakeToFirstPlace, first.duration_since(wake));
                if let Some(last) = last {
                    count(group, Counter::LastPlaceEligible);
                    record_duration(group, Metric::WakeToLastPlace, last.duration_since(wake));
                }
            }
            (Some(_), None) => count(group, Counter::WakeNoSubmit),
            (None, None) => count(group, Counter::StartupNoSubmit),
            (None, Some(_)) => {}
        }
        if let Some(freshness) = self.freshness.take() {
            count(group, Counter::FreshnessChecks);
            if freshness.rejected {
                count(group, Counter::FreshnessRejected);
            }
            if freshness.receipt.contains(&None) || freshness.source.contains(&None) {
                count(group, Counter::FreshnessClockAnomalies);
            }
            for (ages, metrics) in [
                (
                    freshness.receipt,
                    [
                        Metric::LongReceiptAge,
                        Metric::ShortReceiptAge,
                        Metric::OlderReceiptAge,
                    ],
                ),
                (
                    freshness.source,
                    [
                        Metric::LongSourceAge,
                        Metric::ShortSourceAge,
                        Metric::OlderSourceAge,
                    ],
                ),
            ] {
                let [long, short] = ages;
                let older = long.zip(short).map(|(long, short)| long.max(short));
                for (metric, age) in metrics.into_iter().zip([long, short, older]) {
                    if let Some(age) = age {
                        record(group, metric, age);
                    }
                }
            }
        }
    }
}

// Eligibility survives a dropped evaluation once the corresponding submit actually started.
impl Drop for RoundSamples {
    fn drop(&mut self) {
        let (first, last) = self.places.get();
        if self.wake.is_some() && first.is_some() {
            count(self.group, Counter::FirstPlaceEligible);
            if last.is_some() {
                count(self.group, Counter::LastPlaceEligible);
            }
        }
        if self.freshness.get().is_some() {
            count(self.group, Counter::FreshnessChecks);
        }
    }
}
