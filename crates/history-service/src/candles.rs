//! 按市场、币对与时间窗口查询交易所的闭合分钟成交 K 线。
//! HTTP 毫秒参数校验后先查进程内分段缓存（见 `minute_candle_cache`），缺的部分经公共行情 Port 读取，
//! 输出升序、去重的 OHLC；`interval=5m` 时把闭合 1m 按 UTC 5 分钟桶聚合（最后一桶可能只含已闭合的部分分钟），
//! 5m 走独立缓存实例、只存聚合后的桶，返回起点落在 `from` 所在桶到 `to` 之间的整桶；
//! 单次窗口 1m 最多 24 小时、5m 最多 7 天（截面价差回看期按周读取，减少往返），
//! 并返回最新一根 1m 的开盘时间供调用方判断数据新鲜度。不创建订阅或写入历史库。
//! 分钟成交数据不是 BBO，不生成可执行价差，也不参与策略、账户或下单决策。

use crate::{
    DAY_MS, FIVE_MINUTE_WINDOW_MS, HistoryError, HistoryService, HistoryWindow, window_within,
};
use arb_domain::{KlinePoint, Subscription};
use arb_ports::{ControlMarketQuery, MinuteCandlesUnsupported};
use rust_decimal::Decimal;
use serde::Serialize;

pub(crate) const MINUTE_NS: i64 = 60_000_000_000;
const CANDLE_CONFIRMATION_GRACE_NS: i64 = 5_000_000_000;
const FIVE_MINUTE_NS: i64 = 5 * MINUTE_NS;

#[derive(Debug, Clone, Copy)]
pub enum CandleInterval {
    Minute,
    FiveMinutes,
}

impl CandleInterval {
    /// Parses the candle interval, defaulting to one minute.
    ///
    /// # Errors
    /// Rejects other intervals.
    pub fn parse(interval: Option<&str>) -> Result<Self, HistoryError> {
        match interval {
            None | Some("1m") => Ok(Self::Minute),
            Some("5m") => Ok(Self::FiveMinutes),
            Some(_) => Err(HistoryError::new(
                400,
                "invalid_interval",
                "interval 只支持 1m 或 5m。",
            )),
        }
    }

    /// Validates a window for this interval.
    ///
    /// # Errors
    /// Rejects out-of-range or reversed times and windows over the interval's limit.
    pub fn window(self, from: i64, to: i64) -> Result<HistoryWindow, HistoryError> {
        let max = match self {
            Self::Minute => DAY_MS,
            Self::FiveMinutes => FIVE_MINUTE_WINDOW_MS,
        };
        window_within(from, to, max)
    }
}

#[derive(Debug, Serialize)]
pub struct MinuteCandlesView {
    market: String,
    pair: String,
    from: i64,
    to: i64,
    interval: &'static str,
    /// 本次返回所含最新一根闭合 1m 的开盘毫秒；没有数据时为空。
    last_minute: Option<i64>,
    candles: Vec<MinuteCandleView>,
}

#[derive(Debug, Serialize)]
struct MinuteCandleView {
    timestamp: i64,
    open: String,
    high: String,
    low: String,
    close: String,
    /// 成交额（计价币），5m 为所含 1m 之和；交易所未提供时为 0。截面监控据此判断单腿放量。
    volume: String,
}

impl HistoryService {
    /// Reads and validates the latest closed minute past the source confirmation grace period.
    ///
    /// # Errors
    /// Returns an error when the source is unsupported, unavailable or returns malformed candles.
    pub async fn latest_closed_minute(
        pipelines: &dyn ControlMarketQuery,
        request: &Subscription,
        now_ns: i64,
    ) -> Result<Option<KlinePoint>, HistoryError> {
        let to_ns = confirmed_minute_end(now_ns);
        let from_ns = to_ns.saturating_sub(MINUTE_NS);
        let points = pipelines
            .fetch_minute_candles(request, from_ns, to_ns)
            .await
            .map_err(|error| fetch_error(&error))?;
        Ok(minute_points(points, from_ns, to_ns, now_ns)?.pop())
    }

