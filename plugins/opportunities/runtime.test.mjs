import assert from "node:assert/strict";
import { CoreClient } from "../sdk/plugin.ts";
import plugin from "./main.ts";

const A = "binance:usdm_futures:ABCUSDT";
const B = "okx:swap:ABC-USDT-SWAP";
const HALTED = "bybit:futures:ABCUSDT";
const MISSING = "gate:futures:ABC_USDT";
const bearer = "arbitern_fixture";
const quote = (symbol) => ({ symbol, status: "fresh", data: { bid_price: "999", ask_price: "1000" } });
const sourceLeg = (symbol, price) => {
  const [venue, , nativeSymbol] = symbol.split(":");
  return { venue, nativeSymbol, marketId: symbol, comparisonBid: price, comparisonAsk: price };
};
const sourceRow = (long, short, price) => ({ asset: "ABC", long: sourceLeg(long, 100), short: sourceLeg(short, price) });

Deno.test("board operation uses both feeds and paged Core confirmation, and detail reads only its pair", async () => {
  const original = globalThis.fetch;
  const requests = [];
  let boardReads = 0;
  globalThis.fetch = async (url, options) => {
    assert.equal(options.redirect, "error");
    if (url.origin === "http://source.invalid") {
      assert.equal(options.headers, undefined);
      boardReads++;
      return url.searchParams.get("mode") === "price"
        ? Response.json({ priceOpportunities: [sourceRow(A, B, 110), sourceRow(A, HALTED, 120), sourceRow(A, MISSING, 130)] })
        : Response.json({ fundingOpportunities: [] });
    }
    assert.equal(options.headers.Authorization, "Bearer " + bearer);
    const symbols = url.searchParams.getAll("symbol");
    requests.push([url.pathname.split("/").at(-1), symbols]);
    if (url.pathname.endsWith("/catalog")) {
      return url.searchParams.get("cursor")
        ? Response.json({ items: [{ symbol: B }, { symbol: HALTED }], cursor: null })
        : Response.json({ items: [{ symbol: A }], cursor: "page 2" });
    }
    if (url.pathname.endsWith("/snapshot")) return Response.json({ items: symbols.map(quote) });
    return Response.json({ items: [...symbols].reverse().map((symbol) => ({
      symbol, status: "available",
      data: url.pathname.endsWith("/specs")
        ? { quote_asset: "USDT", trading_status: symbol === HALTED ? "halted" : "trading" }
        : { rate: "0.001", interval_ns: "28800000000000" },
    })) });
  };
  try {
    const core = new CoreClient("http://core.invalid", bearer);
    const ctx = { core, settings: { sourceUrl: "http://source.invalid/boards" }, log: { warn: assert.fail } };
    assert.equal(plugin.operations.boards({}, ctx).status, "loading");
    await new Promise((resolve) => setTimeout(resolve, 20));
    const board = plugin.operations.boards({}, ctx);
    assert.equal(board.status, "ready");
    const page = plugin.operations["board.page"]({ board: "spread", offset: 0, revision: board.revision }, ctx);
    assert.equal(page.rows.length, 1);
    assert.deepEqual([page.rows[0].long, page.rows[0].short], [A, B]);
    assert.equal(page.rows[0].spread, 2000 / 210);
    assert.equal(page.next, null);
    const live = await plugin.operations.live({ pair: page.rows[0].id }, ctx);
    assert.deepEqual(live[B].bbo, quote(B));
    assert.equal(live[A].spec.symbol, A);
    assert.equal(live[B].funding.data.rate, "0.001");
    assert.equal(boardReads, 2);
    assert.deepEqual(requests, [
      ["catalog", []], ["catalog", []], ["specs", [A, B, HALTED]],
      ["specs", [A, B]], ["snapshot", [A, B]], ["funding", [A, B]],
    ]);
    await assert.rejects(core.markets.specs(Array(65).fill(A)), /market batch/);
  } finally {
    globalThis.fetch = original;
  }
});

Deno.test("SDK leases only the missing leg and resyncs a sequence gap", async () => {
  const Original = globalThis.WebSocket;
  let connected;
  const opened = new Promise((resolve) => { connected = resolve; });
  class Socket extends EventTarget {
    sent = [];
    constructor(url, options) {
      super();
      assert.equal(url.pathname, "/api/core/v1/markets/stream");
      assert.equal(options.headers.Authorization, "Bearer " + bearer);
      connected(this);
    }
    send(data) { this.sent.push(JSON.parse(data)); }
    close() { this.closed = true; }
    frame(value) { this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(value) })); }
  }
  globalThis.WebSocket = Socket;
  try {
    const core = new CoreClient("http://core.invalid", bearer);
    const pending = core.markets.liveBbo([A, B], [quote(A)]);
    const socket = await opened;
    socket.dispatchEvent(new Event("open"));
    socket.frame({ type: "snapshot", epoch: 1, seq: 0, items: [] });
    socket.frame({ type: "delta", epoch: 1, seq: 2, items: [quote(B)] });
    socket.frame({ type: "snapshot", epoch: 2, seq: 0, items: [quote(B)] });
    assert.deepEqual([...(await pending).values()], [quote(A), quote(B)]);
    assert.deepEqual(socket.sent, [{ type: "subscribe", symbols: [B] }, { type: "resync" }]);
    assert.equal(socket.closed, true);
  } finally {
    globalThis.WebSocket = Original;
  }
});
