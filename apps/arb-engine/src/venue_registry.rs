//! 应用的静态 Venue 工厂注册表。按运行期产品身份查找构造器，供各装配入口调用。
//! 注册表不管理运行实例、账户发现重试或交易执行。

use arb_domain::{MarketType, Venue};
use arb_ports::venue_module::{ProductModule, VenueModule};

static VENUE_MODULES: &[&dyn VenueModule] = &[&adapter_aster::MODULE];

pub(crate) fn venue_module(venue: Venue) -> Option<&'static dyn VenueModule> {
    VENUE_MODULES
        .iter()
        .copied()
        .find(|module| module.venue() == venue)
}

pub(crate) fn product_module(
    venue: Venue,
    market: MarketType,
) -> Option<&'static dyn ProductModule> {
    VENUE_MODULES
        .iter()
        .flat_map(|module| module.products())
        .copied()
        .find(|product| product.venue() == venue && product.market_type() == market)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        account_store::runtime_product_identity, account_verifier::SUPPORTED_ACCOUNT_ROUTES,
        architecture_contract::PIPELINES,
    };
    use std::collections::HashSet;

    #[test]
    fn registered_market_data_matches_pipeline_specs() {
        let mut identities = HashSet::new();
        for module in VENUE_MODULES {
            for product in module.products() {
                let route = (product.venue(), product.market_type());
                assert!(identities.insert(route), "duplicate product {route:?}");
                if product.capabilities().market_data {
                    assert!(
                        PIPELINES.iter().any(|spec| {
                            (spec.venue, spec.market_type) == route
                                && spec.runtime_name == product.runtime_name()
                        }),
                        "missing spec for {route:?}"
                    );
                }
            }
        }
        for spec in &PIPELINES {
            if venue_module(spec.venue).is_some() {
                let product = product_module(spec.venue, spec.market_type).unwrap();
                assert!(product.capabilities().market_data);
            }
        }
    }

    #[test]
    fn registered_public_account_routes_have_private_factories() {
        for route in SUPPORTED_ACCOUNT_ROUTES {
            let (venue, market) = runtime_product_identity(route.venue, route.market_type);
            if venue_module(route.venue).is_some() || venue_module(venue).is_some() {
                let capabilities = product_module(venue, market).unwrap().capabilities();
                assert!(capabilities.account && capabilities.execution);
            }
        }
    }
}