    /// Reads ordered, unique and closed trade candles for one product.
    ///
    /// # Errors
    /// Returns an error when the source is unsupported, unavailable or returns malformed candles.
    pub async fn candles(
        &self,
        pipelines: &dyn ControlMarketQuery,
        request: &Subscription,
        market: String,
        interval: CandleInterval,
        window: HistoryWindow,
        now_ns: i64,
    ) -> Result<MinuteCandlesView, HistoryError> {
        let HistoryWindow {
            from_ns,
            to_ns,
            from,
            to,
        } = window;
        let (venue, market_type) = (request.venue, request.market_type);
        let instrument = &request.instrument;
        let five = matches!(interval, CandleInterval::FiveMinutes);
        // 1m 缓存交易所原始分钟线；5m 缓存只存聚合后的桶，读取闭包把起点对齐到桶边界再读 1m 聚合，
        // 所以缓存里的每个桶都由完整的已闭合分钟构成（最新一桶可能只含已闭合的部分分钟）。
        let (bars, last_minute) = if five {
            let mut bars = self
                .five_minute_candles
                .get_or_fetch(
                    venue,
                    market_type,
                    instrument,
                    from_ns,
                    to_ns,
                    now_ns,
                    |from, to| {
                        read_five(from, to, now_ns, |from, to| {
                            pipelines.fetch_minute_candles(request, from, to)
                        })
                    },
                )
                .await?;
            // 返回起点落在 [from 所在桶, to) 的整桶。
            let first = from_ns.div_euclid(FIVE_MINUTE_NS) * FIVE_MINUTE_NS;
            bars.retain(|bar| bar.open_time >= first && bar.open_time < to_ns);
            bars.sort_by_key(|bar| bar.open_time);
            bars.dedup_by_key(|bar| bar.open_time);
            let last = bars.iter().map(|bar| bar.close_time).max();
            (bars, last)
        } else {
            let points = self
                .minute_candles
                .get_or_fetch(
                    venue,
                    market_type,
                    instrument,
                    from_ns,
                    to_ns,
                    now_ns,
                    |from, to| pipelines.fetch_minute_candles(request, from, to),
                )
                .await
                .map_err(|error| fetch_error(&error))?;
            let minutes = minute_points(points, from_ns, to_ns, now_ns)?;
            let last = minutes.last().map(|point| point.open_time);
            (minutes, last)
        };
        Ok(MinuteCandlesView {
            market,
            pair: instrument.clone(),
            from,
            to,
            interval: if five { "5m" } else { "1m" },
            last_minute: last_minute.map(|ns| ns / 1_000_000),
            candles: bars
                .into_iter()
                .map(|point| MinuteCandleView {
                    timestamp: point.open_time / 1_000_000,
                    open: point.open.normalize().to_string(),
                    high: point.high.normalize().to_string(),
                    low: point.low.normalize().to_string(),
                    close: point.close.normalize().to_string(),
                    volume: point.quote_volume.normalize().to_string(),
                })
                .collect(),
        })
    }
}
fn fetch_error(error: &anyhow::Error) -> HistoryError {
    if error.is::<MinuteCandlesUnsupported>() {
        HistoryError::new(
            501,
            "minute_candles_unsupported",
            "该市场没有公开的分钟历史",
        )
    } else {
        unavailable()
    }
}

fn unavailable() -> HistoryError {
    HistoryError::new(503, "minute_candles_unavailable", "该市场分钟历史暂不可用")
}

fn minute_points(
    mut points: Vec<KlinePoint>,
    from_ns: i64,
    to_ns: i64,
    now_ns: i64,
) -> Result<Vec<KlinePoint>, HistoryError> {
    points.retain(|point| {
        point.open_time >= from_ns
            && point.open_time < to_ns
            && point
                .open_time
                .checked_add(MINUTE_NS)
                .is_some_and(|end| end <= now_ns)
    });
    points.sort_by_key(|point| point.open_time);
    points.dedup_by_key(|point| point.open_time);
    if points.iter().any(|point| {
        point.open_time % MINUTE_NS != 0
            || point.low <= Decimal::ZERO
            || point.low > point.open.min(point.close)
            || point.high < point.open.max(point.close)
    }) {
        return Err(unavailable());
    }
    Ok(points)
}

