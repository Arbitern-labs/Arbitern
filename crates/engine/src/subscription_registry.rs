//! configured、watched 与租约 owner 的行情订阅合并和原子协调。
//!
//! 本模块维护每条物理路由的完整 owner 集合，先同步 TickStore、MarketStore 和
//! `MarketChangeHub` 准入，再通过 `MarketPipelineControl` 下发最终 desired subscriptions；
//! 任一步失败都会恢复旧状态。它不构造 Adapter、不解析行情，也不推断业务 owner，调用方
//! 必须提供经过验证的完整快照。

use crate::{MarketChangeHub, MarketStore, TickStore};
use anyhow::{Context, Result, anyhow, bail};
use arb_domain::{MarketChannel, PairCatalogEntry, Subscription, market_pair, market_pair_id};
use arb_ports::{MarketPipelineControl, MarketRoute as Route, SubscriptionCoordinator};
use async_trait::async_trait;
use std::{collections::HashMap, collections::HashSet, sync::Arc};
use tokio::sync::Mutex;

/// 单条受支持路由的 owner 集合。实际 desired 由 `configured ∪ watched ∪ active_leases` 派生。
#[derive(Clone, Default)]
struct RouteState {
    configured: HashSet<Subscription>,
    watched: HashSet<Subscription>,
    leases: HashMap<u64, HashSet<Subscription>>,
}

impl RouteState {
    fn desired(&self) -> HashSet<Subscription> {
        self.configured
            .union(&self.watched)
            .chain(self.leases.values().flatten())
            .cloned()
            .collect()
    }
}

/// 串行协调物理管线命令与所有共享 Store 的运行期订阅扩容。
pub struct SubscriptionRegistry {
    routes: Mutex<HashMap<Route, RouteState>>,
    pipelines: Arc<dyn MarketPipelineControl>,
    tick_store: Arc<TickStore>,
    market_changes: Arc<MarketChangeHub>,
    market_store: Arc<MarketStore>,
}

impl SubscriptionRegistry {
    pub(crate) async fn self_check_subscriptions(&self) -> Vec<Subscription> {
        self.routes
            .lock()
            .await
            .values()
            .flat_map(RouteState::desired)
            .collect()
    }

    /// 注册每个 `(Venue, MarketType)` 的受支持惰性工厂；重复或缺失工厂会使启动失败。
    ///
    /// # Errors
    /// 路由重复或管线控制不支持声明的路由时返回错误。
    pub fn new(
        routes: impl IntoIterator<Item = Route>,
        pipelines: Arc<dyn MarketPipelineControl>,
        tick_store: Arc<TickStore>,
        market_changes: Arc<MarketChangeHub>,
        market_store: Arc<MarketStore>,
    ) -> Result<Self> {
        let mut route_states = HashMap::new();
        for route in routes {
            if !pipelines.supports(route) {
                bail!(
                    "market-data pipeline factory does not support {}:{}",
                    route.0.as_str(),
                    route.1.as_str()
                );
            }
            if route_states.insert(route, RouteState::default()).is_some() {
                bail!(
                    "duplicate market-data pipeline route {}:{}",
                    route.0.as_str(),
                    route.1.as_str()
                );
            }
        }
        Ok(Self {
            routes: Mutex::new(route_states),
            pipelines,
            tick_store,
            market_changes,
            market_store,
        })
    }

    /// 原子替换部署配置 owner；失败时保留上一份有效配置和活动管线。
    ///
    /// # Errors
    /// 快照包含未注册路由或管线拒绝协调时返回错误。
    pub async fn replace_configured(
        &self,
        mut next: HashMap<Route, HashSet<Subscription>>,
    ) -> Result<usize> {
        let mut routes = self.routes.lock().await;
        for route in next.keys() {
            if !routes.contains_key(route) {
                bail!(
                    "no market-data pipeline for {}:{}",
                    route.0.as_str(),
                    route.1.as_str()
                );
            }
        }
        let previous = routes.clone();
        for (route, state) in routes.iter_mut() {
            state.configured = next.remove(route).unwrap_or_default();
        }
        self.commit(&mut routes, previous).await?;
        Ok(routes
            .values()
            .filter(|state| !state.configured.is_empty())
            .count())
    }

