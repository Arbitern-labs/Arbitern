//! OKX Swap 的一次性溢价指数快照历史与已结算资金费率历史 REST 读取。
//! 输入合约与纳秒时间窗口，输出 `HistoricalRatePoint`；溢价来自 `premium-history`（约每分钟一笔快照，
//! 非 K 线），费率来自 `funding-rate-history`。不发布行情、写 Store，也不处理实时预测费率或私有账户。

use super::reference::{
    Envelope, OkxReferenceError, REQUEST_TIMEOUT, ensure_success, milliseconds_to_nanoseconds,
    parse_funding_history, parse_i64_field, request, required_decimal, timestamp_ms_ceil,
};
use arb_domain::{HistoricalRatePoint, ReferenceData, Subscription};
use arb_ports::RateHistoryKind;
use reqwest::Client;
use std::error::Error;

/// 24 hours of roughly one-minute snapshots is about 15 pages of 100.
const MAX_PREMIUM_PAGES: usize = 40;

pub(crate) async fn fetch(
    subscription: &Subscription,
    kind: RateHistoryKind,
    from_ns: i64,
    to_ns: i64,
) -> Result<Vec<HistoricalRatePoint>, Box<dyn Error + Send + Sync>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
    let instrument = subscription.instrument.as_str();
    let after = timestamp_ms_ceil(to_ns)?.to_string();
    if kind == RateHistoryKind::SettledFunding {
        let before = (from_ns / 1_000_000).saturating_sub(1).to_string();
        let query = [
            ("instId", instrument),
            ("after", after.as_str()),
            ("before", before.as_str()),
            ("limit", "100"),
        ];
        let (text, received) = request(
            &client,
            "/api/v5/public/funding-rate-history",
            &query,
            REQUEST_TIMEOUT,
        )
        .await?;
        let ReferenceData::HistoricalRateSeries(series) =
            parse_funding_history(&text, instrument, received)?
        else {
            return Err("OKX funding history parser returned another series".into());
        };
        return Ok(series.points);
    }
    // premium-history pages newest-first; `after` walks back to the window start.
    let mut points = Vec::new();
    let mut after = after;
    for _ in 0..MAX_PREMIUM_PAGES {
        let query = [
            ("instId", instrument),
            ("after", after.as_str()),
            ("limit", "100"),
        ];
        let (text, _) = request(
            &client,
            "/api/v5/public/premium-history",
            &query,
            REQUEST_TIMEOUT,
        )
        .await?;
        let page = parse_premium(&text)?;
        let Some(oldest) = page.iter().map(|point| point.time).min() else {
            break;
        };
        points.extend(page);
        if oldest < from_ns {
            break;
        }
        after = (oldest / 1_000_000).to_string();
    }
    Ok(points)
}

fn parse_premium(text: &str) -> Result<Vec<HistoricalRatePoint>, OkxReferenceError> {
    let envelope: Envelope = serde_json::from_str(text)?;
    ensure_success(&envelope)?;
    envelope
        .data
        .iter()
        .map(|item| {
            Ok(HistoricalRatePoint {
                time: milliseconds_to_nanoseconds(parse_i64_field(item, "ts")?)?,
                value: required_decimal(item, "premium")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn parses_premium_history_snapshots() {
        // Shape captured from /api/v5/public/premium-history on 2026-10-19.
        let points = parse_premium(
            r#"{"code":"0","data":[{"instId":"BTC-USDT-SWAP","premium":"-0.0004517852159932","ts":"1792391589000"},{"instId":"BTC-USDT-SWAP","premium":"-0.0003891168135926","ts":"1792391531000"}],"msg":""}"#,
        )
        .unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].time, 1_792_391_589_000_000_000);
        assert_eq!(points[1].value, Decimal::new(-3_891_168_135_926, 16));
        assert!(parse_premium(r#"{"code":"51001","msg":"bad","data":[]}"#).is_err());
    }
}
