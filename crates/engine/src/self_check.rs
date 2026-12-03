//! Owns the exchange self-check worker, manual admission and UTC schedule.
//! Probes run sequentially with a shared request delay. Shutdown cancels reads and joins the
//! worker. Completed reports are persisted before publication. Trading paths own no runner state.

pub mod public;

use crate::{
    SubscriptionRegistry,
    anomaly_tracker::AnomalyTracker,
    core_events::{EventPublisher, EventSubject, Judgement},
    runtime_support::random_resource_id,
};
use arb_domain::{
    MarketType, Subscription, Venue,
    data_anomaly::DataParseError,
    self_check::{AnomalyCounts, Category, Check, Run, Settings, Status, Summary, Trigger, View},
};
use arb_ports::{
    account_repository::{AccountRepositoryPort, runtime_product_identity},
    self_check::{SelfCheckError, SelfCheckPort, SelfCheckStatePort},
};
use async_trait::async_trait;
use std::{
    collections::{HashMap, HashSet},
    future::{Future, pending},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use time::{OffsetDateTime, Time, format_description::well_known::Rfc3339};
use tokio::{
    sync::{Mutex, mpsc, watch},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

const REQUEST_SPACING: Duration = Duration::from_millis(250);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
struct Target<'a> {
    venue: Venue,
    market: MarketType,
    instrument: Option<&'a str>,
    category: Category,
    account: Option<&'a str>,
}

enum Outcome {
    Pass,
    Fail {
        kind: &'static str,
        field: Option<String>,
        message: &'static str,
    },
    Skip(&'static str),
}

impl Outcome {
    fn failure(kind: &'static str, message: &'static str) -> Self {
        Self::Fail {
            kind,
            field: None,
            message,
        }
    }

    fn parse(error: DataParseError) -> Self {
        Self::Fail {
            kind: error.kind.as_str(),
            field: Some(error.field.into()),
            message: "Exchange data validation failed",
        }
    }
}

#[derive(Default)]
struct Checks {
    results: Vec<Check>,
    shutdown: CancellationToken,
    next_request: Option<Instant>,
}

impl Checks {
    async fn probe(
        &mut self,
        target: Target<'_>,
        check: &'static str,
        future: impl Future<Output = Outcome>,
    ) {
        if let Some(next) = self.next_request {
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                () = tokio::time::sleep_until(next) => {}
            }
        }
        let started = Instant::now();
        let outcome = tokio::select! {
            biased;
            () = self.shutdown.cancelled() => return,
            result = tokio::time::timeout(REQUEST_TIMEOUT, future) => {
                result.unwrap_or_else(|_| Outcome::failure("timeout", "Exchange read timed out"))
            }
        };
        self.next_request = Some(Instant::now() + REQUEST_SPACING);
        self.record(target, check, outcome, started.elapsed());
    }

    fn push(&mut self, target: Target<'_>, check: &'static str, outcome: Outcome) {
        self.record(target, check, outcome, Duration::ZERO);
    }

    fn record(
        &mut self,
        target: Target<'_>,
        check: &'static str,
        outcome: Outcome,
        duration: Duration,
    ) {
        let (status, error_kind, field, message) = match outcome {
            Outcome::Pass => (Status::Pass, None, None, None),
            Outcome::Skip(message) => (Status::Skipped, None, None, Some(message)),
            Outcome::Fail {
                kind,
                field,
                message,
            } => (
                Status::Fail,
                Some(kind.into()),
                field.as_deref().and_then(safe_field),
                Some(message),
            ),
        };
        self.results.push(Check {
            category: target.category,
            venue: target.venue,
            market: target.market,
            account: target.account.map(str::to_owned),
            instrument: target.instrument.map(str::to_owned),
            check: check.into(),
            status,
            error_kind,
            field,
            message: message.map(|s| s.chars().take(200).collect()),
            duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        });
    }
}

fn safe_field(field: &str) -> Option<String> {
    (!field.is_empty()
        && field.len() <= 64
        && field
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-')))
    .then(|| field.to_owned())
}

pub struct Dependencies {
    pub state: Arc<dyn SelfCheckStatePort>,
    pub public: public::PublicChecks,
    pub subscriptions: Arc<SubscriptionRegistry>,
    pub accounts: Arc<dyn AccountRepositoryPort>,
    pub anomalies: Arc<AnomalyTracker>,
    pub events: EventPublisher,
    pub version: String,
}

struct Service {
    settings: watch::Sender<Settings>,
    settings_write: Mutex<()>,
    trigger: mpsc::Sender<()>,
    running: AtomicBool,
    state: Arc<dyn SelfCheckStatePort>,
}

impl Service {
    fn claim(&self) -> Result<(), SelfCheckError> {
        self.running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| SelfCheckError::Busy)
    }
}

#[async_trait]
impl SelfCheckPort for Service {
    async fn view(&self) -> Result<View, SelfCheckError> {
        let history = self
            .state
            .self_check_history()
            .await
            .map_err(|_| SelfCheckError::Unavailable)?;
        Ok(View {
            settings: self.settings.borrow().clone(),
            latest: history.first().cloned(),
            history,
            running: self.running.load(Ordering::Acquire),
        })
    }

    async fn set_settings(&self, settings: Settings) -> Result<Settings, SelfCheckError> {
        if settings.hour_minute().is_none() {
            return Err(SelfCheckError::InvalidSettings);
        }
        let _write = self.settings_write.lock().await;
        self.state
            .save_self_check_settings(settings.clone())
            .await
            .map_err(|_| SelfCheckError::Unavailable)?;
        self.settings.send_if_modified(|current| {
            if *current == settings {
                return false;
            }
            *current = settings.clone();
            true
        });
        Ok(settings)
    }

    fn run_now(&self) -> Result<(), SelfCheckError> {
        self.claim()?;
        if self.trigger.try_send(()).is_err() {
            self.running.store(false, Ordering::Release);
            return Err(SelfCheckError::Unavailable);
        }
        Ok(())
    }
}

/// Load control settings before exposing the service, then start its sole worker.
///
/// # Errors
/// Returns an error if settings cannot be read or are corrupt.
pub async fn start(
    deps: Dependencies,
    shutdown: CancellationToken,
) -> anyhow::Result<(Arc<dyn SelfCheckPort>, JoinHandle<()>)> {
    let settings = deps.state.self_check_settings().await?;
    anyhow::ensure!(
        settings.hour_minute().is_some(),
        "invalid persisted self-check schedule"
    );
    let (settings, settings_rx) = watch::channel(settings);
    let (trigger, trigger_rx) = mpsc::channel(1);
    let service = Arc::new(Service {
        settings,
        settings_write: Mutex::default(),
        trigger,
        running: AtomicBool::new(false),
        state: deps.state.clone(),
    });
    let task = tokio::spawn(worker(
        deps,
        service.clone(),
        settings_rx,
        trigger_rx,
        shutdown,
    ));
    Ok((service, task))
}

fn next_schedule(
    settings: &Settings,
    now: OffsetDateTime,
    last: Option<time::Date>,
) -> Option<OffsetDateTime> {
    let (hour, minute) = settings.hour_minute()?;
    let time = Time::from_hms(hour, minute, 0).ok()?;
    if !settings.enabled {
        return None;
    }
    let date = now.date();
    let today = date.with_time(time).assume_utc();
    if today <= now || last.is_some_and(|previous| date <= previous) {
        let base = last.map_or(date, |previous| date.max(previous));
        Some(base.next_day()?.with_time(time).assume_utc())
    } else {
        Some(today)
    }
}

async fn wait_schedule(due: Option<OffsetDateTime>) {
    let Some(due) = due else {
        return pending().await;
    };
    // Recheck wall time periodically so NTP adjustments do not shift the UTC schedule.
    loop {
        let Ok(delay) = Duration::try_from(due - OffsetDateTime::now_utc()) else {
            return;
        };
        if delay.is_zero() {
            return;
        }
        tokio::time::sleep(delay.min(Duration::from_secs(60))).await;
    }
}

async fn worker(
    deps: Dependencies,
    service: Arc<Service>,
    mut settings: watch::Receiver<Settings>,
    mut manual: mpsc::Receiver<()>,
    shutdown: CancellationToken,
) {
    let mut last_scheduled = None;
    let mut due = next_schedule(
        &settings.borrow_and_update(),
        OffsetDateTime::now_utc(),
        last_scheduled,
    );
    let mut baseline = Vec::new();
    loop {
        let trigger = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            changed = settings.changed() => {
                if changed.is_err() { break; }
                due = next_schedule(&settings.borrow_and_update(), OffsetDateTime::now_utc(), last_scheduled);
                continue;
            }
            request = manual.recv() => {
                if request.is_none() { break; }
                Trigger::Manual
            }
            () = wait_schedule(due) => {
                if service.claim().is_err() {
                    tokio::task::yield_now().await;
                    continue;
                }
                last_scheduled = due.map(OffsetDateTime::date);
                due = next_schedule(&settings.borrow(), OffsetDateTime::now_utc(), last_scheduled);
                Trigger::Schedule
            }
        };

        let result = execute(&deps, trigger, &baseline, &shutdown).await;
        if shutdown.is_cancelled() {
            break;
        }
        if let Ok((run, counts)) = result {
            let mut venues_failed: Vec<_> = run
                .checks
                .iter()
                .filter(|check| check.status == Status::Fail)
                .map(|check| check.venue)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            venues_failed.sort_by_key(|venue| venue.as_str());
            let event = Judgement::SelfCheckCompleted {
                run_id: run.id.clone(),
                failed_checks: run.summary.fail,
                venues_failed,
            };
            if deps.state.save_self_check_run(run).await.is_ok() {
                baseline = counts;
                deps.events.publish(EventSubject::SelfCheck, event);
            } else {
                tracing::warn!("self-check report storage failed");
            }
        } else {
            tracing::warn!("self-check could not initialize run");
        }
        service.running.store(false, Ordering::Release);
    }
    service.running.store(false, Ordering::Release);
}

