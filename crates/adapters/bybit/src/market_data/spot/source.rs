//! 在 Bybit 行情域通过 `PublicMarketSource` 提供 Spot 的 V5 REST ticker、`orderbook.1` WS
//! BBO 和交易品种元数据；WS 生命周期由共享 public-WS 运行时管理，本模块不认证私有 API 或提交订单。
use crate::market_data::shared::bbo_protocol::BybitBboProtocol;
use crate::market_data::shared::{
    metadata::parse_metadata,
    protocol::{fetch_minute_candles as fetch_history, parse_ticker},
};
use adapter_polling::public_ws::run_bbo_stream;
use adapter_polling::{PollGroup, PollingAdapter, PublicMarketSource, SourceError};
use arb_domain::{InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashSet;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

pub type BybitSpotMarketDataAdapter = PollingAdapter<BybitSpotSource>;

#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> BybitSpotMarketDataAdapter {
    PollingAdapter::new(BybitSpotSource, status)
}

pub struct BybitSpotSource;

#[async_trait]
impl PublicMarketSource for BybitSpotSource {
    fn venue(&self) -> Venue {
        Venue::Bybit
    }
    fn market_type(&self) -> MarketType {
        MarketType::Spot
    }
    fn source_name(&self) -> &'static str {
        "Bybit GET /v5/market/tickers?category=spot"
    }

    fn has_realtime_stream(&self) -> bool {
        true
    }

    async fn stream(
        &self,
        desired_rx: watch::Receiver<HashSet<Subscription>>,
        market_tx: mpsc::Sender<MarketFrame>,
        lifecycle: adapter_polling::LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        run_bbo_stream(
            BybitBboProtocol::new(MarketType::Spot),
            desired_rx,
            market_tx,
            lifecycle,
            shutdown,
        )
        .await
    }

    async fn poll(
        &self,
        client: &Client,
        subscriptions: &HashSet<Subscription>,
        _received: i64,
        _group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError> {
        let mut instruments = subscriptions
            .iter()
            .map(|item| item.instrument.as_str())
            .collect::<Vec<_>>();
        instruments.sort_unstable();
        instruments.dedup();
        let mut output = Vec::new();
        for instrument in instruments {
            let text = client
                .get("https://api.bybit.com/v5/market/tickers")
                .query(&[("category", "spot"), ("symbol", instrument)])
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            let received = adapter_polling::unix_timestamp_ns()?;
            output.extend(parse_ticker(&text, MarketType::Spot, instrument, received)?);
        }
        Ok(output)
    }

    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<InstrumentMetadata, SourceError> {
        let text = client
            .get("https://api.bybit.com/v5/market/instruments-info")
            .query(&[("category", "spot"), ("symbol", &subscription.instrument)])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_metadata(&text, MarketType::Spot, &subscription.instrument, received)
            .map_err(crate::market_data::shared::metadata::BybitMetadataError::into_source_error)
    }

    async fn fetch_minute_candles(
        &self,
        client: &Client,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, SourceError> {
        if subscription.venue != Venue::Bybit
            || subscription.market_type != MarketType::Spot
            || subscription.instrument.is_empty()
        {
            return Err("Bybit Spot minute history route mismatch".into());
        }
        Ok(fetch_history(client, "spot", &subscription.instrument, from_ns, to_ns).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::MarketChannel;

    #[tokio::test]
    #[ignore = "requires live Bybit Spot public WebSocket"]
    async fn public_bbo_smoke_emits_a_complete_positive_frame() {
        let (_desired_tx, desired_rx) = watch::channel(HashSet::from([Subscription {
            venue: Venue::Bybit,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::BestBidAsk,
        }]));
        let (market_tx, mut market_rx) = mpsc::channel(8);
        let (status_tx, _status_rx) = mpsc::channel(8);
        let lifecycle =
            adapter_polling::LifecycleReporter::new(Venue::Bybit, MarketType::Spot, status_tx);
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            BybitSpotSource
                .stream(desired_rx, market_tx, lifecycle, task_shutdown)
                .await
        });
        let frame = tokio::time::timeout(std::time::Duration::from_secs(30), market_rx.recv())
            .await
            .expect("Bybit Spot BBO stream timed out")
            .expect("Bybit Spot BBO stream closed before its first frame");
        shutdown.cancel();
        assert!(task.await.expect("Bybit Spot BBO task panicked").is_ok());
        assert_eq!(frame.values().len(), 4);
        assert!(
            frame
                .values()
                .iter()
                .all(|value| value.value() > rust_decimal::Decimal::ZERO)
        );
    }
}
