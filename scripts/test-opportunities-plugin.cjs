#!/usr/bin/env node

const assert = require("node:assert/strict");
const { chromium, handleApi, makeMockState, MARKETS, snapshotEvent, startStaticServer } = require("./test-ui-workflow.cjs");
const { listen, json, startDeno, servePanel } = require("./test-xsec-plugin.cjs");

const id = "opportunities";
const members = [MARKETS[2], MARKETS[3]];
const symbol = (m) => `${m.venue}:${m.market_type}:${m.instrument}`;
const symbols = members.map(symbol);
const side = (m, price) => ({
  venue: m.venue, marketId: symbol(m), nativeSymbol: m.instrument,
  comparisonBid: price - 1, comparisonAsk: price + 1, receivedAtMs: Date.now(),
});

async function run() {
  const staticUi = await startStaticServer();
  const state = makeMockState();
  const bearer = "arbitern_fixture";
  const sourceCalls = [];
  const coreCalls = [];
  const source = await listen((req, res) => {
    const url = new URL(req.url, "http://fixture");
    sourceCalls.push({ mode: url.searchParams.get("mode"), bearer: req.headers.authorization });
    json(res, url.searchParams.get("mode") === "price" ? {
      priceOpportunities: [{ id: "eth", asset: "ETH", long: side(members[0], 100), short: side(members[1], 110) }],
    } : { fundingOpportunities: [] });
  });
  const core = await listen((req, res) => {
    if (req.headers.authorization !== `Bearer ${bearer}`) return json(res, {}, 401);
    const url = new URL(req.url, "http://fixture");
    const path = url.pathname.split("/").pop();
    coreCalls.push({ path, symbols: url.searchParams.getAll("symbol") });
    if (path === "catalog") return json(res, { items: members.map((m) => ({ ...m, symbol: symbol(m) })), cursor: null });
    const data = {
      specs: { quote_asset: "USDT", trading_status: "trading" },
      snapshot: { bid_price: "999", ask_price: "1000" },
      funding: { interval_ns: "28800000000000", next_settlement_ns: null, rate: "0.001" },
    }[path];
    return json(res, { items: symbols.map((symbol) => ({ symbol, data, status: path === "snapshot" ? "fresh" : "available" })) });
  });
  let browser, deno;
  try {
    deno = await startDeno({ id, coreOrigin: core.origin, bearer });
    browser = await chromium.launch({ headless: true, executablePath: process.env.ARBITERN_TEST_BROWSER_PATH || undefined });
    const page = await browser.newPage();
    page.setDefaultTimeout(15_000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const registry = await servePanel(page, staticUi.origin, id, ["storage.get", "storage.set", "watch.add"]);
    await page.route(staticUi.origin + "/api/v1/**", (route) => {
      const requested = new URL(route.request().url()).pathname;
      if (requested === "/api/v1/plugin-registry") return route.fulfill({ json: [registry] });
      if (requested === `/api/v1/plugin-packages/${id}/panel`) {
        const { op, args } = route.request().postDataJSON();
        return deno.call(op, args).then((result) => route.fulfill({ json: result }));
      }
      return handleApi(route, state);
    });
    await page.routeWebSocket("**/api/v1/stream", (socket) => socket.send(snapshotEvent(state)));
    await page.goto(staticUi.origin);
    await page.getByRole("button", { name: "稍后设置" }).click();
    const tab = page.getByRole("tab", { name: registry.title, exact: true });
    await tab.click();
    const panel = page.frameLocator(`iframe[title="${registry.title}"]`);
    await panel.getByText("source not configured").waitFor();
    assert.equal(sourceCalls.length, 0);

    await deno.close();
    const configured = new URL("/boards", source.origin);
    deno = await startDeno({
      id, coreOrigin: core.origin, bearer, settings: { sourceUrl: configured.href }, net: [configured.host],
    });
    await panel.getByRole("button", { name: "ETH", exact: true }).click();
    const detail = panel.locator("aside");
    await detail.getByText("999 / 1000", { exact: true }).first().waitFor();
    assert.equal(await detail.getByText("999 / 1000", { exact: true }).count(), 2);
    assert.match(await detail.innerText(), /0\.1000% \/ 8h/);
    assert(sourceCalls.some(({ mode }) => mode === "price"));
    assert(sourceCalls.some(({ mode }) => mode === "funding"));
    assert(sourceCalls.every(({ bearer }) => bearer === undefined));
    assert(coreCalls.filter(({ path }) => ["snapshot", "funding"].includes(path)).every((call) =>
      JSON.stringify(call.symbols) === JSON.stringify(symbols)));

    const writes = () => state.mutations.filter(({ method, url }) => method === "POST" && url === "/api/v1/opportunities");
    await panel.getByRole("button", { name: "加入自選", exact: true }).click();
    const confirm = page.getByRole("alertdialog");
    await confirm.getByText(/ETHUSDT/).waitFor();
    assert.equal(writes().length, 0);
    await confirm.getByRole("button", { name: "确认加入自选" }).click();
    await panel.getByRole("button", { name: "已加入", exact: true }).waitFor();
    assert.deepEqual([symbol(writes()[0].body.first), symbol(writes()[0].body.second)], symbols);
    assert.deepEqual(errors, []);
    console.log("opportunities plugin source setting, local two-board feed, two-leg detail, and host watch confirmation passed");
  } finally {
    await browser?.close();
    await deno?.close();
    staticUi.server.close();
    core.server.close();
    source.server.close();
  }
}

run().catch((error) => { console.error(error); process.exitCode = 1; });
