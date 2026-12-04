#!/usr/bin/env node

// Cross-sectional monitor acceptance: the panel is served through the generated runtime route,
// while catalog and quote operations execute in the real Deno SDK process. Core and control-plane
// data remain deterministic local fixtures; no exchange or external panel origin is contacted.

const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { mkdtemp, readFile, rm, writeFile } = require("node:fs/promises");
const fs = require("node:fs");
const http = require("node:http");
const { tmpdir } = require("node:os");
const path = require("node:path");
const { pathToFileURL } = require("node:url");
const {
  chromium,
  handleApi,
  makeMockState,
  MARKETS,
  startStaticServer,
} = require("./test-ui-workflow.cjs");

const REPO_ROOT = path.resolve(__dirname, "..");
const SDK_ROOT = path.join(REPO_ROOT, "plugins", "sdk");
const DENO_FILE = process.env.ARBITERN_DENO_BIN
  ? path.resolve(process.env.ARBITERN_DENO_BIN)
  : "deno";

const symbol = (market) => `${market.venue}:${market.market_type}:${market.instrument}`;

async function listen(handler) {
  const server = http.createServer(handler);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return { server, origin: `http://127.0.0.1:${server.address().port}` };
}

function json(res, value, status = 200) {
  res.writeHead(status, { "Content-Type": "application/json; charset=utf-8" });
  res.end(JSON.stringify(value));
}

async function spawnDenoPlugin({ id = "xsec", coreOrigin, bearer, settings = {}, net = [], root = path.join(REPO_ROOT, "plugins", id) }) {
  const temp = await mkdtemp(path.join(tmpdir(), `arbitern-${id}-runtime-`));
  const data = path.join(temp, "data");
  const cache = path.join(temp, "cache");
  await fs.promises.mkdir(data, { recursive: true });
  await fs.promises.mkdir(cache, { recursive: true });
  const imports = path.join(cache, "imports.json");
  const launcher = path.join(cache, "launcher.ts");
  const sdk = pathToFileURL(path.join(SDK_ROOT, "plugin.ts")).href;
  const host = pathToFileURL(path.join(SDK_ROOT, "host.ts")).href;
  const main = pathToFileURL(path.join(root, "main.ts")).href;
  await writeFile(imports, JSON.stringify({ imports: { "arbitern:plugin": sdk } }));
  await writeFile(launcher, `import { run } from ${JSON.stringify(host)};\nimport plugin from ${JSON.stringify(main)};\nawait run(plugin);\n`);
  const coreHost = new URL(coreOrigin).host;
  const child = spawn(DENO_FILE, [
    "run", "--no-prompt", "--no-config", "--no-lock", "--no-remote", "--no-npm", "--deny-import",
    "--v8-flags=--max-old-space-size=128", `--allow-net=${[coreHost, ...net].join(",")}`, `--allow-read=${data}`,
    `--allow-write=${data}`, "--import-map", imports, launcher,
  ], {
    cwd: data,
    env: { PATH: process.env.PATH, DENO_DIR: cache, DENO_NO_UPDATE_CHECK: "1", NO_COLOR: "1" },
    stdio: ["pipe", "pipe", "pipe"],
  });
  const stderr = [];
  child.stderr.on("data", (chunk) => stderr.push(String(chunk)));
  let bytes = "";
  const frames = [];
  const waiters = [];
  const failWaiters = (error) => { while (waiters.length) waiters.shift().reject(error); };
  const push = (frame) => {
    const waiter = waiters.findIndex((candidate) => !candidate.filter || candidate.filter(frame));
    if (waiter < 0) frames.push(frame);
    else {
      const candidate = waiters.splice(waiter, 1)[0];
      candidate.resolve(frame);
    }
  };
  child.stdout.on("data", (chunk) => {
    bytes += String(chunk);
    let newline;
    while ((newline = bytes.indexOf("\n")) >= 0) {
      const line = bytes.slice(0, newline);
      bytes = bytes.slice(newline + 1);
      try { push(JSON.parse(line)); } catch (error) { failWaiters(error); }
    }
  });
  child.on("exit", (code, signal) => failWaiters(new Error(`Deno exited (${code ?? signal})`)));
  const next = (filter) => {
    const index = frames.findIndex((frame) => !filter || filter(frame));
    if (index >= 0) return Promise.resolve(frames.splice(index, 1)[0]);
    return new Promise((resolve, reject) => waiters.push({ filter, resolve, reject }));
  };
  const send = (frame) => new Promise((resolve, reject) => child.stdin.write(`${JSON.stringify(frame)}\n`, (error) => error ? reject(error) : resolve()));
  const nextResult = async () => {
    while (true) {
      const frame = await next();
      if (frame.type !== "log") return frame;
    }
  };
  await once(child, "spawn");
  await send({ type: "start", baseUrl: coreOrigin, bearer, settings });
  const ready = await nextResult();
  assert.equal(ready.type, "ready", stderr.join(""));
  let serial = Promise.resolve();
  const call = (op, args) => {
    const result = serial.then(async () => {
      await send({ type: "panel", op, args: args ?? null });
      const frame = await nextResult();
      if (!frame.ok) throw new Error(frame.result?.code || "plugin operation failed");
      return frame.result;
    });
    serial = result.catch(() => undefined);
    return result;
  };
  const stop = async () => {
    if (child.exitCode === null) {
      await send({ type: "stop" }).catch(() => undefined);
      await Promise.race([once(child, "exit"), new Promise((resolve) => setTimeout(resolve, 1_000))]);
    }
    if (child.exitCode === null) child.kill();
    await rm(temp, { recursive: true, force: true });
  };
  return { child, stderr, call, stop, close: stop };
}

