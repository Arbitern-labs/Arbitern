//! 将 Bybit V5 行情产品响应解码为统一的 `MarketFrame` 或闭合 `KlinePoint`。
//! REST ticker 只输出非盘口字段；BBO 由独立 WS 协议提供。
//! 本模块也承载无状态的一次性分钟历史 HTTP 请求，按 Bybit 分页规则收集并过滤 LAST-TRADE 与溢价指数 K 线，
//! 并读取已结算资金费率历史。
//! 订阅协调、轮询生命周期、Store 写入、账户和订单执行不属于本模块。
use adapter_polling::{
    PollingError, SourceError, frames, milliseconds_to_nanoseconds, premium_index,
    unix_timestamp_ns,
};
use arb_domain::{
    FundingRateQuote, HistoricalRatePoint, KlinePoint, MarketFrame, MarketStats, MarketType,
    TickType, Venue,
};
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;
use thiserror::Error;

const ONE_MINUTE_NS: i64 = 60_000_000_000;
const NS_PER_MILLISECOND: i64 = 1_000_000;
const KLINE_PAGE_LIMIT: i64 = 1_000;

/// Fetches closed market (last-trade) one-minute candles for an open-time range.
///
/// Bybit returns kline pages newest-first and does not expose a REST closed flag. Pagination walks
/// backwards from the requested end; the current candle is excluded by its one-minute close time.
pub(crate) async fn fetch_minute_candles(
    client: &Client,
    category: &str,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, SourceError> {
    fetch_kline_history(
        client,
        KlineSource::Trade,
        category,
        instrument,
        from_ns,
        to_ns,
    )
    .await
}

/// Bybit one-minute kline families sharing the same newest-first pagination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KlineSource {
    /// Last-trade candles with volume and turnover.
    Trade,
    /// Premium-index candles; rows carry only OHLC.
    PremiumIndex,
}

pub(crate) async fn fetch_kline_history(
    client: &Client,
    source: KlineSource,
    category: &str,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, SourceError> {
    let url = match source {
        KlineSource::Trade => "https://api.bybit.com/v5/market/kline",
        KlineSource::PremiumIndex => "https://api.bybit.com/v5/market/premium-index-price-kline",
    };
    if from_ns >= to_ns {
        return Ok(Vec::new());
    }
    if from_ns < 0 || to_ns <= 0 {
        return Err(BybitProtocolError::InvalidRange.into());
    }
    let range_start_ms = from_ns / NS_PER_MILLISECOND;
    let mut range_end_ms = (to_ns - 1) / NS_PER_MILLISECOND;
    let now_ns = unix_timestamp_ns()?;
    let mut points = Vec::new();

    loop {
        let query = [
            ("category", category.to_owned()),
            ("symbol", instrument.to_owned()),
            ("interval", "1".to_owned()),
            ("start", range_start_ms.to_string()),
            ("end", range_end_ms.to_string()),
            ("limit", KLINE_PAGE_LIMIT.to_string()),
        ];
        let text = client
            .get(url)
            .query(&query)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let page = parse_kline_page(&text, source, category, instrument)?;
        let page_len = page.len();
        let Some(oldest_ms) = page
            .iter()
            .map(|point| point.open_time / NS_PER_MILLISECOND)
            .min()
        else {
            break;
        };
        points.extend(filter_closed_range(page, from_ns, to_ns, now_ns));

        if oldest_ms <= range_start_ms
            || page_len < usize::try_from(KLINE_PAGE_LIMIT).unwrap_or(usize::MAX)
        {
            break;
        }
        let next_end_ms = oldest_ms.saturating_sub(1);
        if next_end_ms >= range_end_ms {
            return Err(BybitProtocolError::PaginationStalled.into());
        }
        range_end_ms = next_end_ms;
    }

    points.sort_by_key(|point| point.open_time);
    points.dedup_by_key(|point| point.open_time);
    Ok(points)
}

fn parse_kline_page(
    text: &str,
    source: KlineSource,
    category: &str,
    instrument: &str,
) -> Result<Vec<KlinePoint>, BybitProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    if root["result"]["category"].as_str() != Some(category) {
        return Err(BybitProtocolError::WrongCategory);
    }
    if root["result"]["symbol"].as_str() != Some(instrument) {
        return Err(BybitProtocolError::MissingInstrument(instrument.to_owned()));
    }
    root["result"]["list"]
        .as_array()
        .ok_or(BybitProtocolError::MissingField("result.list"))?
        .iter()
        .map(|row| parse_kline_row(row, source))
        .collect()
}

