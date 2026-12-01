//! 分钟成交 K 线的进程内缓存，服务 `/api/v1/markets/minute-candles`（价差图缺口估算、截面价差监控）。
//!
//! 输入是一次查询的品种与 `[from, to)` 纳秒窗口，以及读取闭包；输出该窗口内闭包产出的 `KlinePoint`。
//! 接口层用两个实例：1m 实例缓存交易所原始分钟线；5m 实例的闭包先读 1m 再聚合，只缓存 5 分钟桶，
//! 同样内存能多装约 5 倍的市场。分段边界（6 小时）与 5 分钟桶对齐，两种粒度共用同一套分段逻辑。
//! 窗口按 UTC 6 小时对齐分段：已经结束且过了定稿余量的分段读到后长期缓存，再次查询直接命中；
//! 缺失的分段按分段边界读取（连续缺失的每 4 段合并成一次交易所请求），所以起点不对齐的查询也能复用缓存。
//! 尚未定稿的分段保存快照 25 秒；过期后只从快照最新一根往前 2 分钟增量读取并合并，不再重读整段；
//! 定稿余量过后的那次增量读取同时作为最终确认，之后该段不再回源。
//! 同一品种的读取经分条锁串行化，并发的重叠请求在锁内复查缓存，不会各自回源（singleflight）。
//! 只缓存成功的读取，每个实例总段数有上限，超出时淘汰最久未用的分段。
//! 本模块不订阅行情、不写历史库，也不参与策略、账户或下单；K 线的校验、裁剪与周期聚合由接口层负责。

use arb_domain::{KlinePoint, MarketType, Venue};
use std::{
    collections::HashMap,
    future::Future,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Mutex, PoisonError},
    time::Instant,
};

const MINUTE_NS: i64 = 60_000_000_000;
/// 分段长度：与前端价差图补缺口的分段一致，24 小时查询最多 4 段。
const CHUNK_NS: i64 = 6 * 60 * MINUTE_NS;
/// 分段结束后再等 2 分钟才视为定稿，避开交易所最后一根 K 线的发布延迟。
const SETTLE_NS: i64 = 2 * MINUTE_NS;
/// 未定稿分段快照的有效期：覆盖前端 30 秒轮询内多个页面 / 成员的相近请求。
const OPEN_TTL_NS: i64 = 25_000_000_000;
/// 增量读取从快照最新一根往前重叠的长度，补上此前未收盘或延迟发布的分钟。
const OVERLAP_NS: i64 = 2 * MINUTE_NS;
/// 1m 实例的分段上限：每段约 360 根、约 40 KB，512 段约 20 MB，服务价差图缺口估算。
pub(crate) const MINUTE_MAX_CHUNKS: usize = 512;
/// 5m 实例的分段上限：每段 72 根、约 8 KB，10240 段约 80 MB，
/// 够截面价差约 88 个市场各回看 28 天（每市场约 116 段）。
pub(crate) const FIVE_MINUTE_MAX_CHUNKS: usize = 10_240;
/// 品种分条锁数量：不同品种大多落在不同锁上，碰撞只会让两个品种的回源串行。
const LOCK_STRIPES: usize = 64;

#[derive(Clone, PartialEq, Eq, Hash)]
struct ChunkKey {
    venue: Venue,
    market_type: MarketType,
    instrument: String,
    start: i64,
}

struct Chunk {
    points: Vec<KlinePoint>,
    /// 读取时已过定稿余量：之后直接命中，不再回源。
    settled: bool,
    /// 最近一次成功读取时的查询时间（纳秒），只对未定稿分段有意义。
    fetched_ns: i64,
    used: Instant,
}

pub(crate) struct MinuteCandleCache {
    chunks: Mutex<HashMap<ChunkKey, Chunk>>,
    max_chunks: usize,
    locks: Box<[tokio::sync::Mutex<()>]>,
}

impl Default for MinuteCandleCache {
    fn default() -> Self {
        Self::with_max_chunks(MINUTE_MAX_CHUNKS)
    }
}

impl MinuteCandleCache {
    pub(crate) fn with_max_chunks(max_chunks: usize) -> Self {
        Self {
            chunks: Mutex::default(),
            max_chunks,
            locks: (0..LOCK_STRIPES)
                .map(|_| tokio::sync::Mutex::new(()))
                .collect(),
        }
    }
}

