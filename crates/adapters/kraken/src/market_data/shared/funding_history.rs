//! Kraken Futures 已结算资金费率历史的一次性 REST 读取与解析。
//! 输入合约与纳秒时间窗口，输出小时级 `relativeFundingRate`（小数费率，不是 ticker 的绝对 `fundingRate`）；
//! 交易所不提供溢价指数历史，本模块也不用标记价/指数价推算；不发布行情、写 Store 或处理私有账户。

use adapter_polling::SourceError;
use arb_domain::HistoricalRatePoint;
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// The endpoint has no time filter and returns the whole retained history (about a year hourly).
pub(crate) async fn fetch(
    client: &Client,
    instrument: &str,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<HistoricalRatePoint>, SourceError> {
    let text = client
        .get("https://futures.kraken.com/derivatives/api/v4/historicalfundingrates")
        .query(&[("symbol", instrument)])
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    parse(&text, from_ns, to_ns)
}

fn parse(text: &str, from_ns: i64, to_ns: i64) -> Result<Vec<HistoricalRatePoint>, SourceError> {
    let root: Value = serde_json::from_str(text)?;
    if root["result"] != "success" {
        return Err("Kraken funding history request failed".into());
    }
    let mut points = Vec::new();
    for item in root["rates"]
        .as_array()
        .ok_or("Kraken funding history omitted rates")?
    {
        let stamp = item["timestamp"]
            .as_str()
            .ok_or("Kraken funding history omitted timestamp")?;
        let time = i64::try_from(OffsetDateTime::parse(stamp, &Rfc3339)?.unix_timestamp_nanos())?;
        if time < from_ns || time >= to_ns {
            continue;
        }
        let raw = item["relativeFundingRate"].to_string();
        let value = Decimal::from_str(&raw)
            .or_else(|_| Decimal::from_scientific(&raw))
            .map_err(|_| format!("invalid Kraken relativeFundingRate: {raw}"))?;
        points.push(HistoricalRatePoint { time, value });
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_relative_rates_inside_window() {
        // Shape captured from /derivatives/api/v4/historicalfundingrates on 2026-10-19.
        let text = r#"{"result":"success","rates":[{"timestamp":"2025-10-15T08:00:00Z","fundingRate":0.768276293491824937,"relativeFundingRate":0.000006820506944444},{"timestamp":"2025-10-15T09:00:00Z","fundingRate":0.9,"relativeFundingRate":1.1456341666667e-05}]}"#;
        let from = 1_760_515_200_000_000_000; // 2025-10-15T08:00:00Z
        let points = parse(text, from, from + 3_600_000_000_000 * 2).unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].time, from);
        assert_eq!(points[0].value, Decimal::new(6_820_506_944_444, 18));
        assert_eq!(points[1].value, Decimal::new(11_456_341_666_667, 18));
        assert_eq!(
            parse(text, from + 1, from + 3_600_000_000_000)
                .unwrap()
                .len(),
            0
        );
    }
}