async function routePanelAssets(page, origin, id, panelRoot) {
  await page.route(`${origin}/plugin-panels/${id}/**`, async (route) => {
    const requestPath = new URL(route.request().url()).pathname;
    const prefix = `/plugin-panels/${id}/`;
    const relative = requestPath.startsWith(prefix) ? requestPath.slice(prefix.length) : "";
    const file = path.join(panelRoot, relative);
    if (!relative || path.relative(panelRoot, file).startsWith("..")) {
      await route.fulfill({ status: 404, body: "not found" });
      return;
    }
    try {
      const body = await readFile(file);
      const type = relative.endsWith(".html") ? "text/html; charset=utf-8"
        : relative.endsWith(".css") ? "text/css; charset=utf-8"
        : relative.endsWith(".js") || relative.endsWith(".mjs") ? "text/javascript; charset=utf-8" : "application/octet-stream";
      const headers = {
        "content-type": type,
        "access-control-allow-origin": "null",
        "cache-control": "no-store",
        "x-content-type-options": "nosniff",
        "content-security-policy": "sandbox allow-scripts; default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'",
        "referrer-policy": "no-referrer",
      };
      await route.fulfill({ status: 200, headers, body });
    } catch {
      await route.fulfill({ status: 404, body: "not found" });
    }
  });
}

async function servePanel(page, origin, id = "xsec", hostOperations = []) {
  const packageRoot = path.join(REPO_ROOT, "plugins", "bundled", id);
  const panelRoot = path.join(packageRoot, "panel");
  assert(fs.existsSync(path.join(panelRoot, "index.html")), "run npm --prefix web/control-ui run build:plugins first");
  await routePanelAssets(page, origin, id, panelRoot);
  const manifest = JSON.parse(await readFile(path.join(packageRoot, "plugin.json"), "utf8"));
  return {
    id,
    version: manifest.version,
    title: manifest.title,
    entry: `/plugin-panels/${id}/index.html`,
    capabilities: manifest.panel?.operations ?? [],
    hostOperations,
  };
}

function quoteRows(symbols, stale) {
  const receivedAt = Date.now() * 1e6;
  return {
    bbo: symbols.map((symbol, index) => ({
      symbol, status: stale && index === 0 ? "stale" : "fresh",
      data: { bid_price: "100", ask_price: "101", received_at_ns: receivedAt },
    })),
    funding: symbols.map((symbol, index) => ({
      symbol, status: "available", data: { rate: index === 0 ? "0.001" : "0.002", interval_ns: "28800000000000" },
    })),
  };
}

