import assert from "node:assert/strict";
import { registerHooks } from "node:module";

// Match Vite's extensionless local TS resolution for this dependency-free Node check.
registerHooks({ resolve(specifier, context, nextResolve) {
  return nextResolve(specifier.startsWith(".") && !/\.\w+$/.test(specifier) ? `${specifier}.ts` : specifier, context);
} });
const { parseAstroQuickCopy: parse, exactAstroMarket: match } = await import("../web/control-ui/src/astroImport.ts");

const common = {
  buyEx: "binance",
  sellEx: "bybit",
  maxTradeUSDT: 500,
  minNotional: 50,
  maxNotional: 100,
  leverage: 2,
  rateMultiply: "1",
  startTime: 0,
  disableOpen: true,
  disableClose: true,
  fullToDisableOpen: false,
  abFirst: "",
  status: false,
  priceAlert: null,
  priceAlertOnlyRise: false,
  adjustParams: null,
  preventAutoDelete: false,
  aMaxPos: 0,
  bMaxPos: 0,
  usdcNoTrade: false,
};

const normal = (type, extra = {}) => parse(JSON.stringify({
  ...common,
  type,
  name: "BTC",
  openPosition: 2,
  closePosition: 1,
  ...extra,
}));
const ratio = (type, extra = {}) => parse(JSON.stringify({
  ...common,
  type,
  name: "BTC-ETH",
  openPosition: 1,
  closePosition: 2,
  stopLoss: 3,
  leverage: 2,
  ...extra,
}));

const sf = normal("SF", {
  stopLoss: -2,
  fullToDisableOpen: true,
  abFirst: "a",
  stepOpen: [{ position: 2, limit: 50 }, { position: 1, limit: 75 }],
  stepClose: [{ position: 1, limit: 25 }, { position: 2, limit: 10 }],
  adjustParams: { ts: 1800000000000, openPosition: 2, closePosition: 1, minNotional: 50, maxNotional: 100 },
  priceAlert: 0.05,
});
assert.equal(sf.type, "SF");
assert.deepEqual(sf.long, { venue: "binance", symbol: "BTC", kind: "spot" });
assert.deepEqual(sf.short, { venue: "bybit", symbol: "BTC", kind: "contract" });
assert.equal(sf.entrySpreadBps, "200");
assert.equal(sf.exitSpreadBps, "100");
assert.equal(sf.stop_loss, "-200");
assert.equal(sf.enabled, false);
assert.equal(sf.disable_open, true);
assert.equal(sf.disable_close, true);
assert.equal(sf.full_to_disable_open, true);
assert.equal(sf.ab_first, "long");
assert.equal(sf.long_leverage, undefined);
assert.equal(sf.short_leverage, "2");
assert.equal(sf.card_options.price_alert, "5");
assert.deepEqual(sf.card_options.adjustment, {
  at_ms: 1800000000000, done: false, entry: "200", exit: "100", min_order_notional: "50", max_order_notional: "100",
});
assert.deepEqual(sf.position_ladder, {
  open: [{ threshold: "200", target_notional: "50" }, { threshold: "100", target_notional: "75" }],
  close: [{ threshold: "100", target_notional: "25" }, { threshold: "200", target_notional: "10" }],
});

const ff = normal("FF", {
  transferShortAtoB: true,
  aMarketSymbol: "BTCUSDT",
  bMarketSymbol: "BTC-USD-SWAP",
});
assert.equal(ff.long.kind, "contract");
assert.equal(ff.short.kind, "contract");
assert.equal(ff.card_options.transfer, "short-a-to-b");
assert.equal(ff.long_leverage, "2");
assert.equal(ff.short_leverage, "2");
assert.equal(ff.long.symbol, "BTCUSDT");
assert.equal(ff.short.symbol, "BTC-USD-SWAP");

