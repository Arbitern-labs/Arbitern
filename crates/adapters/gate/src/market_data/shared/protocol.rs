//! 解析 Gate 行情 REST/WS JSON，并把价格、数量、成交量、持仓量和资金费字段编码成 `MarketFrame`。
//! REST 只输出非盘口字段，Stock 双边价格由 WS 输出；输入 Gate 原始文本、instrument 和接收时间，输出精确十进制的领域 tick 或协议错误。
//! 本模块不建立网络连接、不管理订阅/重连，也不负责元数据和账户协议。

use adapter_polling::{PollingError, frames, premium_index, seconds_to_nanoseconds};
use arb_domain::{FundingRateQuote, MarketFrame, MarketStats, MarketType, TickType, Venue};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;
use std::str::FromStr;
use thiserror::Error;

/// Parses full `/spot/tickers` or `/futures/usdt/tickers` (+ `/futures/usdt/contracts`) arrays
/// into display-only 24h summaries, reusing the per-instrument parsers; bad rows are skipped.
pub(crate) fn parse_ticker_stats(
    ticker_text: &str,
    contracts_text: Option<&str>,
    market_type: MarketType,
    received: i64,
) -> Result<Vec<MarketStats>, GateProtocolError> {
    let tickers: Value = serde_json::from_str(ticker_text)?;
    let contracts: Option<Value> = contracts_text.map(serde_json::from_str).transpose()?;
    let contracts: HashMap<&str, &Value> = contracts
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item["name"].as_str()?, item)))
        .collect();
    let key = if market_type == MarketType::Spot {
        "currency_pair"
    } else {
        "contract"
    };
    Ok(tickers
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let instrument = item[key].as_str()?;
            let frames = if market_type == MarketType::Spot {
                parse_spot_item(item, instrument, received)
            } else {
                parse_futures_item(
                    item,
                    contracts.get(instrument).copied(),
                    instrument,
                    received,
                )
            }
            .ok()?;
            Some(MarketStats::from_frames(instrument, &frames))
        })
        .collect())
}

pub(crate) fn parse_futures(
    ticker_text: &str,
    contract_text: Option<&str>,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, GateProtocolError> {
    let tickers: Value = serde_json::from_str(ticker_text)?;
    let ticker = tickers
        .as_array()
        .and_then(|items| items.iter().find(|item| item["contract"] == instrument))
        .ok_or_else(|| GateProtocolError::MissingInstrument(instrument.into()))?;
    let contract = contract_text.map(serde_json::from_str).transpose()?;
    parse_futures_item(ticker, contract.as_ref(), instrument, received)
}

fn parse_futures_item(
    ticker: &Value,
    contract: Option<&Value>,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, GateProtocolError> {
    let multiplier = decimal(ticker, "quanto_multiplier").or_else(|ticker_error| {
        contract.map_or(Err(ticker_error), |contract| {
            decimal(contract, "quanto_multiplier")
        })
    })?;
    let mark = decimal(ticker, "mark_price")?;
    let index = decimal(ticker, "index_price")?;
    let base_oi = decimal(ticker, "total_size")?
        .checked_mul(multiplier)
        .ok_or(GateProtocolError::DecimalOverflow)?;
    let quote_oi = base_oi
        .checked_mul(mark)
        .ok_or(GateProtocolError::DecimalOverflow)?;
    let mut values = vec![
        (TickType::LastPrice, decimal(ticker, "last")?),
        (TickType::MarkPrice, mark),
        (TickType::IndexPrice, index),
        (TickType::PremiumIndex, premium_index(mark, index)?),
        (TickType::BaseVolume, decimal(ticker, "volume_24h_base")?),
        (TickType::QuoteVolume, decimal(ticker, "volume_24h_quote")?),
        (TickType::BaseOpenInterest, base_oi),
        (TickType::QuoteOpenInterest, quote_oi),
        (TickType::FundingRateNext, decimal(ticker, "funding_rate")?),
    ];
    if let Some(contract) = contract {
        let limit = decimal(contract, "funding_rate_limit")?;
        let interval_ns = seconds_to_nanoseconds(integer(contract, "funding_interval")?)?;
        let next_ns = seconds_to_nanoseconds(integer(contract, "funding_next_apply")?)?;
        values.extend([
            (TickType::FundingRateUpper, limit),
            (TickType::FundingRateLower, -limit),
            (TickType::SettleInterval, Decimal::from(interval_ns)),
            (TickType::SettleTimeNext, Decimal::from(next_ns)),
        ]);
    }
    Ok(frames(
        Venue::Gate,
        MarketType::Futures,
        instrument,
        None,
        received,
        received,
        &values,
    )?)
}

/// Parses one Gate funding-rate record and its nearby mark-price candle.
pub(crate) fn parse_funding_quote(
    funding_text: &str,
    mark_text: &str,
    target_ns: i64,
) -> Result<Option<FundingRateQuote>, GateProtocolError> {
    let funding: Value = serde_json::from_str(funding_text)?;
    let Some(funding_item) = funding.as_array().and_then(|items| items.first()) else {
        return Ok(None);
    };
    let mark: Value = serde_json::from_str(mark_text)?;
    let Some(mark_item) = mark.as_array().and_then(|items| items.first()) else {
        return Ok(None);
    };
    let quote = FundingRateQuote {
        rate: decimal(funding_item, "r")?,
        mark_price: decimal(mark_item, "o")?,
        timestamp_ns: seconds_to_nanoseconds(integer(funding_item, "t")?)?,
    };
    Ok(quote.is_valid_for(target_ns).then_some(quote))
}

pub(crate) fn parse_spot(
    text: &str,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, GateProtocolError> {
    let items: Value = serde_json::from_str(text)?;
    let item = items
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["currency_pair"] == instrument)
        })
        .ok_or_else(|| GateProtocolError::MissingInstrument(instrument.into()))?;
    parse_spot_item(item, instrument, received)
}