    /// Store 先切换到最终准入集合，再协调 Adapter；失败时恢复 Store 与已修改管线。
    async fn commit(
        &self,
        routes: &mut HashMap<Route, RouteState>,
        previous: HashMap<Route, RouteState>,
    ) -> Result<()> {
        let mut changed = routes
            .iter()
            .filter_map(|(route, state)| {
                let old = previous
                    .get(route)
                    .expect("registered route has previous state");
                (state.desired() != old.desired()).then_some(*route)
            })
            .collect::<Vec<_>>();
        changed.sort_by_key(|route| (route.0.as_str(), route.1.as_str()));
        if changed.is_empty() {
            return Ok(());
        }

        self.reconcile_stores(routes).await;
        let mut applied = Vec::new();
        for route in changed {
            applied.push(route);
            let state = routes
                .get(&route)
                .expect("changed route remains registered");
            if let Err(error) = self.pipelines.reconcile(route, state.desired()).await {
                routes.clone_from(&previous);
                self.reconcile_stores(routes).await;
                for applied_route in applied.into_iter().rev() {
                    let old = routes
                        .get(&applied_route)
                        .expect("applied route exists in previous state");
                    let _ = self.pipelines.reconcile(applied_route, old.desired()).await;
                }
                return Err(error).with_context(|| {
                    format!(
                        "failed to reconcile market-data pipeline {}:{}",
                        route.0.as_str(),
                        route.1.as_str()
                    )
                });
            }
        }
        Ok(())
    }

    /// 从所有路由的完整 desired 集合重建三个共享组件的相同准入范围。
    async fn reconcile_stores(&self, routes: &HashMap<Route, RouteState>) {
        let watched_identities = routes
            .values()
            .flat_map(RouteState::desired)
            .map(|subscription| {
                (
                    market_pair_id(
                        subscription.venue,
                        subscription.market_type,
                        &subscription.instrument,
                    ),
                    market_pair(
                        subscription.venue,
                        subscription.market_type,
                        &subscription.instrument,
                    ),
                )
            })
            .collect::<HashSet<_>>();
        let pair_ids = watched_identities
            .iter()
            .map(|(pair_id, _)| *pair_id)
            .collect::<HashSet<_>>();
        let market_pairs = watched_identities
            .into_iter()
            .map(|(_, market_pair)| market_pair)
            .collect::<HashSet<_>>();
        self.tick_store.reconcile_active(pair_ids.clone()).await;
        self.market_changes.reconcile_active(pair_ids).await;
        self.market_store.reconcile_active(market_pairs).await;
    }
}

#[async_trait]
impl SubscriptionCoordinator for SubscriptionRegistry {
    /// 批量确保目录结果已订阅 BBO，每个受影响路由最多发送一条完整 desired-set 命令。
    async fn ensure_bbo_many(&self, entries: &[PairCatalogEntry]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut routes = self.routes.lock().await;
        let requested = bbo_by_route(&routes, entries)?;
        let previous = routes.clone();
        for (route, subscriptions) in requested {
            routes
                .get_mut(&route)
                .expect("validated route")
                .watched
                .extend(subscriptions);
        }
        self.commit(&mut routes, previous).await
    }

    /// Replaces the complete runtime-owned watched BBO scope.
    ///
    /// 调用方每秒重算全部已保存 Hedging（含停用）与 `market.watch` 的两腿；最后一个 owner
    /// 删除后才退订。静态 configured 订阅单独保留并合并到 desired，状态切换不重复订阅。
    async fn reconcile_watched_catalog(&self, entries: &[PairCatalogEntry]) -> Result<()> {
        let mut routes = self.routes.lock().await;
        let mut runtime = bbo_by_route(&routes, entries)?;

        let previous = routes.clone();
        for (route, state) in routes.iter_mut() {
            state.watched = runtime.remove(route).unwrap_or_default();
        }
        self.commit(&mut routes, previous).await
    }

    async fn replace_bbo_lease(&self, lease_id: u64, entries: &[PairCatalogEntry]) -> Result<()> {
        let mut routes = self.routes.lock().await;
        let mut requested = bbo_by_route(&routes, entries)?;
        let previous = routes.clone();
        for (route, state) in routes.iter_mut() {
            if let Some(subscriptions) = requested.remove(route) {
                state.leases.insert(lease_id, subscriptions);
            } else {
                state.leases.remove(&lease_id);
            }
        }
        self.commit(&mut routes, previous).await
    }
}