fn parse_kline_row(row: &Value, source: KlineSource) -> Result<KlinePoint, BybitProtocolError> {
    let values = row.as_array().ok_or(BybitProtocolError::InvalidKlineRow)?;
    let columns = if source == KlineSource::Trade { 7 } else { 5 };
    if values.len() < columns {
        return Err(BybitProtocolError::InvalidKlineRow);
    }
    let open_time = milliseconds_to_nanoseconds(value_i64(&values[0], "open time")?)?;
    let close_time = open_time
        .checked_add(ONE_MINUTE_NS - 1)
        .ok_or(BybitProtocolError::TimestampOutOfRange)?;
    Ok(KlinePoint {
        open_time,
        close_time,
        open: value_decimal(&values[1], "open")?,
        high: value_decimal(&values[2], "high")?,
        low: value_decimal(&values[3], "low")?,
        close: value_decimal(&values[4], "close")?,
        base_volume: match source {
            KlineSource::Trade => value_decimal(&values[5], "volume")?,
            KlineSource::PremiumIndex => Decimal::ZERO,
        },
        quote_volume: match source {
            KlineSource::Trade => value_decimal(&values[6], "turnover")?,
            KlineSource::PremiumIndex => Decimal::ZERO,
        },
        trade_count: None,
    })
}

/// Fetches settled linear funding rates whose settlement falls in `[from_ns, to_ns)`.
pub(crate) async fn fetch_funding_history(
    client: &Client,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<HistoricalRatePoint>, SourceError> {
    let text = client
        .get("https://api.bybit.com/v5/market/funding/history")
        .query(&[
            ("category", "linear".to_owned()),
            ("symbol", instrument.to_owned()),
            ("startTime", (from_ns / NS_PER_MILLISECOND).to_string()),
            ("endTime", (to_ns / NS_PER_MILLISECOND).to_string()),
            ("limit", "200".to_owned()),
        ])
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    Ok(parse_funding_history(&text, instrument)?)
}

fn parse_funding_history(
    text: &str,
    instrument: &str,
) -> Result<Vec<HistoricalRatePoint>, BybitProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    root["result"]["list"]
        .as_array()
        .ok_or(BybitProtocolError::MissingField("result.list"))?
        .iter()
        .filter(|item| item["symbol"] == instrument)
        .map(|item| {
            Ok(HistoricalRatePoint {
                time: milliseconds_to_nanoseconds(value_i64(
                    &item["fundingRateTimestamp"],
                    "fundingRateTimestamp",
                )?)?,
                value: value_decimal(&item["fundingRate"], "fundingRate")?,
            })
        })
        .collect()
}

fn filter_closed_range(
    points: impl IntoIterator<Item = KlinePoint>,
    from_ns: i64,
    to_ns: i64,
    now_ns: i64,
) -> Vec<KlinePoint> {
    points
        .into_iter()
        .filter(|point| {
            point.open_time >= from_ns
                && point.open_time < to_ns
                && point.open_time.saturating_add(ONE_MINUTE_NS) <= now_ns
        })
        .collect()
}

fn value_i64(value: &Value, field: &'static str) -> Result<i64, BybitProtocolError> {
    value
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .or_else(|| value.as_i64())
        .ok_or(BybitProtocolError::MissingField(field))
}

fn value_decimal(value: &Value, field: &'static str) -> Result<Decimal, BybitProtocolError> {
    let raw = value
        .as_str()
        .ok_or(BybitProtocolError::MissingField(field))?;
    parse(field, raw)
}

