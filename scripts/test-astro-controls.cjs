#!/usr/bin/env node

// Narrow Astro control smoke test.
//
// This reuses the full workflow's isolated static server and base fixtures,
// then exercises only the Astro card controls added to the strategy detail and
// editor. The Rust control service and exchanges are never contacted.

const assert = require("node:assert/strict");
const path = require("node:path");
const {
  DEFAULT_TIMEOUT,
  chromium,
  handleApi,
  hedgingFromRequest,
  makeMockState,
  snapshotEvent,
  startStaticServer,
  strategyCard,
} = require(path.join(__dirname, "test-ui-workflow.cjs"));

const TEST_BROWSER_PATH = process.env.ARBITERN_TEST_BROWSER_PATH || "";
const CARD_ID = "astro-controls-fixture";
const CARD_NAME = "Astro 控件验收";
const CLOSE_CARD_ID = "astro-close-fixture";
const CLOSE_CARD_NAME = "Astro 清仓验收";
const RATIO_CARD_ID = "astro-ratio-controls-fixture";
const RATIO_CARD_NAME = "Astro 比值控件验收";
const jsonHeaders = { "content-type": "application/json; charset=utf-8" };

function jsonBody(request) {
  return JSON.parse(request.postData() || "{}");
}

function responseJson(route, value, status = 200) {
  return route.fulfill({ status, headers: jsonHeaders, body: JSON.stringify(value) });
}

function responseEmpty(route, status = 200) {
  return responseJson(route, {}, status);
}

function controlRecord(id = CARD_ID, name = CARD_NAME, ratioMode = false) {
  const record = hedgingFromRequest({
    name,
    enabled: true,
    long: { market: "binance-futures", pair: "BTCUSDT", account: "mock-binance-account" },
    short: { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "mock-okx-account" },
    entry_spread_bps: "100",
    exit_spread_bps: "80",
    max_position_notional: "200",
    min_order_notional: "12",
    max_order_notional: "30",
    long_leverage: "3",
    short_leverage: "5",
    ...(ratioMode ? { futures_ratio: {
      entry_ratio: "1.01", exit_ratio: "1.05", position_value_ratio: "1", regression_ratio: null,
    } } : {}),
  }, id);
  record.execution.card_options = {
    start_time_ms: 0,
    adjustment: null,
    transfer: null,
    disable_hl_reverse_close: false,
    price_alert: null,
    price_alert_only_rise: false,
    greater_price_alert: null,
    less_price_alert: null,
    rate_multiply: "1",
  };
  record.runtime_state = {
    worker_running: false,
    stopped: true,
    single_leg: false,
    disable_open: false,
    risk_reduction: false,
    risk_recovery_used: false,
    ab_pending: { leg: "long", opening: true, quantity: "0.1" },
    pending: [{ client_order_id: "astro-pending-1", attempts: 1, age_ms: 5000 }],
    rebalance: "fill",
  };
  return record;
}

function findCard(state, id) {
  return state.hedgings.find((record) => record.hedging.id === id);
}

