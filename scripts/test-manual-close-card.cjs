#!/usr/bin/env node

const assert = require("node:assert/strict");
const path = require("node:path");
const { pathToFileURL } = require("node:url");

const ROOT = path.resolve(__dirname, "..");
const UI = path.join(ROOT, "web", "control-ui");

async function run() {
  const viteModule = await import(pathToFileURL(require.resolve("vite", { paths: [UI] })).href);
  const react = await import(pathToFileURL(require.resolve("react", { paths: [UI] })).href);
  const reactServer = await import(pathToFileURL(require.resolve("react-dom/server", { paths: [UI] })).href);
  const server = await viteModule.createServer({ root: UI, server: { middlewareMode: true }, appType: "custom" });
  try {
    const { closeDisplayLeg, positionQuantityText } = await server.ssrLoadModule("/src/workbench/cardModel.ts");
    const { StrategyCard } = await server.ssrLoadModule("/src/workbench/StrategyCard.tsx");

    const zero = { quantity: 0, base: "XAU" };
    const bPosition = { quantity: 0.08, base: "CL" };
    assert.equal(positionQuantityText(zero), "0 XAU");
    assert.equal(positionQuantityText({ quantity: null, base: "XAU" }), "--");
    assert.equal(closeDisplayLeg([zero, bPosition]).base, "CL");
    assert.equal(closeDisplayLeg([{ quantity: 1, base: "XAU" }, bPosition]).base, "XAU");

    const record = {
      name: "XAU–CL",
      hedging: {
        id: "h-xau-cl", status: "reduce-only", quantity: 0, strategy: "spread-threshold-position",
        params: [null, 30, 5],
      },
      execution: { disable_open: false },
      latest_episode: null,
    };
    const leg = (marker, base, quantity, notional) => ({
      marker, base, quantity, notional, market: "binance-futures", pair: `${base}USDT`, short: `BN ${base}`,
      premiumIndex: null, fundingRate: null, fundingHours: null, nextSettle: null, fundingApplicable: false, liqDistance: null,
    });
    const view = {
      id: record.hedging.id, name: record.name, status: "disabled", closing: true, ratio: false,
      openBps: null, closeBps: null, midBps: null, entryBps: null, exitBps: null, liveExitBps: null, ratioText: null, exitNote: null,
      hasPosition: true, quote: "USDT", legs: [leg("A", "XAU", 0, 0), leg("B", "CL", 0.08, 8)],
      roundProfit: null, liqDistance: null, maxNotional: null, minOrder: null, maxOrder: null,
      diagnostic: "人工清仓等待本腿可执行数量，其他腿继续处理。", stale: false,
      state: { tone: "mute", text: "已暂停 · 平仓中" }, entryHit: false, exitHit: false,
    };
    const markup = reactServer.renderToStaticMarkup(react.createElement(StrategyCard, {
      record, view, selected: false, dense: false, busy: false,
      actions: { onSelect() {}, onMenu() {}, onToggle() {}, onOneClick() {} },
      drag: { onDragStart() {}, onDragOver() {}, onDrop() {}, onDragEnd() {}, mark: "", dragging: false },
    }));
    assert.match(markup, /清仓<small>0\.08 CL<\/small>/);
    assert.doesNotMatch(markup, /清仓<small>0 XAU<\/small>/);
    assert.match(markup, />0 XAU<\/span>/);
    assert.match(markup, /人工清仓等待本腿可执行数量，其他腿继续处理。/);

    global.document = { cookie: "", documentElement: { lang: "" } };
    const { activateLanguage } = await server.ssrLoadModule("/src/i18n/index.ts");
    await activateLanguage("en");
    const englishMarkup = reactServer.renderToStaticMarkup(react.createElement(StrategyCard, {
      record, view, selected: false, dense: false, busy: false,
      actions: { onSelect() {}, onMenu() {}, onToggle() {}, onOneClick() {} },
      drag: { onDragStart() {}, onDragOver() {}, onDrop() {}, onDragEnd() {}, mark: "", dragging: false },
    }));
    assert.match(englishMarkup, /Close<small>0\.08 CL<\/small>/);
    await activateLanguage("zh-CN");

    let request;
    global.fetch = async (input, init) => {
      request = { input, init };
      return new Response(null, { status: 202 });
    };
    const { oneClickClose } = await server.ssrLoadModule("/src/workbench/oneClick.ts");
    await oneClickClose(record);
    assert.equal(request.input, "/api/v1/hedgings/h-xau-cl/close");
    assert.equal(request.init.method, "POST");
    assert.equal(request.init.body, undefined);

    console.log(JSON.stringify({ ok: true, button: "清仓 0.08 CL", zeroPosition: "0 XAU", unknownPosition: "--", closeBody: null }));
  } finally {
    await server.close();
  }
}

run().catch((error) => {
  console.error(error.stack || error);
  process.exitCode = 1;
});
