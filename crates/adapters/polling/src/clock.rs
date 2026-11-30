//! 交易所公共时钟校准的无状态 HTTP/NTP 实现。
//!
//! 本模块按 Astro 的顺序执行一次有界 NTP 可用性探测、HTTP warmup 和 Binance/Bybit
//! 时间采样，输出“交易所时间减本机时间”的毫秒偏移；应用层负责把结果写入运行时状态并
//! 管理任务生命周期。本模块不持有策略、账户或数据库状态，也不负责周期调度。

use reqwest::Client;
use serde::Deserialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::{
    net::{UdpSocket, lookup_host},
    time::{sleep, timeout},
};

const BINANCE_TIME_URL: &str = "https://api.binance.com/api/v3/time";
const BYBIT_TIME_URL: &str = "https://api.bybit.com/v5/system/status";
const NTP_SERVERS: [&str; 4] = [
    "time.cloudflare.com",
    "ntp.aliyun.com",
    "time.apple.com",
    "time.windows.com",
];
const NTP_PORT: u16 = 123;
const NTP_TIMEOUT: Duration = Duration::from_secs(1);
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const SAMPLE_COUNT: usize = 12;
const SAMPLE_INTERVAL: Duration = Duration::from_millis(1_111);

/// Astro rejects a calibration whose absolute offset exceeds this bound. Keeping the same bound
/// prevents one malformed or implausible response from moving freshness checks by many seconds.
pub const MAX_CLOCK_OFFSET_MS: i64 = 2_222;

