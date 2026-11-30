// Bounded, tab-local chart cache. It never stores ticks or participates in trading.
import type { SpreadHistoryResponse } from "./api/contracts";

export const HISTORY_REFRESH_MS = 60_000;
const CACHE_TTL_MS = 5 * 60_000;
const MAX_ENTRIES = 6;
const MAX_RECORDS = 24_000;

export interface CachedHistory {
  history: SpreadHistoryResponse;
  loadedAt: number;
  updatedAt: number;
}

const cache = new Map<string, CachedHistory>();

export function clearHistoryCache(): void {
  cache.clear();
}

export function readHistoryCache(key: string, now = Date.now()): CachedHistory | undefined {
  for (const [id, entry] of cache) {
    // Expiry is measured from the full window read, not extended by tail refreshes.
    if (now - entry.loadedAt >= CACHE_TTL_MS) cache.delete(id);
  }
  const entry = cache.get(key);
  if (entry) {
    cache.delete(key);
    cache.set(key, entry);
  }
  return entry;
}

export function writeHistoryCache(key: string, entry: CachedHistory): void {
  cache.delete(key);
  cache.set(key, entry);
  const records = () => [...cache.values()].reduce((sum, { history }) =>
    sum + history.buckets.length + history.price_points.length + history.key_points.length, 0);
  while (cache.size > MAX_ENTRIES || records() > MAX_RECORDS) {
    cache.delete(cache.keys().next().value!);
  }
}

export function historyWindow(now: number, duration: number, period: number) {
  // Start at a complete aggregation boundary, without exceeding the 30-day API limit.
  return { from: Math.max(0, Math.ceil((now - duration) / period) * period), to: now };
}

export function historyRefreshWindow(window: { from: number; to: number }, period: number, previous?: CachedHistory) {
  return { ...window, from: previous
    ? Math.max(window.from, Math.floor(previous.history.to / period) * period - period)
    : window.from };
}

export function mergeHistory(
  previous: SpreadHistoryResponse | undefined,
  next: SpreadHistoryResponse,
  window: { from: number; to: number },
): SpreadHistoryResponse {
  function merge<T extends { timestamp: number }>(old: readonly T[], fresh: readonly T[], key: (row: T) => string) {
    // The refreshed tail replaces entire buckets (including vanished samples), never sums them.
    const rows = new Map(old.filter((row) => row.timestamp < next.from).map((row) => [key(row), row]));
    for (const row of fresh) rows.set(key(row), row);
    return [...rows.values()].filter((row) => row.timestamp >= window.from && row.timestamp < window.to)
      .sort((a, b) => a.timestamp - b.timestamp);
  }
  return {
    ...next, ...window,
    buckets: merge(previous?.buckets ?? [], next.buckets, (row) => `${row.timestamp}:${row.direction}`),
    price_points: merge(previous?.price_points ?? [], next.price_points, (row) => String(row.timestamp)),
    // Only crossing markers are rendered; extrema remain intact in server history.
    key_points: merge(previous?.key_points ?? [], next.key_points.filter((row) => row.reason === "threshold_crossing"),
      (row) => `${row.timestamp}:${row.direction}:${row.reason}`).slice(-200),
  };
}
