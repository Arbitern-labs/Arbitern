//! 稳定币汇率来源选择、订阅范围与每秒刷新任务。
//!
//! 输入是交易对目录与 `TickStore` 中已订阅的 `稳定币/USDT` 现货盘口，输出写入共享
//! `StableFxStore` 的汇率，以及 watched scope 需要追加的汇率来源交易对。任务随全局取消
//! 退出，由控制面运行时 join。降级规则在 Engine `StableFxStore`；本模块不下单、不读
//! SQLite，也不决定卡片能否开仓。

use crate::runtime_support::{unix_timestamp_ns, wait_or_cancel};
use arb_domain::{
    FX_BASE_QUOTE, HedgingLeg, MarketType, PairCatalogEntry, STABLE_QUOTES, Venue, is_stable_quote,
    market_pair,
};
use arb_engine_core::{
    FX_SOURCE_TTL_NS, MarketStore, PairCatalogStore, QuoteFx, StableFxStore, TickStore,
};
use rust_decimal::Decimal;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// 汇率来源只取这些交易所的普通现货盘口；同一稳定币多家取中位数。
const FX_SOURCE_VENUES: [Venue; 6] = [
    Venue::Binance,
    Venue::Okx,
    Venue::Bybit,
    Venue::Bitget,
    Venue::Gate,
    Venue::Kraken,
];

