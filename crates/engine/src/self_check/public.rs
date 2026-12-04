//! Runs read-only public market checks away from the realtime market path.
//!
//! Catalog samples briefly use the same BBO lease ownership as Core market streams.
//! Probes read committed snapshots and use the one-shot history routes.

use super::{Checks, Outcome, Target};
use crate::{MarketSnapshot, TickStore, runtime_support::unix_timestamp_ns};
use arb_domain::{
    InstrumentMetadata, MarketChannel, MarketStats, MarketType, PairCatalogEntry, Subscription,
    TickType, Venue,
    data_anomaly::{DataParseError, FUNDING_LIMIT, validate_instrument},
    market_pair_id,
    self_check::Category,
};
use arb_history_service::HistoryService;
use arb_ports::{
    ControlMarketQuery, PairCatalogError, PairCatalogPort, RateHistoryKind, RateHistoryUnsupported,
    SubscriptionCoordinator,
    market_routing::{MARKET_LEASE_TTL, next_market_lease_id, release_market_lease},
};
use rust_decimal::Decimal;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
    time::Duration,
};
use tokio::time::Instant;

pub(super) const CATALOG_SPECS: &str = "catalog_specs";

const CATALOG_SAMPLE_LIMIT: usize = 3;
// Require at least one thousand units of quote turnover over the published 24h window.
const MIN_SAMPLE_QUOTE_VOLUME: Decimal = Decimal::from_parts(1_000, 0, 0, false, 0);
const REALTIME_WAIT: Duration = Duration::from_secs(12);
const REALTIME_POLL: Duration = Duration::from_millis(200);
const HISTORY_WINDOW_NS: i64 = 86_400_000_000_000;
const FUNDING_FRESHNESS_NS: i64 = 15 * 60 * 1_000_000_000;

/// Public checks for one application installation.
///
/// The query port owns adapter construction and the subscription coordinator owns live admission.
pub struct PublicChecks {
    query: Arc<dyn ControlMarketQuery>,
    ticks: Arc<TickStore>,
    catalogs: Vec<Arc<dyn PairCatalogPort>>,
}

impl PublicChecks {
    #[must_use]
    pub fn new(
        query: Arc<dyn ControlMarketQuery>,
        ticks: Arc<TickStore>,
        catalogs: Vec<Arc<dyn PairCatalogPort>>,
    ) -> Self {
        Self {
            query,
            ticks,
            catalogs,
        }
    }

