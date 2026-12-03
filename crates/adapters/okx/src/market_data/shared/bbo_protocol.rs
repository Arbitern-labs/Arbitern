//! 编解码 OKX public `bbo-tbt` 频道并构造原子 BBO 帧。
//! 协议状态仅保存当前产品身份；连接生命周期、订阅差量、心跳发送和队列投递不属于本模块。

use adapter_polling::public_ws::{BboProtocol, bbo_frame};
use adapter_polling::{PublicDataError, SourceError, milliseconds_to_nanoseconds};
use arb_domain::{MarketFrame, MarketType, Venue, data_anomaly::DataParseError};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;
use std::str::FromStr;
use thiserror::Error;

const WS_URL: &str = "wss://ws.okx.com:8443/ws/v5/public";

pub(crate) struct OkxBboProtocol {
    market_type: MarketType,
}

impl OkxBboProtocol {
    pub(crate) const fn new(market_type: MarketType) -> Self {
        Self { market_type }
    }
}

#[async_trait]
impl BboProtocol for OkxBboProtocol {
    fn url(&self) -> &str {
        WS_URL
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
            return Err(OkxBboProtocolError::EmptyInstrument(instrument.clone()).into());
        }
        let args = instruments
            .iter()
            .map(|instrument| OkxSubscriptionArg {
                channel: "bbo-tbt",
                instrument,
            })
            .collect::<Vec<_>>();
        Ok(vec![serde_json::to_string(&OkxSubscriptionRequest {
            op: if subscribe {
                "subscribe"
            } else {
                "unsubscribe"
            },
            args,
        })?])
    }

    fn heartbeat(&self) -> String {
        "ping".to_owned()
    }

    fn parse(
        &mut self,
        text: &str,
        received_timestamp_ns: i64,
    ) -> Result<Vec<(String, MarketFrame)>, SourceError> {
        if text.trim() == "pong" {
            return Ok(Vec::new());
        }
        let root: Value = serde_json::from_str(text).map_err(|_| PublicDataError {
            symbol: None,
            error: DataParseError::unparseable("response"),
        })?;
        if let Some(event) = root.get("event").and_then(Value::as_str) {
            return match event {
                "error" => Err(OkxBboProtocolError::Server {
                    code: root
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_owned(),
                    message: root
                        .get("msg")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_owned(),
                }
                .into()),
                _ => Ok(Vec::new()),
            };
        }

        let Some(arg) = root.get("arg") else {
            return Ok(Vec::new());
        };
        if arg.get("channel").and_then(Value::as_str) != Some("bbo-tbt") {
            return Ok(Vec::new());
        }
        let instrument = arg
            .get("instId")
            .and_then(Value::as_str)
            .ok_or(OkxBboProtocolError::MissingField("arg.instId"))
            .map_err(|error| error.into_source_error(None))?;
        let data = root
            .get("data")
            .and_then(Value::as_array)
            .ok_or(OkxBboProtocolError::MissingField("data"))
            .map_err(|error| error.into_source_error(Some(instrument.to_owned())))?;
        if data.is_empty() {
            return Err(Box::new(PublicDataError {
                symbol: Some(instrument.to_owned()),
                error: DataParseError::missing("bbo"),
            }));
        }
        data.iter()
            .map(|item| self.parse_item(instrument, item, received_timestamp_ns))
            .collect()
    }

    fn reset(&mut self) {}
}

#[derive(Serialize)]
struct OkxSubscriptionRequest<'a> {
    op: &'a str,
    args: Vec<OkxSubscriptionArg<'a>>,
}

#[derive(Serialize)]
struct OkxSubscriptionArg<'a> {
    channel: &'static str,
    #[serde(rename = "instId")]
    instrument: &'a str,
}

impl OkxBboProtocol {
    fn parse_item(
        &self,
        instrument: &str,
        item: &Value,
        received_timestamp_ns: i64,
    ) -> Result<(String, MarketFrame), SourceError> {
        let timestamp_ms = integer(item.get("ts"), "ts")
            .map_err(|error| error.into_source_error(Some(instrument.to_owned())))?;
        let time_ns = milliseconds_to_nanoseconds(timestamp_ms).map_err(|_| PublicDataError {
            symbol: Some(instrument.to_owned()),
            error: DataParseError::unparseable("timestamp"),
        })?;
        let bid = level(item.get("bids"), "bid")
            .map_err(|error| error.into_source_error(Some(instrument.to_owned())))?;
        let ask = level(item.get("asks"), "ask")
            .map_err(|error| error.into_source_error(Some(instrument.to_owned())))?;
        let sequence = item
            .get("seqId")
            .map(|value| unsigned(value, "seqId"))
            .transpose()
            .map_err(|error| error.into_source_error(Some(instrument.to_owned())))?
            .flatten();
        let frame = bbo_frame(
            Venue::Okx,
            self.market_type,
            instrument,
            sequence,
            time_ns,
            received_timestamp_ns,
            [bid.0, bid.1, ask.0, ask.1],
        )
        .map_err(|_| PublicDataError {
            symbol: Some(instrument.to_owned()),
            error: DataParseError::implausible("bbo"),
        })?;
        Ok((instrument.to_owned(), frame))
    }
}

fn level(
    value: Option<&Value>,
    side: &'static str,
) -> Result<(Decimal, Decimal), OkxBboProtocolError> {
    let values = value
        .and_then(Value::as_array)
        .and_then(|levels| levels.first())
        .and_then(Value::as_array)
        .ok_or(OkxBboProtocolError::MissingField(if side == "bid" {
            "bids[0]"
        } else {
            "asks[0]"
        }))?;
    if values.len() < 2 {
        return Err(OkxBboProtocolError::InvalidLevel(side));
    }
    Ok((decimal(&values[0], side)?, decimal(&values[1], side)?))
}

