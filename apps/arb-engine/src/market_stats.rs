//! 选品用 24h 成交量、成交额与平台持仓的按需读取与短期缓存。
//!
//! 输入是控制面请求的“交易所 + 市场类型 + instrument 列表”，经目录 Adapter 的
//! `fetch_market_stats` 读取后按 instrument 缓存 60 秒，输出只读 `MarketStats`。同一目录 scope
//! 的读取串行化，避免添加价差弹窗并发搜索时重复打交易所批量接口。
//! 本模块只服务展示；它不订阅行情、不写 TickStore/MarketStore，也不参与任何下单或风控判断。

use arb_domain::{MarketStats, MarketType, Venue};
use arb_ports::{PairCatalogPort, PairCatalogScope};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// 统计数据只用于选品，1 分钟足够新，又能把打开弹窗时的连续搜索合并成一次交易所请求。
const CACHE_TTL: Duration = Duration::from_secs(60);
/// 交易所慢时不拖住弹窗：超时后返回已有缓存（可能为空）。
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

struct CachedStats {
    stats: MarketStats,
    fetched_at: Instant,
    /// 本条是否为显式请求的品种。批量接口顺带返回的品种在没有批量持仓接口的交易所上缺少持仓，
    /// 被请求时需要重新读取一次以补上逐品种持仓。
    requested: bool,
}

struct ScopeCache {
    adapter: Arc<dyn PairCatalogPort>,
    scope: PairCatalogScope,
    entries: Mutex<HashMap<String, CachedStats>>,
}

pub(crate) struct MarketStatsService {
    scopes: Vec<ScopeCache>,
}

impl MarketStatsService {
    pub(crate) fn new(adapters: Vec<Arc<dyn PairCatalogPort>>) -> Self {
        let scopes = adapters
            .into_iter()
            .flat_map(|adapter| {
                adapter
                    .scopes()
                    .iter()
                    .map(|&scope| ScopeCache {
                        adapter: Arc::clone(&adapter),
                        scope,
                        entries: Mutex::new(HashMap::new()),
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        Self { scopes }
    }

    /// 返回请求品种中能取得统计的部分；交易所不支持或读取失败的品种不出现在结果里。
    pub(crate) async fn stats(
        &self,
        venue: Venue,
        market_type: MarketType,
        instruments: &[String],
    ) -> Vec<MarketStats> {
        let Some(cache) = self.scopes.iter().find(|cache| {
            cache.adapter.venue() == venue && cache.scope.market_types.contains(&market_type)
        }) else {
            return Vec::new();
        };
        // 持锁读取：同一 scope 的并发请求排队，后到者直接命中前者刚写入的缓存。
        let mut entries = cache.entries.lock().await;
        let now = Instant::now();
        let contract = market_type != MarketType::Spot;
        let stale = instruments
            .iter()
            .filter(|instrument| {
                entries.get(*instrument).is_none_or(|entry| {
                    now.duration_since(entry.fetched_at) >= CACHE_TTL
                        || (contract && !entry.requested && entry.stats.open_interest.is_none())
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        if !stale.is_empty() {
            let fetched = tokio::time::timeout(
                FETCH_TIMEOUT,
                cache.adapter.fetch_market_stats(cache.scope, &stale),
            )
            .await;
            match fetched {
                Ok(Ok(items)) => {
                    let fetched_at = Instant::now();
                    for stats in items {
                        let requested = stale.contains(&stats.instrument);
                        entries.insert(
                            stats.instrument.clone(),
                            CachedStats {
                                stats,
                                fetched_at,
                                requested,
                            },
                        );
                    }
                }
                Ok(Err(error)) => tracing::debug!(
                    venue_id = venue.as_str(),
                    scope_id = cache.scope.id,
                    %error,
                    "选品统计读取失败，返回已有缓存"
                ),
                Err(_) => tracing::debug!(
                    venue_id = venue.as_str(),
                    scope_id = cache.scope.id,
                    "选品统计读取超时，返回已有缓存"
                ),
            }
        }
        instruments
            .iter()
            .filter_map(|instrument| entries.get(instrument).map(|entry| entry.stats.clone()))
            .filter(|stats| !stats.is_empty())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_ports::PairCatalogError;
    use async_trait::async_trait;
    use rust_decimal::Decimal;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeCatalog {
        calls: AtomicUsize,
    }

    const SCOPES: &[PairCatalogScope] = &[PairCatalogScope {
        id: "futures",
        label: "合约",
        endpoint: "test",
        market_types: &[MarketType::Futures],
    }];

    #[async_trait]
    impl PairCatalogPort for FakeCatalog {
        fn venue(&self) -> Venue {
            Venue::Bybit
        }
        fn scopes(&self) -> &'static [PairCatalogScope] {
            SCOPES
        }
        async fn fetch_catalog(
            &self,
            _scope: PairCatalogScope,
        ) -> Result<Vec<arb_domain::PairCatalogEntry>, PairCatalogError> {
            Ok(Vec::new())
        }
        async fn fetch_market_stats(
            &self,
            _scope: PairCatalogScope,
            instruments: &[String],
        ) -> Result<Vec<MarketStats>, PairCatalogError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            // 模拟批量 24h + 只对请求品种逐个查询持仓的交易所。
            Ok(["BTCUSDT", "ETHUSDT"]
                .into_iter()
                .map(|symbol| MarketStats {
                    instrument: symbol.into(),
                    base_volume_24h: Some(Decimal::ONE),
                    open_interest: instruments
                        .iter()
                        .any(|item| item == symbol)
                        .then_some(Decimal::TWO),
                    ..MarketStats::default()
                })
                .collect())
        }
    }

    #[tokio::test]
    async fn caches_requested_items_and_refetches_bulk_rows_missing_open_interest() {
        let adapter = Arc::new(FakeCatalog {
            calls: AtomicUsize::new(0),
        });
        let service = MarketStatsService::new(vec![adapter.clone()]);
        let btc = vec!["BTCUSDT".to_owned()];
        let first = service.stats(Venue::Bybit, MarketType::Futures, &btc).await;
        assert_eq!(first[0].open_interest, Some(Decimal::TWO));
        service.stats(Venue::Bybit, MarketType::Futures, &btc).await;
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);

        // ETH 由批量接口顺带返回但没有持仓：被请求时补读一次，之后命中缓存。
        let eth = vec!["ETHUSDT".to_owned()];
        let second = service.stats(Venue::Bybit, MarketType::Futures, &eth).await;
        assert_eq!(second[0].open_interest, Some(Decimal::TWO));
        service.stats(Venue::Bybit, MarketType::Futures, &eth).await;
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);

        assert!(
            service
                .stats(Venue::Okx, MarketType::Swap, &btc)
                .await
                .is_empty()
        );
    }
}
