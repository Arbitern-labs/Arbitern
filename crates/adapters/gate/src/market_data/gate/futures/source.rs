//! 将 Gate Futures ticker/合约 REST 轮询接入统一 `PollingAdapter` 市场数据契约。
//! 输入订阅、轮询分组和 instrument，输出行情、元数据；独立时间窗口可查询闭合分钟 K 线、
//! 1m 溢价指数与已结算资金费率历史。
//! 本模块维护 REST 补充行情并装配公开 `futures.book_ticker` BBO 流；不管理私有账户或订单。
//!

use crate::market_data::shared::protocol::parse_funding_quote;
use crate::market_data::shared::{
    bbo_protocol::GateFuturesBboProtocol, metadata::parse_futures_metadata, protocol::parse_futures,
};
use adapter_polling::{
    LifecycleReporter, PollGroup, PollingAdapter, PublicMarketSource, SourceError,
    public_ws::run_bbo_stream,
};
use arb_domain::{
    FundingRateQuote, InstrumentMetadata, MarketFrame, MarketType, Subscription, Venue,
};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashSet;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
pub type GateFuturesMarketDataAdapter = PollingAdapter<GateFuturesSource>;
#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> GateFuturesMarketDataAdapter {
    PollingAdapter::new(GateFuturesSource, status)
}
pub struct GateFuturesSource;
#[async_trait]
impl PublicMarketSource for GateFuturesSource {
    fn venue(&self) -> Venue {
        Venue::Gate
    }
    fn market_type(&self) -> MarketType {
        MarketType::Futures
    }
    fn source_name(&self) -> &'static str {
        "Gate futures.book_ticker + GET /futures/usdt/tickers + contracts"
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
            GateFuturesBboProtocol::new()?,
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
        let rules = self
            .fetch_instrument_metadata(client, subscription, adapter_polling::unix_timestamp_ns()?)
            .await?;
        let multiplier = rules
            .contract_multiplier
            .ok_or("Gate contract multiplier unavailable")?;
        crate::market_data::shared::minute_candles::fetch(
            client,
            &subscription.instrument,
            from_ns,
            to_ns,
            Some(multiplier),
        )
        .await
    }

    async fn fetch_funding_quote(
        &self,
        client: &Client,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<FundingRateQuote>, SourceError> {
        if subscription.venue != Venue::Gate
            || subscription.market_type != MarketType::Futures
            || subscription.instrument.is_empty()
        {
            return Err("Gate Futures funding history route mismatch".into());
        }
        let target_millis = target_ns
            .checked_div(1_000_000)
            .ok_or("Gate funding target timestamp is out of range")?;
        let from_seconds = target_millis
            .checked_sub(15_000)
            .ok_or("Gate funding target timestamp is out of range")?
            .checked_div(1_000)
            .ok_or("Gate funding target timestamp is out of range")?
            .to_string();
        let mark_contract = format!("mark_{}", subscription.instrument);
        let funding_request = client
            .get("https://api.gateio.ws/api/v4/futures/usdt/funding_rate")
            .query(&[
                ("contract", subscription.instrument.as_str()),
                ("limit", "24"),
            ])
            .send();
        let mark_request = client
            .get("https://api.gateio.ws/api/v4/futures/usdt/candlesticks")
            .query(&[
                ("contract", mark_contract.as_str()),
                ("limit", "24"),
                ("from", from_seconds.as_str()),
                ("interval", "1m"),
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
        crate::market_data::shared::rate_history::fetch(
            client,
            &subscription.instrument,
            kind,
            from_ns,
            to_ns,
        )
        .await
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
            .map(|v| v.instrument.as_str())
            .collect::<Vec<_>>();
        instruments.sort_unstable();
        instruments.dedup();
        let mut output = Vec::new();
        for instrument in instruments {
            let ticker_request = async {
                let ticker = client
                    .get("https://api.gateio.ws/api/v4/futures/usdt/tickers")
                    .query(&[("contract", instrument)])
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?;
                let received = adapter_polling::unix_timestamp_ns()?;
                Ok::<(String, i64), SourceError>((ticker, received))
            };
            let (ticker, received, contract) = if group == PollGroup::Auxiliary {
                let contract_request = async {
                    Ok::<String, SourceError>(
                        client
                            .get(format!(
                                "https://api.gateio.ws/api/v4/futures/usdt/contracts/{instrument}"
                            ))
                            .send()
                            .await?
                            .error_for_status()?
                            .text()
                            .await?,
                    )
                };
                let ((ticker, received), contract) =
                    tokio::try_join!(ticker_request, contract_request)?;
                (ticker, received, Some(contract))
            } else {
                let (ticker, received) = ticker_request.await?;
                (ticker, received, None)
            };
            output.extend(parse_futures(
                &ticker,
                contract.as_deref(),
                instrument,
                received,
            )?);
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
            .get(format!(
                "https://api.gateio.ws/api/v4/futures/usdt/contracts/{}",
                subscription.instrument
            ))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_futures_metadata(&text, &subscription.instrument, received)
            .map_err(crate::market_data::shared::metadata::GateMetadataError::into_source_error)
    }
}
