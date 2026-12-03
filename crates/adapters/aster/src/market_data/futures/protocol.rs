//! 解析 Aster Futures 标记价格流的资金费预估与下次结算时间，订阅和队列由公共会话管理。

use crate::market_data::shared::session::AsterMarketError;
use adapter_polling::milliseconds_to_nanoseconds;
use arb_domain::{
    MarketFrame, MarketType, TickType, Venue, data_anomaly::DataParseError, market_pair_id,
};
use rust_decimal::Decimal;
use serde_json::Value;

pub(in crate::market_data) const FUNDING_STREAM_SUFFIX: &str = "@markPrice";

pub(in crate::market_data) fn parse_funding_update(
    data: &Value,
    received_ns: i64,
) -> Result<MarketFrame, AsterMarketError> {
    let symbol = data["s"].as_str();
    let anomaly = |error| AsterMarketError::DataAnomaly {
        symbol: symbol.map(str::to_owned),
        error,
    };
    let field = |name| {
        data.get(name)
            .ok_or_else(|| anomaly(DataParseError::missing(name)))
    };
    let millis = |name| {
        let value = field(name)?
            .as_i64()
            .ok_or_else(|| anomaly(DataParseError::unparseable(name)))?;
        milliseconds_to_nanoseconds(value)
            .ok()
            .filter(|ns| *ns > 0)
            .ok_or_else(|| anomaly(DataParseError::implausible(name)))
    };
    let symbol = field("s")?
        .as_str()
        .ok_or_else(|| anomaly(DataParseError::unparseable("s")))?;
    let time_ns = millis("E")?;
    let settle_ns = millis("T")?;
    let rate = field("r")?
        .as_str()
        .and_then(|raw| raw.parse::<Decimal>().ok())
        .ok_or_else(|| anomaly(DataParseError::unparseable("r")))?;
    Ok(MarketFrame::new(
        market_pair_id(Venue::Aster, MarketType::Futures, symbol),
        None,
        time_ns,
        received_ns.saturating_sub(time_ns),
        [
            (TickType::FundingRateNext, rate),
            (TickType::SettleTimeNext, Decimal::from(settle_ns)),
        ],
    )?)
}
