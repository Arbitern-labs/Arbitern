//! Core v1 只读 REST 路由及控制台配对报价，共用目录与行情 Store 投影。
//! 输入为分页或精确品种查询，输出为公开数据；订阅控制、交易所请求和控制台认证由各自模块负责。

use super::{
    ApiError, ControlApiState,
    core_bearer::{CoreBearerAuth, require_core_bearer},
    markets_api::CatalogPageItemView,
    raw_query_pairs, reject_unknown_query_fields, unix_timestamp_ns,
};
use arb_domain::{
    AccessTokenScope, InstrumentMetadata, InstrumentTradingStatus, MarketChannel, MarketType,
    PairCatalogEntry, PairMarketKind, PairUnderlying, Subscription, TickType, Venue,
};
use arb_engine_core::{AccessTokenService, MarketStore, PairCatalogStore, TickStore};
use axum::{
    Json, Router,
    extract::{Query, RawQuery, State},
    http::StatusCode,
    middleware,
    routing::get,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
pub(super) struct CoreReadState {
    catalog: Arc<PairCatalogStore>,
    market_queries: Option<Arc<dyn arb_ports::ControlMarketQuery>>,
    market_store: Arc<MarketStore>,
    ticks: Arc<TickStore>,
    pub(super) tokens: Arc<AccessTokenService>,
}

impl From<&ControlApiState> for CoreReadState {
    fn from(state: &ControlApiState) -> Self {
        Self {
            catalog: state.pair_catalog.clone(),
            market_queries: Some(state.market_queries.clone()),
            market_store: state.market_store.clone(),
            ticks: state.tick_store.clone(),
            tokens: state.access_tokens.clone(),
        }
    }
}

pub(super) fn router(state: CoreReadState) -> Router {
    let auth = |required_scope| {
        middleware::from_fn_with_state(
            CoreBearerAuth {
                tokens: state.tokens.clone(),
                required_scope,
            },
            require_core_bearer,
        )
    };
    let reads = Router::new()
        .route("/catalog", get(catalog))
        .route("/catalog/groups", get(groups))
        .route("/markets/specs", get(specs))
        .route_layer(auth(AccessTokenScope::ReadCatalog));
    let markets = Router::new()
        .route("/markets/funding", get(funding))
        .route("/markets/snapshot", get(snapshot))
        .route_layer(auth(AccessTokenScope::ReadMarkets));
    reads.merge(markets).with_state(state)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    #[serde(default)]
    q: String,
    cursor: Option<String>,
    limit: Option<usize>,
    venue: Option<Venue>,
    market_type: Option<MarketType>,
}

impl PageQuery {
    fn limit(&self) -> usize {
        self.limit.unwrap_or(50).clamp(1, 200)
    }
}

#[derive(Serialize)]
struct Page<T> {
    version: u64,
    total: usize,
    items: Vec<T>,
    cursor: Option<String>,
}

#[derive(Serialize)]
struct CatalogItem {
    symbol: String,
    #[serde(flatten)]
    item: CatalogPageItemView,
    trading_status: Option<InstrumentTradingStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_history_symbol: Option<String>,
}

impl CoreReadState {
    async fn catalog_item(&self, entry: PairCatalogEntry) -> CatalogItem {
        let symbol = entry.identity();
        let trading_status = self
            .market_store
            .instrument(&symbol)
            .await
            .map(|m| m.trading_status);
        let native_history_symbol = self
            .market_queries
            .as_ref()
            .filter(|_| entry.venue == Venue::GateCrossEx)
            .and_then(|queries| {
                queries.native_history_subscription(&Subscription {
                    venue: entry.venue,
                    market_type: entry.market_type,
                    instrument: entry.instrument.clone(),
                    channel: MarketChannel::BestBidAsk,
                })
            })
            .map(|native| {
                format!(
                    "{}:{}:{}",
                    native.venue.as_str(),
                    native.market_type.as_str(),
                    native.instrument
                )
            });
        CatalogItem {
            native_history_symbol,
            symbol,
            item: entry.into(),
            trading_status,
        }
    }
}

async fn catalog(
    State(state): State<CoreReadState>,
    Query(query): Query<PageQuery>,
) -> Json<Page<CatalogItem>> {
    let page = state
        .catalog
        .search_filtered(
            &query.q,
            query.cursor.as_deref(),
            query.limit(),
            query.venue,
            query.market_type,
            None,
        )
        .await;
    let mut items = Vec::with_capacity(page.items.len());
    for entry in page.items {
        items.push(state.catalog_item(entry).await);
    }
    Json(Page {
        version: page.version,
        total: page.total,
        items,
        cursor: page.cursor,
    })
}

#[derive(Serialize)]
struct Group {
    underlying: PairUnderlying,
    name: String,
    members: Vec<CatalogItem>,
}

async fn groups(
    State(state): State<CoreReadState>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Page<Group>>, ApiError> {
    if query.venue.is_some() || query.market_type.is_some() {
        return Err(ApiError::bad_request(
            "invalid_query",
            "分組查詢只接受 q、cursor 和 limit。",
        ));
    }
    let page = state
        .catalog
        .search_group_members(&query.q, query.cursor.as_deref(), query.limit())
        .await;
    let mut by_key = BTreeMap::<_, Vec<_>>::new();
    for entry in page.items {
        by_key
            .entry((entry.group.underlying, entry.group.name.clone()))
            .or_default()
            .push(state.catalog_item(entry).await);
    }
    let items = by_key
        .into_iter()
        .map(|((underlying, name), members)| Group {
            underlying,
            name,
            members,
        })
        .collect();
    Ok(Json(Page {
        version: page.version,
        total: page.total,
        items,
        cursor: page.cursor,
    }))
}

async fn symbols(
    state: &CoreReadState,
    raw: Option<&str>,
) -> Result<Vec<PairCatalogEntry>, ApiError> {
    let pairs = raw_query_pairs(raw);
    reject_unknown_query_fields(&pairs, &["symbol"])?;
    let identities: Vec<_> = pairs.into_iter().map(|(_, symbol)| symbol).collect();
    resolve_symbols(state, &identities, false).await
}

pub(super) async fn resolve_symbols(
    state: &CoreReadState,
    symbols: &[String],
    allow_empty: bool,
) -> Result<Vec<PairCatalogEntry>, ApiError> {
    if symbols.len() > 64 || (!allow_empty && symbols.is_empty()) {
        return Err(ApiError::bad_request(
            "invalid_query",
            "需提供 1 到 64 個 symbol。",
        ));
    }
    for symbol in symbols {
        if arb_domain::parse_market_pair(symbol).is_none() {
            return Err(ApiError::bad_request(
                "invalid_symbol",
                "symbol 須為 venue:market_type:instrument。",
            ));
        }
    }
    state
        .catalog
        .resolve_identities(symbols)
        .await
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "unknown_symbol",
                "至少一個 symbol 不在公開目錄。",
            )
        })
}

