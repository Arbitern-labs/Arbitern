//! Binance 行情功能共用的 BBO WebSocket 请求编码与消息解析。
//!
//! 本模块把统一订阅集合编码为 Binance 控制请求，并将 Spot/衍生品 book-ticker JSON 转为统一
//! `MarketFrame`；它不建立 WebSocket、管理重连状态，也不处理 REST 辅助行情。

use arb_domain::{
    MarketChannel, MarketFrame, MarketFrameError, MarketType, Subscription, TickType, Venue,
    market_pair_id,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Operation {
    Subscribe,
    Unsubscribe,
}

impl Operation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Subscribe => "SUBSCRIBE",
            Self::Unsubscribe => "UNSUBSCRIBE",
        }
    }
}

#[derive(Debug)]
pub(crate) enum Inbound {
    Acknowledged(u64),
    Error {
        request_id: Option<u64>,
        message: String,
    },
    Market(MarketFrame),
}

#[derive(Serialize)]
struct Request {
    method: &'static str,
    params: Vec<String>,
    id: u64,
}

#[derive(Deserialize)]
struct ControlResponse {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    msg: Option<String>,
}

#[derive(Deserialize)]
struct BookTicker {
    #[serde(rename = "u")]
    update_id: u64,
    #[serde(rename = "E", default)]
    event_timestamp_ms: Option<i64>,
    #[serde(rename = "T", default)]
    transaction_timestamp_ms: Option<i64>,
    #[serde(rename = "s")]
    symbol: String,
    #[serde(rename = "b")]
    bid_price: String,
    #[serde(rename = "B")]
    bid_size: String,
    #[serde(rename = "a")]
    ask_price: String,
    #[serde(rename = "A")]
    ask_size: String,
}

pub(crate) fn subscription_request<'a, I>(
    operation: Operation,
    subscriptions: I,
    request_id: u64,
) -> Result<String, ProtocolError>
where
    I: IntoIterator<Item = &'a Subscription>,
{
    let params = subscriptions
        .into_iter()
        .map(subscription_to_stream)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(serde_json::to_string(&Request {
        method: operation.as_str(),
        params,
        id: request_id,
    })?)
}

pub(crate) fn parse_message(
    text: &str,
    received_timestamp_ns: i64,
    market_type: MarketType,
) -> Result<Vec<Inbound>, ProtocolError> {
    let ticker: BookTicker = match serde_json::from_str(text) {
        Ok(ticker) => ticker,
        Err(market_error) => return parse_control(text).map_err(|_| market_error.into()),
    };
    let exchange_timestamp_ns = ticker
        .transaction_timestamp_ms
        .or(ticker.event_timestamp_ms)
        .map(milliseconds_to_nanoseconds)
        .transpose()?
        .unwrap_or(received_timestamp_ns);
    let timeliness = received_timestamp_ns.saturating_sub(exchange_timestamp_ns);
    let frame = MarketFrame::new(
        market_pair_id(Venue::Binance, market_type, &ticker.symbol),
        Some(ticker.update_id),
        exchange_timestamp_ns,
        timeliness,
        [
            (
                TickType::BidPrice,
                parse_decimal("bid price", &ticker.bid_price)?,
            ),
            (
                TickType::BidSize,
                parse_decimal("bid size", &ticker.bid_size)?,
            ),
            (
                TickType::AskPrice,
                parse_decimal("ask price", &ticker.ask_price)?,
            ),
            (
                TickType::AskSize,
                parse_decimal("ask size", &ticker.ask_size)?,
            ),
        ],
    )?;
    Ok(vec![Inbound::Market(frame)])
}

fn parse_control(text: &str) -> Result<Vec<Inbound>, ProtocolError> {
    let response: ControlResponse = serde_json::from_str(text)?;
    if let Some(code) = response.code {
        return Ok(vec![Inbound::Error {
            request_id: response.id,
            message: format!(
                "code={code} message={}",
                response.msg.as_deref().unwrap_or("unknown")
            ),
        }]);
    }

    let request_id = response.id.ok_or(ProtocolError::MissingField("id"))?;
    Ok(vec![Inbound::Acknowledged(request_id)])
}

fn subscription_to_stream(subscription: &Subscription) -> Result<String, ProtocolError> {
    if subscription.venue != Venue::Binance {
        return Err(ProtocolError::WrongVenue);
    }
    if subscription.channel != MarketChannel::BestBidAsk {
        return Err(ProtocolError::UnsupportedChannel);
    }
    Ok(format!(
        "{}@bookTicker",
        subscription.instrument.to_ascii_lowercase()
    ))
}

