#!/usr/bin/env node

// Browser-level Astro import contract check.  The parser tests cover source
// conversion; this script proves the real import modal resolves catalog/account
// identities and submits the resulting Hedging request.

const assert = require("node:assert/strict");
const path = require("node:path");
const {
  DEFAULT_TIMEOUT,
  chromium,
  handleApi,
  makeMockState,
  snapshotEvent,
  startStaticServer,
} = require(path.join(__dirname, "test-ui-workflow.cjs"));

const EXPECTED = {
  SF: { long: "binance-spot", short: "okx-futures", stop_loss: "-200", ab_first: "long", kind: ["spot", "contract"] },
  FF: { long: "binance-futures", short: "okx-futures", stop_loss: "-200", ab_first: null, kind: ["contract", "contract"] },
  FS: { long: "binance-futures", short: "okx-spot", stop_loss: "-200", ab_first: null, kind: ["contract", "spot"] },
  SS: { long: "binance-spot", short: "okx-spot", stop_loss: "-200", ab_first: "long", kind: ["spot", "spot"] },
  SR: { long: "binance-spot", short: "okx-futures", stop_loss: "3", ab_first: null, kind: ["spot", "contract"], ratio: "1" },
  FR: { long: "binance-futures", short: "okx-futures", stop_loss: "3", ab_first: null, kind: ["contract", "contract"], ratio: "2" },
};

const COMMON = {
  buyEx: "binance",
  sellEx: "okx",
  maxTradeUSDT: 500,
  minNotional: 50,
  maxNotional: 100,
  leverage: 2,
  rateMultiply: "1",
  startTime: 0,
  status: false,
  disableOpen: true,
  disableClose: true,
  fullToDisableOpen: false,
  preventAutoDelete: false,
  aMaxPos: 0,
  bMaxPos: 0,
  usdcNoTrade: false,
};

function importConfig(type) {
  const ratio = type === "SR" || type === "FR";
  const normal = !ratio;
  const config = {
    ...COMMON,
    type,
    name: ratio ? "BTC-ETH" : "BTCUSDT",
    openPosition: ratio ? 1 : 2,
    closePosition: ratio ? 2 : 1,
    stopLoss: ratio ? 3 : -2,
    abFirst: type === "SF" || type === "SS" ? "a" : "",
    ...(type === "FF" ? { aMarketSymbol: "BTCUSDT", bMarketSymbol: "ETH-USDT-SWAP" } : {}),
    ...(type === "SR" ? {} : {}),
    ...(type === "FR" ? { aMarketSymbol: "BTCUSDT", bMarketSymbol: "ETH-USDT-SWAP", positionValueRatio: 2 } : {}),
  };
  if (type === "SR") config.positionValueRatio = 1;
  if (normal && type === "SS") config.leverage = 1;
  return config;
}

