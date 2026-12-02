// Pure UI profit projection regression; no network, credentials or trading actions.
import assert from "node:assert/strict";
import { registerHooks } from "node:module";

registerHooks({ resolve(specifier, context, nextResolve) {
  return nextResolve(specifier.startsWith(".") && !/\.\w+$/.test(specifier) ? `${specifier}.ts` : specifier, context);
} });
const {
  beijingDay,
  episodeCurrency,
  episodeNetProfit,
  summarizeProfit,
} = await import("../web/control-ui/src/profit-display.ts");

const pair = (quote) => quote === null ? null : { quote };
const episode = ({ id, closeTime, status = "closed", ...values }) => ({
  id,
  hedging: "h",
  long: { market: "futures", pair: "BTCUSDT", account: "a" },
  short: { market: "futures", pair: "BTCUSDT", account: "b" },
  status,
  openTime: 0,
  closeTime,
  longCashFlow: 0,
  longBasisNotional: 0,
  longBaseFee: 0,
  longFee: 0,
  longFunding: 0,
  longOpenQuantity: 0,
  longOpenNotional: 0,
  longCloseQuantity: 0,
  longCloseNotional: 0,
  longPeakQuantity: 0,
  longPeakNotional: 0,
  longCount: 0,
  shortCashFlow: 0,
  shortBasisNotional: 0,
  shortBaseFee: 0,
  shortFee: 0,
  shortFunding: 0,
  shortOpenQuantity: 0,
  shortOpenNotional: 0,
  shortCloseQuantity: 0,
  shortCloseNotional: 0,
  shortOpenScaledQuantity: null,
  shortCloseScaledQuantity: null,
  shortPeakScaledQuantity: null,
  shortPeakQuantity: 0,
  shortPeakNotional: 0,
  shortCount: 0,
  ...values,
});
const row = ({ id, closeTime, quote = "USDT", shortQuote = quote, pairMetadata = true, quoteAsset, ...values }) => ({
  episode: episode({ id, closeTime, ...values }),
  ...(quoteAsset === undefined ? {} : { quoteAsset }),
  longPair: pairMetadata ? pair(quote) : null,
  shortPair: pairMetadata ? pair(shortQuote) : null,
  longLastPrice: null,
  shortLastPrice: null,
});
const at = (iso) => Date.parse(iso);
const now = at("2025-03-04T12:00:00Z");

assert.equal(beijingDay(at("2025-01-31T15:59:59Z")), "2025-01-31");
assert.equal(beijingDay(at("2025-01-31T16:00:00Z")), "2025-02-01");
assert.equal(beijingDay(at("2025-02-28T16:00:00Z")), "2025-03-01");

assert.equal(episodeCurrency(row({ id: "currency", closeTime: now })), "USDT");
assert.equal(episodeCurrency(row({ id: "mismatch", closeTime: now, shortQuote: "BTC" })), null);
assert.equal(episodeCurrency(row({ id: "missing", closeTime: now, quote: null })), null);
assert.equal(episodeCurrency(row({ id: "catalog-quote", closeTime: now, pairMetadata: false, quoteAsset: "USDT" })), "USDT");
assert.equal(episodeCurrency(row({ id: "explicit-null", closeTime: now, quoteAsset: null })), null);

const accounted = episode({
  id: "accounted",
  closeTime: now,
  longCashFlow: 10,
  longBasisNotional: -2,
  shortCashFlow: -3,
  shortBasisNotional: 1,
  longFee: -0.5,
  shortFee: -0.25,
  longFunding: 0.1,
  shortFunding: -0.2,
});
assert.ok(Math.abs(episodeNetProfit(accounted) - 5.15) < 1e-12, "fees and funding are included once");
assert.ok(Math.abs(episodeNetProfit(accounted, 2) - 7.15) < 1e-12, "current round includes unrealized PnL plus signed fees and funding once");
assert.ok(Math.abs(episodeNetProfit(accounted, -8) + 2.85) < 1e-12, "unrealized losses can make the round negative");
assert.equal(episodeNetProfit(accounted, null), null, "missing unrealized PnL must remain unknown");
assert.equal(episodeNetProfit({ ...accounted, longFee: null }, 2), null, "missing fees must remain unknown");
const boundaryProfit = episodeNetProfit(accounted);

