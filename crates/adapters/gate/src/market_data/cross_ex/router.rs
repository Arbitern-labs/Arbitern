//! 在进程内把 Gate `CrossEx` 目录与上游交易所行情身份建立可重建的路由表。
//! 输入版本一致的目录和归一化 `MarketFrame`，输出 `CrossEx` 目标映射、原生订阅身份及
//! Futures/Spot 扫描集合。
//! 本模块不访问网络、不写 Engine 存储，也不拥有行情 WebSocket 或订单/账户状态。

use arb_domain::{
    MarketChannel, MarketFrame, MarketType, PairCatalogEntry, PairId, Subscription, TickType,
    Venue, market_pair_id,
};
use arb_ports::DerivedMarketRouter;
use std::{
    collections::{HashMap, HashSet},
    sync::RwLock,
};
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum CrossExBusiness {
    Future,
    Spot,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct CrossExParts<'a> {
    pub(crate) exchange: &'a str,
    pub(crate) business: CrossExBusiness,
    pub(crate) base: &'a str,
    pub(crate) quote: &'a str,
}

pub(crate) fn parse_cross_ex_symbol(symbol: &str) -> Option<CrossExParts<'_>> {
    let mut parts = symbol.split('_');
    let exchange = parts.next()?;
    let business = match parts.next()? {
        "FUTURE" => CrossExBusiness::Future,
        "SPOT" => CrossExBusiness::Spot,
        _ => return None,
    };
    let base = parts.next().filter(|value| !value.is_empty())?;
    let quote = parts.next().filter(|value| !value.is_empty())?;
    (parts.next().is_none()).then_some(CrossExParts {
        exchange,
        business,
        base,
        quote,
    })
}

#[derive(Debug, Clone, Copy)]
struct RouteTarget {
    pair_id: PairId,
    business: CrossExBusiness,
}

#[derive(Default)]
struct RouteState {
    routes: HashMap<PairId, Vec<RouteTarget>>,
    native_subscriptions: HashMap<PairId, Subscription>,
}

/// `arbitern`'s process-local `CrossEx` upstream ticker router.
///
/// Apps feeds it version-consistent public catalogs and raw normalized frames. The router has no
/// dependency on Engine storage; it only translates identities declared by Gate's `CrossEx` rules.
pub struct CrossExRouteTable {
    state: RwLock<RouteState>,
    futures_scan_tx: watch::Sender<HashSet<String>>,
    spot_scan_tx: watch::Sender<HashSet<String>>,
}

impl CrossExRouteTable {
    #[must_use]
    pub fn new() -> Self {
        let (futures_scan_tx, _) = watch::channel(HashSet::new());
        let (spot_scan_tx, _) = watch::channel(HashSet::new());
        Self {
            state: RwLock::new(RouteState::default()),
            futures_scan_tx,
            spot_scan_tx,
        }
    }

    #[must_use]
    pub fn scan_receiver(&self, market_type: MarketType) -> watch::Receiver<HashSet<String>> {
        match market_type {
            MarketType::Futures => self.futures_scan_tx.subscribe(),
            MarketType::Spot => self.spot_scan_tx.subscribe(),
            _ => {
                let (_tx, rx) = watch::channel(HashSet::new());
                rx
            }
        }
    }

    /// Rebuilds routes atomically and returns `CrossEx` entries whose group can be proven from the
    /// selected `arbitern` upstream pair. Callers may seed these rows back into their catalog store.
    pub fn reconcile(&self, entries: &[PairCatalogEntry]) -> Vec<PairCatalogEntry> {
        let upstream = entries
            .iter()
            .filter(|entry| entry.venue != Venue::GateCrossEx)
            .map(|entry| {
                (
                    (entry.venue, entry.market_type, entry.instrument.clone()),
                    entry,
                )
            })
            .collect::<HashMap<_, _>>();
        let hyper = entries
            .iter()
            .filter(|entry| {
                entry.venue == Venue::Hyperliquid && entry.market_type == MarketType::Futures
            })
            .collect::<Vec<_>>();
        let mut routes = HashMap::<PairId, Vec<RouteTarget>>::new();
        let mut native_subscriptions = HashMap::<PairId, Subscription>::new();
        let mut futures_scan = HashSet::new();
        let mut spot_scan = HashSet::new();
        let mut corrected = Vec::new();

        for cross_ex in entries
            .iter()
            .filter(|entry| entry.venue == Venue::GateCrossEx)
        {
            let Some(parts) = parse_cross_ex_symbol(&cross_ex.instrument) else {
                scan_set(cross_ex.market_type, &mut futures_scan, &mut spot_scan)
                    .insert(cross_ex.instrument.clone());
                continue;
            };
            let selected = upstream_key(&parts)
                .and_then(|key| upstream.get(&key).copied())
                .or_else(|| hyper_upstream(&parts, &hyper));
            let Some(selected) = selected else {
                scan_set(cross_ex.market_type, &mut futures_scan, &mut spot_scan)
                    .insert(cross_ex.instrument.clone());
                continue;
            };
            routes
                .entry(selected.pair_id())
                .or_default()
                .push(RouteTarget {
                    pair_id: cross_ex.pair_id(),
                    business: parts.business,
                });
            native_subscriptions.insert(
                cross_ex.pair_id(),
                Subscription {
                    venue: selected.venue,
                    market_type: selected.market_type,
                    instrument: selected.instrument.clone(),
                    channel: MarketChannel::BestBidAsk,
                },
            );
            if cross_ex.group != selected.group {
                let mut entry = cross_ex.clone();
                entry.group = selected.group.clone();
                corrected.push(entry);
            }
        }

        if let Ok(mut state) = self.state.write() {
            state.routes = routes;
            state.native_subscriptions = native_subscriptions;
        }
        self.futures_scan_tx.send_replace(futures_scan);
        self.spot_scan_tx.send_replace(spot_scan);
        corrected
    }

