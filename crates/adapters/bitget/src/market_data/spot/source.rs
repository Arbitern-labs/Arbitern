//! 在 Bitget 行情域通过 `PublicMarketSource` 提供 Spot 的 REST 行情、BBO WebSocket 和交易品种元数据。
//! REST 轮询与 WebSocket 运行时传入订阅并输出归一化行情帧；协议编解码由共享产品协议负责。
//! 本模块不认证私有 API、不写入 Store、不提交订单，也不拥有 Adapter 的外层生命周期。
use crate::market_data::shared::{
    bbo_protocol::BitgetBboProtocol,
    metadata::parse_metadata,
    protocol::{fetch_minute_candles as fetch_history, parse_spot_ticker},
};
use adapter_polling::{
    LifecycleReporter, PollGroup, PollingAdapter, PublicMarketSource, SourceError,
};
use arb_domain::{InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashSet;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

pub type BitgetSpotMarketDataAdapter = PollingAdapter<BitgetSpotSource>;
#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> BitgetSpotMarketDataAdapter {
    PollingAdapter::new(BitgetSpotSource, status)
}
pub struct BitgetSpotSource;

#[async_trait]
impl PublicMarketSource for BitgetSpotSource {
    fn venue(&self) -> Venue {
        Venue::Bitget
    }
    fn market_type(&self) -> MarketType {
        MarketType::Spot
    }
    fn source_name(&self) -> &'static str {
        "Bitget v3 books1 BBO WS + GET /api/v2/spot/market/tickers"
    }
    fn has_realtime_stream(&self) -> bool {
        true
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
            let ticker = client
                .get("https://api.bitget.com/api/v2/spot/market/tickers")
                .query(&[("symbol", instrument)])
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            let received = adapter_polling::unix_timestamp_ns()?;
            output.extend(parse_spot_ticker(&ticker, instrument, received)?);
        }
        Ok(output)
    }
    async fn stream(
        &self,
        desired_rx: watch::Receiver<HashSet<Subscription>>,
        market_tx: mpsc::Sender<MarketFrame>,
        lifecycle: LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        adapter_polling::public_ws::run_bbo_stream(
            BitgetBboProtocol::new(MarketType::Spot),
            desired_rx,
            market_tx,
            lifecycle,
            shutdown,
        )
        .await
    }
    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<InstrumentMetadata, SourceError> {
        let text = client
            .get("https://api.bitget.com/api/v3/market/instruments")
            .query(&[
                ("category", "SPOT"),
                ("symbol", subscription.instrument.as_str()),
            ])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_metadata(&text, MarketType::Spot, &subscription.instrument, received)
            .map_err(crate::market_data::shared::metadata::BitgetMetadataError::into_source_error)
    }

    async fn fetch_minute_candles(
        &self,
        client: &Client,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, SourceError> {
        if subscription.venue != Venue::Bitget
            || subscription.market_type != MarketType::Spot
            || subscription.instrument.is_empty()
        {
            return Err("Bitget Spot minute history route mismatch".into());
        }
        Ok(fetch_history(client, "SPOT", &subscription.instrument, from_ns, to_ns).await?)
    }
}

#[cfg(test)]
mod smoke_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires Bitget public WebSocket access"]
    async fn public_bbo_smoke() {
        let subscription = Subscription {
            venue: Venue::Bitget,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".to_owned(),
            channel: arb_domain::MarketChannel::BestBidAsk,
        };
        let (_desired_tx, desired_rx) = watch::channel(HashSet::from([subscription.clone()]));
        let (market_tx, mut market_rx) = mpsc::channel(8);
        let (status_tx, _status_rx) = mpsc::channel(8);
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            BitgetSpotSource
                .stream(
                    desired_rx,
                    market_tx,
                    LifecycleReporter::new(Venue::Bitget, MarketType::Spot, status_tx),
                    task_shutdown,
                )
                .await
        });
        let frame = tokio::time::timeout(std::time::Duration::from_secs(20), market_rx.recv())
            .await
            .expect("Bitget spot BBO did not arrive")
            .expect("Bitget spot BBO queue closed");
        assert_eq!(
            frame.pair_id,
            arb_domain::market_pair_id(Venue::Bitget, MarketType::Spot, &subscription.instrument)
        );
        assert_eq!(frame.value_count(), 4);
        shutdown.cancel();
        task.await
            .expect("Bitget spot BBO task panicked")
            .expect("Bitget spot BBO task failed");
    }
}
