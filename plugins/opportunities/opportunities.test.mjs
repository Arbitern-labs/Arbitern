import test from "node:test";
import assert from "node:assert/strict";
import { fetchBoards, normalizeBoards, pairMarkets, parseSourceUrl, rank } from "./opportunities.mjs";

function leg(venue, nativeSymbol, midpoint, identity = "crypto:asset", product = "perp") {
  return {
    marketId: venue + nativeSymbol, nativeSymbol, venue, identity, product,
    comparisonBid: String(midpoint - 1), comparisonAsk: String(midpoint + 1),
    priceMultiplier: "0.001", receivedAtMs: 1234,
  };
}

test("dual boards keep comparison units and per-leg funding, deduplicate by market, and separate identities", () => {
  const a = leg("binance", "1000ABCUSDT", 100);
  const b = leg("okx", "ABC-USDT-SWAP", 110);
  const spot = leg("gate", "ABC_USDT", 105, "crypto:asset", "spot");
  const price = {
    priceOpportunities: [
      { id: "a-b", asset: "ABC", long: a, short: b },
      { id: "spot", asset: "ABC", long: spot, short: leg("kraken", "STOCK", 130, "stock:asset") },
    ],
    pairFunding: { "a-b": { long: { status: "disconnected", observation: {
      rate: "0.001", intervalHours: 4, nextSettlementMs: 5678,
    } } } },
    marketData: { [a.marketId]: { quoteVolume24h: "1500" }, [b.marketId]: { quoteVolume24h: "1000" } },
  };
  const funding = { fundingOpportunities: [
    { asset: "ABC", long: { ...a, comparisonBid: "500" }, short: b, funding: {
      longRate: "9", longIntervalHours: 4, shortRate: "0.003", shortIntervalHours: 8, shortNextSettlementMs: 9999,
    } },
    { asset: "ABC", long: spot, short: b, funding: { longRate: "1", longIntervalHours: 8 } },
  ] };
  const markets = normalizeBoards(price, funding);
  assert.equal(markets.length, 4);
  assert.equal(markets[0].comparison.bid, "99");
  assert.equal(markets[0].comparison.divider, 1000);
  assert.deepEqual(markets[0].funding, { rate: "0.001", hours: 4, next: 5678, source: "upstream" });
  assert.equal(markets.find((market) => market.kind === "spot").funding, null);
  const rows = pairMarkets(markets);
  assert.equal(rows.length, 3);
  const top = rank(rows, "spread")[0];
  assert.equal(top.long, "binance:usdm_futures:1000ABCUSDT");
  assert.equal(top.short, "okx:swap:ABC-USDT-SWAP");
  assert.equal(top.spread, 2000 / 210);
  assert.equal(top.carry, 0.1);
  assert.equal(top.volume, 1000);
  assert.equal(rank(rows, "carry")[0].id, top.id);
  assert.ok(rows.some((row) => row.carry === null));
});

test("funding board failure degrades to price board, price board failure propagates", async () => {
  const served = await fetchBoards("https://example.test/api/opportunities", async (url) => {
    assert.equal(url.origin + url.pathname, "https://example.test/api/opportunities");
    assert.equal(url.searchParams.get("maxAgeMs"), "30000");
    assert.equal(url.searchParams.get("limit"), "100");
    return url.searchParams.get("mode") === "price"
      ? Response.json({ priceOpportunities: [] }) : new Response(null, { status: 503 });
  });
  assert.deepEqual(served, [{ priceOpportunities: [] }, null]);
  await assert.rejects(fetchBoards("https://example.test/api/opportunities", async () => new Response(null, { status: 503 })));
});

test("source configuration accepts only HTTP(S) URLs without credentials", () => {
  for (const value of [undefined, "", "/relative", "ftp://example.test", "https://user:pass@example.test"]) {
    assert.throws(() => parseSourceUrl(value), /ARBITERN_OPPORTUNITIES_SOURCE_URL/);
  }
  assert.equal(parseSourceUrl("http://example.test/api").href, "http://example.test/api");
});
