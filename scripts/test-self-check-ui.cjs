#!/usr/bin/env node

// Isolated browser smoke test for the SC1 self-check settings panel.
// The production build is served locally; all control API and WebSocket calls
// are mocked so this never touches an exchange or a real control service.

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const {
  chromium,
  handleApi,
  makeMockState,
  snapshotEvent,
  startStaticServer,
} = require("./test-ui-workflow.cjs");

const REPORT_DIR = process.env.ARBITERN_PLAYWRIGHT_REPORT_DIR || path.join(__dirname, "..", "target", "playwright-reports");
const SCREENSHOT_PATH = path.join(REPORT_DIR, "self-check-ui.png");
const DEFAULT_TIMEOUT = 8_000;

const jsonHeaders = { "content-type": "application/json; charset=utf-8" };
const iso = (offsetMs = 0) => new Date(Date.now() + offsetMs).toISOString();
const responseJson = (route, value, status = 200) => route.fulfill({
  status,
  headers: jsonHeaders,
  body: JSON.stringify(value),
});

function selfCheckFixture() {
  const failedRun = {
    id: "sc-20261203-0400",
    trigger: "schedule",
    started_at: iso(-5 * 60_000),
    finished_at: iso(-4 * 60_000),
    version: "1.4.0-dev.2",
    summary: { pass: 3, fail: 1, skipped: 1, instruments_halted: 0, specs_rejected: 1 },
    checks: [
      { venue: "binance", market: "usdm_futures", instrument: "BTCUSDT", account: null, category: "public", check: "catalog", status: "pass", error_kind: null, field: null, message: null, duration_ms: 35 },
      { venue: "binance", market: "usdm_futures", instrument: "BTCUSDT", account: null, category: "public", check: "catalog_specs", status: "fail", error_kind: "unparseable", field: "price_tick", message: "Exchange data validation failed", duration_ms: 82 },
      { venue: "binance", market: "usdm_futures", instrument: "BTCUSDT", account: null, category: "public", check: "ws_bbo", status: "pass", error_kind: null, field: null, message: null, duration_ms: 44 },
      { venue: "okx", market: "swap", instrument: "BTC-USDT-SWAP", account: null, category: "public", check: "funding_history", status: "skipped", error_kind: "unsupported", field: "funding_rate", message: "Funding history source is not available", duration_ms: 3 },
      { venue: "okx", market: "swap", instrument: "BTC-USDT-SWAP", account: null, category: "public", check: "ws_bbo", status: "pass", error_kind: null, field: null, message: null, duration_ms: 28 },
    ],
    data_anomalies: [{ venue: "binance", market: "usdm_futures", dropped: 0, halted: 1, degraded: 0 }],
  };
  const passedRun = {
    ...failedRun,
    id: "sc-20261202-0400",
    started_at: iso(-24 * 60 * 60_000),
    finished_at: iso(-24 * 60 * 60_000 + 60_000),
    summary: { pass: 5, fail: 0, skipped: 0, instruments_halted: 0, specs_rejected: 0 },
    checks: failedRun.checks.map((check) => ({ ...check, status: "pass", error_kind: null, field: null, message: null })),
    data_anomalies: [{ venue: "binance", market: "usdm_futures", dropped: 0, halted: 0, degraded: 0 }],
  };
  return {
    settings: { enabled: true, time_utc: "04:00" },
    latest: failedRun,
    history: [failedRun, passedRun],
    running: false,
  };
}