async fn execute(
    deps: &Dependencies,
    trigger: Trigger,
    baseline: &[AnomalyCounts],
    shutdown: &CancellationToken,
) -> anyhow::Result<(Run, Vec<AnomalyCounts>)> {
    let id = random_resource_id()?;
    let started_at = OffsetDateTime::now_utc().format(&Rfc3339)?;
    let mut routes: HashMap<(Venue, MarketType), Vec<Subscription>> = HashMap::new();
    for product in deps.public.catalog_products() {
        routes.entry(product).or_default();
    }
    for account in deps
        .accounts
        .list()
        .await
        .into_iter()
        .filter(|account| !account.disabled)
    {
        for market in account.enabled_markets {
            routes
                .entry(runtime_product_identity(account.venue, market))
                .or_default();
        }
    }
    for sub in deps.subscriptions.self_check_subscriptions().await {
        routes
            .entry((sub.venue, sub.market_type))
            .or_default()
            .push(sub);
    }
    let mut routes: Vec<_> = routes.into_iter().collect();
    routes.sort_by_key(|((venue, market), _)| (venue.as_str(), market.as_str()));
    let mut checks = Checks {
        shutdown: shutdown.clone(),
        ..Checks::default()
    };
    for ((venue, market), subscriptions) in routes {
        anyhow::ensure!(!shutdown.is_cancelled(), "self-check stopped");
        deps.public
            .check(
                &mut checks,
                venue,
                market,
                subscriptions,
                deps.subscriptions.as_ref(),
            )
            .await;
    }
    let counts: Vec<_> = deps
        .anomalies
        .counts()
        .into_iter()
        .map(|entry| AnomalyCounts {
            venue: entry.venue,
            market: entry.market,
            dropped: entry.counts.dropped,
            halted: entry.counts.halted,
            degraded: entry.counts.degraded,
        })
        .collect();
    let data_anomalies = anomaly_delta(&counts, baseline);
    let mut summary = Summary::default();
    for check in &checks.results {
        match check.status {
            Status::Pass => summary.pass += 1,
            Status::Fail => {
                summary.fail += 1;
                if check.check == public::CATALOG_SPECS {
                    match check.error_kind.as_deref() {
                        Some("halted") => summary.instruments_halted += 1,
                        Some("missing" | "unparseable" | "implausible" | "mismatch") => {
                            summary.specs_rejected += 1;
                        }
                        _ => {}
                    }
                }
            }
            Status::Skipped => summary.skipped += 1,
        }
    }
    let finished_at = OffsetDateTime::now_utc().format(&Rfc3339)?;
    Ok((
        Run {
            id,
            trigger,
            started_at,
            finished_at,
            version: deps.version.clone(),
            summary,
            checks: checks.results,
            data_anomalies,
        },
        counts,
    ))
}

