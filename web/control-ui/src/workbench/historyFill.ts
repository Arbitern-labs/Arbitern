//! 价差图的缺口补齐：本地价差历史（同一时刻两腿盘口算出的可成交价差）为主，本地没有数据的周期
//! 用外部分钟线估算补上，并标记为估算点，由图表画成虚线。
//! 输入是本地中位价差点、查询窗口、聚合周期与两腿身份，输出合并后按时间排序的点；只读，不写任何存储。
//! 估算来源是可替换的 `FallbackSource`：现在用交易所 1 分钟成交线（后端 `/markets/minute-candles`），
//! 工作台可选用部署的公开历史插件。不负责绘制与本地历史的读取。
import { getMinuteCandles } from "../api/control-api";

export interface ChartPoint { t: number; v: number; est?: boolean }
export interface LegRef { market: string; pair: string }
/** 一条腿在 `[from, to)` 内的 1 分钟收盘价（毫秒时间戳 → 价格）。 */
export type FallbackSource = (leg: LegRef, from: number, to: number, signal: AbortSignal) => Promise<Map<number, number>>;

const HOUR = 3_600_000;
/** 只补最近 3 天内的缺口：与最长的回看范围一致，避免长周期一次拉几十天分钟线。 */
const MAX_FILL_MS = 72 * HOUR;
/** 后端单次最多 24 小时；按 6 小时对齐分段，已结束的分段缓存在本页内，不重复请求。 */
const CHUNK_MS = 6 * HOUR;
const chunkCache = new Map<string, Map<number, number>>();
const pending = new Map<string, Promise<Map<number, number>>>();
const recentCache = new Map<string, { at: number; data: Map<number, number> }>();
const RECENT_TTL_MS = 60_000;

/** 交易所 1 分钟成交线：收盘价是该分钟最后一笔成交，不是买一 / 卖一。 */
export const minuteCandleSource = (pluginEntry?: string): FallbackSource => async (leg, from, to, signal) => {
  const out = new Map<number, number>();
  for (let start = Math.floor(from / CHUNK_MS) * CHUNK_MS; start < to; start += CHUNK_MS) {
    const end = start + CHUNK_MS, key = `${pluginEntry ?? ""}|${leg.market}|${leg.pair}|${start}`;
    let chunk = chunkCache.get(key);
    const recent = recentCache.get(key);
    if (!chunk && recent && Date.now() - recent.at < RECENT_TTL_MS) chunk = recent.data;
    if (!chunk) {
      let request = pending.get(key);
      if (!request) {
        request = getMinuteCandles(leg.market, leg.pair, start, Math.min(end, Date.now()), signal, pluginEntry)
          .then((res) => new Map(res.candles.map((c) => [c.timestamp, Number(c.close)] as [number, number]).filter(([, v]) => Number.isFinite(v) && v > 0)))
          .finally(() => pending.delete(key));
        pending.set(key, request);
      }
      // 单个分段失败（交易所限速、超时）只让这一段缺着，下次刷新再取；不影响其他分段与本地历史。
      chunk = await request.catch(() => null) ?? undefined;
      if (!chunk) continue;
      if (end <= Date.now()) chunkCache.set(key, chunk);
      else recentCache.set(key, { at: Date.now(), data: chunk }); // 进行中的分段 60 秒内复用，之后再取
    }
    for (const [t, v] of chunk) if (t >= from && t < to) out.set(t, v);
  }
  return out;
};

/** Core-only 部署的默认估算来源。 */
export const exchangeMinuteCandles = minuteCandleSource();

/** 把本地点按周期对齐，找出窗口里（最近 3 天内）缺数据的周期，用两腿分钟收盘价估算中位价差补上。 */
export async function fillGaps(local: ChartPoint[], window: { from: number; to: number }, periodMs: number, legs: [LegRef, LegRef], signal: AbortSignal, source: FallbackSource = exchangeMinuteCandles): Promise<ChartPoint[]> {
  const have = new Set(local.map((p) => Math.floor(p.t / periodMs) * periodMs));
  const fillFrom = Math.max(window.from, window.to - MAX_FILL_MS);
  const missing: number[] = [];
  for (let t = Math.ceil(fillFrom / periodMs) * periodMs; t < window.to; t += periodMs) if (!have.has(t)) missing.push(t);
  if (!missing.length) return local;
  const from = missing[0], to = Math.min(window.to, missing[missing.length - 1] + periodMs);
  const [a, b] = await Promise.all(legs.map((leg) => source(leg, from, to, signal)));
  // 每个缺口周期取该周期内两腿都有成交的最后一分钟，算对称价差（%）。
  const estimated: ChartPoint[] = [];
  const missingSet = new Set(missing);
  const lastInBucket = new Map<number, number>();
  for (const t of a.keys()) {
    if (!b.has(t)) continue;
    const bucket = Math.floor(t / periodMs) * periodMs;
    if (!missingSet.has(bucket)) continue;
    if ((lastInBucket.get(bucket) ?? -1) < t) lastInBucket.set(bucket, t);
  }
  for (const [bucket, t] of lastInBucket) {
    const pa = a.get(t)!, pb = b.get(t)!;
    estimated.push({ t: bucket, v: (200 * (pb - pa)) / (pa + pb), est: true });
  }
  if (!estimated.length) return local;
  return [...local, ...estimated].sort((x, y) => x.t - y.t);
}
