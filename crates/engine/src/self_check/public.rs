//! Runs read-only public market checks away from the realtime market path.
//!
//! Public checks deliberately use the existing one-shot market query port and the already
//! committed [`crate::TickStore`] snapshot. They do not start subscriptions, write a Store, or
//! participate in strategy evaluation. The runner owns pacing and timeouts through [`Checks`].

use super::{Checks, Outcome, Target};
use crate::{MarketSnapshot, TickStore, runtime_support::unix_timestamp_ns};
use arb_domain::{
    InstrumentMetadata, MarketChannel, MarketType, PairCatalogEntry, Subscription, TickType, Venue,
    data_anomaly::{DataParseError, validate_instrument},
    market_pair_id,
    self_check::Category,
};
use arb_history_service::HistoryService;
use arb_ports::{
    ControlMarketQuery, PairCatalogError, PairCatalogPort, RateHistoryKind, RateHistoryUnsupported,
};
use rust_decimal::Decimal;
use std::{collections::HashMap, sync::Arc};

pub(super) const CATALOG_SPECS: &str = "catalog_specs";

const HISTORY_WINDOW_NS: i64 = 86_400_000_000_000;
const FUNDING_FRESHNESS_NS: i64 = 15 * 60 * 1_000_000_000;

/// Public checks for one application installation.
///
/// The query port owns adapter construction and cancellation. The tick store is read only: this
/// object never changes active subscriptions or any realtime market state.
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

    /// Checks a grouped `(venue, market)` product. Empty subscriptions represent an account-only
    /// route; those routes still get a capability result while instrument checks are explicit
    /// skips rather than an accidental request with an empty instrument.
    pub(super) async fn check(
        &self,
        checks: &mut Checks,
        venue: Venue,
        market: MarketType,
        subscriptions: Vec<Subscription>,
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

        // A configured route can have both a BBO and a trade subscription for the same native
        // instrument. Probe that instrument once, retaining whether BBO is actually subscribed.
        let mut instruments = HashMap::<String, (Subscription, bool, bool)>::new();
        for subscription in subscriptions {
            let is_bbo = subscription.channel == MarketChannel::BestBidAsk;
            instruments
                .entry(subscription.instrument.clone())
                .and_modify(|(_, has_bbo, _)| *has_bbo |= is_bbo)
                .or_insert((subscription, is_bbo, true));
        }
        let mut added = 0;
        for subscription in catalog_subscriptions {
            if instruments.contains_key(&subscription.instrument) {
                continue;
            }
            instruments.insert(
                subscription.instrument.clone(),
                (subscription, false, false),
            );
            added += 1;
            if added == 3 {
                break;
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

        let mut instruments: Vec<_> = instruments.into_values().collect();
        instruments.sort_by(|left, right| left.0.instrument.cmp(&right.0.instrument));
        for (subscription, has_bbo, subscribed) in instruments {
            let target = Target {
                instrument: Some(subscription.instrument.as_str()),
                ..route_target
            };
            self.check_instrument(checks, target, &subscription, has_bbo, subscribed)
                .await;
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
    ) -> Vec<Subscription> {
        let mut entries = Vec::new();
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
                if let Some(found) = found_entries {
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

        entries.sort_by(|left, right| left.instrument.cmp(&right.instrument));
        entries.dedup_by(|left, right| left.instrument == right.instrument);
        entries
            .into_iter()
            .map(|entry| Subscription {
                venue,
                market_type: market,
                instrument: entry.instrument,
                channel: MarketChannel::BestBidAsk,
            })
            .collect()
    }

    async fn check_instrument(
        &self,
        checks: &mut Checks,
        target: Target<'_>,
        subscription: &Subscription,
        has_bbo: bool,
        subscribed: bool,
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

        let pair_id = market_pair_id(target.venue, target.market, &subscription.instrument);
        let bbo = if has_bbo {
            let snapshot = self.ticks.market_snapshot(pair_id).await;
            bbo_outcome(snapshot.as_ref(), unix_timestamp_ns().unwrap_or_default())
        } else if subscribed {
            Outcome::Skip("Best bid/ask channel is not subscribed")
        } else {
            Outcome::Skip("Instrument is not subscribed")
        };
        checks.push(target, "ws_bbo", bbo);

        let realtime = if !supports_funding(subscription.market_type) {
            checks.push(
                target,
                "funding_realtime",
                Outcome::Skip("Product has no funding rate"),
            );
            None
        } else if subscribed {
            let funding = self.ticks.latest(pair_id, TickType::FundingRateNext).await;
            let now_ns = unix_timestamp_ns().unwrap_or_default();
            match funding
                .map(|quote| fresh_funding_rate(quote, now_ns))
                .transpose()
            {
                Ok(Some(rate)) => {
                    checks.push(target, "funding_realtime", Outcome::Pass);
                    Some(rate)
                }
                Ok(None) => {
                    checks.push(
                        target,
                        "funding_realtime",
                        Outcome::failure("missing", "Realtime funding quote is unavailable"),
                    );
                    None
                }
                Err(outcome) => {
                    checks.push(target, "funding_realtime", outcome);
                    None
                }
            }
        } else {
            checks.push(
                target,
                "funding_realtime",
                Outcome::Skip("Instrument is not subscribed"),
            );
            None
        };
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

fn bbo_outcome(snapshot: Option<&MarketSnapshot>, now_ns: i64) -> Outcome {
    let Some(snapshot) = snapshot else {
        return Outcome::failure("missing", "Realtime BBO is unavailable");
    };
    let fields = [
        (TickType::BidPrice, "bid_price"),
        (TickType::BidSize, "bid_size"),
        (TickType::AskPrice, "ask_price"),
        (TickType::AskSize, "ask_size"),
    ];
    let mut values = [Decimal::ZERO; 4];
    let mut frame_version = None;
    for (index, (kind, field)) in fields.into_iter().enumerate() {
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
    let [bid, bid_size, ask, ask_size] = values;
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
    let Some(realtime) = realtime.filter(|value| !value.is_zero() && !history.is_zero()) else {
        return Outcome::Skip("Funding values are zero or unavailable");
    };
    let smaller = realtime.abs().min(history.abs());
    let larger = realtime.abs().max(history.abs());
    // Overflow here means the threshold exceeds any representable rate.
    if smaller
        .checked_mul(Decimal::TEN)
        .is_some_and(|threshold| larger > threshold)
    {
        Outcome::Fail {
            kind: "unit",
            field: Some("funding_rate".into()),
            message: "Realtime and historical funding units differ",
        }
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
    fn funding_unit_comparison_is_inclusive_and_uses_magnitude() {
        let realtime = Some(Decimal::new(-1, 4));
        assert!(matches!(
            funding_units(realtime, Decimal::new(1, 3)),
            Outcome::Pass
        ));
        assert!(matches!(
            funding_units(realtime, Decimal::new(1, 5)),
            Outcome::Pass
        ));
        assert!(matches!(
            funding_units(realtime, Decimal::new(1, 2)),
            Outcome::Fail { kind: "unit", .. }
        ));
        assert!(matches!(
            funding_units(realtime, Decimal::ZERO),
            Outcome::Skip(_)
        ));
    }
}
