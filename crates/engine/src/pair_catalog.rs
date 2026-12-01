//! 进程内币对目录热存储与模糊搜索。
//!
//! 输入是启动种子、SQLite last-known-good 快照和交易所成功返回的目录条目，输出是版本一致
//! 的查询页与 owner scope 快照；持久化、远程抓取、实时行情新鲜度和交易决策不属于本模块。

use arb_domain::{MarketType, PairCatalogEntry, PairMarketKind, Venue};
use std::collections::HashMap;
use tokio::sync::RwLock;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct PairCatalogPage {
    pub version: u64,
    pub total: usize,
    pub items: Vec<PairCatalogEntry>,
    pub cursor: Option<String>,
}

#[derive(Default)]
struct PairCatalogState {
    version: u64,
    entries: HashMap<String, PairCatalogEntry>,
}

/// Process-local, versioned snapshot of public venue pair catalogs.
pub struct PairCatalogStore {
    state: RwLock<PairCatalogState>,
}

impl PairCatalogStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: RwLock::new(PairCatalogState::default()),
        }
    }

    /// Seeds known configured pairs without removing any previously discovered catalog rows.
    pub async fn seed(&self, entries: impl IntoIterator<Item = PairCatalogEntry>) {
        let mut state = self.state.write().await;
        let mut changed = false;
        for entry in entries {
            let identity = entry.identity();
            if state.entries.get(&identity) != Some(&entry) {
                state.entries.insert(identity, entry);
                changed = true;
            }
        }
        if changed {
            state.version = state.version.wrapping_add(1);
        }
    }

    /// Seeds fallback rows only when no richer cached or discovered entry already owns the same
    /// identity.
    pub async fn seed_if_missing(&self, entries: impl IntoIterator<Item = PairCatalogEntry>) {
        let mut state = self.state.write().await;
        let mut changed = false;
        for entry in entries {
            let identity = entry.identity();
            if let std::collections::hash_map::Entry::Vacant(slot) = state.entries.entry(identity) {
                slot.insert(entry);
                changed = true;
            }
        }
        if changed {
            state.version = state.version.wrapping_add(1);
        }
    }

    #[must_use]
    pub async fn get(
        &self,
        venue: Venue,
        market_type: MarketType,
        instrument: &str,
    ) -> Option<PairCatalogEntry> {
        let identity = format!("{}:{}:{instrument}", venue.as_str(), market_type.as_str());
        self.state.read().await.entries.get(&identity).cloned()
    }

    /// Resolves a batch of exact public identities against one catalog version.
    pub async fn resolve_identities(&self, identities: &[String]) -> Option<Vec<PairCatalogEntry>> {
        let state = self.state.read().await;
        identities
            .iter()
            .map(|identity| state.entries.get(identity).cloned())
            .collect()
    }

    /// Searches the complete catalog with normalized exact/prefix/contains matching.
    pub async fn search(
        &self,
        search: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> PairCatalogPage {
        self.search_filtered(search, cursor, limit, None, None, None)
            .await
    }

    pub async fn search_filtered(
        &self,
        search: &str,
        cursor: Option<&str>,
        limit: usize,
        venue: Option<Venue>,
        market_type: Option<MarketType>,
        kind: Option<PairMarketKind>,
    ) -> PairCatalogPage {
        self.search_page(search, cursor, limit, |entry, query| {
            if venue.is_some_and(|venue| entry.venue != venue)
                || market_type.is_some_and(|market_type| entry.market_type != market_type)
                || kind.is_some_and(|kind| entry.kind() != kind)
            {
                return None;
            }
            search_rank(entry, query)
        })
        .await
    }

    /// Pages over matching members with a group key, including matches on normalized group names.
    pub async fn search_group_members(
        &self,
        search: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> PairCatalogPage {
        self.search_page(search, cursor, limit, |entry, query| {
            if entry.group.name.is_empty() {
                return None;
            }
            search_rank(entry, query).or_else(|| {
                normalize_search(&entry.group.name)
                    .contains(query)
                    .then_some(2)
            })
        })
        .await
    }

    async fn search_page(
        &self,
        search: &str,
        cursor: Option<&str>,
        limit: usize,
        rank: impl Fn(&PairCatalogEntry, &str) -> Option<u8>,
    ) -> PairCatalogPage {
        let query = normalize_search(search);
        let state = self.state.read().await;
        let mut rows = state
            .entries
            .values()
            .filter_map(|entry| {
                rank(entry, &query).map(|rank| (rank, entry.identity(), entry.clone()))
            })
            .collect::<Vec<_>>();
        // Rank first so an exact normalized pair is immediately selectable, then use the
        // immutable identity as a deterministic tie-breaker for stable pagination.
        rows.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        let total = rows.len();
        let start = cursor
            .and_then(parse_search_cursor)
            .map_or(0, |(rank, identity)| {
                rows.partition_point(|(row_rank, row_identity, _)| {
                    *row_rank < rank
                        || (*row_rank == rank && row_identity.as_str() <= identity.as_str())
                })
            });
        let end = start.saturating_add(limit).min(rows.len());
        let items = rows[start..end]
            .iter()
            .map(|(_, _, entry)| entry.clone())
            .collect();
        let next_cursor = (end < rows.len() && end > start).then(|| {
            let (rank, identity, _) = &rows[end - 1];
            format!("{rank}:{identity}")
        });
        PairCatalogPage {
            version: state.version,
            total,
            items,
            cursor: next_cursor,
        }
    }

    /// Returns one version-consistent catalog snapshot for opportunity enumeration.
    pub async fn entries(&self) -> (u64, Vec<PairCatalogEntry>) {
        let state = self.state.read().await;
        let mut entries = state.entries.values().cloned().collect::<Vec<_>>();
        entries.sort_by_key(PairCatalogEntry::identity);
        (state.version, entries)
    }

    /// Returns the distinct venue/product routes represented by the public catalog.
    pub async fn routes(&self) -> Vec<(Venue, MarketType)> {
        let state = self.state.read().await;
        let mut routes = state
            .entries
            .values()
            .map(|entry| (entry.venue, entry.market_type))
            .collect::<Vec<_>>();
        routes.sort_by_key(|(venue, market_type)| (venue.as_str(), market_type.as_str()));
        routes.dedup();
        routes
    }

    #[must_use]
    pub async fn len(&self) -> usize {
        self.state.read().await.entries.len()
    }

    #[must_use]
    pub async fn is_empty(&self) -> bool {
        self.state.read().await.entries.is_empty()
    }
}

impl Default for PairCatalogStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Removes the separators users commonly type in a pair while retaining the symbols that are
/// meaningful parts of an exchange instrument. Case folding happens before matching.
fn normalize_search(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|character| !character.is_whitespace() && !matches!(character, '/' | '-' | '_'))
        .collect()
}

