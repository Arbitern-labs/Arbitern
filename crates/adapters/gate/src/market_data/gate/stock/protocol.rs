//! 解析 Gate Stock 公共盘口推送为原子 BBO，使用对应品种的参考数据补全数量。
use crate::market_data::shared::protocol::{GateProtocolError, decimal_value, integer};
use adapter_polling::{SourceError, milliseconds_to_nanoseconds, public_ws::bbo_frame};
use arb_domain::{MarketFrame, MarketType, Venue};
use rust_decimal::Decimal;
use serde_json::Value;

pub(super) fn parse_stock_orderbooks_ws(
    text: &str,
    received: i64,
    max_order_volume: impl FnOnce(&str) -> Option<Decimal>,
) -> Result<Option<(String, MarketFrame)>, SourceError> {
    let root: Value = serde_json::from_str(text)?;
    if root["channel"] != "stock.orderbooks" || root["event"] != "update" {
        return Ok(None);
    }
    let item = &root["result"];
    let instrument = item["symbol"]
        .as_str()
        .ok_or(GateProtocolError::MissingField("symbol"))?;
    let Some(size) = max_order_volume(instrument).filter(|size| *size > Decimal::ZERO) else {
        return Ok(None);
    };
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
    // User-approved Gate Stock exception: max_order_volume is an order ceiling,
    // not displayed liquidity. Depth-based limits cannot protect this leg from
    // partial fills. Those use the normal pending/repair path.
    let frame = bbo_frame(
        Venue::Gate,
        MarketType::Stock,
        instrument,
        None,
        timestamp,
        received,
        [
            decimal_value("bids", bid)?,
            size,
            decimal_value("asks", ask)?,
            size,
        ],
    )?;
    Ok(Some((instrument.to_owned(), frame)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::TickType;

    const BOOK: &str = r#"{"time":1796296377734,"channel":"stock.orderbooks","event":"update","result":{"symbol":"AAPL","bids":["348.35"],"asks":["348.49"]}}"#;
    const RECEIVED: i64 = 1_796_296_377_900_000_000;

    #[test]
    fn stock_prices_and_assumed_sizes_share_one_frame() {
        let size = Decimal::new(162_125, 2);
        let (instrument, frame) =
            parse_stock_orderbooks_ws(BOOK, RECEIVED, |symbol| (symbol == "AAPL").then_some(size))
                .unwrap()
                .unwrap();
        assert_eq!(instrument, "AAPL");
        assert_eq!(frame.time_ns, 1_796_296_377_734_000_000);
        assert_eq!(frame.timeliness_ns, 166_000_000);
        assert_eq!(
            frame
                .values()
                .iter()
                .map(|value| (value.kind, value.value()))
                .collect::<Vec<_>>(),
            [
                (TickType::BidPrice, Decimal::new(34835, 2)),
                (TickType::BidSize, size),
                (TickType::AskPrice, Decimal::new(34849, 2)),
                (TickType::AskSize, size),
            ]
        );
    }

    #[test]
    fn stock_prices_without_positive_reference_size_produce_no_frame() {
        for size in [None, Some(Decimal::ZERO)] {
            assert!(
                parse_stock_orderbooks_ws(BOOK, RECEIVED, |_| size)
                    .unwrap()
                    .is_none()
            );
        }
    }
}
