import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { CoreClient } from "./core-client.mjs";
import { fetchBoards, normalizeBoards, pairMarkets, parseSourceUrl, rank } from "./opportunities.mjs";

const port = Number(process.env.PORT ?? 8788);
const source = parseSourceUrl(process.env.ARBITERN_OPPORTUNITIES_SOURCE_URL);
const bearer = (await readFile(process.env.ARBITERN_DEPLOYMENT_BEARER_FILE, "utf8")).trim();
if (!/^arbitern_[A-Za-z0-9_-]{43}$/.test(bearer)) throw new Error("Invalid deployment bearer format");
const core = new CoreClient(process.env.ARBITERN_CORE_ORIGIN ?? "http://arbitern:8787", bearer);
const assets = new Map(await Promise.all([
  ["/", "text/html; charset=utf-8", "index.html"],
  ["/panel.js", "text/javascript; charset=utf-8", "panel.js"],
  ["/panel.css", "text/css; charset=utf-8", "panel.css"],
].map(async ([path, type, file]) => [path, { type, body: await readFile(new URL("dist/" + file, import.meta.url)) }])));

let scoreboard;
let refresh;
let refreshAfter = 0;
let live;
let lastLive;

function boards() {
  if (refresh) return refresh;
  if (Date.now() < refreshAfter) return scoreboard || Promise.reject(new Error("Board unavailable"));
  refresh = (async () => {
    const [price, funding] = await fetchBoards(source);
    const markets = await core.confirm(normalizeBoards(price, funding));
    const rows = pairMarkets(markets);
    scoreboard = {
      markets: Object.fromEntries(markets.map((market) => [market.symbol, market])),
      spread: rank(rows, "spread"), carry: rank(rows, "carry"),
      ids: new Map(rows.map((row) => [row.id, row])),
    };
    refreshAfter = Date.now() + 1000;
    return scoreboard;
  })().catch((error) => {
    scoreboard = undefined;
    console.warn("[opportunities] board refresh failed");
    refreshAfter = Date.now() + 5000;
    throw error;
  }).finally(() => { refresh = undefined; });
  return refresh;
}

function json(res, code, value) {
  res.writeHead(code, { "Content-Type": "application/json; charset=utf-8" });
  res.end(JSON.stringify(value));
}

async function serve(req, res) {
  const url = new URL(req.url, "http://localhost");
  res.setHeader("X-Content-Type-Options", "nosniff");
  res.setHeader("Cache-Control", "no-store");
  // The P2d sandbox has an opaque origin. All responses contain only public market data.
  res.setHeader("Access-Control-Allow-Origin", "null");
  if (req.method !== "GET") return json(res, 405, { error: "method_not_allowed" });
  if (url.pathname === "/healthz") return json(res, 200, { status: "ok" });
  const asset = assets.get(url.pathname);
  if (asset) {
    res.writeHead(200, {
      "Content-Type": asset.type,
      "Referrer-Policy": "no-referrer",
      "Content-Security-Policy": "default-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'",
    });
    return res.end(asset.body);
  }
  if (url.pathname === "/api/boards") {
    const { markets, spread, carry } = await boards();
    return json(res, 200, { markets, spread, carry });
  }
  if (url.pathname === "/api/live") {
    const id = url.searchParams.get("pair");
    const pair = scoreboard?.ids.get(id);
    if (!pair) return json(res, 404, { error: "pair_unavailable" });
    if (lastLive?.id === id && Date.now() < lastLive.until) return json(res, 200, lastLive.data);
    if (live && live.id !== id) return json(res, 429, { error: "lease_busy" });
    live ??= {
      id,
      result: core.live([pair.long, pair.short]).then((data) => {
        lastLive = { id, data, until: Date.now() + 1000 };
        return data;
      }).finally(() => { live = undefined; }),
    };
    return json(res, 200, await live.result);
  }
  return json(res, 404, { error: "not_found" });
}

createServer((req, res) => {
  void serve(req, res).catch(() => json(res, 502, { error: "market_data_unavailable" }));
}).listen(port, "0.0.0.0");