const fs = normal("FS");
assert.equal(fs.long.kind, "contract");
assert.equal(fs.short.kind, "spot");
assert.equal(fs.long_leverage, "2");
assert.equal(fs.short_leverage, undefined);

const ss = normal("SS", { leverage: 1, abFirst: "b" });
assert.equal(ss.long.kind, "spot");
assert.equal(ss.short.kind, "spot");
assert.equal(ss.long_leverage, undefined);
assert.equal(ss.ab_first, "short");

const sr = ratio("SR");
assert.equal(sr.long.kind, "spot");
assert.equal(sr.short.kind, "contract");
assert.equal(sr.entryRatio, "1");
assert.equal(sr.exitRatio, "2");
assert.equal(sr.positionValueRatio, "1");
assert.equal(sr.stop_loss, "3");
assert.equal(sr.long_leverage, undefined);
assert.equal(sr.short_leverage, "2");

const fr = ratio("FR", { positionValueRatio: 2, regressionValue: 10, rateMultiply: "K" });
assert.equal(fr.long.kind, "contract");
assert.equal(fr.short.kind, "contract");
assert.equal(fr.entryRatio, "1");
assert.equal(fr.exitRatio, "2");
assert.equal(fr.positionValueRatio, "2");
assert.equal(fr.regressionRatio, "0.01");
assert.equal(fr.card_options.rate_multiply, "1", "legacy source multiplier only decodes the source regression");
assert.equal(fr.long_leverage, "2");
assert.equal(fr.short_leverage, "2");

const market = (base, kind, quote = "USDT", venue = "binance") => ({
  venue,
  market_type: kind === "spot" ? "spot" : "usdm_futures",
  kind,
  base_asset: base,
  quote_asset: quote,
  instrument: base + quote,
});
const items = [market("BTC", "spot"), market("BTC", "contract", "USDT", "bybit"), market("ETH", "contract", "USDT", "bybit")];
assert.equal(match(sf.long, items).market_type, "spot");
assert.equal(match(sf.short, items).market_type, "usdm_futures");
assert.throws(() => match({ ...sf.long, symbol: "NOPE" }, items), /未找到/);
assert.throws(() => match(sf.long, [...items, market("BTC", "spot", "USDC", "binance")]), /多个/);

assert.throws(() => parse(JSON.stringify({ ...common, type: "FF", name: "BTC", openPosition: 1, closePosition: 1 })), /开平顺序/);
assert.throws(() => parse(JSON.stringify({ ...common, type: "SF", name: "BTC", openPosition: 1, closePosition: 0, stopLoss: 10.001 })), /stopLoss/);
assert.throws(() => parse(JSON.stringify({ ...common, type: "SR", name: "BTC-ETH", openPosition: 1, closePosition: 2, stepOpen: [{ position: 1, limit: 10 }] })), /stepOpen/);
assert.throws(() => parse(JSON.stringify({ ...common, type: "SF", name: "BTC", preventAutoDelete: true })), /preventAutoDelete/);
assert.throws(() => parse(JSON.stringify({ ...common, type: "SF", name: "BTC", usdcNoTrade: true })), /usdcNoTrade/);
assert.throws(() => parse(JSON.stringify({ ...common, type: "SS", name: "BTC", leverage: 1, spotMarginType: "cross" })), /借币/);
assert.throws(() => parse(JSON.stringify({ ...common, type: "FR", name: "BTC-ETH", fullToDisableOpen: true, openPosition: 1, closePosition: 2 })), /fullToDisableOpen/);
assert.throws(() => parse(JSON.stringify({ ...common, type: "FR", name: "BTC-ETH", transferShortAtoB: true, openPosition: 1, closePosition: 2 })), /移仓/);
assert.throws(() => parse(JSON.stringify({ ...common, type: "SF", name: "BTC", buyEx: "unsupported" })), /交易所/);

console.log("Astro six-type import: type/leg mapping, units, controls, card options, ladders, and explicit errors passed.");
