//! 编解码 Bybit V5 `orderbook.1` 公共 WS 频道并构造原子 BBO 帧。
//! Spot 与 linear 只共享无状态 wire 规则；连接、订阅差量、心跳发送、重连和队列投递由
//! `adapter_polling::public_ws` 负责，账户和订单协议不属于本模块。

use adapter_polling::public_ws::{BboProtocol, bbo_frame};
use adapter_polling::{SourceError, milliseconds_to_nanoseconds};
use arb_domain::{MarketFrame, MarketType, Venue};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;
use std::str::FromStr;
use thiserror::Error;

const SPOT_WS_URL: &str = "wss://stream.bybit.com/v5/public/spot";
const LINEAR_WS_URL: &str = "wss://stream.bybit.com/v5/public/linear";

pub(crate) struct BybitBboProtocol {
    market_type: MarketType,
    url: &'static str,
}

impl BybitBboProtocol {
    pub(crate) const fn new(market_type: MarketType) -> Self {
        match market_type {
            MarketType::Spot => Self {
                market_type,
                url: SPOT_WS_URL,
            },
            MarketType::Futures => Self {
                market_type,
                url: LINEAR_WS_URL,
            },
            _ => panic!("Bybit BBO only supports Spot and linear Futures"),
        }
    }
}

#[async_trait]
impl BboProtocol for BybitBboProtocol {
    fn url(&self) -> &str {
        self.url
    }