/// 5m 缓存的读取闭包：起点对齐到桶边界后读 1m、校验闭合分钟并聚合，保证缓存里的桶不缺开头的分钟。
async fn read_five<F, Fut>(
    from: i64,
    to: i64,
    now_ns: i64,
    fetch: F,
) -> Result<Vec<KlinePoint>, HistoryError>
where
    F: FnOnce(i64, i64) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Vec<KlinePoint>>>,
{
    let from = from.div_euclid(FIVE_MINUTE_NS) * FIVE_MINUTE_NS;
    let points = fetch(from, to).await.map_err(|error| fetch_error(&error))?;
    Ok(aggregate_five(minute_points(points, from, to, now_ns)?))
}

/// 把升序的闭合 1m 聚合成 UTC 对齐的 5 分钟桶：开盘取第一根，收盘取最后一根，高低取极值。
/// 桶的 `close_time` 记为所含最新一根 1m 的开盘时间，供接口返回 `last_minute`（5m 缓存不保留 1m）。
fn aggregate_five(minutes: Vec<KlinePoint>) -> Vec<KlinePoint> {
    let bucket_ns = FIVE_MINUTE_NS;
    let mut out: Vec<KlinePoint> = Vec::new();
    for point in minutes {
        let start = point.open_time.div_euclid(bucket_ns) * bucket_ns;
        match out.last_mut() {
            Some(bar) if bar.open_time == start => {
                bar.high = bar.high.max(point.high);
                bar.low = bar.low.min(point.low);
                bar.close = point.close;
                bar.close_time = point.open_time;
                bar.base_volume += point.base_volume;
                bar.quote_volume += point.quote_volume;
            }
            _ => out.push(KlinePoint {
                open_time: start,
                close_time: point.open_time,
                ..point
            }),
        }
    }
    out
}

