#!/usr/bin/env node
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { mkdtemp, rm, writeFile } = require("node:fs/promises");
const http = require("node:http");
const { tmpdir } = require("node:os");
const path = require("node:path");
const { chromium, handleApi, makeMockState, MARKETS, snapshotEvent, startStaticServer } = require("./test-ui-workflow.cjs");

const chartUrl = "https://cdn.jsdelivr.net/npm/lightweight-charts@4.2.0/dist/lightweight-charts.standalone.production.js";
const chartRecorder = `
  window.LightweightCharts = { createChart(box) {
    const noop = () => {};
    const time = { subscribeVisibleTimeRangeChange: noop, setVisibleRange: noop,
      logicalToCoordinate: i => i, options: () => ({}), height: () => 20 };
    return { timeScale: () => time, priceScale: () => ({width: () => 20}),
      subscribeCrosshairMove: noop, applyOptions: noop, remove: noop,
      addCandlestickSeries: () => ({ applyOptions: noop, setData: rows => { box.setAttribute("data-fixture-bars", JSON.stringify(rows)); } }) };
  } };
`;

const symbol = (m) => `${m.venue}:${m.market_type}:${m.instrument}`;
async function listen(handler) {
  const server = http.createServer(handler);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return { server, origin: `http://127.0.0.1:${server.address().port}` };
}
function json(res, value, status = 200) {
  res.writeHead(status, { "Content-Type": "application/json" });
  res.end(JSON.stringify(value));
}
function assertResponse(pathname, query, state) {
  const url = new URL(pathname, "http://fixture");
  url.search = query;
  return new Promise((resolve, reject) => {
    handleApi({
      request: () => ({ method: () => "GET", url: () => url.href }),
      fulfill: ({ body }) => resolve(JSON.parse(body)),
    }, state).catch(reject);
  });
}

