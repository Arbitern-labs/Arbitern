//! 将 Hyperliquid 公共 WS 盘口与 REST Info 上下文解析为行情帧、最新 mid/成交价、闭合 1m K 线，
//! 以及小时级 `fundingHistory` 中的已结算费率与溢价样本。
//! 本模块只处理无状态字段映射和单位语义；网络请求、轮询节奏、订阅和 Store 写入由运行时负责。

use adapter_polling::{PollingError, frames, milliseconds_to_nanoseconds, premium_index};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    FundingRateQuote, HistoricalRatePoint, KlinePoint, MarketFrame, MarketType, TickType, Venue,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashSet;
use std::str::FromStr;
use thiserror::Error;

const HOUR_NS: i64 = 3_600_000_000_000;
pub(crate) const MINUTE_NS: i64 = 60_000_000_000;
pub(crate) const MAX_CANDLE_WINDOW_NS: i64 = 86_400_000_000_000;

pub(crate) fn parse_candle_snapshot(
    text: &str,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
    received_timestamp_ns: i64,
) -> Result<Vec<KlinePoint>, HyperliquidProtocolError> {
    let rows = serde_json::from_str::<Value>(text)?
        .as_array()
        .cloned()
        .ok_or(HyperliquidProtocolError::InvalidCandles)?;
    let mut candles = Vec::with_capacity(rows.len());
    for row in rows {
        if row["s"].as_str() != Some(instrument) {
            return Err(HyperliquidProtocolError::UnexpectedCandleInstrument);
        }
        if row["i"].as_str() != Some("1m") {
            return Err(HyperliquidProtocolError::UnexpectedCandleInterval);
        }
        let open_time = candle_timestamp(&row, "t")?;
        let close_time = candle_timestamp(&row, "T")?;
        if open_time % MINUTE_NS != 0 {
            return Err(HyperliquidProtocolError::InvalidCandleTimestamp);
        }
        if open_time < from_ns
            || open_time >= to_ns
            || close_time <= open_time
            || close_time > received_timestamp_ns
            || open_time
                .checked_add(MINUTE_NS)
                .is_none_or(|end_time| end_time > received_timestamp_ns)
        {
            continue;
        }
        candles.push(KlinePoint {
            open_time,
            close_time,
            open: candle_decimal(&row, "o")?,
            high: candle_decimal(&row, "h")?,
            low: candle_decimal(&row, "l")?,
            close: candle_decimal(&row, "c")?,
            base_volume: candle_decimal(&row, "v")?,
            // Hyperliquid's candleSnapshot exposes base volume only.
            quote_volume: Decimal::ZERO,
            trade_count: Some(
                row["n"]
                    .as_u64()
                    .ok_or(HyperliquidProtocolError::MissingField("n"))?,
            ),
        });
    }
    candles.sort_unstable_by_key(|candle| candle.open_time);
    Ok(candles)
}

fn candle_timestamp(row: &Value, field: &'static str) -> Result<i64, HyperliquidProtocolError> {
    row[field]
        .as_i64()
        .and_then(|value| value.checked_mul(1_000_000))
        .ok_or(HyperliquidProtocolError::MissingField(field))
}

fn candle_decimal(row: &Value, field: &'static str) -> Result<Decimal, HyperliquidProtocolError> {
    let raw = row[field]
        .as_str()
        .ok_or(HyperliquidProtocolError::MissingField(field))?;
    parse(field, raw)
}

pub(crate) fn parse_recent_price(
    text: &str,
    instrument: &str,
) -> Result<Decimal, HyperliquidProtocolError> {
    let trades: Value = serde_json::from_str(text)?;
    let latest = trades
        .as_array()
        .ok_or(HyperliquidProtocolError::MissingField("recentTrades"))?
        .iter()
        .filter(|trade| trade["coin"] == instrument && trade["time"].as_u64().is_some())
        .max_by_key(|trade| trade["time"].as_u64())
        .ok_or(HyperliquidProtocolError::MissingField("recent trade"))?;
    let price = decimal(latest, "px")?;
    if price <= Decimal::ZERO {
        return Err(HyperliquidProtocolError::InvalidNumber(
            "px",
            price.to_string(),
        ));
    }
    Ok(price)
}

