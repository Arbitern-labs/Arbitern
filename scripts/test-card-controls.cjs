#!/usr/bin/env node

// Narrow strategy card control smoke test.
//
// This reuses the full workflow's isolated static server and base fixtures,
// then exercises only the card controls added to the strategy detail and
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
const CARD_ID = "card-controls-fixture";
const CARD_NAME = "卡片控件验收";
const CLOSE_CARD_ID = "card-close-fixture";
const CLOSE_CARD_NAME = "卡片清仓验收";
const RATIO_CARD_ID = "card-ratio-controls-fixture";
const RATIO_CARD_NAME = "卡片比值控件验收";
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
    pending: [{ client_order_id: "card-pending-1", attempts: 1, age_ms: 5000 }],
    rebalance: "fill",
  };
  return record;
}

function findCard(state, id) {
  return state.hedgings.find((record) => record.hedging.id === id);
}

async function handleCardControlApi(route, state) {
  const request = route.request();
  const url = new URL(request.url());
  const pathname = url.pathname;
  const method = request.method().toUpperCase();
  const match = pathname.match(/^\/api\/v1\/hedgings\/([^/]+)(?:\/(close|rebalance))?$/);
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
  if (action === "rebalance" && method === "POST") {
    const body = jsonBody(request);
    assert.deepEqual(Object.keys(body), ["mode"]);
    assert(["fill", "reduce"].includes(body.mode));
    mutation(body);
    await responseEmpty(route);
    return true;
  }
  return false;
}

