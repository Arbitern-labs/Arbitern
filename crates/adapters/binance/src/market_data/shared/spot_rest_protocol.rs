//! Binance 行情功能共用的 Spot REST 响应类型与字段解析。
//!
//! 本模块把最新价格和 24h ticker JSON 校验并转换为统一 `MarketFrame` 所需值；它不发起 HTTP
//! 请求、不调度轮询，也不区分具体产品的生命周期实例。BBO 由同一行情功能的 WebSocket 协议提供。

use arb_domain::{
    MarketFrame, MarketFrameError, MarketType, TickType, Venue, data_anomaly::DataParseError,
    market_pair_id,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Deserialize)]
struct PriceTicker {
    symbol: String,
    price: String,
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
#[serde(untagged)]
enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

pub(crate) fn parse_price_tickers(
    text: &str,
    market_type: MarketType,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, SpotRestProtocolError> {
    let items: OneOrMany<PriceTicker> = serde_json::from_str(text)?;
    into_vec(items)
        .into_iter()
        .map(|item| {
            frame(
                market_type,
                &item.symbol,
                received_timestamp_ns,
                0,
                [(TickType::LastPrice, parse_decimal("price", &item.price)?)],
            )
        })
        .collect()
}

pub(crate) fn parse_ticker_24h(
    text: &str,
    market_type: MarketType,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, SpotRestProtocolError> {
    let items: OneOrMany<Ticker24Hours> = serde_json::from_str(text)?;
    let mut ticks = Vec::new();
    for item in into_vec(items) {
        let time = milliseconds_to_nanoseconds(item.close_time)?;
        let timeliness = received_timestamp_ns.saturating_sub(time);
        ticks.push(frame(
            market_type,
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
        )?);
    }
    Ok(ticks)
}

fn into_vec<T>(items: OneOrMany<T>) -> Vec<T> {
    match items {
        OneOrMany::One(item) => vec![item],
        OneOrMany::Many(items) => items,
    }
}

fn frame<const N: usize>(
    market_type: MarketType,
    symbol: &str,
    time: i64,
    timeliness: i64,
    values: [(TickType, Decimal); N],
) -> Result<MarketFrame, SpotRestProtocolError> {
    if !matches!(market_type, MarketType::Spot | MarketType::CrossMargin) {
        return Err(SpotRestProtocolError::UnsupportedMarketType(market_type));
    }
    Ok(MarketFrame::new(
        market_pair_id(Venue::Binance, market_type, symbol),
        None,
        time,
        timeliness,
        values,
    )?)
}

fn parse_decimal(field: &'static str, value: &str) -> Result<Decimal, SpotRestProtocolError> {
    Decimal::from_str(value)
        .map_err(|_| SpotRestProtocolError::InvalidNumber(field, value.to_owned()))
}

fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, SpotRestProtocolError> {
    value
        .checked_mul(1_000_000)
        .ok_or(SpotRestProtocolError::TimestampOutOfRange(value))
}

#[derive(Debug, Error)]
pub(crate) enum SpotRestProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Frame(#[from] MarketFrameError),
    #[error("invalid number in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("millisecond timestamp cannot be represented as nanoseconds: {0}")]
    TimestampOutOfRange(i64),
    #[error("spot REST parser does not support market type {0:?}")]
    UnsupportedMarketType(MarketType),
}

impl SpotRestProtocolError {
    pub(crate) fn data_error(&self) -> Option<DataParseError> {
        match self {
            Self::Json(_) => Some(DataParseError::unparseable("response")),
            Self::Frame(_) => Some(DataParseError::unparseable("frame")),
            Self::InvalidNumber(field, _) => Some(DataParseError::unparseable(field)),
            Self::TimestampOutOfRange(_) => Some(DataParseError::unparseable("timestamp")),
            Self::UnsupportedMarketType(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_batched_price_and_volume_for_cross_margin() {
        let prices = parse_price_tickers(
            r#"[{"symbol":"BTCUSDT","price":"60001.00"}]"#,
            MarketType::CrossMargin,
            1_700_000_000_001_000_000,
        )
        .unwrap();
        let volumes = parse_ticker_24h(
            r#"[{"symbol":"BTCUSDT","volume":"12.5","quoteVolume":"750000","closeTime":1700000000000}]"#,
            MarketType::CrossMargin,
            1_700_000_000_001_000_000,
        )
        .unwrap();

        assert_eq!(
            prices[0].pair_id,
            market_pair_id(Venue::Binance, MarketType::CrossMargin, "BTCUSDT")
        );
        assert_eq!(prices[0].values()[0].kind, TickType::LastPrice);
        assert_eq!(volumes[0].values()[0].kind, TickType::BaseVolume);
        assert_eq!(volumes[0].values()[1].kind, TickType::QuoteVolume);
        assert!(
            prices
                .iter()
                .chain(&volumes)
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
        assert_eq!(volumes[0].time_ns, 1_700_000_000_000_000_000);
        assert_eq!(volumes[0].timeliness_ns, 1_000_000);
    }
}
