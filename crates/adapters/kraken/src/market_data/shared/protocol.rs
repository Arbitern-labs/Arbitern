//! 将 Kraken Spot 与 Futures 行情响应解码为统一的 `MarketFrame`。
//! 校验服务端结果，解析精确十进制，只映射 REST 最新价、成交量、持仓量、小时级小数资金费率（`relativeFundingRate`，不用绝对值 `fundingRate`）和结算周期。
//! BBO 由独立 WS 协议输出；HTTP 轮询、元数据解析、订阅协调和私有 API 由其他模块负责。
use adapter_polling::{PollingError, PublicDataError, SourceError, frames, premium_index};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{MarketFrame, MarketStats, MarketType, TickType, Venue};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;
use std::str::FromStr;
use thiserror::Error;
const HOUR_NS: i64 = 3_600_000_000_000;
pub(crate) fn parse_futures(
    text: &str,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, KrakenProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    if root["result"] != "success" {
        return Err(KrakenProtocolError::Server(
            root["error"].as_str().unwrap_or("unknown error").into(),
        ));
    }
    let item = root["tickers"]
        .as_array()
        .and_then(|v| v.iter().find(|v| v["symbol"] == instrument))
        .ok_or_else(|| KrakenProtocolError::MissingInstrument(instrument.into()))?;
    parse_futures_item(item, instrument, received)
}

/// Parses the full Futures `/tickers` response into display-only 24h summaries, reusing the
/// per-instrument parser; rows that fail to parse (e.g. indices) are skipped.
pub(crate) fn parse_futures_stats(
    text: &str,
    received: i64,
) -> Result<Vec<MarketStats>, KrakenProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    if root["result"] != "success" {
        return Err(KrakenProtocolError::Server(
            root["error"].as_str().unwrap_or("unknown error").into(),
        ));
    }
    Ok(root["tickers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let symbol = item["symbol"].as_str()?;
            let frames = parse_futures_item(item, symbol, received).ok()?;
            Some(MarketStats::from_frames(symbol, &frames))
        })
        .collect())
}

fn parse_futures_item(
    item: &Value,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, KrakenProtocolError> {
    let mark = decimal(item, "markPrice")?;
    let index = decimal(item, "indexPrice")?;
    let oi = decimal(item, "openInterest")?;
    if index <= Decimal::ZERO {
        return Err(KrakenProtocolError::Data(DataParseError::implausible(
            "index_price",
        )));
    }
    let values = vec![
        (TickType::LastPrice, decimal(item, "last")?),
        (TickType::MarkPrice, mark),
        (TickType::IndexPrice, index),
        (TickType::PremiumIndex, premium_index(mark, index)?),
        (TickType::BaseVolume, decimal(item, "vol24h")?),
        (TickType::QuoteVolume, decimal(item, "volumeQuote")?),
        (TickType::BaseOpenInterest, oi),
        (
            TickType::QuoteOpenInterest,
            oi.checked_mul(mark)
                .ok_or(KrakenProtocolError::DecimalOverflow)?,
        ),
        // `fundingRate` is Kraken's absolute rate (quote currency per contract); the decimal
        // hourly rate in effect until the next settlement is `relativeFundingRate`.
        (
            TickType::FundingRateNext,
            decimal(item, "relativeFundingRate")?,
        ),
        (TickType::SettleInterval, Decimal::from(HOUR_NS)),
    ];
    Ok(frames(
        Venue::Kraken,
        MarketType::Futures,
        instrument,
        None,
        received,
        received,
        &values,
    )?)
}
pub(crate) fn parse_spot_all(
    text: &str,
    response_key_to_instrument: &HashMap<String, String>,
    received: i64,
) -> Result<Vec<MarketFrame>, KrakenProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    if root["error"].as_array().is_some_and(|v| !v.is_empty()) {
        return Err(KrakenProtocolError::Server(root["error"].to_string()));
    }
    let items = root["result"]
        .as_object()
        .ok_or(KrakenProtocolError::MissingField("result"))?;
    let mut output = Vec::new();
    for (response_key, item) in items {
        let Some(instrument) = response_key_to_instrument.get(response_key) else {
            continue;
        };
        output.extend(parse_spot_item(item, instrument, received)?);
    }
    Ok(output)
}

