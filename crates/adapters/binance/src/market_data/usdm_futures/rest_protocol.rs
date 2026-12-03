//! Binance USDⓈ-M Futures 行情功能的 REST 响应协议解析。
//!
//! 本模块把价格、标记/指数价、24h ticker、未平仓量和资金费率 JSON 转为统一定长行情帧；它不请求
//! HTTP、不调度轮询，也不持有订阅或连接状态。BBO 由同一行情功能的 WebSocket 协议提供。

use arb_domain::{
    MarketFrame, MarketFrameError, MarketStats, MarketType, TickType, Venue,
    data_anomaly::DataParseError, market_pair_id,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
};
use thiserror::Error;

const NANOSECONDS_PER_HOUR: i64 = 3_600_000_000_000;

#[derive(Debug, Deserialize)]
struct PriceTicker {
    symbol: String,
    price: String,
    time: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PremiumIndex {
    symbol: String,
    mark_price: String,
    index_price: String,
    last_funding_rate: String,
    next_funding_time: i64,
    time: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ticker24Hours {
    symbol: String,
    volume: String,
    quote_volume: String,
    close_time: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenInterest {
    symbol: String,
    #[serde(rename = "openInterest")]
    value: String,
    time: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FundingInfo {
    symbol: String,
    adjusted_funding_rate_cap: String,
    adjusted_funding_rate_floor: String,
    funding_interval_hours: i64,
}

pub(crate) struct PremiumFrame {
    pub(crate) frames: Vec<MarketFrame>,
    pub(crate) mark_price: Decimal,
}

pub(crate) fn parse_price_ticker(
    text: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, RestProtocolError> {
    let item: PriceTicker = serde_json::from_str(text)?;
    parse_price_items([item], received_timestamp_ns)
}

fn parse_price_items(
    items: impl IntoIterator<Item = PriceTicker>,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, RestProtocolError> {
    items
        .into_iter()
        .map(|item| {
            let (time, timeliness) = timing(item.time, received_timestamp_ns)?;
            frame(
                &item.symbol,
                time,
                timeliness,
                [(TickType::LastPrice, parse_decimal("price", &item.price)?)],
            )
        })
        .collect()
}

pub(crate) fn parse_premium_index(
    text: &str,
    received_timestamp_ns: i64,
) -> Result<PremiumFrame, RestProtocolError> {
    let item: PremiumIndex = serde_json::from_str(text)?;
    parse_premium_item(&item, received_timestamp_ns)
}

fn parse_premium_item(
    item: &PremiumIndex,
    received_timestamp_ns: i64,
) -> Result<PremiumFrame, RestProtocolError> {
    let (time, timeliness) = timing(item.time, received_timestamp_ns)?;
    let mark_price = parse_decimal("markPrice", &item.mark_price)?;
    let index_price = parse_decimal("indexPrice", &item.index_price)?;
    let next_funding_time_ns = milliseconds_to_nanoseconds(item.next_funding_time)?;

    let premium_index = mark_price
        .checked_sub(index_price)
        .and_then(|spread| spread.checked_div(index_price))
        .ok_or(RestProtocolError::PremiumIndexConversion)?;
    Ok(PremiumFrame {
        mark_price,
        frames: vec![
            frame(
                &item.symbol,
                time,
                timeliness,
                [
                    (TickType::MarkPrice, mark_price),
                    (TickType::IndexPrice, index_price),
                    (
                        TickType::FundingRateNext,
                        parse_decimal("lastFundingRate", &item.last_funding_rate)?,
                    ),
                    (
                        TickType::SettleTimeNext,
                        Decimal::from(next_funding_time_ns),
                    ),
                ],
            )?,
            frame(
                &item.symbol,
                time,
                timeliness,
                [(TickType::PremiumIndex, premium_index)],
            )?,
        ],
    })
}

pub(crate) fn parse_ticker_24h(
    text: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, RestProtocolError> {
    let item: Ticker24Hours = serde_json::from_str(text)?;
    parse_ticker_24h_items([item], received_timestamp_ns)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TickerLastPrice {
    symbol: String,
    last_price: String,
}

/// Parses the all-symbol `/fapi/v1/ticker/24hr` array into display-only 24h summaries. The
/// last price is kept so per-symbol open interest can be valued; bad rows are skipped.
pub(crate) fn parse_ticker_24h_stats(
    text: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketStats>, RestProtocolError> {
    let prices: HashMap<String, String> = serde_json::from_str::<Vec<TickerLastPrice>>(text)?
        .into_iter()
        .map(|item| (item.symbol, item.last_price))
        .collect();
    Ok(serde_json::from_str::<Vec<Ticker24Hours>>(text)?
        .into_iter()
        .filter_map(|item| {
            let symbol = item.symbol.clone();
            let frames = parse_ticker_24h_items([item], received_timestamp_ns).ok()?;
            let mut stats = MarketStats::from_frames(symbol, &frames);
            stats.last_price = prices
                .get(&stats.instrument)
                .and_then(|price| Decimal::from_str(price).ok());
            stats.fill_derived();
            Some(stats)
        })
        .collect())
}

fn parse_ticker_24h_items(
    items: impl IntoIterator<Item = Ticker24Hours>,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, RestProtocolError> {
    items
        .into_iter()
        .map(|item| {
            let (time, timeliness) = timing(item.close_time, received_timestamp_ns)?;
            frame(
                &item.symbol,
                time,
                timeliness,
                [
                    (TickType::BaseVolume, parse_decimal("volume", &item.volume)?),
                    (
                        TickType::QuoteVolume,
                        parse_decimal("quoteVolume", &item.quote_volume)?,
                    ),
                ],
            )
        })
        .collect()
}

pub(crate) fn parse_open_interest(
    text: &str,
    mark_price: Option<Decimal>,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, RestProtocolError> {
    let item: OpenInterest = serde_json::from_str(text)?;
    let (time, timeliness) = timing(item.time, received_timestamp_ns)?;
    let open_interest = parse_decimal("openInterest", &item.value)?;
    if let Some(mark_price) = mark_price {
        let quote_open_interest = open_interest
            .checked_mul(mark_price)
            .ok_or(RestProtocolError::OpenInterestOverflow)?;
        return Ok(vec![frame(
            &item.symbol,
            time,
            timeliness,
            [
                (TickType::BaseOpenInterest, open_interest),
                (TickType::QuoteOpenInterest, quote_open_interest),
            ],
        )?]);
    }
    Ok(vec![frame(
        &item.symbol,
        time,
        timeliness,
        [(TickType::BaseOpenInterest, open_interest)],
    )?])
}

pub(crate) fn parse_funding_info(
    text: &str,
    watched: &HashSet<String>,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, RestProtocolError> {
    let items: Vec<FundingInfo> = serde_json::from_str(text)?;
    parse_funding_items(
        items
            .into_iter()
            .filter(|item| watched.contains(&item.symbol)),
        received_timestamp_ns,
    )
}

fn parse_funding_items(
    items: impl IntoIterator<Item = FundingInfo>,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, RestProtocolError> {
    let mut ticks = Vec::new();
    for item in items {
        ticks.push(frame(
            &item.symbol,
            received_timestamp_ns,
            0,
            [
                (
                    TickType::FundingRateUpper,
                    parse_decimal("adjustedFundingRateCap", &item.adjusted_funding_rate_cap)?,
                ),
                (
                    TickType::FundingRateLower,
                    parse_decimal(
                        "adjustedFundingRateFloor",
                        &item.adjusted_funding_rate_floor,
                    )?,
                ),
                (
                    TickType::SettleInterval,
                    Decimal::from(item.funding_interval_hours)
                        * Decimal::from(NANOSECONDS_PER_HOUR),
                ),
            ],
        )?);
    }
    Ok(ticks)
}

fn frame<const N: usize>(
    symbol: &str,
    time: i64,
    timeliness: i64,
    values: [(TickType, Decimal); N],
) -> Result<MarketFrame, RestProtocolError> {
    Ok(MarketFrame::new(
        market_pair_id(Venue::Binance, MarketType::UsdmFutures, symbol),
        None,
        time,
        timeliness,
        values,
    )?)
}

fn timing(
    exchange_timestamp_ms: i64,
    received_timestamp_ns: i64,
) -> Result<(i64, i64), RestProtocolError> {
    let time = milliseconds_to_nanoseconds(exchange_timestamp_ms)?;
    Ok((time, received_timestamp_ns.saturating_sub(time)))
}

fn parse_decimal(field: &'static str, value: &str) -> Result<Decimal, RestProtocolError> {
    Decimal::from_str(value).map_err(|_| RestProtocolError::InvalidNumber(field, value.to_owned()))
}

fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, RestProtocolError> {
    value
        .checked_mul(1_000_000)
        .ok_or(RestProtocolError::TimestampOutOfRange(value))
}

#[derive(Debug, Error)]
pub(crate) enum RestProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Frame(#[from] MarketFrameError),
    #[error("invalid number in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("millisecond timestamp cannot be represented as nanoseconds: {0}")]
    TimestampOutOfRange(i64),
    #[error("quote open interest overflow")]
    OpenInterestOverflow,
    #[error("cannot derive premium index from mark and index prices")]
    PremiumIndexConversion,
}

impl RestProtocolError {
    pub(crate) fn data_error(&self) -> DataParseError {
        match self {
            Self::Json(_) => DataParseError::unparseable("response"),
            Self::Frame(_) => DataParseError::unparseable("frame"),
            Self::InvalidNumber(field, _) => DataParseError::unparseable(field),
            Self::TimestampOutOfRange(_) => DataParseError::unparseable("timestamp"),
            Self::OpenInterestOverflow => DataParseError::implausible("quantity"),
            Self::PremiumIndexConversion => DataParseError::implausible("premium_index"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECEIVED_NS: i64 = 1_597_370_495_010_000_000;

    #[test]
    fn parses_price_and_24_hour_volume() {
        let price = parse_price_ticker(
            r#"{"symbol":"BTCUSDT","price":"6000.01","time":1597370495002}"#,
            RECEIVED_NS,
        )
        .unwrap();
        let volume = parse_ticker_24h(
            r#"{"symbol":"BTCUSDT","volume":"8913.3","quoteVolume":"15000000.5","closeTime":1597370495002}"#,
            RECEIVED_NS,
        )
        .unwrap();

        assert_eq!(price[0].values()[0].kind, TickType::LastPrice);
        assert_eq!(volume[0].values()[0].kind, TickType::BaseVolume);
        assert_eq!(volume[0].values()[1].kind, TickType::QuoteVolume);
        assert!(
            price
                .iter()
                .chain(&volume)
                .flat_map(MarketFrame::values)
                .all(|value| {
                    !matches!(
                        value.kind,
                        TickType::BidPrice
                            | TickType::BidSize
                            | TickType::AskPrice
                            | TickType::AskSize
                    )
                })
        );
    }

    #[test]
    fn parses_premium_funding_and_open_interest() {
        let premium = parse_premium_index(
            r#"{"symbol":"BTCUSDT","markPrice":"120","indexPrice":"100","estimatedSettlePrice":"101","lastFundingRate":"0.0003","interestRate":"0.0001","nextFundingTime":1597392000000,"time":1597370495002}"#,
            RECEIVED_NS,
        )
        .unwrap();
        let open_interest = parse_open_interest(
            r#"{"openInterest":"10.5","symbol":"BTCUSDT","time":1597370495002}"#,
            Some(premium.mark_price),
            RECEIVED_NS,
        )
        .unwrap();

        assert_eq!(premium.frames[0].values()[0].kind, TickType::MarkPrice);
        assert_eq!(premium.frames[0].values()[1].kind, TickType::IndexPrice);
        assert_eq!(
            premium.frames[0].values()[2].kind,
            TickType::FundingRateNext
        );
        assert_eq!(
            premium.frames[0].values()[3].value().to_string(),
            "1597392000000000000"
        );
        assert_eq!(premium.frames[1].values()[0].kind, TickType::PremiumIndex);
        assert_eq!(premium.frames[1].values()[0].value(), Decimal::new(2, 1));
        assert_eq!(open_interest[0].values()[0].value().to_string(), "10.5");
        assert_eq!(open_interest[0].values()[1].value().to_string(), "1260.0");
    }

    #[test]
    fn funding_info_only_emits_adjusted_watched_symbols() {
        let watched = HashSet::from(["BTCUSDT".to_owned()]);
        let ticks = parse_funding_info(
            r#"[{"symbol":"BTCUSDT","adjustedFundingRateCap":"0.025","adjustedFundingRateFloor":"-0.025","fundingIntervalHours":8,"disclaimer":false},{"symbol":"ETHUSDT","adjustedFundingRateCap":"0.02","adjustedFundingRateFloor":"-0.02","fundingIntervalHours":4,"disclaimer":false}]"#,
            &watched,
            RECEIVED_NS,
        )
        .unwrap();

        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks[0].values()[0].kind, TickType::FundingRateUpper);
        assert_eq!(ticks[0].values()[1].kind, TickType::FundingRateLower);
        assert_eq!(ticks[0].values()[2].kind, TickType::SettleInterval);
        assert_eq!(ticks[0].values()[2].value().to_string(), "28800000000000");
    }

    #[test]
    fn bulk_ticker_stats_keep_last_price_for_open_interest_value() {
        let mut stats = parse_ticker_24h_stats(
            r#"[{"symbol":"BTCUSDT","lastPrice":"100","volume":"2","quoteVolume":"200","closeTime":1786783728000}]"#,
            1_786_783_728_100_000_000,
        )
        .unwrap();
        let open_interest = parse_open_interest(
            r#"{"symbol":"BTCUSDT","openInterest":"3","time":1786783728000}"#,
            stats[0].last_price,
            1_786_783_728_100_000_000,
        )
        .unwrap();
        stats[0].merge(&MarketStats::from_frames("BTCUSDT", &open_interest));
        assert_eq!(stats[0].quote_volume_24h, Some(Decimal::from(200)));
        assert_eq!(stats[0].open_interest_value, Some(Decimal::from(300)));
    }
}
