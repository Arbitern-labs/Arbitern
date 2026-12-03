//! 将 OKX Swap 公共 REST 辅助行情响应转换为统一 `MarketFrame`，集中处理单位、时间和资金费率语义。
//! 本模块只做无状态解析与校验；HTTP 请求调度、退避、订阅管理和参考数据发布由 poller 负责。

use arb_domain::{
    MarketFrame, MarketFrameError, MarketStats, MarketType, TickType, Venue,
    data_anomaly::DataParseError, market_pair_id,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::collections::HashMap;
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    code: String,
    // The message is diagnostic text and successful responses may omit it.
    #[serde(default)]
    msg: String,
    data: Vec<T>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FundingRatePayload {
    funding_rate: String,
    funding_time: WireI64,
    max_funding_rate: String,
    min_funding_rate: String,
    next_funding_time: WireI64,
    premium: String,
    ts: WireI64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenInterest {
    /// Only present on bulk `instType=SWAP` responses; single-instrument parsing ignores it.
    #[serde(default)]
    inst_id: String,
    oi_ccy: String,
    oi_usd: String,
    ts: WireI64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarkPrice {
    mark_px: String,
    ts: WireI64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexTicker {
    idx_px: String,
    ts: WireI64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketTicker {
    /// Only present on bulk `instType=SWAP` responses; single-instrument parsing ignores it.
    #[serde(default)]
    inst_id: String,
    last: String,
    vol_ccy24h: String,
    ts: WireI64,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum WireI64 {
    Number(i64),
    String(String),
}

pub(crate) fn parse_funding_rate(
    text: &str,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let item: FundingRatePayload = one(text)?;
    parse_funding_item(&item, instrument, received_timestamp_ns)
}
fn parse_funding_item(
    item: &FundingRatePayload,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let (time, timeliness) = timing(wire_i64("ts", &item.ts)?, received_timestamp_ns)?;
    let funding_time_ns =
        milliseconds_to_nanoseconds(wire_i64("fundingTime", &item.funding_time)?)?;
    let next_funding_time_ns =
        milliseconds_to_nanoseconds(wire_i64("nextFundingTime", &item.next_funding_time)?)?;
    let interval_ns = next_funding_time_ns.saturating_sub(funding_time_ns);

    Ok(vec![
        frame(
            instrument,
            time,
            timeliness,
            [
                (
                    TickType::FundingRateNext,
                    decimal("fundingRate", &item.funding_rate)?,
                ),
                (
                    TickType::FundingRateUpper,
                    decimal("maxFundingRate", &item.max_funding_rate)?,
                ),
                (
                    TickType::FundingRateLower,
                    decimal("minFundingRate", &item.min_funding_rate)?,
                ),
                (
                    TickType::SettleTimeNext,
                    Decimal::from(next_funding_time_ns),
                ),
            ],
        )?,
        frame(
            instrument,
            time,
            timeliness,
            [
                (TickType::PremiumIndex, decimal("premium", &item.premium)?),
                (TickType::SettleInterval, Decimal::from(interval_ns)),
            ],
        )?,
    ])
}

pub(crate) fn parse_market_ticker(
    text: &str,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let item: MarketTicker = one(text)?;
    parse_market_ticker_item(&item, instrument, received_timestamp_ns)
}

fn parse_market_ticker_item(
    item: &MarketTicker,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let (time, timeliness) = timing(wire_i64("ts", &item.ts)?, received_timestamp_ns)?;
    Ok(vec![frame(
        instrument,
        time,
        timeliness,
        [
            (TickType::LastPrice, decimal("last", &item.last)?),
            (
                TickType::BaseVolume,
                decimal("volCcy24h", &item.vol_ccy24h)?,
            ),
        ],
    )?])
}

pub(crate) fn parse_open_interest(
    text: &str,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let item: OpenInterest = one(text)?;
    parse_open_interest_item(&item, instrument, received_timestamp_ns)
}
fn parse_open_interest_item(
    item: &OpenInterest,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let (time, timeliness) = timing(wire_i64("ts", &item.ts)?, received_timestamp_ns)?;
    Ok(vec![frame(
        instrument,
        time,
        timeliness,
        [
            (TickType::BaseOpenInterest, decimal("oiCcy", &item.oi_ccy)?),
            (TickType::QuoteOpenInterest, decimal("oiUsd", &item.oi_usd)?),
        ],
    )?])
}

pub(crate) fn parse_mark_price(
    text: &str,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let item: MarkPrice = one(text)?;
    parse_mark_price_item(&item, instrument, received_timestamp_ns)
}
fn parse_mark_price_item(
    item: &MarkPrice,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let (time, timeliness) = timing(wire_i64("ts", &item.ts)?, received_timestamp_ns)?;
    Ok(vec![frame(
        instrument,
        time,
        timeliness,
        [(TickType::MarkPrice, decimal("markPx", &item.mark_px)?)],
    )?])
}

pub(crate) fn parse_index_price(
    text: &str,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, OkxRestProtocolError> {
    let item: IndexTicker = one(text)?;
    let (time, timeliness) = timing(wire_i64("ts", &item.ts)?, received_timestamp_ns)?;
    Ok(vec![frame(
        instrument,
        time,
        timeliness,
        [(TickType::IndexPrice, decimal("idxPx", &item.idx_px)?)],
    )?])
}
/// Parses bulk `/market/tickers?instType=SWAP` and `/public/open-interest?instType=SWAP`
/// responses into display-only 24h summaries, reusing the per-instrument item parsers.
pub(crate) fn parse_swap_stats(
    tickers_text: &str,
    open_interest_text: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketStats>, OkxRestProtocolError> {
    let open_interest: HashMap<String, OpenInterest> = many::<OpenInterest>(open_interest_text)?
        .into_iter()
        .map(|item| (item.inst_id.clone(), item))
        .collect();
    Ok(many::<MarketTicker>(tickers_text)?
        .iter()
        .filter_map(|ticker| {
            let mut frames =
                parse_market_ticker_item(ticker, &ticker.inst_id, received_timestamp_ns).ok()?;
            if let Some(item) = open_interest.get(&ticker.inst_id) {
                frames.extend(
                    parse_open_interest_item(item, &ticker.inst_id, received_timestamp_ns).ok()?,
                );
            }
            Some(MarketStats::from_frames(ticker.inst_id.clone(), &frames))
        })
        .collect())
}

fn many<T: for<'de> Deserialize<'de>>(text: &str) -> Result<Vec<T>, OkxRestProtocolError> {
    let envelope: Envelope<T> = serde_json::from_str(text)?;
    if envelope.code != "0" {
        return Err(OkxRestProtocolError::Server {
            code: envelope.code,
            message: envelope.msg,
        });
    }
    Ok(envelope.data)
}

fn one<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, OkxRestProtocolError> {
    let mut data = many::<T>(text)?;
    if data.len() != 1 {
        return Err(OkxRestProtocolError::ExpectedSingle(data.len()));
    }
    Ok(data.remove(0))
}

fn frame<const N: usize>(
    instrument: &str,
    time_ns: i64,
    timeliness_ns: i64,
    values: [(TickType, Decimal); N],
) -> Result<MarketFrame, OkxRestProtocolError> {
    Ok(MarketFrame::new(
        market_pair_id(Venue::Okx, MarketType::Swap, instrument),
        None,
        time_ns,
        timeliness_ns,
        values,
    )?)
}

fn timing(
    exchange_timestamp_ms: i64,
    received_timestamp_ns: i64,
) -> Result<(i64, i64), OkxRestProtocolError> {
    let time_ns = milliseconds_to_nanoseconds(exchange_timestamp_ms)?;
    Ok((time_ns, received_timestamp_ns.saturating_sub(time_ns)))
}

fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, OkxRestProtocolError> {
    value
        .checked_mul(1_000_000)
        .ok_or(OkxRestProtocolError::TimestampOutOfRange(value))
}

fn decimal(field: &'static str, value: &str) -> Result<Decimal, OkxRestProtocolError> {
    Decimal::from_str(value)
        .map_err(|_| OkxRestProtocolError::InvalidNumber(field, value.to_owned()))
}

fn wire_i64(field: &'static str, value: &WireI64) -> Result<i64, OkxRestProtocolError> {
    match value {
        WireI64::Number(value) => Ok(*value),
        WireI64::String(value) => value
            .parse()
            .map_err(|_| OkxRestProtocolError::InvalidNumber(field, value.clone())),
    }
}

#[derive(Debug, Error)]
pub(crate) enum OkxRestProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Frame(#[from] MarketFrameError),
    #[error("OKX server error {code}: {message}")]
    Server { code: String, message: String },
    #[error("expected one response item, received {0}")]
    ExpectedSingle(usize),
    #[error("invalid number in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("millisecond timestamp cannot be represented as nanoseconds: {0}")]
    TimestampOutOfRange(i64),
}

impl OkxRestProtocolError {
    pub(crate) fn data_error(&self) -> Option<DataParseError> {
        match self {
            Self::Json(_) => Some(DataParseError::unparseable("response")),
            Self::Frame(_) => Some(DataParseError::unparseable("frame")),
            Self::Server { .. } | Self::ExpectedSingle(_) => None,
            Self::InvalidNumber(field, _) => Some(DataParseError::unparseable(field)),
            Self::TimestampOutOfRange(_) => Some(DataParseError::unparseable("timestamp")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECEIVED_NS: i64 = 1_786_540_100_200_000_000;

    #[test]
    fn parses_funding_values_and_nanosecond_schedule() {
        let frames = parse_funding_rate(
            r#"{"code":"0","data":[{"fundingRate":"0.00003","fundingTime":"1786550400000","maxFundingRate":"0.00375","minFundingRate":"-0.00375","nextFundingTime":"1786579200000","premium":"-0.00044","ts":"1786540100185"}],"msg":""}"#,
            "BTC-USDT-SWAP",
            RECEIVED_NS,
        )
        .unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].values()[0].kind, TickType::FundingRateNext);
        assert_eq!(
            frames[0].values()[3].value(),
            Decimal::from(1_786_579_200_000_000_000_i64)
        );
        assert_eq!(
            frames[1].values()[1].value(),
            Decimal::from(28_800_000_000_000_i64)
        );
    }

    #[test]
    fn parses_swap_last_and_24_hour_volumes() {
        let frames = parse_market_ticker(
            r#"{"code":"0","data":[{"last":"64001.2","volCcy24h":"123.4","vol24h":"1234","ts":"1786540100185"}],"msg":""}"#,
            "BTC-USDT-SWAP",
            RECEIVED_NS,
        )
        .unwrap();
        assert_eq!(frames[0].values()[0].kind, TickType::LastPrice);
        assert_eq!(frames[0].values()[1].kind, TickType::BaseVolume);
        assert_eq!(frames[0].values().len(), 2);
        assert!(frames[0].values().iter().all(|value| {
            !matches!(
                value.kind,
                TickType::BidPrice | TickType::BidSize | TickType::AskPrice | TickType::AskSize
            )
        }));
    }

    #[test]
    fn parses_open_interest_units() {
        let frames = parse_open_interest(
            r#"{"code":"0","data":[{"oiCcy":"31903.14","oiUsd":"2043396328.36","ts":1786540134920}],"msg":""}"#,
            "BTC-USDT-SWAP",
            RECEIVED_NS,
        )
        .unwrap();
        assert_eq!(frames[0].values()[0].kind, TickType::BaseOpenInterest);
        assert_eq!(frames[0].values()[1].kind, TickType::QuoteOpenInterest);
    }

    #[test]
    fn parses_mark_and_index_prices_for_the_swap_pair() {
        let mark = parse_mark_price(
            r#"{"code":"0","data":[{"markPx":"64055.2","ts":1786540135101}],"msg":""}"#,
            "BTC-USDT-SWAP",
            RECEIVED_NS,
        )
        .unwrap();
        let index = parse_index_price(
            r#"{"code":"0","data":[{"idxPx":"64083.7","ts":1786540137083}],"msg":""}"#,
            "BTC-USDT-SWAP",
            RECEIVED_NS,
        )
        .unwrap();
        assert_eq!(mark[0].values()[0].kind, TickType::MarkPrice);
        assert_eq!(index[0].values()[0].kind, TickType::IndexPrice);
        assert_eq!(mark[0].pair_id, index[0].pair_id);
    }

    #[test]
    fn bulk_swap_stats_join_open_interest_by_instrument() {
        let stats = parse_swap_stats(
            r#"{"code":"0","data":[{"instId":"BTC-USDT-SWAP","last":"64000","volCcy24h":"10","vol24h":"1000","ts":"1786540100185"}],"msg":""}"#,
            r#"{"code":"0","data":[{"instId":"BTC-USDT-SWAP","oiCcy":"2","oiUsd":"128000","ts":"1786540134920"}],"msg":""}"#,
            1_786_540_135_000_000_000,
        )
        .unwrap();
        assert_eq!(stats[0].base_volume_24h, Some(Decimal::from(10)));
        assert_eq!(stats[0].quote_volume_24h, Some(Decimal::from(640_000)));
        assert_eq!(stats[0].open_interest_value, Some(Decimal::from(128_000)));
    }
}
