//! Binance 行情功能共用的 BBO WebSocket 请求编码与消息解析。
//!
//! 本模块把统一订阅集合编码为 Binance 控制请求，并将 Spot/衍生品 book-ticker JSON 转为统一
//! `MarketFrame`；它不建立 WebSocket、管理重连状态，也不处理 REST 辅助行情。

use adapter_polling::public_ws::bbo_frame;
use arb_domain::{
    MarketChannel, MarketFrame, MarketType, Subscription, Venue, data_anomaly::DataParseError,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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
    // An unsolicited control error can lack an id and successful acknowledgements omit code/msg.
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
    let value: Value = serde_json::from_str(text).map_err(|_| ProtocolError::Data {
        symbol: None,
        error: DataParseError::unparseable("response"),
    })?;
    let looks_like_book_ticker = value
        .get("e")
        .and_then(Value::as_str)
        .is_some_and(|event| event == "bookTicker")
        || ["u", "s", "b", "B", "a", "A"]
            .iter()
            .any(|field| value.get(*field).is_some());
    if !looks_like_book_ticker {
        return parse_control(text);
    }
    for field in ["u", "s", "b", "B", "a", "A"] {
        if value.get(field).is_none() {
            return Err(ProtocolError::Data {
                symbol: value.get("s").and_then(Value::as_str).map(str::to_owned),
                error: DataParseError::missing(field),
            });
        }
    }
    let symbol = value.get("s").and_then(Value::as_str).map(str::to_owned);
    let ticker: BookTicker = serde_json::from_value(value).map_err(|_| ProtocolError::Data {
        symbol,
        error: DataParseError::unparseable("bbo"),
    })?;
    if market_type == MarketType::UsdmFutures {
        if ticker.event_timestamp_ms.is_none() {
            return Err(ProtocolError::Data {
                symbol: Some(ticker.symbol.clone()),
                error: DataParseError::missing("E"),
            });
        }
        if ticker.transaction_timestamp_ms.is_none() {
            return Err(ProtocolError::Data {
                symbol: Some(ticker.symbol.clone()),
                error: DataParseError::missing("T"),
            });
        }
    }
    let exchange_timestamp_ns = ticker
        .transaction_timestamp_ms
        .or(ticker.event_timestamp_ms)
        .map(milliseconds_to_nanoseconds)
        .transpose()
        .map_err(|_| ProtocolError::Data {
            symbol: Some(ticker.symbol.clone()),
            error: DataParseError::unparseable("timestamp"),
        })?
        .unwrap_or(received_timestamp_ns);
    let frame = bbo_frame(
        Venue::Binance,
        market_type,
        &ticker.symbol,
        Some(ticker.update_id),
        exchange_timestamp_ns,
        received_timestamp_ns,
        [
            parse_decimal("bid price", &ticker.bid_price).map_err(|error| ProtocolError::Data {
                symbol: Some(ticker.symbol.clone()),
                error,
            })?,
            parse_decimal("bid size", &ticker.bid_size).map_err(|error| ProtocolError::Data {
                symbol: Some(ticker.symbol.clone()),
                error,
            })?,
            parse_decimal("ask price", &ticker.ask_price).map_err(|error| ProtocolError::Data {
                symbol: Some(ticker.symbol.clone()),
                error,
            })?,
            parse_decimal("ask size", &ticker.ask_size).map_err(|error| ProtocolError::Data {
                symbol: Some(ticker.symbol.clone()),
                error,
            })?,
        ],
    )
    .map_err(|_| ProtocolError::Data {
        symbol: Some(ticker.symbol.clone()),
        error: DataParseError::implausible("bbo"),
    })?;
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

fn parse_decimal(field: &'static str, value: &str) -> Result<Decimal, DataParseError> {
    Decimal::from_str(value).map_err(|_| DataParseError::unparseable(field))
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
    #[error("Binance public BBO data anomaly for {symbol:?}: {error}")]
    Data {
        symbol: Option<String>,
        error: DataParseError,
    },
    #[error("missing required field {0}")]
    MissingField(&'static str),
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
    use arb_domain::{TickType, market_pair_id};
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
    fn requires_exchange_timestamps_on_usdm_book_ticker() {
        let result = parse_message(
            r#"{"e":"bookTicker","u":400900217,"E":1568014460893,"s":"BTCUSDT","b":"60123.40","B":"2.5","a":"60123.50","A":"3.75"}"#,
            1_568_014_460_900_000_000,
            MarketType::UsdmFutures,
        );
        assert!(matches!(
            result,
            Err(ProtocolError::Data {
                symbol: Some(symbol),
                error: DataParseError {
                    kind: arb_domain::data_anomaly::DataErrorKind::Missing,
                    field: "T",
                },
            }) if symbol == "BTCUSDT"
        ));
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

    #[test]
    fn rejects_invalid_book_ticker_as_data_anomaly() {
        let result = parse_message(
            r#"{"e":"bookTicker","u":400900217,"E":1568014460893,"s":"BTCUSDT","b":"60123.50","B":"0","a":"60123.40","A":"3.75"}"#,
            1_568_014_460_900_000_000,
            MarketType::Spot,
        );
        assert!(matches!(
            result,
            Err(ProtocolError::Data {
                symbol: Some(symbol),
                error: DataParseError {
                    kind: arb_domain::data_anomaly::DataErrorKind::Implausible,
                    ..
                },
            }) if symbol == "BTCUSDT"
        ));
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
