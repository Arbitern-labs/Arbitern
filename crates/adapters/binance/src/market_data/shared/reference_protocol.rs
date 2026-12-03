//! Binance 行情功能共用的公共参考数据协议解析器。
//!
//! 本模块把 exchange-info、K 线和历史费率 JSON 转换为统一 `InstrumentMetadata`、`KlineSeries`
//! 与 `HistoricalRateSeries`，并提供闭合 1m K 线历史的有界分页请求；它不负责 `MarketStore` 写入或实时 BBO 帧。

use arb_domain::{
    HistoricalRatePoint, HistoricalRateSeries, HistoricalRateType, InstrumentKind,
    InstrumentMetadata, InstrumentTradingStatus, KlinePoint, KlineSeries, MarketType,
    RateSemantics, ReferenceData, RiskLimitSource, Subscription, Venue,
    data_anomaly::{DataParseError, validate_instrument},
    market_pair,
};
use reqwest::Client;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use std::{
    str::FromStr,
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;

const NANOSECONDS_PER_HOUR: i64 = 3_600_000_000_000;
const NANOSECONDS_PER_MINUTE: i64 = 60_000_000_000;
const NANOSECONDS_PER_DAY: i64 = 86_400_000_000_000;
const MILLISECONDS_PER_NANOSECOND: i64 = 1_000_000;
const KLINES_PER_REQUEST: usize = 1_000;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExchangeInfo {
    // Spot exchangeInfo omits serverTime. Use receipt time for that product.
    server_time: Option<i64>,
    symbols: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExchangeSymbol {
    symbol: String,
    status: String,
    base_asset: String,
    quote_asset: String,
    // Cash products have no derivative margin asset or contract type.
    margin_asset: Option<String>,
    contract_type: Option<String>,
    // Only the cross-margin projection consumes this capability.
    is_margin_trading_allowed: Option<bool>,
    filters: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FundingRateItem {
    symbol: String,
    funding_rate: String,
    funding_time: i64,
}

pub(crate) fn parse_exchange_info(
    text: &str,
    market_type: MarketType,
    received_timestamp_ns: i64,
    source: &str,
    instrument: &str,
) -> Result<Vec<ReferenceData>, ReferenceProtocolError> {
    parse_exchange_info_rows(text, market_type, received_timestamp_ns, source, |symbol| {
        symbol == instrument
    })?
    .into_iter()
    .map(|(_, result)| result)
    .collect()
}

pub(crate) type InstrumentRows = Vec<(String, Result<ReferenceData, ReferenceProtocolError>)>;

pub(crate) fn parse_exchange_info_rows(
    text: &str,
    market_type: MarketType,
    received_timestamp_ns: i64,
    source: &str,
    wanted: impl Fn(&str) -> bool,
) -> Result<InstrumentRows, ReferenceProtocolError> {
    let info: ExchangeInfo = serde_json::from_str(text)?;
    let exchange_time_ns = info
        .server_time
        .filter(|value| *value > 0)
        .map(milliseconds_to_nanoseconds)
        .transpose()?
        .unwrap_or(received_timestamp_ns);
    let timeliness = received_timestamp_ns.saturating_sub(exchange_time_ns);

    Ok(info
        .symbols
        .into_iter()
        .filter_map(|row| {
            let symbol = row.get("symbol").and_then(Value::as_str)?.to_owned();
            if !wanted(&symbol) {
                return None;
            }
            if market_type == MarketType::CrossMargin
                && row["isMarginTradingAllowed"].as_bool() == Some(false)
            {
                return None;
            }
            let result = (|| {
                let item = parse_exchange_symbol(row, market_type)?;
                let filters = filters(&item.filters)?;
                let instrument_kind = match market_type {
                    MarketType::Spot => InstrumentKind::Spot,
                    MarketType::CrossMargin => InstrumentKind::Margin,
                    MarketType::UsdmFutures => {
                        if item.contract_type.as_deref() == Some("PERPETUAL") {
                            InstrumentKind::Perpetual
                        } else {
                            InstrumentKind::Delivery
                        }
                    }
                    MarketType::Stock => InstrumentKind::Equity,
                    MarketType::CoinmFutures
                    | MarketType::CrossExFutures
                    | MarketType::CrossExSpot
                    | MarketType::Futures
                    | MarketType::Swap
                    | MarketType::Options => {
                        return Err(ReferenceProtocolError::UnsupportedMarketType);
                    }
                };
                let risk_limit_source = if market_type == MarketType::UsdmFutures {
                    RiskLimitSource::ExchangeFiltersFallback
                } else {
                    RiskLimitSource::NotApplicable
                };
                let metadata = InstrumentMetadata {
                    pair: market_pair(Venue::Binance, market_type, &item.symbol),
                    venue: Venue::Binance,
                    market_type,
                    instrument: item.symbol,
                    base_asset: item.base_asset,
                    quote_asset: item.quote_asset,
                    settle_asset: item.margin_asset,
                    instrument_kind,
                    contract_multiplier: None,
                    contract_multiplier_asset: None,
                    price_tick: filters.price_tick,
                    quantity_step: filters.quantity_step,
                    min_quantity: filters.min_quantity,
                    max_market_quantity: filters.max_market_quantity,
                    min_notional: filters.min_notional,
                    // Only TRADING accepts orders; SETTLING, PENDING_TRADING, BREAK, CLOSE, ... do not.
                    trading_status: if item.status == "TRADING" {
                        InstrumentTradingStatus::Trading
                    } else {
                        InstrumentTradingStatus::Halted
                    },
                    status: item.status,
                    risk_limit_source,
                    maintenance_margin_tiers: None,
                    time: exchange_time_ns,
                    timeliness,
                    source: source.to_owned(),
                };
                validate_instrument(&metadata)?;
                Ok(ReferenceData::Instrument(Box::new(metadata)))
            })();
            Some((symbol, result))
        })
        .collect())
}

fn parse_exchange_symbol(row: Value, market: MarketType) -> Result<ExchangeSymbol, DataParseError> {
    for field in ["symbol", "status", "baseAsset", "quoteAsset"] {
        match row.get(field) {
            None | Some(Value::Null) => return Err(DataParseError::missing(field)),
            Some(Value::String(raw)) if !raw.is_empty() => {}
            _ => return Err(DataParseError::unparseable(field)),
        }
    }
    if row.get("filters").is_none() {
        return Err(DataParseError::missing("filters"));
    }
    let item: ExchangeSymbol =
        serde_json::from_value(row).map_err(|_| DataParseError::unparseable("instrument"))?;
    if market == MarketType::CrossMargin && item.is_margin_trading_allowed.is_none() {
        return Err(DataParseError::missing("isMarginTradingAllowed"));
    }
    if market == MarketType::UsdmFutures && item.contract_type.as_ref().is_none_or(String::is_empty)
    {
        return Err(DataParseError::missing("contractType"));
    }
    Ok(item)
}

#[derive(Clone, Copy)]
pub(crate) struct KlineContext<'a> {
    pub(crate) market_type: MarketType,
    pub(crate) symbol: &'a str,
    pub(crate) interval: &'a str,
    pub(crate) interval_ns: i64,
    pub(crate) received_timestamp_ns: i64,
    pub(crate) source: &'a str,
}

pub(crate) fn parse_kline_points(
    text: &str,
    received_timestamp_ns: i64,
) -> Result<Vec<KlinePoint>, ReferenceProtocolError> {
    let rows: Vec<Vec<Value>> = serde_json::from_str(text)?;
    let mut points = Vec::new();
    for row in rows {
        if row.len() < 9 {
            return Err(ReferenceProtocolError::InvalidKline(row.len()));
        }
        let open_time = milliseconds_to_nanoseconds(value_i64(&row[0], "open time")?)?;
        let close_time = milliseconds_to_nanoseconds(value_i64(&row[6], "close time")?)?;
        if close_time > received_timestamp_ns {
            continue;
        }
        points.push(KlinePoint {
            open_time,
            close_time,
            open: value_decimal(&row[1], "open")?,
            high: value_decimal(&row[2], "high")?,
            low: value_decimal(&row[3], "low")?,
            close: value_decimal(&row[4], "close")?,
            base_volume: value_decimal(&row[5], "volume")?,
            quote_volume: value_decimal(&row[7], "quote volume")?,
            trade_count: value_u64(&row[8]),
        });
    }
    Ok(points)
}

pub(crate) fn parse_klines(
    text: &str,
    context: KlineContext<'_>,
) -> Result<ReferenceData, ReferenceProtocolError> {
    let KlineContext {
        market_type,
        symbol,
        interval,
        interval_ns,
        received_timestamp_ns,
        source,
    } = context;
    let points = parse_kline_points(text, received_timestamp_ns)?;
    let time = points
        .last()
        .map_or(received_timestamp_ns, |point| point.close_time);
    Ok(ReferenceData::KlineSeries(KlineSeries {
        pair: market_pair(Venue::Binance, market_type, symbol),
        interval: interval.to_owned(),
        interval_ns,
        points,
        time,
        timeliness: received_timestamp_ns.saturating_sub(time),
        source: source.to_owned(),
    }))
}

/// Fetches Binance's closed one-minute trade candles over an arbitrary open-time range.
pub(crate) async fn fetch_minute_candles(
    client: &Client,
    base_url: &str,
    path: &str,
    subscription: &Subscription,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, ReferenceProtocolError> {
    if subscription.venue != Venue::Binance
        || subscription.instrument.is_empty()
        || !matches!(
            subscription.market_type,
            MarketType::Spot | MarketType::CrossMargin | MarketType::UsdmFutures
        )
    {
        return Err(ReferenceProtocolError::InvalidCandleSubscription);
    }
    if from_ns >= to_ns {
        return Ok(Vec::new());
    }
    if from_ns < 0 || to_ns <= 0 {
        return Err(ReferenceProtocolError::InvalidCandleRange { from_ns, to_ns });
    }

    let mut points = Vec::new();
    let mut chunk_from = from_ns;
    while chunk_from < to_ns {
        let chunk_to = chunk_from
            .checked_add(NANOSECONDS_PER_DAY)
            .unwrap_or(to_ns)
            .min(to_ns);
        let mut page_from = chunk_from;

        loop {
            let start_ms = page_from / MILLISECONDS_PER_NANOSECOND;
            let end_ms = (chunk_to - 1) / MILLISECONDS_PER_NANOSECOND;
            if start_ms > end_ms {
                break;
            }
            let start_ms = start_ms.to_string();
            let end_ms = end_ms.to_string();
            let limit = KLINES_PER_REQUEST.to_string();
            let query = [
                ("symbol", subscription.instrument.as_str()),
                ("interval", "1m"),
                ("startTime", start_ms.as_str()),
                ("endTime", end_ms.as_str()),
                ("limit", limit.as_str()),
            ];
            let response = client
                .get(format!("{base_url}{path}"))
                .query(&query)
                .send()
                .await?
                .error_for_status()?;
            let body = response.text().await?;
            let received = unix_timestamp_ns()?;
            let mut page = parse_kline_points(&body, received)?;
            if page.is_empty() {
                break;
            }
            page.sort_by_key(|point| point.open_time);
            points.extend(
                page.iter()
                    .filter(|point| point.open_time >= chunk_from && point.open_time < chunk_to)
                    .cloned(),
            );

            let newest_open = page
                .last()
                .map(|point| point.open_time)
                .ok_or(ReferenceProtocolError::CandlePaginationStalled)?;
            if newest_open >= chunk_to {
                break;
            }
            let next_page_from = newest_open
                .checked_add(NANOSECONDS_PER_MINUTE)
                .ok_or(ReferenceProtocolError::CandlePaginationStalled)?;
            if next_page_from <= page_from {
                return Err(ReferenceProtocolError::CandlePaginationStalled);
            }
            page_from = next_page_from;
        }
        chunk_from = chunk_to;
    }

    points.sort_by_key(|point| point.open_time);
    points.dedup_by_key(|point| point.open_time);
    Ok(points)
}

fn unix_timestamp_ns() -> Result<i64, ReferenceProtocolError> {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| ReferenceProtocolError::Clock(error.to_string()))?
        .as_nanos();
    i64::try_from(nanoseconds)
        .map_err(|_| ReferenceProtocolError::Clock("timestamp does not fit i64".into()))
}

pub(crate) fn parse_funding_rate_history(
    text: &str,
    market_type: MarketType,
    symbol: &str,
    received_timestamp_ns: i64,
    source: &str,
) -> Result<ReferenceData, ReferenceProtocolError> {
    let items: Vec<FundingRateItem> = serde_json::from_str(text)?;
    let mut points = items
        .into_iter()
        .filter(|item| item.symbol == symbol)
        .map(|item| {
            Ok(HistoricalRatePoint {
                time: milliseconds_to_nanoseconds(item.funding_time)?,
                value: parse_decimal("fundingRate", &item.funding_rate)?,
            })
        })
        .collect::<Result<Vec<_>, ReferenceProtocolError>>()?;
    points.sort_by_key(|point| point.time);
    let period_ns = points
        .windows(2)
        .last()
        .map(|items| items[1].time.saturating_sub(items[0].time));
    let time = points
        .last()
        .map_or(received_timestamp_ns, |point| point.time);
    Ok(ReferenceData::HistoricalRateSeries(HistoricalRateSeries {
        pair: market_pair(Venue::Binance, market_type, symbol),
        r#type: HistoricalRateType::Funding,
        semantics: RateSemantics::PositiveLongPaysShort,
        period_ns,
        points,
        time,
        timeliness: received_timestamp_ns.saturating_sub(time),
        source: source.to_owned(),
    }))
}

pub(crate) fn hourly_borrow_rate_series(
    pair: String,
    rate_type: HistoricalRateType,
    daily_points: Vec<(i64, Decimal)>,
    received_timestamp_ns: i64,
    source: &str,
) -> ReferenceData {
    let points = daily_points
        .into_iter()
        .map(|(time, daily_rate)| HistoricalRatePoint {
            time,
            value: daily_rate / Decimal::from(24),
        })
        .collect::<Vec<_>>();
    let time = points
        .last()
        .map_or(received_timestamp_ns, |point| point.time);
    ReferenceData::HistoricalRateSeries(HistoricalRateSeries {
        pair,
        r#type: rate_type,
        semantics: RateSemantics::PositiveBorrowerPays,
        period_ns: Some(NANOSECONDS_PER_HOUR),
        points,
        time,
        timeliness: received_timestamp_ns.saturating_sub(time),
        source: source.to_owned(),
    })
}

#[derive(Default)]
struct ParsedFilters {
    price_tick: Option<Decimal>,
    quantity_step: Option<Decimal>,
    min_quantity: Option<Decimal>,
    max_market_quantity: Option<Decimal>,
    min_notional: Option<Decimal>,
}

fn filters(items: &[Value]) -> Result<ParsedFilters, ReferenceProtocolError> {
    let mut parsed = ParsedFilters::default();
    for item in items {
        match item.get("filterType").and_then(Value::as_str) {
            Some("PRICE_FILTER") => {
                parsed.price_tick = optional_decimal(item, "tickSize")?;
            }
            Some("LOT_SIZE") => {
                parsed.quantity_step = optional_decimal(item, "stepSize")?;
                parsed.min_quantity = optional_decimal(item, "minQty")?;
            }
            Some("MARKET_LOT_SIZE") => {
                parsed.max_market_quantity = optional_decimal(item, "maxQty")?;
            }
            Some("MIN_NOTIONAL") => {
                parsed.min_notional =
                    optional_decimal(item, "notional")?.or(optional_decimal(item, "minNotional")?);
            }
            Some("NOTIONAL") => {
                parsed.min_notional = optional_decimal(item, "minNotional")?;
            }
            _ => {}
        }
    }
    Ok(parsed)
}

fn optional_decimal(
    value: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, ReferenceProtocolError> {
    value
        .get(field)
        .map(|raw| {
            let text = raw
                .as_str()
                .ok_or_else(|| DataParseError::unparseable(field))?;
            text.parse()
                .map_err(|_| DataParseError::unparseable(field).into())
        })
        .transpose()
}

fn value_decimal(value: &Value, field: &'static str) -> Result<Decimal, ReferenceProtocolError> {
    value
        .as_str()
        .ok_or(ReferenceProtocolError::InvalidField(field))
        .and_then(|value| parse_decimal(field, value))
}

fn value_i64(value: &Value, field: &'static str) -> Result<i64, ReferenceProtocolError> {
    value
        .as_i64()
        .ok_or(ReferenceProtocolError::InvalidField(field))
}

fn value_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn parse_decimal(field: &'static str, value: &str) -> Result<Decimal, ReferenceProtocolError> {
    Decimal::from_str(value)
        .map_err(|_| ReferenceProtocolError::InvalidNumber(field, value.to_owned()))
}

fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, ReferenceProtocolError> {
    value
        .checked_mul(1_000_000)
        .ok_or(ReferenceProtocolError::TimestampOutOfRange(value))
}

#[derive(Debug, Error)]
pub(crate) enum ReferenceProtocolError {
    #[error(transparent)]
    Data(#[from] DataParseError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("reference metadata does not support this market type")]
    UnsupportedMarketType,
    #[error("invalid reference field {0}")]
    InvalidField(&'static str),
    #[error("invalid number in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("millisecond timestamp cannot be represented as nanoseconds: {0}")]
    TimestampOutOfRange(i64),
    #[error("kline row has {0} fields; expected at least 9")]
    InvalidKline(usize),
    #[error("invalid minute candle subscription")]
    InvalidCandleSubscription,
    #[error("invalid minute candle range: [{from_ns}, {to_ns})")]
    InvalidCandleRange { from_ns: i64, to_ns: i64 },
    #[error("minute candle pagination did not advance")]
    CandlePaginationStalled,
    #[error("system clock error: {0}")]
    Clock(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_usdm_metadata_and_marks_risk_filters_as_fallback() {
        let events = parse_exchange_info(
            r#"{"serverTime":1700000000000,"symbols":[{"symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","marginAsset":"USDT","contractType":"PERPETUAL","filters":[{"filterType":"PRICE_FILTER","tickSize":"0.10"},{"filterType":"LOT_SIZE","minQty":"0.001","stepSize":"0.001"},{"filterType":"MARKET_LOT_SIZE","maxQty":"100"},{"filterType":"MIN_NOTIONAL","notional":"5"}]}]}"#,
            MarketType::UsdmFutures,
            1_700_000_000_001_000_000,
            "REST /fapi/v1/exchangeInfo",
            "BTCUSDT",
        )
        .unwrap();
        let ReferenceData::Instrument(item) = &events[0] else {
            panic!("expected metadata");
        };
        assert_eq!(item.instrument_kind, InstrumentKind::Perpetual);
        assert_eq!(item.price_tick, Some(Decimal::new(1, 1)));
        assert_eq!(
            item.risk_limit_source,
            RiskLimitSource::ExchangeFiltersFallback
        );
        assert_eq!(item.timeliness, 1_000_000);
        let serialized = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(serialized["kind"], "instrument");
        assert_eq!(serialized["instrument_kind"], "perpetual");
    }

    #[test]
    fn drops_an_open_kline_and_uses_closed_bar_time() {
        let event = parse_klines(
            r#"[[1699999940000,"1","2","0.5","1.5","10",1699999999999,"15",3],[1700000000000,"1.5","2","1","1.7","2",1700000059999,"3",1]]"#,
            KlineContext {
                market_type: MarketType::Spot,
                symbol: "BTCUSDT",
                interval: "1m",
                interval_ns: 60_000_000_000,
                received_timestamp_ns: 1_700_000_000_001_000_000,
                source: "REST /api/v3/klines",
            },
        )
        .unwrap();
        let ReferenceData::KlineSeries(series) = event else {
            panic!("expected klines");
        };
        assert_eq!(series.points.len(), 1);
        assert_eq!(series.time, 1_699_999_999_999_000_000);
        assert_eq!(series.timeliness, 2_000_000);
    }

    #[test]
    fn closed_kline_range_uses_open_time_and_decimal_values() {
        let points = parse_kline_points(
            r#"[[1700000000000,"1.10","2.20","0.90","2.00","3.5",1700000059999,"7.0",4],[1700000060000,"2","3","1","2.5","4",1700000119999,"10",5]]"#,
            1_700_000_120_000_000_000,
        )
        .unwrap();
        let selected = points
            .into_iter()
            .filter(|point| point.open_time >= 1_700_000_000_000_000_000)
            .filter(|point| point.open_time < 1_700_000_060_000_000_000)
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].open, Decimal::new(110, 2));
        assert_eq!(selected[0].open_time, 1_700_000_000_000_000_000);
    }

    #[test]
    fn converts_daily_borrow_rate_to_positive_hourly_cost() {
        let event = hourly_borrow_rate_series(
            "binance:cross_margin:BTCUSDT".into(),
            HistoricalRateType::BaseBorrow,
            vec![(1, Decimal::new(24, 4))],
            2,
            "REST dailyInterestRate / 24",
        );
        let ReferenceData::HistoricalRateSeries(series) = event else {
            panic!("expected rates");
        };
        assert_eq!(series.points[0].value, Decimal::new(1, 4));
        assert_eq!(series.semantics, RateSemantics::PositiveBorrowerPays);
    }

    #[test]
    fn preserves_negative_borrow_rate_sign_when_hourly_normalizing() {
        let event = hourly_borrow_rate_series(
            "binance:cross_margin:BTCUSDT".into(),
            HistoricalRateType::QuoteBorrow,
            vec![(1, Decimal::new(-24, 4))],
            2,
            "REST dailyInterestRate / 24",
        );
        let ReferenceData::HistoricalRateSeries(series) = event else {
            panic!("expected rates");
        };
        assert_eq!(series.points[0].value, Decimal::new(-1, 4));
        assert_eq!(series.semantics, RateSemantics::PositiveBorrowerPays);
    }

    #[test]
    fn funding_history_is_sorted_and_keeps_source_timing() {
        let event = parse_funding_rate_history(
            r#"[{"symbol":"BTCUSDT","fundingRate":"-0.0002","fundingTime":1700000001000},{"symbol":"BTCUSDT","fundingRate":"0.0001","fundingTime":1700000000000}]"#,
            MarketType::UsdmFutures,
            "BTCUSDT",
            1_700_000_002_000_000_000,
            "REST /fapi/v1/fundingRate",
        )
        .unwrap();
        let ReferenceData::HistoricalRateSeries(series) = event else {
            panic!("expected rates");
        };
        assert_eq!(series.points[0].value, Decimal::new(1, 4));
        assert_eq!(series.points[1].value, Decimal::new(-2, 4));
        assert_eq!(series.time, 1_700_000_001_000_000_000);
        assert_eq!(series.timeliness, 1_000_000_000);
        assert_eq!(series.source, "REST /fapi/v1/fundingRate");
    }
}
