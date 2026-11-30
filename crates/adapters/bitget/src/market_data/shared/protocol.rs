//! 将 Bitget Spot 与 Futures 行情 JSON 解码为统一的 `MarketFrame` 或闭合 `KlinePoint`。
//! REST ticker 只输出非盘口字段；BBO 由独立 WS 协议提供。
//! 本模块也承载无状态的一次性分钟历史 HTTP 请求，按 UTA 分页规则收集并过滤 LAST-TRADE 与溢价指数 K 线，
//! 并分页读取已结算资金费率历史。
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
use std::{str::FromStr, time::Duration};
use thiserror::Error;

const ONE_MINUTE_NS: i64 = 60_000_000_000;
const NS_PER_MILLISECOND: i64 = 1_000_000;
const KLINE_PAGE_LIMIT: i64 = 100;
/// 100 settlements per page; five pages cover more than 20 days of hourly funding.
const FUNDING_MAX_PAGES: u32 = 5;

/// Fetches closed market (last-trade) one-minute candles for an open-time range.
///
/// Bitget's UTA history endpoint returns a bounded page before `endTime`; walking the oldest row
/// backwards is required because a 24-hour request can contain more than one page.
pub(crate) async fn fetch_minute_candles(
    client: &Client,
    category: &str,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, SourceError> {
    fetch_kline_history(client, category, "market", instrument, from_ns, to_ns).await
}

/// Walks UTA `history-candles` for one candle `type`: `market` (last trade) or `premium`
/// (exchange premium index; the value is case-sensitive, `PREMIUM` silently returns trades).
pub(crate) async fn fetch_kline_history(
    client: &Client,
    category: &str,
    candle_type: &str,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, SourceError> {
    if from_ns >= to_ns {
        return Ok(Vec::new());
    }
    if from_ns < 0 || to_ns <= 0 {
        return Err(BitgetProtocolError::InvalidRange.into());
    }
    let range_start_ms = from_ns / NS_PER_MILLISECOND;
    let mut range_end_ms = candle_end_ms(to_ns);
    let now_ns = unix_timestamp_ns()?;
    let mut points = Vec::new();

    loop {
        let query = [
            ("category", category.to_owned()),
            ("symbol", instrument.to_owned()),
            ("interval", "1m".to_owned()),
            ("type", candle_type.to_owned()),
            ("startTime", range_start_ms.to_string()),
            ("endTime", range_end_ms.to_string()),
            ("limit", KLINE_PAGE_LIMIT.to_string()),
        ];
        let send = || {
            client
                .get("https://api.bitget.com/api/v3/market/history-candles")
                .query(&query)
                .send()
        };
        let mut response = send().await?;
        // The quota is per IP, including other callers. Retry only the throttled page;
        // the application still bounds the entire history read to 30 seconds.
        for seconds in [1, 2] {
            if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
                break;
            }
            let seconds = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
                .unwrap_or(seconds);
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            response = send().await?;
        }
        let text = response.error_for_status()?.text().await?;
        let page = parse_kline_page(&text)?;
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
        // endTime is exclusive and rounded to a minute. Subtracting 1 ms skips a whole bar.
        if oldest_ms >= range_end_ms {
            return Err(BitgetProtocolError::PaginationStalled.into());
        }
        range_end_ms = oldest_ms;
        // ponytail: 5 pages/s per query leaves room for two legs under the 20/s/IP limit;
        // use a shared endpoint limiter if concurrent viewers exhaust that headroom.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    points.sort_by_key(|point| point.open_time);
    points.dedup_by_key(|point| point.open_time);
    Ok(points)
}

/// Fetches settled USDT-futures funding rates, paging newest-first until the window start.
pub(crate) async fn fetch_funding_history(
    client: &Client,
    instrument: &str,
    from_ns: i64,
) -> Result<Vec<HistoricalRatePoint>, SourceError> {
    let mut points = Vec::new();
    for page in 1..=FUNDING_MAX_PAGES {
        let text = client
            .get("https://api.bitget.com/api/v2/mix/market/history-fund-rate")
            .query(&[
                ("productType", "USDT-FUTURES".to_owned()),
                ("symbol", instrument.to_owned()),
                ("pageSize", "100".to_owned()),
                ("pageNo", page.to_string()),
            ])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let rows = parse_funding_history(&text, instrument)?;
        let done = rows.len() < 100 || rows.iter().any(|point| point.time < from_ns);
        points.extend(rows);
        if done {
            break;
        }
    }
    Ok(points)
}

fn parse_funding_history(
    text: &str,
    instrument: &str,
) -> Result<Vec<HistoricalRatePoint>, BitgetProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    root["data"]
        .as_array()
        .ok_or(BitgetProtocolError::MissingField("data"))?
        .iter()
        .filter(|item| item["symbol"] == instrument)
        .map(|item| {
            Ok(HistoricalRatePoint {
                time: milliseconds_to_nanoseconds(value_i64(&item["fundingTime"], "fundingTime")?)?,
                value: value_decimal(&item["fundingRate"], "fundingRate")?,
            })
        })
        .collect()
}

fn candle_end_ms(to_ns: i64) -> i64 {
    (to_ns / ONE_MINUTE_NS + i64::from(to_ns % ONE_MINUTE_NS != 0)) * 60_000
}

fn parse_kline_page(text: &str) -> Result<Vec<KlinePoint>, BitgetProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    root["data"]
        .as_array()
        .ok_or(BitgetProtocolError::MissingField("data"))?
        .iter()
        .map(parse_kline_row)
        .collect()
}