async function handleCardUpdate(route, state) {
  const request = route.request();
  const url = new URL(request.url());
  const match = url.pathname.match(/^\/api\/v1\/hedgings\/([^/]+)$/);
  if (!match || request.method().toUpperCase() !== "PUT") return false;
  const body = jsonBody(request);
  assert(body.card_options, "card editor update must include card_options");
  const id = decodeURIComponent(match[1]);
  const record = findCard(state, id);
  assert(record, "card control fixture must exist");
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
  state.hedgings[0].short.position.quantity = "0.6";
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
        if (await handleCardControlApi(route, state)) return;
        if (await handleCardUpdate(route, state)) return;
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

    await page.goto(origin, { waitUntil: "domcontentloaded" });
    await assertVisible(page.getByText("增强账户安全", { exact: true }), "optional TOTP offer");
    const postpone = page.getByRole("button", { name: "稍后设置" });
    if (await postpone.count() > 0) await postpone.click();
    const card = strategyCard(page, CARD_ID, state);
    await assertVisible(card, "card control strategy card");
    assert.doesNotMatch(await card.textContent(), /Worker|运行状态/);

    const closeCard = strategyCard(page, CLOSE_CARD_ID, state);
    await assertVisible(closeCard, "card with a position and missing opening amount settings");
    assert.match(
      await closeCard.textContent(),
      /Binance BTCUSDT：Margin is insufficient（code -2019）/,
      "the card should display the exchange's native rejection code and message",
    );
    const closeButton = closeCard.getByRole("button", { name: /^清仓/ });
    assert.equal(await closeButton.isEnabled(), true);
    const beforeClose = state.mutations.length;
    await closeButton.click();
    const confirmation = closeCard.getByRole("alertdialog", { name: "确认清仓" });
    await assertVisible(confirmation, "inline close confirmation");
    assert.equal(state.mutations.length, beforeClose);
    // The inline confirmation ignores a second click for its first 400 ms.
    await page.waitForTimeout(410);
    await confirmation.getByRole("button", { name: "确认清仓" }).click();
    const closeMutation = await waitForMutation(
      state,
      (item) => item.url === `/api/v1/hedgings/${CLOSE_CARD_ID}/close`,
      "one-click close request",
    );
    assert.equal(closeMutation.method, "POST");
    assert.equal(closeMutation.body, null);
    assert.equal(closeRecord.hedging.status, "reduce-only");
    assert.equal(closeRecord.hedging.quantity, 0);

    await card.locator(".cname").click();
    const detail = page.getByRole("region", { name: "价差详情" });
    const summary = page.getByRole("complementary", { name: "策略摘要与最近记录" });
    await assertVisible(detail, "strategy card detail");
    assert.doesNotMatch(await detail.textContent(), /Worker|运行状态/);
    await detail.getByRole("button", { name: /^补齐欠腿/ }).click();
    await waitForMutation(state, (item) => item.method === "POST" && item.url === `/api/v1/hedgings/${CARD_ID}/rebalance` && item.body.mode === "fill", "fill rebalance request");
    await detail.getByRole("button", { name: /^减掉多出/ }).click();
    await waitForMutation(state, (item) => item.method === "POST" && item.url === `/api/v1/hedgings/${CARD_ID}/rebalance` && item.body.mode === "reduce", "reduce rebalance request");

    await summary.getByRole("button", { name: "编辑策略" }).click();
    const editor = page.getByRole("dialog", { name: "策略设置" });
    await assertVisible(editor, "strategy card editor");
    await editor.getByRole("button", { name: "执行", exact: true }).click();
    await editor.getByRole("button", { name: "A → B", exact: true }).click();
    await editor.getByLabel("禁止反向平仓").check();
    await editor.getByRole("button", { name: "调仓与提醒" }).click();
    await editor.getByLabel("到时间后改用下面的参数").check();
    await editor.locator("#f-adjAt").fill("2099-01-02 03:04");
    await editor.locator("#f-adjEntry").fill("0.5");
    await editor.locator("#f-adjExit").fill("0.2");
    await editor.locator("#f-adjMin").fill("12.5");
    await editor.locator("#f-adjMax").fill("25");
    await editor.locator("#f-alertPct").fill("5");
    await editor.getByLabel("只提醒上涨").check();
    await editor.locator("#f-alertHi").fill("1.5");
    await editor.locator("#f-alertLo").fill("-0.2");
    assert.equal(await editor.getByText("汇率显示倍数", { exact: true }).count(), 0);
    await editor.getByRole("button", { name: "保存", exact: true }).click();
    const update = await waitForMutation(state, (item) => item.method === "PUT" && item.url === `/api/v1/hedgings/${CARD_ID}`, "card options update");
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
    await ratioCard.locator(".cname").click();
    await summary.getByRole("button", { name: "编辑策略" }).click();
    await assertVisible(editor, "ratio strategy card editor");
    await waitFor(() => state.leverageRequests.length >= ratioLeverageReads + 2, "ratio card leverage reads");
    await editor.getByRole("button", { name: "调仓与提醒" }).click();
    await editor.locator("#f-alertPct").fill("5");
    await editor.getByLabel("只提醒上涨").check();
    await editor.locator("#f-alertHi").fill("1.05");
    await editor.locator("#f-alertLo").fill("0.95");
    assert.equal(await editor.getByText("汇率显示倍数", { exact: true }).count(), 0);
    await editor.getByRole("button", { name: "保存", exact: true }).click();
    const ratioUpdate = await waitForMutation(state, (item) => item.method === "PUT" && item.url === `/api/v1/hedgings/${RATIO_CARD_ID}`, "ratio card options update");
    const ratioOptionsBody = ratioUpdate.body.card_options;
    assert.equal(ratioOptionsBody.price_alert, "5");
    assert.equal(ratioOptionsBody.price_alert_only_rise, true);
    assert.equal(ratioOptionsBody.greater_price_alert, "1.05");
    assert.equal(ratioOptionsBody.less_price_alert, "0.95");
    assert.equal(ratioOptionsBody.rate_multiply, "1");

    await page.getByRole("tab", { name: "设置", exact: true }).click();
    const globalRisk = page.getByRole("tab", { name: "全局风控", exact: true });
    await assertVisible(globalRisk, "global card risk settings");
    await globalRisk.click();
    await page.getByLabel("最大持仓成本上限").fill("500");
    await page.getByLabel("MMR 禁止开仓").fill("70");
    await page.getByRole("button", { name: "保存", exact: true }).click();
    const globalRiskMutation = await waitForMutation(
      state,
      (item) => item.method === "PUT" && item.url === "/api/v1/card/settings",
      "global card risk settings request",
    );
    assert.equal(globalRiskMutation.body.max_hold, "500");
    assert.equal(globalRiskMutation.body.mmr_forbid_open, "70");
    assert.equal(globalRiskMutation.body.adl_liq_clean, true);
    assert.equal(state.mutations.length, 6, "only the expected close, two rebalances, two strategy updates, and risk settings write");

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
      globalRisk: globalRiskMutation.body,
      writes: state.mutations.length,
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