async function handleAstroControlApi(route, state) {
  const request = route.request();
  const url = new URL(request.url());
  const pathname = url.pathname;
  const method = request.method().toUpperCase();
  const match = pathname.match(/^\/api\/v1\/hedgings\/([^/]+)(?:\/(close|rebalance|reset-position|force-calc|profits|profit-summary))?$/);
  const id = match ? decodeURIComponent(match[1]) : null;
  const action = match?.[2] ?? null;
  const record = id ? findCard(state, id) : null;
  const mutation = (body) => state.mutations.push({ method, url: pathname, body });

  if (!record || !action) return false;

  if (action === "close" && method === "POST") {
    assert.equal(request.postData(), null, "one-click close must not send opening configuration");
    mutation(null);
    record.hedging.quantity = 0;
    record.hedging.status = "reduce-only";
    await responseEmpty(route, 202);
    return true;
  }
  if (action === "profits" && method === "GET") {
    state.profitGets = (state.profitGets || 0) + 1;
    await responseJson(route, state.profits || []);
    return true;
  }
  if (action === "profit-summary" && method === "GET") {
    state.profitSummaryGets = (state.profitSummaryGets || 0) + 1;
    await responseJson(route, state.profitSummary);
    return true;
  }
  if (action === "profits" && method === "POST") {
    const body = jsonBody(request);
    assert.deepEqual(Object.keys(body).sort(), ["amount", "remark"]);
    mutation(body);
    const profit = {
      id: `manual-profit-${(state.profits || []).length + 1}`,
      amount: body.amount,
      remark: body.remark,
      created_at_ms: Date.now(),
      type: 200,
      start_ts_ms: null,
      manual: true,
    };
    state.profits = [...(state.profits || []), profit];
    await responseJson(route, state.profits);
    return true;
  }
  if (action === "rebalance" && method === "POST") {
    const body = jsonBody(request);
    assert.deepEqual(Object.keys(body), ["mode"]);
    assert(["fill", "reduce"].includes(body.mode));
    mutation(body);
    await responseEmpty(route);
    return true;
  }
  if (action === "reset-position" && method === "POST") {
    const body = jsonBody(request);
    assert.deepEqual(Object.keys(body).sort(), ["long_price", "long_quantity", "short_price", "short_quantity"]);
    assert(Object.values(body).every((value) => /^\d+(?:\.\d+)?$/.test(String(value))));
    mutation(body);
    await responseEmpty(route);
    return true;
  }
  if (action === "force-calc" && method === "POST") {
    const body = jsonBody(request);
    assert.deepEqual(body, {});
    mutation(body);
    await responseEmpty(route);
    return true;
  }
  return false;
}

async function handleAstroUpdate(route, state) {
  const request = route.request();
  const url = new URL(request.url());
  const match = url.pathname.match(/^\/api\/v1\/hedgings\/([^/]+)$/);
  if (!match || request.method().toUpperCase() !== "PUT") return false;
  const body = jsonBody(request);
  assert(body.card_options, "Astro editor update must include card_options");
  const id = decodeURIComponent(match[1]);
  const record = findCard(state, id);
  assert(record, "Astro control fixture must exist");
  state.mutations.push({ method: "PUT", url: url.pathname, body });
  state.hedgings = state.hedgings.map((item) => item.hedging.id === id
    ? { ...item, name: body.name, execution: { ...item.execution, card_options: body.card_options } }
    : item);
  await responseEmpty(route);
  return true;
}

