//! Kraken Spot/Futures 公开分钟成交 K 线的无状态解析与 Futures 分页读取。
//! 输入指定窗口和官方 OHLC 响应，输出闭合纳秒 K 线；Spot 的别名和资产类型由产品 Source 处理。
//! 不建立实时订阅、不写 Store 或价差库，也不处理账户和订单。

use super::protocol::number;
use adapter_polling::{SourceError, unix_timestamp_ns};
use arb_domain::KlinePoint;
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;

const MINUTE_NS: i64 = 60_000_000_000;

pub(crate) async fn fetch_futures(
    client: &Client,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<KlinePoint>, SourceError> {
    let mut url = reqwest::Url::parse("https://futures.kraken.com/api/charts/v1/trade/")?;
    url.path_segments_mut()
        .map_err(|()| "invalid Kraken charts URL")?
        .pop_if_empty()
        .push(instrument)
        .push("1m");
    let mut cursor = from_ns / 1_000_000_000;
    let to = (to_ns - 1) / 1_000_000_000;
    let now = unix_timestamp_ns()?;
    let mut points = Vec::new();
    while cursor <= to {
        let root: Value = client
            .get(url.clone())
            .query(&[
                ("from", cursor.to_string()),
                ("to", to.to_string()),
                ("count", "1000".into()),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let rows = root["candles"]
            .as_array()
            .ok_or("Kraken charts omitted candles")?;
        let mut newest = None;
        for row in rows {
            let time = row["time"]
                .as_i64()
                .and_then(|ms| ms.checked_mul(1_000_000))
                .ok_or("invalid Kraken candle time")?;
            newest = Some(newest.map_or(time, |previous: i64| previous.max(time)));
            if let Some(point) = point(
                time,
                [&row["open"], &row["high"], &row["low"], &row["close"]],
                &row["volume"],
                from_ns,
                to_ns,
                now,
            )? {
                points.push(point);
            }
        }
        if root["more_candles"].as_bool() != Some(true) {
            break;
        }
        let next = newest.ok_or("Kraken empty history page has more candles")? / 1_000_000_000 + 60;
        if next <= cursor {
            return Err("Kraken minute history cursor did not advance".into());
        }
        cursor = next;
    }
    points.sort_by_key(|point| point.open_time);
    points.dedup_by_key(|point| point.open_time);
    Ok(points)
}

pub(crate) fn parse_spot(
    root: &Value,
    response_key: &str,
    from: i64,
    to: i64,
    now: i64,
) -> Result<Vec<KlinePoint>, SourceError> {
    if root["error"]
        .as_array()
        .is_none_or(|errors| !errors.is_empty())
    {
        return Err("Kraken OHLC rejected request".into());
    }
    let rows = root["result"][response_key]
        .as_array()
        .ok_or("Kraken OHLC omitted requested pair")?;
    let mut points = Vec::new();
    // Kraken explicitly returns the uncommitted current bar as its last entry, even for old queries.
    for row in rows.iter().take(rows.len().saturating_sub(1)) {
        let time = row[0]
            .as_i64()
            .and_then(|seconds| seconds.checked_mul(1_000_000_000))
            .ok_or("invalid Kraken OHLC time")?;
        if let Some(mut point) = point(
            time,
            [&row[1], &row[2], &row[3], &row[4]],
            &row[6],
            from,
            to,
            now,
        )? {
            point.trade_count = row[7].as_u64();
            points.push(point);
        }
    }
    points.sort_by_key(|point| point.open_time);
    Ok(points)
}

fn point(
    time: i64,
    prices: [&Value; 4],
    volume: &Value,
    from: i64,
    to: i64,
    now: i64,
) -> Result<Option<KlinePoint>, SourceError> {
    let end = time
        .checked_add(MINUTE_NS)
        .ok_or("Kraken candle time overflow")?;
    if time < from || time >= to || end > now {
        return Ok(None);
    }
    Ok(Some(KlinePoint {
        open_time: time,
        close_time: end - 1,
        open: number("open", prices[0])?,
        high: number("high", prices[1])?,
        low: number("low", prices[2])?,
        close: number("close", prices[3])?,
        base_volume: number("volume", volume)?,
        quote_volume: Decimal::ZERO,
        trade_count: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kraken_minute_alias_and_uncommitted_bar() {
        let root: Value = serde_json::from_str(r#"{"error":[],"result":{"XXBTZUSD":[[60,"2.01","2.2","2","2.1","2.05","10",3],[120,"2","2","2","2","2","0",0]],"last":120}}"#).unwrap();
        let points = parse_spot(&root, "XXBTZUSD", 0, 3 * MINUTE_NS, 4 * MINUTE_NS).unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].open_time, MINUTE_NS);
        assert_eq!(points[0].close, Decimal::new(21, 1));
        assert!(parse_spot(&root, "XBTUSD", 0, 3 * MINUTE_NS, 4 * MINUTE_NS).is_err());
        assert!(
            parse_spot(&root, "XXBTZUSD", 0, MINUTE_NS, 4 * MINUTE_NS)
                .unwrap()
                .is_empty()
        );
    }
}