const marchRows = [
  row({ id: "before-month", closeTime: at("2025-02-28T15:59:59Z"), longCashFlow: 7 }),
  row({
    id: "boundary",
    closeTime: at("2025-02-28T16:00:00Z"),
    longCashFlow: 10,
    longBasisNotional: -2,
    shortCashFlow: -3,
    shortBasisNotional: 1,
    longFee: -0.5,
    shortFee: -0.25,
    longFunding: 0.1,
    shortFunding: -0.2,
  }),
  row({ id: "today", closeTime: at("2025-03-02T00:00:00Z"), pairMetadata: false, quoteAsset: "USDT", longCashFlow: -2 }),
  row({ id: "open", closeTime: at("2025-03-02T00:00:00Z"), status: "open", longCashFlow: 100 }),
  row({ id: "other-quote", closeTime: at("2025-03-01T00:00:00Z"), pairMetadata: false, quoteAsset: "USDC", longCashFlow: 99 }),
  row({ id: "boundary", closeTime: at("2025-03-01T00:00:00Z"), longCashFlow: 1000 }),
];
const month = summarizeProfit(marchRows, "USDT", "month", now);
assert.deepEqual(month, {
  today: 0,
  total: boundaryProfit - 2,
  points: [
    { day: "2025-03-01", value: boundaryProfit },
    { day: "2025-03-02", value: boundaryProfit - 2 },
    { day: "2025-03-03", value: boundaryProfit - 2 },
    { day: "2025-03-04", value: boundaryProfit - 2 },
  ],
});
const all = summarizeProfit(marchRows, "USDT", "all", now);
assert.equal(all.total, 7 + boundaryProfit - 2, "all-time includes the prior month");
assert.deepEqual(all.points, [
  { day: "2025-02-28", value: 7 },
  { day: "2025-03-01", value: 7 + boundaryProfit },
  { day: "2025-03-02", value: 7 + boundaryProfit - 2 },
  { day: "2025-03-03", value: 7 + boundaryProfit - 2 },
  { day: "2025-03-04", value: 7 + boundaryProfit - 2 },
]);

const missing = summarizeProfit([
  row({ id: "missing-day", closeTime: at("2025-03-01T00:00:00Z"), longFee: null }),
  row({ id: "known-today", closeTime: at("2025-03-02T00:00:00Z"), longCashFlow: 4 }),
], "USDT", "month", at("2025-03-02T12:00:00Z"));
assert.deepEqual(missing, {
  today: 4,
  total: null,
  points: [
    { day: "2025-03-01", value: null },
    { day: "2025-03-02", value: null },
  ],
});

const unknownCurrency = summarizeProfit([
  row({ id: "unknown-currency", closeTime: at("2025-03-01T00:00:00Z"), pairMetadata: false, quoteAsset: null, longCashFlow: 2 }),
  row({ id: "known-after-unknown", closeTime: at("2025-03-02T00:00:00Z"), longCashFlow: 4 }),
], "USDT", "month", at("2025-03-02T12:00:00Z"));
assert.deepEqual(unknownCurrency, {
  today: 4,
  total: null,
  points: [
    { day: "2025-03-01", value: null },
    { day: "2025-03-02", value: null },
  ],
});

const missingToday = summarizeProfit([
  row({ id: "missing-today", closeTime: at("2025-03-02T00:00:00Z"), longFee: null }),
], "USDT", "month", at("2025-03-02T12:00:00Z"));
assert.equal(missingToday.today, null, "a missing value on today remains unknown");

const unknownCloseTime = summarizeProfit([
  row({ id: "unknown-close", closeTime: null, longCashFlow: 2 }),
], "USDT", "month", at("2025-03-02T12:00:00Z"));
assert.equal(unknownCloseTime.today, null);
assert.equal(unknownCloseTime.total, null);
assert.deepEqual(unknownCloseTime.points, [
  { day: "2025-03-01", value: null },
  { day: "2025-03-02", value: null },
]);

assert.deepEqual(summarizeProfit([], "USDT", "month", now), {
  today: 0,
  total: 0,
  points: [
    { day: "2025-03-01", value: 0 },
    { day: "2025-03-02", value: 0 },
    { day: "2025-03-03", value: 0 },
    { day: "2025-03-04", value: 0 },
  ],
});
assert.deepEqual(summarizeProfit([], "USDT", "all", now), {
  today: 0,
  total: 0,
  points: [{ day: "2025-03-04", value: 0 }],
});
const nominalQuote = "USD 稳定币（名义）";
const nominal = row({ id: "cross-stable", closeTime: now, quote: "USDT", shortQuote: "USDC",
  quoteAsset: nominalQuote, longCashFlow: 3, shortCashFlow: -1 });
assert.equal(episodeCurrency(nominal), nominalQuote);
assert.equal(episodeCurrency({ ...nominal, quoteAsset: undefined }), nominalQuote);
assert.equal(summarizeProfit([nominal], "USDT", "all", now).total, 2);
for (const currency of [nominalQuote, "USDC"]) {
  assert.equal(summarizeProfit([nominal], currency, "all", now).total, 0);
}
console.log("profit display: Beijing dates, currency grouping, fee/funding totals and unknown propagation passed");