fn parse_decimal(field: &'static str, value: &str) -> Result<Decimal, ProtocolError> {
    Decimal::from_str(value).map_err(|_| ProtocolError::InvalidNumber(field, value.to_owned()))
}

fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, ProtocolError> {
    value
        .checked_mul(1_000_000)
        .ok_or(ProtocolError::TimestampOutOfRange(value))
}

#[derive(Debug, Error)]
pub(crate) enum ProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Frame(#[from] MarketFrameError),
    #[error("missing required field {0}")]
    MissingField(&'static str),
    #[error("invalid number in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("millisecond timestamp cannot be represented as nanoseconds: {0}")]
    TimestampOutOfRange(i64),
    #[error("only best-bid-ask subscriptions are supported")]
    UnsupportedChannel,
    #[error("subscription belongs to another venue")]
    WrongVenue,
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::MarketType;
    use arb_engine_core::TickStore;
    use std::{collections::HashSet, sync::Arc};
    use std::{hint::black_box, time::Instant};
    use tokio::sync::mpsc;

    fn subscription() -> Subscription {
        Subscription {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            channel: MarketChannel::BestBidAsk,
        }
    }

    #[test]
    fn serializes_book_ticker_subscription() {
        let item = subscription();
        let json = subscription_request(Operation::Subscribe, [&item], 7).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["method"], "SUBSCRIBE");
        assert_eq!(value["params"][0], "btcusdt@bookTicker");
        assert_eq!(value["id"], 7);
    }

    #[test]
    fn parses_subscription_acknowledgement() {
        let result =
            parse_message(r#"{"result":null,"id":7}"#, 100, MarketType::UsdmFutures).unwrap();
        assert!(matches!(result.as_slice(), [Inbound::Acknowledged(7)]));
    }

    #[test]
    fn parses_book_ticker_event() {
        let result = parse_message(
            r#"{"e":"bookTicker","u":400900217,"E":1568014460893,"T":1568014460891,"s":"BTCUSDT","b":"60123.40","B":"2.5","a":"60123.50","A":"3.75"}"#,
            1_568_014_460_900_000_000,
            MarketType::UsdmFutures,
        )
        .unwrap();

        let [Inbound::Market(frame)] = result.as_slice() else {
            panic!("expected one atomic BBO frame");
        };
        assert_eq!(
            frame.pair_id,
            market_pair_id(Venue::Binance, MarketType::UsdmFutures, "BTCUSDT")
        );
        assert_eq!(frame.source_sequence(), Some(400_900_217));
        assert_eq!(frame.time_ns, 1_568_014_460_891_000_000);
        assert_eq!(frame.timeliness_ns, 9_000_000);
        assert_eq!(frame.values()[0].kind, TickType::BidPrice);
        assert_eq!(frame.values()[0].value().to_string(), "60123.40");
        assert_eq!(frame.values()[1].kind, TickType::BidSize);
        assert_eq!(frame.values()[1].value().to_string(), "2.5");
        assert_eq!(frame.values()[2].kind, TickType::AskPrice);
        assert_eq!(frame.values()[2].value().to_string(), "60123.50");
        assert_eq!(frame.values()[3].kind, TickType::AskSize);
        assert_eq!(frame.values()[3].value().to_string(), "3.75");
    }

    #[test]
    fn reports_server_error() {
        let result = parse_message(
            r#"{"code":2,"msg":"Invalid request","id":9}"#,
            100,
            MarketType::UsdmFutures,
        )
        .unwrap();
        assert!(matches!(
            result.as_slice(),
            [Inbound::Error {
                request_id: Some(9),
                ..
            }]
        ));
    }

    #[test]
    fn parses_spot_book_ticker_without_exchange_timestamp() {
        let result = parse_message(
            r#"{"u":400900217,"s":"BTCUSDT","b":"60123.40","B":"2.5","a":"60123.50","A":"3.75"}"#,
            1_568_014_460_900_000_000,
            MarketType::Spot,
        )
        .unwrap();

        let [Inbound::Market(frame)] = result.as_slice() else {
            panic!("expected one BBO frame");
        };
        assert_eq!(
            frame.pair_id,
            market_pair_id(Venue::Binance, MarketType::Spot, "BTCUSDT")
        );
        assert_eq!(frame.time_ns, 1_568_014_460_900_000_000);
        assert_eq!(frame.timeliness_ns, 0);
        assert_eq!(frame.value_count(), 4);
    }

    #[test]
    fn preserves_cross_margin_identity_on_the_shared_public_feed() {
        let result = parse_message(
            r#"{"u":400900217,"s":"BTCUSDT","b":"60123.40","B":"2.5","a":"60123.50","A":"3.75"}"#,
            1_568_014_460_900_000_000,
            MarketType::CrossMargin,
        )
        .unwrap();

        let [Inbound::Market(frame)] = result.as_slice() else {
            panic!("expected one BBO frame");
        };
        assert_eq!(
            frame.pair_id,
            market_pair_id(Venue::Binance, MarketType::CrossMargin, "BTCUSDT")
        );
    }

    /// Reproducible local latency probe; run explicitly in release mode with `--nocapture`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "manual latency probe"]
    async fn benchmark_spot_market_frame_to_tick_store() {
        const WARMUP_ITERATIONS: usize = 20_000;
        const MEASURED_ITERATIONS: usize = 200_000;
        const ROUNDS: usize = 7;

        let frame = MarketFrame::new(
            market_pair_id(Venue::Binance, MarketType::Spot, "BTCUSDT"),
            Some(400_900_217),
            1_568_014_460_900_000_000,
            0,
            [
                (TickType::BidPrice, Decimal::new(6_012_340, 2)),
                (TickType::BidSize, Decimal::new(25, 1)),
                (TickType::AskPrice, Decimal::new(6_012_350, 2)),
                (TickType::AskSize, Decimal::new(375, 2)),
            ],
        )
        .unwrap();
        let _ = measure_same_task(frame, WARMUP_ITERATIONS).await;
        let _ = measure_cross_task(frame, WARMUP_ITERATIONS).await;

        let mut same_task_samples = Vec::with_capacity(ROUNDS);
        let mut cross_task_samples = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            same_task_samples.push(
                measure_same_task(frame, MEASURED_ITERATIONS)
                    .await
                    .as_nanos()
                    / MEASURED_ITERATIONS as u128,
            );
            cross_task_samples.push(
                measure_cross_task(frame, MEASURED_ITERATIONS)
                    .await
                    .as_nanos()
                    / MEASURED_ITERATIONS as u128,
            );
        }
        same_task_samples.sort_unstable();
        cross_task_samples.sort_unstable();

        println!(
            "Binance Spot MarketFrame -> bounded mpsc -> TickStore (same task): min={}ns median={}ns max={}ns/event",
            same_task_samples[0],
            same_task_samples[ROUNDS / 2],
            same_task_samples[ROUNDS - 1]
        );
        println!(
            "Binance Spot MarketFrame -> bounded mpsc -> TickStore (producer/consumer tasks): min={}ns median={}ns max={}ns/event",
            cross_task_samples[0],
            cross_task_samples[ROUNDS / 2],
            cross_task_samples[ROUNDS - 1]
        );
    }

    async fn measure_same_task(frame: MarketFrame, iterations: usize) -> std::time::Duration {
        let (tx, mut rx) = mpsc::channel(1);
        let store = TickStore::new();
        store.reset(HashSet::from([frame.pair_id])).await;
        let started = Instant::now();
        for _ in 0..iterations {
            tx.send(black_box(frame)).await.unwrap();
            let _ = store.apply(rx.recv().await.unwrap()).await;
        }
        let elapsed = started.elapsed();
        assert_eq!(store.len().await, 4);
        elapsed
    }

    async fn measure_cross_task(frame: MarketFrame, iterations: usize) -> std::time::Duration {
        let (tx, mut rx) = mpsc::channel(8_192);
        let store = Arc::new(TickStore::new());
        store.reset(HashSet::from([frame.pair_id])).await;
        let consumer_store = Arc::clone(&store);
        let consumer = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                let _ = consumer_store.apply(frame).await;
            }
        });

        let started = Instant::now();
        for _ in 0..iterations {
            tx.send(black_box(frame)).await.unwrap();
        }
        drop(tx);
        consumer.await.unwrap();
        let elapsed = started.elapsed();
        assert_eq!(store.len().await, 4);
        elapsed
    }

    #[tokio::test]
    async fn bounded_queue_backpressures_without_overwriting_frames() {
        const FRAME_COUNT: u64 = 1_000;
        let (tx, mut rx) = mpsc::channel(1);
        let pair_id = market_pair_id(Venue::Binance, MarketType::Spot, "BTCUSDT");
        let producer = tokio::spawn(async move {
            for sequence in 1..=FRAME_COUNT {
                let frame = MarketFrame::new(
                    pair_id,
                    Some(sequence),
                    i64::try_from(sequence).unwrap(),
                    0,
                    [(TickType::LastPrice, Decimal::from(sequence))],
                )
                .unwrap();
                tx.send(frame).await.unwrap();
            }
        });

        let mut received = 0;
        while let Some(frame) = rx.recv().await {
            received += 1;
            assert_eq!(frame.source_sequence(), Some(received));
            tokio::task::yield_now().await;
        }
        producer.await.unwrap();
        assert_eq!(received, FRAME_COUNT);
    }
}