    #[must_use]
    pub fn route(&self, frame: MarketFrame) -> Vec<MarketFrame> {
        let Ok(state) = self.state.read() else {
            return Vec::new();
        };
        state
            .routes
            .get(&frame.pair_id)
            .into_iter()
            .flatten()
            .filter_map(|target| {
                frame
                    .filter_values(|kind| routed_tick(target.business, kind))
                    .map(|frame| frame.with_pair_id(target.pair_id))
            })
            .collect()
    }

    /// Returns the currently reconciled native subscription for a `CrossEx` pair.
    ///
    /// The route is deliberately resolved from the atomically rebuilt catalog mapping rather than
    /// re-parsing the symbol here. The caller's channel is retained because quote history does not
    /// depend on it, while the native adapter still receives a complete subscription value.
    #[must_use]
    pub fn native_subscription(&self, subscription: &Subscription) -> Option<Subscription> {
        if subscription.venue != Venue::GateCrossEx
            || !matches!(
                subscription.market_type,
                MarketType::Futures | MarketType::Spot
            )
        {
            return None;
        }
        let pair_id = market_pair_id(
            subscription.venue,
            subscription.market_type,
            &subscription.instrument,
        );
        let Ok(state) = self.state.read() else {
            return None;
        };
        let mut native = state.native_subscriptions.get(&pair_id)?.clone();
        native.channel = subscription.channel;
        Some(native)
    }
}

impl DerivedMarketRouter for CrossExRouteTable {
    fn reconcile(&self, entries: &[PairCatalogEntry]) -> Vec<PairCatalogEntry> {
        Self::reconcile(self, entries)
    }

    fn route(&self, frame: MarketFrame) -> Vec<MarketFrame> {
        Self::route(self, frame)
    }
}

impl Default for CrossExRouteTable {
    fn default() -> Self {
        Self::new()
    }
}

fn scan_set<'a>(
    market_type: MarketType,
    futures: &'a mut HashSet<String>,
    spot: &'a mut HashSet<String>,
) -> &'a mut HashSet<String> {
    if market_type == MarketType::Futures {
        futures
    } else {
        spot
    }
}

fn routed_tick(business: CrossExBusiness, kind: TickType) -> bool {
    match business {
        CrossExBusiness::Future => matches!(
            kind,
            TickType::LastPrice
                | TickType::BaseVolume
                | TickType::QuoteVolume
                | TickType::FundingRateNext
                | TickType::SettleTimeNext
        ),
        CrossExBusiness::Spot => matches!(
            kind,
            TickType::LastPrice | TickType::BaseVolume | TickType::QuoteVolume
        ),
    }
}

fn upstream_key(parts: &CrossExParts<'_>) -> Option<(Venue, MarketType, String)> {
    let future = parts.business == CrossExBusiness::Future;
    let key = match parts.exchange {
        "BINANCE" => (
            Venue::Binance,
            if future {
                MarketType::UsdmFutures
            } else {
                MarketType::Spot
            },
            format!("{}{}", parts.base, parts.quote),
        ),
        "BYBIT" => (
            Venue::Bybit,
            if future {
                MarketType::Futures
            } else {
                MarketType::Spot
            },
            if future && parts.quote == "USDC" {
                format!("{}PERP", parts.base)
            } else {
                format!("{}{}", parts.base, parts.quote)
            },
        ),
        "OKX" if !future || parts.quote == "USDT" => (
            Venue::Okx,
            if future {
                MarketType::Swap
            } else {
                MarketType::Spot
            },
            if future {
                format!("{}-{}-SWAP", parts.base, parts.quote)
            } else {
                format!("{}-{}", parts.base, parts.quote)
            },
        ),
        "GATE" => (
            Venue::Gate,
            if future {
                MarketType::Futures
            } else {
                MarketType::Spot
            },
            format!("{}_{}", parts.base, parts.quote),
        ),
        "KRAKEN" if future => (
            Venue::Kraken,
            MarketType::Futures,
            format!(
                "PF_{}{}",
                if parts.base == "BTC" {
                    "XBT"
                } else {
                    parts.base
                },
                parts.quote
            ),
        ),
        "HYPERLIQUID" if future => return None,
        _ => return None,
    };
    Some(key)
}

