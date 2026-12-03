//! 将 Gate Stock 的 watched orderbook WS 与 REST 元数据接入 `PollingAdapter`。
//! 输入已选股票订阅，输出对应 WS 双边价格帧和 REST 元数据；上游不提供盘口数量。
//! 本模块不执行全市场扫描，也不处理账户认证、订单执行或股票交易规则缓存。
//!

use super::ws::{GateStreamProfile, run_public_stream};
use crate::market_data::shared::metadata::parse_stock_metadata;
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
pub type GateStockMarketDataAdapter = PollingAdapter<GateStockSource>;
#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> GateStockMarketDataAdapter {
    PollingAdapter::new(GateStockSource, status)
}
pub struct GateStockSource;

#[async_trait]
impl PublicMarketSource for GateStockSource {
    fn venue(&self) -> Venue {
        Venue::Gate
    }
    fn market_type(&self) -> MarketType {
        MarketType::Stock
    }
    fn source_name(&self) -> &'static str {
        "Gate Stock public WS stock.orderbooks"
    }
    fn capability_warnings(&self) -> &'static [&'static str] {
        &[
            "Gate Stock public orderbook exposes best prices without quantities; execution BBO remains unavailable",
        ]
    }
    fn has_watched_poll(&self, _group: PollGroup) -> bool {
        false
    }
    fn has_auxiliary_fields(&self) -> bool {
        false
    }
    fn has_realtime_stream(&self) -> bool {
        true
    }
    async fn stream(
        &self,
        desired_rx: watch::Receiver<HashSet<Subscription>>,
        market_tx: mpsc::Sender<MarketFrame>,
        lifecycle: LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        run_public_stream(
            GateStreamProfile::StockOrderbook,
            desired_rx,
            market_tx,
            lifecycle,
            shutdown,
        )
        .await
    }
    async fn poll(
        &self,
        _client: &Client,
        _subscriptions: &HashSet<Subscription>,
        _received: i64,
        _group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError> {
        Ok(Vec::new())
    }
    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<InstrumentMetadata, SourceError> {
        let text = client
            .get("https://api.gateio.ws/api/v4/stock/symbols/detail")
            .query(&[
                ("exchange", "us"),
                ("page", "1"),
                ("page_size", "500"),
                ("symbols", subscription.instrument.as_str()),
            ])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_stock_metadata(&text, &subscription.instrument, received)
            .map_err(crate::market_data::shared::metadata::GateMetadataError::into_source_error)
    }
}