fn parse_spot_item(
    item: &Value,
    instrument: &str,
    received: i64,
) -> Result<Vec<MarketFrame>, GateProtocolError> {
    let values = vec![
        (TickType::LastPrice, decimal(item, "last")?),
        (TickType::BaseVolume, decimal(item, "base_volume")?),
        (TickType::QuoteVolume, decimal(item, "quote_volume")?),
    ];
    Ok(frames(
        Venue::Gate,
        MarketType::Spot,
        instrument,
        None,
        received,
        received,
        &values,
    )?)
}

pub(crate) fn parse_stock_orderbooks_ws(
    text: &str,
    received: i64,
) -> Result<Option<(String, Vec<MarketFrame>)>, GateProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    if root["channel"] != "stock.orderbooks" || root["event"] != "update" {
        return Ok(None);
    }
    let item = &root["result"];
    let instrument = item["symbol"]
        .as_str()
        .ok_or(GateProtocolError::MissingField("symbol"))?;
    let Some(bid) = item["bids"].as_array().and_then(|levels| levels.first()) else {
        return Ok(None);
    };
    let Some(ask) = item["asks"].as_array().and_then(|levels| levels.first()) else {
        return Ok(None);
    };
    let timestamp = integer(&root, "time")
        .ok()
        .map(seconds_to_nanoseconds)
        .transpose()?
        .unwrap_or(received);
    let output = frames(
        Venue::Gate,
        MarketType::Stock,
        instrument,
        None,
        timestamp,
        received,
        &[
            (TickType::BidPrice, decimal_value("bids", bid)?),
            (TickType::AskPrice, decimal_value("asks", ask)?),
        ],
    )?;
    Ok(Some((instrument.to_owned(), output)))
}

pub(crate) fn decimal_value(
    field: &'static str,
    value: &Value,
) -> Result<Decimal, GateProtocolError> {
    if let Some(raw) = value.as_str() {
        return parse(field, raw);
    }
    if let Some(raw) = value.as_number() {
        return parse(field, &raw.to_string());
    }
    Err(GateProtocolError::MissingField(field))
}

fn decimal(item: &Value, field: &'static str) -> Result<Decimal, GateProtocolError> {
    if let Some(raw) = item[field].as_str() {
        return parse(field, raw);
    }
    if let Some(raw) = item[field].as_number() {
        return parse(field, &raw.to_string());
    }
    Err(GateProtocolError::MissingField(field))
}
fn integer(item: &Value, field: &'static str) -> Result<i64, GateProtocolError> {
    item[field]
        .as_i64()
        .or_else(|| item[field].as_str().and_then(|v| v.parse().ok()))
        .ok_or(GateProtocolError::MissingField(field))
}
fn parse(field: &'static str, raw: &str) -> Result<Decimal, GateProtocolError> {
    Decimal::from_str(raw).map_err(|_| GateProtocolError::InvalidNumber(field, raw.into()))
}

