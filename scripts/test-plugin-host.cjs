#!/usr/bin/env node

const assert = require("node:assert/strict");
const path = require("node:path");
const { chromium, handleApi, makeMockState, snapshotEvent, startStaticServer } = require("./test-ui-workflow.cjs");

async function run() {
  const workbench = await startStaticServer();
  const plugin = await startStaticServer();
  let browser;
  try {
    const executablePath = process.env.ARBITERN_TEST_BROWSER_PATH || undefined;
    browser = await chromium.launch({ headless: true, executablePath });
    const context = await browser.newContext();
    await context.addCookies([
      { name: "arbitern_csrf", value: "mock-csrf", url: workbench.origin },
      { name: "arbitern_session", value: "mock-session", url: workbench.origin, httpOnly: true },
    ]);
    const state = makeMockState();
    const page = await context.newPage();
    page.setDefaultTimeout(8000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.stack));
    const documentRequests = [];
    page.on("request", (request) => {
      if (request.resourceType() === "document") documentRequests.push(request.url());
    });
    let available = true;
    const pluginOrigin = plugin.origin.replace("127.0.0.1", "localhost");
    const entry = `${pluginOrigin}/panel.html`;
    await page.route(`${workbench.origin}/plugins/registry.json`, (route) => route.fulfill({ json: available ? [
      { id: "test-panel", version: "1.0.0", entry, title: "Test panel",
        capabilities: ["opportunities.read", "storage.get", "storage.set", "watch.add"] },
      { id: "offline", version: "1.0.0", entry: `${pluginOrigin}/offline`, title: "Offline panel", capabilities: [] },
    ] : [] }));
    await page.route(entry, (route) => route.fulfill({
      path: path.join(__dirname, "../web/control-ui/mock/plugins/panel.html"), contentType: "text/html",
    }));
    await page.route(`${pluginOrigin}/offline`, (route) => route.fulfill({ status: 503, body: "Unavailable" }));
    await page.route("**/api/v1/**", async (route) => {
      if (route.request().method() === "POST" && new URL(route.request().url()).pathname === "/api/v1/opportunities") {
        const headers = await route.request().allHeaders();
        assert.equal(headers["x-csrf-token"], "mock-csrf");
        assert.match(headers.cookie, /arbitern_session=mock-session/);
      }
      await handleApi(route, state);
    });
    await page.routeWebSocket("**/api/v1/stream", (socket) => socket.send(snapshotEvent(state)));

    await page.goto(workbench.origin);
    await page.getByRole("button", { name: "稍后设置" }).click();
    const tab = page.getByRole("tab", { name: "Test panel" });
    await tab.click();
    const iframe = page.locator('iframe[title="Test panel"]');
    assert.equal(await iframe.getAttribute("sandbox"), "allow-scripts");
    const panel = iframe.contentFrame();
    const connected = panel.getByText("Connected", { exact: true });
    const result = panel.locator("#result");
    const invoke = async (button, expected) => {
      await panel.getByRole("button", { name: button }).click();
      await result.filter({ hasText: expected }).waitFor();
      return JSON.parse(await result.innerText());
    };
    await connected.waitFor();
    assert.equal(await result.evaluate(() => window.origin), "null");
    assert.equal((await invoke("Send unknown operation", "operation_not_allowed")).ok, false);
    assert.equal((await invoke("Read opportunities", '"source":"mock"')).ok, true);
    assert.equal((await invoke("Write storage", '"ok":true')).ok, true);
    assert.equal((await invoke("Read storage", "test panel")).result, "test panel");
    await panel.getByLabel("Storage value").fill("x".repeat(16 * 1024));
    assert.equal((await invoke("Write storage", "request_failed")).ok, false);
    assert.equal((await invoke("Read storage", "test panel")).result, "test panel");

    const writes = () => state.mutations.filter(({ method, url }) => method === "POST" && url === "/api/v1/opportunities");
    await panel.getByLabel("Short symbol").fill("okx:swap:UNKNOWN");
    assert.equal((await invoke("Add watch", "request_failed")).ok, false);
    assert.equal(writes().length, 0);
    await panel.getByLabel("Short symbol").fill("okx:swap:BTC-USDT-SWAP");
    const add = () => panel.getByRole("button", { name: "Add watch" }).click();
    const dialog = page.getByRole("alertdialog");
    await add();
    await dialog.getByText("买入 binance:usdm_futures:BTCUSDT，卖出 okx:swap:BTC-USDT-SWAP。").waitFor();
    assert.equal(writes().length, 0);
    await dialog.getByRole("button", { name: "取消" }).click();
    await result.filter({ hasText: "cancelled" }).waitFor();

    // Retain the old port across a host-observed load event to exercise revocation.
    await add();
    await dialog.waitFor();
    await result.evaluate(() => { window.oldPort = port; });
    await iframe.dispatchEvent("load");
    // Use the renewed channel first, then verify the old channel cannot touch storage.
    assert.equal((await invoke("Read storage", "test panel")).result, "test panel");
    await result.evaluate(() => window.oldPort.postMessage({
      type: "request", id: "stale", op: "storage.set", args: { key: "demo", value: "stale value" },
    }));
    assert.equal((await invoke("Read storage", "test panel")).result, "test panel");
    assert.equal(writes().length, 0);
    await result.evaluate(() => location.reload());
    await connected.waitFor();

    await add();
    await dialog.getByRole("button", { name: "确认加入自选" }).click();
    await result.filter({ hasText: "opportunity_id" }).waitFor();
    assert.deepEqual(writes().map(({ body }) => body), [{
      first: { venue: "binance", market_type: "usdm_futures", instrument: "BTCUSDT" },
      second: { venue: "okx", market_type: "swap", instrument: "BTC-USDT-SWAP" },
    }]);

    await page.getByRole("tab", { name: "Offline panel" }).click();
    await page.getByText("插件暂不可用").waitFor();
    await page.getByRole("tab", { name: /^自选/ }).click();
    available = false;
    const registry = page.waitForResponse(`${workbench.origin}/plugins/registry.json`);
    await page.reload();
    const offer = page.getByRole("button", { name: "稍后设置" });
    await offer.or(page.getByRole("tab", { name: /^自选/ })).first().waitFor();
    if (await offer.isVisible()) await offer.click();
    await registry;
    await page.getByRole("tab", { name: /^自选/ }).waitFor();
    assert.equal(await tab.count(), 0);
    assert.equal(await page.getByRole("tab", { name: "Offline panel" }).count(), 0);
    assert.deepEqual(errors, [], JSON.stringify(documentRequests));
    console.log("Plugin host passed (sandbox, handshake, capabilities, storage, stale port, watch confirmation, unavailable, empty registry)");
  } finally {
    await browser?.close();
    await Promise.all([workbench.server, plugin.server].map((server) => new Promise((resolve) => server.close(resolve))));
  }
}

run().catch((error) => { console.error(error); process.exitCode = 1; });