async function waitFor(predicate, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}`);
}

async function waitForMutation(state, predicate, description) {
  await waitFor(() => state.mutations.some(predicate), description);
  return state.mutations.find(predicate);
}

async function assertVisible(locator, description) {
  await locator.waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT })
    .catch((error) => assert.fail(`${description} should be visible: ${error.message}`));
}

async function run() {
  const { server, origin } = await startStaticServer();
  const state = makeMockState();
  const closeRecord = controlRecord(CLOSE_CARD_ID, CLOSE_CARD_NAME);
  closeRecord.execution.max_position_notional = null;
  closeRecord.execution_diagnostic = {
    code: "exchange-order-error",
    message: "Binance BTCUSDT：Margin is insufficient（code -2019）",
  };
  state.hedgings = [
    controlRecord(),
    controlRecord(RATIO_CARD_ID, RATIO_CARD_NAME, true),
    closeRecord,
  ];
  // Keep daily/monthly profit fixtures stable across midnight and month boundaries.
  const now = new Date("2026-09-24T12:00:00+08:00").getTime();
  state.profits = [
    {
      id: "strategy-profit-1",
      amount: "8.25",
      remark: "SF 开平",
      created_at_ms: now - 60 * 60 * 1000,
      type: 0,
      start_ts_ms: now - 2 * 60 * 60 * 1000,
      manual: false,
    },
    {
      id: "funding-profit-1",
      amount: "-0.75",
      remark: "周期费率估算",
      created_at_ms: now - 2 * 60 * 60 * 1000,
      type: 102,
      start_ts_ms: now - 3 * 60 * 60 * 1000,
      manual: false,
    },
    {
      id: "manual-profit-fixture",
      amount: "2",
      remark: "已有手工利润",
      created_at_ms: now - 2 * 24 * 60 * 60 * 1000,
      type: 200,
      start_ts_ms: null,
      manual: true,
    },
  ];
  state.profitSummary = {
    long_open_average: "50000",
    short_open_average: "50010",
    long_close_average: "50100",
    short_close_average: "50090",
    long_open_quantity: "0.25",
    short_open_quantity: "0.3",
    realized_profit: "8.25",
  };
  state.profitGets = 0;
  state.profitSummaryGets = 0;
  const pageErrors = [];
  const httpErrors = [];
  const failedRequests = [];
  const externalRequests = [];
  const unexpectedWebsockets = [];
  let browser;
  let context;
  let page;
  try {
    const launchOptions = { headless: true };
    if (TEST_BROWSER_PATH) launchOptions.executablePath = TEST_BROWSER_PATH;
    browser = await chromium.launch(launchOptions);
    context = await browser.newContext({
      baseURL: origin,
      serviceWorkers: "block",
      viewport: { width: 1440, height: 900 },
    });
    page = await context.newPage();
    await page.clock.install({ time: new Date(now) });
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
        if (await handleAstroControlApi(route, state)) return;
        if (await handleAstroUpdate(route, state)) return;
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
    const postpone = page.getByRole("button", { name: "稍后设置" });
    if (await postpone.count() > 0) await postpone.click();
    const connection = page.getByRole("button", { name: /控制服务已连接/ });
    await assertVisible(connection, "mock control connection badge");
    const card = strategyCard(page, CARD_ID, state);
    await assertVisible(card, "Astro control strategy card");
    assert.equal(await card.locator(".strategy-card__runtime").count(), 0);
    assert.doesNotMatch(await card.textContent(), /Worker|运行状态/);

    const closeCard = strategyCard(page, CLOSE_CARD_ID, state);
    await assertVisible(closeCard, "card with a position and missing opening amount settings");
    assert.match(
      await closeCard.textContent(),
      /Binance BTCUSDT：Margin is insufficient（code -2019）/,
      "the card should display the exchange's native rejection code and message",
    );
    const closeButton = closeCard.locator('button[aria-label="一键清仓"]');
    assert.equal(await closeButton.isEnabled(), true);
    page.once("dialog", (dialog) => dialog.accept());
    await closeButton.click();
    const closeMutation = await waitForMutation(
      state,
      (item) => item.url.endsWith("/close"),
      "one-click close request",
    );
    assert.equal(closeMutation.method, "POST");
    assert.equal(closeMutation.body, null);
    assert.equal(closeRecord.hedging.status, "reduce-only");
    assert.equal(closeRecord.hedging.quantity, 0);

    await card.getByRole("button", { name: "查看策略详情" }).click();
    const detail = page.locator(".strategy-detail");
    await assertVisible(detail, "Astro strategy detail");
    assert.equal(await detail.locator(".strategy-card__runtime").count(), 0);
    assert.doesNotMatch(await detail.textContent(), /Worker|运行状态/);
    const operations = detail.locator("details.strategy-card-operations");
    await operations.locator("summary").click();
    await waitFor(() => state.profitGets >= 1, "initial profit list request");
    await waitFor(() => state.profitSummaryGets >= 1, "initial profit summary request");
    await assertVisible(operations.locator('[aria-label="Astro展示账务"]'), "Astro display accounting summary");
    assert.match(await operations.textContent(), /已实现利润/);
    assert.match(await operations.textContent(), /A 开仓均价/);
    assert.match(await operations.textContent(), /B 平仓均价/);
    assert.match(await operations.textContent(), /SF 开平/);
    assert.match(await operations.textContent(), /估算资金费/);
    assert.match(await operations.textContent(), /开始/);
    const profitStats = operations.locator(".strategy-card-operations__profit-stats");
    assert.match(await profitStats.textContent(), /本日[\s\S]*7\.5/);
    assert.match(await profitStats.textContent(), /本月[\s\S]*9\.5/);
    assert.match(await profitStats.textContent(), /总计[\s\S]*9\.5/);
    assert.match(await profitStats.textContent(), /手工利润[\s\S]*2/);

    await operations.getByRole("button", { name: "补齐欠腿" }).click();
    await waitForMutation(state, (item) => item.url.endsWith("/rebalance") && item.body.mode === "fill", "fill rebalance request");
    await operations.getByRole("button", { name: "减仓配平" }).click();
    await waitForMutation(state, (item) => item.url.endsWith("/rebalance") && item.body.mode === "reduce", "reduce rebalance request");
    await operations.getByRole("button", { name: "立即重算" }).click();
    await waitForMutation(state, (item) => item.url.endsWith("/force-calc"), "force calculation request");

    await operations.getByLabel("A 卡片数量").fill("0.25");
    await operations.getByLabel("A 卡片价格").fill("50010");
    await operations.getByLabel("B 卡片数量").fill("0.3");
    await operations.getByLabel("B 卡片价格").fill("50120");
    page.once("dialog", (dialog) => dialog.accept());
    await operations.getByRole("button", { name: "保存卡片账务投影" }).click();
    const reset = await waitForMutation(state, (item) => item.url.endsWith("/reset-position"), "position reset request");
    assert.deepEqual(reset.body, {
      long_quantity: "0.25", long_price: "50010", short_quantity: "0.3", short_price: "50120",
    });

    await operations.getByLabel("手工利润金额").fill("12.34");
    await operations.getByLabel("手工利润备注").fill("Astro controls smoke");
    await operations.locator(".strategy-card-operations__profit-form button[type=submit]").click();
    const profit = await waitForMutation(state, (item) => item.url.endsWith("/profits") && item.method === "POST", "manual profit request");
    assert.deepEqual(profit.body, { amount: "12.34", remark: "Astro controls smoke" });
    assert.equal(state.profits.length, 4);

    await detail.getByRole("button", { name: "关闭" }).click();
    const cardAfterDetail = strategyCard(page, CARD_ID, state);
    await cardAfterDetail.getByRole("button", { name: "编辑策略" }).click();
    const editor = page.locator(".strategy-editor-form");
    await assertVisible(editor, "Astro strategy editor");
    const options = editor.locator("details.strategy-card-options");
    await options.locator("summary").click();
    await options.locator('input[name="adjustment_enabled"]').check();
    await options.locator('input[name="adjustment_at_local"]').fill("2099-01-02T03:04");
    await options.getByLabel("调仓开仓阈值").fill("0.5");
    await options.getByLabel("调仓平仓阈值").fill("0.2");
    await options.locator('input[name="adjustment_min_order_notional"]').fill("12.5");
    await options.locator('input[name="adjustment_max_order_notional"]').fill("25");
    await options.locator('[data-slot="native-select"]').click();
    await page.getByText("空 A → B", { exact: true }).click();
    await options.locator('input[name="disable_hl_reverse_close"]').check();
    await options.locator('input[name="price_alert"]').fill("5");
    await options.locator('input[name="price_alert_only_rise"]').check();
    await options.locator('input[name="greater_price_alert"]').fill("1.5");
    await options.locator('input[name="less_price_alert"]').fill("-0.2");
    assert.equal(await editor.locator('input[name="rate_multiply"]').count(), 0);
    const saveButton = page.locator('.config-form--editor button[type="submit"]');
    await saveButton.click();
    const update = await waitForMutation(state, (item) => item.method === "PUT" && item.url === `/api/v1/hedgings/${CARD_ID}`, "Astro card options update");
    const optionsBody = update.body.card_options;
    assert.equal(optionsBody.start_time_ms, 0);
    assert(optionsBody.adjustment.at_ms > Date.now(), "scheduled adjustment timestamp should be in the future");
    assert.deepEqual({
      done: optionsBody.adjustment.done,
      entry: optionsBody.adjustment.entry,
      exit: optionsBody.adjustment.exit,
      min_order_notional: optionsBody.adjustment.min_order_notional,
      max_order_notional: optionsBody.adjustment.max_order_notional,
    }, {
      done: false, entry: "50", exit: "20", min_order_notional: "12.5", max_order_notional: "25",
    });
    assert.equal(optionsBody.transfer, "short-a-to-b");
    assert.equal(optionsBody.disable_hl_reverse_close, true);
    assert.equal(optionsBody.price_alert, "5");
    assert.equal(optionsBody.price_alert_only_rise, true);
    assert.equal(optionsBody.greater_price_alert, "150");
    assert.equal(optionsBody.less_price_alert, "-20");
    assert.equal(optionsBody.rate_multiply, "1");

    const ratioCard = strategyCard(page, RATIO_CARD_ID, state);
    const ratioLeverageReads = state.leverageRequests.length;
    await ratioCard.getByRole("button", { name: "编辑策略" }).click();
    const ratioEditor = page.locator(".strategy-editor-form");
    await assertVisible(ratioEditor, "Astro ratio strategy editor");
    await waitFor(() => state.leverageRequests.length >= ratioLeverageReads + 2, "Astro ratio leverage reads");
    const ratioOptions = ratioEditor.locator(".strategy-card-options--inline");
    await ratioOptions.locator('input[name="price_alert"]').fill("5");
    await ratioOptions.locator('input[name="price_alert_only_rise"]').check();
    await ratioOptions.locator('input[name="greater_price_alert"]').fill("1.05");
    await ratioOptions.locator('input[name="less_price_alert"]').fill("0.95");
    assert.equal(await ratioEditor.getByRole("group", { name: "汇率显示倍数" }).count(), 0);
    assert.equal(await ratioEditor.locator('input[name="rate_multiply"]').count(), 0);
    await page.locator('.config-form--editor button[type="submit"]').click();
    const ratioUpdate = await waitForMutation(state, (item) => item.method === "PUT" && item.url === `/api/v1/hedgings/${RATIO_CARD_ID}`, "Astro ratio card options update");
    const ratioOptionsBody = ratioUpdate.body.card_options;
    assert.equal(ratioOptionsBody.price_alert, "5");
    assert.equal(ratioOptionsBody.price_alert_only_rise, true);
    assert.equal(ratioOptionsBody.greater_price_alert, "1.05");
    assert.equal(ratioOptionsBody.less_price_alert, "0.95");
    assert.equal(ratioOptionsBody.rate_multiply, "1");

    await page.goto(`${origin}/#settings`, { waitUntil: "domcontentloaded" });
    const globalRisk = page.getByRole("button", { name: /全局风控/ });
    await assertVisible(globalRisk, "global Astro risk settings");
    await globalRisk.click();
    await page.getByLabel("最大持仓成本上限").fill("500");
    await page.getByLabel("MMR 禁止开仓").fill("70");
    await page.getByRole("button", { name: "保存全局风控" }).click();
    const globalRiskMutation = await waitForMutation(
      state,
      (item) => item.method === "PUT" && item.url === "/api/v1/astro/settings",
      "global Astro risk settings request",
    );
    assert.equal(globalRiskMutation.body.max_hold, "500");
    assert.equal(globalRiskMutation.body.mmr_forbid_open, "70");
    assert.equal(globalRiskMutation.body.adl_liq_clean, true);

    assert.equal(externalRequests.length, 0, `external requests were attempted: ${externalRequests.join(", ")}`);
    assert.equal(unexpectedWebsockets.length, 0, `unexpected WebSocket requests were attempted: ${unexpectedWebsockets.join(", ")}`);
    assert.deepEqual(httpErrors, [], `HTTP errors were observed: ${httpErrors.join(", ")}`);
    assert.deepEqual(failedRequests, [], `failed requests were observed: ${failedRequests.join(", ")}`);
    assert.deepEqual(pageErrors, [], `page errors were observed: ${pageErrors.join("\n")}`);
    console.log(JSON.stringify({
      ok: true,
      card: CARD_ID,
      operations: state.mutations.filter((item) => item.url.includes(`/hedgings/${CARD_ID}/`)).map((item) => ({ url: item.url, body: item.body })),
      cardOptions: optionsBody,
      ratioCardOptions: ratioOptionsBody,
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
