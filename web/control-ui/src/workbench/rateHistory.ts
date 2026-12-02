//! 价差图副图的历史回填：按腿读取交易所公开的溢价指数或已结算资金费率历史（后端 `/markets/rate-history`）。
//! 输入腿身份、指标与时间窗口，输出按时间排序的 % 口径点和读取状态（ok / 该所无历史 / 读取失败）；只读，不写存储。
//! 只回填最近 3 天（与价差估算一致），按 24 小时分段请求，已结束的分段在本页缓存。不负责绘制、实时样本或周期聚合。
import { ControlApiError, getRateHistory } from "../api/control-api";
import type { RateHistoryKind } from "../api/contracts";
import type { ChartPoint, LegRef } from "./historyFill";

export type RateHistoryStatus = "ok" | "unsupported" | "failed";
export interface RateHistory { points: ChartPoint[]; status: RateHistoryStatus }

const HOUR = 3_600_000;
const MAX_FILL_MS = 72 * HOUR;
const CHUNK_MS = 24 * HOUR;
/** 已结算费率要找到窗口起点之前最近一次结算，才能把阶梯线画满整个窗口。 */
const FUNDING_LOOKBACK_MS = 24 * HOUR;
const chunkCache = new Map<string, ChartPoint[]>();
const unsupported = new Set<string>();

/** 读取一条腿 `[from, to)` 内的历史；值换算成 %（与实时样本一致）。不支持的所 / 失败时返回空点与状态。 */
export async function loadRateHistory(leg: LegRef, kind: RateHistoryKind, from: number, to: number, signal: AbortSignal, pluginEntry?: string): Promise<RateHistory> {
  const legKey = `${pluginEntry ?? ""}|${kind}|${leg.market}|${leg.pair}`;
  if (unsupported.has(legKey)) return { points: [], status: "unsupported" };
  const start = Math.max(from, to - MAX_FILL_MS) - (kind === "funding" ? FUNDING_LOOKBACK_MS : 0);
  const out: ChartPoint[] = [];
  let failed = false;
  for (let chunk = Math.floor(start / CHUNK_MS) * CHUNK_MS; chunk < to; chunk += CHUNK_MS) {
    const end = chunk + CHUNK_MS, key = `${legKey}|${chunk}`;
    let points = chunkCache.get(key);
    if (!points) {
      try {
        const res = await getRateHistory(leg.market, leg.pair, kind, chunk, Math.min(end, to), signal, pluginEntry);
        points = res.points.map((p) => ({ t: p.timestamp, v: Number(p.value) * 100 })).filter((p) => Number.isFinite(p.v));
        if (end <= Date.now()) chunkCache.set(key, points);
      } catch (reason) {
        if (signal.aborted) throw reason;
        if (reason instanceof ControlApiError && reason.status === 501) {
          unsupported.add(legKey);
          return { points: [], status: "unsupported" };
        }
        // 单段失败（限速、超时）只让这段缺着，下次打开再取。
        failed = true;
        continue;
      }
    }
    for (const p of points) if (p.t >= start && p.t < to) out.push(p);
  }
  out.sort((a, b) => a.t - b.t);
  return { points: out, status: failed && !out.length ? "failed" : "ok" };
}

/** 溢价指数：每个周期取最后一个历史值，只保留 `before` 之前的周期（之后由实时样本接上）。 */
export function premiumBuckets(points: ChartPoint[], stepMs: number, from: number, before: number): ChartPoint[] {
  const byBucket = new Map<number, number>();
  for (const p of points) {
    const t = Math.floor(p.t / stepMs) * stepMs;
    if (t >= from && t < before) byBucket.set(t, p.v);
  }
  return [...byBucket].map(([t, v]) => ({ t, v, est: true }));
}

/** 已结算费率阶梯：窗口起点取当时最近一次结算值，每次结算落在所在周期，末尾延伸到 `until` 所在周期。 */
export function fundingSteps(points: ChartPoint[], stepMs: number, from: number, until: number): ChartPoint[] {
  const start = Math.ceil(from / stepMs) * stepMs, end = Math.floor(until / stepMs) * stepMs;
  const out = new Map<number, number>();
  let current: number | null = null;
  for (const p of points) {
    if (p.t <= start) { current = p.v; continue; }
    if (current != null && !out.size) out.set(start, current);
    const t = Math.floor(p.t / stepMs) * stepMs;
    if (t > end) break;
    out.set(t, p.v);
    current = p.v;
  }
  if (current != null && !out.size) out.set(start, current);
  if (current != null && end > start) out.set(end, current);
  return [...out].map(([t, v]) => ({ t, v, est: true }));
}
