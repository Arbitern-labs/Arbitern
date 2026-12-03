//! 定义 Hyperliquid Spot 公共行情 Source，读取 watched spot context、中间价和产品元数据。
//! 输出行情/现货规则、表单 REST 成交价与闭合分钟 K 线；轮询和队列由 `PollingAdapter` 管理，账户和订单不在此模块。

use crate::market_data::shared::{
    metadata::parse_metadata,
    public_market::{
        PublicMarketProfile, fetch_minute_candles, fetch_rest_price, info_body, post_info,
        run_public_market,
    },
};
use adapter_polling::{PollGroup, PollingAdapter, PublicMarketSource, SourceError};
use arb_domain::{InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashSet;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
pub type HyperliquidSpotMarketDataAdapter = PollingAdapter<HyperliquidSpotSource>;
#[must_use]
pub fn new(s: mpsc::Sender<AdapterStatus>) -> HyperliquidSpotMarketDataAdapter {
    PollingAdapter::new(HyperliquidSpotSource::new(), s)
}

pub struct HyperliquidSpotSource {
    profile: PublicMarketProfile,
}

impl HyperliquidSpotSource {
    fn new() -> Self {
        Self {
            profile: PublicMarketProfile::new(MarketType::Spot),
        }
    }
}
#[async_trait]
impl PublicMarketSource for HyperliquidSpotSource {
    fn venue(&self) -> Venue {
        Venue::Hyperliquid
    }
    fn market_type(&self) -> MarketType {
        MarketType::Spot
    }
    fn source_name(&self) -> &'static str {
        "Hyperliquid watched WS l2Book + REST spotMetaAndAssetCtxs"
    }
    fn has_watched_poll(&self, _group: PollGroup) -> bool {
        false
    }
    fn has_realtime_stream(&self) -> bool {
        true
    }
    async fn fetch_rest_price(
        &self,
        client: &Client,
        subscription: &Subscription,
        _received: i64,
    ) -> Result<rust_decimal::Decimal, SourceError> {
        fetch_rest_price(client, &subscription.instrument).await
    }
    async fn fetch_minute_candles(
        &self,
        client: &Client,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, SourceError> {
        if subscription.venue != Venue::Hyperliquid || subscription.market_type != MarketType::Spot
        {
            return Err("Hyperliquid spot candle route mismatch".into());
        }
        fetch_minute_candles(client, &subscription.instrument, from_ns, to_ns).await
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
    async fn stream(
        &self,
        desired_rx: watch::Receiver<HashSet<Subscription>>,
        market_tx: mpsc::Sender<MarketFrame>,
        lifecycle: adapter_polling::LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        Box::pin(run_public_market(
            self.profile.clone(),
            desired_rx,
            market_tx,
            lifecycle,
            shutdown,
        ))
        .await
    }
    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<InstrumentMetadata, SourceError> {
        let text = post_info(client, info_body("spotMetaAndAssetCtxs", None)).await?;
        parse_metadata(&text, MarketType::Spot, &subscription.instrument, received)
            .map_err(super::super::shared::metadata::HyperliquidMetadataError::into_poll_error)
    }
}
