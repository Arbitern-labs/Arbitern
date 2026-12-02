// Serves the shared xsec browser page and proxies its public data reads.
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { CoreClient } from "../opportunities/core-client.mjs";

const port = Number(process.env.PORT ?? 8791);
const bearer = (await readFile(process.env.XSEC_BEARER_FILE, "utf8")).trim();
if (!/^arbitern_[A-Za-z0-9_-]{43}$/.test(bearer)) throw new Error("Invalid deployment bearer format");
const core = new CoreClient(process.env.ARBITERN_CORE_ORIGIN ?? "http://arbitern:8787", bearer);
const settings = await readFile(join(process.env.XSEC_DATA_DIR ?? "/var/lib/arbitern-plugins/xsec", "settings.json"), "utf8")
  .then(JSON.parse).catch((error) => {
    if (error.code !== "ENOENT") throw error;
    return {};
  });
const historyOrigin = new URL(process.env.ARBITERN_HISTORY_ORIGIN || settings.historyOrigin || "http://history:8790");
if (!["http:", "https:"].includes(historyOrigin.protocol) || historyOrigin.username || historyOrigin.password) {
  throw new Error("Invalid history origin");
}
const history = new URL("/api/v1/markets/minute-candles", historyOrigin);
const sharedPage = await readFile(new URL("../../web/control-ui/public/monitors/xsec.html", import.meta.url), "utf8");
const html = sharedPage.replace("<script>\n", '<script type="module">\nimport { startPlugin } from "./bridge.mjs";\n')
  .replace("/* plugin transport */", "await startPlugin()");
const scripts = [...html.matchAll(/<script(?: type="module")?>([\s\S]*?)<\/script>/g)]
  .map(([, source]) => `'sha256-${createHash("sha256").update(source).digest("base64")}'`).join(" ");
const csp = `default-src 'none'; script-src 'self' https://cdn.jsdelivr.net/npm/lightweight-charts@4.2.0/dist/lightweight-charts.standalone.production.js ${scripts}; connect-src 'self'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'`;
const modules = new Map(await Promise.all([
  ["/bridge.mjs", "./bridge.mjs"],
  ["/host.mjs", "../opportunities/panel/host-client.mjs"],
].map(async ([path, file]) => [path, await readFile(new URL(file, import.meta.url))])));

function send(res, status, value, type = "application/json; charset=utf-8") {
  if (res.destroyed) return;
  res.writeHead(status, { "Content-Type": type });
  res.end(type.startsWith("application/json") ? JSON.stringify(value) : value);
}

const live = new Map();
async function quotes(symbols) {
  const catalog = await core.catalog();
  if (symbols.some((symbol) => !catalog.has(symbol))) return null;
  const id = JSON.stringify([...symbols].sort());
  if (live.has(id)) return live.get(id);
  if (live.size >= 2) return null;
  const result = (async () => {
    const [funding, snapshot] = await Promise.all([
      core.funding(symbols).catch(() => []), core.snapshot(symbols).catch(() => []),
    ]);
    const bbo = await core.liveBbo(symbols, snapshot);
    return { bbo: [...bbo.values()], funding };
  })().finally(() => live.delete(id));
  live.set(id, result);
  return result;
}

async function serve(req, res) {
  const url = new URL(req.url, "http://localhost");
  res.setHeader("Cache-Control", "no-store");
  res.setHeader("X-Content-Type-Options", "nosniff");
  res.setHeader("Referrer-Policy", "no-referrer");
  res.setHeader("Access-Control-Allow-Origin", "null");
  if (req.method !== "GET") return send(res, 405, { error: "method_not_allowed" });
  if (url.pathname === "/healthz") return send(res, 200, { status: "ok" });
  if (url.pathname === "/") {
    res.setHeader("Content-Security-Policy", csp);
    return send(res, 200, html, "text/html; charset=utf-8");
  }
  if (modules.has(url.pathname)) return send(res, 200, modules.get(url.pathname), "text/javascript; charset=utf-8");
  if (url.pathname === "/api/catalog") {
    const query = (url.searchParams.get("q") ?? "").trim().toUpperCase();
    if (!query || query.length > 100) return send(res, 400, { error: "invalid_query" });
    const catalog = await core.catalog();
    const items = [...catalog.values()].filter((row) =>
      [row.instrument, row.name, row.base_asset].some((text) => text?.toUpperCase().includes(query))
      && ["spot", "contract"].includes(row.kind));
    return send(res, 200, items.slice(0, 80));
  }
  if (url.pathname === "/api/pair-quotes") {
    const symbols = url.searchParams.getAll("symbol");
    if (symbols.length !== 2 || symbols[0] === symbols[1]) return send(res, 400, { error: "invalid_pair" });
    const result = await quotes(symbols);
    return result ? send(res, 200, result) : send(res, 503, { error: "pair_unavailable" });
  }
  if (url.pathname === "/api/minute-candles") {
    const { symbol, from, to } = Object.fromEntries(url.searchParams);
    if (!symbol || !/^\d{1,16}$/.test(from ?? "") || !/^\d{1,16}$/.test(to ?? "")) {
      return send(res, 400, { error: "invalid_window" });
    }
    const catalog = await core.catalog();
    if (!catalog.has(symbol)) return send(res, 404, { error: "unknown_symbol" });
    const target = new URL(history);
    target.search = new URLSearchParams({ symbol, from, to, interval: "5m" });
    try {
      const response = await fetch(target, { redirect: "error", signal: AbortSignal.timeout(20_000) });
      if (response.ok) return send(res, 200, await response.json());
      await response.body?.cancel();
      return send(res, response.status, { error: "history_unavailable" });
    } catch {
      return send(res, 503, { error: "history_unavailable" });
    }
  }
  return send(res, 404, { error: "not_found" });
}

createServer((req, res) => {
  void serve(req, res).catch(() => send(res, 502, { error: "market_data_unavailable" }));
}).listen(port, "0.0.0.0");