#[derive(Debug, Error)]
pub enum ClockCalibrationError {
    #[error("failed to create clock calibration HTTP client: {0}")]
    Client(#[from] reqwest::Error),
    #[error("clock offset {0} ms exceeds the accepted bound of {MAX_CLOCK_OFFSET_MS} ms")]
    OffsetOutOfRange(i64),
}

#[derive(Debug, Deserialize)]
struct BinanceTimeResponse {
    #[serde(rename = "serverTime")]
    server_time: i64,
}

#[derive(Debug, Deserialize)]
struct BybitTimeResponse {
    time: i64,
}

#[derive(Debug, Clone, Copy)]
struct ClockSample {
    server: i64,
    started: i64,
    finished: i64,
}

impl ClockSample {
    #[must_use]
    fn offset_ms(self) -> i64 {
        offset_from_timestamps(self.started, self.finished, self.server)
    }
}

/// Runs Astro-compatible one-shot calibration.
///
/// `Ok(None)` means the NTP preflight could not reach any configured NTP server. In that case
/// Astro keeps its prior/undefined offset and the caller must leave its current runtime value
/// unchanged. HTTP endpoint failures after a successful NTP probe contribute no sample; when all
/// HTTP samples fail the returned offset is zero, matching Astro's empty aggregate fallback.
///
/// # Errors
///
/// Returns [`ClockCalibrationError::Client`] when the bounded HTTP client cannot be built, or
/// [`ClockCalibrationError::OffsetOutOfRange`] when the aggregate exceeds Astro's safety bound.
pub async fn calibrate_clock() -> Result<Option<i64>, ClockCalibrationError> {
    if !ntp_preflight().await {
        tracing::warn!("clock calibration skipped: all NTP probes failed");
        return Ok(None);
    }

    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder().timeout(HTTP_TIMEOUT).build()?;

    // Astro performs one warmup request before creating its two sample arrays. The warmup result
    // is diagnostic only; it never enters the median aggregate.
    let (binance_warmup, bybit_warmup) =
        tokio::join!(fetch_binance_sample(&client), fetch_bybit_sample(&client),);
    log_warmup("binance", binance_warmup);
    log_warmup("bybit", bybit_warmup);

    let mut binance = Vec::with_capacity(SAMPLE_COUNT);
    let mut bybit = Vec::with_capacity(SAMPLE_COUNT);
    for _ in 0..SAMPLE_COUNT {
        let (binance_sample, bybit_sample) =
            tokio::join!(fetch_binance_sample(&client), fetch_bybit_sample(&client),);
        if let Some(sample) = binance_sample {
            binance.push(sample.offset_ms());
        }
        if let Some(sample) = bybit_sample {
            bybit.push(sample.offset_ms());
        }
        // Keep the sleep after the final round as Astro does. The runtime task is cancellable by
        // its owner, so shutdown does not leave a detached timer behind.
        sleep(SAMPLE_INTERVAL).await;
    }

    let offset_ms = aggregate_offsets(&binance, &bybit);
    if offset_ms.saturating_abs() > MAX_CLOCK_OFFSET_MS {
        return Err(ClockCalibrationError::OffsetOutOfRange(offset_ms));
    }
    tracing::info!(
        offset_ms,
        binance_samples = binance.len(),
        bybit_samples = bybit.len(),
        "clock calibration completed"
    );
    Ok(Some(offset_ms))
}

async fn ntp_preflight() -> bool {
    let mut reachable = false;
    for host in NTP_SERVERS {
        match timeout(NTP_TIMEOUT, ntp_probe(host)).await {
            Ok(Ok(())) => {
                reachable = true;
                tracing::debug!(host, "NTP clock probe succeeded");
            }
            Ok(Err(error)) => tracing::debug!(host, %error, "NTP clock probe failed"),
            Err(_) => tracing::debug!(host, "NTP clock probe timed out"),
        }
    }
    reachable
}

async fn ntp_probe(host: &str) -> Result<(), NtpProbeError> {
    let mut addresses = lookup_host((host, NTP_PORT))
        .await
        .map_err(NtpProbeError::Resolve)?;
    let address = addresses.next().ok_or(NtpProbeError::NoAddress)?;
    let socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(NtpProbeError::Bind)?;
    let mut request = [0_u8; 48];
    request[0] = 0x1b;
    socket
        .send_to(&request, address)
        .await
        .map_err(NtpProbeError::Send)?;
    let mut response = [0_u8; 512];
    let (length, _) = socket
        .recv_from(&mut response)
        .await
        .map_err(NtpProbeError::Receive)?;
    parse_ntp_transmit_timestamp(&response[..length]).map(|_| ())
}

#[derive(Debug, Error)]
enum NtpProbeError {
    #[error("NTP host lookup failed: {0}")]
    Resolve(#[source] std::io::Error),
    #[error("NTP host has no address")]
    NoAddress,
    #[error("NTP socket bind failed: {0}")]
    Bind(#[source] std::io::Error),
    #[error("NTP request failed: {0}")]
    Send(#[source] std::io::Error),
    #[error("NTP response failed: {0}")]
    Receive(#[source] std::io::Error),
    #[error("NTP response has no valid transmit timestamp")]
    InvalidTimestamp,
}

fn parse_ntp_transmit_timestamp(packet: &[u8]) -> Result<i64, NtpProbeError> {
    if packet.len() < 48 {
        return Err(NtpProbeError::InvalidTimestamp);
    }
    let seconds = u32::from_be_bytes(packet[40..44].try_into().unwrap());
    let fraction = u32::from_be_bytes(packet[44..48].try_into().unwrap());
    if seconds == 0 {
        return Err(NtpProbeError::InvalidTimestamp);
    }
    let unix_seconds = i64::from(seconds)
        .checked_sub(2_208_988_800)
        .ok_or(NtpProbeError::InvalidTimestamp)?;
    let fractional_ms = (u64::from(fraction) * 1_000) >> 32;
    unix_seconds
        .checked_mul(1_000)
        .and_then(|value| value.checked_add(i64::try_from(fractional_ms).ok()?))
        .ok_or(NtpProbeError::InvalidTimestamp)
}

async fn fetch_binance_sample(client: &Client) -> Option<ClockSample> {
    let started_ms = unix_timestamp_ms()?;
    let response = client.get(BINANCE_TIME_URL).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.text().await.ok()?;
    let server = decode_binance_server_time(&body).ok()?;
    let finished_ms = unix_timestamp_ms()?;
    Some(ClockSample {
        server,
        started: started_ms,
        finished: finished_ms,
    })
}

async fn fetch_bybit_sample(client: &Client) -> Option<ClockSample> {
    let started_ms = unix_timestamp_ms()?;
    let response = client.get(BYBIT_TIME_URL).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.text().await.ok()?;
    let server = decode_bybit_server_time(&body).ok()?;
    let finished_ms = unix_timestamp_ms()?;
    Some(ClockSample {
        server,
        started: started_ms,
        finished: finished_ms,
    })
}

fn decode_binance_server_time(body: &str) -> Result<i64, serde_json::Error> {
    serde_json::from_str::<BinanceTimeResponse>(body).map(|payload| payload.server_time)
}

fn decode_bybit_server_time(body: &str) -> Result<i64, serde_json::Error> {
    serde_json::from_str::<BybitTimeResponse>(body).map(|payload| payload.time)
}

fn log_warmup(venue: &'static str, sample: Option<ClockSample>) {
    if let Some(sample) = sample {
        tracing::debug!(
            venue,
            offset_ms = sample.offset_ms(),
            "clock calibration warmup"
        );
    }
}

fn unix_timestamp_ms() -> Option<i64> {
    let duration = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(duration.as_millis()).ok()
}

/// Computes server-minus-local offset from a request midpoint.
#[must_use]
pub fn offset_from_timestamps(started_ms: i64, finished_ms: i64, server_ms: i64) -> i64 {
    let doubled = i128::from(server_ms) * 2 - i128::from(started_ms) - i128::from(finished_ms);
    let midpoint = doubled / 2;
    clamp_i128_to_i64(midpoint)
}

/// Returns the median of a non-empty set of integer offsets.
#[must_use]
pub fn median(values: &[i64]) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let middle = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[middle])
    } else {
        Some(mean_i128(
            [sorted[middle - 1], sorted[middle]].iter().copied(),
        ))
    }
}

/// Applies Astro's aggregation order: venue median first, then arithmetic mean across venues.
#[must_use]
pub fn aggregate_offsets(binance: &[i64], bybit: &[i64]) -> i64 {
    let medians = [median(binance), median(bybit)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    mean_i128(medians.into_iter())
}

fn mean_i128(values: impl Iterator<Item = i64>) -> i64 {
    let mut count = 0_i128;
    let mut sum = 0_i128;
    for value in values {
        count += 1;
        sum += i128::from(value);
    }
    if count == 0 {
        return 0;
    }
    let quotient = sum / count;
    clamp_i128_to_i64(quotient)
}

fn clamp_i128_to_i64(value: i128) -> i64 {
    i64::try_from(value).unwrap_or_else(|_| {
        if value.is_negative() {
            i64::MIN
        } else {
            i64::MAX
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_server_minus_local_midpoint() {
        assert_eq!(offset_from_timestamps(1_000, 1_100, 2_100), 1_050);
        assert_eq!(offset_from_timestamps(2_100, 2_200, 1_000), -1_150);
    }

    #[test]
    fn decodes_supported_exchange_time_payloads() {
        assert_eq!(
            decode_binance_server_time(r#"{"serverTime":1234}"#).unwrap(),
            1_234
        );
        assert_eq!(decode_bybit_server_time(r#"{"time":5678}"#).unwrap(), 5_678);
        assert!(decode_binance_server_time(r#"{"serverTime":"1234"}"#).is_err());
    }

    #[test]
    fn aggregates_each_venue_median_before_cross_venue_mean() {
        assert_eq!(median(&[7, 1, 5]), Some(5));
        assert_eq!(median(&[7, 1, 5, 3]), Some(4));
        assert_eq!(aggregate_offsets(&[7, 1, 5], &[20, 30, 25]), 15);
        assert_eq!(aggregate_offsets(&[], &[]), 0);
    }

    #[test]
    fn decodes_ntp_transmit_timestamp() {
        let mut packet = [0_u8; 48];
        packet[40..44].copy_from_slice(&(2_208_988_801_u32).to_be_bytes());
        packet[44..48].copy_from_slice(&(1_u32 << 31).to_be_bytes());
        assert_eq!(parse_ntp_transmit_timestamp(&packet).unwrap(), 1_500);
    }
}
