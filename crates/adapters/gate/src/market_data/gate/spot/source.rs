//! 将 Gate Spot ticker REST 轮询和 currency-pair 元数据接入统一 `PollingAdapter`。
//! 输入订阅与轮询分组，输出 Spot 行情和规则；一次性查询提供 REST 成交价或闭合分钟 K 线。
//! 本模块维护 REST 补充行情并装配公开 `spot.book_ticker` BBO 流；不建立私有连接、不处理订单，
//! 也不负责目录批量刷新。
//!

use crate::market_data::shared::{
    bbo_protocol::GateSpotBboProtocol, metadata::parse_spot_metadata, protocol::parse_spot,
};
use adapter_polling::{
    LifecycleReporter, PollGroup, PollingAdapter, PublicMarketSource, SourceError,
    public_ws::run_bbo_stream,
};
use arb_domain::{InstrumentMetadata, MarketFrame, MarketType, Subscription, TickType, Venue};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashSet;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
pub type GateSpotMarketDataAdapter = PollingAdapter<GateSpotSource>;
#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> GateSpotMarketDataAdapter {
    PollingAdapter::new(GateSpotSource, status)
}
pub struct GateSpotSource;
#[async_trait]
impl PublicMarketSource for GateSpotSource {
    fn venue(&self) -> Venue {
        Venue::Gate
    }
    fn market_type(&self) -> MarketType {
        MarketType::Spot
    }
    fn source_name(&self) -> &'static str {
        "Gate spot.book_ticker + GET /spot/tickers"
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
        run_bbo_stream(
            GateSpotBboProtocol::new(),
            desired_rx,
            market_tx,
            lifecycle,
            shutdown,
        )
        .await
    }
    fn has_watched_poll(&self, group: PollGroup) -> bool {
        group == PollGroup::Auxiliary
    }
    fn include_watched_tick(&self, _group: PollGroup, _kind: TickType) -> bool {
        true
    }
    async fn poll(
        &self,
        client: &Client,
        subscriptions: &HashSet<Subscription>,
        _received: i64,
        _group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError> {
        let mut i = subscriptions
            .iter()
            .map(|v| v.instrument.as_str())
            .collect::<Vec<_>>();
        i.sort_unstable();
        i.dedup();
        let mut o = Vec::new();
        for instrument in i {
            let ticker = fetch_text(
                client,
                "https://api.gateio.ws/api/v4/spot/tickers",
                &[("currency_pair", instrument)],
            )
            .await?;
            let received = adapter_polling::unix_timestamp_ns()?;
            o.extend(parse_spot(&ticker, instrument, received)?);
        }
        Ok(o)
    }
    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<InstrumentMetadata, SourceError> {
        let text = client
            .get(format!(
                "https://api.gateio.ws/api/v4/spot/currency_pairs/{}",
                subscription.instrument
            ))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_spot_metadata(&text, &subscription.instrument, received)
            .map_err(crate::market_data::shared::metadata::GateMetadataError::into_source_error)
    }

    async fn fetch_rest_price(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<rust_decimal::Decimal, SourceError> {
        let frames = self
            .poll(
                client,
                &HashSet::from([subscription.clone()]),
                received,
                PollGroup::Auxiliary,
            )
            .await?;
        adapter_polling::rest_last_price(&frames, subscription)
    }

    async fn fetch_minute_candles(
        &self,
        client: &Client,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::KlinePoint>, SourceError> {
        crate::market_data::shared::minute_candles::fetch(
            client,
            &subscription.instrument,
            from_ns,
            to_ns,
            None,
        )
        .await
    }
}

async fn fetch_text(
    client: &Client,
    url: &str,
    query: &[(&str, &str)],
) -> Result<String, reqwest::Error> {
    client
        .get(url)
        .query(query)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await
}