pub(crate) fn parse_mid_price(
    text: &str,
    instrument: &str,
) -> Result<Decimal, HyperliquidProtocolError> {
    let mids: Value = serde_json::from_str(text)?;
    let mids = mids
        .as_object()
        .ok_or(HyperliquidProtocolError::MissingField("allMids"))?;
    let coin = instrument
        .split_once(':')
        .map_or(instrument, |(_, coin)| coin);
    let raw = mids
        .get(instrument)
        .or_else(|| mids.get(coin))
        .and_then(Value::as_str)
        .ok_or(HyperliquidProtocolError::MissingField("mid"))?;
    let price = parse("mid", raw)?;
    if price <= Decimal::ZERO {
        return Err(HyperliquidProtocolError::InvalidNumber(
            "mid",
            price.to_string(),
        ));
    }
    Ok(price)
}

/// Parses one Hyperliquid funding-history row with the current mark/oracle context.
pub(crate) fn parse_funding_quote(
    funding_text: &str,
    contexts_text: &str,
    instrument: &str,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, HyperliquidProtocolError> {
    let funding: Value = serde_json::from_str(funding_text)?;
    let Some(funding_item) = funding
        .as_array()
        .and_then(|items| items.iter().find(|item| item["coin"] == instrument))
    else {
        return Ok(None);
    };
    let contexts: Value = serde_json::from_str(contexts_text)?;
    let context = contexts.as_array().and_then(|items| {
        let meta = items.first()?;
        let rows = items.get(1)?.as_array()?;
        rows.iter()
            .find(|item| item["coin"] == instrument)
            .or_else(|| {
                meta["universe"]
                    .as_array()?
                    .iter()
                    .position(|item| item["name"] == instrument)
                    .and_then(|index| rows.get(index))
            })
    });
    let Some(context) = context else {
        return Ok(None);
    };
    let mark_price = ["markPx", "oraclePx"]
        .into_iter()
        .find_map(|field| positive_decimal(context, field));
    let Some(mark_price) = mark_price else {
        return Ok(None);
    };
    let funding_rate = funding_item["fundingRate"]
        .as_str()
        .ok_or(HyperliquidProtocolError::MissingField("fundingRate"))?;
    let rate = parse("fundingRate", funding_rate)?;
    let timestamp_ms = funding_item["time"]
        .as_i64()
        .or_else(|| {
            funding_item["time"]
                .as_str()
                .and_then(|raw| raw.parse().ok())
        })
        .ok_or(HyperliquidProtocolError::MissingField("time"))?;
    let quote = FundingRateQuote {
        rate,
        mark_price,
        timestamp_ns: milliseconds_to_nanoseconds(timestamp_ms)?,
    };
    Ok(quote.is_valid_for(target_ns).then_some(quote))
}

/// Parses hourly `fundingHistory` rows: `fundingRate` is the settled rate and `premium` the
/// venue's own premium sample for the same hour.
pub(crate) fn parse_rate_history(
    text: &str,
    instrument: &str,
    field: &'static str,
) -> Result<Vec<HistoricalRatePoint>, HyperliquidProtocolError> {
    let rows: Value = serde_json::from_str(text)?;
    rows.as_array()
        .ok_or(HyperliquidProtocolError::MissingField("fundingHistory"))?
        .iter()
        .filter(|item| item["coin"] == instrument)
        .map(|item| {
            let time = item["time"]
                .as_i64()
                .ok_or(HyperliquidProtocolError::MissingField("time"))?;
            let value = item[field]
                .as_str()
                .ok_or(HyperliquidProtocolError::MissingField(field))?;
            Ok(HistoricalRatePoint {
                time: milliseconds_to_nanoseconds(time)?,
                value: parse(field, value)?,
            })
        })
        .collect()
}

pub(crate) fn parse_contexts_filtered(
    text: &str,
    market_type: MarketType,
    received: i64,
    allowed: &HashSet<String>,
) -> Result<Vec<MarketFrame>, HyperliquidProtocolError> {
    parse_context_rows(text, market_type, received, allowed, |_, _| {})
}

pub(crate) fn parse_context_rows(
    text: &str,
    market_type: MarketType,
    received: i64,
    allowed: &HashSet<String>,
    mut report: impl FnMut(Option<&str>, DataParseError),
) -> Result<Vec<MarketFrame>, HyperliquidProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    let arrays = root
        .as_array()
        .ok_or(HyperliquidProtocolError::InvalidContext)?;
    let meta = arrays
        .first()
        .ok_or(HyperliquidProtocolError::InvalidContext)?;
    let contexts = arrays
        .get(1)
        .and_then(Value::as_array)
        .ok_or(HyperliquidProtocolError::InvalidContext)?;
    let universe = meta["universe"]
        .as_array()
        .ok_or(HyperliquidProtocolError::InvalidContext)?;
    let mut output = Vec::new();
    for (index, pair) in universe.iter().enumerate() {
        if pair["isDelisted"].as_bool() == Some(true) {
            continue;
        }
        let instrument = pair["name"]
            .as_str()
            .ok_or(HyperliquidProtocolError::MissingField("name"))?;
        if !allowed.contains(instrument) {
            continue;
        }
        let context = contexts
            .iter()
            .find(|context| context["coin"].as_str() == Some(instrument))
            .or_else(|| {
                contexts
                    .get(index)
                    .filter(|context| context.get("coin").is_none())
            });
        let Some(context) = context else {
            report(Some(instrument), DataParseError::missing("asset context"));
            continue;
        };
        match context_frames(context, market_type, instrument, received) {
            Ok(frames) => output.extend(frames),
            Err(HyperliquidProtocolError::Data(error)) => {
                report(Some(instrument), error);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(output)
}

pub(crate) fn parse_l2_book(
    text: &str,
    market_type: MarketType,
    received: i64,
) -> Result<Vec<MarketFrame>, HyperliquidProtocolError> {
    let book: Value = serde_json::from_str(text)?;
    let instrument = book["coin"]
        .as_str()
        .ok_or(HyperliquidProtocolError::MissingField("coin"))?;
    let levels = book["levels"]
        .as_array()
        .ok_or(HyperliquidProtocolError::InvalidBook)?;
    let bid = levels
        .first()
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .ok_or(HyperliquidProtocolError::EmptyBook("bid"))?;
    let ask = levels
        .get(1)
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .ok_or(HyperliquidProtocolError::EmptyBook("ask"))?;
    let timestamp = book
        .get("time")
        .ok_or(DataParseError::missing("time"))?
        .as_i64()
        .ok_or(DataParseError::unparseable("time"))?;
    if timestamp <= 0 {
        return Err(DataParseError::implausible("time").into());
    }
    let time = milliseconds_to_nanoseconds(timestamp)?;
    Ok(frames(
        Venue::Hyperliquid,
        market_type,
        instrument,
        None,
        time,
        received,
        &[
            (TickType::AskPrice, decimal(ask, "px")?),
            (TickType::AskSize, decimal(ask, "sz")?),
            (TickType::BidPrice, decimal(bid, "px")?),
            (TickType::BidSize, decimal(bid, "sz")?),
        ],
    )?)
}

pub(crate) fn settlement_frames(
    instruments: &HashSet<String>,
    received: i64,
) -> Result<Vec<MarketFrame>, HyperliquidProtocolError> {
    let next = received
        .checked_div(HOUR_NS)
        .and_then(|value| value.checked_add(1))
        .and_then(|value| value.checked_mul(HOUR_NS))
        .ok_or(HyperliquidProtocolError::TimestampOutOfRange)?;
    let mut output = Vec::new();
    for instrument in instruments {
        output.extend(frames(
            Venue::Hyperliquid,
            MarketType::Futures,
            instrument,
            None,
            received,
            received,
            &[
                (TickType::SettleInterval, Decimal::from(HOUR_NS)),
                (TickType::SettleTimeNext, Decimal::from(next)),
            ],
        )?);
    }
    Ok(output)
}

fn context_frames(
    context: &Value,
    market_type: MarketType,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, HyperliquidProtocolError> {
    let mark = context_decimal(context, "markPx")?;
    let mut values = vec![
        (TickType::MarkPrice, mark),
        (
            TickType::QuoteVolume,
            context_decimal(context, "dayNtlVlm")?,
        ),
    ];
    // Older contexts do not publish base volume.
    if context.get("dayBaseVlm").is_some() {
        values.push((
            TickType::BaseVolume,
            context_decimal(context, "dayBaseVlm")?,
        ));
    }
    if market_type == MarketType::Futures {
        let index = context_decimal(context, "oraclePx")?;
        let oi = context_decimal(context, "openInterest")?;
        let rate = context_decimal(context, "funding")?;
        if index <= Decimal::ZERO {
            return Err(DataParseError::implausible("oraclePx").into());
        }
        let premium = if context.get("premium").is_some_and(|value| !value.is_null()) {
            context_decimal(context, "premium")?
        } else {
            premium_index(mark, index)?
        };
        values.extend([
            (TickType::IndexPrice, index),
            (TickType::PremiumIndex, premium),
            (TickType::FundingRateNext, rate),
            (TickType::BaseOpenInterest, oi),
            (
                TickType::QuoteOpenInterest,
                oi.checked_mul(mark)
                    .ok_or(DataParseError::implausible("openInterest"))?,
            ),
        ]);
        let funding_rate_limit = Decimal::new(4, 2);
        values.push((TickType::FundingRateUpper, funding_rate_limit));
        values.push((TickType::FundingRateLower, -funding_rate_limit));
    }
    Ok(frames(
        Venue::Hyperliquid,
        market_type,
        instrument,
        None,
        received,
        received,
        &values,
    )?)
}

fn context_decimal(item: &Value, field: &'static str) -> Result<Decimal, DataParseError> {
    let raw = item.get(field).ok_or(DataParseError::missing(field))?;
    raw.as_str()
        .and_then(|value| value.parse().ok())
        .ok_or(DataParseError::unparseable(field))
}

fn decimal(item: &Value, field: &'static str) -> Result<Decimal, HyperliquidProtocolError> {
    let raw = item[field]
        .as_str()
        .ok_or(HyperliquidProtocolError::MissingField(field))?;
    parse(field, raw)
}
fn parse(field: &'static str, raw: &str) -> Result<Decimal, HyperliquidProtocolError> {
    Decimal::from_str(raw).map_err(|_| HyperliquidProtocolError::InvalidNumber(field, raw.into()))
}

fn positive_decimal(item: &Value, field: &'static str) -> Option<Decimal> {
    let raw = item[field].as_str()?;
    Decimal::from_str(raw)
        .ok()
        .filter(|value| *value > Decimal::ZERO)
}

#[derive(Debug, Error)]
pub(crate) enum HyperliquidProtocolError {
    #[error(transparent)]
    Data(#[from] DataParseError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("invalid Hyperliquid context response")]
    InvalidContext,
    #[error("invalid Hyperliquid order book response")]
    InvalidBook,
    #[error("invalid Hyperliquid candle response")]
    InvalidCandles,
    #[error("Hyperliquid candle response returned another instrument")]
    UnexpectedCandleInstrument,
    #[error("Hyperliquid candle response returned another interval")]
    UnexpectedCandleInterval,
    #[error("Hyperliquid candle timestamp is not aligned to one minute")]
    InvalidCandleTimestamp,
    #[error("Hyperliquid response is missing {0}")]
    MissingField(&'static str),
    #[error("Hyperliquid {0} book is empty")]
    EmptyBook(&'static str),
    #[error("invalid Hyperliquid decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("Hyperliquid timestamp is outside nanosecond range")]
    TimestampOutOfRange,
}

impl HyperliquidProtocolError {
    pub(crate) fn book_data_error(&self) -> DataParseError {
        match self {
            Self::Data(error) => *error,
            Self::MissingField(field) | Self::EmptyBook(field) => DataParseError::missing(field),
            Self::InvalidNumber(field, _) => DataParseError::unparseable(field),
            Self::TimestampOutOfRange => DataParseError::implausible("time"),
            _ => DataParseError::unparseable("l2Book"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn book_requires_native_source_time_for_both_products() {
        for market in [MarketType::Spot, MarketType::Futures] {
            for (time, expected) in [
                ("", DataParseError::missing("time")),
                (r#""time":"bad","#, DataParseError::unparseable("time")),
            ] {
                let text = format!(
                    r#"{{"coin":"BTC",{time}"levels":[[{{"px":"1","sz":"1"}}],[{{"px":"2","sz":"1"}}]]}}"#
                );
                let error = parse_l2_book(&text, market, 1).unwrap_err();
                assert_eq!(error.book_data_error(), expected);
            }
        }
    }

    #[test]
    fn missing_funding_drops_only_the_bad_context_row() {
        let mut errors = Vec::new();
        let frames = parse_context_rows(
            r#"[{"universe":[{"name":"A"},{"name":"B"}]},[
                {"markPx":"1","dayNtlVlm":"1","oraclePx":"1","openInterest":"1"},
                {"markPx":"1","dayNtlVlm":"1","oraclePx":"1","openInterest":"1","funding":"0"}
            ]]"#,
            MarketType::Futures,
            1,
            &HashSet::from(["A".to_owned(), "B".to_owned()]),
            |symbol, error| errors.push((symbol.unwrap().to_owned(), error)),
        )
        .unwrap();
        assert_eq!(errors, [("A".into(), DataParseError::missing("funding"))]);
        assert!(!frames.is_empty());
        assert!(frames.iter().all(|frame| frame.pair_id
            == arb_domain::market_pair_id(Venue::Hyperliquid, MarketType::Futures, "B")));
    }

    #[test]
    fn parses_hourly_funding_history_rate_and_premium() {
        // Shape captured from Info `fundingHistory` on 2026-10-19.
        let text = r#"[{"coin":"BTC","fundingRate":"0.0000108771","premium":"-0.0004129828","time":1792386000034},{"coin":"ETH","fundingRate":"0.1","premium":"0","time":1792386000034}]"#;
        let funding = parse_rate_history(text, "BTC", "fundingRate").unwrap();
        assert_eq!(funding.len(), 1);
        assert_eq!(funding[0].time, 1_792_386_000_034_000_000);
        assert_eq!(funding[0].value, Decimal::new(108_771, 10));
        let premium = parse_rate_history(text, "BTC", "premium").unwrap();
        assert_eq!(premium[0].value, Decimal::new(-4_129_828, 10));
    }

    #[test]
    fn parses_only_closed_exact_one_minute_candles_in_range() {
        let from = 1_700_000_040_000_000_000;
        let to = from + 3 * MINUTE_NS;
        let text = r#"[
            {"T":1700000099999,"c":"101.5","h":"102","i":"1m","l":"99","n":7,"o":"100","s":"BTC","t":1700000040000,"v":"12.5"},
            {"T":1700000159999,"c":"103","h":"104","i":"1m","l":"101","n":8,"o":"101.5","s":"BTC","t":1700000100000,"v":"3"},
            {"T":1700000219999,"c":"104","h":"105","i":"1m","l":"102","n":9,"o":"103","s":"BTC","t":1700000160000,"v":"4"}
        ]"#;
        let candles =
            parse_candle_snapshot(text, "BTC", from, to, from + 2 * MINUTE_NS + 30_000_000_000)
                .unwrap();
        assert_eq!(candles.len(), 2);
        assert_eq!(candles[0].open_time, from);
        assert_eq!(candles[0].base_volume, Decimal::new(125, 1));
        assert_eq!(candles[0].quote_volume, Decimal::ZERO);
        assert_eq!(candles[1].trade_count, Some(8));
        assert!(parse_candle_snapshot(text, "ETH", from, to, i64::MAX).is_err());
    }

    #[test]
    fn rest_recent_price_selects_latest_exact_coin_and_rejects_missing_prices() {
        let text = r#"[{"coin":"xyz:TEST","time":2,"px":"39.0486"},{"coin":"xyz:TEST","time":1,"px":"38"},{"coin":"OTHER","time":3,"px":"999"}]"#;
        assert_eq!(
            parse_recent_price(text, "xyz:TEST").unwrap(),
            Decimal::new(390_486, 4)
        );
        assert!(parse_recent_price(text, "MISSING").is_err());
        assert!(parse_recent_price("[]", "xyz:TEST").is_err());
        assert!(parse_recent_price(r#"[{"coin":"@1","time":1,"px":"0"}]"#, "@1").is_err());
    }

    #[test]
    fn all_mids_selects_default_and_named_dex_instruments() {
        assert_eq!(
            parse_mid_price(r#"{"BTC":"100","ETH":"200"}"#, "BTC").unwrap(),
            Decimal::from(100)
        );
        assert_eq!(
            parse_mid_price(r#"{"TEST":"100"}"#, "xyz:TEST").unwrap(),
            Decimal::from(100)
        );
        assert!(parse_mid_price(r#"{"BTC":"0"}"#, "BTC").is_err());
    }

    #[test]
    fn funding_quote_uses_zero_rate_and_mark_price() {
        let target = 1_700_000_000_000_000_000;
        let quote = parse_funding_quote(
            r#"[{"coin":"BTC","fundingRate":"0","premium":"0","time":1700000000000}]"#,
            r#"[{"universe":[{"name":"BTC"}]},[{"markPx":"101.25","oraclePx":"101","funding":"0"}]]"#,
            "BTC",
            target,
        )
        .unwrap()
        .unwrap();
        assert_eq!(quote.rate, Decimal::ZERO);
        assert_eq!(quote.mark_price, Decimal::new(10125, 2));
        assert_eq!(quote.timestamp_ns, target);
    }

    #[test]
    fn funding_quote_falls_back_to_oracle_and_rejects_stale_or_missing_data() {
        let target = 1_700_000_000_000_000_000;
        let funding = r#"[{"coin":"BTC","fundingRate":"0.1","premium":"0","time":1700000000000}]"#;
        assert_eq!(
            parse_funding_quote(
                funding,
                r#"[{"universe":[{"name":"BTC"}]},[{"coin":"BTC","markPx":"0","oraclePx":"101"}]]"#,
                "BTC",
                target,
            )
            .unwrap()
            .unwrap()
            .mark_price,
            Decimal::from(101)
        );
        assert!(parse_funding_quote(
            r#"[{"coin":"BTC","fundingRate":"0.1","time":1700600000000}]"#,
            r#"[{"universe":[{"name":"BTC"}]},[{"coin":"BTC","markPx":"101","oraclePx":"100"}]]"#,
            "BTC",
            target,
        )
        .unwrap()
        .is_none());
        assert!(
            parse_funding_quote("[]", "[]", "BTC", target)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn parses_perpetual_context_and_book_without_recent_trades() {
        let allowed = HashSet::from(["BTC".to_owned()]);
        let mut result = parse_contexts_filtered(
            r#"[{"universe":[{"name":"BTC"}]},[{"funding":"0.0002","openInterest":"0.0854","dayNtlVlm":"462.9","premium":"0.0031","oraclePx":"25372","markPx":"25451","dayBaseVlm":"0.0183"}]]"#,
            MarketType::Futures,
            1_754_450_975_000_000_000,
            &allowed,
        ).unwrap();
        assert!(
            result
                .iter()
                .flat_map(MarketFrame::values)
                .all(|value| !matches!(
                    value.kind,
                    TickType::BidPrice | TickType::BidSize | TickType::AskPrice | TickType::AskSize
                ))
        );
        result.extend(parse_l2_book(
            r#"{"coin":"BTC","time":1754450974231,"levels":[[{"px":"25370","sz":"7.6"}],[{"px":"25371","sz":"0.1"}]]}"#,
            MarketType::Futures,
            1_754_450_975_000_000_000,
        ).unwrap());
        let k = result
            .iter()
            .flat_map(MarketFrame::values)
            .map(|v| v.kind)
            .collect::<Vec<_>>();
        assert!(!k.contains(&TickType::LastPrice));
        assert!(k.contains(&TickType::AskPrice));
        assert!(k.contains(&TickType::AskSize));
        assert!(k.contains(&TickType::BidPrice));
        assert!(k.contains(&TickType::BidSize));
        assert!(k.contains(&TickType::PremiumIndex));
        assert!(k.contains(&TickType::QuoteOpenInterest));
        assert!(k.contains(&TickType::FundingRateUpper));
        assert!(k.contains(&TickType::FundingRateLower));
        let values = result
            .iter()
            .flat_map(MarketFrame::values)
            .map(|value| (value.kind, value.value()))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(values[&TickType::FundingRateUpper], Decimal::new(4, 2));
        assert_eq!(values[&TickType::FundingRateLower], Decimal::new(-4, 2));
        assert_eq!(values[&TickType::AskSize], Decimal::new(1, 1));
        assert_eq!(values[&TickType::BidSize], Decimal::new(76, 1));
    }

    #[test]
    fn resolves_sparse_spot_context_by_coin_instead_of_array_position() {
        let result = parse_contexts_filtered(
            r#"[{"universe":[{"name":"@107"}]},[{"coin":"@105","markPx":"1","dayBaseVlm":"1","dayNtlVlm":"2"},{"coin":"@107","markPx":"1","dayBaseVlm":"3","dayNtlVlm":"4"}]]"#,
            MarketType::Spot,
            1,
            &HashSet::from(["@107".to_owned()]),
        )
        .unwrap();
        let values = result
            .iter()
            .flat_map(MarketFrame::values)
            .map(|value| (value.kind, value.value()))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(values[&TickType::BaseVolume], Decimal::from(3));
        assert_eq!(values[&TickType::QuoteVolume], Decimal::from(4));
    }
}
