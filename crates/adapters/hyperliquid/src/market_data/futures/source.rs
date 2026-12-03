//! 定义 Hyperliquid 永续公共行情 Source，读取 watched Info 数据并接入共享实时流。
//! 输出行情/合约规则、表单 REST 成交价、闭合分钟 K 线与小时级已结算费率/溢价历史；轮询和队列由 `PollingAdapter` 管理，账户和订单不在此模块。

use crate::market_data::shared::protocol::{parse_funding_quote, parse_rate_history};
use crate::market_data::shared::{
    metadata::parse_futures_metadata,
    public_market::{
        PublicMarketProfile, fetch_minute_candles, fetch_rest_price, info_body, post_info,
        run_public_market,
    },
};
use adapter_polling::{PollGroup, PollingAdapter, PublicMarketSource, SourceError};
use arb_domain::{
    FundingRateQuote, InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue,
};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::sync::{Mutex, mpsc, watch};
use tokio_util::sync::CancellationToken;
pub type HyperliquidFuturesMarketDataAdapter = PollingAdapter<HyperliquidFuturesSource>;
#[must_use]
pub fn new(s: mpsc::Sender<AdapterStatus>) -> HyperliquidFuturesMarketDataAdapter {
    PollingAdapter::new(HyperliquidFuturesSource::new(), s)
}

pub struct HyperliquidFuturesSource {
    profile: PublicMarketProfile,
    /// One batch per DEX, not one metadata HTTP request per watched coin.
    metadata: Mutex<HashMap<String, MetadataBatch>>,
}

struct MetadataBatch {
    response: Result<(String, String), String>,
    observed_at_ns: i64,
}

impl MetadataBatch {
    fn is_fresh(&self, now: i64) -> bool {
        now.saturating_sub(self.observed_at_ns)
            < if self.response.is_ok() {
                300_000_000_000
            } else {
                5_000_000_000
            }
    }
}

impl HyperliquidFuturesSource {
    fn new() -> Self {
        Self {
            profile: PublicMarketProfile::new(MarketType::Futures),
            metadata: Mutex::new(HashMap::new()),
        }
    }
}
#[async_trait]
impl PublicMarketSource for HyperliquidFuturesSource {
    fn venue(&self) -> Venue {
        Venue::Hyperliquid
    }
    fn market_type(&self) -> MarketType {
        MarketType::Futures
    }
    fn source_name(&self) -> &'static str {
        "Hyperliquid watched WS l2Book + REST metaAndAssetCtxs"
    }
    fn has_watched_poll(&self, _group: PollGroup) -> bool {
        false
    }
    fn has_realtime_stream(&self) -> bool {
        true
    }
    fn metadata_refresh_interval(&self) -> Option<Duration> {
        Some(Duration::from_secs(300))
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
        if subscription.venue != Venue::Hyperliquid
            || subscription.market_type != MarketType::Futures
        {
            return Err("Hyperliquid futures candle route mismatch".into());
        }
        fetch_minute_candles(client, &subscription.instrument, from_ns, to_ns).await
    }

    async fn fetch_funding_quote(
        &self,
        client: &Client,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<FundingRateQuote>, SourceError> {
        if subscription.venue != Venue::Hyperliquid
            || subscription.market_type != MarketType::Futures
            || subscription.instrument.is_empty()
        {
            return Err("Hyperliquid Futures funding history route mismatch".into());
        }
        let target_millis = target_ns
            .checked_div(1_000_000)
            .ok_or("Hyperliquid funding target timestamp is out of range")?;
        let start_millis = target_millis
            .checked_sub(15_000)
            .ok_or("Hyperliquid funding target timestamp is out of range")?;
        let dex = subscription.instrument.split_once(':').map(|(dex, _)| dex);
        let (funding, contexts) = tokio::try_join!(
            post_info(
                client,
                serde_json::json!({
                    "type": "fundingHistory",
                    "coin": subscription.instrument,
                    "startTime": start_millis,
                }),
            ),
            post_info(client, info_body("metaAndAssetCtxs", dex)),
        )?;
        Ok(parse_funding_quote(
            &funding,
            &contexts,
            &subscription.instrument,
            target_ns,
        )?)
    }

    async fn fetch_rate_history(
        &self,
        client: &Client,
        subscription: &Subscription,
        kind: arb_ports::RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::HistoricalRatePoint>, SourceError> {
        let text = post_info(
            client,
            serde_json::json!({
                "type": "fundingHistory",
                "coin": subscription.instrument,
                "startTime": from_ns / 1_000_000,
                "endTime": to_ns / 1_000_000,
            }),
        )
        .await?;
        let field = match kind {
            arb_ports::RateHistoryKind::PremiumIndex => "premium",
            arb_ports::RateHistoryKind::SettledFunding => "fundingRate",
        };
        Ok(parse_rate_history(&text, &subscription.instrument, field)?)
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
        let dex = subscription.instrument.split_once(':').map(|(dex, _)| dex);
        // An empty cache key identifies the native perpetual market.
        let key = dex.unwrap_or_default().to_owned();
        // ponytail: one source-local lock coalesces batch misses; split per DEX only if it blocks refreshes.
        let mut cache = self.metadata.lock().await;
        cache.retain(|_, batch| batch.is_fresh(received));
        if !cache.contains_key(&key) {
            let response = tokio::try_join!(
                post_info(client, info_body("metaAndAssetCtxs", dex)),
                post_info(client, info_body("spotMetaAndAssetCtxs", None)),
            )
            .map_err(|error| error.to_string());
            // Coalesce failures too: a missing DEX response must not trigger one retry per coin.
            cache.insert(
                key.clone(),
                MetadataBatch {
                    response,
                    observed_at_ns: adapter_polling::unix_timestamp_ns()?,
                },
            );
        }
        let batch = &cache[&key];
        let (text, spot) = batch.response.as_ref().map_err(Clone::clone)?;
        parse_futures_metadata(text, spot, &subscription.instrument, batch.observed_at_ns)
            .map_err(super::super::shared::metadata::HyperliquidMetadataError::into_poll_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_batch_reuse_never_renews_observation_and_failures_have_short_backoff() {
        let batch = MetadataBatch {
            response: Ok(("meta".into(), "spot".into())),
            observed_at_ns: 1,
        };
        assert!(batch.is_fresh(299_000_000_001));
        assert!(!batch.is_fresh(300_000_000_001));
        assert_eq!(batch.observed_at_ns, 1);
        let failed = MetadataBatch {
            response: Err("timeout".into()),
            observed_at_ns: 1,
        };
        assert!(failed.is_fresh(4_000_000_001));
        assert!(!failed.is_fresh(5_000_000_001));
    }
}
