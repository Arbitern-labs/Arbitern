//! 编解码 OKX Swap 公共 WebSocket 订阅协议，并把确认、BBO 与成交消息归一化为统一实时帧。
//! 输入是 OKX wire JSON 与调用方提供的 `ctVal` 表，输出订阅操作或 `MarketFrame`；BBO 张数在此乘
//! `ctVal` 换算为基础币数量。连接、心跳、重连、`ctVal` 获取和 Store 写入由行情运行时负责。

use adapter_polling::public_ws::bbo_frame;
use arb_domain::{
    MarketChannel, MarketFrame, MarketFrameError, MarketType, Subscription, TickType, Venue,
    data_anomaly::DataParseError, market_pair_id,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, str::FromStr};
use thiserror::Error;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Operation {
    Subscribe,
    Unsubscribe,
}

impl Operation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Subscribe => "subscribe",
            Self::Unsubscribe => "unsubscribe",
        }
    }
}

#[derive(Debug)]
pub(crate) enum Inbound {
    Subscribed(Subscription),
    Unsubscribed(Subscription),
    Error(String),
    Market(MarketFrame),
}

#[derive(Serialize)]
struct Request<'a> {
    id: String,
    op: &'a str,
    args: Vec<ChannelArg>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChannelArg {
    channel: String,
    inst_id: String,
}