fn confirmed_minute_end(now_ns: i64) -> i64 {
    let eligible_ns = now_ns.saturating_sub(CANDLE_CONFIRMATION_GRACE_NS);
    eligible_ns.saturating_sub(eligible_ns.rem_euclid(MINUTE_NS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_five_seconds_for_the_last_closed_minute_to_be_confirmed() {
        let boundary = 3 * MINUTE_NS;
        for now in [
            boundary - 1,
            boundary,
            boundary + CANDLE_CONFIRMATION_GRACE_NS - 1,
        ] {
            assert_eq!(confirmed_minute_end(now), boundary - MINUTE_NS);
        }
        assert_eq!(
            confirmed_minute_end(boundary + CANDLE_CONFIRMATION_GRACE_NS),
            boundary
        );
    }

    #[test]
    fn minute_history_bounds_and_closed_decimal_candles() {
        assert_eq!(
            {
                let w = HistoryWindow::daily(0, DAY_MS).unwrap();
                (w.from_ns, w.to_ns)
            },
            (0, DAY_MS * 1_000_000)
        );
        for (from, to) in [(-1, 1), (1, 1), (2, 1), (0, DAY_MS + 1), (0, i64::MAX)] {
            assert!(HistoryWindow::daily(from, to).is_err());
        }
        assert!(window_within(0, FIVE_MINUTE_WINDOW_MS, FIVE_MINUTE_WINDOW_MS).is_ok());
        assert!(window_within(0, FIVE_MINUTE_WINDOW_MS + 1, FIVE_MINUTE_WINDOW_MS).is_err());
        let candle = |time| KlinePoint {
            open_time: time,
            close_time: time + MINUTE_NS - 1,
            open: Decimal::new(10001, 4),
            high: Decimal::new(10002, 4),
            low: Decimal::ONE,
            close: Decimal::new(10001, 4),
            base_volume: Decimal::ZERO,
            quote_volume: Decimal::ZERO,
            trade_count: None,
        };
        let values = minute_points(
            vec![
                candle(2 * MINUTE_NS),
                candle(MINUTE_NS),
                candle(0),
                candle(MINUTE_NS),
            ],
            MINUTE_NS,
            4 * MINUTE_NS,
            2 * MINUTE_NS + 1,
        )
        .unwrap();
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].open_time, MINUTE_NS);
        assert_eq!(values[0].close, Decimal::new(10001, 4));
        let mut invalid = candle(MINUTE_NS);
        invalid.high = Decimal::ZERO;
        assert!(minute_points(vec![invalid], 0, 3 * MINUTE_NS, 3 * MINUTE_NS).is_err());
    }

    #[tokio::test]
    async fn five_minute_cache_refreshes_the_open_bucket_from_its_start() {
        use crate::minute_candle_cache::MinuteCandleCache;
        use arb_domain::{MarketType, Venue};
        let minute = |m: i64| KlinePoint {
            open_time: m * MINUTE_NS,
            close_time: (m + 1) * MINUTE_NS - 1,
            open: Decimal::from(m + 1),
            high: Decimal::from(m + 1),
            low: Decimal::from(m + 1),
            close: Decimal::from(m + 1),
            base_volume: Decimal::ONE,
            quote_volume: Decimal::ZERO,
            trade_count: None,
        };
        let series = |a: i64, b: i64| {
            (a / MINUTE_NS..b / MINUTE_NS)
                .map(minute)
                .collect::<Vec<_>>()
        };
        let cache = MinuteCandleCache::with_max_chunks(16);
        let read = |to: i64, now: i64| {
            cache.get_or_fetch(
                Venue::Binance,
                MarketType::UsdmFutures,
                "MUUSDT",
                0,
                to,
                now,
                move |a, b| read_five(a, b, now, move |a, b| async move { Ok(series(a, b)) }),
            )
        };
        // 第 0..=12 分钟已闭合：桶 [10,15) 只有 10、11、12 三根。
        let now = 13 * MINUTE_NS;
        let first = read(now, now).await.unwrap();
        assert_eq!(first.len(), 3);
        // 快照过期后增量读取：最新一桶从桶起点重读，含 10..=16 中属于该桶的 10..=14，并新增桶 [15,20)。
        let later = 17 * MINUTE_NS + 30_000_000_000;
        let mut bars = read(later, later).await.unwrap();
        bars.sort_by_key(|bar| bar.open_time);
        let view: Vec<_> = bars
            .iter()
            .map(|b| {
                (
                    b.open_time / MINUTE_NS,
                    b.open,
                    b.close,
                    b.base_volume,
                    b.close_time / MINUTE_NS,
                )
            })
            .collect();
        let d = Decimal::from;
        assert_eq!(
            view,
            vec![
                (0, d(1), d(5), d(5), 4),
                (5, d(6), d(10), d(5), 9),
                (10, d(11), d(15), d(5), 14),
                (15, d(16), d(17), d(2), 16),
            ]
        );
    }

    #[test]
    fn five_minute_buckets_keep_first_open_last_close_and_extremes() {
        let candle = |minute: i64, open: i64, high: i64, low: i64, close: i64| KlinePoint {
            open_time: minute * MINUTE_NS,
            close_time: (minute + 1) * MINUTE_NS - 1,
            open: Decimal::from(open),
            high: Decimal::from(high),
            low: Decimal::from(low),
            close: Decimal::from(close),
            base_volume: Decimal::ONE,
            quote_volume: Decimal::ONE,
            trade_count: None,
        };
        // 分钟 3、4 属于 [0,5)；5、6、9 属于 [5,10)；12 是只含一根的未完整桶。
        let bars = aggregate_five(vec![
            candle(3, 10, 12, 9, 11),
            candle(4, 11, 15, 10, 14),
            candle(5, 14, 14, 8, 9),
            candle(6, 9, 20, 9, 19),
            candle(9, 19, 19, 18, 18),
            candle(12, 18, 18, 17, 17),
        ]);
        let view: Vec<_> = bars
            .iter()
            .map(|b| (b.open_time / MINUTE_NS, b.open, b.high, b.low, b.close))
            .collect();
        let d = Decimal::from;
        assert_eq!(
            view,
            vec![
                (0, d(10), d(15), d(9), d(14)),
                (5, d(14), d(20), d(8), d(18)),
                (10, d(18), d(18), d(17), d(17)),
            ]
        );
        assert_eq!(bars[1].base_volume, d(3));
        // 成交额同样按桶求和，接口以 `volume` 返回。
        assert_eq!(bars[1].quote_volume, d(3));
        // close_time 记为桶内最新一根 1m 的开盘时间（last_minute 的来源）。
        assert_eq!(bars[1].close_time, 9 * MINUTE_NS);
    }
}