/// 目录中可作为 `quote` 兑 USDT 汇率来源的现货对；`true` 表示盘口是 USDT/quote，需要取倒数。
fn fx_sources<'a>(
    entries: &'a [PairCatalogEntry],
    quote: &'a str,
) -> impl Iterator<Item = (&'a PairCatalogEntry, bool)> + 'a {
    entries.iter().filter_map(move |entry| {
        if entry.market_type != MarketType::Spot || !FX_SOURCE_VENUES.contains(&entry.venue) {
            return None;
        }
        let (base, entry_quote) = (&entry.base_asset, &entry.quote_asset);
        if base.eq_ignore_ascii_case(quote) && entry_quote.eq_ignore_ascii_case(FX_BASE_QUOTE) {
            Some((entry, false))
        } else if base.eq_ignore_ascii_case(FX_BASE_QUOTE)
            && entry_quote.eq_ignore_ascii_case(quote)
        {
            Some((entry, true))
        } else {
            None
        }
    })
}

/// 已保存卡片的腿涉及两种以上稳定币时，返回需要追加订阅的汇率来源交易对。
pub(crate) fn fx_watch_entries(
    catalog: &[PairCatalogEntry],
    leg_entries: &[PairCatalogEntry],
) -> Vec<PairCatalogEntry> {
    let quotes = leg_entries
        .iter()
        .map(|entry| entry.quote_asset.to_ascii_uppercase())
        .filter(|quote| is_stable_quote(quote))
        .collect::<HashSet<_>>();
    if quotes.len() < 2 {
        return Vec::new();
    }
    quotes
        .iter()
        .filter(|quote| *quote != FX_BASE_QUOTE)
        .flat_map(|quote| fx_sources(catalog, quote).map(|(entry, _)| entry.clone()))
        .collect()
}

/// 两腿目录计价币之间的价格换算：B 腿价格乘以返回的系数后与 A 腿同币。
/// 任一腿元数据缺失时按同币处理，由执行路径自己的元数据检查阻塞。
pub(crate) async fn hedging_quote_fx(
    markets: &MarketStore,
    fx: &StableFxStore,
    long: &HedgingLeg,
    short: &HedgingLeg,
    now_ns: i64,
) -> QuoteFx {
    let pair = |leg: &HedgingLeg| market_pair(leg.venue, leg.market_type, &leg.instrument);
    let (long, short) = (pair(long), pair(short));
    let (long, short) = tokio::join!(markets.instrument(&long), markets.instrument(&short));
    match long.zip(short) {
        Some((long, short)) => fx.conversion(&short.quote_asset, &long.quote_asset, now_ns),
        None => QuoteFx::SAME,
    }
}

pub(crate) struct RunningStableFx {
    task: JoinHandle<()>,
}

impl RunningStableFx {
    pub(crate) async fn join(self) {
        let _ = self.task.await;
    }
}

/// 每秒用各来源最新盘口中间价刷新全部稳定币汇率；没有订阅的来源自然没有盘口。
pub(crate) fn start_stable_fx_refresh(
    catalog: Arc<PairCatalogStore>,
    ticks: Arc<TickStore>,
    fx: Arc<StableFxStore>,
    shutdown: CancellationToken,
) -> RunningStableFx {
    let task = tokio::spawn(async move {
        loop {
            refresh(&catalog, &ticks, &fx).await;
            if !wait_or_cancel(&shutdown, REFRESH_INTERVAL).await {
                break;
            }
        }
    });
    RunningStableFx { task }
}

async fn refresh(catalog: &PairCatalogStore, ticks: &TickStore, fx: &StableFxStore) {
    let Ok(now_ns) = unix_timestamp_ns() else {
        return;
    };
    let (_, entries) = catalog.entries().await;
    for quote in STABLE_QUOTES
        .iter()
        .filter(|quote| **quote != FX_BASE_QUOTE)
    {
        let mut mids = Vec::new();
        for (entry, inverted) in fx_sources(&entries, quote) {
            let id = entry.pair_id();
            let Ok(book) = ticks.latest_pair_bbo(id, id).await else {
                continue;
            };
            let book = book.first;
            if now_ns.saturating_sub(book.received_at_ns) > FX_SOURCE_TTL_NS {
                continue;
            }
            let mid = (book.bid_price + book.ask_price) / Decimal::TWO;
            let rate = if inverted {
                Decimal::ONE.checked_div(mid)
            } else {
                Some(mid)
            };
            mids.extend(rate);
        }
        fx.observe(quote, &mids, now_ns);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::PairGroup;

    fn entry(venue: Venue, market_type: MarketType, base: &str, quote: &str) -> PairCatalogEntry {
        PairCatalogEntry {
            venue,
            market_type,
            instrument: format!("{base}{quote}"),
            name: format!("{base}/{quote}"),
            base_asset: base.into(),
            quote_asset: quote.into(),
            group: PairGroup::coin(base),
            reality: None,
            tokenized: None,
            wsname: None,
        }
    }

    #[test]
    fn subscribes_fx_sources_only_for_mixed_stable_quotes() {
        let catalog = vec![
            entry(Venue::Binance, MarketType::Spot, "USDC", "USDT"),
            entry(Venue::Okx, MarketType::Spot, "USDC", "USDT"),
            entry(Venue::Kraken, MarketType::Spot, "USDT", "USD"),
            entry(Venue::Binance, MarketType::Futures, "USDC", "USDT"),
            entry(Venue::Hyperliquid, MarketType::Spot, "USDC", "USDT"),
        ];
        let same = [
            entry(Venue::Binance, MarketType::Futures, "BTC", "USDT"),
            entry(Venue::Okx, MarketType::Futures, "BTC", "USDT"),
        ];
        assert!(fx_watch_entries(&catalog, &same).is_empty());

        let mixed = [
            entry(Venue::Binance, MarketType::Futures, "BTC", "USDT"),
            entry(Venue::Bybit, MarketType::Futures, "BTC", "USDC"),
        ];
        let watched = fx_watch_entries(&catalog, &mixed);
        assert_eq!(watched.len(), 2);
        assert!(
            watched
                .iter()
                .all(|entry| entry.market_type == MarketType::Spot
                    && FX_SOURCE_VENUES.contains(&entry.venue))
        );
    }

    #[test]
    fn usd_rate_comes_from_inverted_usdt_books() {
        let catalog = vec![entry(Venue::Kraken, MarketType::Spot, "USDT", "USD")];
        let sources = fx_sources(&catalog, "USD").collect::<Vec<_>>();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].1);
    }
}
