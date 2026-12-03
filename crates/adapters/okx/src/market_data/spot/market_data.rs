//! 定义 OKX Spot/Cross Margin 的 REST 辅助 ticker 与 `bbo-tbt` 公共行情 Source，并支持构造身份
//! 隔离的同协议实例。输出统一行情帧、产品元数据和闭合 1m K 线历史；BBO 只由 WebSocket 提供，
//! 轮询、WS 生命周期与队列由共享运行时管理，私有账户和订单不在此模块。

use crate::market_data::shared::bbo_protocol::OkxBboProtocol;
use crate::market_data::swap::reference::fetch_minute_candles as fetch_okx_minute_candles;
use adapter_polling::public_ws::run_bbo_stream;
use adapter_polling::{
    PollGroup, PollingAdapter, PollingError, PublicDataError, PublicMarketSource, SourceError,
    frames, milliseconds_to_nanoseconds,
};
use arb_domain::{
    InstrumentKind, InstrumentMetadata, InstrumentTradingStatus, KlinePoint, MarketFrame,
    MarketType, RiskLimitSource, Subscription, TickType, Venue, market_pair,
};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::HashSet, str::FromStr};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

pub type OkxSpotMarketDataAdapter = PollingAdapter<OkxSpotSource>;

#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> OkxSpotMarketDataAdapter {
    new_with_market_type(status, MarketType::Spot)
}

pub(crate) fn new_with_market_type(
    status: mpsc::Sender<AdapterStatus>,
    market_type: MarketType,
) -> OkxSpotMarketDataAdapter {
    debug_assert!(matches!(
        market_type,
        MarketType::Spot | MarketType::CrossMargin
    ));
    PollingAdapter::new(OkxSpotSource { market_type }, status)
}

pub struct OkxSpotSource {
    market_type: MarketType,
}

#[async_trait]
impl PublicMarketSource for OkxSpotSource {
    fn venue(&self) -> Venue {
        Venue::Okx
    }
    fn market_type(&self) -> MarketType {
        self.market_type
    }
    fn source_name(&self) -> &'static str {
        "OKX ticker auxiliary REST + bbo-tbt WebSocket"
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
            OkxBboProtocol::new(self.market_type),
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
                .get("https://www.okx.com/api/v5/market/ticker")
                .query(&[("instId", instrument)])
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            let received = adapter_polling::unix_timestamp_ns()?;
            let frames = parse(&text, self.market_type, instrument, received).map_err(|error| {
                if let Some(data_error) = error.data_error() {
                    Box::new(PublicDataError {
                        symbol: Some(instrument.to_owned()),
                        error: data_error,
                    }) as SourceError
                } else {
                    Box::new(error) as SourceError
                }
            })?;
            output.extend(frames);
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
            .get("https://www.okx.com/api/v5/public/instruments")
            .query(&[
                ("instType", "SPOT"),
                ("instId", subscription.instrument.as_str()),
            ])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_metadata(&text, self.market_type, &subscription.instrument, received).map_err(
            |error| {
                if let Some(data_error) = error.data_error() {
                    Box::new(data_error) as SourceError
                } else {
                    Box::new(error) as SourceError
                }
            },
        )
    }

    async fn fetch_minute_candles(
        &self,
        client: &Client,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, SourceError> {
        if subscription.venue != Venue::Okx || subscription.market_type != self.market_type {
            return Err("REST minute candle route mismatch".into());
        }
        fetch_okx_minute_candles(client, subscription, from_ns, to_ns)
            .await
            .map_err(Into::into)
    }
}

fn parse_metadata(
    text: &str,
    market_type: MarketType,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, OkxSpotError> {
    let root: Value = serde_json::from_str(text)?;
    if root["code"] != "0" {
        return Err(OkxSpotError::Server(
            root["msg"].as_str().unwrap_or("unknown error").into(),
        ));
    }
    let item = root["data"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["instId"] == instrument))
        .ok_or_else(|| OkxSpotError::MissingInstrument(instrument.into()))?;
    if item["instType"] != "SPOT" {
        return Err(OkxSpotError::WrongProductType(instrument.into()));
    }
    let status = item["state"]
        .as_str()
        .ok_or(OkxSpotError::MissingField("state"))?;
    let metadata = InstrumentMetadata {
        pair: market_pair(Venue::Okx, market_type, instrument),
        venue: Venue::Okx,
        market_type,
        instrument: instrument.into(),
        base_asset: item["baseCcy"]
            .as_str()
            .ok_or(OkxSpotError::MissingField("baseCcy"))?
            .into(),
        quote_asset: item["quoteCcy"]
            .as_str()
            .ok_or(OkxSpotError::MissingField("quoteCcy"))?
            .into(),
        settle_asset: None,
        instrument_kind: InstrumentKind::Spot,
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(metadata_decimal(item, "tickSz")?),
        quantity_step: Some(metadata_decimal(item, "lotSz")?),
        min_quantity: Some(metadata_decimal(item, "minSz")?),
        max_market_quantity: Some(metadata_decimal(item, "maxMktSz")?),
        min_notional: None,
        // A suspended product still publishes metadata so the operator sees why it stopped.
        trading_status: if status == "live" {
            InstrumentTradingStatus::Trading
        } else {
            InstrumentTradingStatus::Halted
        },
        status: status.into(),
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::NotApplicable,
        time: received,
        timeliness: 0,
        source: "GET /api/v5/public/instruments?instType=SPOT".into(),
    };
    arb_domain::data_anomaly::validate_instrument(&metadata)?;
    Ok(metadata)
}

