#!/usr/bin/env node

// Notifications panel regression. The real bundled panel runs in the same
// opaque sandbox as the workbench; only its two declared host operations are
// mocked, so this stays offline and never exposes channel configuration.

const assert = require("node:assert/strict");
const {
  chromium,
  handleApi,
  makeMockState,
  snapshotEvent,
  startStaticServer,
} = require("./test-ui-workflow.cjs");
const { servePanel } = require("./test-xsec-plugin.cjs");

const PLUGIN_ID = "notifications";
const OPERATIONS = ["channels", "channel.test"];

async function run() {
  const staticUi = await startStaticServer();
  const state = makeMockState();
  const panelResults = {
    configurationInvalid: false,
    channels: [
      {
        id: "ops-lark",
        name: "交易提醒",
        kind: "lark",
        cards: ["card-alpha", "card-beta"],
        symbols: ["binance:spot:BTCUSDT"],
        status: "listening",
      },
      {
        id: "blocked-telegram",
        name: "待批准渠道",
        kind: "telegram",
        cards: [],
        symbols: ["okx:swap:BTC-USDT-SWAP"],
        status: "host_not_approved",
      },
    ],
    gaps: [{ at: Date.now(), cursor: "7" }],
  };
  const calls = [];
  const directChannelRequests = [];
  const pageErrors = [];
  const externalRequests = [];
  let browser;
  try {
    browser = await chromium.launch({
      headless: true,
      executablePath: process.env.ARBITERN_TEST_BROWSER_PATH || undefined,
    });
    const page = await browser.newPage({
      viewport: { width: 1280, height: 800 },
      serviceWorkers: "block",
    });
    page.setDefaultTimeout(10_000);
    page.on("pageerror", (error) => {
      if (error.name === "SecurityError" && error.message.includes("sandboxed")) return;
      pageErrors.push(String(error.stack || error));
    });
    page.on("request", (request) => {
      const url = new URL(request.url());
      if (url.origin !== staticUi.origin) externalRequests.push(request.url());
      if (url.pathname === "/channels" || url.pathname.startsWith("/channels/")) {
        directChannelRequests.push({ method: request.method(), url: request.url() });
      }
    });

    // The catch-all blocks accidental external requests while the more
    // specific routes below serve the workbench and plugin assets.
    await page.route("**/*", async (route) => {
      const url = new URL(route.request().url());
      if (url.origin !== staticUi.origin) {
        await route.abort();
        return;
      }
      await route.continue();
    });
    const registry = await servePanel(page, staticUi.origin, PLUGIN_ID, OPERATIONS);
    await page.route(`${staticUi.origin}/api/v1/**`, async (route) => {
      const pathname = new URL(route.request().url()).pathname;
      if (pathname === "/api/v1/plugin-registry") {
        await route.fulfill({ json: [registry] });
        return;
      }
      if (pathname === `/api/v1/plugin-packages/${PLUGIN_ID}/panel`) {
        const request = route.request().postDataJSON();
        calls.push({ op: request.op, args: request.args });
        assert(OPERATIONS.includes(request.op), `unexpected panel operation: ${request.op}`);
        if (request.op === "channels") {
          await route.fulfill({ json: {
            ...panelResults,
            configurationInvalid: panelResults.configurationInvalid,
          } });
          return;
        }
        assert.deepEqual(request.args, { id: "ops-lark" });
        await route.fulfill({ json: { ok: true, status: "delivered" } });
        return;
      }
      await handleApi(route, state);
    });
    await page.routeWebSocket("**/api/v1/stream", (socket) => socket.send(snapshotEvent(state)));

    await page.goto(staticUi.origin, { waitUntil: "domcontentloaded" });
    await page.getByRole("button", { name: "稍后设置" }).click();
    const tab = page.getByRole("tab", { name: "通知", exact: true });
    await tab.click();
    const panel = page.frameLocator('iframe[title="通知"]');

    await panel.getByRole("heading", { name: "通知投遞" }).waitFor();
    await panel.getByText("listening", { exact: true }).waitFor();
    await panel.getByText("host_not_approved", { exact: true }).waitFor();
    await panel.getByText("cursor: 7", { exact: true }).waitFor();
    assert.equal(await panel.locator("tbody tr").count(), 2);
    assert.equal(await panel.locator("#gap-count").innerText(), "1");
    assert.equal(await panel.locator("#attention-count").innerText(), "1");

    await panel.getByRole("button", { name: "測試投遞", exact: true }).first().click();
    await panel.getByText("delivered", { exact: true }).waitFor();
    assert(calls.some(({ op, args }) => op === "channel.test" && args?.id === "ops-lark"));
    assert.equal(directChannelRequests.length, 0, "panel must not call notification HTTP routes directly");

    const refreshDeadline = Date.now() + 10_000;
    while (calls.filter(({ op }) => op === "channels").length < 2 && Date.now() < refreshDeadline) {
      await page.waitForTimeout(25);
    }
    assert(calls.filter(({ op }) => op === "channels").length >= 2, "test delivery should refresh channel status");
    panelResults.configurationInvalid = true;
    await panel.getByRole("button", { name: "重新整理", exact: true }).click();
    await panel.getByRole("alert").filter({ hasText: "設定格式無效" }).waitFor();
    assert.equal(await panel.locator("#configuration").isVisible(), true);
    assert(calls.filter(({ op }) => op === "channels").length >= 2);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(externalRequests, []);
    console.log("notifications panel channels, statuses, event gaps, test delivery, configuration warning, and offline host boundary passed");
  } finally {
    await browser?.close().catch(() => {});
    await new Promise((resolve) => staticUi.server.close(resolve));
  }
}

if (require.main === module) {
  run().catch((error) => {
    console.error(error);
    process.exitCode = 1;
  });
}

module.exports = { run };
