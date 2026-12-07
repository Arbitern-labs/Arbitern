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
    global.localStorage = { getItem: () => null, setItem() {}, removeItem() {} };
    const { DetailSide } = await server.ssrLoadModule("/src/workbench/Detail.tsx");
    const { WatchList } = await server.ssrLoadModule("/src/workbench/WatchList.tsx");

    const zero = { quantity: 0, base: "XAU" };
    const bPosition = { quantity: 0.08, base: "CL" };
    assert.equal(positionQuantityText(zero), "0 XAU");
    assert.equal(positionQuantityText({ quantity: null, base: "XAU" }), "--");
    assert.equal(closeDisplayLeg([zero, bPosition]).base, "CL");
    assert.equal(closeDisplayLeg([{ quantity: 1, base: "XAU" }, bPosition]).base, "XAU");

    const leg = (marker, base, quantity, notional) => ({
      marker, base, quantity, notional, market: "binance-futures", pair: `${base}USDT`, short: `BN ${base}`,
      premiumIndex: null, fundingRate: null, fundingHours: null, nextSettle: null, fundingApplicable: false, liqDistance: null,
    });
    const legs = [leg("A", "XAU", 0, 0), leg("B", "CL", 0.08, 8)];
    const side = ({ market, pair, base, quantity, notional }, direction) => ({
      leg: { market, pair },
      pair: { base, quote: "USDT" },
      position: { quantity, notional, direction },
    });
    const record = {
      name: "XAU–CL",
      hedging: {
        id: "h-xau-cl", status: "reduce-only", quantity: 0, strategy: "spread-threshold-position",
        params: [null, 30, 5],
      },
      execution: { disable_open: false, mode: "standard", slippage_ticks: 5 },
      latest_episode: null,
      long: side(legs[0], "buy"),
      short: side(legs[1], "sell"),
    };
    const view = {
      id: record.hedging.id, name: record.name, status: "disabled", closing: true, ratio: false,
      openBps: null, closeBps: null, midBps: null, entryBps: null, exitBps: null, liveExitBps: null, ratioText: null, exitNote: null,
      hasPosition: true, quote: "USDT", legs,
      roundProfit: null, liqDistance: null, maxNotional: null, minOrder: null, maxOrder: null,
      diagnostic: "人工清仓等待本腿可执行数量，其他腿继续处理。", stale: false,
      state: { tone: "mute", text: "已暂停 · 平仓中" }, entryHit: false, exitHit: false,
    };
    const noop = () => {};
    // 右栏「策略规则」：平仓按钮显示仍有仓位那条腿的数量，不显示已经为 0 的腿
    const renderCard = () => reactServer.renderToStaticMarkup(react.createElement(DetailSide, {
      record, view, draft: null, busy: false, walletOf: () => null,
      onEdit: noop, onToggle: noop, onSaveDraft: noop, onRevertDraft: noop, onCloseAll: noop, onOneClickOpen: noop, onRestore: noop,
    }));
    const markup = renderCard();
    assert.match(markup, /平仓<small>0\.08 CL<\/small>/);
    assert.doesNotMatch(markup, /平仓<small>0 XAU<\/small>/);
    assert.match(markup, /已暂停 · 平仓中/);
    // 左栏自选：执行异常显示「需处理」，并标出有持仓
    const list = reactServer.renderToStaticMarkup(react.createElement(WatchList, {
      items: [{ id: view.id, view, record }], selectedId: view.id, onSelect: noop, onMenu: noop, onAdd: noop,
    }));
    assert.match(list, /需处理/);
    assert.match(list, /class="wpos">持仓</);

    global.document = { cookie: "", documentElement: { lang: "" } };
    const { activateLanguage } = await server.ssrLoadModule("/src/i18n/index.ts");
    await activateLanguage("en");
    assert.match(renderCard(), />Close<small>0\.08 CL<\/small>/);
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

    console.log(JSON.stringify({ ok: true, button: "平仓 0.08 CL", zeroPosition: "0 XAU", unknownPosition: "--", closeBody: null }));
  } finally {
    await server.close();
  }
}

run().catch((error) => {
  console.error(error.stack || error);
  process.exitCode = 1;
});