fn metadata_decimal(item: &Value, field: &'static str) -> Result<Decimal, OkxSpotError> {
    let raw = item[field]
        .as_str()
        .ok_or(OkxSpotError::MissingField(field))?;
    Decimal::from_str(raw).map_err(|_| OkxSpotError::InvalidNumber(field, raw.into()))
}

fn parse(
    text: &str,
    market_type: MarketType,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, OkxSpotError> {
    let root: Value = serde_json::from_str(text)?;
    if root["code"] != "0" {
        return Err(OkxSpotError::Server(
            root["msg"].as_str().unwrap_or("unknown error").into(),
        ));
    }
    let item = root["data"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["instId"] == instrument))
        .ok_or_else(|| OkxSpotError::MissingInstrument(instrument.into()))?;
    parse_item(item, market_type, instrument, received)
}

/// Parses a bulk `/market/tickers?instType=SPOT` response into display-only 24h summaries,
/// reusing the per-instrument item parser; rows that fail to parse are skipped.
pub(crate) fn parse_spot_stats(
    text: &str,
    received: i64,
) -> Result<Vec<arb_domain::MarketStats>, OkxSpotError> {
    let root: Value = serde_json::from_str(text)?;
    if root["code"] != "0" {
        return Err(OkxSpotError::Server(
            root["msg"].as_str().unwrap_or("unknown error").into(),
        ));
    }
    Ok(root["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let instrument = item["instId"].as_str()?;
            let frames = parse_item(item, MarketType::Spot, instrument, received).ok()?;
            Some(arb_domain::MarketStats::from_frames(instrument, &frames))
        })
        .collect())
}

