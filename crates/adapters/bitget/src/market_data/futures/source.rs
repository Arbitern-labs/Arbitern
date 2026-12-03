//! 在 Bitget 行情域通过 `PublicMarketSource` 提供 Futures 的 REST 行情、BBO WebSocket 和交易品种元数据。
//! REST 轮询与 WebSocket 运行时传入订阅并输出归一化行情帧；另按需一次性读取 1m 溢价指数 K 线与已结算资金费率历史。
//! 协议编解码由共享产品协议负责。
//! 本模块不认证私有 API、不写入 Store、不提交订单，也不拥有 Adapter 的外层生命周期。
use crate::market_data::shared::{
    bbo_protocol::BitgetBboProtocol,
    metadata::parse_metadata,
    protocol::{
        fetch_funding_history, fetch_kline_history, fetch_minute_candles as fetch_history,
        parse_funding_quote, parse_ticker,
    },
};
use adapter_polling::{
    LifecycleReporter, PollGroup, PollingAdapter, PublicMarketSource, SourceError,
};
use arb_domain::{
    FundingRateQuote, InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue,
};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashSet;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

pub type BitgetFuturesMarketDataAdapter = PollingAdapter<BitgetFuturesSource>;
#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> BitgetFuturesMarketDataAdapter {
    PollingAdapter::new(BitgetFuturesSource, status)
}
pub struct BitgetFuturesSource;

#[async_trait]
impl PublicMarketSource for BitgetFuturesSource {
    fn venue(&self) -> Venue {
        Venue::Bitget
    }
    fn market_type(&self) -> MarketType {
        MarketType::Futures
    }
    fn source_name(&self) -> &'static str {
        "Bitget v3 books1 BBO WS + GET /api/v3/market/tickers"
    }
    fn has_realtime_stream(&self) -> bool {
        true
    }
    async fn poll(
        &self,
        client: &Client,
        subscriptions: &HashSet<Subscription>,
        _received: i64,
        group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError> {
        let mut instruments = subscriptions
            .iter()
            .map(|item| item.instrument.as_str())
            .collect::<Vec<_>>();
        instruments.sort_unstable();
        instruments.dedup();
        let mut output = Vec::new();
        for instrument in instruments {
            let ticker_request = async {
                let ticker = client
                    .get("https://api.bitget.com/api/v3/market/tickers")
                    .query(&[("category", "USDT-FUTURES"), ("symbol", instrument)])
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?;
                let received = adapter_polling::unix_timestamp_ns()?;
                Ok::<(String, i64), SourceError>((ticker, received))
            };
            let (ticker, received, funding) = if group == PollGroup::Auxiliary {
                let funding_request = async {
                    Ok::<String, SourceError>(
                        client
                            .get("https://api.bitget.com/api/v3/market/current-fund-rate")
                            .query(&[("category", "USDT-FUTURES"), ("symbol", instrument)])
                            .send()
                            .await?
                            .error_for_status()?
                            .text()
                            .await?,
                    )
                };
                let ((ticker, received), funding) =
                    tokio::try_join!(ticker_request, funding_request)?;
                (ticker, received, Some(funding))
            } else {
                let (ticker, received) = ticker_request.await?;
                (ticker, received, None)
            };
            output.extend(parse_ticker(
                &ticker,
                funding.as_deref(),
                MarketType::Futures,
                instrument,
                received,
            )?);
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
            BitgetBboProtocol::new(MarketType::Futures),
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
                ("category", "USDT-FUTURES"),
                ("symbol", subscription.instrument.as_str()),
            ])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_metadata(
            &text,
            MarketType::Futures,
            &subscription.instrument,
            received,
        )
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
            || subscription.market_type != MarketType::Futures
            || subscription.instrument.is_empty()
        {
            return Err("Bitget Futures minute history route mismatch".into());
        }
        Ok(fetch_history(
            client,
            "USDT-FUTURES",
            &subscription.instrument,
            from_ns,
            to_ns,
        )
        .await?)
    }

    async fn fetch_funding_quote(
        &self,
        client: &Client,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<FundingRateQuote>, SourceError> {
        if subscription.venue != Venue::Bitget
            || subscription.market_type != MarketType::Futures
            || subscription.instrument.is_empty()
        {
            return Err("Bitget Futures funding history route mismatch".into());
        }
        let target_millis = target_ns
            .checked_div(1_000_000)
            .ok_or("Bitget funding target timestamp is out of range")?;
        let end_millis = target_millis
            .checked_add(61_000)
            .ok_or("Bitget funding target timestamp is out of range")?
            .to_string();
        let funding_request = client
            .get("https://api.bitget.com/api/v2/mix/market/history-fund-rate")
            .query(&[
                ("productType", "USDT-FUTURES"),
                ("symbol", subscription.instrument.as_str()),
                ("pageSize", "24"),
            ])
            .send();
        let mark_request = client
            .get("https://api.bitget.com/api/v2/mix/market/history-mark-candles")
            .query(&[
                ("productType", "USDT-FUTURES"),
                ("symbol", subscription.instrument.as_str()),
                ("limit", "1"),
                ("endTime", end_millis.as_str()),
                ("granularity", "1m"),
            ])
            .send();
        let (funding, mark) = tokio::try_join!(funding_request, mark_request)?;
        let funding = funding.error_for_status()?.text().await?;
        let mark = mark.error_for_status()?.text().await?;
        Ok(parse_funding_quote(&funding, &mark, target_ns)?)
    }

    async fn fetch_rate_history(
        &self,
        client: &Client,
        subscription: &Subscription,
        kind: arb_ports::RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::HistoricalRatePoint>, SourceError> {
        let instrument = subscription.instrument.as_str();
        match kind {
            arb_ports::RateHistoryKind::PremiumIndex => Ok(adapter_polling::kline_close_points(
                fetch_kline_history(
                    client,
                    "USDT-FUTURES",
                    "premium",
                    instrument,
                    from_ns,
                    to_ns,
                )
                .await?,
            )),
            arb_ports::RateHistoryKind::SettledFunding => {
                fetch_funding_history(client, instrument, from_ns).await
            }
        }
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
            market_type: MarketType::Futures,
            instrument: "BTCUSDT".to_owned(),
            channel: arb_domain::MarketChannel::BestBidAsk,
        };
        let (_desired_tx, desired_rx) = watch::channel(HashSet::from([subscription.clone()]));
        let (market_tx, mut market_rx) = mpsc::channel(8);
        let (status_tx, _status_rx) = mpsc::channel(8);
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            BitgetFuturesSource
                .stream(
                    desired_rx,
                    market_tx,
                    LifecycleReporter::new(Venue::Bitget, MarketType::Futures, status_tx),
                    task_shutdown,
                )
                .await
        });
        let frame = tokio::time::timeout(std::time::Duration::from_secs(20), market_rx.recv())
            .await
            .expect("Bitget futures BBO did not arrive")
            .expect("Bitget futures BBO queue closed");
        assert_eq!(
            frame.pair_id,
            arb_domain::market_pair_id(
                Venue::Bitget,
                MarketType::Futures,
                &subscription.instrument
            )
        );
        assert_eq!(frame.value_count(), 4);
        shutdown.cancel();
        task.await
            .expect("Bitget futures BBO task panicked")
            .expect("Bitget futures BBO task failed");
    }
}
