//! Gate Spot/Futures 的一次性分钟成交 K 线 REST 读取和协议转换。
//! 按给定开盘时间窗口分段读取，输出闭合 OHLC 纳秒值；不发布行情、持久化或启动轮询。
//! CrossEx、股票与私有账户协议不属于本模块。

use super::protocol::decimal_value;
use adapter_polling::{SourceError, unix_timestamp_ns};
use arb_domain::KlinePoint;
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;

const MINUTE_NS: i64 = 60_000_000_000;

pub(crate) async fn fetch(
    client: &Client,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
    multiplier: Option<Decimal>,
) -> Result<Vec<KlinePoint>, SourceError> {
    let futures = multiplier.is_some();
    let url = if futures {
        "https://api.gateio.ws/api/v4/futures/usdt/candlesticks"
    } else {
        "https://api.gateio.ws/api/v4/spot/candlesticks"
    };
    let mut cursor = from_ns;
    let mut points = Vec::new();
    let now = unix_timestamp_ns()?;
    while cursor < to_ns {
        // Spot accepts at most 1000 bars and rejects limit combined with from/to.
        let end = cursor.saturating_add(999 * MINUTE_NS).min(to_ns);
        let response = client
            .get(url)
            .query(&[
                (
                    if futures { "contract" } else { "currency_pair" },
                    instrument.to_owned(),
                ),
                ("interval", "1m".into()),
                ("from", (cursor / 1_000_000_000).to_string()),
                ("to", ((end - 1) / 1_000_000_000).to_string()),
            ])
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        points.extend(parse(&response, from_ns, to_ns, now, multiplier)?);
        cursor = end;
    }
    points.sort_by_key(|point| point.open_time);
    points.dedup_by_key(|point| point.open_time);
    Ok(points)
}

fn parse(
    text: &str,
    from: i64,
    to: i64,
    now: i64,
    multiplier: Option<Decimal>,
) -> Result<Vec<KlinePoint>, SourceError> {
    let rows: Vec<Value> = serde_json::from_str(text)?;
    let mut points = Vec::new();
    for row in rows {
        let time = if multiplier.is_some() {
            &row["t"]
        } else {
            &row[0]
        };
        let seconds = time
            .as_i64()
            .or_else(|| time.as_str().and_then(|s| s.parse().ok()))
            .ok_or("invalid Gate candle time")?;
        let open_time = seconds
            .checked_mul(1_000_000_000)
            .ok_or("Gate candle time overflow")?;
        let close_time = open_time
            .checked_add(MINUTE_NS)
            .ok_or("Gate candle time overflow")?;
        if open_time < from || open_time >= to || close_time > now {
            continue;
        }
        let (open, high, low, close, base_volume, quote_volume) =
            if let Some(multiplier) = multiplier {
                (
                    decimal_value("o", &row["o"])?,
                    decimal_value("h", &row["h"])?,
                    decimal_value("l", &row["l"])?,
                    decimal_value("c", &row["c"])?,
                    decimal_value("v", &row["v"])?
                        .checked_mul(multiplier)
                        .ok_or("Gate candle volume overflow")?,
                    if row["sum"].is_null() {
                        Decimal::ZERO
                    } else {
                        decimal_value("sum", &row["sum"])?
                    },
                )
            } else {
                if row[7].as_str() == Some("false") || row[7].as_bool() == Some(false) {
                    continue;
                }
                (
                    decimal_value("open", &row[5])?,
                    decimal_value("high", &row[3])?,
                    decimal_value("low", &row[4])?,
                    decimal_value("close", &row[2])?,
                    decimal_value("base_volume", &row[6])?,
                    decimal_value("quote_volume", &row[1])?,
                )
            };
        points.push(KlinePoint {
            open_time,
            close_time: close_time - 1,
            open,
            high,
            low,
            close,
            base_volume,
            quote_volume,
            trade_count: None,
        });
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_minute_fields_times_and_closed_window() {
        let spot = r#"[["60","20","2.1","2.2","2","2.01","10","true"],["120","20","2.1","2.2","2","2.01","10","false"]]"#;
        let points = parse(spot, MINUTE_NS, 3 * MINUTE_NS, 4 * MINUTE_NS, None).unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].open, Decimal::new(201, 2));
        assert_eq!(points[0].close_time, 2 * MINUTE_NS - 1);
        let futures = r#"[{"t":60,"o":"2.01","h":"2.2","l":"2","c":"2.1","v":10,"sum":"2.1"}]"#;
        let points = parse(
            futures,
            MINUTE_NS,
            2 * MINUTE_NS,
            2 * MINUTE_NS,
            Some(Decimal::new(1, 1)),
        )
        .unwrap();
        assert_eq!(points[0].base_volume, Decimal::ONE);
        assert_eq!(points[0].close, Decimal::new(21, 1));
        assert!(
            parse(futures, 0, MINUTE_NS, 4 * MINUTE_NS, Some(Decimal::ONE))
                .unwrap()
                .is_empty()
        );
    }
}