    async fn subscription_messages(
        &mut self,
        instruments: &[String],
        subscribe: bool,
    ) -> Result<Vec<String>, SourceError> {
        if instruments.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(instrument) = instruments.iter().find(|instrument| instrument.is_empty()) {
            return Err(BybitBboProtocolError::EmptyInstrument(instrument.clone()).into());
        }
        let args = instruments
            .chunks(if self.market_type == MarketType::Spot {
                10
            } else {
                instruments.len()
            })
            .map(|chunk| {
                let args = chunk
                    .iter()
                    .map(|instrument| format!("orderbook.1.{instrument}"))
                    .collect::<Vec<_>>();
                serde_json::to_string(&BybitSubscriptionRequest {
                    op: if subscribe {
                        "subscribe"
                    } else {
                        "unsubscribe"
                    },
                    args,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(args)
    }

    fn heartbeat(&self) -> String {
        r#"{"op":"ping"}"#.to_owned()
    }

    fn parse(
        &mut self,
        text: &str,
        received_timestamp_ns: i64,
    ) -> Result<Vec<(String, MarketFrame)>, SourceError> {
        let root: Value = serde_json::from_str(text)?;
        if root.get("success").and_then(Value::as_bool) == Some(false)
            || root
                .get("retCode")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0)
            || root
                .get("ret_code")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0)
        {
            return Err(BybitBboProtocolError::Server {
                code: root
                    .get("retCode")
                    .or_else(|| root.get("ret_code"))
                    .map_or_else(|| "unknown".to_owned(), Value::to_string),
                message: root
                    .get("retMsg")
                    .or_else(|| root.get("ret_msg"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned(),
            }
            .into());
        }
        if root.get("op").is_some() || root.get("success").is_some() {
            return Ok(Vec::new());
        }

        let Some(topic) = root.get("topic").and_then(Value::as_str) else {
            return Ok(Vec::new());
        };
        let prefix = "orderbook.1.";
        let Some(instrument) = topic.strip_prefix(prefix) else {
            return Ok(Vec::new());
        };
        if instrument.is_empty() {
            return Err(BybitBboProtocolError::MissingField("topic symbol").into());
        }
        let message_type = root
            .get("type")
            .and_then(Value::as_str)
            .ok_or(BybitBboProtocolError::MissingField("type"))?;
        if message_type != "snapshot" {
            return Err(
                BybitBboProtocolError::UnsupportedMessageType(message_type.to_owned()).into(),
            );
        }
        let data = root
            .get("data")
            .ok_or(BybitBboProtocolError::MissingField("data"))?;
        let data_instrument = data
            .get("s")
            .and_then(Value::as_str)
            .ok_or(BybitBboProtocolError::MissingField("data.s"))?;
        if data_instrument != instrument {
            return Err(BybitBboProtocolError::InstrumentMismatch {
                topic: instrument.to_owned(),
                data: data_instrument.to_owned(),
            }
            .into());
        }
        let bid = level(data.get("b"), "bid")?;
        let ask = level(data.get("a"), "ask")?;
        let timestamp_ms = integer(root.get("cts").or_else(|| root.get("ts")), "cts/ts")?;
        let time_ns = milliseconds_to_nanoseconds(timestamp_ms)?;
        let sequence = unsigned(data.get("u").or_else(|| data.get("seq")), "u/seq")?;
        let frame = bbo_frame(
            Venue::Bybit,
            self.market_type,
            instrument,
            Some(sequence),
            time_ns,
            received_timestamp_ns,
            [bid.0, bid.1, ask.0, ask.1],
        )?;
        Ok(vec![(instrument.to_owned(), frame)])
    }

    fn reset(&mut self) {}
}

#[derive(Serialize)]
struct BybitSubscriptionRequest<'a> {
    op: &'a str,
    args: Vec<String>,
}

fn level(value: Option<&Value>, side: &'static str) -> Result<(Decimal, Decimal), SourceError> {
    let values = value
        .and_then(Value::as_array)
        .and_then(|levels| levels.first())
        .and_then(Value::as_array)
        .ok_or(BybitBboProtocolError::MissingField(if side == "bid" {
            "data.b[0]"
        } else {
            "data.a[0]"
        }))?;
    if values.len() < 2 {
        return Err(BybitBboProtocolError::InvalidLevel(side).into());
    }
    Ok((decimal(&values[0], side)?, decimal(&values[1], side)?))
}

fn decimal(value: &Value, field: &'static str) -> Result<Decimal, SourceError> {
    let raw = value
        .as_str()
        .ok_or(BybitBboProtocolError::MissingField(field))?;
    Decimal::from_str(raw)
        .map_err(|_| BybitBboProtocolError::InvalidNumber(field, raw.to_owned()).into())
}

fn integer(value: Option<&Value>, field: &'static str) -> Result<i64, SourceError> {
    match value {
        Some(Value::Number(value)) => value
            .as_i64()
            .ok_or(BybitBboProtocolError::InvalidInteger(field).into()),
        Some(Value::String(value)) => value
            .parse()
            .map_err(|_| BybitBboProtocolError::InvalidInteger(field).into()),
        _ => Err(BybitBboProtocolError::MissingField(field).into()),
    }
}

fn unsigned(value: Option<&Value>, field: &'static str) -> Result<u64, SourceError> {
    match value {
        Some(Value::Number(value)) => value
            .as_u64()
            .ok_or(BybitBboProtocolError::InvalidInteger(field).into()),
        Some(Value::String(value)) => value
            .parse()
            .map_err(|_| BybitBboProtocolError::InvalidInteger(field).into()),
        _ => Err(BybitBboProtocolError::MissingField(field).into()),
    }
}

#[derive(Debug, Error)]
enum BybitBboProtocolError {
    #[error("Bybit BBO instrument is empty: {0}")]
    EmptyInstrument(String),
    #[error("Bybit BBO server error code={code}: {message}")]
    Server { code: String, message: String },
    #[error("Bybit BBO message is missing {0}")]
    MissingField(&'static str),
    #[error("Bybit level-1 BBO does not support message type {0}")]
    UnsupportedMessageType(String),
    #[error("Bybit BBO topic symbol {topic} differs from data symbol {data}")]
    InstrumentMismatch { topic: String, data: String },
    #[error("Bybit BBO {0} level has fewer than two values")]
    InvalidLevel(&'static str),
    #[error("invalid Bybit BBO decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("invalid Bybit BBO integer in {0}")]
    InvalidInteger(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn encodes_product_specific_subscriptions_and_heartbeat() {
        let instruments = vec!["BTCUSDT".to_owned()];
        let mut spot = BybitBboProtocol::new(MarketType::Spot);
        assert_eq!(spot.url(), SPOT_WS_URL);
        assert_eq!(spot.heartbeat(), r#"{"op":"ping"}"#);
        assert_eq!(
            spot.subscription_messages(&instruments, true)
                .await
                .unwrap(),
            vec![r#"{"op":"subscribe","args":["orderbook.1.BTCUSDT"]}"#]
        );
        assert_eq!(
            spot.subscription_messages(&instruments, false)
                .await
                .unwrap(),
            vec![r#"{"op":"unsubscribe","args":["orderbook.1.BTCUSDT"]}"#]
        );
        assert_eq!(
            BybitBboProtocol::new(MarketType::Futures).url(),
            LINEAR_WS_URL
        );
    }

    #[tokio::test]
    async fn chunks_spot_subscriptions_at_the_official_ten_topic_limit() {
        let instruments = (0..12)
            .map(|index| format!("COIN{index}USDT"))
            .collect::<Vec<_>>();
        let mut spot = BybitBboProtocol::new(MarketType::Spot);
        let messages = spot
            .subscription_messages(&instruments, true)
            .await
            .unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(
            serde_json::from_str::<Value>(&messages[0]).unwrap()["args"]
                .as_array()
                .unwrap()
                .len(),
            10
        );
        assert_eq!(
            serde_json::from_str::<Value>(&messages[1]).unwrap()["args"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            serde_json::from_str::<Value>(&messages[0]).unwrap()["args"][0],
            "orderbook.1.COIN0USDT"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&messages[1]).unwrap()["args"][1],
            "orderbook.1.COIN11USDT"
        );

        let mut linear = BybitBboProtocol::new(MarketType::Futures);
        let linear_messages = linear
            .subscription_messages(&instruments, true)
            .await
            .unwrap();
        assert_eq!(linear_messages.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&linear_messages[0]).unwrap()["args"]
                .as_array()
                .unwrap()
                .len(),
            12
        );
    }

    #[test]
    fn parses_spot_and_linear_identity_with_cts_and_u() {
        for market_type in [MarketType::Spot, MarketType::Futures] {
            let mut protocol = BybitBboProtocol::new(market_type);
            let parsed = protocol
                .parse(
                    r#"{"topic":"orderbook.1.BTCUSDT","type":"snapshot","ts":1720000000000,"data":{"s":"BTCUSDT","b":[["60000.1","2.5"]],"a":[["60000.2","3.5"]],"u":42,"seq":99},"cts":1719999999999}"#,
                    1_720_000_000_002_000_000,
                )
                .unwrap();
            let (instrument, frame) = &parsed[0];
            assert_eq!(instrument, "BTCUSDT");
            assert_eq!(frame.source_sequence(), Some(42));
            assert_eq!(frame.time_ns, 1_719_999_999_999_000_000);
            assert_eq!(
                frame.pair_id,
                arb_domain::market_pair_id(Venue::Bybit, market_type, instrument)
            );
            assert_eq!(frame.values().len(), 4);
        }
    }

    #[test]
    fn ignores_confirmations_and_pong_but_rejects_service_errors() {
        let mut protocol = BybitBboProtocol::new(MarketType::Spot);
        assert!(protocol.parse(r#"{"op":"pong"}"#, 1).unwrap().is_empty());
        assert!(
            protocol
                .parse(r#"{"op":"subscribe","success":true}"#, 1)
                .unwrap()
                .is_empty()
        );
        assert!(
            protocol
                .parse(
                    r#"{"op":"subscribe","success":false,"ret_msg":"bad request"}"#,
                    1
                )
                .is_err()
        );
    }

    #[test]
    fn rejects_delta_single_sided_negative_and_crossed_books() {
        let mut protocol = BybitBboProtocol::new(MarketType::Spot);
        for (kind, data) in [
            ("delta", ""),
            (
                "snapshot",
                r#"{"b":[["60000.1","2.5"]],"a":[],"s":"BTCUSDT","u":42}"#,
            ),
            (
                "snapshot",
                r#"{"b":[["-1","2.5"]],"a":[["2","3.5"]],"s":"BTCUSDT","u":42}"#,
            ),
            (
                "snapshot",
                r#"{"b":[["3","2.5"]],"a":[["2","3.5"]],"s":"BTCUSDT","u":42}"#,
            ),
        ] {
            let text = if kind == "delta" {
                r#"{"topic":"orderbook.1.BTCUSDT","type":"delta","ts":1720000000000,"data":{"s":"BTCUSDT","b":[],"a":[],"u":42},"cts":1720000000000}"#.to_owned()
            } else {
                format!(
                    r#"{{"topic":"orderbook.1.BTCUSDT","type":"snapshot","ts":1720000000000,"data":{data},"cts":1720000000000}}"#
                )
            };
            assert!(protocol.parse(&text, 1).is_err());
        }
    }
}