    /// Checks one product with its existing subscriptions and up to three catalog samples.
    pub(super) async fn check(
        &self,
        checks: &mut Checks,
        venue: Venue,
        market: MarketType,
        subscriptions: Vec<Subscription>,
        coordinator: &dyn SubscriptionCoordinator,
    ) {
        let route_target = Target {
            venue,
            market,
            instrument: None,
            category: Category::Public,
            account: None,
        };
        let catalog_subscriptions = self
            .catalog_samples(checks, route_target, venue, market)
            .await;

        let mut instruments = HashMap::<String, bool>::new();
        for subscription in subscriptions {
            let is_bbo = subscription.channel == MarketChannel::BestBidAsk;
            *instruments.entry(subscription.instrument).or_default() |= is_bbo;
        }
        let mut sampled = HashSet::new();
        for entry in catalog_subscriptions {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                instruments.entry(entry.instrument.clone())
            {
                slot.insert(false);
                sampled.insert(entry.instrument);
                if sampled.len() == CATALOG_SAMPLE_LIMIT {
                    break;
                }
            }
        }

        if instruments.is_empty() {
            for check in [
                CATALOG_SPECS,
                "rest_bbo",
                "ws_bbo",
                "funding_realtime",
                "funding_history",
                "funding_units",
                "minute_candle",
            ] {
                checks.push(
                    route_target,
                    check,
                    Outcome::Skip("No subscribed or catalog instrument"),
                );
            }
            return;
        }

        let mut instruments: Vec<_> = instruments.into_iter().collect();
        instruments.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        let mut bbo_checks = Vec::new();
        for batch in instruments.chunks(CATALOG_SAMPLE_LIMIT) {
            if checks.shutdown.is_cancelled() {
                break;
            }
            let realtime =
                Self::check_realtime(&self.ticks, checks, route_target, batch, coordinator).await;
            for ((instrument, _), (reading, elapsed)) in batch.iter().zip(realtime) {
                bbo_checks.push((instrument, reading, elapsed));
            }
        }

        let product_healthy = !checks.shutdown.is_cancelled()
            && bbo_checks
                .iter()
                .any(|(_, reading, _)| matches!(reading.bbo, Outcome::Pass));
        for (instrument, reading, elapsed) in bbo_checks {
            let target = Target {
                instrument: Some(instrument),
                ..route_target
            };
            let (bbo, funding) = reading.outcomes(sampled.contains(instrument), product_healthy);
            checks.record(target, "ws_bbo", bbo, elapsed);
            let (outcome, rate) = match funding {
                Ok(rate) => (Outcome::Pass, Some(rate)),
                Err(outcome) => (outcome, None),
            };
            checks.record(target, "funding_realtime", outcome, elapsed);
            if !checks.shutdown.is_cancelled() {
                let subscription = Subscription {
                    venue,
                    market_type: market,
                    instrument: instrument.to_owned(),
                    channel: MarketChannel::BestBidAsk,
                };
                self.check_instrument(checks, target, &subscription, rate)
                    .await;
            }
        }
    }

    /// Every `(venue, market)` product with a public catalog, so a fresh install with no accounts
    /// or subscriptions still checks all supported public endpoints.
    pub(super) fn catalog_products(&self) -> Vec<(Venue, MarketType)> {
        let mut products = Vec::new();
        for adapter in &self.catalogs {
            for scope in adapter.scopes() {
                for market in scope.market_types {
                    let product = (adapter.venue(), *market);
                    if !products.contains(&product) {
                        products.push(product);
                    }
                }
            }
        }
        products
    }

    async fn catalog_samples(
        &self,
        checks: &mut Checks,
        target: Target<'_>,
        venue: Venue,
        market: MarketType,
    ) -> Vec<PairCatalogEntry> {
        let mut entries = Vec::new();
        let mut stats = HashMap::new();
        let mut has_scope = false;
        for adapter in self
            .catalogs
            .iter()
            .filter(|adapter| adapter.venue() == venue)
        {
            for scope in adapter
                .scopes()
                .iter()
                .copied()
                .filter(|scope| scope.market_types.contains(&market))
            {
                has_scope = true;
                let mut found_entries: Option<Vec<PairCatalogEntry>> = None;
                checks
                    .probe(target, "catalog", async {
                        match adapter.fetch_catalog(scope).await {
                            Ok(mut found) => {
                                found.retain(|entry| {
                                    entry.venue == venue
                                        && entry.market_type == market
                                        && !entry.instrument.trim().is_empty()
                                });
                                let empty = found.is_empty();
                                found_entries = Some(found);
                                if empty {
                                    Outcome::failure(
                                        "missing",
                                        "Public catalog returned no instruments",
                                    )
                                } else {
                                    Outcome::Pass
                                }
                            }
                            Err(error) => catalog_error(&error),
                        }
                    })
                    .await;
                if let Some(found) = found_entries.filter(|entries| !entries.is_empty()) {
                    let instruments: Vec<_> =
                        found.iter().map(|entry| entry.instrument.clone()).collect();
                    checks
                        .probe(target, "catalog_liquidity", async {
                            match adapter.fetch_liquidity_stats(scope, &instruments).await {
                                Ok(rows) if rows.is_empty() => {
                                    Outcome::Skip("Catalog liquidity summaries are unavailable")
                                }
                                Ok(rows) => {
                                    stats.extend(
                                        rows.into_iter().map(|row| (row.instrument.clone(), row)),
                                    );
                                    Outcome::Pass
                                }
                                Err(error) => catalog_error(&error),
                            }
                        })
                        .await;
                    entries.extend(found);
                }
            }
        }
        if !has_scope {
            checks.push(
                target,
                "catalog",
                Outcome::Skip("Public catalog is unavailable"),
            );
        }

        rank_samples(&mut entries, &stats);
        entries.dedup_by(|left, right| left.instrument == right.instrument);
        entries
    }

