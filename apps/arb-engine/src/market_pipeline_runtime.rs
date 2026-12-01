//! 生产行情 Adapter 工厂、按需管线生命周期与统一实时消费路径。
//!
//! `MarketPipelineManager` 把受支持的 `PipelineSpec` 映射到具体 Adapter，并根据 configured、
//! watched owner 的合并结果启动、更新或停止物理路由。每条活动管线严格拥有一个
//! Producer 和一个 Consumer，所有帧都经共享 `MarketIngestor` 提交。这里不解析交易所消息、
//! 不决定订阅 owner，也不保存业务行情历史。规则、表单、分钟历史与溢价/已结算费率历史的一次性 REST 查询复用此工厂，但不启动物理管线。

use crate::{
    architecture_contract::{
        BINANCE_CROSS_MARGIN_PIPELINE, BINANCE_FUTURES_PIPELINE, BINANCE_SPOT_PIPELINE,
        BINANCE_STOCK_PIPELINE, BITGET_FUTURES_PIPELINE, BITGET_SPOT_PIPELINE,
        BYBIT_FUTURES_PIPELINE, BYBIT_SPOT_PIPELINE, GATE_CROSSEX_FUTURES_PIPELINE,
        GATE_CROSSEX_SPOT_PIPELINE, GATE_FUTURES_PIPELINE, GATE_SPOT_PIPELINE, GATE_STOCK_PIPELINE,
        HYPERLIQUID_FUTURES_PIPELINE, HYPERLIQUID_SPOT_PIPELINE, KRAKEN_FUTURES_PIPELINE,
        KRAKEN_SPOT_PIPELINE, OKX_CROSS_MARGIN_PIPELINE, OKX_PIPELINE, OKX_SPOT_PIPELINE,
        PIPELINES, PipelineSpec,
    },
    subscription_registry::{MarketPipelineControl, Route},
};
use adapter_binance::{
    BinanceCrossMarginMarketDataAdapter, BinanceSpotMarketDataAdapter,
    BinanceUsdmFuturesMarketDataAdapter,
};
use adapter_gate::CrossExRouteTable;
use adapter_okx::{
    OkxSwapMarketDataAdapter, new_cross_margin_market_data_adapter as new_okx_cross_margin_adapter,
    new_spot_market_data_adapter as new_okx_spot_adapter,
};
use anyhow::{Context, Result};
use arb_domain::{InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue};
use arb_engine_core::{MarketIngestor, MarketStore};
use arb_ports::{AdapterCommand, AdapterStatus, MarketDataAdapter};
use async_trait::async_trait;
use std::{collections::HashMap, collections::HashSet, error::Error, sync::Arc};
use tokio::{sync::Mutex, sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

type AdapterRunResult = std::result::Result<(), Box<dyn Error + Send + Sync>>;

struct InitialPipelineState {
    subscriptions: HashSet<Subscription>,
}

macro_rules! adapter {
    ($value:expr, $spec:expr) => {
        (Arc::new($value) as Arc<dyn MarketDataAdapter>, &$spec)
    };
}

/// 一条物理行情管线的应用级生命周期：一个 Adapter Producer 和唯一实时 Consumer。
pub(crate) struct RunningPipeline {
    spec: &'static PipelineSpec,
    command_tx: mpsc::Sender<AdapterCommand>,
    adapter_task: JoinHandle<AdapterRunResult>,
    consumer_task: JoinHandle<Result<()>>,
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
            .with_context(|| format!("{} Tick 消费任务异常退出", self.spec.runtime_name))??;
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

    pub(crate) async fn fetch_rest_snapshot(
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

    pub(crate) async fn fetch_funding_quote(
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

    pub(crate) async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>> {
        let (adapter, _) = self.create_adapter((subscription.venue, subscription.market_type))?;
        // A read-only history request owns only this future; cancellation never affects live feeds.
        tokio::select! {
            () = self.shutdown.cancelled() => anyhow::bail!("market service stopped"),
            result = tokio::time::timeout(std::time::Duration::from_secs(30), adapter.fetch_minute_candles(subscription, from_ns, to_ns)) => {
                result.context("minute history timed out")?.map_err(|error| anyhow::anyhow!(error.to_string()))
            }
        }
    }

    /// Reads public premium-index or settled-funding history for a chart window.
    /// `CrossEx` products reuse their native exchange contract, as funding quotes do.
    pub(crate) async fn fetch_rate_history(
        &self,
        subscription: &Subscription,
        kind: arb_ports::RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::HistoricalRatePoint>> {
        let request = if subscription.venue == Venue::GateCrossEx {
            self.cross_ex_routes
                .native_subscription(subscription)
                .ok_or_else(|| anyhow::Error::new(arb_ports::RateHistoryUnsupported(kind)))?
        } else {
            subscription.clone()
        };
        let (adapter, _) = self.create_adapter((request.venue, request.market_type))?;
        // Same isolation as minute history: only this future owns the request.
        tokio::select! {
            () = self.shutdown.cancelled() => anyhow::bail!("market service stopped"),
            result = tokio::time::timeout(std::time::Duration::from_secs(30), adapter.fetch_rate_history(&request, kind, from_ns, to_ns)) => {
                result.context("rate history timed out")?.map_err(anyhow::Error::from_boxed)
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

    /// 集中维护受支持路由到具体 Adapter 工厂的唯一映射。
    fn create_adapter(
        &self,
        route: Route,
    ) -> Result<(Arc<dyn MarketDataAdapter>, &'static PipelineSpec)> {
        let status = self.status_tx.clone();
        if let Some(product) = crate::venue_registry::product_module(route.0, route.1) {
            let spec = PIPELINES
                .iter()
                .find(|spec| (spec.venue, spec.market_type) == route)
                .with_context(|| format!("missing pipeline spec for {}", product.runtime_name()))?;
            let Some(adapter) = product.market_data(arb_ports::venue_module::MarketDataContext {
                status,
                scan_instruments: (route.0 == Venue::GateCrossEx)
                    .then(|| self.cross_ex_routes.scan_receiver(route.1)),
            }) else {
                return unsupported_route(route);
            };
            return Ok((adapter, spec));
        }
        self.create_legacy_adapter(route, status)
    }

    fn create_legacy_adapter(
        &self,
        route: Route,
        status: mpsc::Sender<AdapterStatus>,
    ) -> Result<(Arc<dyn MarketDataAdapter>, &'static PipelineSpec)> {
        let adapter = match route {
            (Venue::Okx, MarketType::Swap) => {
                adapter!(OkxSwapMarketDataAdapter::new(status), OKX_PIPELINE)
            }
            (Venue::Okx, MarketType::Spot) => {
                adapter!(new_okx_spot_adapter(status), OKX_SPOT_PIPELINE)
            }
            (Venue::Okx, MarketType::CrossMargin) => adapter!(
                new_okx_cross_margin_adapter(status),
                OKX_CROSS_MARGIN_PIPELINE
            ),
            (Venue::Binance, MarketType::Spot) => {
                adapter!(
                    BinanceSpotMarketDataAdapter::new(status),
                    BINANCE_SPOT_PIPELINE
                )
            }
            (Venue::Binance, MarketType::CrossMargin) => adapter!(
                BinanceCrossMarginMarketDataAdapter::new(status),
                BINANCE_CROSS_MARGIN_PIPELINE
            ),
            (Venue::Binance, MarketType::UsdmFutures) => adapter!(
                BinanceUsdmFuturesMarketDataAdapter::new(status),
                BINANCE_FUTURES_PIPELINE
            ),
            (Venue::Binance, MarketType::Stock) => adapter!(
                adapter_binance::new_stock_market_data_adapter(status),
                BINANCE_STOCK_PIPELINE
            ),
            (Venue::Bybit, MarketType::Futures) => adapter!(
                adapter_bybit::new_futures_market_data_adapter(status),
                BYBIT_FUTURES_PIPELINE
            ),
            (Venue::Bybit, MarketType::Spot) => adapter!(
                adapter_bybit::new_spot_market_data_adapter(status),
                BYBIT_SPOT_PIPELINE
            ),
            (Venue::Bitget, MarketType::Futures) => adapter!(
                adapter_bitget::new_futures_market_data_adapter(status),
                BITGET_FUTURES_PIPELINE
            ),
            (Venue::Bitget, MarketType::Spot) => adapter!(
                adapter_bitget::new_spot_market_data_adapter(status),
                BITGET_SPOT_PIPELINE
            ),
            (Venue::Gate, MarketType::Futures) => adapter!(
                adapter_gate::new_futures_market_data_adapter(status),
                GATE_FUTURES_PIPELINE
            ),
            (Venue::Gate, MarketType::Spot) => {
                adapter!(
                    adapter_gate::new_spot_market_data_adapter(status),
                    GATE_SPOT_PIPELINE
                )
            }
            (Venue::Gate, MarketType::Stock) => adapter!(
                adapter_gate::new_stock_market_data_adapter(status),
                GATE_STOCK_PIPELINE
            ),
            (Venue::GateCrossEx, MarketType::Futures) => adapter!(
                adapter_gate::new_cross_ex_futures_market_data_adapter_with_scan(
                    status,
                    self.cross_ex_routes.scan_receiver(MarketType::Futures),
                ),
                GATE_CROSSEX_FUTURES_PIPELINE
            ),
            (Venue::GateCrossEx, MarketType::Spot) => adapter!(
                adapter_gate::new_cross_ex_spot_market_data_adapter_with_scan(
                    status,
                    self.cross_ex_routes.scan_receiver(MarketType::Spot),
                ),
                GATE_CROSSEX_SPOT_PIPELINE
            ),
            (Venue::Hyperliquid, MarketType::Futures) => adapter!(
                adapter_hyperliquid::new_futures_market_data_adapter(status),
                HYPERLIQUID_FUTURES_PIPELINE
            ),
            (Venue::Hyperliquid, MarketType::Spot) => adapter!(
                adapter_hyperliquid::new_spot_market_data_adapter(status),
                HYPERLIQUID_SPOT_PIPELINE
            ),
            (Venue::Kraken, MarketType::Futures) => adapter!(
                adapter_kraken::new_futures_market_data_adapter(status),
                KRAKEN_FUTURES_PIPELINE
            ),
            (Venue::Kraken, MarketType::Spot) => adapter!(
                adapter_kraken::new_spot_market_data_adapter(status),
                KRAKEN_SPOT_PIPELINE
            ),
            _ => return unsupported_route(route),
        };
        Ok(adapter)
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
    let adapter_task = tokio::spawn(adapter.run(command_rx, market_store, shutdown.clone()));
    let consumer_task = tokio::spawn(consume_ticks(
        receiver,
        market_ingestor,
        cross_ex_routes,
        shutdown.clone(),
    ));

    Ok(RunningPipeline {
        spec,
        command_tx,
        adapter_task,
        consumer_task,
    })
}

/// 消费一条物理管线的定长实时帧，并通过统一 Ingestor 执行“先 Store、后通知”。
async fn consume_ticks(
    mut receiver: mpsc::Receiver<MarketFrame>,
    ingestor: Arc<MarketIngestor>,
    cross_ex_routes: Arc<CrossExRouteTable>,
    shutdown: CancellationToken,
) -> Result<()> {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                // 停止接纳新帧，再应用所有已经成功提交到队列的帧，保留正常退出的排空语义。
                receiver.close();
                while let Some(frame) = receiver.recv().await {
                    ingest_with_cross_ex_routes(&ingestor, &cross_ex_routes, frame).await;
                }
                break;
            },
            result = receiver.recv() => match result {
                Some(frame) => {
                    ingest_with_cross_ex_routes(&ingestor, &cross_ex_routes, frame).await;
                }
                None => break,
            }
        }
    }

    Ok(())
}

async fn ingest_with_cross_ex_routes(
    ingestor: &MarketIngestor,
    cross_ex_routes: &CrossExRouteTable,
    frame: MarketFrame,
) {
    let derived = cross_ex_routes.route(frame);
    let _ = ingestor.handle(frame).await;
    for frame in derived {
        let _ = ingestor.handle(frame).await;
    }
}

#[cfg(test)]
mod public_smoke;

#[cfg(test)]
mod tests {
    use super::*;
    use arb_engine_core::{MarketChangeHub, TickStore};

    #[test]
    fn aster_market_routes_are_exclusive_to_the_registry() {
        let (status, _receiver) = mpsc::channel(1);
        let manager = MarketPipelineManager::new(
            status.clone(),
            CancellationToken::new(),
            Arc::new(MarketIngestor::new(
                Arc::new(TickStore::new()),
                Arc::new(MarketChangeHub::new()),
            )),
            Arc::new(MarketStore::new()),
            Arc::new(CrossExRouteTable::new()),
        );
        for market in [MarketType::Spot, MarketType::Futures] {
            let route = (Venue::Aster, market);
            let (adapter, spec) = manager.create_adapter(route).unwrap();
            assert_eq!((adapter.venue(), adapter.market_type()), route);
            assert_eq!((spec.venue, spec.market_type), route);
            assert!(
                manager
                    .create_legacy_adapter(route, status.clone())
                    .is_err()
            );
        }
    }
}
