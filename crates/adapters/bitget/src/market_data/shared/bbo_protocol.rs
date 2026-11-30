//! Bitget UTA v3 `books1` 公共 WebSocket 的 BBO 编解码。
//! 输入是单帧 JSON 和产品订阅，输出是只含 bid/ask 价量四值的统一 `MarketFrame`；连接、重连、心跳和订阅生命周期由 `adapter_polling::public_ws` 负责。
//! 本模块不解析 ticker、成交量或其他辅助行情，也不处理 REST、账户和订单协议。
use adapter_polling::public_ws::{BboProtocol, bbo_frame};
use adapter_polling::{SourceError, milliseconds_to_nanoseconds};
use arb_domain::{MarketFrame, MarketType, Venue};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::str::FromStr;
use thiserror::Error;

const PUBLIC_WS_URL: &str = "wss://ws.bitget.com/v3/ws/public";
const BBO_TOPIC: &str = "books1";

pub(crate) struct BitgetBboProtocol {
    market_type: MarketType,
}

impl BitgetBboProtocol {
    pub(crate) const fn new(market_type: MarketType) -> Self {
        Self { market_type }
    }

    fn inst_type(&self) -> &'static str {
        match self.market_type {
            MarketType::Spot => "spot",
            MarketType::Futures => "usdt-futures",
            _ => "",
        }
    }
}

#[async_trait]
impl BboProtocol for BitgetBboProtocol {
    fn url(&self) -> &str {
        PUBLIC_WS_URL
    }

    async fn subscription_messages(
        &mut self,
        instruments: &[String],
        subscribe: bool,
    ) -> Result<Vec<String>, SourceError> {
        if self.inst_type().is_empty() {
            return Err(BitgetBboError::UnsupportedMarket(self.market_type).into());
        }
        let mut instruments = instruments.to_vec();
        instruments.sort_unstable();
        instruments.dedup();
        if instruments.iter().any(String::is_empty) {
            return Err(BitgetBboError::EmptyInstrument.into());
        }
        if instruments.is_empty() {
            return Ok(Vec::new());
        }
        let args = instruments
            .into_iter()
            .map(|symbol| {
                json!({
                    "instType": self.inst_type(),
                    "topic": BBO_TOPIC,
                    "symbol": symbol,
                })
            })
            .collect::<Vec<_>>();
        Ok(vec![serde_json::to_string(&json!({
            "op": if subscribe { "subscribe" } else { "unsubscribe" },
            "args": args,
        }))?])
    }

    fn heartbeat(&self) -> String {
        "ping".to_owned()
    }

    fn parse(
        &mut self,
        text: &str,
        received_timestamp_ns: i64,
    ) -> Result<Vec<(String, MarketFrame)>, SourceError> {
        if self.inst_type().is_empty() {
            return Err(BitgetBboError::UnsupportedMarket(self.market_type).into());
        }
        if text == "pong" {
            return Ok(Vec::new());
        }
        let root: Value = serde_json::from_str(text)?;
        if root.as_str() == Some("pong") {
            return Ok(Vec::new());
        }
        if let Some(event) = root.get("event").and_then(Value::as_str) {
            return match event {
                "subscribe" | "unsubscribe" => Ok(Vec::new()),
                "error" => Err(BitgetBboError::Server {
                    code: value_string(root.get("code")),
                    message: value_string(root.get("msg"))
                        .unwrap_or_else(|| "unknown Bitget WebSocket error".to_owned()),
                }
                .into()),
                other => Err(BitgetBboError::UnexpectedEvent(other.to_owned()).into()),
            };
        }
        let arg = root.get("arg").ok_or(BitgetBboError::MissingField("arg"))?;
        if arg.get("instType").and_then(Value::as_str) != Some(self.inst_type()) {
            return Err(BitgetBboError::UnexpectedArgument("instType").into());
        }
        if arg.get("topic").and_then(Value::as_str) != Some(BBO_TOPIC) {
            return Err(BitgetBboError::UnexpectedArgument("topic").into());
        }
        let instrument = arg
            .get("symbol")
            .and_then(Value::as_str)
            .filter(|symbol| !symbol.is_empty())
            .ok_or(BitgetBboError::MissingField("arg.symbol"))?
            .to_owned();
        let data = root
            .get("data")
            .and_then(Value::as_array)
            .ok_or(BitgetBboError::MissingField("data"))?;
        if root.get("action").and_then(Value::as_str) != Some("snapshot") {
            return Err(BitgetBboError::UnexpectedAction.into());
        }
        let row = data
            .first()
            .ok_or(BitgetBboError::MissingField("data[0]"))?;
        let bids = one_level(row.get("b").ok_or(BitgetBboError::MissingField("b"))?, "b")?;
        let asks = one_level(row.get("a").ok_or(BitgetBboError::MissingField("a"))?, "a")?;
        let bid_price = decimal(&bids[0], "b[0][0]")?;
        let bid_size = decimal(&bids[1], "b[0][1]")?;
        let ask_price = decimal(&asks[0], "a[0][0]")?;
        let ask_size = decimal(&asks[1], "a[0][1]")?;
        let time_ns = milliseconds_to_nanoseconds(integer(
            row.get("ts").ok_or(BitgetBboError::MissingField("ts"))?,
            "ts",
        )?)?;
        let sequence = optional_u64(row.get("seq"), "seq")?;
        let frame = bbo_frame(
            Venue::Bitget,
            self.market_type,
            &instrument,
            sequence,
            time_ns,
            received_timestamp_ns,
            [bid_price, bid_size, ask_price, ask_size],
        )?;
        Ok(vec![(instrument, frame)])
    }

