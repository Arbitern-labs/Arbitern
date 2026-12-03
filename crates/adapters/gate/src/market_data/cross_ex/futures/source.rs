//! 将 Gate `CrossEx` Futures 公共 watched/scanned WS 接入 `PollingAdapter` 市场数据契约。
//! 输入应用订阅和路由扫描 receiver，输出 Futures `MarketFrame`，并通过 REST 获取 `CrossEx` 元数据。
//! 本模块不处理账户认证、订单执行，也不自行决定 `CrossEx` 的上游路由规则。
//!

use crate::{
    market_data::cross_ex::session::run_cross_ex_public_market,
    market_data::shared::metadata::parse_cross_ex_metadata,
};
use adapter_polling::{
    LifecycleReporter, PollGroup, PollingAdapter, PublicMarketSource, SourceError,
};
use arb_domain::{InstrumentMetadata, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashSet;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
pub type GateCrossExFuturesMarketDataAdapter = PollingAdapter<GateCrossExFuturesSource>;
#[must_use]
pub fn new(s: mpsc::Sender<AdapterStatus>) -> GateCrossExFuturesMarketDataAdapter {
    let (_scan_tx, scan_rx) = watch::channel(HashSet::new());
    new_with_scan(s, scan_rx)
}

#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn new_with_scan(
    status: mpsc::Sender<AdapterStatus>,
    scan_rx: watch::Receiver<HashSet<String>>,
) -> GateCrossExFuturesMarketDataAdapter {
    PollingAdapter::new(GateCrossExFuturesSource { scan_rx }, status)
}

pub struct GateCrossExFuturesSource {
    scan_rx: watch::Receiver<HashSet<String>>,
}
#[async_trait]
impl PublicMarketSource for GateCrossExFuturesSource {
    fn venue(&self) -> Venue {
        Venue::GateCrossEx
    }
    fn market_type(&self) -> MarketType {
        MarketType::Futures
    }
    fn source_name(&self) -> &'static str {
        "Gate CrossEx routed upstream tickers + watched/scanned public WS"
    }
    fn capability_warnings(&self) -> &'static [&'static str] {
        &["Gate CrossEx funding upper/lower bounds are not published; those ticks remain absent"]
    }
    fn has_realtime_stream(&self) -> bool {
        true
    }
    fn has_watched_poll(&self, _group: PollGroup) -> bool {
        false
    }
    async fn stream(
        &self,
        desired_rx: watch::Receiver<HashSet<Subscription>>,
        market_tx: mpsc::Sender<MarketFrame>,
        lifecycle: LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        Box::pin(run_cross_ex_public_market(
            MarketType::Futures,
            desired_rx,
            self.scan_rx.clone(),
            market_tx,
            lifecycle,
            shutdown,
        ))
        .await
    }
    async fn poll(
        &self,
        client: &Client,
        subscriptions: &HashSet<Subscription>,
        received: i64,
        _group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError> {
        let _ = (client, subscriptions, received);
        Ok(Vec::new())
    }
    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<InstrumentMetadata, SourceError> {
        let text = client
            .get("https://api.gateio.ws/api/v4/crossex/rule/symbols")
            .query(&[("symbols", subscription.instrument.as_str())])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_cross_ex_metadata(
            &text,
            MarketType::Futures,
            &subscription.instrument,
            received,
        )
        .map_err(crate::market_data::shared::metadata::GateMetadataError::into_source_error)
    }
}