    async fn check_realtime(
        ticks: &TickStore,
        checks: &mut Checks,
        route: Target<'_>,
        batch: &[(String, bool)],
        coordinator: &dyn SubscriptionCoordinator,
    ) -> Vec<(RealtimeReading, Duration)> {
        let lease_entries: Vec<_> = batch
            .iter()
            .filter(|(_, has_bbo)| !has_bbo)
            .map(|(instrument, _)| {
                PairCatalogEntry::unclassified(route.venue, route.market, instrument)
            })
            .collect();
        let started = Instant::now();
        let started_ns = unix_timestamp_ns().unwrap_or_default();
        let expires = started + MARKET_LEASE_TTL;
        let lease_id = next_market_lease_id();
        // Registry commits must finish even if shutdown or the observation deadline arrives.
        let leased = !lease_entries.is_empty()
            && coordinator
                .replace_bbo_lease(lease_id, &lease_entries)
                .await
                .is_ok();
        let funding_supported = supports_funding(route.market);
        let mut readings: Vec<_> = batch
            .iter()
            .map(|(_, owns_bbo)| {
                if *owns_bbo || leased {
                    RealtimeReading::pending(funding_supported)
                } else {
                    RealtimeReading::unavailable(funding_supported)
                }
            })
            .collect();

        let deadline = expires.min(Instant::now() + REALTIME_WAIT);
        loop {
            for ((instrument, _), reading) in batch.iter().zip(&mut readings) {
                if !reading.ready() {
                    let pair = market_pair_id(route.venue, route.market, instrument);
                    let snapshot = ticks.market_snapshot(pair).await;
                    reading.observe(
                        snapshot.as_ref(),
                        started_ns,
                        unix_timestamp_ns().unwrap_or_default(),
                    );
                }
            }
            if readings.iter().all(RealtimeReading::ready) {
                break;
            }
            tokio::select! {
                () = checks.shutdown.cancelled() => break,
                () = tokio::time::sleep_until(deadline) => break,
                () = tokio::time::sleep(REALTIME_POLL) => {}
            }
        }
        let elapsed = started.elapsed();
        if leased
            && let Err(error) = release_market_lease(coordinator, lease_id, &checks.shutdown).await
        {
            tracing::warn!(lease_id, %error, "self-check market lease release failed");
        }

        readings
            .into_iter()
            .map(|reading| (reading, elapsed))
            .collect()
    }

    async fn check_instrument(
        &self,
        checks: &mut Checks,
        target: Target<'_>,
        subscription: &Subscription,
        realtime: Option<Decimal>,
    ) {
        checks
            .probe(target, CATALOG_SPECS, async {
                match self.query.fetch_instrument_metadata(subscription).await {
                    Ok(metadata) => metadata_outcome(&metadata, target.venue, target.market),
                    Err(error) => query_error(&error, "Instrument metadata unavailable"),
                }
            })
            .await;

        checks.push(
            target,
            "rest_bbo",
            Outcome::Skip("No one-shot REST BBO port"),
        );

        self.check_funding_history(checks, target, subscription, realtime)
            .await;
        self.check_candle(
            checks,
            target,
            subscription,
            unix_timestamp_ns().unwrap_or_default(),
        )
        .await;
    }

