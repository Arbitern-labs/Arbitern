//! Gate USDT 永续的一次性溢价指数 1m K 线与已结算资金费率历史 REST 读取。
//! 输入合约名与纳秒时间窗口，输出按交易所时间标注的 `HistoricalRatePoint`；不发布行情、写 Store 或启动轮询。
//! 实时预测费率、`CrossEx` 路由（由应用层映射到原生合约）与私有账户不属于本模块。

use super::protocol::decimal_value;
use adapter_polling::{SourceError, unix_timestamp_ns};
use arb_domain::HistoricalRatePoint;
use arb_ports::RateHistoryKind;
use reqwest::Client;
use serde_json::Value;

const MINUTE_NS: i64 = 60_000_000_000;
const SECOND_NS: i64 = 1_000_000_000;
/// `premium_index` returns 100 rows unless `limit` is given; 1000 is the documented maximum.
const PREMIUM_PAGE_MINUTES: i64 = 1_000;

pub(crate) async fn fetch(
    client: &Client,
    contract: &str,
    kind: RateHistoryKind,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<HistoricalRatePoint>, SourceError> {
    if kind == RateHistoryKind::SettledFunding {
        let text = get(
            client,
            "https://api.gateio.ws/api/v4/futures/usdt/funding_rate",
            contract,
            from_ns,
            to_ns,
            None,
        )
        .await?;
        return parse(&text, "r", from_ns, to_ns, i64::MAX);
    }
    let now = unix_timestamp_ns()?;
    let mut points = Vec::new();
    let mut cursor = from_ns;
    while cursor < to_ns {
        let end = cursor
            .saturating_add(PREMIUM_PAGE_MINUTES * MINUTE_NS)
            .min(to_ns);
        let text = get(
            client,
            "https://api.gateio.ws/api/v4/futures/usdt/premium_index",
            contract,
            cursor,
            end,
            Some("1m"),
        )
        .await?;
        // A minute is closed only once its whole interval has elapsed.
        points.extend(parse(
            &text,
            "c",
            cursor,
            end,
            now.saturating_sub(MINUTE_NS),
        )?);
        cursor = end;
    }
    Ok(points)
}

async fn get(
    client: &Client,
    url: &str,
    contract: &str,
    from_ns: i64,
    to_ns: i64,
    interval: Option<&str>,
) -> Result<String, SourceError> {
    let mut query = vec![
        ("contract", contract.to_owned()),
        ("from", (from_ns / SECOND_NS).to_string()),
        ("to", ((to_ns - 1) / SECOND_NS).to_string()),
        ("limit", PREMIUM_PAGE_MINUTES.to_string()),
    ];
    if let Some(interval) = interval {
        query.push(("interval", interval.to_owned()));
    }
    Ok(client
        .get(url)
        .query(&query)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?)
}

/// Parses `[{"t": seconds, <field>: value}]`, keeping times in `[from, to)` and not after `latest`.
fn parse(
    text: &str,
    field: &'static str,
    from: i64,
    to: i64,
    latest: i64,
) -> Result<Vec<HistoricalRatePoint>, SourceError> {
    let rows: Vec<Value> = serde_json::from_str(text)?;
    let mut points = Vec::new();
    for row in rows {
        let time = row["t"]
            .as_i64()
            .and_then(|seconds| seconds.checked_mul(SECOND_NS))
            .ok_or("invalid Gate history time")?;
        if time < from || time >= to || time > latest {
            continue;
        }
        points.push(HistoricalRatePoint {
            time,
            value: decimal_value(field, &row[field])?,
        });
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn gate_premium_and_funding_rows_keep_closed_window() {
        // Shapes captured from the public endpoints on 2026-10-19.
        let premium = r#"[{"l":"-0.0005","o":"-0.0005","c":"-0.00056722","h":"-0.0005","t":60},{"c":"-0.0001","t":120}]"#;
        let points = parse(premium, "c", 0, 180 * SECOND_NS, 60 * SECOND_NS).unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].time, MINUTE_NS);
        assert_eq!(points[0].value, Decimal::new(-56_722, 8));
        let funding = r#"[{"r":"0.000018","t":28800},{"r":"0.000066","t":0}]"#;
        let points = parse(funding, "r", 1, 86_400 * SECOND_NS, i64::MAX).unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].value, Decimal::new(18, 6));
    }
}
