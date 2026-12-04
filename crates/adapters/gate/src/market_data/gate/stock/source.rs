//! 将 Gate Stock 的 watched orderbook WS 与 REST 元数据接入 `PollingAdapter`。
//! 输入已选股票订阅，输出对应 WS 四字段 BBO 和 REST 元数据。
//! 本模块不执行全市场扫描，也不处理账户认证或订单执行。
//!

use super::ws::run_public_stream;
use crate::market_data::shared::metadata::parse_stock_metadata;
use adapter_polling::{
    LifecycleReporter, PollGroup, PollingAdapter, PublicMarketSource, SourceError,
};
use arb_domain::{InstrumentMetadata, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet},
    sync::RwLock,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio_util::sync::CancellationToken;
pub type GateStockMarketDataAdapter = PollingAdapter<GateStockSource>;
#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> GateStockMarketDataAdapter {
    PollingAdapter::new(GateStockSource::default(), status)
}
#[derive(Default)]
pub struct GateStockSource {
    order_volumes: StockOrderVolumes,
}

/// Shares the reference poller's per-symbol order ceilings with this adapter's WS session.
#[derive(Default)]
pub(super) struct StockOrderVolumes {
    max: RwLock<HashMap<String, Decimal>>,
    pub(super) availability_changed: Notify,
}

impl StockOrderVolumes {
    pub(super) fn get(&self, instrument: &str) -> Option<Decimal> {
        self.max
            .read()
            .expect("stock volumes lock")
            .get(instrument)
            .copied()
    }

    pub(super) fn available(&self, desired: &HashSet<Subscription>) -> HashSet<String> {
        let max = self.max.read().expect("stock volumes lock");
        desired
            .iter()
            .filter(|subscription| max.contains_key(&subscription.instrument))
            .map(|subscription| subscription.instrument.clone())
            .collect()
    }

    fn update(&self, instrument: &str, volume: Option<Decimal>) {
        let mut max = self.max.write().expect("stock volumes lock");
        let availability_changed = match volume.filter(|volume| *volume > Decimal::ZERO) {
            Some(volume) => max.insert(instrument.to_owned(), volume).is_none(),
            None => max.remove(instrument).is_some(),
        };
        drop(max);
        if availability_changed {
            self.availability_changed.notify_one();
        }
    }
}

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
            &self.order_volumes,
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
        let result = fetch_stock_metadata(client, subscription, received).await;
        self.order_volumes.update(
            &subscription.instrument,
            result
                .as_ref()
                .ok()
                .and_then(|metadata| metadata.max_market_quantity),
        );
        result
    }
}

async fn fetch_stock_metadata(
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