    async fn check_funding_history(
        &self,
        checks: &mut Checks,
        target: Target<'_>,
        subscription: &Subscription,
        realtime: Option<Decimal>,
    ) {
        if !supports_funding(subscription.market_type) {
            for check in ["funding_history", "funding_units"] {
                checks.push(target, check, Outcome::Skip("Product has no funding rate"));
            }
            return;
        }
        let now_ns = unix_timestamp_ns().unwrap_or_default();
        let from_ns = now_ns.saturating_sub(HISTORY_WINDOW_NS);
        let mut latest = None;
        checks
            .probe(target, "funding_history", async {
                match self
                    .query
                    .fetch_rate_history(
                        subscription,
                        RateHistoryKind::SettledFunding,
                        from_ns,
                        now_ns,
                    )
                    .await
                {
                    Ok(points) => {
                        latest = points
                            .into_iter()
                            .filter(|point| point.time >= from_ns && point.time <= now_ns)
                            .max_by_key(|point| point.time)
                            .map(|point| point.value);
                        latest.map_or(
                            Outcome::failure("missing", "Funding history has no recent row"),
                            |_| Outcome::Pass,
                        )
                    }
                    Err(error) if error.is::<RateHistoryUnsupported>() => {
                        Outcome::Skip("Funding history is unsupported")
                    }
                    Err(error) => query_error(&error, "Funding history unavailable"),
                }
            })
            .await;
        let Some(history) = latest else {
            checks.push(
                target,
                "funding_units",
                Outcome::Skip("No comparable funding history row"),
            );
            return;
        };
        checks.push(target, "funding_units", funding_units(realtime, history));
    }

    async fn check_candle(
        &self,
        checks: &mut Checks,
        target: Target<'_>,
        subscription: &Subscription,
        now_ns: i64,
    ) {
        checks
            .probe(target, "minute_candle", async {
                match HistoryService::latest_closed_minute(
                    self.query.as_ref(),
                    subscription,
                    now_ns,
                )
                .await
                {
                    Ok(Some(_)) => Outcome::Pass,
                    Ok(None) => Outcome::failure("missing", "No valid recent minute candle"),
                    Err(error) if error.code == "minute_candles_unsupported" => {
                        Outcome::Skip("Minute candles are unsupported")
                    }
                    Err(_) => {
                        Outcome::failure("request_failed", "Minute candle history unavailable")
                    }
                }
            })
            .await;
    }
}

/// Products without volume summaries still get a deterministic connectivity probe.
fn rank_samples(entries: &mut Vec<PairCatalogEntry>, stats: &HashMap<String, MarketStats>) {
    let turnover = |entry: &PairCatalogEntry| {
        stats
            .get(&entry.instrument)
            .and_then(|row| row.quote_volume_24h)
    };
    let has_turnover = entries.iter().any(|entry| turnover(entry).is_some());
    entries.sort_by_cached_key(|entry| {
        let mut hash = DefaultHasher::new();
        entry.instrument.hash(&mut hash);
        let liquidity = stats.get(&entry.instrument).map_or((None, None), |row| {
            (
                row.quote_volume_24h.filter(|value| *value > Decimal::ZERO),
                row.open_interest_value
                    .filter(|value| *value > Decimal::ZERO),
            )
        });
        (Reverse(liquidity), hash.finish(), entry.instrument.clone())
    });
    if has_turnover {
        let active = entries
            .iter()
            .take_while(|entry| {
                turnover(entry).is_some_and(|value| value >= MIN_SAMPLE_QUOTE_VOLUME)
            })
            .count();
        // Keep one diagnostic probe if the whole product has insufficient activity.
        entries.truncate(active.max(1));
    }
}

struct RealtimeReading {
    bbo: Outcome,
    funding: Result<Decimal, Outcome>,
    funding_supported: bool,
    admitted: bool,
    saw_bbo_update: bool,
}