fn anomaly_delta(counts: &[AnomalyCounts], baseline: &[AnomalyCounts]) -> Vec<AnomalyCounts> {
    counts
        .iter()
        .cloned()
        .map(|mut count| {
            if let Some(last) = baseline
                .iter()
                .find(|last| (last.venue, last.market) == (count.venue, count.market))
            {
                count.dropped = count.dropped.saturating_sub(last.dropped);
                count.halted = count.halted.saturating_sub(last.halted);
                count.degraded = count.degraded.saturating_sub(last.degraded);
            }
            count
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_rolls_to_the_next_utc_day_and_honors_disable() {
        let mut settings = Settings::default();
        let before = OffsetDateTime::parse("2026-12-03T03:59:00Z", &Rfc3339).unwrap();
        let today = OffsetDateTime::parse("2026-12-03T04:00:00Z", &Rfc3339).unwrap();
        let tomorrow = OffsetDateTime::parse("2026-12-04T04:00:00Z", &Rfc3339).unwrap();
        assert_eq!(next_schedule(&settings, before, None), Some(today));
        assert_eq!(next_schedule(&settings, today, None), Some(tomorrow));
        assert_eq!(
            next_schedule(&settings, before, Some(today.date())),
            Some(tomorrow)
        );
        settings.enabled = false;
        assert_eq!(next_schedule(&settings, before, None), None);
    }

    #[test]
    fn counters_report_the_delta_since_the_previous_run() {
        let previous = AnomalyCounts {
            venue: Venue::Kraken,
            market: MarketType::Futures,
            dropped: 2,
            halted: 5,
            degraded: 1,
        };
        let current = AnomalyCounts {
            dropped: 5,
            halted: 5,
            degraded: 3,
            ..previous
        };
        let delta = anomaly_delta(std::slice::from_ref(&current), &[previous]);
        assert_eq!(
            delta[0],
            AnomalyCounts {
                dropped: 3,
                halted: 0,
                degraded: 2,
                ..current
            }
        );
    }

    #[test]
    fn unsafe_and_oversized_fields_are_removed() {
        assert_eq!(
            safe_field("positions.size").as_deref(),
            Some("positions.size")
        );
        assert!(safe_field("https://exchange.invalid/?signed=value").is_none());
        assert!(safe_field(&"a".repeat(65)).is_none());
    }
}