fn parse_item(
    item: &Value,
    market_type: MarketType,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, OkxSpotError> {
    let time = milliseconds_to_nanoseconds(
        item["ts"]
            .as_str()
            .and_then(|value| value.parse().ok())
            .ok_or(OkxSpotError::MissingField("ts"))?,
    )?;
    let mut values = Vec::new();
    for (field, kind) in [
        ("last", TickType::LastPrice),
        ("vol24h", TickType::BaseVolume),
        ("volCcy24h", TickType::QuoteVolume),
    ] {
        let raw = item[field]
            .as_str()
            .ok_or(OkxSpotError::MissingField(field))?;
        values.push((
            kind,
            Decimal::from_str(raw).map_err(|_| OkxSpotError::InvalidNumber(field, raw.into()))?,
        ));
    }
    Ok(frames(
        Venue::Okx,
        market_type,
        instrument,
        None,
        time,
        received,
        &values,
    )?)
}

#[derive(Debug, Error)]
pub(crate) enum OkxSpotError {
    #[error(transparent)]
    Data(#[from] arb_domain::data_anomaly::DataParseError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("OKX server error: {0}")]
    Server(String),
    #[error("OKX response does not contain {0}")]
    MissingInstrument(String),
    #[error("OKX instrument {0} is not a Spot product")]
    WrongProductType(String),
    #[error("OKX response is missing {0}")]
    MissingField(&'static str),
    #[error("invalid OKX decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
}

impl OkxSpotError {
    fn data_error(&self) -> Option<arb_domain::data_anomaly::DataParseError> {
        match self {
            Self::Data(error) => Some(*error),
            Self::Json(_) => Some(arb_domain::data_anomaly::DataParseError::unparseable(
                "response",
            )),
            Self::MissingField(field) => {
                Some(arb_domain::data_anomaly::DataParseError::missing(field))
            }
            Self::InvalidNumber(field, _) => {
                Some(arb_domain::data_anomaly::DataParseError::unparseable(field))
            }
            Self::MissingInstrument(_) => Some(arb_domain::data_anomaly::DataParseError::missing(
                "instrument",
            )),
            Self::Polling(_) | Self::Server(_) | Self::WrongProductType(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::MarketChannel;

    #[tokio::test]
    #[ignore = "requires live OKX public WebSocket"]
    async fn public_bbo_smoke_emits_a_complete_positive_frame() {
        for market_type in [MarketType::Spot, MarketType::CrossMargin] {
            let (_desired_tx, desired_rx) = watch::channel(HashSet::from([Subscription {
                venue: Venue::Okx,
                market_type,
                instrument: "BTC-USDT".into(),
                channel: MarketChannel::BestBidAsk,
            }]));
            let (market_tx, mut market_rx) = mpsc::channel(8);
            let (status_tx, mut status_rx) = mpsc::channel(8);
            let lifecycle =
                adapter_polling::LifecycleReporter::new(Venue::Okx, market_type, status_tx);
            let shutdown = CancellationToken::new();
            let task_shutdown = shutdown.clone();
            let task = tokio::spawn(async move {
                OkxSpotSource { market_type }
                    .stream(desired_rx, market_tx, lifecycle, task_shutdown)
                    .await
            });
            let frame =
                tokio::time::timeout(std::time::Duration::from_secs(30), market_rx.recv()).await;
            shutdown.cancel();
            assert!(task.await.expect("OKX BBO task panicked").is_ok());
            while let Ok(status) = status_rx.try_recv() {
                eprintln!("OKX {market_type:?}: {:?}", status.state);
            }
            let frame = frame
                .expect("OKX BBO stream timed out")
                .expect("OKX BBO stream closed before its first frame");
            assert_eq!(
                frame.pair_id,
                arb_domain::market_pair_id(Venue::Okx, market_type, "BTC-USDT")
            );
            assert_eq!(frame.values().len(), 4);
            assert!(
                frame
                    .values()
                    .iter()
                    .all(|value| value.value() > Decimal::ZERO)
            );
        }
    }

    #[test]
    fn parses_spot_values() {
        let parsed = parse(r#"{"code":"0","msg":"","data":[{"instId":"BTC-USDT","last":"63000","askPx":"63001","askSz":"2","bidPx":"62999","bidSz":"3","vol24h":"100","volCcy24h":"6300000","ts":"1786783728000"}]}"#, MarketType::Spot, "BTC-USDT", 1_786_783_729_000_000_000).unwrap();
        assert_eq!(
            parsed
                .iter()
                .map(|frame| frame.values().len())
                .sum::<usize>(),
            3
        );
        assert!(parsed.iter().flat_map(MarketFrame::values).all(|value| {
            !matches!(
                value.kind,
                TickType::BidPrice | TickType::BidSize | TickType::AskPrice | TickType::AskSize
            )
        }));
    }

    #[test]
    fn parses_spot_catalog_rules() {
        let metadata = parse_metadata(
            r#"{"code":"0","msg":"","data":[{"instId":"BTC-USDT","instType":"SPOT","baseCcy":"BTC","quoteCcy":"USDT","lotSz":"0.00000001","minSz":"0.00001","maxMktSz":"1000000","tickSz":"0.1","state":"live"}]}"#,
            MarketType::Spot,
            "BTC-USDT",
            1,
        )
        .unwrap();
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 1)));
        assert_eq!(metadata.quantity_step, Some(Decimal::new(1, 8)));
        assert_eq!(metadata.status, "live");
        assert_eq!(metadata.trading_status, InstrumentTradingStatus::Trading);
    }

    #[test]
    fn suspended_spot_publishes_halted_metadata() {
        let metadata = parse_metadata(
            r#"{"code":"0","msg":"","data":[{"instId":"BOB-USDT","instType":"SPOT","baseCcy":"BOB","quoteCcy":"USDT","lotSz":"1","minSz":"1","maxMktSz":"1000000","tickSz":"0.0001","state":"suspend"}]}"#,
            MarketType::Spot,
            "BOB-USDT",
            1,
        )
        .unwrap();
        assert_eq!(metadata.status, "suspend");
        assert_eq!(metadata.trading_status, InstrumentTradingStatus::Halted);
    }

    #[test]
    fn preserves_cross_margin_market_identity() {
        let metadata = parse_metadata(
            r#"{"code":"0","msg":"","data":[{"instId":"BTC-USDT","instType":"SPOT","baseCcy":"BTC","quoteCcy":"USDT","lotSz":"0.00000001","minSz":"0.00001","maxMktSz":"1000000","tickSz":"0.1","state":"live"}]}"#,
            MarketType::CrossMargin,
            "BTC-USDT",
            1,
        )
        .unwrap();
        assert_eq!(metadata.market_type, MarketType::CrossMargin);
        assert_eq!(
            metadata.pair,
            market_pair(Venue::Okx, MarketType::CrossMargin, "BTC-USDT")
        );
    }

    #[test]
    fn bulk_spot_stats_use_base_and_quote_volume() {
        let stats = parse_spot_stats(
            r#"{"code":"0","data":[{"instId":"BTC-USDT","last":"10","vol24h":"2","volCcy24h":"20","ts":"1000"}]}"#,
            1_000_000_000,
        )
        .unwrap();
        assert_eq!(stats[0].instrument, "BTC-USDT");
        assert_eq!(stats[0].quote_volume_24h, Some(Decimal::from(20)));
    }
}