fn bbo_by_route(
    routes: &HashMap<Route, RouteState>,
    entries: &[PairCatalogEntry],
) -> Result<HashMap<Route, HashSet<Subscription>>> {
    let mut requested = HashMap::<Route, HashSet<Subscription>>::new();
    for entry in entries {
        let route = (entry.venue, entry.market_type);
        if !routes.contains_key(&route) {
            return Err(anyhow!(
                "no market-data pipeline for {}:{}",
                entry.venue.as_str(),
                entry.market_type.as_str()
            ));
        }
        requested.entry(route).or_default().insert(Subscription {
            venue: entry.venue,
            market_type: entry.market_type,
            instrument: entry.instrument.clone(),
            channel: MarketChannel::BestBidAsk,
        });
    }
    Ok(requested)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{MarketFrame, MarketType, PairId, TickType, Venue};
    use rust_decimal::Decimal;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Clone)]
    struct ReconcileCall {
        desired: HashSet<Subscription>,
    }

    struct FakePipelines {
        routes: HashSet<Route>,
        calls: Mutex<Vec<ReconcileCall>>,
        admission_check: Mutex<Option<(Arc<MarketChangeHub>, PairId)>>,
        reject_empty_once: AtomicBool,
    }

    impl FakePipelines {
        fn new(route: Route) -> Self {
            Self::with_routes([route])
        }

        fn with_routes(routes: impl IntoIterator<Item = Route>) -> Self {
            Self {
                routes: routes.into_iter().collect(),
                calls: Mutex::new(Vec::new()),
                admission_check: Mutex::new(None),
                reject_empty_once: AtomicBool::new(false),
            }
        }

        async fn calls(&self) -> Vec<ReconcileCall> {
            self.calls.lock().await.clone()
        }
    }

    #[async_trait]
    impl MarketPipelineControl for FakePipelines {
        fn supports(&self, route: Route) -> bool {
            self.routes.contains(&route)
        }

        async fn reconcile(&self, route: Route, desired: HashSet<Subscription>) -> Result<()> {
            assert!(self.routes.contains(&route));
            if let Some((changes, pair_id)) = self.admission_check.lock().await.take() {
                assert!(
                    changes.subscribe(pair_id).await.is_some(),
                    "store admission must precede pipeline reconciliation"
                );
            }
            let reject =
                desired.is_empty() && self.reject_empty_once.swap(false, Ordering::Relaxed);
            self.calls.lock().await.push(ReconcileCall { desired });
            anyhow::ensure!(!reject, "fixture rejected empty desired set");
            Ok(())
        }
    }

    #[tokio::test]
    async fn registering_a_pair_updates_allow_lists_before_sending_the_route_command() {
        let tick_store = Arc::new(TickStore::new());
        let changes = Arc::new(MarketChangeHub::new());
        let market_store = Arc::new(MarketStore::new());
        let pipelines = Arc::new(FakePipelines::new((Venue::Okx, MarketType::Swap)));
        let registry = SubscriptionRegistry::new(
            [(Venue::Okx, MarketType::Swap)],
            pipelines.clone(),
            Arc::clone(&tick_store),
            Arc::clone(&changes),
            market_store,
        )
        .unwrap();
        let entry =
            PairCatalogEntry::new(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "BTC", "USDT");
        *pipelines.admission_check.lock().await = Some((Arc::clone(&changes), entry.pair_id()));

        registry.ensure_bbo(&entry).await.unwrap();
        let calls = pipelines.calls().await;
        let desired = &calls[0].desired;
        assert!(
            desired
                .iter()
                .any(|item| item.instrument == entry.instrument)
        );
        assert!(changes.subscribe(entry.pair_id()).await.is_some());
        let frame = MarketFrame::new(
            entry.pair_id(),
            None,
            1,
            0,
            [(TickType::LastPrice, Decimal::ONE)],
        )
        .unwrap();
        assert!(tick_store.apply(frame).await.is_some());
    }

    #[tokio::test]
    async fn batch_registration_sends_one_complete_watchlist_per_route() {
        let tick_store = Arc::new(TickStore::new());
        let changes = Arc::new(MarketChangeHub::new());
        let market_store = Arc::new(MarketStore::new());
        let pipelines = Arc::new(FakePipelines::new((Venue::Okx, MarketType::Swap)));
        let registry = SubscriptionRegistry::new(
            [(Venue::Okx, MarketType::Swap)],
            pipelines.clone(),
            Arc::clone(&tick_store),
            Arc::clone(&changes),
            market_store,
        )
        .unwrap();
        let entries = ["BTC-USDT-SWAP", "ETH-USDT-SWAP"].map(|instrument| {
            PairCatalogEntry::new(
                Venue::Okx,
                MarketType::Swap,
                instrument,
                instrument.split('-').next().unwrap(),
                "USDT",
            )
        });

        registry.ensure_bbo_many(&entries).await.unwrap();
        let calls = pipelines.calls().await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].desired.len(), 2);
        for entry in entries {
            assert!(changes.subscribe(entry.pair_id()).await.is_some());
        }
    }

    #[tokio::test]
    async fn arbitern_watched_scope_removes_pairs_without_an_owner() {
        let pipelines = Arc::new(FakePipelines::new((Venue::Bybit, MarketType::Futures)));
        let registry = SubscriptionRegistry::new(
            [(Venue::Bybit, MarketType::Futures)],
            pipelines.clone(),
            Arc::new(TickStore::new()),
            Arc::new(MarketChangeHub::new()),
            Arc::new(MarketStore::new()),
        )
        .unwrap();
        let entry =
            PairCatalogEntry::new(Venue::Bybit, MarketType::Futures, "BTCUSDT", "BTC", "USDT");

        registry.ensure_bbo(&entry).await.unwrap();
        registry.reconcile_watched_catalog(&[]).await.unwrap();
        let calls = pipelines.calls().await;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].desired.len(), 1);
        assert!(calls[1].desired.is_empty());
    }

    #[tokio::test]
    async fn replacing_watch_scope_preserves_the_configured_owner() {
        let route = (Venue::Okx, MarketType::Swap);
        let pipelines = Arc::new(FakePipelines::new(route));
        let registry = SubscriptionRegistry::new(
            [route],
            pipelines.clone(),
            Arc::new(TickStore::new()),
            Arc::new(MarketChangeHub::new()),
            Arc::new(MarketStore::new()),
        )
        .unwrap();
        let configured = Subscription {
            venue: route.0,
            market_type: route.1,
            instrument: "BTC-USDT-SWAP".into(),
            channel: MarketChannel::BestBidAsk,
        };
        let desired = HashSet::from([configured]);
        assert_eq!(
            registry
                .replace_configured(HashMap::from([(route, desired.clone())]))
                .await
                .unwrap(),
            1
        );
        let watched = PairCatalogEntry::unclassified(route.0, route.1, "ETH-USDT-SWAP");
        registry
            .reconcile_watched_catalog(&[watched])
            .await
            .unwrap();
        registry.reconcile_watched_catalog(&[]).await.unwrap();

        let calls = pipelines.calls().await;
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].desired, desired);
        assert_eq!(calls[1].desired.len(), 2);
        assert_eq!(calls[2].desired, desired);
    }

    #[tokio::test]
    async fn leases_share_watched_bbo_and_failed_release_rolls_back() {
        let route = (Venue::Okx, MarketType::Swap);
        let pipelines = Arc::new(FakePipelines::new(route));
        let changes = Arc::new(MarketChangeHub::new());
        let registry = SubscriptionRegistry::new(
            [route],
            pipelines.clone(),
            Arc::default(),
            changes.clone(),
            Arc::default(),
        )
        .unwrap();
        let watched = PairCatalogEntry::unclassified(route.0, route.1, "BTC-USDT-SWAP");
        let leased = PairCatalogEntry::unclassified(route.0, route.1, "ETH-USDT-SWAP");

        registry.ensure_bbo(&watched).await.unwrap();
        registry
            .replace_bbo_lease(1, &[watched.clone(), leased.clone()])
            .await
            .unwrap();
        registry
            .replace_bbo_lease(2, std::slice::from_ref(&watched))
            .await
            .unwrap();
        registry
            .reconcile_watched_catalog(std::slice::from_ref(&watched))
            .await
            .unwrap();
        assert_eq!(pipelines.calls().await.len(), 2);

        registry.release_bbo_lease(1).await.unwrap();
        registry.release_bbo_lease(2).await.unwrap();
        assert!(changes.subscribe(watched.pair_id()).await.is_some());
        assert!(changes.subscribe(leased.pair_id()).await.is_none());

        registry
            .replace_bbo_lease(3, std::slice::from_ref(&watched))
            .await
            .unwrap();
        registry.reconcile_watched_catalog(&[]).await.unwrap();
        pipelines.reject_empty_once.store(true, Ordering::Relaxed);
        assert!(registry.release_bbo_lease(3).await.is_err());
        assert!(changes.subscribe(watched.pair_id()).await.is_some());
        assert_eq!(pipelines.calls().await.last().unwrap().desired.len(), 1);
        registry.release_bbo_lease(3).await.unwrap();
        assert!(changes.subscribe(watched.pair_id()).await.is_none());
        assert!(pipelines.calls().await.last().unwrap().desired.is_empty());
    }
}