#[derive(Deserialize)]
struct Envelope {
    // Data updates omit control fields. Control responses need not carry a market data array.
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    msg: Option<String>,
    #[serde(default)]
    arg: Option<ChannelArg>,
    #[serde(default)]
    data: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BboData {
    #[serde(default)]
    asks: Vec<Vec<String>>,
    #[serde(default)]
    bids: Vec<Vec<String>>,
    ts: String,
    // Source time still orders messages from producers that omit the sequence.
    #[serde(default)]
    seq_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TradeData {
    inst_id: String,
    px: String,
    side: String,
    ts: String,
}

pub(crate) fn subscription_request<'a, I>(
    operation: Operation,
    subscriptions: I,
    request_id: u64,
) -> Result<String, ProtocolError>
where
    I: IntoIterator<Item = &'a Subscription>,
{
    let args = subscriptions
        .into_iter()
        .map(subscription_to_arg)
        .collect::<Result<Vec<_>, _>>()?;
    let request = Request {
        id: request_id.to_string(),
        op: operation.as_str(),
        args,
    };
    Ok(serde_json::to_string(&request)?)
}

pub(crate) fn parse_message(
    text: &str,
    received_timestamp_ns: i64,
    contract_multipliers: &HashMap<String, Decimal>,
) -> Result<Vec<Inbound>, ProtocolError> {
    let envelope: Envelope = serde_json::from_str(text)?;

    if let Some(event) = envelope.event.clone() {
        return parse_control(&event, envelope);
    }

    let Some(arg) = envelope.arg else {
        return Err(ProtocolError::MissingField("arg"));
    };

    match arg.channel.as_str() {
        "bbo-tbt" => {
            let mut inbound = Vec::new();
            let multiplier = *contract_multipliers
                .get(&arg.inst_id)
                .ok_or_else(|| ProtocolError::MissingContractMultiplier(arg.inst_id.clone()))?;
            if envelope.data.is_empty() {
                return Err(ProtocolError::Data {
                    symbol: arg.inst_id.clone(),
                    error: DataParseError::missing("bbo"),
                });
            }
            for value in envelope.data {
                inbound.extend(
                    parse_bbo(&arg.inst_id, value, received_timestamp_ns, multiplier)
                        .map_err(|error| error.into_data(arg.inst_id.clone()))?
                        .into_iter()
                        .map(Inbound::Market),
                );
            }
            Ok(inbound)
        }
        "trades" => envelope
            .data
            .into_iter()
            .map(|value| {
                parse_trade(value, received_timestamp_ns)
                    .map(Inbound::Market)
                    .map_err(|error| error.into_data(arg.inst_id.clone()))
            })
            .collect(),
        _ => Ok(Vec::new()),
    }
}

fn parse_control(event: &str, envelope: Envelope) -> Result<Vec<Inbound>, ProtocolError> {
    match event {
        "subscribe" | "unsubscribe" => {
            let arg = envelope.arg.ok_or(ProtocolError::MissingField("arg"))?;
            let subscription = arg_to_subscription(&arg)?;
            if event == "subscribe" {
                Ok(vec![Inbound::Subscribed(subscription)])
            } else {
                Ok(vec![Inbound::Unsubscribed(subscription)])
            }
        }
        "error" => Ok(vec![Inbound::Error(format!(
            "code={} message={}",
            envelope.code.as_deref().unwrap_or("unknown"),
            envelope.msg.as_deref().unwrap_or("unknown")
        ))]),
        _ => Ok(Vec::new()),
    }
}

fn parse_bbo(
    instrument: &str,
    value: Value,
    received_timestamp_ns: i64,
    contract_multiplier: Decimal,
) -> Result<Vec<MarketFrame>, ProtocolError> {
    let data: BboData = serde_json::from_value(value)?;
    let exchange_timestamp_ns = milliseconds_to_nanoseconds(parse_i64("ts", &data.ts)?)?;
    let base_level = |level: Option<&Vec<String>>| -> Result<_, ProtocolError> {
        parse_level(level)?
            .map(|(price, contracts)| {
                contracts
                    .checked_mul(contract_multiplier)
                    .map(|size| (price, size))
                    .ok_or(ProtocolError::SizeOverflow)
            })
            .transpose()
    };
    let bid = base_level(data.bids.first())?;
    let ask = base_level(data.asks.first())?;
    let (Some((bid_price, bid_size)), Some((ask_price, ask_size))) = (bid, ask) else {
        return Err(ProtocolError::MissingField("bbo"));
    };
    Ok(vec![
        bbo_frame(
            Venue::Okx,
            MarketType::Swap,
            instrument,
            data.seq_id,
            exchange_timestamp_ns,
            received_timestamp_ns,
            [bid_price, bid_size, ask_price, ask_size],
        )
        .map_err(|_| ProtocolError::InvalidBbo)?,
    ])
}

fn parse_trade(value: Value, received_timestamp_ns: i64) -> Result<MarketFrame, ProtocolError> {
    let data: TradeData = serde_json::from_value(value)?;
    let tick_type = match data.side.as_str() {
        "buy" | "sell" => TickType::LastPrice,
        other => return Err(ProtocolError::InvalidSide(other.to_owned())),
    };
    let exchange_timestamp_ns = milliseconds_to_nanoseconds(parse_i64("ts", &data.ts)?)?;
    Ok(MarketFrame::new(
        market_pair_id(Venue::Okx, MarketType::Swap, &data.inst_id),
        None,
        exchange_timestamp_ns,
        received_timestamp_ns.saturating_sub(exchange_timestamp_ns),
        [(tick_type, parse_decimal("px", &data.px)?)],
    )?)
}

fn parse_level(level: Option<&Vec<String>>) -> Result<Option<(Decimal, Decimal)>, ProtocolError> {
    let Some(level) = level else {
        return Ok(None);
    };
    if level.len() < 2 {
        return Err(ProtocolError::InvalidLevel);
    }
    Ok(Some((
        parse_decimal("level price", &level[0])?,
        parse_decimal("level size", &level[1])?,
    )))
}

fn subscription_to_arg(subscription: &Subscription) -> Result<ChannelArg, ProtocolError> {
    if subscription.venue != Venue::Okx {
        return Err(ProtocolError::WrongVenue);
    }
    Ok(ChannelArg {
        channel: match subscription.channel {
            MarketChannel::BestBidAsk => "bbo-tbt",
            MarketChannel::Trades => "trades",
        }
        .to_owned(),
        inst_id: subscription.instrument.clone(),
    })
}

fn arg_to_subscription(arg: &ChannelArg) -> Result<Subscription, ProtocolError> {
    let channel = match arg.channel.as_str() {
        "bbo-tbt" => MarketChannel::BestBidAsk,
        "trades" => MarketChannel::Trades,
        other => return Err(ProtocolError::UnsupportedChannel(other.to_owned())),
    };
    Ok(Subscription {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: arg.inst_id.clone(),
        channel,
    })
}

fn parse_i64(field: &'static str, value: &str) -> Result<i64, ProtocolError> {
    value
        .parse()
        .map_err(|_| ProtocolError::InvalidNumber(field, value.to_owned()))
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
    #[error("invalid order-book level")]
    InvalidLevel,
    #[error("invalid trade side: {0}")]
    InvalidSide(String),
    #[error("unsupported channel: {0}")]
    UnsupportedChannel(String),
    #[error("subscription belongs to another venue")]
    WrongVenue,
    #[error("missing OKX Swap ctVal for {0}")]
    MissingContractMultiplier(String),
    #[error("OKX Swap BBO size overflow")]
    SizeOverflow,
    #[error("invalid OKX Swap public BBO")]
    InvalidBbo,
    #[error("OKX public BBO data anomaly for {symbol}: {error}")]
    Data {
        symbol: String,
        error: DataParseError,
    },
}

impl ProtocolError {
    fn into_data(self, symbol: String) -> Self {
        let error = match &self {
            Self::MissingField(field) => DataParseError::missing(field),
            Self::InvalidNumber(field, _) => DataParseError::unparseable(field),
            Self::TimestampOutOfRange(_) => DataParseError::unparseable("timestamp"),
            Self::InvalidLevel => DataParseError::unparseable("bbo"),
            Self::InvalidBbo => DataParseError::implausible("bbo"),
            Self::Frame(_) | Self::SizeOverflow => DataParseError::implausible("quantity"),
            Self::InvalidSide(_) => DataParseError::unparseable("side"),
            Self::UnsupportedChannel(_)
            | Self::WrongVenue
            | Self::MissingContractMultiplier(_)
            | Self::Data { .. } => return self,
            Self::Json(_) => DataParseError::unparseable("response"),
        };
        Self::Data { symbol, error }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multipliers() -> HashMap<String, Decimal> {
        HashMap::from([
            ("BTC-USDT-SWAP".to_owned(), Decimal::new(1, 2)),
            ("BTC-USDT".to_owned(), Decimal::ONE),
        ])
    }

    fn subscription(channel: MarketChannel) -> Subscription {
        Subscription {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            channel,
        }
    }

    #[test]
    fn serializes_bbo_subscription() {
        let item = subscription(MarketChannel::BestBidAsk);
        let json = subscription_request(Operation::Subscribe, [&item], 7).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["id"], "7");
        assert_eq!(value["op"], "subscribe");
        assert_eq!(value["args"][0]["channel"], "bbo-tbt");
        assert_eq!(value["args"][0]["instId"], "BTC-USDT-SWAP");
    }

