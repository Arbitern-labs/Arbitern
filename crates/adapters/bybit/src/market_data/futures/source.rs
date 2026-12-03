//! 在 Bybit 行情域通过 `PublicMarketSource` 提供线性 Futures 的 V5 REST ticker、`orderbook.1`
//! WS BBO 和交易品种元数据，并按需一次性读取 1m 溢价指数 K 线与已结算资金费率历史；WS 生命周期由共享 public-WS 运行时管理，本模块不认证私有 API 或提交订单。
use crate::market_data::futures::protocol::{parse_risk_limit_page, risk_limit_tiers};
use crate::market_data::shared::bbo_protocol::BybitBboProtocol;
use crate::market_data::shared::protocol::{
    KlineSource, fetch_funding_history, fetch_kline_history, parse_funding_quote,
};
use crate::market_data::shared::{
    metadata::parse_metadata,
    protocol::{fetch_minute_candles as fetch_history, parse_ticker},
};
use adapter_polling::kline_close_points;
use adapter_polling::public_ws::run_bbo_stream;
use adapter_polling::{PollGroup, PollingAdapter, PublicMarketSource, SourceError};
use arb_domain::{
    FundingRateQuote, HistoricalRatePoint, InstrumentMetadata, KlinePoint, MarketFrame, MarketType,
    Subscription, Venue,
};
use arb_ports::{AdapterStatus, RateHistoryKind};
use async_trait::async_trait;
use reqwest::Client;
use std::{collections::HashSet, time::Duration};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const RISK_LIMIT_TIMEOUT: Duration = Duration::from_secs(5);
const RISK_LIMIT_MAX_PAGES: usize = 16;

pub type BybitFuturesMarketDataAdapter = PollingAdapter<BybitFuturesSource>;

#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> BybitFuturesMarketDataAdapter {
    PollingAdapter::new(BybitFuturesSource, status)
}

pub struct BybitFuturesSource;