async function run() {
  const staticUi = await startStaticServer();
  const members = [MARKETS[0], MARKETS[6], MARKETS[7]];
  const group = { id: "p4d", name: "Acceptance group", members };
  const state = makeMockState();
  state.opportunities = [];
  state.xsecActive = true;
  const clock = Date.now();
  state.xsecMoveAt = clock - 15 * 60_000;
  const bearer = "arbitern_" + "a".repeat(43);
  const coreErrors = [];
  const leases = [];
  const quoteCalls = [];
  const allCatalog = MARKETS.map((market) => ({ ...market, symbol: symbol(market), trading_status: "active" }));
  const core = await listen((req, res) => {
    void (async () => {
      assert.equal(req.headers.authorization, `Bearer ${bearer}`);
      const url = new URL(req.url, "http://fixture");
      if (url.pathname === "/api/core/v1/catalog") {
        const query = (url.searchParams.get("q") || "").toUpperCase();
        const items = allCatalog.filter((row) => !query || [row.instrument, row.name, row.base_asset].some((value) => value.toUpperCase().includes(query)));
        json(res, { version: 1, total: items.length, items: items.slice(0, Number(url.searchParams.get("limit") || 80)), cursor: null });
        return;
      }
      const symbols = url.searchParams.getAll("symbol");
      assert.equal(new Set(symbols).size, 2);
      assert(symbols.every((value) => allCatalog.some((row) => row.symbol === value)), `unknown symbols: ${symbols}`);
      if (url.pathname.endsWith("/snapshot")) {
        quoteCalls.push(symbols);
        json(res, { items: quoteRows(symbols, state.xsecStale === true).bbo });
      } else if (url.pathname.endsWith("/funding")) {
        json(res, { items: quoteRows(symbols, false).funding });
      } else {
        json(res, { error: { code: "not_found" } }, 404);
      }
    })().catch((error) => { coreErrors.push(error); json(res, { error: { code: "fixture_failure" } }, 500); });
  });
  core.server.on("upgrade", (req, socket) => {
    try {
      assert.equal(req.headers.authorization, `Bearer ${bearer}`);
      assert.equal(new URL(req.url, core.origin).pathname, "/api/core/v1/markets/stream");
      leases.push({ path: req.url, auth: req.headers.authorization });
      socket.end("HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\n\r\n");
    } catch (error) {
      coreErrors.push(error);
      socket.destroy();
    }
  });
  const plugin = await spawnDenoPlugin({ coreOrigin: core.origin, bearer });
  let browser;
  try {
    browser = await chromium.launch({ headless: true, executablePath: process.env.ARBITERN_TEST_BROWSER_PATH || undefined });
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
    page.setDefaultTimeout(15_000);
    const errors = [];
    page.on("pageerror", (error) => {
      if (error.name === "SecurityError" && error.message.includes("serviceWorker") && error.message.includes("sandboxed")) return;
      errors.push(error);
    });
    await page.clock.setFixedTime(clock);
    await page.addInitScript((value) => {
      if (window !== window.top || localStorage.getItem("arbitern.plugin.xsec")) return;
      localStorage.setItem("arbitern.plugin.xsec", JSON.stringify([
        ["groups", JSON.stringify(value)], ["prefs", "{}"],
      ]));
      localStorage.removeItem("arbitern.wb.xsec-groups");
      localStorage.removeItem("arbitern.wb.xsec-selected");
    }, { groups: [group], selected: group.id });
    await page.route(staticUi.origin + "/api/v1/**", (route) => handleApi(route, state));
    const registry = await servePanel(page, staticUi.origin, "xsec", ["storage.get", "storage.set", "watch.status", "watch.open", "watch.add", "xsec.candles"]);
    await page.route(staticUi.origin + "/api/v1/plugin-registry", (route) => route.fulfill({ json: [registry] }));
    await page.route(staticUi.origin + "/api/v1/plugin-packages/xsec/panel", async (route) => {
      const request = route.request().postDataJSON();
      const result = await plugin.call(request.op, request.args);
      await route.fulfill({ status: 200, headers: { "content-type": "application/json" }, body: JSON.stringify(result) });
    });
    await page.goto(staticUi.origin);
    await page.getByRole("button", { name: "稍后设置" }).click();
    const pluginTab = page.getByRole("tab", { name: "截面比值监控", exact: true });
    await pluginTab.click();
    const panel = page.frameLocator('iframe[title="截面比值监控"]');
    const readouts = async () => {
      await panel.locator("#status").filter({ hasText: "已更新" }).waitFor();
      await panel.locator("#valBody").getByText(/资金费（卖腿收/).waitFor();
      const ranking = await panel.locator(".prow").allTextContents();
      const charts = panel.locator(".cchart");
      assert.equal(await charts.count(), 2);
      for (let index = 0; index < 2; index++) assert((await charts.nth(index).locator("canvas").count()) >= 1);
      const costFunding = await panel.locator("#valBody").innerText();
      assert.match(costFunding, /盘口 1\.99%/);
      await panel.locator("#tabHold").click();
      return { ranking, costFunding, regression: await panel.locator("#pairHold").innerText() };
    };
    await panel.locator(".ghead").filter({ hasText: group.name }).click();
    const baseline = await readouts();
    const writes = () => state.mutations.filter((mutation) => mutation.method === "POST" && mutation.url === "/api/v1/opportunities");
    await panel.locator('button[data-act="add"]').click();
    const confirm = page.getByRole("alertdialog");
    await confirm.waitFor();
    await confirm.getByRole("button", { name: "确认加入自选" }).click();
    await panel.locator('button[data-act="open"]').waitFor();
    assert.equal(writes().length, 1);
    assert(Number(writes()[0].body.regression_ratio) > 0);
    assert(quoteCalls.length >= 1);
    assert(state.minuteRequests.some((request) => request.interval === "5m"));

    await page.getByRole("button", { name: "切换深浅主题" }).click();
    await panel.locator('html[data-theme="light"]').waitFor({ state: "attached" });
    await panel.locator('#ivSw button[data-iv="15"]').click();
    state.xsecStale = true;
    await panel.locator('button[data-act="open"]').waitFor();
    const beforeSwitch = quoteCalls.at(-1);
    // Changing pairs clears the displayed books immediately. Wait for the actual
    // quote response, which follows the Deno lease attempt, before checking it.
    const switchedQuotes = page.waitForResponse((response) => {
      const request = response.request();
      if (new URL(request.url()).pathname !== "/api/v1/plugin-packages/xsec/panel" || request.method() !== "POST") return false;
      const { op, args } = request.postDataJSON();
      return op === "pair-quotes" && JSON.stringify(args.symbols) !== JSON.stringify(beforeSwitch);
    });
    await panel.locator(".prow:not(.sel)").first().click();
    const staleQuotes = await (await switchedQuotes).json();
    assert(staleQuotes.bbo.some((row) => row.status === "stale"));
    await panel.locator("#valBody").getByText(/某条腿没有最新报价/).waitFor();
    assert.match(await panel.locator("#valBody").innerText(), /手续费 0\.20%/);
    assert.equal(await panel.locator("#valBody").getByText(/资金费（卖腿收/).count(), 0);
    // The fallback panel can render while the selected pair's quote request is still pending.
    const leaseDeadline = Date.now() + 5_000;
    while (!leases.length && Date.now() < leaseDeadline) {
      await page.waitForTimeout(25);
    }
    assert(leases.some((lease) => lease.auth === `Bearer ${bearer}` && lease.path === "/api/core/v1/markets/stream"));
    await panel.locator('button[data-act="add"]').click();
    const secondConfirm = page.getByRole("alertdialog");
    await secondConfirm.getByRole("button", { name: "确认加入自选" }).click();
    await panel.locator('button[data-act="open"]').waitFor();
    assert.equal(writes().length, 2);
    assert(Number(writes()[1].body.regression_ratio) > 0);
    assert.notDeepEqual(quoteCalls.at(-1), beforeSwitch);

    await panel.locator("#editGroup").click();
    await panel.getByLabel("组名").fill("Isolated group");
    await panel.locator("#plugin-members").getByRole("button", { name: /XAU/ }).click();
    await panel.getByLabel("搜索品种").fill("XAU");
    await panel.locator("#plugin-results").getByRole("button", { name: /XAU.*usdm_futures/ }).click();
    await panel.getByRole("button", { name: "保存", exact: true }).click();
    await panel.locator("#groupSel option").filter({ hasText: "Isolated group" }).waitFor({ state: "attached" });
    assert.match(await page.evaluate(() => localStorage.getItem("arbitern.plugin.xsec")), /Isolated group/);

    state.xsecHistoryUnavailable = true;
    state.uiLanguage = "en";
    await page.reload();
    await page.getByRole("button", { name: "Set up later" }).click();
    await page.getByRole("tab", { name: "截面比值监控", exact: true }).click();
    const reloaded = page.frameLocator('iframe[title="截面比值监控"]');
    await reloaded.locator("#status").getByText("Candle history unavailable").waitFor();
    assert.equal(await reloaded.locator("html").getAttribute("lang"), "en");
    await reloaded.locator('html[data-theme="light"]').waitFor({ state: "attached" });
    await reloaded.locator("#groupSel option").filter({ hasText: "Isolated group" }).waitFor({ state: "attached" });
    await page.getByRole("tab", { name: /^Watchlist/ }).click();
    assert.equal(await page.getByRole("tab", { name: /^Watchlist/ }).getAttribute("aria-selected"), "true");
    assert.deepEqual(errors, []);
    assert.deepEqual(coreErrors, []);
    console.log("xsec Deno package, Core operations, panel assets, selected-pair quotes, lease fallback, watch confirmation, groups, and history outage passed");
  } finally {
    await browser?.close();
    await plugin.stop();
    staticUi.server.close();
    core.server.close();
  }
}

module.exports = {
  listen,
  json,
  startDeno: spawnDenoPlugin,
  servePanel,
};
if (require.main === module) run().catch((error) => { console.error(error); process.exitCode = 1; });