async function waitFor(predicate, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}`);
}

async function assertVisible(locator, description) {
  await locator.waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT })
    .catch((error) => assert.fail(`${description} should be visible: ${error.message}`));
}

async function run() {
  const { server, origin } = await startStaticServer();
  const state = makeMockState();
  state.hedgings = [];
  const pageErrors = [];
  const httpErrors = [];
  const failedRequests = [];
  const externalRequests = [];
  const unexpectedWebsockets = [];
  let browser;
  let context;
  let page;
  try {
    browser = await chromium.launch({ headless: true });
    context = await browser.newContext({ baseURL: origin, serviceWorkers: "block", viewport: { width: 1440, height: 900 } });
    page = await context.newPage();
    await page.clock.install();
    page.setDefaultTimeout(DEFAULT_TIMEOUT);
    page.on("pageerror", (error) => pageErrors.push(String(error.stack || error)));
    page.on("response", (response) => {
      if (response.status() >= 400) httpErrors.push(`${response.status()} ${response.url()}`);
    });
    page.on("requestfailed", (request) => failedRequests.push(`${request.method()} ${request.url()} · ${request.failure()?.errorText || "failed"}`));
    await page.route("**/*", async (route) => {
      const requestUrl = new URL(route.request().url());
      if (requestUrl.origin !== origin) {
        externalRequests.push(route.request().url());
        await route.abort();
        return;
      }
      if (!requestUrl.pathname.startsWith("/api/v1/")) {
        await route.continue();
        return;
      }
      try {
        await handleApi(route, state);
      } catch (error) {
        await route.abort().catch(() => {});
        throw error;
      }
    });
    const expectedWebSocketHost = new URL(origin).host;
    await context.routeWebSocket(() => true, async (websocket) => {
      const websocketUrl = new URL(websocket.url());
      if (websocketUrl.host !== expectedWebSocketHost || websocketUrl.pathname !== "/api/v1/stream") {
        unexpectedWebsockets.push(websocket.url());
        await websocket.close({ code: 1008, reason: "unexpected websocket" });
        return;
      }
      state.websocketRoutes.add(websocket);
      websocket.onClose(() => state.websocketRoutes.delete(websocket));
      websocket.send(snapshotEvent(state));
    });

    await page.goto(`${origin}/#trading`, { waitUntil: "domcontentloaded" });
    await assertVisible(page.getByText("增强账户安全", { exact: true }), "optional TOTP offer");
    await page.getByRole("button", { name: "稍后设置" }).click();
    await assertVisible(page.getByRole("button", { name: "导入策略", exact: true }), "Astro import entry");

    const writesBefore = state.mutations.length;
    const submitted = [];
    for (const type of Object.keys(EXPECTED)) {
      const config = importConfig(type);
      const expectedName = ["FF", "FR", "SR"].includes(type) ? "BTC - ETH" : "BTC";
      await page.getByRole("button", { name: "导入策略", exact: true }).click();
      const form = page.locator(".config-form--creator");
      const text = form.getByRole("textbox", { name: "Astro 配置", exact: true });
      await text.fill(JSON.stringify(config));
      await form.getByRole("button", { name: "导入并创建", exact: true }).click();
      try {
        await waitFor(() => state.mutations.some((item) => item.method === "POST"
          && item.url === "/api/v1/hedgings" && item.body.name === expectedName
          && !submitted.includes(item)), `${type} create request`);
      } catch (error) {
        throw new Error(`${error.message}; mutations=${JSON.stringify(state.mutations)}; catalog=${JSON.stringify(state.catalogRequests)}`);
      }
      const mutation = state.mutations.find((item) => item.method === "POST"
        && item.url === "/api/v1/hedgings" && item.body.name === expectedName
        && !submitted.includes(item));
      submitted.push(mutation);
      const expected = EXPECTED[type];
      assert.equal(mutation.body.long.market, expected.long, `${type} long market_type`);
      assert.equal(mutation.body.short.market, expected.short, `${type} short market_type`);
      assert.equal(mutation.body.enabled, false, `${type} status`);
      assert.equal(mutation.body.card_options.rate_multiply, "1", `${type} ignores source display multiplier`);
      assert.equal(mutation.body.disable_open, true, `${type} disable_open`);
      assert.equal(mutation.body.disable_close, true, `${type} disable_close`);
      assert.equal(mutation.body.stop_loss, expected.stop_loss, `${type} stop_loss`);
      assert.equal(mutation.body.ab_first, expected.ab_first, `${type} ab_first`);
      if (type === "FR") {
        assert.equal(mutation.body.position_ladder, null, "FR import must clear unsupported position ladders");
        assert.equal(mutation.body.futures_ratio.position_value_ratio, "2", "FR import must preserve the non-one position value ratio");
      }
      const card = state.hedgings.at(-1);
      assert.equal(card.hedging.scale, 1, `${type} default scale`);
      assert.equal(card.hedging.status, "disabled", `${type} persisted status`);
      assert.deepEqual(card.hedging.long.market === "binance-spot" || card.hedging.long.market === "binance-futures"
        ? [card.hedging.long.market.endsWith("spot") ? "spot" : "contract", card.hedging.short.market.endsWith("spot") ? "spot" : "contract"]
        : [], expected.kind, `${type} persisted market kinds`);
      if (expected.ratio) assert.equal(mutation.body.futures_ratio.position_value_ratio, expected.ratio, `${type} scale ratio`);
      await form.waitFor({ state: "hidden" });
    }

    assert.equal(submitted.length, 6);
    assert.equal(state.mutations.length, writesBefore + 6);
    for (const [type, expected] of Object.entries(EXPECTED)) {
      assert(state.catalogRequests.some((request) => request.venue === "binance" && request.kind === expected.kind[0]), `${type} Binance catalog kind`);
      assert(state.catalogRequests.some((request) => request.venue === "okx" && request.kind === expected.kind[1]), `${type} OKX catalog kind`);
    }
    assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
    await page.screenshot({ path: "/tmp/arbitern-astro-import-ui.png", fullPage: false });
    console.log(JSON.stringify({
      ok: true,
      check: "Astro UI imports SF FF FS SS SR FR with resolved market kinds and execution controls",
      writes: submitted.map((item) => ({ name: item.body.name, long: item.body.long.market, short: item.body.short.market })),
      screenshot: "/tmp/arbitern-astro-import-ui.png",
    }, null, 2));
  } finally {
    await context?.close().catch(() => {});
    await browser?.close().catch(() => {});
    await new Promise((resolve) => server.close(resolve));
  }
}

run().catch((error) => {
  console.error(JSON.stringify({ ok: false, error: String(error.stack || error) }, null, 2));
  process.exitCode = 1;
});