#[derive(PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Availability {
    Available,
    Unavailable,
    NotApplicable,
    Fresh,
    Stale,
}

#[derive(PartialEq, Serialize)]
pub(super) struct MarketRow<T> {
    symbol: String,
    status: Availability,
    data: Option<T>,
}

#[derive(Serialize)]
struct Batch<T> {
    items: Vec<MarketRow<T>>,
}

async fn specs(
    State(state): State<CoreReadState>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Batch<InstrumentMetadata>>, ApiError> {
    let entries = symbols(&state, raw.as_deref()).await?;
    let mut items = Vec::with_capacity(entries.len());
    for entry in entries {
        let symbol = entry.identity();
        let data = state
            .market_store
            .instrument(&symbol)
            .await
            .map(Arc::unwrap_or_clone);
        let status = if data.is_some() {
            Availability::Available
        } else {
            Availability::Unavailable
        };
        items.push(MarketRow {
            symbol,
            status,
            data,
        });
    }
    Ok(Json(Batch { items }))
}

#[derive(Serialize)]
struct Funding {
    #[serde(with = "rust_decimal::serde::str")]
    rate: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    interval_ns: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    next_settlement_ns: Option<Decimal>,
    observed_at_ns: i64,
}

async fn funding(
    State(state): State<CoreReadState>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Batch<Funding>>, ApiError> {
    let entries = symbols(&state, raw.as_deref()).await?;
    Ok(Json(Batch {
        items: funding_rows(&state, &entries).await,
    }))
}

async fn funding_rows(
    state: &CoreReadState,
    entries: &[PairCatalogEntry],
) -> Vec<MarketRow<Funding>> {
    let pairs = entries.iter().map(PairCatalogEntry::pair_id).collect();
    let snapshots = state.ticks.market_snapshots(&pairs).await;
    entries
        .iter()
        .map(|entry| {
            let data = snapshots.get(&entry.pair_id()).and_then(|snapshot| {
                let rate = snapshot.latest(TickType::FundingRateNext)?;
                let value = |kind| snapshot.latest(kind).map(|field| field.value.value());
                Some(Funding {
                    rate: rate.value.value(),
                    interval_ns: value(TickType::SettleInterval),
                    next_settlement_ns: value(TickType::SettleTimeNext),
                    observed_at_ns: rate.time_ns,
                })
            });
            let status = if data.is_some() {
                Availability::Available
            } else if matches!(entry.kind(), PairMarketKind::Spot | PairMarketKind::Margin) {
                Availability::NotApplicable
            } else {
                Availability::Unavailable
            };
            MarketRow {
                symbol: entry.identity(),
                status,
                data,
            }
        })
        .collect()
}

#[derive(Serialize)]
pub(super) struct PairQuotes {
    bbo: Vec<MarketRow<Bbo>>,
    funding: Vec<MarketRow<Funding>>,
}

pub(super) async fn pair_quotes(
    State(state): State<ControlApiState>,
    RawQuery(raw): RawQuery,
) -> Result<Json<PairQuotes>, ApiError> {
    let state = CoreReadState::from(&state);
    read_pair_quotes(&state, raw.as_deref()).await.map(Json)
}

async fn read_pair_quotes(
    state: &CoreReadState,
    raw: Option<&str>,
) -> Result<PairQuotes, ApiError> {
    let pairs = raw_query_pairs(raw);
    reject_unknown_query_fields(&pairs, &["symbol"])?;
    if pairs.len() != 2 || pairs[0].1 == pairs[1].1 {
        return Err(ApiError::bad_request(
            "invalid_query",
            "需提供两个不同的 symbol。",
        ));
    }
    let identities: Vec<_> = pairs.into_iter().map(|(_, symbol)| symbol).collect();
    let entries = resolve_symbols(state, &identities, false).await?;
    Ok(PairQuotes {
        bbo: bbo_rows(state, &entries).await?,
        funding: funding_rows(state, &entries).await,
    })
}

#[derive(PartialEq, Serialize)]
pub(super) struct Bbo {
    #[serde(with = "rust_decimal::serde::str")]
    bid_price: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    bid_size: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    ask_price: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    ask_size: Decimal,
    source_at_ns: i64,
    source_sequence: Option<u64>,
    received_at_ns: i64,
}

async fn snapshot(
    State(state): State<CoreReadState>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Batch<Bbo>>, ApiError> {
    let entries = symbols(&state, raw.as_deref()).await?;
    Ok(Json(Batch {
        items: bbo_rows(&state, &entries).await?,
    }))
}

pub(super) async fn bbo_rows(
    state: &CoreReadState,
    entries: &[PairCatalogEntry],
) -> Result<Vec<MarketRow<Bbo>>, ApiError> {
    let ids: Vec<_> = entries.iter().map(PairCatalogEntry::pair_id).collect();
    let quotes = state.ticks.latest_bbos(&ids).await;
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    let items = entries
        .iter()
        .zip(quotes)
        .map(|(entry, quote)| {
            let status = match quote {
                Some(bbo) if bbo.is_fresh_at(now_ns) => Availability::Fresh,
                Some(_) => Availability::Stale,
                None => Availability::Unavailable,
            };
            let data = quote.map(|bbo| Bbo {
                bid_price: bbo.bid_price,
                bid_size: bbo.bid_size,
                ask_price: bbo.ask_price,
                ask_size: bbo.ask_size,
                source_at_ns: bbo.source_at_ns,
                source_sequence: bbo.source_sequence,
                received_at_ns: bbo.received_at_ns,
            });
            MarketRow {
                symbol: entry.identity(),
                status,
                data,
            }
        })
        .collect();
    Ok(items)
}

#[cfg(test)]
#[path = "core_market_reads_tests.rs"]
mod tests;