    fn reset(&mut self) {}
}

fn one_level<'a>(value: &'a Value, field: &'static str) -> Result<&'a [Value], BitgetBboError> {
    let levels = value
        .as_array()
        .ok_or(BitgetBboError::InvalidField(field))?;
    if levels.len() != 1 {
        return Err(BitgetBboError::InvalidDepth(field));
    }
    levels[0]
        .as_array()
        .filter(|level| level.len() == 2)
        .map(Vec::as_slice)
        .ok_or(BitgetBboError::InvalidField(field))
}

fn decimal(value: &Value, field: &'static str) -> Result<Decimal, BitgetBboError> {
    let raw = value
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(BitgetBboError::InvalidField(field))?;
    Decimal::from_str(raw).map_err(|_| BitgetBboError::InvalidNumber(field, raw.to_owned()))
}

fn integer(value: &Value, field: &'static str) -> Result<i64, BitgetBboError> {
    value
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .or_else(|| value.as_i64())
        .ok_or(BitgetBboError::InvalidField(field))
}

fn optional_u64(value: Option<&Value>, field: &'static str) -> Result<Option<u64>, BitgetBboError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .and_then(|raw| raw.parse().ok())
            .or_else(|| value.as_u64())
            .map(Some)
            .ok_or(BitgetBboError::InvalidField(field)),
    }
}

fn value_string(value: Option<&Value>) -> Option<String> {
    value.and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })
}