fn parse_spot_item(
    item: &Value,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, KrakenProtocolError> {
    let base_volume = array_decimal(item, "v", 1)?;
    let quote_volume = base_volume
        .checked_mul(array_decimal(item, "p", 1)?)
        .ok_or(KrakenProtocolError::DecimalOverflow)?;
    let values = vec![
        (TickType::LastPrice, array_decimal(item, "c", 0)?),
        (TickType::BaseVolume, base_volume),
        (TickType::QuoteVolume, quote_volume),
    ];
    Ok(frames(
        Venue::Kraken,
        MarketType::Spot,
        instrument,
        None,
        received,
        received,
        &values,
    )?)
}
fn array_decimal(
    item: &Value,
    field: &'static str,
    index: usize,
) -> Result<Decimal, KrakenProtocolError> {
    let value = item[field]
        .as_array()
        .and_then(|v| v.get(index))
        .ok_or(KrakenProtocolError::MissingField(field))?;
    number(field, value)
}
fn decimal(item: &Value, field: &'static str) -> Result<Decimal, KrakenProtocolError> {
    number(
        field,
        item.get(field)
            .ok_or(KrakenProtocolError::MissingField(field))?,
    )
}
pub(crate) fn number(field: &'static str, value: &Value) -> Result<Decimal, KrakenProtocolError> {
    let raw = value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned);
    Decimal::from_str(&raw).map_err(|_| KrakenProtocolError::InvalidNumber(field, raw))
}
#[derive(Debug, Error)]
pub(crate) enum KrakenProtocolError {
    #[error(transparent)]
    Data(DataParseError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("Kraken server error: {0}")]
    Server(String),
    #[error("Kraken response does not contain instrument {0}")]
    MissingInstrument(String),
    #[error("Kraken response is missing {0}")]
    MissingField(&'static str),
    #[error("invalid Kraken decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("Kraken decimal arithmetic overflow")]
    DecimalOverflow,
}
impl KrakenProtocolError {
    pub(crate) fn into_poll_error(self, symbol: Option<String>) -> SourceError {
        let error = match self {
            Self::Data(error) => error,
            Self::Json(_) => DataParseError::unparseable("ticker"),
            Self::MissingInstrument(_) => DataParseError::missing("instrument"),
            Self::MissingField(field) => DataParseError::missing(field),
            Self::InvalidNumber(field, _) => DataParseError::unparseable(field),
            Self::DecimalOverflow => DataParseError::implausible("quantity"),
            other => return other.into(),
        };
        PublicDataError { symbol, error }.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_futures_ticker() {
        let f=parse_futures(r#"{"result":"success","tickers":[{"symbol":"PF_XBTUSD","last":63000,"markPrice":63001,"bid":62999,"bidSize":2,"ask":63001,"askSize":3,"vol24h":100,"volumeQuote":6300000,"openInterest":50,"fundingRate":0.8561569442075,"relativeFundingRate":0.000010346375,"indexPrice":63002}]}"#,"PF_XBTUSD",1_786_783_700_000_000_000).unwrap();
        let k = f
            .iter()
            .flat_map(MarketFrame::values)
            .map(|v| v.kind)
            .collect::<Vec<_>>();
        assert!(k.iter().all(|kind| !matches!(
            kind,
            TickType::BidPrice | TickType::BidSize | TickType::AskPrice | TickType::AskSize
        )));
        assert!(k.contains(&TickType::PremiumIndex));
        assert!(k.contains(&TickType::QuoteOpenInterest));
        let funding = f
            .iter()
            .flat_map(MarketFrame::values)
            .find(|v| v.kind == TickType::FundingRateNext)
            .unwrap();
        assert_eq!(
            funding.value(),
            Decimal::from_str("0.000010346375").unwrap()
        );
    }

    #[test]
    fn parses_spot_tickers_through_arbitern_response_key_aliases() {
        let aliases = HashMap::from([("XXBTZUSD".to_owned(), "XBTUSD".to_owned())]);
        let frames = parse_spot_all(
            r#"{"error":[],"result":{"XXBTZUSD":{"a":["63001","1","2"],"b":["62999","1","3"],"c":["63000","1"],"v":["4","5"],"p":["62000","62500"]}}}"#,
            &aliases,
            1_786_783_700_000_000_000,
        )
        .unwrap();
        let expected = arb_domain::market_pair_id(Venue::Kraken, MarketType::Spot, "XBTUSD");
        assert!(frames.iter().all(|frame| frame.pair_id == expected));
        let kinds = frames
            .iter()
            .flat_map(MarketFrame::values)
            .map(|value| value.kind)
            .collect::<Vec<_>>();
        assert!(kinds.iter().all(|kind| !matches!(
            kind,
            TickType::BidPrice | TickType::BidSize | TickType::AskPrice | TickType::AskSize
        )));
        assert!(kinds.contains(&TickType::QuoteVolume));
    }

    #[test]
    fn bulk_futures_stats_skip_unparseable_rows() {
        let stats = parse_futures_stats(r#"{"result":"success","tickers":[{"symbol":"PF_XBTUSD","last":63000,"markPrice":63001,"vol24h":100,"volumeQuote":6300000,"openInterest":50,"fundingRate":0.8561569442075,"relativeFundingRate":0.000010346375,"indexPrice":63002},{"symbol":"in_xbtusd","last":1}]}"#, 1_786_783_700_000_000_000).unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].instrument, "PF_XBTUSD");
        assert_eq!(stats[0].quote_volume_24h, Some(Decimal::from(6_300_000)));
        assert_eq!(stats[0].open_interest_value, Some(Decimal::from(3_150_050)));
    }
}