fn decimal(value: &Value, field: &'static str) -> Result<Decimal, OkxBboProtocolError> {
    let raw = value
        .as_str()
        .ok_or(OkxBboProtocolError::MissingField(field))?;
    Decimal::from_str(raw).map_err(|_| OkxBboProtocolError::InvalidNumber(field, raw.to_owned()))
}

fn integer(value: Option<&Value>, field: &'static str) -> Result<i64, OkxBboProtocolError> {
    match value {
        Some(Value::Number(value)) => value
            .as_i64()
            .ok_or(OkxBboProtocolError::InvalidInteger(field)),
        Some(Value::String(value)) => value
            .parse()
            .map_err(|_| OkxBboProtocolError::InvalidInteger(field)),
        _ => Err(OkxBboProtocolError::MissingField(field)),
    }
}

fn unsigned(value: &Value, field: &'static str) -> Result<Option<u64>, OkxBboProtocolError> {
    let parsed = match value {
        Value::Number(value) => value.as_u64(),
        Value::String(value) => value.parse().ok(),
        _ => None,
    };
    parsed
        .map(Some)
        .ok_or(OkxBboProtocolError::InvalidInteger(field))
}

impl OkxBboProtocolError {
    fn into_source_error(self, symbol: Option<String>) -> SourceError {
        let error = match &self {
            Self::MissingField(field) => Some(DataParseError::missing(field)),
            Self::InvalidLevel(side) => Some(DataParseError::unparseable(side)),
            Self::InvalidNumber(field, _) | Self::InvalidInteger(field) => {
                Some(DataParseError::unparseable(field))
            }
            Self::EmptyInstrument(_) | Self::Server { .. } => None,
        };
        match error {
            Some(error) => Box::new(PublicDataError { symbol, error }),
            None => Box::new(self),
        }
    }
}

#[derive(Debug, Error)]
enum OkxBboProtocolError {
    #[error("OKX BBO instrument is empty: {0}")]
    EmptyInstrument(String),
    #[error("OKX BBO server error code={code}: {message}")]
    Server { code: String, message: String },
    #[error("OKX BBO message is missing {0}")]
    MissingField(&'static str),
    #[error("OKX BBO {0} level has fewer than two values")]
    InvalidLevel(&'static str),
    #[error("invalid OKX BBO decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("invalid OKX BBO integer in {0}")]
    InvalidInteger(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn encodes_subscribe_and_unsubscribe_exactly() {
        let mut protocol = OkxBboProtocol::new(MarketType::Spot);
        let instruments = vec!["BTC-USDT".to_owned()];
        assert_eq!(
            protocol
                .subscription_messages(&instruments, true)
                .await
                .unwrap(),
            vec![r#"{"op":"subscribe","args":[{"channel":"bbo-tbt","instId":"BTC-USDT"}]}"#]
        );
        assert_eq!(
            protocol
                .subscription_messages(&instruments, false)
                .await
                .unwrap(),
            vec![r#"{"op":"unsubscribe","args":[{"channel":"bbo-tbt","instId":"BTC-USDT"}]}"#]
        );
    }

    #[test]
    fn parses_atomic_spot_and_cross_margin_frames() {
        for market_type in [MarketType::Spot, MarketType::CrossMargin] {
            let mut protocol = OkxBboProtocol::new(market_type);
            let parsed = protocol
                .parse(
                    r#"{"arg":{"channel":"bbo-tbt","instId":"BTC-USDT"},"data":[{"bids":[["60000.1","2.5","0","2"]],"asks":[["60000.2","3.5","0","1"]],"ts":"1720000000000","seqId":42}]}"#,
                    1_720_000_000_002_000_000,
                )
                .unwrap();
            let (instrument, frame) = &parsed[0];
            assert_eq!(instrument, "BTC-USDT");
            assert_eq!(frame.source_sequence(), Some(42));
            assert_eq!(frame.time_ns, 1_720_000_000_000_000_000);
            assert_eq!(frame.values().len(), 4);
            assert_eq!(frame.values()[0].value(), Decimal::new(600_001, 1));
            assert_eq!(
                frame.pair_id,
                arb_domain::market_pair_id(Venue::Okx, market_type, instrument)
            );
        }
    }

    #[test]
    fn ignores_confirmations_and_pong_but_rejects_service_errors() {
        let mut protocol = OkxBboProtocol::new(MarketType::Spot);
        assert!(protocol.parse("pong", 1).unwrap().is_empty());
        assert!(
            protocol
                .parse(
                    r#"{"event":"subscribe","arg":{"channel":"bbo-tbt","instId":"BTC-USDT"}}"#,
                    1
                )
                .unwrap()
                .is_empty()
        );
        assert!(
            protocol
                .parse(r#"{"event":"error","code":"60012","msg":"bad request"}"#, 1)
                .is_err()
        );
    }

    #[test]
    fn rejects_invalid_or_single_sided_books() {
        let mut protocol = OkxBboProtocol::new(MarketType::Spot);
        for data in [
            r#"{"bids":[["60000.1","2.5"]],"asks":[],"ts":"1720000000000"}"#,
            r#"{"bids":[["-1","2.5"]],"asks":[["2","3.5"]],"ts":"1720000000000"}"#,
            r#"{"bids":[["3","2.5"]],"asks":[["2","3.5"]],"ts":"1720000000000"}"#,
        ] {
            let text =
                format!(r#"{{"arg":{{"channel":"bbo-tbt","instId":"BTC-USDT"}},"data":[{data}]}}"#);
            assert!(protocol.parse(&text, 1).is_err());
        }
    }
}