#[derive(Debug, Error)]
enum BitgetBboError {
    #[error("Bitget BBO does not support market type {0:?}")]
    UnsupportedMarket(MarketType),
    #[error("Bitget BBO instrument is empty")]
    EmptyInstrument,
    #[error("Bitget WebSocket server error {code:?}: {message}")]
    Server {
        code: Option<String>,
        message: String,
    },
    #[error("unexpected Bitget WebSocket event: {0}")]
    UnexpectedEvent(String),
    #[error("unexpected Bitget BBO argument {0}")]
    UnexpectedArgument(&'static str),
    #[error("Bitget BBO response is not a snapshot")]
    UnexpectedAction,
    #[error("Bitget BBO response is missing {0}")]
    MissingField(&'static str),
    #[error("invalid Bitget BBO field {0}")]
    InvalidField(&'static str),
    #[error("Bitget BBO {0} must contain exactly one level")]
    InvalidDepth(&'static str),
    #[error("invalid Bitget BBO decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::TickType;

    fn protocol(market_type: MarketType) -> BitgetBboProtocol {
        BitgetBboProtocol::new(market_type)
    }

    #[tokio::test]
    async fn encodes_subscribe_and_unsubscribe_for_each_product() {
        let mut spot = protocol(MarketType::Spot);
        let instruments = vec!["ETHUSDT".to_owned(), "BTCUSDT".to_owned()];
        let subscribe = spot
            .subscription_messages(&instruments, true)
            .await
            .unwrap();
        assert_eq!(subscribe.len(), 1);
        let encoded: Value = serde_json::from_str(&subscribe[0]).unwrap();
        assert_eq!(encoded["op"], "subscribe");
        assert_eq!(encoded["args"][0]["instType"], "spot");
        assert_eq!(encoded["args"][0]["topic"], "books1");
        assert_eq!(encoded["args"][0]["symbol"], "BTCUSDT");
        assert_eq!(encoded["args"][1]["symbol"], "ETHUSDT");
        let unsubscribe = spot
            .subscription_messages(&instruments, false)
            .await
            .unwrap();
        let encoded: Value = serde_json::from_str(&unsubscribe[0]).unwrap();
        assert_eq!(encoded["op"], "unsubscribe");

        let mut futures = protocol(MarketType::Futures);
        let encoded: Value = serde_json::from_str(
            &futures
                .subscription_messages(&["BTCUSDT".to_owned()], true)
                .await
                .unwrap()[0],
        )
        .unwrap();
        assert_eq!(encoded["args"][0]["instType"], "usdt-futures");
    }

    #[test]
    fn accepts_ack_and_surfaces_server_error() {
        let mut protocol = protocol(MarketType::Spot);
        assert!(
            protocol
                .parse(r#"{"event":"subscribe","arg":{"topic":"books1"}}"#, 1)
                .unwrap()
                .is_empty()
        );
        let error = protocol
            .parse(r#"{"event":"error","code":"30001","msg":"bad topic"}"#, 1)
            .unwrap_err()
            .to_string();
        assert!(error.contains("30001") && error.contains("bad topic"));
    }

    #[test]
    fn parses_atomic_bbo_identity_time_and_sequence() {
        let mut protocol = protocol(MarketType::Futures);
        let frames = protocol
            .parse(
                r#"{"action":"snapshot","arg":{"instType":"usdt-futures","topic":"books1","symbol":"BTCUSDT"},"data":[{"b":[["100.10","2.0"]],"a":[["100.20","3.0"]],"seq":42,"ts":"1700000000123"}]}"#,
                1_700_000_001_000_000_000,
            )
            .unwrap();
        assert_eq!(frames.len(), 1);
        let (instrument, frame) = &frames[0];
        assert_eq!(instrument, "BTCUSDT");
        assert_eq!(
            frame.pair_id,
            arb_domain::market_pair_id(Venue::Bitget, MarketType::Futures, instrument)
        );
        assert_eq!(frame.source_sequence(), Some(42));
        assert_eq!(frame.time_ns, 1_700_000_000_123_000_000);
        assert_eq!(
            frame
                .values()
                .iter()
                .map(|value| (value.kind, value.value()))
                .collect::<Vec<_>>(),
            vec![
                (TickType::BidPrice, Decimal::new(10010, 2)),
                (TickType::BidSize, Decimal::new(20, 1)),
                (TickType::AskPrice, Decimal::new(10020, 2)),
                (TickType::AskSize, Decimal::new(30, 1)),
            ]
        );
    }

    #[test]
    fn rejects_invalid_field_and_single_side() {
        let mut protocol = protocol(MarketType::Spot);
        let missing = r#"{"action":"snapshot","arg":{"instType":"spot","topic":"books1","symbol":"BTCUSDT"},"data":[{"b":[["100.10","2.0"]],"a":[],"ts":"1700000000123"}]}"#;
        assert!(protocol.parse(missing, 1).is_err());
        let invalid = r#"{"action":"snapshot","arg":{"instType":"spot","topic":"books1","symbol":"BTCUSDT"},"data":[{"b":[["bad","2.0"]],"a":[["100.20","3.0"]],"ts":"1700000000123"}]}"#;
        assert!(protocol.parse(invalid, 1).is_err());
    }
}
