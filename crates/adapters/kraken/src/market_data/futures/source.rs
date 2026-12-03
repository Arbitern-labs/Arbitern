//! 通过 `PublicMarketSource` 提供 Kraken Futures 的公开行情和交易品种元数据。
//! 同订阅的 WS ticker BBO 与 REST 轮询返回行情帧，参考查询提供元数据、闭合分钟 K 线与已结算费率历史；
//! 交易所没有溢价指数历史，该类查询保持默认的不支持。
//! 本模块不认证私有 API、不拥有轮询生命周期，也不提交订单。
use crate::market_data::shared::{
    bbo_protocol::KrakenBboProtocol, metadata::parse_futures_metadata, protocol::parse_futures,
};
use adapter_polling::public_ws::run_bbo_stream;
use adapter_polling::{PollGroup, PollingAdapter, PublicMarketSource, SourceError};
use arb_domain::{InstrumentMetadata, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashSet;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
pub type KrakenFuturesMarketDataAdapter = PollingAdapter<KrakenFuturesSource>;
#[must_use]
pub fn new(s: mpsc::Sender<AdapterStatus>) -> KrakenFuturesMarketDataAdapter {
    PollingAdapter::new(KrakenFuturesSource, s)
}
pub struct KrakenFuturesSource;
#[async_trait]
impl PublicMarketSource for KrakenFuturesSource {
    fn venue(&self) -> Venue {
        Venue::Kraken
    }
    fn market_type(&self) -> MarketType {
        MarketType::Futures
    }
    fn source_name(&self) -> &'static str {
        "Kraken Futures WS ticker BBO + GET /derivatives/api/v3/tickers"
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
            KrakenBboProtocol::new(None)?,
            desired_rx,
            market_tx,
            lifecycle,
            shutdown,
        )
        .await
    }
    async fn fetch_minute_candles(
        &self,
        client: &Client,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::KlinePoint>, SourceError> {
        crate::market_data::shared::minute_candles::fetch_futures(
            client,
            &subscription.instrument,
            from_ns,
            to_ns,
        )
        .await
    }
    async fn fetch_rate_history(
        &self,
        client: &Client,
        subscription: &Subscription,
        kind: arb_ports::RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::HistoricalRatePoint>, SourceError> {
        if kind != arb_ports::RateHistoryKind::SettledFunding {
            return Err(Box::new(arb_ports::RateHistoryUnsupported(kind)));
        }
        crate::market_data::shared::funding_history::fetch(
            client,
            &subscription.instrument,
            from_ns,
            to_ns,
        )
        .await
    }
    fn capability_warnings(&self) -> &'static [&'static str] {
        &[
            "Kraken Futures public ticker does not expose funding upper/lower bounds or a discrete next funding time; those ticks remain absent",
        ]
    }
    async fn poll(
        &self,
        client: &Client,
        subscriptions: &HashSet<Subscription>,
        _received: i64,
        _group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError> {
        let text = client
            .get("https://futures.kraken.com/derivatives/api/v3/tickers")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let received = adapter_polling::unix_timestamp_ns()?;
        let mut instruments = subscriptions
            .iter()
            .map(|item| item.instrument.as_str())
            .collect::<Vec<_>>();
        instruments.sort_unstable();
        instruments.dedup();
        let mut output = Vec::new();
        for instrument in instruments {
            output.extend(
                parse_futures(&text, instrument, received)
                    .map_err(|error| error.into_poll_error(Some(instrument.to_owned())))?,
            );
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
            .get("https://futures.kraken.com/derivatives/api/v3/instruments")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_futures_metadata(&text, &subscription.instrument, received)
            .map_err(super::super::shared::metadata::KrakenMetadataError::into_poll_error)
    }
}