#[async_trait]
impl PublicMarketSource for BybitFuturesSource {
    fn venue(&self) -> Venue {
        Venue::Bybit
    }
    fn market_type(&self) -> MarketType {
        MarketType::Futures
    }
    fn source_name(&self) -> &'static str {
        "Bybit GET /v5/market/tickers"
    }

    fn has_realtime_stream(&self) -> bool {
        true
    }

    fn metadata_refresh_interval(&self) -> Option<Duration> {
        Some(Duration::from_mins(5))
    }

    async fn stream(
        &self,
        desired_rx: watch::Receiver<HashSet<Subscription>>,
        market_tx: mpsc::Sender<MarketFrame>,
        lifecycle: adapter_polling::LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        run_bbo_stream(
            BybitBboProtocol::new(MarketType::Futures),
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
                .query(&[("category", "linear"), ("symbol", instrument)])
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            let received = adapter_polling::unix_timestamp_ns()?;
            output.extend(parse_ticker(
                &text,
                MarketType::Futures,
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
            .get("https://api.bybit.com/v5/market/instruments-info")
            .query(&[("category", "linear"), ("symbol", &subscription.instrument)])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let mut metadata = parse_metadata(
            &text,
            MarketType::Futures,
            &subscription.instrument,
            received,
        )
        .map_err(crate::market_data::shared::metadata::BybitMetadataError::into_source_error)?;
        metadata.maintenance_margin_tiers = if let Ok(result) = tokio::time::timeout(
            RISK_LIMIT_TIMEOUT,
            fetch_risk_limit_tiers(client, &subscription.instrument),
        )
        .await
        {
            match result {
                Ok(tiers) => tiers,
                Err(error) => {
                    tracing::warn!(
                        instrument = %subscription.instrument,
                        %error,
                        "Bybit risk-limit metadata unavailable"
                    );
                    None
                }
            }
        } else {
            tracing::warn!(
                instrument = %subscription.instrument,
                timeout = ?RISK_LIMIT_TIMEOUT,
                "Bybit risk-limit metadata timed out"
            );
            None
        };
        Ok(metadata)
    }

    async fn fetch_minute_candles(
        &self,
        client: &Client,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, SourceError> {
        if subscription.venue != Venue::Bybit
            || subscription.market_type != MarketType::Futures
            || subscription.instrument.is_empty()
        {
            return Err("Bybit Futures minute history route mismatch".into());
        }
        Ok(fetch_history(client, "linear", &subscription.instrument, from_ns, to_ns).await?)
    }

    async fn fetch_funding_quote(
        &self,
        client: &Client,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<FundingRateQuote>, SourceError> {
        if subscription.venue != Venue::Bybit
            || subscription.market_type != MarketType::Futures
            || subscription.instrument.is_empty()
        {
            return Err("Bybit Futures funding history route mismatch".into());
        }
        let target_millis = target_ns
            .checked_div(1_000_000)
            .ok_or("Bybit funding target timestamp is out of range")?;
        let start_millis = target_millis
            .checked_sub(15_000)
            .ok_or("Bybit funding target timestamp is out of range")?
            .to_string();
        let funding_request = client
            .get("https://api.bybit.com/v5/market/funding/history")
            .query(&[
                ("category", "linear"),
                ("symbol", subscription.instrument.as_str()),
                ("limit", "24"),
            ])
            .send();
        let mark_request = client
            .get("https://api.bybit.com/v5/market/mark-price-kline")
            .query(&[
                ("category", "linear"),
                ("symbol", subscription.instrument.as_str()),
                ("interval", "1"),
                ("limit", "1"),
                ("start", start_millis.as_str()),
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
        kind: RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<HistoricalRatePoint>, SourceError> {
        let instrument = subscription.instrument.as_str();
        match kind {
            RateHistoryKind::PremiumIndex => Ok(kline_close_points(
                fetch_kline_history(
                    client,
                    KlineSource::PremiumIndex,
                    "linear",
                    instrument,
                    from_ns,
                    to_ns,
                )
                .await?,
            )),
            RateHistoryKind::SettledFunding => {
                fetch_funding_history(client, instrument, from_ns, to_ns).await
            }
        }
    }
}

async fn fetch_risk_limit_tiers(
    client: &Client,
    instrument: &str,
) -> Result<Option<arb_domain::MaintenanceMarginTiers>, SourceError> {
    let mut tiers = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        pages += 1;
        if pages > RISK_LIMIT_MAX_PAGES {
            return Err("Bybit risk-limit pagination exceeded its bound".into());
        }
        let mut query = vec![
            ("category", "linear".to_owned()),
            ("symbol", instrument.to_owned()),
        ];
        if let Some(cursor) = &cursor {
            query.push(("cursor", cursor.clone()));
        }
        let text = client
            .get("https://api.bybit.com/v5/market/risk-limit")
            .query(&query)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let risk_received = adapter_polling::unix_timestamp_ns()?;
        let (page, next) = parse_risk_limit_page(&text, instrument)?;
        tiers.extend(page);
        if next.is_none() {
            return Ok(risk_limit_tiers(tiers, risk_received));
        }
        if next == cursor {
            return Err("Bybit risk-limit pagination cursor stalled".into());
        }
        cursor = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::MarketChannel;

    #[tokio::test]
    #[ignore = "requires live Bybit linear public WebSocket"]
    async fn public_bbo_smoke_emits_a_complete_positive_frame() {
        let (_desired_tx, desired_rx) = watch::channel(HashSet::from([Subscription {
            venue: Venue::Bybit,
            market_type: MarketType::Futures,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::BestBidAsk,
        }]));
        let (market_tx, mut market_rx) = mpsc::channel(8);
        let (status_tx, _status_rx) = mpsc::channel(8);
        let lifecycle =
            adapter_polling::LifecycleReporter::new(Venue::Bybit, MarketType::Futures, status_tx);
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            BybitFuturesSource
                .stream(desired_rx, market_tx, lifecycle, task_shutdown)
                .await
        });
        let frame = tokio::time::timeout(std::time::Duration::from_secs(30), market_rx.recv())
            .await
            .expect("Bybit linear BBO stream timed out")
            .expect("Bybit linear BBO stream closed before its first frame");
        shutdown.cancel();
        assert!(task.await.expect("Bybit linear BBO task panicked").is_ok());
        assert_eq!(frame.values().len(), 4);
        assert!(
            frame
                .values()
                .iter()
                .all(|value| value.value() > rust_decimal::Decimal::ZERO)
        );
    }
}
