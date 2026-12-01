//! 静态交易能力与执行策略。
//!
//! 能力查询接受受支持的产品；执行策略接受原始 Venue/MarketType，返回供 Engine 和 Apps 消费的规则。
//! 凭据权限、账户实时健康、规则抓取与执行流程由调用层负责。

use crate::{InstrumentKind, InstrumentMetadata, MarketType, PairMarketKind, Venue};
use rust_decimal::Decimal;
use std::time::Duration;

/// Execution rules shared by every raw market of a venue.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy)]
pub struct VenueExecutionPolicy {
    pub slow_book_freshness: bool,
    pub reads_liquidation_distance: bool,
    pub single_leg_pretrade_balance: bool,
    pub min_opening_notional_floor: Decimal,
    pub close_may_reverse_contract_position: bool,
    pub fee_assets_as_quote: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub enum RateBucket {
    Spot,
    Futures,
    Stock,
}

#[derive(Debug, Clone, Copy)]
pub struct RateLimitPolicy {
    pub bucket: RateBucket,
    pub max_in_window: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct CashBuyMultiplier {
    pub short_role: Option<Decimal>,
    pub other_roles: Option<Decimal>,
}

/// Execution rules keyed by raw venue and market, including protocol aliases.
#[derive(Debug, Clone, Copy)]
pub struct ProductExecutionPolicy {
    pub retain_zero_fill_terminal: bool,
    pub rate_limit: RateLimitPolicy,
    pub order_check_delay: Duration,
    pub cash_buy_quote_multiplier: CashBuyMultiplier,
    pub unknown_submit_stops_instead_of_retry: bool,
}

#[must_use]
pub const fn venue_execution_policy(venue: Venue) -> VenueExecutionPolicy {
    let hyperliquid = matches!(venue, Venue::Hyperliquid);
    VenueExecutionPolicy {
        slow_book_freshness: hyperliquid,
        reads_liquidation_distance: !hyperliquid,
        single_leg_pretrade_balance: matches!(venue, Venue::Gate | Venue::Bitget),
        min_opening_notional_floor: if hyperliquid {
            Decimal::from_parts(13, 0, 0, false, 0)
        } else {
            Decimal::ZERO
        },
        close_may_reverse_contract_position: hyperliquid,
        fee_assets_as_quote: if matches!(venue, Venue::Gate) {
            &["POINT", "GT"]
        } else {
            &[]
        },
    }
}

#[must_use]
pub const fn product_execution_policy(venue: Venue, market: MarketType) -> ProductExecutionPolicy {
    let stock = matches!((venue, market), (Venue::Binance, MarketType::Stock));
    let bucket = if stock {
        RateBucket::Stock
    } else if matches!(venue, Venue::GateCrossEx)
        || matches!(
            PairMarketKind::from_market_type(market),
            PairMarketKind::Spot
        )
    {
        RateBucket::Spot
    } else {
        RateBucket::Futures
    };
    let other_roles = match (venue, market) {
        (Venue::Gate | Venue::GateCrossEx | Venue::Bitget, _) => {
            Some(Decimal::from_parts(10016, 0, 0, false, 4))
        }
        (Venue::Binance, MarketType::Stock) => Some(Decimal::from_parts(1002, 0, 0, false, 3)),
        _ => None,
    };
    ProductExecutionPolicy {
        retain_zero_fill_terminal: matches!((venue, market), (Venue::Binance, MarketType::Spot)),
        rate_limit: RateLimitPolicy {
            bucket,
            max_in_window: if stock { 2 } else { 10 },
        },
        order_check_delay: if matches!(market, MarketType::CrossExSpot | MarketType::CrossExFutures)
        {
            Duration::from_millis(600)
        } else {
            Duration::from_millis(4800)
        },
        cash_buy_quote_multiplier: CashBuyMultiplier {
            short_role: if matches!(venue, Venue::Gate | Venue::GateCrossEx) {
                Some(Decimal::from_parts(9998, 0, 0, false, 4))
            } else {
                other_roles
            },
            other_roles,
        },
        unknown_submit_stops_instead_of_retry: stock,
    }
}

/// Static business capabilities of one supported market product.
///
/// These flags describe the logical market registered by `arbitern`, not a credential's current
/// permissions. Credential discovery and runtime health remain account-adapter concerns.
/// Opening/reduction flags follow the reference; hedge mode is the current operator-selected
/// policy except where the native instrument kind requires one-way execution.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct MarketCapabilities {
    pub requires_hedge_mode: bool,
    pub open_long: bool,
    pub close_long: bool,
    pub open_short: bool,
    pub close_short: bool,
    pub reduce_exempt_min_notional: bool,
}

const FUTURES: MarketCapabilities = MarketCapabilities {
    requires_hedge_mode: true,
    open_long: true,
    close_long: true,
    open_short: true,
    close_short: true,
    reduce_exempt_min_notional: false,
};

const REDUCE_EXEMPT_FUTURES: MarketCapabilities = MarketCapabilities {
    reduce_exempt_min_notional: true,
    ..FUTURES
};

const SPOT: MarketCapabilities = MarketCapabilities {
    requires_hedge_mode: false,
    open_long: true,
    close_long: true,
    open_short: false,
    close_short: false,
    reduce_exempt_min_notional: false,
};

/// Returns the static capabilities of the 20 logical market products.
///
/// `GateCrossEx + Futures/Spot` is accepted only as this repository's physical-protocol alias for
/// `arbitern`'s canonical `Gate + CrossExFutures/CrossExSpot` products.
#[must_use]
pub const fn arbitern_market_capabilities(
    venue: Venue,
    market_type: MarketType,
) -> Option<MarketCapabilities> {
    match (venue, market_type) {
        (Venue::Binance, MarketType::UsdmFutures)
        | (Venue::Aster | Venue::Bybit | Venue::Bitget | Venue::Gate, MarketType::Futures)
        | (Venue::Okx, MarketType::Swap) => Some(REDUCE_EXEMPT_FUTURES),
        (Venue::Binance, MarketType::Spot | MarketType::Stock)
        | (Venue::Gate, MarketType::Spot | MarketType::Stock | MarketType::CrossExSpot)
        | (
            Venue::Okx
            | Venue::Bybit
            | Venue::Bitget
            | Venue::GateCrossEx
            | Venue::Hyperliquid
            | Venue::Aster
            | Venue::Kraken,
            MarketType::Spot,
        ) => Some(SPOT),
        (Venue::Gate, MarketType::CrossExFutures) | (Venue::GateCrossEx, MarketType::Futures) => {
            Some(FUTURES)
        }
        (Venue::Hyperliquid | Venue::Kraken, MarketType::Futures) => Some(MarketCapabilities {
            requires_hedge_mode: false,
            ..FUTURES
        }),
        _ => None,
    }
}

/// Returns product capabilities after applying the native instrument distinction.
///
/// Bybit exposes dated linear contracts through the same `Futures` market type as perpetuals,
/// but those contracts use one-way `positionIdx=0` orders and therefore do not require hedge
/// mode. All other capability flags remain those of the registered market product.
#[must_use]
pub const fn arbitern_market_capabilities_for_kind(
    venue: Venue,
    market_type: MarketType,
    instrument_kind: InstrumentKind,
) -> Option<MarketCapabilities> {
    let Some(capabilities) = arbitern_market_capabilities(venue, market_type) else {
        return None;
    };
    if matches!(
        (venue, market_type, instrument_kind),
        (Venue::Bybit, MarketType::Futures, InstrumentKind::Delivery)
    ) {
        Some(MarketCapabilities {
            requires_hedge_mode: false,
            ..capabilities
        })
    } else {
        Some(capabilities)
    }
}

/// Returns product capabilities for a metadata-identified instrument.
#[must_use]
pub const fn arbitern_market_capabilities_for_instrument(
    metadata: &InstrumentMetadata,
) -> Option<MarketCapabilities> {
    arbitern_market_capabilities_for_kind(
        metadata.venue,
        metadata.market_type,
        metadata.instrument_kind,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate as arb_domain;

    const VENUES: [Venue; 9] = [
        Venue::Binance,
        Venue::Okx,
        Venue::Bybit,
        Venue::Bitget,
        Venue::Gate,
        Venue::GateCrossEx,
        Venue::Hyperliquid,
        Venue::Aster,
        Venue::Kraken,
    ];
    const MARKETS: [MarketType; 10] = [
        MarketType::Spot,
        MarketType::CrossMargin,
        MarketType::Swap,
        MarketType::UsdmFutures,
        MarketType::CoinmFutures,
        MarketType::Futures,
        MarketType::Stock,
        MarketType::CrossExFutures,
        MarketType::CrossExSpot,
        MarketType::Options,
    ];
    const CARD_ORDER_CHECK_DELAY: Duration = Duration::from_millis(4800);

    #[derive(Clone, Copy)]
    enum HedgingLegRole {
        Long,
        Short,
    }

    // The old call-site decisions, with order and metadata fields passed as arguments.
    fn retains_zero_fill_terminal(
        venue: arb_domain::Venue,
        market: MarketType,
        filled: Decimal,
    ) -> bool {
        venue == arb_domain::Venue::Binance && market == MarketType::Spot && filled <= Decimal::ZERO
    }

    fn rate_key(leg: &crate::HedgingLeg) -> ((Venue, MarketType), usize) {
        let stock = leg.venue == Venue::Binance && leg.market_type == MarketType::Stock;
        let market = if stock {
            MarketType::Stock
        } else if leg.venue == Venue::GateCrossEx
            || PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot
        {
            MarketType::Spot
        } else {
            MarketType::Futures
        };
        ((leg.venue, market), if stock { 2 } else { 10 })
    }

    const fn card_order_check_delay(market: MarketType) -> Duration {
        if matches!(market, MarketType::CrossExSpot | MarketType::CrossExFutures) {
            Duration::from_millis(600)
        } else {
            CARD_ORDER_CHECK_DELAY
        }
    }

    fn cash_buy_multiplier(
        venue: Venue,
        market: MarketType,
        role: HedgingLegRole,
    ) -> Option<Decimal> {
        match (venue, market, role) {
            (
                arb_domain::Venue::Gate | arb_domain::Venue::GateCrossEx,
                _,
                HedgingLegRole::Short,
            ) => Some(Decimal::new(9998, 4)),
            (
                arb_domain::Venue::Gate
                | arb_domain::Venue::GateCrossEx
                | arb_domain::Venue::Bitget,
                _,
                _,
            ) => Some(Decimal::new(10016, 4)),
            (arb_domain::Venue::Binance, arb_domain::MarketType::Stock, _) => {
                Some(Decimal::new(1002, 3))
            }
            _ => None,
        }
    }

    fn fee_asset_as_quote(venue: Venue, asset: &str) -> bool {
        venue == arb_domain::Venue::Gate && matches!(asset, "POINT" | "GT")
    }

    fn slow_book_freshness(venues: [Venue; 2]) -> bool {
        venues.contains(&Venue::Hyperliquid)
    }

    fn reads_liquidation_distance(venue: Venue) -> bool {
        venue != Venue::Hyperliquid
    }

    fn unknown_submit_stops_instead_of_retry(venue: Venue, market: MarketType) -> bool {
        venue == Venue::Binance && market == MarketType::Stock
    }

    fn single_leg_pretrade_balance(venue: Venue) -> bool {
        matches!(venue, Venue::Gate | Venue::Bitget)
    }

    fn min_opening_notional_floor(venues: [Venue; 2]) -> Decimal {
        if venues.contains(&Venue::Hyperliquid) {
            Decimal::from(13)
        } else {
            Decimal::ZERO
        }
    }

    fn close_may_reverse_contract_position(venue: Venue, market: MarketType) -> bool {
        venue == Venue::Hyperliquid
            && PairMarketKind::from_market_type(market) == PairMarketKind::Contract
    }

    #[test]
    fn venue_execution_policies_match_legacy_decisions() {
        for venue in VENUES {
            let policy = venue_execution_policy(venue);
            for asset in ["POINT", "GT", "point", "gt", "USDT"] {
                assert_eq!(
                    policy.fee_assets_as_quote.contains(&asset),
                    fee_asset_as_quote(venue, asset)
                );
            }
            assert_eq!(
                policy.reads_liquidation_distance,
                reads_liquidation_distance(venue)
            );
            assert_eq!(
                policy.single_leg_pretrade_balance,
                single_leg_pretrade_balance(venue)
            );
            for other in VENUES {
                let other_policy = venue_execution_policy(other);
                assert_eq!(
                    policy.slow_book_freshness || other_policy.slow_book_freshness,
                    slow_book_freshness([venue, other])
                );
                let floor = policy
                    .min_opening_notional_floor
                    .max(other_policy.min_opening_notional_floor);
                let expected = min_opening_notional_floor([venue, other]);
                assert_eq!(floor, expected);
                assert_eq!(floor.to_string(), expected.to_string());
            }
            for market in MARKETS {
                assert_eq!(
                    policy.close_may_reverse_contract_position
                        && PairMarketKind::from_market_type(market) == PairMarketKind::Contract,
                    close_may_reverse_contract_position(venue, market),
                );
            }
        }
    }

    #[test]
    fn product_execution_policies_match_legacy_decisions_for_raw_markets() {
        for venue in VENUES {
            for market in MARKETS {
                let policy = product_execution_policy(venue, market);
                for filled in [-Decimal::ONE, Decimal::ZERO, Decimal::ONE] {
                    assert_eq!(
                        policy.retain_zero_fill_terminal && filled <= Decimal::ZERO,
                        retains_zero_fill_terminal(venue, market, filled)
                    );
                }
                let leg = crate::HedgingLeg {
                    venue,
                    market_type: market,
                    instrument: String::new(),
                    account_id: String::new(),
                };
                let bucket = match policy.rate_limit.bucket {
                    RateBucket::Spot => MarketType::Spot,
                    RateBucket::Futures => MarketType::Futures,
                    RateBucket::Stock => MarketType::Stock,
                };
                assert_eq!(
                    ((venue, bucket), policy.rate_limit.max_in_window),
                    rate_key(&leg)
                );
                assert_eq!(policy.order_check_delay, card_order_check_delay(market));
                assert_eq!(
                    policy.unknown_submit_stops_instead_of_retry,
                    unknown_submit_stops_instead_of_retry(venue, market)
                );
                for (role, multiplier) in [
                    (
                        HedgingLegRole::Short,
                        policy.cash_buy_quote_multiplier.short_role,
                    ),
                    (
                        HedgingLegRole::Long,
                        policy.cash_buy_quote_multiplier.other_roles,
                    ),
                ] {
                    let expected = cash_buy_multiplier(venue, market, role);
                    assert_eq!(multiplier, expected);
                    assert_eq!(
                        multiplier.map(|n| n.to_string()),
                        expected.map(|n| n.to_string())
                    );
                }
            }
        }
    }

    #[test]
    fn arbitern_product_matrix_has_twenty_canonical_markets() {
        let canonical = [
            (Venue::Binance, MarketType::UsdmFutures),
            (Venue::Binance, MarketType::Spot),
            (Venue::Binance, MarketType::Stock),
            (Venue::Okx, MarketType::Swap),
            (Venue::Okx, MarketType::Spot),
            (Venue::Bybit, MarketType::Futures),
            (Venue::Bybit, MarketType::Spot),
            (Venue::Bitget, MarketType::Futures),
            (Venue::Bitget, MarketType::Spot),
            (Venue::Gate, MarketType::Futures),
            (Venue::Gate, MarketType::Spot),
            (Venue::Gate, MarketType::Stock),
            (Venue::Gate, MarketType::CrossExFutures),
            (Venue::Gate, MarketType::CrossExSpot),
            (Venue::Hyperliquid, MarketType::Futures),
            (Venue::Hyperliquid, MarketType::Spot),
            (Venue::Aster, MarketType::Futures),
            (Venue::Aster, MarketType::Spot),
            (Venue::Kraken, MarketType::Futures),
            (Venue::Kraken, MarketType::Spot),
        ];
        assert_eq!(canonical.len(), 20);
        assert!(canonical.into_iter().all(|(venue, market_type)| {
            arbitern_market_capabilities(venue, market_type).is_some()
        }));
    }

    #[test]
    fn arbitern_reduce_exempt_products_match_the_source_registry() {
        for (venue, market_type) in [
            (Venue::Binance, MarketType::UsdmFutures),
            (Venue::Aster, MarketType::Futures),
            (Venue::Okx, MarketType::Swap),
            (Venue::Bybit, MarketType::Futures),
            (Venue::Bitget, MarketType::Futures),
            (Venue::Gate, MarketType::Futures),
        ] {
            assert!(
                arbitern_market_capabilities(venue, market_type)
                    .unwrap()
                    .reduce_exempt_min_notional
            );
        }
        for (venue, market_type) in [
            (Venue::Gate, MarketType::CrossExFutures),
            (Venue::Hyperliquid, MarketType::Futures),
            (Venue::Kraken, MarketType::Futures),
        ] {
            assert!(
                !arbitern_market_capabilities(venue, market_type)
                    .unwrap()
                    .reduce_exempt_min_notional
            );
        }
    }

    #[test]
    fn spot_stock_and_cross_ex_spot_cannot_open_short() {
        for (venue, market_type) in [
            (Venue::Binance, MarketType::Spot),
            (Venue::Binance, MarketType::Stock),
            (Venue::Gate, MarketType::CrossExSpot),
            (Venue::Kraken, MarketType::Spot),
        ] {
            assert!(
                !arbitern_market_capabilities(venue, market_type)
                    .unwrap()
                    .open_short
            );
        }
    }

    #[test]
    fn bybit_delivery_futures_use_one_way_capability_without_changing_other_flags() {
        let perpetual = arbitern_market_capabilities(Venue::Bybit, MarketType::Futures).unwrap();
        let delivery = arbitern_market_capabilities_for_kind(
            Venue::Bybit,
            MarketType::Futures,
            InstrumentKind::Delivery,
        )
        .unwrap();
        assert!(!delivery.requires_hedge_mode);
        assert_eq!(delivery.open_long, perpetual.open_long);
        assert_eq!(delivery.close_short, perpetual.close_short);
        assert_eq!(
            delivery.reduce_exempt_min_notional,
            perpetual.reduce_exempt_min_notional
        );
    }
}
