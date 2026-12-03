//! 共享静态 Venue 工厂注册表。按运行期产品身份查找构造器，供各装配入口调用。
//! 注册表不管理运行实例、账户发现重试或交易执行。

use arb_domain::{MarketType, Venue};
use arb_ports::venue_module::{ProductModule, VenueModule};

// Preserve startup ordering: Binance's larger catalog goes last.
pub static VENUE_MODULES: &[&dyn VenueModule] = &[
    &adapter_okx::MODULE,
    &adapter_bybit::MODULE,
    &adapter_bitget::MODULE,
    &adapter_gate::MODULE,
    &adapter_gate::CROSS_EX_MODULE,
    &adapter_hyperliquid::MODULE,
    &adapter_kraken::MODULE,
    &adapter_aster::MODULE,
    &adapter_binance::MODULE,
];

#[must_use]
pub fn pair_catalog_adapters() -> Vec<std::sync::Arc<dyn arb_ports::PairCatalogPort>> {
    VENUE_MODULES
        .iter()
        .map(|module| module.pair_catalog())
        .collect()
}

#[must_use]
pub fn venue_module(venue: Venue) -> Option<&'static dyn VenueModule> {
    VENUE_MODULES
        .iter()
        .copied()
        .find(|module| module.venue() == venue)
}

#[must_use]
pub fn product_module(venue: Venue, market: MarketType) -> Option<&'static dyn ProductModule> {
    venue_module(venue)?
        .products()
        .iter()
        .copied()
        .find(|product| product.venue() == venue && product.market_type() == market)
}

/// Reads closed native minutes independently of live adapter tasks.
///
/// # Errors
/// Propagates source failures and returns an error if the source times out.
pub async fn read_minute_candles(
    adapter: &dyn arb_ports::MarketDataAdapter,
    request: &arb_domain::Subscription,
    from: i64,
    to: i64,
) -> anyhow::Result<Vec<arb_domain::KlinePoint>> {
    bounded_history(adapter.fetch_minute_candles(request, from, to)).await
}

/// Reads rates for a resolved native market independently of live adapter tasks.
///
/// # Errors
/// Propagates source failures and returns an error if the source times out.
pub async fn read_rate_history(
    adapter: &dyn arb_ports::MarketDataAdapter,
    request: &arb_domain::Subscription,
    kind: arb_ports::RateHistoryKind,
    from: i64,
    to: i64,
) -> anyhow::Result<Vec<arb_domain::HistoricalRatePoint>> {
    bounded_history(adapter.fetch_rate_history(request, kind, from, to)).await
}

async fn bounded_history<T>(
    read: impl Future<Output = Result<T, Box<dyn std::error::Error + Send + Sync>>>,
) -> anyhow::Result<T> {
    use anyhow::Context;
    tokio::time::timeout(std::time::Duration::from_secs(30), read)
        .await
        .context("public history timed out")?
        .map_err(|error| {
            let error = match error.downcast::<arb_ports::MinuteCandlesUnsupported>() {
                Ok(error) => return anyhow::Error::new(*error),
                Err(error) => error,
            };
            match error.downcast::<arb_ports::RateHistoryUnsupported>() {
                Ok(error) => anyhow::Error::new(*error),
                Err(error) => anyhow::Error::from_boxed(error),
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn history_preserves_typed_capability_errors() {
        let candles = bounded_history(std::future::ready(Err::<(), _>(Box::new(
            arb_ports::MinuteCandlesUnsupported,
        ) as _)))
        .await
        .unwrap_err();
        assert!(candles.is::<arb_ports::MinuteCandlesUnsupported>());

        let rates = bounded_history(std::future::ready(Err::<(), _>(Box::new(
            arb_ports::RateHistoryUnsupported(arb_ports::RateHistoryKind::SettledFunding),
        ) as _)))
        .await
        .unwrap_err();
        assert!(rates.is::<arb_ports::RateHistoryUnsupported>());
    }

    #[tokio::test(start_paused = true)]
    async fn public_history_timeout_is_bounded() {
        let start = tokio::time::Instant::now();
        let error = bounded_history(std::future::pending::<Result<(), _>>())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "public history timed out");
        assert_eq!(start.elapsed(), std::time::Duration::from_secs(30));
    }
}