fn search_rank(entry: &PairCatalogEntry, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(3);
    }

    let fields = [
        normalize_search(&entry.name),
        normalize_search(&entry.instrument),
        normalize_search(&entry.base_asset),
        normalize_search(&entry.quote_asset),
    ];
    if fields.iter().any(|field| field == query) {
        Some(0)
    } else if fields.iter().any(|field| field.starts_with(query)) {
        Some(1)
    } else if fields.iter().any(|field| field.contains(query)) {
        Some(2)
    } else {
        None
    }
}

fn parse_search_cursor(cursor: &str) -> Option<(u8, String)> {
    let (rank, identity) = cursor.split_once(':')?;
    Some((rank.parse().ok()?, identity.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(
        venue: Venue,
        market_type: MarketType,
        instrument: &str,
        name: &str,
    ) -> PairCatalogEntry {
        let (base, quote) = name.split_once('/').unwrap();
        PairCatalogEntry::new(venue, market_type, instrument, base, quote)
    }

    #[tokio::test]
    async fn searches_name_and_native_id_with_stable_pagination() {
        let store = PairCatalogStore::new();
        store
            .seed([
                pair(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "BTC/USDT"),
                pair(Venue::Binance, MarketType::Spot, "BTCUSDT", "BTC/USDT"),
                pair(Venue::Binance, MarketType::Spot, "ETHUSDT", "ETH/USDT"),
            ])
            .await;

        let first = store.search(" btc ", None, 1).await;
        assert_eq!(first.total, 2);
        assert_eq!(first.items.len(), 1);
        assert!(first.cursor.is_some());
        let second = store.search("BTC", first.cursor.as_deref(), 10).await;
        assert_eq!(second.total, 2);
        assert_eq!(second.items.len(), 1);
        assert_ne!(first.items[0].identity(), second.items[0].identity());
        assert_eq!(store.search("ethus", None, 10).await.items.len(), 1);
    }

    #[tokio::test]
    async fn filters_by_kind_before_pagination_and_total() {
        let store = PairCatalogStore::new();
        store
            .seed([
                pair(Venue::Binance, MarketType::Spot, "BTCUSDT", "BTC/USDT"),
                pair(
                    Venue::Binance,
                    MarketType::Futures,
                    "BTCUSDT-PERP",
                    "BTC/USDT",
                ),
                pair(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "BTC/USDT"),
            ])
            .await;

        let first = store
            .search_filtered("btc", None, 1, None, None, Some(PairMarketKind::Contract))
            .await;
        assert_eq!(first.total, 2);
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].kind(), PairMarketKind::Contract);

        let second = store
            .search_filtered(
                "btc",
                first.cursor.as_deref(),
                10,
                None,
                None,
                Some(PairMarketKind::Contract),
            )
            .await;
        assert_eq!(second.total, 2);
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].kind(), PairMarketKind::Contract);
        assert_ne!(first.items[0].identity(), second.items[0].identity());
    }

    #[tokio::test]
    async fn normalizes_pair_separators_and_prioritizes_exact_matches() {
        let store = PairCatalogStore::new();
        store
            .seed([
                pair(
                    Venue::Bitget,
                    MarketType::Futures,
                    "T-USDT-SWAP",
                    "TETHER/USDT",
                ),
                pair(Venue::Bitget, MarketType::Futures, "TUSDT", "T/USDT"),
            ])
            .await;

        let first = store.search(" t/usdt ", None, 1).await;
        assert_eq!(first.total, 2);
        assert_eq!(first.items[0].instrument, "TUSDT");
        let second = store.search("T_USDT", first.cursor.as_deref(), 10).await;
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].instrument, "T-USDT-SWAP");
    }

    #[tokio::test]
    async fn upserts_returned_rows_without_deleting_omitted_rows() {
        let store = PairCatalogStore::new();
        let mut binance = pair(Venue::Binance, MarketType::Spot, "BTCUSDT", "BTC/USDT");
        let okx = pair(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "BTC/USDT");
        store.seed([binance.clone(), okx.clone()]).await;
        let version = store.search("", None, 10).await.version;

        store.seed(Vec::<PairCatalogEntry>::new()).await;
        assert_eq!(store.search("", None, 10).await.version, version);
        binance.name = "Bitcoin/USDT".into();
        store.seed([binance.clone()]).await;
        let page = store.search("", None, 10).await;
        assert_eq!(page.version, version.wrapping_add(1));
        assert_eq!(page.items.len(), 2);
        assert!(page.items.contains(&binance));
        assert!(page.items.contains(&okx));
    }

    #[tokio::test]
    async fn fallback_seed_does_not_overwrite_cached_metadata() {
        let store = PairCatalogStore::new();
        let cached = pair(Venue::Binance, MarketType::Spot, "BTCUSDT", "BTC/USDT");
        store.seed([cached.clone()]).await;
        store
            .seed_if_missing([PairCatalogEntry::unclassified(
                Venue::Binance,
                MarketType::Spot,
                "BTCUSDT",
            )])
            .await;
        assert_eq!(
            store.get(Venue::Binance, MarketType::Spot, "BTCUSDT").await,
            Some(cached)
        );
    }

    #[tokio::test]
    async fn lists_distinct_catalog_routes_without_account_state() {
        let store = PairCatalogStore::new();
        store
            .seed([
                pair(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "BTC/USDT"),
                pair(Venue::Okx, MarketType::Swap, "ETH-USDT-SWAP", "ETH/USDT"),
                pair(Venue::Binance, MarketType::Spot, "BTCUSDT", "BTC/USDT"),
            ])
            .await;

        assert_eq!(
            store.routes().await,
            vec![
                (Venue::Binance, MarketType::Spot),
                (Venue::Okx, MarketType::Swap),
            ]
        );
    }
}
