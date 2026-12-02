#!/usr/bin/env node

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { chromium, handleApi, makeMockState, snapshotEvent, startStaticServer } = require("./test-ui-workflow.cjs");

const SHORT = "okx:swap:BTC-USDT-SWAP";
const ETH_SHORT = "okx:swap:ETH-USDT-SWAP";

// This fixture deliberately stays in the test so the host contract can be
// exercised without turning a production plugin panel into a test dependency.
const PANEL_HTML = String.raw`<!doctype html>
<html lang="en">
<meta charset="utf-8">
<title>Plugin test panel</title>
<style>
  body { font: 1rem system-ui; margin: 1.25rem; }
  label { display: block; margin: .5rem 0; }
  input { width: 25rem; max-width: 90%; }
  button { margin: .5rem .25rem .5rem 0; }
  pre { white-space: pre-wrap; overflow-wrap: anywhere; }
</style>
<p id="status" role="status">Connecting</p>
<p id="connect-appearance">No connect appearance</p>
<p id="message-appearance">No appearance message</p>
<label>Long symbol <input id="long" value="binance:usdm_futures:BTCUSDT"></label>
<label>Short symbol <input id="short" value="okx:swap:BTC-USDT-SWAP"></label>
<label>Storage value <input id="value" value="test panel"></label>
<button data-op="opportunities.read">Read opportunities</button>
<button data-op="watch.add">Add watch</button>
<button data-op="watch.add" data-anchor="true">Add watch with anchor</button>
<button data-op="watch.status">Read watch status</button>
<button data-op="watch.open">Open existing watch</button>
<button data-op="watch.open" data-unknown="true">Open unknown watch</button>
<button data-op="xsec.import">Import legacy xsec state</button>
<button data-op="xsec.import" data-again="true">Import legacy xsec state again</button>
<button data-op="storage.get">Read storage</button>
<button data-op="storage.set">Write storage</button>
<button data-op="unknown">Send unknown operation</button>
<pre id="result" aria-live="polite"></pre>
<script>
  const status = document.getElementById("status");
  const result = document.getElementById("result");
  const connectAppearance = document.getElementById("connect-appearance");
  const messageAppearance = document.getElementById("message-appearance");
  const nonce = new URLSearchParams(location.hash.slice(1)).get("arbitern");
  let port, sequence = 0;
  const full = (value) => String(value);
  const pair = (unknown) => ({
    long: unknown ? "binance:usdm_futures:UNKNOWN" : full(document.getElementById("long").value),
    short: full(document.getElementById("short").value),
  });
  window.addEventListener("message", (event) => {
    if (event.source !== parent || event.data?.protocol !== 1) return;
    if (event.data.type === "arbitern:probe") {
      parent.postMessage({ type: "arbitern:hello", nonce }, event.origin);
    } else if (event.data.type === "arbitern:connect" && event.ports.length === 1) {
      connectAppearance.textContent = JSON.stringify({ theme: event.data.theme, lang: event.data.lang });
      port = event.ports[0];
      port.onmessage = ({ data }) => {
        if (data?.type === "appearance") {
          messageAppearance.textContent = JSON.stringify({ theme: data.theme, lang: data.lang });
        } else {
          result.textContent = JSON.stringify(data);
        }
      };
      port.postMessage({ type: "ack", protocol: 1 });
      status.textContent = "Connected";
    }
  });
  window.addEventListener("pagehide", () => {
    port?.postMessage({ type: "bye" });
    port?.close();
  });
  for (const button of document.querySelectorAll("button[data-op]")) {
    button.onclick = () => {
      result.textContent = "";
      const op = button.dataset.op;
      let args;
      if (op === "watch.add") args = { ...pair(false), ...(button.dataset.anchor ? { anchorRatio: 1.234 } : {}) };
      else if (op === "watch.status") args = { pairs: [pair(false), pair(true)] };
      else if (op === "watch.open") args = pair(button.dataset.unknown === "true");
      else if (op === "xsec.import") args = {};
      else args = { key: "demo", value: document.getElementById("value").value };
      port?.postMessage({ type: "request", id: String(++sequence), op, args });
    };
  }
</script>
</html>`;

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
    state.opportunities[0].regression_ratio = "1.234";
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
    const capabilities = ["opportunities.read", "storage.get", "storage.set", "watch.add",
      "watch.status", "watch.open", "xsec.import"];
    await page.route(`${workbench.origin}/plugins/registry.json`, (route) => route.fulfill({ json: available ? [
      { id: "test-panel", version: "1.0.0", entry: `${pluginOrigin}/panel.html?id=test-panel`, title: "Test panel", capabilities },
      { id: "xsec", version: "1.0.0", entry: `${pluginOrigin}/panel.html?id=xsec`, title: "Xsec panel", capabilities },
      { id: "offline", version: "1.0.0", entry: `${pluginOrigin}/offline`, title: "Offline panel", capabilities: [] },
    ] : [] }));
    await page.route(`${pluginOrigin}/panel.html**`, (route) => route.fulfill({ body: PANEL_HTML, contentType: "text/html" }));
    await page.route(`${pluginOrigin}/offline`, (route) => route.fulfill({ status: 503, body: "Unavailable" }));
    const runtimeEntry = "/plugin-panels/runtime-probe/index.html";
    const runtimeCalls = [];
    const runtimePanel = fs.readFileSync(path.join(__dirname, "../plugins/fixtures/runtime-probe/panel/index.html"), "utf8");
    const packageManifest = JSON.parse(fs.readFileSync(path.join(__dirname, "../plugins/fixtures/runtime-probe/plugin.json"), "utf8"));
    const emptyPermissions = { net: [], core: { scopes: [], grants: { cardIds: [], commandCardIds: [], symbolKeys: [] } } };
    const packageCalls = [];
    const packageView = {
      ...packageManifest, source: "uploaded", enabled: false, status: "disabled",
      effectivePermissions: emptyPermissions, settings: { ...packageManifest.defaults },
    };
    let installedPackage;
    await page.route(`${workbench.origin}${runtimeEntry}`, (route) => route.fulfill({
      status: 200,
      body: runtimePanel,
      headers: {
        "content-type": "text/html",
        "content-security-policy": "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; connect-src 'none'; frame-ancestors 'self'",
      },
    }));
    await page.route("**/api/v1/**", async (route) => {
      const target = new URL(route.request().url()).pathname;
      if (target === "/api/v1/plugin-registry") {
        return route.fulfill({ json: available ? [{
          id: "runtime-probe", runtime: true, title: "Runtime probe", version: "1.0.0",
          entry: runtimeEntry, capabilities: ["echo"],
        }] : [] });
      }
      if (target.startsWith("/api/v1/plugin-packages/") && target.endsWith("/panel")) {
        const headers = await route.request().allHeaders();
        assert.equal(headers["x-csrf-token"], "mock-csrf");
        assert.match(headers.cookie, /arbitern_session=mock-session/);
        const body = route.request().postDataJSON();
        runtimeCalls.push({ target, body });
        return route.fulfill({ json: body.args });
      }
      if (target.startsWith("/api/v1/plugin-packages")) {
        const method = route.request().method();
        if (method === "GET") return route.fulfill({ json: installedPackage ? [installedPackage] : [] });
        const headers = await route.request().allHeaders();
        assert.equal(headers["x-csrf-token"], "mock-csrf");
        if (method === "POST") {
          assert.equal(headers["content-type"], "application/zip");
          assert.equal(route.request().postDataBuffer().subarray(0, 2).toString(), "PK");
          installedPackage = { ...packageView };
          return route.fulfill({ status: 201 });
        }
        assert.equal(target, "/api/v1/plugin-packages/runtime-probe");
        if (method === "DELETE") {
          installedPackage = undefined;
          return route.fulfill({ status: 204 });
        }
        const update = route.request().postDataJSON();
        packageCalls.push(update);
        if (typeof update.enabled === "boolean") {
          installedPackage.enabled = update.enabled;
          installedPackage.status = update.enabled ? "ready" : "disabled";
        }
        if (update.approval) installedPackage.effectivePermissions = update.approval;
        if (update.settings) installedPackage.settings = { ...installedPackage.settings, ...update.settings };
        return route.fulfill({ status: 204 });
      }
      if (route.request().method() === "POST" && target === "/api/v1/opportunities") {
        const headers = await route.request().allHeaders();
        assert.equal(headers["x-csrf-token"], "mock-csrf");
        assert.match(headers.cookie, /arbitern_session=mock-session/);
      }
      await handleApi(route, state);
    });
    await page.routeWebSocket("**/api/v1/stream", (socket) => socket.send(snapshotEvent(state)));

    await page.goto(workbench.origin);
    await page.evaluate(() => {
      localStorage.setItem("arbitern.wb.xsec-groups", JSON.stringify([{ id: "legacy", name: "Legacy group", members: [] }]));
      localStorage.setItem("arbitern.wb.xsec-selected", JSON.stringify("legacy"));
    });
    await page.getByRole("button", { name: "稍后设置" }).click();
    const tab = page.getByRole("tab", { name: "Test panel" });
    await tab.click();
    const iframe = page.locator('iframe[title="Test panel"]');
    assert.equal(await iframe.getAttribute("sandbox"), "allow-scripts");
    const panel = iframe.contentFrame();
    const connected = panel.getByText("Connected", { exact: true });
    const result = panel.locator("#result");
    const connectAppearance = panel.locator("#connect-appearance");
    const messageAppearance = panel.locator("#message-appearance");
    const invoke = async (button, expected) => {
      await panel.getByRole("button", { name: button, exact: true }).click();
      await result.filter({ hasText: expected }).waitFor();
      return JSON.parse(await result.innerText());
    };
    await connected.waitFor();
    assert.equal(await result.evaluate(() => window.origin), "null");
    await connectAppearance.filter({ hasText: '"theme":"dark"' }).waitFor();
    assert.deepEqual(JSON.parse(await connectAppearance.innerText()), { theme: "dark", lang: "zh-Hans" });
    await messageAppearance.filter({ hasText: '"theme":"dark"' }).waitFor();
    assert.deepEqual(JSON.parse(await messageAppearance.innerText()), { theme: "dark", lang: "zh-Hans" });
    await page.getByRole("button", { name: "切换深浅主题" }).click();
    await messageAppearance.filter({ hasText: '"theme":"light"' }).waitFor();
    assert.deepEqual(JSON.parse(await messageAppearance.innerText()), { theme: "light", lang: "zh-Hans" });
    assert.equal((await invoke("Send unknown operation", "operation_not_allowed")).ok, false);
    assert.equal((await invoke("Read opportunities", '"source":"mock"')).ok, true);
    const testWatchStatus = await invoke("Read watch status", '"watched":true');
    assert.equal(testWatchStatus.ok, true);
    assert.deepEqual(testWatchStatus.result, [
      { watched: true, baseline: 1.234 },
      { watched: false, baseline: null },
    ]);
    assert.equal((await invoke("Open unknown watch", "request_failed")).ok, false);
    assert.equal((await invoke("Import legacy xsec state", "request_failed")).ok, false);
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
    assert.equal((await invoke("Add watch with anchor", "request_failed")).ok, false);
    assert.equal(writes().length, 0);
    const add = () => panel.getByRole("button", { name: "Add watch", exact: true }).click();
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

    await page.getByRole("tab", { name: "Xsec panel" }).click();
    const xsecIframe = page.locator('iframe[title="Xsec panel"]');
    const xsec = xsecIframe.contentFrame();
    const xsecConnected = xsec.getByText("Connected", { exact: true });
    const xsecResult = xsec.locator("#result");
    const invokeXsec = async (button, expected) => {
      await xsec.getByRole("button", { name: button, exact: true }).click();
      await xsecResult.filter({ hasText: expected }).waitFor();
      return JSON.parse(await xsecResult.innerText());
    };
    await xsecConnected.waitFor();
    assert.deepEqual(JSON.parse(await xsec.locator("#connect-appearance").innerText()), { theme: "light", lang: "zh-Hans" });
    assert.deepEqual((await invokeXsec("Import legacy xsec state", '"selected":"legacy"')).result, {
      groups: [{ id: "legacy", name: "Legacy group", members: [] }], selected: "legacy",
    });
    const secondImport = await invokeXsec("Import legacy xsec state again", '"result":null');
    assert.equal(secondImport.ok, true);
    assert.equal(secondImport.result, null);
    assert.deepEqual((await invokeXsec("Read watch status", '"watched":true')).result, [
      { watched: true, baseline: 1.234 },
      { watched: false, baseline: null },
    ]);
    assert.equal((await invokeXsec("Open unknown watch", "request_failed")).ok, false);
    await xsec.getByLabel("Short symbol").fill(ETH_SHORT);
    await xsec.getByRole("button", { name: "Add watch with anchor" }).click();
    await dialog.getByText("买入 binance:usdm_futures:BTCUSDT，卖出 okx:swap:ETH-USDT-SWAP。").waitFor();
    await dialog.getByRole("button", { name: "确认加入自选" }).click();
    await xsecResult.filter({ hasText: "opportunity_id" }).waitFor();
    assert.equal(writes().at(-1).body.regression_ratio, "1.234");
    await xsec.getByLabel("Short symbol").fill(SHORT);
    await xsec.getByRole("button", { name: "Open existing watch", exact: true }).click();
    await xsecIframe.waitFor({ state: "detached" });

    await page.getByRole("tab", { name: "Runtime probe" }).click();
    const runtimeFrame = page.locator('iframe[title="Runtime probe"]');
    assert.equal(await runtimeFrame.getAttribute("sandbox"), "allow-scripts");
    const runtime = runtimeFrame.contentFrame();
    const runtimeResult = runtime.locator("#result");
    await runtime.getByText("Connected", { exact: true }).waitFor();
    assert.equal(await runtimeResult.evaluate(() => self.origin), "null");
    assert.equal(await runtimeResult.evaluate(async () => {
      try {
        await fetch("/api/v1/plugin-packages/runtime-probe/panel", {
          method: "POST", body: JSON.stringify({ op: "echo", args: 5 }),
        });
        return false;
      } catch {
        return true;
      }
    }), true);
    await runtime.getByRole("button", { name: "Echo to runtime" }).click();
    await runtimeResult.filter({ hasText: '"probe":true' }).waitFor();
    assert.deepEqual(runtimeCalls, [{ target: "/api/v1/plugin-packages/runtime-probe/panel",
      body: { op: "echo", args: { probe: true } } }]);
    await runtime.getByRole("button", { name: "Send undeclared operation" }).click();
    await runtimeResult.filter({ hasText: "operation_not_allowed" }).waitFor();
    assert.equal(runtimeCalls.length, 1);

    await page.getByRole("tab", { name: "设置", exact: true }).click();
    const settings = page.locator(".spage");
    await settings.getByRole("tab", { name: "插件", exact: true }).click();
    await settings.getByText("还没有插件").waitFor();
    await settings.locator('input[type="file"]').setInputFiles({
      name: "runtime-probe.zip", mimeType: "application/zip", buffer: Buffer.from("PK test archive"),
    });
    const pkg = settings.getByRole("row").filter({ hasText: "Runtime probe" });
    await pkg.getByRole("button", { name: "停用", exact: true }).click();
    await pkg.getByText("就绪", { exact: true }).waitFor();
    assert.deepEqual(packageCalls[0], { enabled: true, approval: emptyPermissions });
    await pkg.getByRole("button", { name: "授权与设置" }).click();
    await settings.getByRole("textbox", { name: "Core 权限范围" }).fill("read:events");
    await settings.getByRole("textbox", { name: "label", exact: true }).fill("updated");
    await settings.getByRole("button", { name: "保存", exact: true }).click();
    await settings.getByText("插件设置已保存").waitFor();
    assert.deepEqual(packageCalls[1].approval.core.scopes, ["read:events"]);
    assert.equal(packageCalls[1].settings.label, "updated");
    await pkg.getByRole("button", { name: "启用", exact: true }).click();
    await pkg.getByText("停用", { exact: true }).first().waitFor();
    await pkg.getByRole("button", { name: "删除", exact: true }).click();
    await page.getByRole("alertdialog").getByRole("button", { name: "删除", exact: true }).click();
    await settings.getByText("还没有插件").waitFor();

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
    assert.equal(await page.getByRole("tab", { name: "Xsec panel" }).count(), 0);
    assert.equal(await page.getByRole("tab", { name: "Offline panel" }).count(), 0);
    assert.deepEqual(errors, [], JSON.stringify(documentRequests));
    console.log("Plugin host passed (sandbox, handshake, capabilities, storage, stale port, watch confirmation, runtime RPC isolation, ZIP and package management, unavailable, empty registry)");
  } finally {
    await browser?.close();
    await Promise.all([workbench.server, plugin.server].map((server) => new Promise((resolve) => server.close(resolve))));
  }
}

run().catch((error) => { console.error(error); process.exitCode = 1; });
