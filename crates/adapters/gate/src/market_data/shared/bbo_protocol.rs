//! Gate Spot/Futures 公开 BBO WebSocket 协议适配。
//! 输入 Gate 订阅确认、错误或 `book_ticker` 文本，输出经过精确 Decimal 校验的四字段
//! `MarketFrame`；Futures 订阅时额外读取合约规则以把张数换算为基础币数量。本模块不拥有
//! WebSocket 生命周期、订阅 watch 或帧队列，这些职责由 `adapter_polling::public_ws` 承担。

use super::metadata::parse_futures_metadata;
use adapter_polling::public_ws::{BboProtocol, bbo_frame};
use adapter_polling::{SourceError, milliseconds_to_nanoseconds, unix_timestamp_ns};
use arb_domain::{MarketFrame, MarketType, Venue};
use async_trait::async_trait;
use futures_util::future::try_join_all;
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    str::FromStr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SPOT_WS_URL: &str = "wss://api.gateio.ws/ws/v4/";
const FUTURES_WS_URL: &str = "wss://fx-ws.gateio.ws/v4/ws/usdt";
const SPOT_CHANNEL: &str = "spot.book_ticker";
const FUTURES_CHANNEL: &str = "futures.book_ticker";
const CONTRACTS_URL: &str = "https://api.gateio.ws/api/v4/futures/usdt/contracts";

#[derive(Debug)]
pub(crate) struct GateSpotBboProtocol;

impl GateSpotBboProtocol {
    pub(crate) const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl BboProtocol for GateSpotBboProtocol {
    fn url(&self) -> &str {
        SPOT_WS_URL
    }

    async fn subscription_messages(
        &mut self,
        instruments: &[String],
        subscribe: bool,
    ) -> Result<Vec<String>, SourceError> {
        operation_messages(SPOT_CHANNEL, instruments, subscribe)
    }

    fn heartbeat(&self) -> String {
        ping_message("spot.ping")
    }

    fn parse(
        &mut self,
        text: &str,
        received: i64,
    ) -> Result<Vec<(String, MarketFrame)>, SourceError> {
        parse_bbo(text, received, SPOT_CHANNEL, MarketType::Spot, None)
    }
}

#[derive(Debug)]
pub(crate) struct GateFuturesBboProtocol {
    client: Client,
    multipliers: HashMap<String, Decimal>,
}

impl GateFuturesBboProtocol {
    pub(crate) fn new() -> Result<Self, SourceError> {
        Ok(Self {
            client: Client::builder().timeout(Duration::from_secs(8)).build()?,
            multipliers: HashMap::new(),
        })
    }
}

#[async_trait]
impl BboProtocol for GateFuturesBboProtocol {
    fn url(&self) -> &str {
        FUTURES_WS_URL
    }

    async fn subscription_messages(
        &mut self,
        instruments: &[String],
        subscribe: bool,
    ) -> Result<Vec<String>, SourceError> {
        if subscribe {
            let received = unix_timestamp_ns()?;
            let missing = instruments
                .iter()
                .filter(|instrument| !self.multipliers.contains_key(*instrument))
                .cloned()
                .collect::<Vec<_>>();
            for chunk in missing.chunks(16) {
                let requests = chunk.iter().cloned().map(|instrument| {
                    let client = self.client.clone();
                    async move { fetch_multiplier(&client, &instrument, received).await }
                });
                for (instrument, multiplier) in try_join_all(requests).await? {
                    self.multipliers.insert(instrument, multiplier);
                }
            }
        }
        operation_messages(FUTURES_CHANNEL, instruments, subscribe)
    }

    fn heartbeat(&self) -> String {
        ping_message("futures.ping")
    }