#[derive(Debug, Error)]
pub(crate) enum GateProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("Gate response is missing {0}")]
    MissingField(&'static str),
    #[error("Gate response does not contain instrument {0}")]
    MissingInstrument(String),
    #[error("invalid Gate decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("Gate decimal arithmetic overflow")]
    DecimalOverflow,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rest_spot_ticker_keeps_auxiliary_fields_without_bbo() {
        let text = r#"[{"currency_pair":"BTC_USDT","last":"10","base_volume":"2","quote_volume":"20","highest_bid":"9","lowest_ask":"11"}]"#;
        let frames = parse_spot(text, "BTC_USDT", 1_000_000_000).unwrap();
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
    fn parses_gate_futures_units_and_funding_limits() {
        let frames = parse_futures(
            r#"[{"contract":"BTC_USDT","last":"63026.7","volume_24h_base":"21217","volume_24h_quote":"1333685374","funding_rate":"0.000007","index_price":"63050.16","mark_price":"63026.8","total_size":"663406408","highest_bid":"63026.7","highest_size":"65218","lowest_ask":"63026.8","lowest_size":"165611","quanto_multiplier":"0.0001"}]"#,
            Some(r#"{"name":"BTC_USDT","quanto_multiplier":"0.0001","funding_interval":28800,"funding_next_apply":1786809600,"funding_rate_limit":"0.003"}"#),
            "BTC_USDT", 1_786_783_728_000_000_000,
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
        assert!(kinds.contains(&TickType::QuoteOpenInterest));
        assert!(kinds.contains(&TickType::FundingRateUpper));
        let base_open_interest = frames
            .iter()
            .flat_map(MarketFrame::values)
            .find(|value| value.kind == TickType::BaseOpenInterest)
            .unwrap();
        assert_eq!(base_open_interest.value(), Decimal::new(663_406_408, 4));
    }

    #[test]
    fn parses_gate_stock_websocket_prices_in_one_frame() {
        let (_, frames) = parse_stock_orderbooks_ws(
            r#"{"time":1786783728,"channel":"stock.orderbooks","event":"update","result":{"symbol":"NASDAQ_AAPL","bids":["231.24"],"asks":["231.25"]}}"#,
            1_786_783_729_000_000_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].values()[0].kind, TickType::BidPrice);
        assert_eq!(frames[0].values()[1].kind, TickType::AskPrice);
    }

    #[test]
    fn funding_quote_uses_zero_rate_and_mark_candle_open() {
        let target = 1_700_000_000_000_000_000;
        let quote = parse_funding_quote(
            r#"[{"t":1700000000,"r":0}]"#,
            r#"[{"t":1700000000,"o":"101.25","h":"102","l":"100","c":"101","v":"1"}]"#,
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
                r#"[{"t":1700000000,"r":0.1}]"#,
                r#"[{"t":1700000000,"o":"0"}]"#,
                target,
            )
            .unwrap()
            .is_none()
        );
        assert!(
            parse_funding_quote(
                r#"[{"t":1700600000,"r":0.1}]"#,
                r#"[{"t":1700600000,"o":"101"}]"#,
                target,
            )
            .unwrap()
            .is_none()
        );
        assert!(parse_funding_quote("[]", "[]", target).unwrap().is_none());
    }

    #[test]
    fn bulk_stats_reuse_ticker_units() {
        let stats = parse_ticker_stats(
            r#"[{"contract":"BTC_USDT","last":"63026.7","volume_24h_base":"21217","volume_24h_quote":"1333685374","funding_rate":"0.000007","index_price":"63050.16","mark_price":"63026.8","total_size":"663406408"},{"contract":"BAD"}]"#,
            Some(r#"[{"name":"BTC_USDT","quanto_multiplier":"0.0001","funding_interval":28800,"funding_next_apply":1786809600,"funding_rate_limit":"0.003"}]"#),
            MarketType::Futures,
            1_786_783_728_000_000_000,
        )
        .unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].base_volume_24h, Some(Decimal::from(21_217)));
        assert_eq!(stats[0].open_interest, Some(Decimal::new(663_406_408, 4)));
        assert!(stats[0].open_interest_value.is_some());
    }
}