async function run() {
  let server;
  let browser;
  let context;
  let page;
  const state = makeMockState();
  state.selfCheck = selfCheckFixture();
  const pageErrors = [];
  const failedRequests = [];
  const externalRequests = [];
  const unexpectedWebsockets = [];
  try {
    ({ server, origin: state.origin } = await startStaticServer());
    browser = await chromium.launch(process.env.ARBITERN_TEST_BROWSER_PATH
      ? { headless: true, executablePath: process.env.ARBITERN_TEST_BROWSER_PATH }
      : { headless: true });
    context = await browser.newContext({ baseURL: state.origin, serviceWorkers: "block", viewport: { width: 1440, height: 900 } });
    page = await context.newPage();
    page.setDefaultTimeout(DEFAULT_TIMEOUT);
    page.on("pageerror", (error) => pageErrors.push(String(error.stack || error)));
    page.on("requestfailed", (request) => {
      if (request.failure()?.errorText !== "net::ERR_ABORTED") failedRequests.push(`${request.method()} ${request.url()}`);
    });
    page.on("response", (response) => {
      if (response.status() >= 400 && !response.url().includes("/api/v1/self-check")) {
        failedRequests.push(`${response.status()} ${response.url()}`);
      }
    });
    await page.route("**/*", async (route) => {
      const requestUrl = new URL(route.request().url());
      if (requestUrl.origin !== state.origin) {
        externalRequests.push(requestUrl.href);
        await route.abort();
        return;
      }
      if (requestUrl.pathname === "/api/v1/update" && route.request().method().toUpperCase() === "GET") {
        return responseJson(route, { enabled: false });
      }
      if (requestUrl.pathname === "/api/v1/self-check" || requestUrl.pathname === "/api/v1/self-check/settings" || requestUrl.pathname === "/api/v1/self-check/run") {
        const method = route.request().method().toUpperCase();
        if (requestUrl.pathname === "/api/v1/self-check" && method === "GET") return responseJson(route, state.selfCheck);
        if (requestUrl.pathname === "/api/v1/self-check/settings" && method === "PUT") {
          const body = route.request().postDataJSON();
          assert.deepEqual(Object.keys(body).sort(), ["enabled", "time_utc"]);
          assert.equal(typeof body.enabled, "boolean");
          assert.match(body.time_utc, /^(?:[01]\d|2[0-3]):[0-5]\d$/);
          state.mutations.push({ method, url: requestUrl.pathname, body });
          state.selfCheck.settings = body;
          return responseJson(route, state.selfCheck.settings);
        }
        if (requestUrl.pathname === "/api/v1/self-check/run" && method === "POST") {
          state.mutations.push({ method, url: requestUrl.pathname, body: route.request().postDataJSON() });
          state.selfCheck.running = true;
          return responseJson(route, {}, 202);
        }
      }
      if (requestUrl.pathname.startsWith("/api/v1/")) return handleApi(route, state);
      await route.continue();
    });
    await context.routeWebSocket("**/*", async (websocket) => {
      const websocketUrl = new URL(websocket.url());
      if (websocketUrl.host !== new URL(state.origin).host || websocketUrl.pathname !== "/api/v1/stream") {
        unexpectedWebsockets.push(websocket.url());
        await websocket.close({ code: 1008, reason: "blocked by self-check UI test" });
        return;
      }
      websocket.send(snapshotEvent(state));
    });

    await page.goto("/", { waitUntil: "domcontentloaded" });
    const later = page.getByRole("button", { name: "稍后设置", exact: true });
    await page.getByText("增强账户安全", { exact: true }).waitFor();
    await later.click();
    await page.getByRole("tab", { name: "设置", exact: true }).click();
    await page.getByRole("tab", { name: "交易所自检", exact: true }).click();
    await page.getByRole("heading", { name: "交易所自检", exact: true }).waitFor();
    await page.getByTestId("self-check-report").getByRole("cell", { name: "binance · usdm_futures" }).locator("b").waitFor();
    await page.getByTestId("self-check-report").locator("thead").getByText("类别", { exact: true }).waitFor();
    await page.getByTestId("self-check-report").getByText("公开", { exact: true }).first().waitFor();
    await page.getByTestId("self-check-report").getByText("price_tick · unparseable", { exact: true }).waitFor();
    await page.getByTestId("self-check-report").getByText("Exchange data validation failed", { exact: true }).waitFor();
    await page.getByTestId("self-check-report").getByText("数据异常计数", { exact: true }).waitFor();

    const time = page.getByLabel("自检时间（UTC）", { exact: true });
    await time.fill("05:30");
    const enabled = page.getByRole("button", { name: "已启用", exact: true });
    await enabled.click();
    const saveRequest = page.waitForRequest((request) => request.url().endsWith("/api/v1/self-check/settings") && request.method() === "PUT");
    await page.getByRole("button", { name: "保存", exact: true }).click();
    const saved = (await saveRequest).postDataJSON();
    assert.deepEqual(saved, { enabled: false, time_utc: "05:30" });

    const runRequest = page.waitForRequest((request) => request.url().endsWith("/api/v1/self-check/run") && request.method() === "POST");
    await page.getByRole("button", { name: "立即运行", exact: true }).click();
    await runRequest;
    await page.locator(".pnote[role=status]").filter({ hasText: "自检已开始，报告完成后会自动刷新" }).waitFor();
    await page.getByRole("button", { name: "查看", exact: true }).click();
    await page.getByTestId("self-check-report").getByText("sc-20261202-0400", { exact: true }).waitFor();

    assert.deepEqual({ pageErrors, failedRequests, externalRequests, unexpectedWebsockets }, {
      pageErrors: [], failedRequests: [], externalRequests: [], unexpectedWebsockets: [],
    });
    console.log(JSON.stringify({ ok: true, settings: saved, started: true, latest: "sc-20261203-0400", history: 2 }, null, 2));
  } catch (error) {
    fs.mkdirSync(REPORT_DIR, { recursive: true });
    if (page) await page.screenshot({ path: SCREENSHOT_PATH, fullPage: false }).catch(() => {});
    console.error(JSON.stringify({ ok: false, error: String(error.stack || error), screenshot: SCREENSHOT_PATH, pageErrors, failedRequests, externalRequests, unexpectedWebsockets }, null, 2));
    process.exitCode = 1;
  } finally {
    await context?.close().catch(() => {});
    await browser?.close().catch(() => {});
    await new Promise((resolve) => server?.close(resolve));
  }
}

void run();