    fn parse(
        &mut self,
        text: &str,
        received: i64,
    ) -> Result<Vec<(String, MarketFrame)>, SourceError> {
        parse_bbo(
            text,
            received,
            FUTURES_CHANNEL,
            MarketType::Futures,
            Some(&self.multipliers),
        )
    }
}

async fn fetch_multiplier(
    client: &Client,
    instrument: &str,
    received: i64,
) -> Result<(String, Decimal), SourceError> {
    let text = client
        .get(format!("{CONTRACTS_URL}/{instrument}"))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let metadata = parse_futures_metadata(&text, instrument, received)
        .map_err(crate::market_data::shared::metadata::GateMetadataError::into_source_error)?;
    arb_domain::data_anomaly::validate_instrument(&metadata)?;
    let multiplier = metadata
        .contract_multiplier
        .ok_or_else(|| format!("Gate Futures {instrument} has no quanto_multiplier"))?;
    Ok((instrument.to_owned(), multiplier))
}

fn operation_messages(
    channel: &str,
    instruments: &[String],
    subscribe: bool,
) -> Result<Vec<String>, SourceError> {
    if instruments.is_empty() {
        return Ok(Vec::new());
    }
    let event = if subscribe {
        "subscribe"
    } else {
        "unsubscribe"
    };
    Ok(vec![serde_json::to_string(&json!({
        "time": unix_seconds(),
        "channel": channel,
        "event": event,
        "payload": instruments,
    }))?])
}

fn ping_message(channel: &str) -> String {
    serde_json::to_string(&json!({
        "time": unix_seconds(),
        "channel": channel,
    }))
    .unwrap_or_else(|_| format!(r#"{{"channel":"{channel}"}}"#))
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn parse_bbo(
    text: &str,
    received: i64,
    channel: &str,
    market_type: MarketType,
    multipliers: Option<&HashMap<String, Decimal>>,
) -> Result<Vec<(String, MarketFrame)>, SourceError> {
    let root: Value = serde_json::from_str(text)?;
    if root["channel"].as_str() != Some(channel) {
        return Ok(Vec::new());
    }
    if let Some(error) = root.get("error").filter(|value| !value.is_null()) {
        return Err(format!("Gate {channel} WebSocket error: {error}").into());
    }
    if root["event"].as_str() != Some("update") {
        return Ok(Vec::new());
    }
    let result = &root["result"];
    let instrument = result["s"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or("Gate BBO message is missing result.s")?;
    let sequence = value_u64(&result["u"], "u")?;
    let time_ns = milliseconds_to_nanoseconds(value_i64(&result["t"], "t")?)?;
    let mut bid_size = value_decimal(&result["B"], "B")?;
    let mut ask_size = value_decimal(&result["A"], "A")?;
    if let Some(multipliers) = multipliers {
        let multiplier = multipliers
            .get(instrument)
            .ok_or_else(|| format!("Gate Futures BBO has no multiplier for {instrument}"))?;
        bid_size = bid_size
            .checked_mul(*multiplier)
            .ok_or("Gate Futures BBO bid size overflow")?;
        ask_size = ask_size
            .checked_mul(*multiplier)
            .ok_or("Gate Futures BBO ask size overflow")?;
    }
    let frame = bbo_frame(
        Venue::Gate,
        market_type,
        instrument,
        Some(sequence),
        time_ns,
        received,
        [
            value_decimal(&result["b"], "b")?,
            bid_size,
            value_decimal(&result["a"], "a")?,
            ask_size,
        ],
    )?;
    Ok(vec![(instrument.to_owned(), frame)])
}

fn value_decimal(value: &Value, field: &'static str) -> Result<Decimal, SourceError> {
    let raw = value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_number().map(ToString::to_string))
        .ok_or_else(|| format!("Gate BBO message is missing {field}"))?;
    Decimal::from_str(&raw)
        .map_err(|_| format!("invalid Gate BBO decimal in {field}: {raw}").into())
}

fn value_i64(value: &Value, field: &'static str) -> Result<i64, SourceError> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|raw| raw.parse().ok()))
        .ok_or_else(|| format!("Gate BBO message is missing {field}").into())
}

fn value_u64(value: &Value, field: &'static str) -> Result<u64, SourceError> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|raw| raw.parse().ok()))
        .ok_or_else(|| format!("Gate BBO message is missing {field}").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use adapter_polling::{LifecycleReporter, PollingAdapter, PublicMarketSource};
    use arb_domain::{MarketChannel, Subscription, TickType, market_pair_id};
    use std::collections::HashSet;
    use tokio::sync::{mpsc, watch};
    use tokio::time;
    use tokio_util::sync::CancellationToken;

    fn frame_values(frame: &MarketFrame) -> Vec<(TickType, Decimal)> {
        frame
            .values()
            .iter()
            .map(|value| (value.kind, value.value()))
            .collect()
    }

    #[tokio::test]
    async fn spot_subscription_encodes_channel_and_payload() {
        let mut protocol = GateSpotBboProtocol::new();
        let messages = protocol
            .subscription_messages(&["BTC_USDT".into()], true)
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&messages[0]).unwrap();
        assert_eq!(value["channel"], SPOT_CHANNEL);
        assert_eq!(value["event"], "subscribe");
        assert_eq!(value["payload"][0], "BTC_USDT");
    }

    #[test]
    fn spot_ack_is_ignored_and_error_is_reported() {
        let mut protocol = GateSpotBboProtocol::new();
        assert!(protocol
            .parse(
                r#"{"channel":"spot.book_ticker","event":"subscribe","result":{"status":"success"}}"#,
                2,
            )
            .unwrap()
            .is_empty());
        assert!(protocol
            .parse(
                r#"{"channel":"spot.book_ticker","event":"subscribe","error":{"code":2,"message":"invalid argument"}}"#,
                2,
            )
            .is_err());
    }

    #[test]
    fn spot_bbo_preserves_decimal_fields_and_timestamps() {
        let mut protocol = GateSpotBboProtocol::new();
        let frames = protocol
            .parse(
                r#"{"time_ms":1786783728123,"channel":"spot.book_ticker","event":"update","result":{"t":1786783728123,"u":48733182,"s":"BTC_USDT","b":"19177.7900","B":"0.0003341504","a":"19179.3800","A":"0.0900"}}"#,
                1_786_783_729_000_000_000,
            )
            .unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, "BTC_USDT");
        assert_eq!(frames[0].1.source_sequence(), Some(48_733_182));
        assert_eq!(frames[0].1.time_ns, 1_786_783_728_123_000_000);
        assert_eq!(frames[0].1.timeliness_ns, 877_000_000);
        assert_eq!(
            frame_values(&frames[0].1),
            vec![
                (TickType::BidPrice, Decimal::new(1_917_779, 2)),
                (TickType::BidSize, Decimal::new(3_341_504, 10)),
                (TickType::AskPrice, Decimal::new(1_917_938, 2)),
                (TickType::AskSize, Decimal::new(9, 2)),
            ]
        );
    }

    #[test]
    fn futures_bbo_applies_cached_quanto_multiplier() {
        let (status, _) = tokio::sync::mpsc::channel(1);
        let _adapter = adapter_polling::PollingAdapter::new(
            crate::market_data::gate::futures::GateFuturesSource,
            status,
        );
        let mut protocol = GateFuturesBboProtocol::new().unwrap();
        protocol
            .multipliers
            .insert("BTC_USDT".into(), Decimal::new(1, 4));
        let frames = protocol
            .parse(
                r#"{"channel":"futures.book_ticker","event":"update","result":{"t":1786783728123,"u":"2517661076","s":"BTC_USDT","b":"54696.6","B":37000,"a":"54696.7","A":47061}}"#,
                1_786_783_729_000_000_000,
            )
            .unwrap();
        assert_eq!(
            frame_values(&frames[0].1),
            vec![
                (TickType::BidPrice, Decimal::new(546_966, 1)),
                (TickType::BidSize, Decimal::new(37, 1)),
                (TickType::AskPrice, Decimal::new(546_967, 1)),
                (TickType::AskSize, Decimal::new(47061, 4)),
            ]
        );
        assert_eq!(frames[0].1.time_ns, 1_786_783_728_123_000_000);
    }

    #[test]
    fn empty_side_and_invalid_decimal_are_rejected() {
        let mut protocol = GateSpotBboProtocol::new();
        let empty_side = r#"{"channel":"spot.book_ticker","event":"update","result":{"t":1,"u":1,"s":"BTC_USDT","b":"","B":"0","a":"2","A":"1"}}"#;
        assert!(protocol.parse(empty_side, 2).is_err());
        let invalid = r#"{"channel":"spot.book_ticker","event":"update","result":{"t":1,"u":1,"s":"BTC_USDT","b":"not-a-number","B":"1","a":"2","A":"1"}}"#;
        assert!(protocol.parse(invalid, 2).is_err());
    }

    #[tokio::test]
    #[ignore = "requires live Gate public WebSocket and REST metadata"]
    async fn public_bbo_smoke() {
        // PollingAdapter installs the rustls provider used by the Futures metadata client; the
        // smoke test intentionally calls each product Source.stream directly.
        let (bootstrap_status, _) = mpsc::channel(1);
        let _bootstrap = PollingAdapter::new(
            crate::market_data::gate::spot::GateSpotSource,
            bootstrap_status,
        );
        let spot = Subscription {
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BTC_USDT".into(),
            channel: MarketChannel::BestBidAsk,
        };
        let futures = Subscription {
            venue: Venue::Gate,
            market_type: MarketType::Futures,
            instrument: "BTC_USDT".into(),
            channel: MarketChannel::BestBidAsk,
        };
        assert_public_stream_frame(crate::market_data::gate::spot::GateSpotSource, spot).await;
        assert_public_stream_frame(
            crate::market_data::gate::futures::GateFuturesSource,
            futures,
        )
        .await;
    }

    async fn assert_public_stream_frame<S>(source: S, subscription: Subscription)
    where
        S: PublicMarketSource,
    {
        let market_type = subscription.market_type;
        let expected_pair = market_pair_id(
            subscription.venue,
            subscription.market_type,
            &subscription.instrument,
        );
        let (status, _) = mpsc::channel(16);
        let lifecycle = LifecycleReporter::new(subscription.venue, market_type, status);
        let (desired_tx, desired_rx) = watch::channel(HashSet::from([subscription]));
        let (market_tx, mut market_rx) = mpsc::channel(8);
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            source
                .stream(desired_rx, market_tx, lifecycle, task_shutdown)
                .await
        });
        let frame = match time::timeout(Duration::from_secs(30), market_rx.recv()).await {
            Ok(Some(frame)) => frame,
            Ok(None) => panic!("Gate BBO stream closed before first frame"),
            Err(_) => {
                shutdown.cancel();
                let _ = task.await;
                panic!("Gate BBO stream produced no frame within 30 seconds");
            }
        };
        assert_eq!(frame.pair_id, expected_pair);
        assert_eq!(frame.value_count(), 4);
        assert!(
            frame
                .values()
                .iter()
                .all(|value| value.value() > Decimal::ZERO)
        );
        shutdown.cancel();
        drop(desired_tx);
        let result = time::timeout(Duration::from_secs(5), task)
            .await
            .expect("Gate BBO stream did not stop")
            .expect("Gate BBO stream task panicked");
        assert!(result.is_ok(), "Gate BBO stream failed: {result:?}");
    }
}