fn parse_kline_row(row: &Value) -> Result<KlinePoint, BitgetProtocolError> {
    let values = row.as_array().ok_or(BitgetProtocolError::InvalidKlineRow)?;
    if values.len() < 7 {
        return Err(BitgetProtocolError::InvalidKlineRow);
    }
    let open_time = milliseconds_to_nanoseconds(value_i64(&values[0], "open time")?)?;
    let close_time = open_time
        .checked_add(ONE_MINUTE_NS - 1)
        .ok_or(BitgetProtocolError::TimestampOutOfRange)?;
    Ok(KlinePoint {
        open_time,
        close_time,
        open: value_decimal(&values[1], "open")?,
        high: value_decimal(&values[2], "high")?,
        low: value_decimal(&values[3], "low")?,
        close: value_decimal(&values[4], "close")?,
        base_volume: value_decimal(&values[5], "volume")?,
        quote_volume: value_decimal(&values[6], "turnover")?,
        trade_count: None,
    })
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

fn value_i64(value: &Value, field: &'static str) -> Result<i64, BitgetProtocolError> {
    value
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .or_else(|| value.as_i64())
        .ok_or(BitgetProtocolError::MissingField(field))
}

fn value_decimal(value: &Value, field: &'static str) -> Result<Decimal, BitgetProtocolError> {
    let raw = value
        .as_str()
        .ok_or(BitgetProtocolError::MissingField(field))?;
    parse(field, raw)
}

pub(crate) fn parse_ticker(
    text: &str,
    funding_text: Option<&str>,
    market_type: MarketType,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, BitgetProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    let item = root["data"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
        .ok_or_else(|| BitgetProtocolError::MissingInstrument(instrument.to_owned()))?;
    let funding = funding_text.map(serde_json::from_str).transpose()?;
    if let Some(funding) = &funding {
        ensure_success(funding)?;
    }
    parse_ticker_item(
        item,
        funding.as_ref(),
        market_type,
        instrument,
        received_timestamp_ns,
    )
}

/// Parses a full-category Spot (v2) or USDT-FUTURES (v3) tickers response into display-only
/// 24h summaries, reusing the per-instrument ticker parsers; rows that fail to parse are skipped.
pub(crate) fn parse_ticker_stats(
    text: &str,
    market_type: MarketType,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketStats>, BitgetProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    let items = root["data"]
        .as_array()
        .ok_or(BitgetProtocolError::MissingField("data"))?;
    Ok(items
        .iter()
        .filter_map(|item| {
            let symbol = item["symbol"].as_str()?;
            let frames = if market_type == MarketType::Spot {
                parse_spot_ticker_item(&root, item, symbol, received_timestamp_ns)
            } else {
                parse_ticker_item(item, None, market_type, symbol, received_timestamp_ns)
            }
            .ok()?;
            Some(MarketStats::from_frames(symbol, &frames))
        })
        .collect())
}

/// Parses one Bitget funding history row and its nearby mark-price candle.
pub(crate) fn parse_funding_quote(
    funding_text: &str,
    mark_text: &str,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, BitgetProtocolError> {
    let funding: Value = serde_json::from_str(funding_text)?;
    ensure_success(&funding)?;
    let Some(funding_item) = funding["data"].as_array().and_then(|items| items.first()) else {
        return Ok(None);
    };
    let mark: Value = serde_json::from_str(mark_text)?;
    ensure_success(&mark)?;
    let Some(mark_row) = mark["data"].as_array().and_then(|items| items.first()) else {
        return Ok(None);
    };
    let mark_values = mark_row
        .as_array()
        .ok_or(BitgetProtocolError::InvalidKlineRow)?;
    if mark_values.len() < 2 {
        return Err(BitgetProtocolError::InvalidKlineRow);
    }
    let funding_time_ms = integer(funding_item, "fundingTime")?;
    let quote = FundingRateQuote {
        rate: decimal(funding_item, "fundingRate")?,
        mark_price: value_decimal(&mark_values[1], "mark price")?,
        timestamp_ns: milliseconds_to_nanoseconds(funding_time_ms)?,
    };
    Ok(quote.is_valid_for(target_ns).then_some(quote))
}

fn parse_ticker_item(
    item: &Value,
    funding: Option<&Value>,
    market_type: MarketType,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, BitgetProtocolError> {
    let timestamp_ns = milliseconds_to_nanoseconds(integer(item, "ts")?)?;
    let mut values = Vec::new();
    for (field, kind) in [
        ("lastPrice", TickType::LastPrice),
        ("markPrice", TickType::MarkPrice),
        ("indexPrice", TickType::IndexPrice),
    ] {
        push(&mut values, item, field, kind)?;
    }
    if market_type == MarketType::Futures {
        let mark = decimal(item, "markPrice")?;
        let index = decimal(item, "indexPrice")?;
        values.push((TickType::PremiumIndex, premium_index(mark, index)?));
    }
    for (field, kind) in [
        ("volume24h", TickType::BaseVolume),
        ("turnover24h", TickType::QuoteVolume),
        ("openInterest", TickType::BaseOpenInterest),
    ] {
        push(&mut values, item, field, kind)?;
    }
    if market_type == MarketType::Futures {
        let mark = decimal(item, "markPrice")?;
        let open_interest = decimal(item, "openInterest")?;
        values.push((
            TickType::QuoteOpenInterest,
            open_interest
                .checked_mul(mark)
                .ok_or(BitgetProtocolError::DecimalOverflow)?,
        ));
        push(&mut values, item, "fundingRate", TickType::FundingRateNext)?;
        if let Some(funding) = funding {
            let funding_item = funding["data"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
                .ok_or_else(|| BitgetProtocolError::MissingInstrument(instrument.to_owned()))?;
            push(
                &mut values,
                funding_item,
                "maxFundingRate",
                TickType::FundingRateUpper,
            )?;
            push(
                &mut values,
                funding_item,
                "minFundingRate",
                TickType::FundingRateLower,
            )?;
            values.push((
                TickType::SettleInterval,
                decimal(funding_item, "fundingRateInterval")?
                    * Decimal::from(3_600_000_000_000_i64),
            ));
            values.push((
                TickType::SettleTimeNext,
                decimal(funding_item, "nextUpdate")? * Decimal::from(1_000_000_i64),
            ));
        }
    }
    Ok(frames(
        Venue::Bitget,
        market_type,
        instrument,
        None,
        timestamp_ns,
        received_timestamp_ns,
        &values,
    )?)
}

pub(crate) fn parse_spot_ticker(
    text: &str,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, BitgetProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    let item = root["data"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
        .ok_or_else(|| BitgetProtocolError::MissingInstrument(instrument.to_owned()))?;
    parse_spot_ticker_item(&root, item, instrument, received_timestamp_ns)
}

fn parse_spot_ticker_item(
    root: &Value,
    item: &Value,
    instrument: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, BitgetProtocolError> {
    let time_ns = milliseconds_to_nanoseconds(
        root["requestTime"]
            .as_i64()
            .ok_or(BitgetProtocolError::MissingField("requestTime"))?,
    )?;
    let mut values = Vec::new();
    for (field, kind) in [
        ("lastPr", TickType::LastPrice),
        ("baseVolume", TickType::BaseVolume),
        ("quoteVolume", TickType::QuoteVolume),
    ] {
        push(&mut values, item, field, kind)?;
    }
    Ok(frames(
        Venue::Bitget,
        MarketType::Spot,
        instrument,
        None,
        time_ns,
        received_timestamp_ns,
        &values,
    )?)
}

fn ensure_success(root: &Value) -> Result<(), BitgetProtocolError> {
    if root["code"] == "00000" {
        Ok(())
    } else {
        Err(BitgetProtocolError::Server(
            root["msg"].as_str().unwrap_or("unknown error").to_owned(),
        ))
    }
}

fn integer(item: &Value, field: &'static str) -> Result<i64, BitgetProtocolError> {
    item[field]
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .or_else(|| item[field].as_i64())
        .ok_or(BitgetProtocolError::MissingField(field))
}

fn push(
    values: &mut Vec<(TickType, Decimal)>,
    item: &Value,
    field: &'static str,
    kind: TickType,
) -> Result<(), BitgetProtocolError> {
    if let Some(raw) = item[field].as_str()
        && !raw.is_empty()
    {
        values.push((kind, parse(field, raw)?));
    }
    Ok(())
}

fn decimal(item: &Value, field: &'static str) -> Result<Decimal, BitgetProtocolError> {
    let raw = item[field]
        .as_str()
        .ok_or(BitgetProtocolError::MissingField(field))?;
    parse(field, raw)
}

fn parse(field: &'static str, raw: &str) -> Result<Decimal, BitgetProtocolError> {
    Decimal::from_str(raw).map_err(|_| BitgetProtocolError::InvalidNumber(field, raw.to_owned()))
}

#[derive(Debug, Error)]
pub(crate) enum BitgetProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("Bitget server error: {0}")]
    Server(String),
    #[error("Bitget response is missing {0}")]
    MissingField(&'static str),
    #[error("Bitget response does not contain instrument {0}")]
    MissingInstrument(String),
    #[error("invalid Bitget decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("Bitget decimal arithmetic overflow")]
    DecimalOverflow,
    #[error("invalid Bitget minute-candle range")]
    InvalidRange,
    #[error("invalid Bitget kline row")]
    InvalidKlineRow,
    #[error("Bitget kline timestamp is out of range")]
    TimestampOutOfRange,
    #[error("Bitget kline pagination did not advance")]
    PaginationStalled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_settled_funding_history() {
        // Shape captured from /api/v2/mix/market/history-fund-rate on 2026-10-19.
        let text = r#"{"code":"00000","msg":"success","data":[{"symbol":"BTCUSDT","fundingRate":"0.000079","fundingTime":"1792368000000"},{"symbol":"ETHUSDT","fundingRate":"1","fundingTime":"1"}]}"#;
        let points = parse_funding_history(text, "BTCUSDT").unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].value, Decimal::new(79, 6));
    }

    #[test]
    fn rest_spot_ticker_keeps_auxiliary_fields_without_bbo() {
        let text = r#"{"code":"00000","requestTime":1000,"data":[{"symbol":"BTCUSDT","lastPr":"10","baseVolume":"2","quoteVolume":"20","bidPr":"9","bidSz":"1","askPr":"11","askSz":"1"}]}"#;
        let frames = parse_spot_ticker(text, "BTCUSDT", 1_000_000_000).unwrap();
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
    fn parses_futures_ticker_and_funding_bounds() {
        let frames = parse_ticker(
            r#"{"code":"00000","msg":"success","data":[{"symbol":"BTCUSDT","ts":"1786783728103","lastPrice":"63024.8","ask1Price":"63024.9","bid1Price":"63024.8","bid1Size":"4.8","ask1Size":"5.1","volume24h":"20472.7","turnover24h":"1287125490","indexPrice":"63051.7","markPrice":"63024.8","fundingRate":"0.000076","openInterest":"40434.3"}]}"#,
            Some(r#"{"code":"00000","msg":"success","data":[{"symbol":"BTCUSDT","fundingRate":"0.000071","fundingRateInterval":"8","nextUpdate":"1743062400000","minFundingRate":"-0.003","maxFundingRate":"0.003"}]}"#),
            MarketType::Futures,
            "BTCUSDT",
            1_786_783_728_200_000_000,
        ).unwrap();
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
        assert!(kinds.contains(&TickType::FundingRateLower));
        assert!(kinds.contains(&TickType::QuoteOpenInterest));
    }

    #[test]
    fn parses_and_filters_closed_klines_by_open_time() {
        let minute = 60_000_i64;
        let text = format!(
            r#"{{"code":"00000","msg":"success","data":[
                ["{}","10","11","9","10.5","2","21"],
                ["{}","11","12","10","11.5","3","34.5"],
                ["{}","12","13","11","12.5","4","49"]
            ]}}"#,
            minute * 3,
            minute * 2,
            minute,
        );
        let mut points = filter_closed_range(
            parse_kline_page(&text).unwrap(),
            minute * 2 * NS_PER_MILLISECOND,
            minute * 4 * NS_PER_MILLISECOND,
            minute * 4 * NS_PER_MILLISECOND,
        );
        points.sort_by_key(|point| point.open_time);
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].open_time, minute * 2 * NS_PER_MILLISECOND);
        assert_eq!(points[1].quote_volume, Decimal::from(21));
    }

    #[test]
    fn candle_end_preserves_exclusive_minute_boundary() {
        assert_eq!(candle_end_ms(3 * ONE_MINUTE_NS), 180_000);
        assert_eq!(candle_end_ms(3 * ONE_MINUTE_NS + 1), 240_000);
        assert_eq!(candle_end_ms(3 * ONE_MINUTE_NS - 1), 180_000);
    }

    #[test]
    fn funding_quote_uses_zero_rate_and_mark_candle_open() {
        let target = 1_700_000_000_000_000_000;
        let quote = parse_funding_quote(
            r#"{"code":"00000","data":[{"symbol":"BTCUSDT","fundingRate":"0","fundingTime":"1700000000000"}]}"#,
            r#"{"code":"00000","data":[["1700000000000","101.25","102","100","101","0","0"]]}"#,
            target,
        )
        .unwrap()
        .unwrap();
        assert_eq!(quote.rate, Decimal::ZERO);
        assert_eq!(quote.mark_price, Decimal::new(10125, 2));
        assert_eq!(quote.timestamp_ns, target);
    }

    #[test]
    fn funding_quote_rejects_invalid_mark_and_stale_history() {
        let target = 1_700_000_000_000_000_000;
        assert!(
            parse_funding_quote(
                r#"{"code":"00000","data":[{"fundingRate":"0.1","fundingTime":"1700000000000"}]}"#,
                r#"{"code":"00000","data":[["1700000000000","0"]]}"#,
                target,
            )
            .unwrap()
            .is_none()
        );
        assert!(
            parse_funding_quote(
                r#"{"code":"00000","data":[{"fundingRate":"0.1","fundingTime":"1700600000000"}]}"#,
                r#"{"code":"00000","data":[["1700600000000","101"]]}"#,
                target,
            )
            .unwrap()
            .is_none()
        );
        assert!(
            parse_funding_quote(
                r#"{"code":"00000","data":[]}"#,
                r#"{"code":"00000","data":[]}"#,
                target,
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn bulk_stats_cover_spot_and_futures_tickers() {
        let spot = parse_ticker_stats(
            r#"{"code":"00000","requestTime":1000,"data":[{"symbol":"BTCUSDT","lastPr":"10","baseVolume":"2","quoteVolume":"20"}]}"#,
            MarketType::Spot,
            1_000_000_000,
        )
        .unwrap();
        assert_eq!(spot[0].quote_volume_24h, Some(Decimal::from(20)));
        let futures = parse_ticker_stats(
            r#"{"code":"00000","msg":"success","data":[{"symbol":"BTCUSDT","ts":"1786783728103","lastPrice":"63024.8","volume24h":"20472.7","turnover24h":"1287125490","indexPrice":"63051.7","markPrice":"63024.8","fundingRate":"0.000076","openInterest":"40434.3"}]}"#,
            MarketType::Futures,
            1_786_783_728_200_000_000,
        )
        .unwrap();
        assert_eq!(futures[0].open_interest, Some(Decimal::new(404_343, 1)));
        assert!(futures[0].open_interest_value.is_some());
    }
}