pub(crate) fn parse_ticker(
    text: &str,
    market_type: MarketType,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, BybitProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    let item = root["result"]["list"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
        .ok_or_else(|| BybitProtocolError::MissingInstrument(instrument.to_owned()))?;
    parse_ticker_item(&root, item, market_type, instrument, received_timestamp_ns)
}

/// Parses a full-category `/v5/market/tickers` response into display-only 24h summaries,
/// reusing the per-instrument ticker parser; rows that fail to parse are skipped.
pub(crate) fn parse_ticker_stats(
    text: &str,
    market_type: MarketType,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketStats>, BybitProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    let items = root["result"]["list"]
        .as_array()
        .ok_or(BybitProtocolError::MissingField("result.list"))?;
    Ok(items
        .iter()
        .filter_map(|item| {
            let symbol = item["symbol"].as_str()?;
            let frames =
                parse_ticker_item(&root, item, market_type, symbol, received_timestamp_ns).ok()?;
            Some(MarketStats::from_frames(symbol, &frames))
        })
        .collect())
}

/// Parses one Bybit funding history row and its nearby mark-price candle.
pub(crate) fn parse_funding_quote(
    funding_text: &str,
    mark_text: &str,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, BybitProtocolError> {
    let funding: Value = serde_json::from_str(funding_text)?;
    ensure_success(&funding)?;
    if funding["result"]["category"].as_str() != Some("linear") {
        return Err(BybitProtocolError::WrongCategory);
    }
    let Some(funding_item) = funding["result"]["list"]
        .as_array()
        .and_then(|items| items.first())
    else {
        return Ok(None);
    };

    let mark: Value = serde_json::from_str(mark_text)?;
    ensure_success(&mark)?;
    if mark["result"]["category"].as_str() != Some("linear") {
        return Err(BybitProtocolError::WrongCategory);
    }
    let Some(mark_row) = mark["result"]["list"]
        .as_array()
        .and_then(|items| items.first())
    else {
        return Ok(None);
    };
    let mark_values = mark_row
        .as_array()
        .ok_or(BybitProtocolError::InvalidKlineRow)?;
    if mark_values.len() < 2 {
        return Err(BybitProtocolError::InvalidKlineRow);
    }
    let funding_time_ms = value_i64(
        &funding_item["fundingRateTimestamp"],
        "fundingRateTimestamp",
    )?;
    let quote = FundingRateQuote {
        rate: decimal(funding_item, "fundingRate")?,
        mark_price: value_decimal(&mark_values[1], "mark price")?,
        timestamp_ns: milliseconds_to_nanoseconds(funding_time_ms)?,
    };
    Ok(quote.is_valid_for(target_ns).then_some(quote))
}

fn ensure_success(root: &Value) -> Result<(), BybitProtocolError> {
    if root["retCode"].as_i64() != Some(0) {
        return Err(BybitProtocolError::Server(
            root["retMsg"]
                .as_str()
                .unwrap_or("unknown error")
                .to_owned(),
        ));
    }
    Ok(())
}

fn parse_ticker_item(
    root: &Value,
    item: &Value,
    market_type: MarketType,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, BybitProtocolError> {
    let timestamp_ms = root["time"]
        .as_i64()
        .ok_or(BybitProtocolError::MissingField("time"))?;
    let event_time_ns = milliseconds_to_nanoseconds(timestamp_ms)?;

    let mut values = Vec::new();
    push(&mut values, item, "lastPrice", TickType::LastPrice)?;
    push(&mut values, item, "markPrice", TickType::MarkPrice)?;
    push(&mut values, item, "indexPrice", TickType::IndexPrice)?;
    let is_derivative = market_type == MarketType::Futures;
    if is_derivative {
        let mark = decimal(item, "markPrice")?;
        let index = decimal(item, "indexPrice")?;
        values.push((TickType::PremiumIndex, premium_index(mark, index)?));
    }
    push(&mut values, item, "volume24h", TickType::BaseVolume)?;
    push(&mut values, item, "turnover24h", TickType::QuoteVolume)?;
    push(
        &mut values,
        item,
        "openInterest",
        TickType::BaseOpenInterest,
    )?;
    push(
        &mut values,
        item,
        "openInterestValue",
        TickType::QuoteOpenInterest,
    )?;
    push(&mut values, item, "fundingRate", TickType::FundingRateNext)?;
    if is_derivative && let Some(cap) = optional_decimal(item, "fundingCap")? {
        values.push((TickType::FundingRateUpper, cap));
        values.push((TickType::FundingRateLower, -cap));
    }
    if is_derivative && let Some(interval_hours) = optional_decimal(item, "fundingIntervalHour")? {
        values.push((
            TickType::SettleInterval,
            interval_hours * Decimal::from(3_600_000_000_000_i64),
        ));
    }
    if is_derivative && let Some(next_ms) = optional_decimal(item, "nextFundingTime")? {
        values.push((
            TickType::SettleTimeNext,
            next_ms * Decimal::from(1_000_000_i64),
        ));
    }

    Ok(frames(
        Venue::Bybit,
        market_type,
        instrument,
        None,
        event_time_ns,
        received_timestamp_ns,
        &values,
    )?)
}

fn push(
    values: &mut Vec<(TickType, Decimal)>,
    item: &Value,
    field: &'static str,
    kind: TickType,
) -> Result<(), BybitProtocolError> {
    if let Some(raw) = item[field].as_str()
        && !raw.is_empty()
    {
        values.push((kind, parse(field, raw)?));
    }
    Ok(())
}

fn decimal(item: &Value, field: &'static str) -> Result<Decimal, BybitProtocolError> {
    let raw = item[field]
        .as_str()
        .ok_or(BybitProtocolError::MissingField(field))?;
    parse(field, raw)
}

fn optional_decimal(
    item: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, BybitProtocolError> {
    let Some(raw) = item[field].as_str().filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    parse(field, raw).map(Some)
}

fn parse(field: &'static str, raw: &str) -> Result<Decimal, BybitProtocolError> {
    Decimal::from_str(raw).map_err(|_| BybitProtocolError::InvalidNumber(field, raw.to_owned()))
}

#[derive(Debug, Error)]
pub(crate) enum BybitProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("Bybit server error: {0}")]
    Server(String),
    #[error("Bybit response is missing {0}")]
    MissingField(&'static str),
    #[error("Bybit response does not contain instrument {0}")]
    MissingInstrument(String),
    #[error("invalid Bybit decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("Bybit kline response has the wrong category")]
    WrongCategory,
    #[error("invalid Bybit minute-candle range")]
    InvalidRange,
    #[error("invalid Bybit kline row")]
    InvalidKlineRow,
    #[error("Bybit kline timestamp is out of range")]
    TimestampOutOfRange,
    #[error("Bybit kline pagination did not advance")]
    PaginationStalled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_premium_index_page_and_funding_history() {
        // Shapes captured from the public V5 endpoints on 2026-10-19.
        let premium = r#"{"retCode":0,"retMsg":"OK","result":{"symbol":"BTCUSDT","category":"linear","list":[["1792391580000","-0.00043080","-0.00043080","-0.00045964","-0.00045964"]]}}"#;
        let points =
            parse_kline_page(premium, KlineSource::PremiumIndex, "linear", "BTCUSDT").unwrap();
        assert_eq!(points[0].close, Decimal::new(-45_964, 8));
        assert!(parse_kline_page(premium, KlineSource::Trade, "linear", "BTCUSDT").is_err());
        let funding = r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[{"symbol":"BTCUSDT","fundingRate":"0.00002632","fundingRateTimestamp":"1792368000000"}]}}"#;
        let points = parse_funding_history(funding, "BTCUSDT").unwrap();
        assert_eq!(points[0].time, 1_792_368_000_000_000_000);
        assert_eq!(points[0].value, Decimal::new(2_632, 8));
    }

    #[test]
    fn rest_spot_ticker_keeps_auxiliary_fields_without_bbo() {
        let text = r#"{"retCode":0,"time":1000,"result":{"list":[{"symbol":"BTCUSDT","lastPrice":"10","volume24h":"2","turnover24h":"20","bid1Price":"9","bid1Size":"1","ask1Price":"11","ask1Size":"1"}]}}"#;
        let frames = parse_ticker(text, MarketType::Spot, "BTCUSDT", 1_000_000_000).unwrap();
        let kinds = frames
            .iter()
            .flat_map(MarketFrame::values)
            .map(|value| value.kind)
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                TickType::LastPrice,
                TickType::BaseVolume,
                TickType::QuoteVolume
            ]
        );
    }

    #[test]
    fn parses_futures_ticker_with_all_requested_fields() {
        let frames = parse_ticker(
            r#"{"retCode":0,"retMsg":"OK","result":{"list":[{"symbol":"BTCUSDT","lastPrice":"63022.5","indexPrice":"63051.35","markPrice":"63025.48","openInterest":"65490.668","openInterestValue":"4127580786.22","turnover24h":"2082938333.88","volume24h":"33133.195","fundingRate":"0.00001171","nextFundingTime":"1786809600000","ask1Size":"4.499","bid1Price":"63022.4","ask1Price":"63022.5","bid1Size":"4.254","fundingIntervalHour":"8","fundingCap":"0.005"}]},"time":1786783728257}"#,
            MarketType::Futures,
            "BTCUSDT",
            1_786_783_728_300_000_000,
        )
        .unwrap();
        let kinds = frames
            .iter()
            .flat_map(MarketFrame::values)
            .map(|value| value.kind)
            .collect::<Vec<_>>();
        assert!(kinds.iter().all(|kind| !matches!(
            kind,
            TickType::BidPrice | TickType::BidSize | TickType::AskPrice | TickType::AskSize
        )));
        assert!(kinds.contains(&TickType::PremiumIndex));
        assert!(kinds.contains(&TickType::FundingRateUpper));
        assert!(kinds.contains(&TickType::SettleTimeNext));
        assert!(kinds.contains(&TickType::QuoteOpenInterest));
    }

    #[test]
    fn parses_and_filters_closed_klines_by_open_time() {
        let minute = 60_000_i64;
        let text = format!(
            r#"{{"retCode":0,"retMsg":"OK","result":{{"category":"spot","symbol":"BTCUSDT","list":[
                ["{}","10","11","9","10.5","2","21"],
                ["{}","11","12","10","11.5","3","34.5"],
                ["{}","12","13","11","12.5","4","49"]
            ]}}}}"#,
            minute * 3,
            minute * 2,
            minute,
        );
        let mut points = filter_closed_range(
            parse_kline_page(&text, KlineSource::Trade, "spot", "BTCUSDT").unwrap(),
            minute * 2 * NS_PER_MILLISECOND,
            minute * 4 * NS_PER_MILLISECOND,
            minute * 4 * NS_PER_MILLISECOND,
        );
        points.sort_by_key(|point| point.open_time);
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].open_time, minute * 2 * NS_PER_MILLISECOND);
        assert_eq!(points[1].base_volume, Decimal::from(2));
    }

    #[test]
    fn funding_quote_uses_zero_rate_and_mark_kline_open() {
        let target = 1_700_000_000_000_000_000;
        let quote = parse_funding_quote(
            r#"{"retCode":0,"result":{"category":"linear","list":[{"fundingRate":"0","fundingRateTimestamp":"1700000000000"}]}}"#,
            r#"{"retCode":0,"result":{"category":"linear","list":[["1700000000000","101.25","102","100","101","0","0"]]}}"#,
            target,
        )
        .unwrap()
        .unwrap();
        assert_eq!(quote.rate, Decimal::ZERO);
        assert_eq!(quote.mark_price, Decimal::new(10125, 2));
        assert_eq!(quote.timestamp_ns, target);
    }

    #[test]
    fn funding_quote_rejects_missing_mark_and_stale_funding() {
        let target = 1_700_000_000_000_000_000;
        let funding = r#"{"retCode":0,"result":{"category":"linear","list":[{"fundingRate":"0.1","fundingRateTimestamp":"1700000000000"}]}}"#;
        assert!(
            parse_funding_quote(
                funding,
                r#"{"retCode":0,"result":{"category":"linear","list":[["1700000000000","0"]]}}"#,
                target,
            )
            .unwrap()
            .is_none()
        );
        assert!(parse_funding_quote(
            r#"{"retCode":0,"result":{"category":"linear","list":[{"fundingRate":"0.1","fundingRateTimestamp":"1700600000000"}]}}"#,
            r#"{"retCode":0,"result":{"category":"linear","list":[["1700600000000","101"]]}}"#,
            target,
        )
        .unwrap()
        .is_none());
        assert!(
            parse_funding_quote(
                r#"{"retCode":0,"result":{"category":"linear","list":[]}}"#,
                r#"{"retCode":0,"result":{"category":"linear","list":[]}}"#,
                target,
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn bulk_stats_read_every_listed_ticker() {
        let stats = parse_ticker_stats(
            r#"{"retCode":0,"retMsg":"OK","result":{"list":[{"symbol":"BTCUSDT","lastPrice":"63022.5","indexPrice":"63051.35","markPrice":"63025.48","openInterest":"65490.668","openInterestValue":"4127580786.22","turnover24h":"2082938333.88","volume24h":"33133.195","fundingRate":"0.00001171"}]},"time":1786783728257}"#,
            MarketType::Futures,
            1_786_783_728_300_000_000,
        )
        .unwrap();
        assert_eq!(stats[0].open_interest, Some(Decimal::new(65_490_668, 3)));
        assert_eq!(
            stats[0].quote_volume_24h,
            Some(Decimal::new(208_293_833_388, 2))
        );
    }
}
