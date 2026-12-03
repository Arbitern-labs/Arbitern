//! 解析 Gate Stock 公共盘口推送为原子价格帧，连接和订阅由会话管理。
use crate::market_data::shared::protocol::{GateProtocolError, decimal_value, integer};
use adapter_polling::{frames, milliseconds_to_nanoseconds};
use arb_domain::{MarketFrame, MarketType, TickType, Venue};
use serde_json::Value;

pub(super) fn parse_stock_orderbooks_ws(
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
        .map(milliseconds_to_nanoseconds)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gate_stock_websocket_prices_in_one_frame() {
        let (instrument, frames) = parse_stock_orderbooks_ws(
            r#"{"time":1796296377734,"channel":"stock.orderbooks","event":"update","result":{"t":1796296374825,"ut":1796296370193,"symbol":"AAPL","mode":1,"bids":["348.35"],"asks":["348.49"],"exchange":"us"}}"#,
            1_796_296_377_900_000_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(instrument, "AAPL");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].time_ns, 1_796_296_377_734_000_000);
        assert_eq!(frames[0].values()[0].kind, TickType::BidPrice);
        assert_eq!(frames[0].values()[1].kind, TickType::AskPrice);
    }
}
