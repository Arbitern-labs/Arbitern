//! 生产行情 Adapter 工厂、按需管线装配与生命周期。
//!
//! `MarketPipelineManager` 把受支持的 `PipelineSpec` 映射到具体 Adapter，并根据 configured、
//! watched 与行情租约 owner 的合并结果启动、更新或停止物理路由。每条活动管线严格拥有一个
//! Producer 和一个 Engine Consumer，由这里持有任务句柄。一次性 REST 查询复用此工厂。
//! 协议解析、订阅 owner 决策、行情帧消费与历史存储分别由 Adapter 或 Engine 负责。

use crate::architecture_contract::{PIPELINES, PipelineSpec};
use adapter_gate::CrossExRouteTable;
use anyhow::{Context, Result};
use arb_domain::{InstrumentMetadata, KlinePoint, Subscription, Venue};
use arb_engine_core::{MarketIngestor, MarketStore, consume_ticks, consume_validated_ticks};
use arb_ports::{
    AdapterCommand, AdapterStatus, MarketDataAdapter, MarketPipelineControl, MarketRoute as Route,
};
use async_trait::async_trait;
use std::{collections::HashMap, collections::HashSet, error::Error, sync::Arc};
use tokio::{sync::Mutex, sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

type AdapterRunResult = std::result::Result<(), Box<dyn Error + Send + Sync>>;

struct InitialPipelineState {
    subscriptions: HashSet<Subscription>,
}

/// 一条物理行情管线的应用级生命周期：一个 Adapter Producer 和唯一实时 Consumer。
pub(crate) struct RunningPipeline {
    spec: &'static PipelineSpec,
    command_tx: mpsc::Sender<AdapterCommand>,
    adapter_task: JoinHandle<AdapterRunResult>,
    consumer_task: JoinHandle<()>,
}

impl RunningPipeline {
    async fn set_desired(&self, subscriptions: HashSet<Subscription>) -> Result<()> {
        self.command_tx
            .send(AdapterCommand::SetDesiredSubscriptions { subscriptions })
            .await
            .with_context(|| format!("{} Adapter 命令通道已经关闭", self.spec.runtime_name))
    }

    /// 先通过命令通道请求 Adapter 正常结束，取消令牌仍作为全局兜底信号。
    pub(crate) async fn shutdown(&self) {
        let _ = self.command_tx.send(AdapterCommand::Shutdown).await;
    }

    pub(crate) async fn join(self) -> Result<()> {
        // Producer 与 Consumer 都必须正常退出；任一 panic/错误都作为应用停机失败上抛。
        let adapter_result = self
            .adapter_task
            .await
            .with_context(|| format!("{} Adapter 任务异常退出", self.spec.runtime_name))?;
        adapter_result.map_err(|error| anyhow::anyhow!(error.to_string()))?;
        self.consumer_task
            .await
            .with_context(|| format!("{} Tick 消费任务异常退出", self.spec.runtime_name))?;
        Ok(())
    }
}

/// 受配置和运行期 owner 驱动的活动行情管线集合。
pub(crate) struct MarketPipelineManager {
    status_tx: mpsc::Sender<AdapterStatus>,
    shutdown: CancellationToken,
    market_ingestor: Arc<MarketIngestor>,
    market_store: Arc<MarketStore>,
    cross_ex_routes: Arc<CrossExRouteTable>,
    active: Mutex<HashMap<Route, RunningPipeline>>,
}

impl MarketPipelineManager {
    pub(crate) fn new(
        status_tx: mpsc::Sender<AdapterStatus>,
        shutdown: CancellationToken,
        market_ingestor: Arc<MarketIngestor>,
        market_store: Arc<MarketStore>,
        cross_ex_routes: Arc<CrossExRouteTable>,
    ) -> Self {
        Self {
            status_tx,
            shutdown,
            market_ingestor,
            market_store,
            cross_ex_routes,
            active: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) async fn active_count(&self) -> usize {
        self.active.lock().await.len()
    }

    pub(crate) async fn fetch_instrument_metadata(
        &self,
        subscription: &Subscription,
    ) -> Result<InstrumentMetadata> {
        let (adapter, _) = self.create_adapter((subscription.venue, subscription.market_type))?;
        tokio::select! {
            () = self.shutdown.cancelled() => anyhow::bail!("market service stopped"),
            result = tokio::time::timeout(std::time::Duration::from_secs(10), adapter.fetch_instrument_metadata(subscription)) => {
                result.context("instrument metadata timed out")?.map_err(anyhow::Error::from_boxed)
            }
        }
    }

    /// 停机时先通知所有活动 Adapter，再逐条等待 Producer/Consumer 排空。
    pub(crate) async fn shutdown_all(&self) -> Result<()> {
        let pipelines = {
            let mut active = self.active.lock().await;
            active
                .drain()
                .map(|(_, pipeline)| pipeline)
                .collect::<Vec<_>>()
        };
        for pipeline in &pipelines {
            pipeline.shutdown().await;
        }
        for pipeline in pipelines {
            pipeline.join().await?;
        }
        Ok(())
    }

    async fn start_route(
        &self,
        route: Route,
        desired: HashSet<Subscription>,
    ) -> Result<RunningPipeline> {
        let (adapter, spec) = self.create_adapter(route)?;
        start_pipeline(
            adapter,
            spec,
            InitialPipelineState {
                subscriptions: desired,
            },
            &self.shutdown,
            Arc::clone(&self.market_ingestor),
            Arc::clone(&self.market_store),
            Arc::clone(&self.cross_ex_routes),
        )
        .await
    }

    /// 统一通过产品工厂和管线规格创建公开行情端口。
    fn create_adapter(
        &self,
        route: Route,
    ) -> Result<(Arc<dyn MarketDataAdapter>, &'static PipelineSpec)> {
        let Some(product) = crate::venue_registry::product_module(route.0, route.1) else {
            return unsupported_route(route);
        };
        if !product.capabilities().market_data {
            return unsupported_route(route);
        }
        let spec = PIPELINES
            .iter()
            .find(|spec| (spec.venue, spec.market_type) == route)
            .with_context(|| format!("missing pipeline spec for {}", product.runtime_name()))?;
        let Some(adapter) = product.market_data(arb_ports::venue_module::MarketDataContext {
            status: self.status_tx.clone(),
            scan_instruments: (route.0 == Venue::GateCrossEx)
                .then(|| self.cross_ex_routes.scan_receiver(route.1)),
        }) else {
            return unsupported_route(route);
        };
        Ok((adapter, spec))
    }
}

#[async_trait]
impl arb_ports::FundingQuotePort for MarketPipelineManager {
    async fn fetch_funding_quote(
        &self,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<arb_domain::FundingRateQuote>> {
        let request = if subscription.venue == Venue::GateCrossEx {
            let Some(native) = self.cross_ex_routes.native_subscription(subscription) else {
                return Ok(None);
            };
            native
        } else {
            subscription.clone()
        };
        let (adapter, _) = self.create_adapter((request.venue, request.market_type))?;
        tokio::select! {
            () = self.shutdown.cancelled() => anyhow::bail!("market service stopped"),
            result = tokio::time::timeout(std::time::Duration::from_secs(10), adapter.fetch_funding_quote(&request, target_ns)) => {
                result.context("funding history timed out")?.map_err(anyhow::Error::from_boxed)
            }
        }
    }
}

fn unsupported_route<T>(route: Route) -> Result<T> {
    anyhow::bail!("尚未支持行情管线 {}:{}", route.0.as_str(), route.1.as_str())
}

#[async_trait]
impl MarketPipelineControl for MarketPipelineManager {
    fn supports(&self, route: Route) -> bool {
        PIPELINES
            .iter()
            .any(|spec| (spec.venue, spec.market_type) == route)
    }

    async fn reconcile(&self, route: Route, desired: HashSet<Subscription>) -> Result<()> {
        let should_run = !desired.is_empty();
        let mut active = self.active.lock().await;
        if should_run {
            if let Some(pipeline) = active.get(&route) {
                pipeline.set_desired(desired).await?;
            } else {
                let pipeline = self.start_route(route, desired).await?;
                tracing::info!(
                    venue = route.0.as_str(),
                    market_type = route.1.as_str(),
                    "行情管线已经按需启动"
                );
                active.insert(route, pipeline);
            }
            return Ok(());
        }

        let Some(pipeline) = active.remove(&route) else {
            return Ok(());
        };
        let desired_result = pipeline.set_desired(HashSet::new()).await;
        pipeline.shutdown().await;
        drop(active);
        let join_result = pipeline.join().await;
        join_result?;
        desired_result?;
        tracing::info!(
            venue = route.0.as_str(),
            market_type = route.1.as_str(),
            "行情管线已停止：当前没有任何 owner"
        );
        Ok(())
    }
}

/// 核对身份并取得唯一 Receiver，提交初始订阅，再启动同受全局取消控制的两个任务。
/// App 持有两者的句柄，停机先请求 Producer 退出，再等待 Consumer 排空。
async fn start_pipeline(
    adapter: Arc<dyn MarketDataAdapter>,
    spec: &'static PipelineSpec,
    initial: InitialPipelineState,
    shutdown: &CancellationToken,
    market_ingestor: Arc<MarketIngestor>,
    market_store: Arc<MarketStore>,
    cross_ex_routes: Arc<CrossExRouteTable>,
) -> Result<RunningPipeline> {
    // 在启动任务前核对代码契约，防止复制装配行时把 Adapter 接到错误的市场身份。
    anyhow::ensure!(
        adapter.venue() == spec.venue && adapter.market_type() == spec.market_type,
        "{} Adapter 市场身份与 PipelineSpec 不一致",
        spec.runtime_name
    );

    let receiver = adapter
        .take_realtime_receiver()
        .ok_or_else(|| anyhow::anyhow!("{} 实时队列已经被其他消费者取走", spec.runtime_name))?;
    // Receiver 只能取得一次；Producer 和 Consumer 分离为两个 task，共享全局取消信号。
    let (command_tx, command_rx) = mpsc::channel(32);
    // 先把初始快照放入尚未启动的 Receiver，再启动外部任务，避免空订阅窗口。
    command_tx
        .send(AdapterCommand::SetDesiredSubscriptions {
            subscriptions: initial.subscriptions,
        })
        .await?;
    let adapter_task = tokio::spawn(adapter.run(
        command_rx,
        Arc::clone(&market_store) as Arc<dyn arb_ports::MarketStoreWriter>,
        shutdown.clone(),
    ));
    let consumer_task = if matches!(
        spec.venue,
        arb_domain::Venue::Binance | arb_domain::Venue::Okx
    ) {
        tokio::spawn(consume_validated_ticks(
            receiver,
            market_ingestor,
            cross_ex_routes,
            shutdown.clone(),
            market_store,
            spec.venue,
            spec.market_type,
        ))
    } else {
        tokio::spawn(consume_ticks(
            receiver,
            market_ingestor,
            cross_ex_routes,
            shutdown.clone(),
        ))
    };

    Ok(RunningPipeline {
        spec,
        command_tx,
        adapter_task,
        consumer_task,
    })
}

#[async_trait::async_trait]
impl arb_ports::ControlMarketQuery for MarketPipelineManager {
    async fn fetch_rest_snapshot(
        &self,
        subscription: &Subscription,
    ) -> Result<(InstrumentMetadata, rust_decimal::Decimal)> {
        let (adapter, _) = self.create_adapter((subscription.venue, subscription.market_type))?;
        // This control-plane read neither acquires an active-pipeline lock nor starts producers.
        tokio::select! {
            () = self.shutdown.cancelled() => anyhow::bail!("market service stopped"),
            result = tokio::time::timeout(std::time::Duration::from_secs(10), adapter.fetch_rest_snapshot(subscription)) => {
                result.context("REST snapshot timed out")?.map_err(|error| anyhow::anyhow!(error.to_string()))
            }
        }
    }

    async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>> {
        let (adapter, _) = self.create_adapter((subscription.venue, subscription.market_type))?;
        // A read-only history request owns only this future; cancellation never affects live feeds.
        tokio::select! {
            () = self.shutdown.cancelled() => anyhow::bail!("market service stopped"),
            result = arb_venue_registry::read_minute_candles(adapter.as_ref(), subscription, from_ns, to_ns) => result,
        }
    }

    fn native_history_subscription(&self, subscription: &Subscription) -> Option<Subscription> {
        self.cross_ex_routes.native_subscription(subscription)
    }

    /// Reads public premium-index or settled-funding history for a chart window.
    /// `CrossEx` products reuse their native exchange contract, as funding quotes do.
    async fn fetch_rate_history(
        &self,
        subscription: &Subscription,
        kind: arb_ports::RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::HistoricalRatePoint>> {
        let request = if subscription.venue == Venue::GateCrossEx {
            self.native_history_subscription(subscription)
                .ok_or_else(|| anyhow::Error::new(arb_ports::RateHistoryUnsupported(kind)))?
        } else {
            subscription.clone()
        };
        let (adapter, _) = self.create_adapter((request.venue, request.market_type))?;
        // Same isolation as minute history: only this future owns the request.
        tokio::select! {
            () = self.shutdown.cancelled() => anyhow::bail!("market service stopped"),
            result = arb_venue_registry::read_rate_history(adapter.as_ref(), &request, kind, from_ns, to_ns) => result,
        }
    }
}

#[cfg(test)]
mod catalog_tests;

#[cfg(test)]
mod public_smoke;

#[cfg(test)]
mod tests {
    use super::*;
    use arb_engine_core::{MarketChangeHub, TickStore};

    #[test]
    fn every_pipeline_uses_the_registered_product_factory() {
        let (status, _receiver) = mpsc::channel(1);
        let manager = MarketPipelineManager::new(
            status,
            CancellationToken::new(),
            Arc::new(MarketIngestor::new(
                Arc::new(TickStore::new()),
                Arc::new(MarketChangeHub::new()),
            )),
            Arc::new(MarketStore::new()),
            Arc::new(CrossExRouteTable::new()),
        );
        for expected in &PIPELINES {
            let route = (expected.venue, expected.market_type);
            let (adapter, spec) = manager.create_adapter(route).unwrap();
            assert_eq!((adapter.venue(), adapter.market_type()), route);
            assert_eq!((spec.venue, spec.market_type), route);
            assert_eq!(spec.runtime_name, expected.runtime_name);
        }
    }

    #[tokio::test]
    async fn checked_in_empty_startup_config_starts_no_pipeline() {
        use crate::config::MarketDataConfig;
        use arb_engine_core::SubscriptionRegistry;

        let (status, _receiver) = mpsc::channel(1);
        let ticks = Arc::new(TickStore::new());
        let changes = Arc::new(MarketChangeHub::new());
        let markets = Arc::new(MarketStore::new());
        let manager = Arc::new(MarketPipelineManager::new(
            status,
            CancellationToken::new(),
            Arc::new(MarketIngestor::new(ticks.clone(), changes.clone())),
            markets.clone(),
            Arc::new(CrossExRouteTable::new()),
        ));
        let registry = SubscriptionRegistry::new(
            PIPELINES.iter().map(|spec| (spec.venue, spec.market_type)),
            manager.clone(),
            ticks,
            changes,
            markets,
        )
        .unwrap();
        let config =
            MarketDataConfig::from_slice_for_test(include_bytes!("../../../configs/markets.json"))
                .unwrap();

        let configured_routes = registry
            .replace_configured(config.subscriptions_by_route())
            .await
            .unwrap();

        assert_eq!(config.market_count(), 0);
        assert_eq!(configured_routes, 0);
        assert_eq!(manager.active_count().await, 0);
    }
}