impl RealtimeReading {
    fn pending(funding_supported: bool) -> Self {
        Self {
            bbo: Outcome::failure("missing", "No realtime BBO update in window"),
            funding: Err(if funding_supported {
                Outcome::failure("missing", "Realtime funding quote is unavailable")
            } else {
                Outcome::Skip("Product has no funding rate")
            }),
            funding_supported,
            admitted: true,
            saw_bbo_update: false,
        }
    }

    fn unavailable(funding_supported: bool) -> Self {
        let mut reading = Self::pending(funding_supported);
        reading.bbo = Outcome::failure(
            "subscription_unavailable",
            "BBO lease could not be acquired",
        );
        if funding_supported {
            reading.funding = Err(Outcome::Skip("BBO lease could not be acquired"));
        }
        reading.admitted = false;
        reading
    }

    fn ready(&self) -> bool {
        !self.admitted
            || (matches!(self.bbo, Outcome::Pass)
                && (!self.funding_supported || self.funding.is_ok()))
    }

    fn outcomes(self, sampled: bool, product_healthy: bool) -> (Outcome, Result<Decimal, Outcome>) {
        let bbo = if self.admitted && sampled && product_healthy && !self.saw_bbo_update {
            Outcome::Skip("no market activity in window")
        } else {
            self.bbo
        };
        (bbo, self.funding)
    }

    fn observe(&mut self, snapshot: Option<&MarketSnapshot>, started_ns: i64, now_ns: i64) {
        if !matches!(self.bbo, Outcome::Pass)
            && let Some(snapshot) = snapshot
            && BBO_FIELDS.iter().any(|(kind, _)| {
                snapshot.latest(*kind).is_some_and(|value| {
                    value
                        .time_ns
                        .checked_add(value.timeliness_ns)
                        .is_some_and(|received| (started_ns..=now_ns).contains(&received))
                })
            })
        {
            self.saw_bbo_update = true;
            self.bbo = bbo_outcome(snapshot, now_ns);
        }
        if self.funding_supported
            && self.funding.is_err()
            && let Some(quote) =
                snapshot.and_then(|snapshot| snapshot.latest(TickType::FundingRateNext))
        {
            self.funding = fresh_funding_rate(quote, now_ns);
        }
    }
}

fn metadata_outcome(metadata: &InstrumentMetadata, venue: Venue, market: MarketType) -> Outcome {
    if metadata.venue != venue || metadata.market_type != market {
        return Outcome::failure("mismatch", "Instrument metadata identity mismatch");
    }
    if metadata.trading_status == arb_domain::InstrumentTradingStatus::Halted {
        return Outcome::Fail {
            kind: "halted",
            field: Some("status".into()),
            message: "Instrument is halted",
        };
    }
    if let Err(error) = validate_instrument(metadata) {
        return Outcome::parse(error);
    }
    Outcome::Pass
}

fn query_error(error: &anyhow::Error, message: &'static str) -> Outcome {
    error.downcast_ref::<DataParseError>().copied().map_or_else(
        || Outcome::failure("request_failed", message),
        Outcome::parse,
    )
}

fn catalog_error(error: &PairCatalogError) -> Outcome {
    match error {
        PairCatalogError::Transport(_) => {
            Outcome::failure("request_failed", "Public catalog unavailable")
        }
        PairCatalogError::Protocol(_) => {
            Outcome::failure("unparseable", "Public catalog could not be parsed")
        }
    }
}

const BBO_FIELDS: [(TickType, &str); 4] = [
    (TickType::BidSize, "bid_size"),
    (TickType::AskSize, "ask_size"),
    (TickType::BidPrice, "bid_price"),
    (TickType::AskPrice, "ask_price"),
];