fn hyper_upstream<'a>(
    parts: &CrossExParts<'_>,
    hyper: &[&'a PairCatalogEntry],
) -> Option<&'a PairCatalogEntry> {
    if parts.exchange != "HYPERLIQUID" || parts.business != CrossExBusiness::Future {
        return None;
    }
    if let Some(default) = hyper.iter().find(|entry| entry.instrument == parts.base) {
        return Some(*default);
    }
    let mut matches = hyper.iter().filter(|entry| {
        entry
            .instrument
            .split_once(':')
            .is_some_and(|(_, base)| base == parts.base)
    });
    let first = matches.next().copied()?;
    matches.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{TickType, market_pair_id};
    use rust_decimal::Decimal;

    fn pair(
        venue: Venue,
        market_type: MarketType,
        instrument: &str,
        base: &str,
        quote: &str,
    ) -> PairCatalogEntry {
        PairCatalogEntry::new(venue, market_type, instrument, base, quote)
    }

    #[test]
    fn parses_only_exact_four_part_symbols() {
        let parts = parse_cross_ex_symbol("BINANCE_FUTURE_BTC_USDT").unwrap();
        assert_eq!(parts.exchange, "BINANCE");
        assert_eq!(parts.business, CrossExBusiness::Future);
        assert!(parse_cross_ex_symbol("BINANCE_FUTURE_BTC_USDT_EXTRA").is_none());
    }

    #[test]
    fn routes_only_arbitern_non_bbo_ticks_and_rekeys_atomically() {
        let router = CrossExRouteTable::new();
        let upstream = pair(
            Venue::Binance,
            MarketType::UsdmFutures,
            "BTCUSDT",
            "BTC",
            "USDT",
        );
        let cross_ex = pair(
            Venue::GateCrossEx,
            MarketType::Futures,
            "BINANCE_FUTURE_BTC_USDT",
            "BTC",
            "USDT",
        );
        assert!(
            router
                .reconcile(&[upstream.clone(), cross_ex.clone()])
                .is_empty()
        );
        let native = router
            .native_subscription(&Subscription {
                venue: Venue::GateCrossEx,
                market_type: MarketType::Futures,
                instrument: "BINANCE_FUTURE_BTC_USDT".into(),
                channel: MarketChannel::Trades,
            })
            .unwrap();
        assert_eq!(native.venue, Venue::Binance);
        assert_eq!(native.market_type, MarketType::UsdmFutures);
        assert_eq!(native.instrument, "BTCUSDT");
        assert_eq!(native.channel, MarketChannel::Trades);
        let frame = MarketFrame::new(
            upstream.pair_id(),
            Some(7),
            11,
            2,
            [
                (TickType::LastPrice, Decimal::ONE),
                (TickType::BidPrice, Decimal::ONE),
                (TickType::BaseVolume, Decimal::TEN),
            ],
        )
        .unwrap();
        let projected = router.route(frame);
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].pair_id, cross_ex.pair_id());
        assert_eq!(projected[0].source_sequence(), Some(7));
        let kinds = projected[0]
            .values()
            .iter()
            .map(|value| value.kind)
            .collect::<HashSet<_>>();
        assert_eq!(
            kinds,
            HashSet::from([TickType::LastPrice, TickType::BaseVolume])
        );
    }

    #[test]
    fn sends_unresolved_symbols_to_the_matching_scan_plane() {
        let router = CrossExRouteTable::new();
        let unresolved = pair(
            Venue::GateCrossEx,
            MarketType::Spot,
            "DERIBIT_SPOT_BTC_USDT",
            "BTC",
            "USDT",
        );
        let mut scan = router.scan_receiver(MarketType::Spot);
        router.reconcile(&[unresolved]);
        assert!(scan.borrow_and_update().contains("DERIBIT_SPOT_BTC_USDT"));
    }

    #[test]
    fn arbitern_native_route_mappings_are_stable() {
        let parts = parse_cross_ex_symbol("KRAKEN_FUTURE_BTC_USDT").unwrap();
        assert_eq!(
            upstream_key(&parts),
            Some((Venue::Kraken, MarketType::Futures, "PF_XBTUSDT".into()))
        );
        assert_eq!(
            market_pair_id(Venue::GateCrossEx, MarketType::Futures, "x"),
            pair(Venue::GateCrossEx, MarketType::Futures, "x", "x", "y").pair_id()
        );
    }

    #[test]
    fn does_not_resolve_an_unmatched_cross_ex_subscription() {
        let router = CrossExRouteTable::new();
        let cross_ex = pair(
            Venue::GateCrossEx,
            MarketType::Futures,
            "BINANCE_FUTURE_ETH_USDT",
            "ETH",
            "USDT",
        );
        router.reconcile(&[cross_ex]);
        assert!(
            router
                .native_subscription(&Subscription {
                    venue: Venue::GateCrossEx,
                    market_type: MarketType::Futures,
                    instrument: "BINANCE_FUTURE_ETH_USDT".into(),
                    channel: MarketChannel::BestBidAsk,
                })
                .is_none()
        );
    }
}