    #[test]
    fn parses_subscription_ack() {
        let result = parse_message(
            r#"{"id":"7","event":"subscribe","arg":{"channel":"bbo-tbt","instId":"BTC-USDT-SWAP"},"connId":"abc"}"#,
            100,
            &multipliers(),
        )
        .unwrap();
        assert!(matches!(result.as_slice(), [Inbound::Subscribed(_)]));
    }

    #[test]
    fn parses_bbo_event() {
        let result = parse_message(
            r#"{"arg":{"channel":"bbo-tbt","instId":"BTC-USDT-SWAP"},"data":[{"asks":[["8506.96","100","0","2"]],"bids":[["8446","95","0","3"]],"ts":"1597026383085","seqId":123}]}"#,
            1_597_026_383_090_000_000,
            &multipliers(),
        )
        .unwrap();

        let [Inbound::Market(frame)] = result.as_slice() else {
            panic!("expected one BBO frame");
        };
        assert_eq!(
            frame.pair_id,
            market_pair_id(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP")
        );
        assert_eq!(frame.source_sequence(), Some(123));
        assert_eq!(frame.time_ns, 1_597_026_383_085_000_000);
        assert_eq!(frame.timeliness_ns, 5_000_000);
        let values = frame.values();
        assert_eq!(values[0].kind, TickType::BidPrice);
        assert_eq!(values[0].value().to_string(), "8446");
        assert_eq!(values[1].kind, TickType::BidSize);
        // 95 and 100 contracts at ctVal 0.01 BTC are 0.95 and 1 BTC.
        assert_eq!(values[1].value(), Decimal::new(95, 2));
        assert_eq!(values[2].kind, TickType::AskPrice);
        assert_eq!(values[2].value().to_string(), "8506.96");
        assert_eq!(values[3].kind, TickType::AskSize);
        assert_eq!(values[3].value(), Decimal::ONE);
    }

    #[test]
    fn rejects_bbo_without_contract_multiplier() {
        let result = parse_message(
            r#"{"arg":{"channel":"bbo-tbt","instId":"ETH-USDT-SWAP"},"data":[{"asks":[["1","1","0","1"]],"bids":[["1","1","0","1"]],"ts":"1597026383085"}]}"#,
            1_597_026_383_090_000_000,
            &multipliers(),
        );
        assert!(matches!(
            result,
            Err(ProtocolError::MissingContractMultiplier(instrument)) if instrument == "ETH-USDT-SWAP"
        ));
    }

    #[test]
    fn parses_trade_event() {
        let result = parse_message(
            r#"{"arg":{"channel":"trades","instId":"BTC-USDT-SWAP"},"data":[{"instId":"BTC-USDT-SWAP","tradeId":"42","px":"60123.4","sz":"2","side":"buy","ts":"1597026383085","seqId":99}]}"#,
            1_597_026_383_090_000_000,
            &multipliers(),
        )
        .unwrap();

        let Inbound::Market(tick) = &result[0] else {
            panic!("expected trade tick");
        };
        assert_eq!(
            tick.pair_id,
            market_pair_id(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP")
        );
        assert_eq!(tick.values()[0].kind, TickType::LastPrice);
        assert_eq!(tick.values()[0].value().to_string(), "60123.4");
        assert_eq!(tick.time_ns, 1_597_026_383_085_000_000);
        assert_eq!(tick.timeliness_ns, 5_000_000);
    }

    #[test]
    fn preserves_one_sided_bbo() {
        let result = parse_message(
            r#"{"arg":{"channel":"bbo-tbt","instId":"BTC-USDT"},"data":[{"asks":[],"bids":[["8446","95","0","3"]],"ts":"1597026383085"}]}"#,
            1_597_026_383_090_000_000,
            &multipliers(),
        );
        assert!(matches!(
            result,
            Err(ProtocolError::Data {
                symbol,
                error: DataParseError {
                    kind: arb_domain::data_anomaly::DataErrorKind::Missing,
                    ..
                },
            }) if symbol == "BTC-USDT"
        ));
    }
}