async function run() {
  const staticUi = await startStaticServer();
  const members = [MARKETS[0], MARKETS[6], MARKETS[7]];
  const group = { id: "p4d", name: "Parity group", members };
  const state = makeMockState();
  state.xsecActive = true;
  const clock = Date.now();
  state.xsecMoveAt = clock - 15 * 60_000;
  const bearer = "arbitern_" + "a".repeat(43);
  const upstreamErrors = [];
  const leases = [];
  const quoteCalls = [];
  let historyRequests = 0;
  const history = await listen((req, res) => {
    void (async () => {
      assert.equal(req.headers.authorization, undefined);
      assert.equal(req.headers.cookie, undefined);
      const url = new URL(req.url, "http://fixture");
      assert.equal(url.pathname, "/api/v1/markets/minute-candles");
      const market = members.find((m) => symbol(m) === url.searchParams.get("symbol"));
      assert(market);
      assert.equal(url.searchParams.get("interval"), "5m");
      historyRequests++;
      const query = { ...Object.fromEntries(url.searchParams), market: "binance-futures", pair: market.instrument };
      delete query.symbol;
      json(res, await assertResponse(url.pathname, new URLSearchParams(query), state));
    })().catch((error) => { upstreamErrors.push(error); json(res, {}, 500); });
  });
  const core = await listen((req, res) => {
    void (async () => {
      assert.equal(req.headers.authorization, "Bearer " + bearer);
      const url = new URL(req.url, "http://fixture");
      if (url.pathname === "/api/core/v1/catalog") {
        json(res, { items: members.map((m) => ({ ...m, symbol: symbol(m) })), cursor: null });
        return;
      }
      const symbols = url.searchParams.getAll("symbol");
      assert.equal(new Set(symbols).size, 2);
      assert(symbols.every((s) => members.some((m) => symbol(m) === s)));
      const result = await assertResponse("/api/v1/markets/pair-quotes", url.searchParams, state);
      if (url.pathname.endsWith("/snapshot")) {
        quoteCalls.push(symbols);
        json(res, { items: result.bbo });
      } else if (url.pathname.endsWith("/funding")) json(res, { items: result.funding });
      else throw new Error("Unexpected Core path " + url.pathname);
    })().catch((error) => { upstreamErrors.push(error); json(res, {}, 500); });
  });
  core.server.on("upgrade", (req, socket) => {
    leases.push({ path: req.url, auth: req.headers.authorization });
    socket.end("HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\n\r\n");
  });
  const reserve = await listen();
  const port = reserve.server.address().port;
  await new Promise((resolve) => reserve.server.close(resolve));
  const pluginOrigin = `http://localhost:${port}`;
  const entry = pluginOrigin + "/";
  const temp = await mkdtemp(path.join(tmpdir(), "arbitern-xsec-test-"));
  const bearerFile = path.join(temp, "fixture-bearer");
  await writeFile(bearerFile, bearer, { mode: 0o600 });
  const child = spawn(process.execPath, ["plugins/xsec/server.mjs"], {
    env: { ...process.env, PORT: String(port), XSEC_BEARER_FILE: bearerFile,
      ARBITERN_CORE_ORIGIN: core.origin, ARBITERN_HISTORY_ORIGIN: history.origin },
    stdio: "inherit",
  });
  let browser;
  try {
    for (let attempt = 0; ; attempt++) {
      try { if ((await fetch(entry + "healthz")).ok) break; } catch { /* starting */ }
      assert(attempt < 60 && child.exitCode === null, "xsec service failed to start");
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
    browser = await chromium.launch({ headless: true, executablePath: process.env.ARBITERN_TEST_BROWSER_PATH || undefined });
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
    page.setDefaultTimeout(15_000);
    const errors = [];
    page.on("pageerror", (error) => {
      // Playwright's serviceWorkers:block init script probes the opaque iframe.
      if (error.name === "SecurityError" && error.message.includes("'serviceWorker' property")
          && error.message.includes("sandboxed")) return;
      errors.push(error);
    });
    await page.clock.setFixedTime(clock);
    await page.addInitScript((group) => {
      if (location.hostname !== "127.0.0.1" || localStorage.getItem("arbitern.wb.xsec-groups")) return;
      localStorage.setItem("arbitern.wb.xsec-groups", JSON.stringify([group]));
      localStorage.setItem("arbitern.wb.xsec-selected", JSON.stringify(group.id));
      localStorage.setItem("xsec.view", "group");
    }, group);
    await page.context().route((url) => url.href === chartUrl, (route) => route.fulfill({ contentType: "application/javascript", body: chartRecorder }));
    const registry = require("../plugins/xsec/registry.json").find((m) => m.id === "xsec");
    await page.route(staticUi.origin + "/plugins/registry.json", (route) => route.fulfill({ json: [{ ...registry, entry }] }));
    await page.route(staticUi.origin + "/api/v1/**", (route) => handleApi(route, state));
    await page.routeWebSocket("**/api/v1/stream", (socket) => {
      state.websocketRoutes.add(socket);
      socket.send(snapshotEvent(state));
    });

    await page.goto(staticUi.origin);
    await page.getByRole("button", { name: "稍后设置" }).click();
    await page.getByRole("tab", { name: "进阶机会", exact: true }).click();
    const builtIn = page.frameLocator('iframe[title="截面价差监控"]');
    const readouts = async (frame) => {
      await frame.locator("#status").filter({ hasText: "已更新" }).waitFor();
      await frame.locator("#valBody").getByText(/资金费（卖腿收/).waitFor();
      const ranking = await frame.locator(".prow").allTextContents();
      const candles = await frame.locator(".cchart").evaluateAll((charts) => charts.map((c) => JSON.parse(c.getAttribute("data-fixture-bars") || "null")));
      assert.equal(candles.length, 2);
      assert(candles.every((rows) => rows?.length > 100), "both candle series should receive fixture data");
      const costFunding = await frame.locator("#valBody").innerText();
      assert.match(costFunding, /盘口 1\.99%/);
      await frame.locator("#tabHold").click();
      return { ranking, candles, costFunding, regression: await frame.locator("#pairHold").innerText() };
    };
    await readouts(builtIn);
    const writes = () => state.mutations.filter((mutation) => mutation.method === "POST" && mutation.url === "/api/v1/opportunities");
    await builtIn.locator('button[data-act="add"]').click();
    await page.waitForFunction(() => document.querySelector("iframe")?.contentDocument?.querySelector('button[data-act="open"]'));
    assert.equal(writes().length, 1);
    const builtInAnchor = writes()[0].body.regression_ratio;
    assert(Number(builtInAnchor) > 0);
    const baseline = await readouts(builtIn);

    const pluginTab = page.getByRole("tab", { name: registry.title });
    await pluginTab.click();
    const panel = page.frameLocator(`iframe[title="${registry.title}"]`);
    await panel.locator(".ghead").filter({ hasText: group.name }).click();
    await panel.locator('button[data-act="open"]').waitFor();
    const pluginReadouts = await readouts(panel);
    assert.deepEqual(pluginReadouts, baseline);
    assert.match(await panel.locator(".prow.sel .intag").innerText(), /[%]/);
    assert(quoteCalls.length >= 1 && historyRequests > 0);
    assert.equal(leases.length, 0);

    await page.getByRole("button", { name: "切换深浅主题" }).click();
    await panel.locator('html[data-theme="light"]').waitFor({ state: "attached" });
    await panel.locator('#ivSw button[data-iv="15"]').click();
    await panel.locator('button[data-act="open"]').click();
    await page.getByRole("tab", { name: /^自选/ }).and(page.locator('[aria-selected="true"]')).waitFor();
    assert.equal(writes().length, 1);

    state.xsecStale = true;
    await pluginTab.click();
    await panel.locator('button[data-act="open"]').waitFor();
    await panel.locator('#ivSw button[data-iv="15"].on').waitFor();
    const beforeSwitch = quoteCalls.at(-1);
    await panel.locator(".prow:not(.sel)").first().click();
    await panel.locator("#valBody").getByText(/某条腿没有最新报价/).waitFor();
    assert.match(await panel.locator("#valBody").innerText(), /手续费 0\.20%/);
    assert.equal(await panel.locator("#valBody").getByText(/资金费（卖腿收/).count(), 0);
    assert(leases.some((lease) => lease.auth === "Bearer " + bearer && lease.path === "/api/core/v1/markets/stream"));
    await panel.locator('button[data-act="add"]').click();
    const confirm = page.getByRole("alertdialog");
    await confirm.waitFor();
    assert.equal(writes().length, 1);
    await confirm.getByRole("button", { name: "确认加入自选" }).click();
    await panel.locator('button[data-act="open"]').waitFor();
    assert.equal(writes().length, 2);
    assert(Number(writes()[1].body.regression_ratio) > 0);
    assert.notDeepEqual(quoteCalls.at(-1), beforeSwitch);
    assert.deepEqual([symbol(writes()[1].body.first), symbol(writes()[1].body.second)].sort(), quoteCalls.at(-1));

    await panel.locator("#editGroup").click();
    await panel.getByLabel("组名").fill("Isolated group");
    await panel.locator("#plugin-members").getByRole("button", { name: /XAU/ }).click();
    await panel.getByLabel("搜索品种").fill("XAU");
    await panel.locator("#plugin-results").getByRole("button", { name: /XAU/ }).click();
    await panel.getByRole("button", { name: "保存", exact: true }).click();
    await panel.locator("#groupSel option").filter({ hasText: "Isolated group" }).waitFor({ state: "attached" });
    assert.match(await page.evaluate(() => localStorage.getItem("arbitern.wb.xsec-groups")), /Parity group/);

    await new Promise((resolve) => { history.server.close(resolve); history.server.closeAllConnections(); });
    state.uiLanguage = "en";
    await page.reload();
    await page.getByRole("button", { name: "Set up later" }).click();
    await pluginTab.click();
    await panel.locator("#status").getByText("Candle history unavailable").waitFor();
    const language = await panel.locator("html").getAttribute("lang");
    assert.equal(language, "en");
    await panel.locator('html[data-theme="light"]').waitFor({ state: "attached" });
    await panel.locator("#groupSel option").filter({ hasText: "Isolated group" }).waitFor({ state: "attached" });
    const watchlist = page.getByRole("tab", { name: /^Watchlist/ });
    await watchlist.click();
    assert.equal(await watchlist.getAttribute("aria-selected"), "true");
    assert.deepEqual(errors, []);
    assert.deepEqual(upstreamErrors, []);
    console.log("xsec plugin parity, selected-pair quotes, watch confirmation, appearance, isolated groups, and history outage passed");
  } finally {
    await browser?.close();
    const exited = child.exitCode === null ? once(child, "exit") : null;
    child.kill();
    await exited;
    staticUi.server.close();
    core.server.close();
    history.server.close();
    await rm(temp, { recursive: true, force: true });
  }
}

run().catch((error) => { console.error(error); process.exitCode = 1; });