fn bbo_outcome(snapshot: &MarketSnapshot, now_ns: i64) -> Outcome {
    let mut values = [Decimal::ZERO; 4];
    let mut frame_version = None;
    for (index, (kind, field)) in BBO_FIELDS.into_iter().enumerate() {
        let Some(value) = snapshot.latest(kind) else {
            return Outcome::Fail {
                kind: "missing",
                field: Some(field.into()),
                message: "Realtime BBO field is unavailable",
            };
        };
        if snapshot.fresh_latest(kind, now_ns).is_none() {
            return Outcome::Fail {
                kind: "stale",
                field: Some(field.into()),
                message: "Realtime BBO is stale",
            };
        }
        if *frame_version.get_or_insert(value.frame_version) != value.frame_version {
            return Outcome::failure(
                "implausible",
                "Realtime BBO fields are from different frames",
            );
        }
        values[index] = value.value.value();
    }
    let [bid_size, ask_size, bid, ask] = values;
    if bid <= Decimal::ZERO
        || bid_size <= Decimal::ZERO
        || ask <= Decimal::ZERO
        || ask_size <= Decimal::ZERO
    {
        return Outcome::failure("implausible", "Realtime BBO is not positive");
    }
    if bid > ask {
        return Outcome::Fail {
            kind: "implausible",
            field: Some("bid_ask".into()),
            message: "Realtime BBO is crossed",
        };
    }
    Outcome::Pass
}

fn fresh_funding_rate(value: crate::LatestTickValue, now_ns: i64) -> Result<Decimal, Outcome> {
    let received_at = value
        .time_ns
        .checked_add(value.timeliness_ns)
        .ok_or_else(|| Outcome::failure("implausible", "Realtime funding timestamp is invalid"))?;
    if received_at > now_ns || now_ns.saturating_sub(received_at) > FUNDING_FRESHNESS_NS {
        return Err(Outcome::failure("stale", "Realtime funding quote is stale"));
    }
    // The committed quote has already passed layer 1's normalized funding validation.
    Ok(value.value.value())
}

fn funding_units(realtime: Option<Decimal>, history: Decimal) -> Outcome {
    const COMPARISON_FLOOR: Decimal = Decimal::from_parts(1, 0, 0, false, 7);
    const SCALE_RATIO: Decimal = Decimal::from_parts(1_000, 0, 0, false, 0);

    let history = history.abs();
    let realtime = realtime.map(|rate| rate.abs());
    let outside_bound =
        history > FUNDING_LIMIT || realtime.is_some_and(|rate| rate > FUNDING_LIMIT);
    let different_scale = !outside_bound
        && realtime.is_some_and(|rate| {
            let smaller = rate.min(history);
            let larger = rate.max(history);
            smaller > COMPARISON_FLOOR && larger >= smaller * SCALE_RATIO
        });
    if outside_bound || different_scale {
        Outcome::Fail {
            kind: "unit",
            field: Some("funding_rate".into()),
            message: "Funding rate exceeds the plausibility bound or differs by at least 1000×",
        }
    } else if realtime.is_none_or(|rate| rate.is_zero()) || history.is_zero() {
        Outcome::Skip("Funding values are zero or unavailable")
    } else {
        Outcome::Pass
    }
}

