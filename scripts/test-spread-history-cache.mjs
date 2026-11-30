// Run with Node 24: node scripts/test-spread-history-cache.mjs (no server or dependencies).
import assert from "node:assert/strict";
import { clearHistoryCache, historyWindow, historyRefreshWindow, mergeHistory, readHistoryCache, writeHistoryCache } from "../web/control-ui/src/spreadHistoryCache.ts";

const minute = 60_000;
const now = 10 * minute + 30_000;
const sample = (from, to, times, close = "10") => ({
  source: "opportunity", id: "test", period: "1m", from, to,
  buckets: times.flatMap((timestamp) => ["buy_first_sell_second", "sell_first_buy_second"].map((direction) =>
    ({ timestamp, direction, open_bps: "1", high_bps: "20", low_bps: "0", close_bps: close, sample_count: 2 }))),
  price_points: times.map((timestamp) => ({ timestamp, first: { ask_price: close }, second: { bid_price: close } })),
  key_points: [],
});

const window = historyWindow(now, 6 * minute, minute);
assert.deepEqual(window, { from: 5 * minute, to: now });
const retentionWindow = historyWindow(now + 30 * 86400_000, 30 * 86400_000, minute);
assert(retentionWindow.to - retentionWindow.from <= 30 * 86400_000);
const base = sample(5 * minute, now, [5, 6, 7, 8, 9, 10].map((v) => v * minute));
const entry = { history: base, loadedAt: now, updatedAt: now };
const nextWindow = historyWindow(now + minute, 6 * minute, minute);
const tailWindow = historyRefreshWindow(nextWindow, minute, entry);
assert.deepEqual(tailWindow, { from: 9 * minute, to: now + minute });
// Refetch starts at the previous bucket boundary, even with larger periods.
assert.equal(historyRefreshWindow({ from: 0, to: 21 * minute }, 5 * minute,
  { ...entry, history: { ...base, to: 19 * minute } }).from, 10 * minute);
const next = sample(tailWindow.from, tailWindow.to, [9, 11].map((v) => v * minute), "0");
next.key_points = [{ timestamp: 11 * minute, direction: "buy_first_sell_second", reason: "threshold_crossing" },
  { timestamp: 11 * minute, direction: "buy_first_sell_second", reason: "range_high" }];
const merged = mergeHistory(base, next, nextWindow);
assert.deepEqual(merged.price_points.map((row) => row.timestamp / minute), [6, 7, 8, 9, 11]);
assert.equal(merged.buckets.length, 10, "two directions remain distinct, overlap is replaced without duplication");
assert.equal(merged.buckets.find((row) => row.timestamp === 9 * minute).close_bps, "0", "zero is valid");
assert(!merged.price_points.some((row) => row.timestamp === 10 * minute), "missing refreshed samples leave a gap");
assert.equal(merged.key_points.length, 1, "cache retains only markers actually used by the chart");
assert.deepEqual(mergeHistory(merged, next, nextWindow), merged, "merging a response twice is idempotent");

clearHistoryCache();
for (let i = 0; i < 6; i++) writeHistoryCache(String(i), entry);
assert(readHistoryCache("0", now));
writeHistoryCache("6", entry);
assert.equal(readHistoryCache("1", now), undefined, "least recently used entry is evicted at six windows");
assert(readHistoryCache("0", now));
writeHistoryCache("0", { ...entry, updatedAt: now + 4 * minute });
assert.equal(readHistoryCache("0", now + 5 * minute), undefined, "tail refresh cannot extend full-window TTL");
writeHistoryCache("oversized", { ...entry, history: sample(0, now, Array.from({ length: 8001 }, (_, i) => i)) });
assert.equal(readHistoryCache("oversized", now), undefined, "record budget also bounds oversized responses");
writeHistoryCache("cleared", entry);
clearHistoryCache();
assert.equal(readHistoryCache("cleared", now), undefined, "explicit history clearing invalidates the browser cache");
console.log("Spread history cache: window/tail boundaries, replacement, directions, gaps, zero, LRU, TTL, size and clear checks passed.");
