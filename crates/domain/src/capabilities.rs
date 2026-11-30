//! `arbitern` 产品级静态交易能力及其 Venue/MarketType 映射。
//!
//! 输入是受支持的交易场所与市场类型，输出开仓准备、reduce-only、最小名义金额及合约双向要求等静态能力标志；
//! 凭据权限、账户实时健康、交易规则抓取和执行策略不属于本模块。

use crate::{InstrumentKind, InstrumentMetadata, MarketType, Venue};

/// Static business capabilities of one `arbitern` 0.0.80 market product.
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

/// Returns the exact static capability surface of `arbitern` 0.0.80's 20 logical market products.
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