const fn supports_funding(market: MarketType) -> bool {
    matches!(
        market,
        MarketType::Swap
            | MarketType::UsdmFutures
            | MarketType::Futures
            | MarketType::CrossExFutures
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_by_quote_turnover_then_open_interest() {
        let mut entries: Vec<_> = ["A", "B", "C", "D"]
            .into_iter()
            .map(|symbol| PairCatalogEntry::unclassified(Venue::Okx, MarketType::Swap, symbol))
            .collect();
        let stats = [("B", 999, 999), ("C", 1_000, 3), ("D", 1_000, 4)]
            .into_iter()
            .map(|(symbol, volume, oi)| {
                let stats = MarketStats {
                    instrument: symbol.into(),
                    quote_volume_24h: Some(Decimal::from(volume)),
                    open_interest_value: Some(Decimal::from(oi)),
                    ..MarketStats::default()
                };
                (symbol.into(), stats)
            })
            .collect();
        rank_samples(&mut entries, &stats);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.instrument.as_str())
                .collect::<Vec<_>>(),
            ["D", "C"]
        );
    }

    struct TestPipeline(Arc<TickStore>);

    #[async_trait::async_trait]
    impl arb_ports::MarketPipelineControl for TestPipeline {
        fn supports(&self, route: arb_ports::MarketRoute) -> bool {
            route == (Venue::Okx, MarketType::Swap)
        }

        async fn reconcile(
            &self,
            route: arb_ports::MarketRoute,
            desired: std::collections::HashSet<Subscription>,
        ) -> anyhow::Result<()> {
            if desired.iter().any(|sub| sub.instrument == "LIQUID") {
                let pair = market_pair_id(route.0, route.1, "LIQUID");
                let timestamp = unix_timestamp_ns()?;
                let frame = arb_domain::MarketFrame::new(
                    pair,
                    None,
                    timestamp,
                    0,
                    [
                        (TickType::BidPrice, Decimal::ONE),
                        (TickType::AskPrice, Decimal::from(2)),
                        (TickType::BidSize, Decimal::ONE),
                        (TickType::AskSize, Decimal::ONE),
                    ],
                )
                .unwrap();
                assert!(self.0.apply(frame).await.is_some());
                let funding = arb_domain::MarketFrame::new(
                    pair,
                    None,
                    timestamp,
                    0,
                    [(TickType::FundingRateNext, Decimal::new(1, 4))],
                )
                .unwrap();
                assert!(self.0.apply(funding).await.is_some());
            }
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn probes_leased_frames_and_preserves_other_owners_after_timeout() {
        let ticks = Arc::new(TickStore::new());
        let route = (Venue::Okx, MarketType::Swap);
        let registry = crate::SubscriptionRegistry::new(
            [route],
            Arc::new(TestPipeline(ticks.clone())),
            ticks.clone(),
            Arc::default(),
            Arc::default(),
        )
        .unwrap();
        let watched = PairCatalogEntry::unclassified(route.0, route.1, "WATCHED");
        registry.ensure_bbo(&watched).await.unwrap();
        let target = Target {
            venue: route.0,
            market: route.1,
            category: Category::Public,
            instrument: None,
            account: None,
        };
        let mut checks = Checks::default();
        let start = Instant::now();
        let readings = PublicChecks::check_realtime(
            &ticks,
            &mut checks,
            target,
            &[("LIQUID".into(), false), ("QUIET".into(), false)],
            &registry,
        )
        .await;
        assert_eq!(start.elapsed(), REALTIME_WAIT);
        let mut readings = readings.into_iter().map(|(reading, _)| reading);
        let (bbo, funding) = readings.next().unwrap().outcomes(true, false);
        assert!(matches!(bbo, Outcome::Pass));
        assert_eq!(funding.ok(), Some(Decimal::new(1, 4)));
        let (bbo, funding) = readings.next().unwrap().outcomes(true, true);
        assert!(matches!(bbo, Outcome::Skip("no market activity in window")));
        assert!(matches!(funding, Err(Outcome::Fail { .. })));
        let remaining = registry.self_check_subscriptions().await;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].instrument, watched.instrument);
    }

    #[tokio::test]
    async fn cached_bbo_does_not_prove_health_and_partial_updates_are_failures() {
        let ticks = TickStore::new();
        let pair = market_pair_id(Venue::Gate, MarketType::Stock, "AAPL");
        let partial_pair = market_pair_id(Venue::Gate, MarketType::Stock, "CRML");
        ticks.reset(HashSet::from([pair, partial_pair])).await;
        let values = BBO_FIELDS.map(|(kind, _)| (kind, Decimal::ONE));
        assert!(
            ticks
                .apply(arb_domain::MarketFrame::new(pair, None, 1, 0, values).unwrap())
                .await
                .is_some()
        );
        let mut reading = RealtimeReading::pending(false);
        reading.observe(ticks.market_snapshot(pair).await.as_ref(), 2, 3);
        assert!(!reading.saw_bbo_update);
        assert!(!reading.ready());

        let prices = [
            (TickType::BidPrice, Decimal::ONE),
            (TickType::AskPrice, Decimal::ONE),
        ];
        assert!(
            ticks
                .apply(arb_domain::MarketFrame::new(partial_pair, None, 2, 0, prices).unwrap())
                .await
                .is_some()
        );
        let partial = ticks.market_snapshot(partial_pair).await;
        reading.observe(partial.as_ref(), 2, 3);
        assert!(
            matches!(reading.outcomes(true, true).0, Outcome::Fail { field: Some(field), .. } if field == "bid_size")
        );
    }

    #[test]
    fn silence_requires_a_healthy_peer_and_an_admitted_sample() {
        for (reading, sampled, healthy) in [
            (RealtimeReading::pending(false), true, false),
            (RealtimeReading::pending(false), false, true),
            (RealtimeReading::unavailable(false), true, true),
        ] {
            assert!(matches!(
                reading.outcomes(sampled, healthy).0,
                Outcome::Fail { .. }
            ));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn frees_self_check_lease_when_shutdown_interrupts_observation() {
        let ticks = Arc::new(TickStore::new());
        let route = (Venue::Okx, MarketType::Swap);
        let registry = crate::SubscriptionRegistry::new(
            [route],
            Arc::new(TestPipeline(ticks.clone())),
            ticks.clone(),
            Arc::default(),
            Arc::default(),
        )
        .unwrap();
        let target = Target {
            venue: route.0,
            market: route.1,
            category: Category::Public,
            instrument: None,
            account: None,
        };
        let mut checks = Checks::default();
        let shutdown = checks.shutdown.clone();
        let batch = [("QUIET".into(), false)];
        let probe = PublicChecks::check_realtime(&ticks, &mut checks, target, &batch, &registry);
        let cancel = async {
            tokio::time::sleep(REALTIME_POLL).await;
            assert_eq!(registry.self_check_subscriptions().await.len(), 1);
            shutdown.cancel();
        };
        let start = Instant::now();
        tokio::join!(probe, cancel);
        assert_eq!(start.elapsed(), REALTIME_POLL);
        assert!(registry.self_check_subscriptions().await.is_empty());
    }

    #[test]
    fn funding_units_checks_scale_above_the_floor() {
        for (live, history) in [
            (Decimal::new(-1, 4), Decimal::new(1, 2)),
            (Decimal::new(1, 3), Decimal::new(1, 8)),
            (Decimal::new(1, 4), Decimal::new(1, 7)),
            (Decimal::new(-999, 6), Decimal::new(1, 6)),
        ] {
            assert!(matches!(funding_units(Some(live), history), Outcome::Pass));
        }
        for (live, history) in [
            (Decimal::new(-1, 3), Decimal::new(1, 6)),
            (Decimal::new(5, 7), Decimal::new(4, 2)),
        ] {
            assert!(matches!(
                funding_units(Some(live), history),
                Outcome::Fail { kind: "unit", .. }
            ));
        }
        assert!(matches!(
            funding_units(Some(Decimal::new(1, 4)), Decimal::ZERO),
            Outcome::Skip(_)
        ));
    }

    #[test]
    fn funding_units_checks_plausibility_even_without_a_comparable_rate() {
        let outside_bound = Decimal::new(-51, 3);
        for (live, history) in [
            (Some(outside_bound), Decimal::ZERO),
            (None, outside_bound),
            (Some(outside_bound), outside_bound),
        ] {
            assert!(matches!(
                funding_units(live, history),
                Outcome::Fail { kind: "unit", .. }
            ));
        }
        assert!(matches!(
            funding_units(Some(FUNDING_LIMIT), -FUNDING_LIMIT),
            Outcome::Pass
        ));
    }
}
