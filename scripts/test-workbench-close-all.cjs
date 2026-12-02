#!/usr/bin/env node

const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { chromium } = require(process.env.ARBITERN_PLAYWRIGHT_MODULE || "playwright");

const ROOT = require("node:path").resolve(__dirname, "..");
const UI = require("node:path").join(ROOT, "web", "control-ui");
const BASE = "http://127.0.0.1:5192";
const localUrl = (value) => { const url = new URL(value); return url.hostname === "127.0.0.1" && url.port === "5192"; };
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function waitFor(fn, timeout = 10_000) {
  const until = Date.now() + timeout;
  while (Date.now() < until) { if (await fn()) return; await sleep(100); }
  throw new Error(`timeout after ${timeout}ms`);
}
async function stop(child) {
  if (!child?.pid || child.exitCode != null) return;
  try { process.kill(-child.pid, "SIGTERM"); } catch { child.kill("SIGTERM"); }
  await Promise.race([new Promise((resolve) => child.once("exit", resolve)), sleep(3000)]);
}

async function run() {
  let server, browser, context;
  const outside = [], failed = [], pageErrors = [];
  try {
    server = spawn("npm", ["run", "dev", "--", "--host", "127.0.0.1", "--port", "5192"], {
      cwd: UI, env: { ...process.env, ARBITERN_MOCK: "1" }, detached: true, stdio: "ignore",
    });
    await waitFor(async () => {
      try {
        const response = await fetch(`${BASE}/api/v1/setup/status`);
        return response.ok && (await response.json()).auth_required === false;
      } catch { return false; }
    }, 30_000);

    browser = await chromium.launch({ headless: true, ...(process.env.ARBITERN_TEST_BROWSER_PATH ? { executablePath: process.env.ARBITERN_TEST_BROWSER_PATH } : {}) });
    context = await browser.newContext({ baseURL: BASE, serviceWorkers: "block", viewport: { width: 1440, height: 900 } });
    await context.route("**/*", async (route) => {
      const url = new URL(route.request().url());
      if (url.origin !== BASE) { outside.push(url.href); return route.abort(); }
      return route.continue();
    });
    if (typeof context.routeWebSocket === "function") await context.routeWebSocket("**/*", (socket) => {
      if (!localUrl(socket.url())) { outside.push(socket.url()); return socket.close(); }
      return socket.connectToServer();
    });
    const page = await context.newPage();
    page.on("pageerror", (error) => pageErrors.push(String(error)));
    page.on("requestfailed", (request) => { if (request.failure()?.errorText !== "net::ERR_ABORTED") failed.push(`${request.method()} ${request.url()}`); });
    await page.goto("/", { waitUntil: "domcontentloaded" });

    const matrix = await page.evaluate(async () => {
      const { draftFromRecord, updateRequestFromDraft } = await import("/src/workbench/ruleDraft.ts");
      const { items } = await (await fetch("/api/v1/hedgings")).json();
      const record = items.find((r) => r.hedging.id === "h-btc-sf");
      const draft = draftFromRecord(record, "percent");
      const ctx = { aContract: false, bContract: true, hasPosition: true, levLimits: { A: null, B: null } };
      const status = (s, quantity, reduceOnly) => updateRequestFromDraft(
        { ...record, hedging: { ...record.hedging, status: s, quantity } },
        { ...draft, reduceOnly }, ctx, "percent",
      ).status;
      return {
        running: status("running", 100, false), reduceOnly: status("reduce-only", 100, true),
        enterReduceOnly: status("running", 100, true), leaveReduceOnly: status("reduce-only", 100, false),
        disabled: status("disabled", 100, false), manualClose: status("reduce-only", 0, false),
        completed: status("disabled", 0, false), completedReduceOnlyDraft: status("disabled", 0, true),
      };
    });
    assert.deepEqual(matrix, {
      running: "running", reduceOnly: "reduce-only", enterReduceOnly: "reduce-only", leaveReduceOnly: "running",
      disabled: "disabled", manualClose: "reduce-only", completed: "disabled", completedReduceOnlyDraft: "disabled",
    });

    const card = page.locator('article.wb-card[aria-label="BTC BN 现货 对 OKX 合约"]');
    await card.waitFor({ state: "visible" });
    await card.locator(".cname").click();
    const dialog = page.getByRole("dialog", { name: "策略设置" });
    const detail = page.getByRole("complementary", { name: "策略摘要与最近记录" });
    await detail.getByRole("button", { name: "编辑策略", exact: true }).click();
    await dialog.waitFor({ state: "visible" });
    const entry = dialog.locator("#f-entry"), oldEntry = await entry.inputValue();
    await entry.fill(String(Number(oldEntry) + 1));
    await dialog.getByRole("button", { name: "仓位", exact: true }).click();
    const close = dialog.getByRole("button", { name: "平掉全部仓位", exact: true });
    await close.waitFor({ state: "visible" });
    await close.click();
    const confirm = page.getByRole("alertdialog", { name: "平掉全部仓位？" });
    const closeRequest = page.waitForRequest((r) => r.url().endsWith("/api/v1/hedgings/h-btc-sf/close") && r.method() === "POST");
    await confirm.getByRole("button", { name: "平掉全部仓位", exact: true }).click();
    assert.equal((await closeRequest).postData(), null);
    await dialog.getByRole("button", { name: "常用", exact: true }).click();
    const editorToggle = dialog.getByRole("switch");
    await waitFor(() => editorToggle.isDisabled());
    assert.equal(await editorToggle.getAttribute("aria-checked"), "false");

    const save = dialog.getByRole("button", { name: "保存", exact: true });
    assert.equal(await save.isDisabled(), true);
    await waitFor(() => card.getByRole("switch").isDisabled());
    assert.match(await card.textContent(), /已暂停 · 平仓中/);
    await waitFor(async () => (await card.getByText("已暂停", { exact: true }).count()) > 0 && !(await card.textContent()).includes("平仓中") && !(await card.getByRole("switch").isDisabled()), 15_000);
    assert.equal(await card.getByRole("switch").getAttribute("aria-checked"), "false");

    const updateRequest = page.waitForRequest((r) => r.url().endsWith("/api/v1/hedgings/h-btc-sf") && r.method() === "PUT");
    await save.click();
    const body = (await updateRequest).postDataJSON();
    assert.equal(body.status, "disabled");
    assert.equal(Number(body.quantity), 0);
    await dialog.waitFor({ state: "hidden" });
    assert.deepEqual({ outside, failed, pageErrors }, { outside: [], failed: [], pageErrors: [] });
    console.log(JSON.stringify({ ok: true, matrix, saved: { status: body.status, quantity: body.quantity }, complete: "disabled/paused" }));
  } catch (error) {
    console.error(JSON.stringify({ ok: false, error: String(error.stack || error), outside, failed, pageErrors }, null, 2));
    process.exitCode = 1;
  } finally {
    await context?.close().catch(() => {});
    await browser?.close().catch(() => {});
    await stop(server);
  }
}

void run();