impl MinuteCandleCache {
    /// 返回覆盖 `[from_ns, to_ns)` 的 K 线（未排序、可能含窗口外的点，由调用方裁剪）。
    /// 缺失的分段按分段边界读取，连续缺失的每 4 段（24 小时）合并成一次 `fetch`；过期的未定稿分段只增量读取尾部。
    /// 任一次失败直接返回错误，失败不写缓存。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn get_or_fetch<F, Fut, E>(
        &self,
        venue: Venue,
        market_type: MarketType,
        instrument: &str,
        from_ns: i64,
        to_ns: i64,
        now_ns: i64,
        mut fetch: F,
    ) -> Result<Vec<KlinePoint>, E>
    where
        F: FnMut(i64, i64) -> Fut,
        Fut: Future<Output = Result<Vec<KlinePoint>, E>>,
    {
        let key = |start| ChunkKey {
            venue,
            market_type,
            instrument: instrument.to_owned(),
            start,
        };
        let settled = |start: i64| start + CHUNK_NS + SETTLE_NS <= now_ns;
        // 同一品种的读取串行：后到的请求在锁内看到前一个请求刚写入的分段，不再重复回源。
        let mut hasher = DefaultHasher::new();
        (venue, market_type, instrument).hash(&mut hasher);
        let stripe = usize::try_from(hasher.finish() % LOCK_STRIPES as u64).unwrap_or(0);
        let _instrument_guard = self.locks[stripe].lock().await;
        let mut out = Vec::new();
        let mut missing = Vec::new();
        let mut stale = Vec::new();
        {
            let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
            let mut start = from_ns.div_euclid(CHUNK_NS) * CHUNK_NS;
            // 完全在未来的分段没有数据，不读取。
            while start < to_ns && start < now_ns {
                match chunks.get_mut(&key(start)) {
                    Some(chunk) if chunk.settled || now_ns - chunk.fetched_ns < OPEN_TTL_NS => {
                        chunk.used = Instant::now();
                        out.extend(chunk.points.iter().cloned());
                    }
                    Some(chunk) => {
                        let newest = chunk.points.iter().map(|p| p.open_time).max();
                        let tail = newest.map_or(start, |t| (t - OVERLAP_NS).max(start));
                        stale.push((start, tail));
                    }
                    None => missing.push(start),
                }
                start += CHUNK_NS;
            }
        }
        // 过期的未定稿分段：只读尾部，与快照合并（同一分钟以新读到的为准）。
        for (start, tail) in stale {
            let fetched = fetch(tail, (start + CHUNK_NS).min(now_ns)).await?;
            let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(chunk) = chunks.get_mut(&key(start)) {
                chunk.points.retain(|p| p.open_time < tail);
                chunk.points.extend(
                    fetched
                        .into_iter()
                        .filter(|p| p.open_time >= tail && p.open_time < start + CHUNK_NS),
                );
                chunk.settled = settled(start);
                chunk.fetched_ns = now_ns;
                chunk.used = Instant::now();
                out.extend(chunk.points.iter().cloned());
            }
        }
        // 连续缺失的分段合并读取，每次交易所请求不超过 4 段（24 小时）；更长的查询窗口拆成多次读取。
        let mut runs: Vec<Vec<i64>> = Vec::new();
        for start in missing {
            match runs.last_mut() {
                Some(run) if run.len() < 4 && run.last() == Some(&(start - CHUNK_NS)) => {
                    run.push(start);
                }
                _ => runs.push(vec![start]),
            }
        }
        for run in runs {
            let (first, last) = (run[0], run[run.len() - 1]);
            let fetched = fetch(first, (last + CHUNK_NS).min(now_ns)).await?;
            let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
            for start in run {
                let points: Vec<KlinePoint> = fetched
                    .iter()
                    .filter(|p| p.open_time >= start && p.open_time < start + CHUNK_NS)
                    .cloned()
                    .collect();
                chunks.insert(
                    key(start),
                    Chunk {
                        points: points.clone(),
                        settled: settled(start),
                        fetched_ns: now_ns,
                        used: Instant::now(),
                    },
                );
                out.extend(points);
            }
        }
        let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
        while chunks.len() > self.max_chunks {
            let Some(oldest) = chunks
                .iter()
                .min_by_key(|(_, c)| c.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            chunks.remove(&oldest);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn candle(open_time: i64) -> KlinePoint {
        KlinePoint {
            open_time,
            close_time: open_time + MINUTE_NS - 1,
            open: Decimal::ONE,
            high: Decimal::ONE,
            low: Decimal::ONE,
            close: Decimal::ONE,
            base_volume: Decimal::ZERO,
            quote_volume: Decimal::ZERO,
            trade_count: None,
        }
    }
    fn series(from: i64, to: i64) -> Vec<KlinePoint> {
        (from / MINUTE_NS..to / MINUTE_NS)
            .map(|m| candle(m * MINUTE_NS))
            .collect()
    }

    #[tokio::test]
    async fn settled_chunks_are_cached_and_the_open_chunk_is_read_incrementally() {
        let cache = MinuteCandleCache::default();
        let calls = Mutex::new(Vec::new());
        let now = 4 * CHUNK_NS + 30 * MINUTE_NS;
        let get = |from, to, now| {
            let calls = &calls;
            cache.get_or_fetch(
                Venue::Binance,
                MarketType::UsdmFutures,
                "MUUSDT",
                from,
                to,
                now,
                move |a, b| {
                    calls.lock().unwrap().push((a, b));
                    async move { Ok::<_, ()>(series(a, b)) }
                },
            )
        };
        // 冷启动，起点不对齐：从起点所在分段的边界读起，4 段合并成一次读取。
        let from = CHUNK_NS + 7 * MINUTE_NS;
        let first = get(from, now, now).await.unwrap();
        assert_eq!(*calls.lock().unwrap(), vec![(CHUNK_NS, now)]);
        assert_eq!(
            first.len(),
            usize::try_from((now - CHUNK_NS) / MINUTE_NS).unwrap()
        );
        // 快照有效期内换一个不对齐的起点再查：全部命中，不回源。
        let second = get(from + 3 * MINUTE_NS, now, now + 10_000_000_000)
            .await
            .unwrap();
        assert_eq!(second.len(), first.len());
        assert_eq!(calls.lock().unwrap().len(), 1);
        // 快照过期：只从最新一根往前 2 分钟读到现在，与快照合并。
        let later = now + 2 * MINUTE_NS;
        let third = get(from, later, later).await.unwrap();
        assert_eq!(calls.lock().unwrap()[1], (now - 3 * MINUTE_NS, later));
        assert_eq!(third.len(), first.len() + 2);
        // 完全落在定稿段内的查询不再访问交易所。
        get(2 * CHUNK_NS + MINUTE_NS, 3 * CHUNK_NS, later)
            .await
            .unwrap();
        assert_eq!(calls.lock().unwrap().len(), 2);
        // 定稿余量过后再读一次尾部作为最终确认，之后该段不再回源。
        let settled = 5 * CHUNK_NS + SETTLE_NS;
        get(4 * CHUNK_NS, 5 * CHUNK_NS, settled).await.unwrap();
        assert_eq!(
            calls.lock().unwrap()[2],
            (later - 3 * MINUTE_NS, 5 * CHUNK_NS)
        );
        get(4 * CHUNK_NS, 5 * CHUNK_NS, settled + CHUNK_NS)
            .await
            .unwrap();
        assert_eq!(calls.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn concurrent_overlapping_reads_share_one_fetch() {
        let cache = MinuteCandleCache::default();
        let calls = AtomicUsize::new(0);
        let now = 10 * CHUNK_NS;
        let get = || {
            cache.get_or_fetch(
                Venue::Binance,
                MarketType::UsdmFutures,
                "MUUSDT",
                CHUNK_NS,
                3 * CHUNK_NS,
                now,
                |a, b| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async move {
                        tokio::task::yield_now().await;
                        Ok::<_, ()>(series(a, b))
                    }
                },
            )
        };
        let (a, b) = tokio::join!(get(), get());
        assert_eq!(a.unwrap().len(), b.unwrap().len());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failed_reads_are_not_cached() {
        let cache = MinuteCandleCache::default();
        let now = 10 * CHUNK_NS;
        let failed = cache
            .get_or_fetch(
                Venue::Okx,
                MarketType::Swap,
                "BTC-USDT-SWAP",
                0,
                CHUNK_NS,
                now,
                |_, _| async { Err::<Vec<KlinePoint>, _>("down") },
            )
            .await;
        assert!(failed.is_err());
        let calls = AtomicUsize::new(0);
        for _ in 0..2 {
            cache
                .get_or_fetch(
                    Venue::Okx,
                    MarketType::Swap,
                    "BTC-USDT-SWAP",
                    0,
                    CHUNK_NS,
                    now,
                    |a, b| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        async move { Ok::<_, ()>(series(a, b)) }
                    },
                )
                .await
                .unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
