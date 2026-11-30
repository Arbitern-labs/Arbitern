//! Binance Cross Margin 行情功能的借币利率 REST 响应解析器。
//!
//! 本模块把交易对资产、当前/历史日利率 JSON 转为统一帧或历史费率点，并保留明确字段校验；它
//! 不读取环境凭据、不调度请求，也不负责 Cross Margin 行情或账户生命周期。

use arb_domain::{MarketFrame, MarketFrameError, MarketType, TickType, Venue, market_pair_id};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::{collections::HashMap, str::FromStr};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SymbolAssets {
    pub(crate) base: String,
    pub(crate) quote: String,
}

#[derive(Debug, Deserialize)]
struct ExchangeInfo {
    symbols: Vec<ExchangeSymbol>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExchangeSymbol {
    symbol: String,
    base_asset: String,
    quote_asset: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InterestRate {
    asset: String,
    next_hourly_interest_rate: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InterestRateHistory {
    daily_interest_rate: String,
    timestamp: i64,
}

pub(crate) fn parse_symbol_assets(
    text: &str,
) -> Result<HashMap<String, SymbolAssets>, MarginInterestProtocolError> {
    let info: ExchangeInfo = serde_json::from_str(text)?;
    Ok(info
        .symbols
        .into_iter()
        .map(|item| {
            (
                item.symbol,
                SymbolAssets {
                    base: item.base_asset,
                    quote: item.quote_asset,
                },
            )
        })
        .collect())
}

pub(crate) fn parse_interest_rates(
    text: &str,
) -> Result<HashMap<String, Decimal>, MarginInterestProtocolError> {
    let rates: Vec<InterestRate> = serde_json::from_str(text)?;
    rates
        .into_iter()
        .map(|item| {
            let rate = Decimal::from_str(&item.next_hourly_interest_rate).map_err(|_| {
                MarginInterestProtocolError::InvalidNumber(
                    "nextHourlyInterestRate",
                    item.next_hourly_interest_rate,
                )
            })?;
            Ok((item.asset, rate))
        })
        .collect()
}

pub(crate) fn parse_daily_interest_history(
    text: &str,
) -> Result<Vec<(i64, Decimal)>, MarginInterestProtocolError> {
    let items: Vec<InterestRateHistory> = serde_json::from_str(text)?;
    let mut points = items
        .into_iter()
        .map(|item| {
            let rate = Decimal::from_str(&item.daily_interest_rate).map_err(|_| {
                MarginInterestProtocolError::InvalidNumber(
                    "dailyInterestRate",
                    item.daily_interest_rate,
                )
            })?;
            let time = item.timestamp.checked_mul(1_000_000).ok_or(
                MarginInterestProtocolError::TimestampOutOfRange(item.timestamp),
            )?;
            Ok((time, rate))
        })
        .collect::<Result<Vec<_>, MarginInterestProtocolError>>()?;
    points.sort_by_key(|(time, _)| *time);
    Ok(points)
}

pub(crate) fn interest_ticks(
    symbols: &HashMap<String, SymbolAssets>,
    rates: &HashMap<String, Decimal>,
    received_timestamp_ns: i64,
) -> Result<Vec<MarketFrame>, MarginInterestProtocolError> {
    let mut symbol_names = symbols.keys().collect::<Vec<_>>();
    symbol_names.sort_unstable();
    let mut ticks = Vec::with_capacity(symbol_names.len());
    for symbol in symbol_names {
        let assets = &symbols[symbol];
        let base_rate = rates
            .get(&assets.base)
            .copied()
            .ok_or_else(|| MarginInterestProtocolError::MissingRate(assets.base.clone()))?;
        let quote_rate = rates
            .get(&assets.quote)
            .copied()
            .ok_or_else(|| MarginInterestProtocolError::MissingRate(assets.quote.clone()))?;
        ticks.push(MarketFrame::new(
            market_pair_id(Venue::Binance, MarketType::CrossMargin, symbol),
            None,
            received_timestamp_ns,
            0,
            [
                (TickType::InterestBaseRateNext, base_rate),
                (TickType::InterestQuoteRateNext, quote_rate),
            ],
        )?);
    }
    Ok(ticks)
}

#[derive(Debug, Error)]
pub(crate) enum MarginInterestProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Frame(#[from] MarketFrameError),
    #[error("invalid number in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("next hourly interest response omitted asset {0}")]
    MissingRate(String),
    #[error("millisecond timestamp cannot be represented as nanoseconds: {0}")]
    TimestampOutOfRange(i64),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_base_and_quote_interest_to_pair_ticks() {
        let symbols = parse_symbol_assets(
            r#"{"symbols":[{"symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT"}]}"#,
        )
        .unwrap();
        let rates = parse_interest_rates(
            r#"[{"asset":"BTC","nextHourlyInterestRate":"0.00000571"},{"asset":"USDT","nextHourlyInterestRate":"0.00000400"}]"#,
        )
        .unwrap();
        let ticks = interest_ticks(&symbols, &rates, 1_700_000_000_000_000_123).unwrap();

        assert_eq!(ticks.len(), 1);
        assert_eq!(
            ticks[0].pair_id,
            market_pair_id(Venue::Binance, MarketType::CrossMargin, "BTCUSDT")
        );
        assert_eq!(ticks[0].values()[0].kind, TickType::InterestBaseRateNext);
        assert_eq!(ticks[0].values()[0].value(), Decimal::new(571, 8));
        assert_eq!(ticks[0].time_ns, 1_700_000_000_000_000_123);
        assert_eq!(ticks[0].values()[1].kind, TickType::InterestQuoteRateNext);
    }

    #[test]
    fn rejects_missing_asset_rate() {
        let symbols = HashMap::from([(
            "BTCUSDT".into(),
            SymbolAssets {
                base: "BTC".into(),
                quote: "USDT".into(),
            },
        )]);
        let rates = HashMap::from([("BTC".into(), Decimal::ZERO)]);

        assert!(matches!(
            interest_ticks(&symbols, &rates, 1),
            Err(MarginInterestProtocolError::MissingRate(asset)) if asset == "USDT"
        ));
    }

    #[test]
    fn parses_daily_interest_history_in_nanoseconds() {
        let points = parse_daily_interest_history(
            r#"[{"asset":"BTC","dailyInterestRate":"0.0024","timestamp":1700000000000,"vipLevel":0}]"#,
        )
        .unwrap();
        assert_eq!(points[0].0, 1_700_000_000_000_000_000);
        assert_eq!(points[0].1, Decimal::new(24, 4));
    }
}
