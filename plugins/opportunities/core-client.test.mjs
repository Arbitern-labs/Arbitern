import test from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { once } from "node:events";
import { CoreClient } from "./core-client.mjs";

const A = "binance:usdm_futures:ABCUSDT";
const B = "okx:swap:ABC-USDT-SWAP";
const bearer = "arbitern_fixture";
const quote = (symbol) => ({ symbol, status: "fresh", data: { bid_price: "999", ask_price: "1000" } });

test("Core HTTP client paginates catalog and keeps specs, funding and native BBO separate", async () => {
  const requests = [];
  const client = new CoreClient("http://core.invalid", bearer, { request: async (url, options) => {
    requests.push(url);
    assert.equal(options.headers.Authorization, "Bearer " + bearer);
    assert.equal(options.redirect, "error");
    if (url.pathname.endsWith("/catalog")) {
      return Response.json(url.searchParams.get("cursor")
        ? { items: [{ symbol: B }], cursor: null } : { items: [{ symbol: A }], cursor: "page 2" });
    }
    assert.deepEqual(url.searchParams.getAll("symbol"), [A, B]);
    if (url.pathname.endsWith("/snapshot")) return Response.json({ items: [quote(A), quote(B)] });
    return Response.json({ items: [A, B].map((symbol) => ({ symbol, status: "unavailable", data: null })) });
  } });
  assert.deepEqual([...await client.catalog()].map(([symbol]) => symbol), [A, B]);
  await client.catalog();
  assert.equal(requests.length, 2);
  const live = await client.live([A, B]);
  assert.deepEqual(requests.map((url) => url.pathname), [
    "/api/core/v1/catalog",
    "/api/core/v1/catalog",
    "/api/core/v1/markets/specs",
    "/api/core/v1/markets/snapshot",
    "/api/core/v1/markets/funding",
  ]);
  assert.deepEqual(live[B].bbo, quote(B));
  assert.equal(live[A].spec.status, "unavailable");
  assert.equal(live[B].funding.data, null);
  await assert.rejects(client.specs(Array(65).fill(A)), /batch size/);
});

test("lease subscribes only missing symbols, resyncs a gap and closes when fresh", async () => {
  class Socket extends EventTarget {
    static instance;
    sent = [];
    constructor(url, options) {
      super();
      assert.equal(url.pathname, "/api/core/v1/markets/stream");
      assert.equal(options.headers.Authorization, "Bearer " + bearer);
      Socket.instance = this;
    }
    send(data) { this.sent.push(JSON.parse(data)); }
    close() { this.closed = true; }
    frame(value) { this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(value) })); }
  }
  const client = new CoreClient("http://core.invalid", bearer, {
    Socket,
    request: async (url) => Response.json({
      items: url.pathname.endsWith("/snapshot") ? [quote(A)] : [A, B].map((symbol) => ({ symbol })),
    }),
  });
  const live = client.live([A, B]);
  await new Promise(setImmediate);
  const socket = Socket.instance;
  socket.dispatchEvent(new Event("open"));
  socket.frame({ type: "snapshot", epoch: 1, seq: 0, items: [] });
  socket.frame({ type: "delta", epoch: 1, seq: 2, items: [quote(B)] });
  socket.frame({ type: "snapshot", epoch: 2, seq: 0, items: [quote(B)] });
  assert.deepEqual(socket.sent, [{ type: "subscribe", symbols: [B] }, { type: "resync" }]);
  assert.deepEqual((await live)[B].bbo, quote(B));
  assert.equal(socket.closed, true);
});

test("Node's built-in WS client sends the bearer during upgrade and closes failed leases", async (t) => {
  const fixture = createServer();
  fixture.listen(0, "127.0.0.1");
  t.after(() => fixture.close());
  await once(fixture, "listening");
  const upgrade = new Promise((resolve) => {
    fixture.once("upgrade", (request, socket) => {
      socket.end("HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n");
      resolve({ path: request.url, authorization: request.headers.authorization });
    });
  });
  const client = new CoreClient("http://127.0.0.1:" + fixture.address().port, bearer);
  const lease = client.lease([A], 250);
  assert.deepEqual(await upgrade, {
    path: "/api/core/v1/markets/stream",
    authorization: "Bearer " + bearer,
  });
  assert.equal((await lease).size, 0);
});

test("confirmation excludes missing and halted products and caches spec requests", async () => {
  let requests = 0;
  const client = new CoreClient("http://core.invalid", bearer, { request: async (url) => {
    if (url.pathname.endsWith("/catalog")) return Response.json({ items: [{ symbol: A }, { symbol: B }] });
    requests++;
    return Response.json({ items: [
      { symbol: A, status: "unavailable", data: null },
      { symbol: B, status: "available", data: { trading_status: "halted" } },
    ] });
  } });
  const markets = [{ symbol: A }, { symbol: B }, { symbol: "unknown" }];
  assert.deepEqual(await client.confirm(markets), [markets[0]]);
  assert.deepEqual(await client.confirm(markets), [markets[0]]);
  assert.equal(requests, 1);
});
