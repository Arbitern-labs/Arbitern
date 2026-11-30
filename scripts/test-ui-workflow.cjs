#!/usr/bin/env node

// Isolated control-console workflow smoke test.
//
// This intentionally serves the already-built PWA from a throw-away local HTTP
// server. Every API and WebSocket request is mocked in Playwright; no request is
// proxied to the Rust control service (or to an exchange).

const assert = require("node:assert/strict");
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const PLAYWRIGHT_MODULE = process.env.ARBITERN_PLAYWRIGHT_MODULE || "playwright";
const { chromium } = require(PLAYWRIGHT_MODULE);
const TEST_BROWSER_PATH = process.env.ARBITERN_TEST_BROWSER_PATH || "";

const REPO_ROOT = path.resolve(__dirname, "..");
const DIST_ROOT = process.env.ARBITERN_TEST_DIST_ROOT || path.join(REPO_ROOT, "web", "control-ui", "dist");
const SCREENSHOT_PATH = path.join("/tmp", "arbitern-ui-workflow.png");
const STRATEGY_CARD_SCREENSHOT_PATH = path.join("/tmp", "arbitern-strategy-card.png");
const CARD_CONTROLS_DESKTOP_SCREENSHOT_PATH = path.join("/tmp", "arbitern-card-controls-1440.png");
const CARD_CONTROLS_MOBILE_SCREENSHOT_PATH = path.join("/tmp", "arbitern-card-controls-390.png");
const DIAGNOSTIC_SCREENSHOT_PATH = path.join("/tmp", "arbitern-ui-execution-diagnostic-detail.png");
const SPREAD_LINE_DESKTOP_SCREENSHOT_PATH = path.join("/tmp", "arbitern-spread-line-desktop.png");
const SPREAD_LINE_MOBILE_SCREENSHOT_PATH = path.join("/tmp", "arbitern-spread-line-mobile.png");
const POSITION_LADDER_DESKTOP_SCREENSHOT_PATH = path.join("/tmp", "arbitern-position-ladder-desktop.png");
const POSITION_LADDER_MOBILE_SCREENSHOT_PATH = path.join("/tmp", "arbitern-position-ladder-mobile.png");
const ASTRO_POSITION_LADDER_DESKTOP_SCREENSHOT_PATH = path.join("/tmp", "arbitern-astro-position-ladder-desktop.png");
const ASTRO_POSITION_LADDER_MOBILE_SCREENSHOT_PATH = path.join("/tmp", "arbitern-astro-position-ladder-mobile.png");
const LEVERAGE_SELECTOR_SCREENSHOT_PATH = path.join("/tmp", "arbitern-ui-leverage-selector.png");
const LEVERAGE_SELECTOR_NARROW_SCREENSHOT_PATH = path.join("/tmp", "arbitern-ui-leverage-selector-narrow.png");
const FRACTIONAL_LEVERAGE_SELECTOR_SCREENSHOT_PATH = path.join("/tmp", "arbitern-ui-leverage-selector-fractional.png");
const STRATEGY_XAU_CL_DESKTOP_SCREENSHOT_PATH = path.join("/tmp", "arbitern-strategy-xau-cl-desktop.png");
const STRATEGY_XAU_CL_MOBILE_SCREENSHOT_PATH = path.join("/tmp", "arbitern-strategy-xau-cl-mobile.png");
const STRATEGY_BTC_ETH_DESKTOP_SCREENSHOT_PATH = path.join("/tmp", "arbitern-strategy-btc-eth-desktop.png");
const STRATEGY_BTC_ETH_MOBILE_SCREENSHOT_PATH = path.join("/tmp", "arbitern-strategy-btc-eth-mobile.png");
const PROFIT_SCREENSHOT_PATHS = [1366, 390, 320].map((width) => path.join("/tmp", `arbitern-profit-mock-${width}.png`));
const DEFAULT_TIMEOUT = 8_000;
const MAIN_TABS = ["交易", "监控", "利润", "交易所", "事件", "设置", "日志"];
const EXECUTION_LATENCY_VENUES = [
  ["binance", "Binance", "usdm_futures"],
  ["okx", "OKX", "swap"],
  ["bybit", "Bybit", "futures"],
  ["bitget", "Bitget", "futures"],
  ["gate", "Gate", "futures"],
  ["hyperliquid", "Hyperliquid", "futures"],
  ["aster", "Aster", "futures"],
  ["kraken", "Kraken", "futures"],
];
const EXPECTED_HEDGING_CARD_METRICS = [
  "10000 * 2 * (short.bid_price - long.ask_price) / (long.ask_price + short.bid_price)",
  "long.ask_price",
  "short.bid_price",
  "10000 * 2 * (short.ask_price - long.bid_price) / (long.bid_price + short.ask_price)",
  "long.premium_index",
  "short.premium_index",
  "long.funding_rate_next",
  "short.funding_rate_next",
  "long.settle_interval / 1000000",
  "short.settle_interval / 1000000",
  "long.settle_time_next / 1000000",
  "short.settle_time_next / 1000000",
  "long.funding_rate_upper",
  "short.funding_rate_upper",
  "long.funding_rate_lower",
  "short.funding_rate_lower",
];

const jsonHeaders = { "content-type": "application/json; charset=utf-8" };

function isoNow() {
  return new Date().toISOString();
}

function executionLatencyFixture(source = "order_request", overrides = {}) {
  return {
    generated_at: isoNow(),
    source,
    items: EXECUTION_LATENCY_VENUES.map(([venue, label, market_type]) => ({
      venue,
      label,
      market_type,
      status: "no_sample",
      rtt_ms: null,
      measured_at: null,
      ...(overrides[venue] || {}),
    })),
  };
}

function market(venue, market_type, instrument, name, kind = market_type === "spot" ? "spot" : "contract", base_asset) {
  return {
    venue,
    market_type,
    instrument,
    name,
    kind,
    base_asset: base_asset ?? (instrument.startsWith("ETH") ? "ETH" : "BTC"),
    quote_asset: "USDT",
  };
}

const MARKETS = [
  market("binance", "usdm_futures", "BTCUSDT", "BTC / USDT U 本位合约"),
  market("okx", "swap", "BTC-USDT-SWAP", "BTC-USDT 永续"),
  market("binance", "usdm_futures", "ETHUSDT", "ETH / USDT U 本位合约"),
  market("okx", "swap", "ETH-USDT-SWAP", "ETH-USDT 永续"),
  market("binance", "spot", "BTCUSDT", "BTC / USDT 现货"),
  market("okx", "spot", "BTC-USDT", "BTC-USDT 现货"),
  market("binance", "usdm_futures", "XAUUSDT", "XAU / USDT U 本位合约", "contract", "XAU"),
  market("binance", "usdm_futures", "CLUSDT", "CL / USDT U 本位合约", "contract", "CL"),
  market("binance", "spot", "XAUUSDT", "XAU / USDT 现货", "spot", "XAU"),
  market("binance", "spot", "CLUSDT", "CL / USDT 现货", "spot", "CL"),
];

const ACCOUNTS = [
  {
    id: "account-binance-mock",
    venue: "binance",
    enabled_markets: ["usdm_futures", "spot"],
    available_markets: ["usdm_futures", "spot"],
    disabled: false,
    exchange_account_id: "mock-binance-account",
    alias: "Mock Binance",
    key_hint: "mock…",
    verification_status: "verified",
    verified_at: isoNow(),
    funds_permission_enabled: true,
    wallet_profile: "standard",
    runtime: {
      phase: "running",
      snapshot_revision: 1,
      stream_attempts: 1,
      stream_events: 1,
      last_snapshot_at: isoNow(),
      markets: [{
        market_type: "usdm_futures",
        phase: "running",
        status_message: "mock ready",
        snapshot_revision: 1,
        stream_attempts: 1,
        stream_events: 1,
        last_snapshot_at: isoNow(),
      }],
    },
  },
  {
    id: "account-okx-mock",
    venue: "okx",
    enabled_markets: ["swap", "spot"],
    available_markets: ["swap", "spot"],
    disabled: false,
    exchange_account_id: "mock-okx-account",
    alias: "Mock OKX",
    key_hint: "mock…",
    verification_status: "verified",
    verified_at: isoNow(),
    funds_permission_enabled: true,
    wallet_profile: "standard",
    runtime: {
      phase: "running",
      snapshot_revision: 1,
      stream_attempts: 1,
      stream_events: 1,
      last_snapshot_at: isoNow(),
      markets: [{
        market_type: "swap",
        phase: "running",
        status_message: "mock ready",
        snapshot_revision: 1,
        stream_attempts: 1,
        stream_events: 1,
        last_snapshot_at: isoNow(),
      }],
    },
  },
];

// Keep two usable Binance accounts so new drafts prove the stable ID-based
// default without exposing an account selector in the strategy form.
ACCOUNTS.push({
  ...ACCOUNTS[0],
  id: "account-binance-z",
  exchange_account_id: "mock-binance-account-z",
  alias: "Mock Binance Secondary",
});

function unverifiedOkxAccount(id, alias, discoveryError = "OKX API 凭据验证失败：API key 无效") {
  return {
    id,
    venue: "okx",
    enabled_markets: [],
    available_markets: [],
    disabled: false,
    exchange_account_id: "",
    alias,
    key_hint: "sho…",
    verification_status: "unverified",
    verified_at: "",
    funds_permission_enabled: false,
    wallet_profile: "standard",
    discovery_error: discoveryError,
  };
}

function opportunityFrom(first, second, id, threshold = "80") {
  return {
    id,
    symbol: `${first.instrument}/${second.instrument}`,
    status: "live",
    direction: "long_a_short_b",
    a_leg: { ...first, price: first.instrument.startsWith("ETH") ? "3000" : "50000", size: "1.5" },
    b_leg: { ...second, price: second.instrument.startsWith("ETH") ? "3002" : "50100", size: "1.2" },
    gross_spread_bps: "120",
    key_spread_threshold_bps: threshold,
    age_ms: 300,
    observed_at: isoNow(),
  };
}

function pairFromLeg(leg) {
  const base = MARKETS.find((item) => item.instrument === leg.pair)?.base_asset || "BTC";
  return {
    id: `${leg.market}:${leg.pair}`,
    market: leg.market,
    name: leg.pair,
    capabilities: {
      trade: { openLong: true, closeLong: true, openShort: true, closeShort: true },
      settlesFunding: true,
      reduceExemptMinNotional: true,
      candles: { lastPrice: true, markPrice: true, indexPrice: true, premiumIndex: true },
    },
    base,
    quote: "USDT",
    settle: "USDT",
    tickSize: 0.1,
    lotSize: 0.001,
    minNotional: 5,
    group: { name: base, underlying: base, divider: 1 },
  };
}

function hedgingFromRequest(request, id) {
  const long = {
    market: request.long.market,
    pair: request.long.pair,
    account: request.long.account,
  };
  const short = {
    market: request.short.market,
    pair: request.short.pair,
    account: request.short.account,
  };
  const entry = Number(request.entry_spread_bps);
  const exit = Number(request.exit_spread_bps);
  const maxPosition = Number(request.max_position_notional);
  const ratioRequest = request.futures_ratio;
  const entryRatio = ratioRequest ? Number(ratioRequest.entry_ratio) : null;
  const exitRatio = ratioRequest ? Number(ratioRequest.exit_ratio) : null;
  const positionValueRatio = ratioRequest ? Number(ratioRequest.position_value_ratio) : null;
  const regressionRatio = ratioRequest?.regression_ratio == null ? null : Number(ratioRequest.regression_ratio);
  const ratioStrategy = ratioRequest != null;
  const basePrice = request.long.pair.startsWith("ETH") ? 3_000 : 50_000;
  const hedgePrice = basePrice + (request.short.pair.startsWith("ETH") ? 2 : 100);
  const now = Date.now();
  return {
    name: request.name,
    hedging: {
      id,
      long,
      short,
      scale: 1,
      quantity: 0,
      status: request.enabled ? "running" : "disabled",
      strategy: ratioStrategy ? "futures-ratio-position" : "spread-threshold-position",
      params: ratioStrategy
        ? [maxPosition, entryRatio, exitRatio, positionValueRatio, regressionRatio]
        : [maxPosition, entry, exit],
      positionLadder: request.position_ladder ?? null,
      createdAt: Date.now(),
    },
    execution: {
      full_to_disable_open: request.full_to_disable_open ?? false,
      max_position_notional: maxPosition,
      min_order_notional: request.min_order_notional ?? "12",
      max_order_notional: request.max_order_notional ?? "100",
      slippage_ticks: Number(request.slippage_ticks ?? 5),
      mode: request.execution_mode ?? "standard",
      long_leverage: request.long_leverage,
      short_leverage: request.short_leverage,
    },
    execution_diagnostic: {
      code: "opening-balance-unavailable",
      message: "A 做多缺少结算/计价币可用余额，暂不提交双腿订单。",
    },
    long: {
      leg: long,
      pair: pairFromLeg(long),
      position: {
        pair: long.pair,
        direction: "buy",
        quantity: "0.5",
        liqPrice: String(basePrice * 0.9),
        notional: String(basePrice * 0.5),
        entryPrice: String(basePrice),
        valuationPrice: String(basePrice + 10),
        valuationSource: "last",
        priceChangeRate: "0.002",
        unrealizedPnl: "5",
      },
    },
    short: {
      leg: short,
      pair: pairFromLeg(short),
      position: {
        pair: short.pair,
        direction: "sell",
        quantity: "0.5",
        liqPrice: String(hedgePrice * 1.1),
        notional: String(hedgePrice * 0.5),
        entryPrice: String(hedgePrice),
        valuationPrice: String(hedgePrice - 10),
        valuationSource: "last",
        priceChangeRate: "-0.002",
        unrealizedPnl: "5",
      },
    },
    episode_count: 1,
    latest_episode: {
      id: `episode-${id}`,
      status: "open",
      open_spread_bps: ratioStrategy ? null : 123,
      close_spread_bps: ratioStrategy ? null : 88,
      ...(ratioStrategy ? {
        open_ratio: entryRatio - 0.01,
        close_ratio: exitRatio + 0.01,
      } : {}),
    },
    ...(ratioStrategy ? {
      futures_ratio: {
        open_ratio: entryRatio - 0.02,
        close_ratio: exitRatio + 0.02,
        open_spread_bps: null,
        close_spread_bps: null,
      },
    } : {}),
    metrics: [
      123, basePrice, hedgePrice, 88,
      0.0012, -0.0007, 0.0004, -0.0008,
      4 * 60 * 60 * 1000, 4 * 60 * 60 * 1000,
      now + 4 * 60 * 60 * 1000, now + 4 * 60 * 60 * 1000,
      0.005, 0.004, -0.002, -0.003,
    ],
  };
}

function makeMockState() {
  return {
    accounts: ACCOUNTS,
    accountCreates: [],
    accountRefreshes: [],
    accountDeletes: [],
    opportunities: [opportunityFrom(MARKETS[0], MARKETS[1], "opp-existing")],
    hedgings: [],
    episodes: [],
    episodeRequests: [],
    episodePageRequests: [],
    episodeListFailure: false,
    revision: 1,
    mutations: [],
    hedgingMetricRequests: [],
    catalogRequests: [],
    coinNameMappings: [],
    coinNameMappingRequests: [],
    previewGetCount: 0,
    previewRequests: [],
    leverageRequests: [],
    fractionalLeverageMode: false,
    emptyPositions: false,
    minuteRequests: [],
    adjustmentRequests: [],
    executionApiLatency: executionLatencyFixture(),
    executionApiLatencyRequests: 0,
    nextStatusUpdateDelayMs: 0,
    nextStatusUpdateFailure: null,
    expectedStatusUpdateFailures: 0,
    astroGlobalSettings: {
      settings: {
        max_hold: "0",
        mmr_forbid_open: "0",
        mmr_force_reduce: "0",
        liq_forbid_open: "0",
        liq_force_reduce: "0",
        adl_liq_clean: true,
      },
      configured: false,
      held_cost: "0",
    },
    websocketRoutes: new Set(),
  };
}

function bootstrap(state) {
  return {
    revision: state.revision,
    generated_at: isoNow(),
    opportunities: state.opportunities,
    records: [],
    settings: {
      indicators: 0,
      thresholds: 0,
      strategies: state.hedgings.length,
      statistics: 0,
      accounts: state.accounts.length,
      notifications: 0,
      tokens: 0,
    },
  };
}

function snapshotEvent(state) {
  return JSON.stringify({ type: "snapshot", data: bootstrap(state) });
}

function broadcast(state) {
  state.revision += 1;
  const payload = snapshotEvent(state);
  for (const websocket of state.websocketRoutes) {
    try {
      websocket.send(payload);
    } catch {
      state.websocketRoutes.delete(websocket);
    }
  }
}

function updateMockHedging(state, id, update) {
  state.hedgings = state.hedgings.map((record) => record.hedging.id === id
    ? {
      ...record,
      ...update,
      hedging: { ...record.hedging, ...(update.hedging || {}) },
    }
    : record);
  broadcast(state);
}

function jsonBody(request) {
  try {
    return JSON.parse(request.postData() || "{}");
  } catch {
    throw new Error(`mock received invalid JSON for ${request.method()} ${request.url()}`);
  }
}

function responseJson(route, value, status = 200) {
  return route.fulfill({ status, headers: jsonHeaders, body: JSON.stringify(value) });
}

function responseEmpty(route, status = 204) {
  // 200 with an empty JSON object keeps Chromium's fetch observable while
  // still satisfying the UI's `response.ok` contract. The mock never relies on
  // production-only response headers or persistence semantics.
  return responseJson(route, {}, status === 204 ? 200 : status);
}

function findMarket(query, venue, marketType) {
  return MARKETS.find((item) => item.instrument === query
    && (!venue || item.venue === venue)
    && (!marketType || item.market_type === marketType));
}

async function handleApi(route, state) {
  const request = route.request();
  const url = new URL(request.url());
  const pathname = url.pathname;
  const method = request.method().toUpperCase();
  const recordMutation = (body) => state.mutations.push({ method, url: pathname, body });

  if (pathname === "/api/v1/trading-reset") {
    if (method === "POST") {
      recordMutation(request.postDataJSON());
      state.tradingReset = { phase: "running", message: "正在停止策略与补仓", results: [] };
    }
    return responseJson(route, state.tradingReset || { phase: "idle", message: "", results: [] });
  }
  if (pathname === "/api/v1/setup/status" && method === "GET") {
    return responseJson(route, { auth_required: true, totp_enabled: false });
  }
  if (pathname === "/api/v1/auth/session" && method === "GET") {
    return responseJson(route, { totp_enabled: false });
  }
  if (pathname === "/api/v1/execution-api-latency" && method === "GET") {
    state.executionApiLatencyRequests += 1;
    return responseJson(route, state.executionApiLatency);
  }
  if (pathname === "/api/v1/astro/settings" && method === "GET") {
    return responseJson(route, state.astroGlobalSettings);
  }
  if (pathname === "/api/v1/astro/settings" && method === "PUT") {
    const body = jsonBody(request);
    assert.deepEqual(Object.keys(body).sort(), [
      "adl_liq_clean",
      "liq_forbid_open",
      "liq_force_reduce",
      "max_hold",
      "mmr_forbid_open",
      "mmr_force_reduce",
    ]);
    assert.equal(typeof body.adl_liq_clean, "boolean");
    for (const key of ["max_hold", "mmr_forbid_open", "mmr_force_reduce", "liq_forbid_open", "liq_force_reduce"]) {
      assert.equal(typeof body[key], "string", `${key} must remain a decimal string`);
    }
    recordMutation(body);
    state.astroGlobalSettings = { settings: body, configured: true, held_cost: state.astroGlobalSettings.held_cost };
    return responseJson(route, state.astroGlobalSettings);
  }
  if (pathname === "/api/v1/records" && method === "GET") return responseJson(route, []);
  if (pathname === "/api/v1/log-levels" && method === "GET") {
    return responseJson(route, { items: ["fatal", "error", "warn", "info", "debug", "trace"] });
  }
  if (pathname === "/api/v1/logs" && method === "GET") {
    return responseJson(route, { items: [], cursor: null });
  }
  if (pathname === "/api/v1/episodes" && method === "GET") {
    state.episodeRequests.push(url.searchParams.get("hedging"));
    state.episodePageRequests.push(Object.fromEntries(url.searchParams));
    if (state.episodeListFailure) {
      return responseJson(route, { error: { code: "mock_episode_list_failed", message: "利润读取失败" } }, 503);
    }
    const rows = state.episodes.filter((row) => (!url.searchParams.get("hedging") || row.episode.hedging === url.searchParams.get("hedging"))
      && (!url.searchParams.getAll("statuses").length || url.searchParams.getAll("statuses").includes(row.episode.status)));
    const offset = Number(url.searchParams.get("cursor") || 0);
    return responseJson(route, { items: rows.slice(offset, offset + 1), cursor: offset + 1 < rows.length ? String(offset + 1) : null });
  }
  const episodeMatch = pathname.match(/^\/api\/v1\/episodes\/([^/]+)(?:\/(fills|fundings))?$/);
  if (episodeMatch && method === "GET") {
    const row = state.episodes.find((item) => item.episode.id === episodeMatch[1]);
    assert(row, "known mock episode");
    if (episodeMatch[2] === "fills") return responseJson(route, { items: [
      { side: "long", item: { id: "round-fill-1", order: "order-1", pair: row.episode.long.pair, quantity: 167, price: .03528, fee: -.003535056, feeAsset: "USDT", reason: "user", timestamp: row.episode.openTime } },
      { side: "long", item: { id: "round-fill-2", order: "order-2", pair: row.episode.long.pair, quantity: -167, price: .03495, fee: -.003501984, feeAsset: "USDT", reason: "user", timestamp: row.episode.closeTime ?? row.episode.openTime } },
      { side: "short", item: { id: "round-fill-3", order: "order-3", pair: row.episode.short.pair, quantity: -167, price: .0358, fee: -.0033, feeAsset: "USDT", reason: "user", timestamp: row.episode.openTime } },
      { side: "short", item: { id: "round-fill-4", order: "order-4", pair: row.episode.short.pair, quantity: 167, price: .03558, fee: -.00325626, feeAsset: "USDT", reason: "user", timestamp: row.episode.closeTime ?? row.episode.openTime } },
    ], cursor: null });
    if (episodeMatch[2] === "fundings") return responseJson(route, { items: [], cursor: null });
    return responseJson(route, { item: row });
  }
  if (pathname === "/api/v1/accounts" && method === "POST") {
    const body = jsonBody(request);
    assert.equal(body.credential?.venue, "okx", "account workflow should submit an OKX credential");
    assert.equal(body.credential?.apiKey, "bad-key", "account workflow should allow a short invalid API key to submit");
    assert.equal(body.credential?.apiSecret, "bad-secret", "account workflow should allow a short invalid API secret to submit");
    assert.equal(body.credential?.passphrase, "bad-pass", "account workflow should allow a short invalid passphrase to submit");
    const id = `account-okx-unverified-${state.accountCreates.length + 1}`;
    const account = unverifiedOkxAccount(id, body.alias);
    state.accountCreates.push({ id, body });
    state.accounts = [account, ...state.accounts];
    recordMutation(body);
    return responseJson(route, { id, created: true });
  }
  const accountRefreshMatch = pathname.match(/^\/api\/v1\/accounts\/([^/]+)\/refresh$/);
  if (accountRefreshMatch && method === "POST") {
    const resourceId = decodeURIComponent(accountRefreshMatch[1]);
    assert.equal(url.searchParams.get("venue"), "okx", "account verification retry should include the venue");
    const account = state.accounts.find((item) => item.id === resourceId || (item.exchange_account_id || item.id) === resourceId);
    assert(account, `unknown mocked account refresh ${resourceId}`);
    assert.equal(account.exchange_account_id, "", "the retry should use the saved local id while the account is unverified");
    state.accountRefreshes.push({ resourceId, venue: url.searchParams.get("venue") });
    const changed = {
      ...account,
      id: "account-okx-verified",
      exchange_account_id: "okx-real-account",
      enabled_markets: ["spot"],
      available_markets: ["spot"],
      verification_status: "verified",
      verified_at: isoNow(),
      discovery_error: undefined,
      runtime: {
        phase: "running",
        snapshot_revision: 1,
        stream_attempts: 1,
        stream_events: 1,
        last_snapshot_at: isoNow(),
        markets: [{
          market_type: "spot",
          phase: "running",
          status_message: "mock verified",
          snapshot_revision: 1,
          stream_attempts: 1,
          stream_events: 1,
          last_snapshot_at: isoNow(),
        }],
      },
    };
    state.accounts = state.accounts.map((item) => item.id === account.id ? changed : item);
    recordMutation(null);
    return responseJson(route, changed);
  }
  const accountDeleteMatch = pathname.match(/^\/api\/v1\/accounts\/([^/]+)$/);
  if (accountDeleteMatch && method === "DELETE") {
    const resourceId = decodeURIComponent(accountDeleteMatch[1]);
    assert.equal(url.searchParams.get("venue"), "okx", "account deletion should include the venue");
    const account = state.accounts.find((item) => item.id === resourceId || (item.exchange_account_id || item.id) === resourceId);
    assert(account, `unknown mocked account delete ${resourceId}`);
    assert.equal(account.exchange_account_id, "", "failed account deletion should use its saved local id");
    state.accountDeletes.push({ resourceId, venue: url.searchParams.get("venue") });
    state.accounts = state.accounts.filter((item) => item.id !== account.id);
    recordMutation(null);
    return responseEmpty(route);
  }
  if (pathname === "/api/v1/account-diagnostics" && method === "GET") return responseJson(route, state.accounts);
  const accountStateMatch = pathname.match(/^\/api\/v1\/account-diagnostics\/([^/]+)\/state$/);
  if (accountStateMatch && method === "GET") {
    const account = state.accounts.find((item) => item.id === decodeURIComponent(accountStateMatch[1]));
    assert(account, `unknown mocked account ${accountStateMatch[1]}`);
    if (state.emptyPositions) await new Promise((resolve) => setTimeout(resolve, 200));
    return responseJson(route, {
      revision: 1,
      positions: !state.emptyPositions && account.id === "account-binance-mock" ? [{
        key: {
          account: { venue: "binance", account_id: account.exchange_account_id },
          market_type: "usdm_futures",
          instrument: "BTCUSDT",
          side: "one_way",
        },
        quantity: "0.1",
        entry_price: "50000",
        liquidation_price: "45000",
        leverage: "2",
        observed_at_ns: 1,
      }] : [],
      balances: [],
      orders: [],
    });
  }
  if (pathname === "/api/v1/accounts/equity" && method === "POST") {
    return responseJson(route, { items: [] });
  }
  if (pathname === "/api/v1/account-routes" && method === "GET") {
    return responseJson(route, [
      { venue: "binance", market_type: "usdm_futures", credential_profile: "api_key_secret" },
      { venue: "okx", market_type: "swap", credential_profile: "api_key_secret_passphrase" },
    ]);
  }
  if (pathname === "/api/v1/coin-name-mappings" && method === "GET") {
    state.coinNameMappingRequests.push({ method, pathname });
    return responseJson(route, state.coinNameMappings);
  }
  if (pathname === "/api/v1/coin-name-mappings" && method === "POST") {
    const body = jsonBody(request);
    assert.equal(Object.hasOwn(body, "id"), false, "new coin-name mappings must not submit a client id");
    assert.deepEqual(Object.keys(body).sort(), ["kind", "original_name", "unified_name", "venue"]);
    assert(["spot", "contract"].includes(body.kind), "coin-name mapping kind must be spot or contract");
    const mapping = { id: `coin-name-mapping-${state.coinNameMappings.length + 1}`, ...body };
    recordMutation(body);
    state.coinNameMappings = [...state.coinNameMappings, mapping];
    return responseJson(route, mapping);
  }
  const coinNameMappingMatch = pathname.match(/^\/api\/v1\/coin-name-mappings\/([^/]+)$/);
  if (coinNameMappingMatch && method === "DELETE") {
    const id = decodeURIComponent(coinNameMappingMatch[1]);
    const before = state.coinNameMappings.length;
    state.coinNameMappings = state.coinNameMappings.filter((mapping) => mapping.id !== id);
    assert.equal(state.coinNameMappings.length, before - 1, `unknown coin-name mapping ${id}`);
    recordMutation(null);
    return responseEmpty(route);
  }
  if (pathname === "/api/v1/catalog" && method === "GET") {
    const query = (url.searchParams.get("search") || "").trim().toLocaleLowerCase();
    const venue = url.searchParams.get("venue");
    const marketType = url.searchParams.get("market_type");
    const kind = url.searchParams.get("kind");
    state.catalogRequests.push(Object.fromEntries(url.searchParams));
    const items = MARKETS.filter((item) => {
      const searchable = `${item.instrument} ${item.name} ${item.base_asset ?? ""}`.toLocaleLowerCase();
      return (!query || searchable.includes(query))
        && (!venue || item.venue === venue)
        && (!marketType || item.market_type === marketType)
        && (!kind || item.kind === kind);
    });
    const start = Number(url.searchParams.get("cursor") || 0);
    const end = start + Number(url.searchParams.get("limit") || 80);
    return responseJson(route, { version: 1, total: items.length, items: items.slice(start, end), cursor: end < items.length ? String(end) : null });
  }
  if (pathname === "/api/v1/hedgings" && method === "GET") {
    const requestedMetrics = url.searchParams.getAll("metrics");
    state.hedgingMetricRequests.push(requestedMetrics);
    assert.deepEqual(requestedMetrics, EXPECTED_HEDGING_CARD_METRICS,
      "strategy list must request the fixed 16 metrics, including ns-to-ms settlement expressions");
    const query = (url.searchParams.get("search") || "").trim().toLocaleLowerCase();
    const statuses = url.searchParams.getAll("statuses");
    const items = state.hedgings.filter((record) => {
      const searchable = [
        record.name,
        record.hedging.id,
        record.hedging.long.pair,
        record.hedging.short.pair,
      ].join(" ").toLocaleLowerCase();
      return (!query || searchable.includes(query))
        && (statuses.length === 0 || statuses.includes(record.hedging.status));
    });
    return responseJson(route, { items, cursor: null });
  }
  const hedgingProfitMatch = pathname.match(/^\/api\/v1\/hedgings\/([^/]+)\/(profits|profit-summary)$/);
  if (hedgingProfitMatch && method === "GET") {
    const id = decodeURIComponent(hedgingProfitMatch[1]);
    if (hedgingProfitMatch[2] === "profits") {
      return responseJson(route, state.hedgingProfits?.[id] ?? []);
    }
    // Main workflow fixtures predate card profit summaries; a successful null
    // response keeps the old fixture compatible without inventing accounting.
    return responseJson(route, state.hedgingProfitSummaries?.[id] ?? null);
  }
  if (pathname === "/api/v1/markets/minimum-pair-order-amount" && method === "GET") {
    const futuresRatio = url.searchParams.get("futures_ratio");
    const expectedPairMinimumKeys = ["long_market", "long_pair", "short_market", "short_pair"];
    assert.deepEqual([...url.searchParams.keys()].sort(), [...expectedPairMinimumKeys, ...(futuresRatio == null ? [] : ["futures_ratio"])].sort(), "pair minimum function takes both leg identities and the FR value ratio when applicable");
    assert.ok(url.searchParams.get("long_market") && url.searchParams.get("long_pair")
      && url.searchParams.get("short_market") && url.searchParams.get("short_pair"), "pair minimum function needs both leg identities");
    if (futuresRatio != null) {
      const ratio = Number(futuresRatio);
      assert(Number.isFinite(ratio) && ratio >= 0.1 && ratio <= 10, "FR pair minimum value ratio must be between 0.1 and 10");
    }
    state.previewGetCount += 1;
    state.previewRequests.push(Object.fromEntries(url.searchParams));
    // Rust tests cover the arithmetic; this fixed pair amount checks the UI's
    // total-budget boundary without making any live exchange request.
    if (state.previewUnavailable) {
      return responseJson(route, { error: { code: "mock_minimum_unavailable", message: "行情不可用" } }, 503);
    }
    const minimum = futuresRatio == null ? "10.05024" : (10.05024 * Number(futuresRatio)).toFixed(5);
    if (state.previewDelayMs) await new Promise((resolve) => setTimeout(resolve, state.previewDelayMs));
    return responseJson(route, minimum);
  }
  if (pathname === "/api/v1/markets/leverage-limits" && method === "GET") {
    const query = Object.fromEntries(url.searchParams);
    assert(query.market && query.pair && query.account, "leverage limits requires market, pair, and exchange account");
    assert(query.market.endsWith("-futures"), "spot legs must never request leverage limits");
    state.leverageRequests.push(query);
    if (state.fractionalLeverageMode) return responseJson(route, { min: "1", max: "2", step: "0.25" });
    const max = query.market === "binance-futures" ? "25" : "50";
    return responseJson(route, { min: "1", max, step: "1" });
  }
  if (pathname.endsWith("/adjustments") && method === "GET") {
    state.adjustmentRequests.push({ path: pathname, query: Object.fromEntries(url.searchParams) });
    return responseJson(route, { items: [], cursor: null });
  }
  if (pathname === "/api/v1/markets/minute-candles" && method === "GET") {
    const query = Object.fromEntries(url.searchParams);
    assert.deepEqual(Object.keys(query).sort(), ["from", "market", "pair", "to"]);
    assert.equal(Number(query.to) - Number(query.from), 86_400_000);
    state.minuteRequests.push(query);
    const price = query.market === "binance-futures" ? "123.45" : "124.56";
    return responseJson(route, { ...query, from: Number(query.from), to: Number(query.to), interval: "1m",
      candles: Array.from({ length: 120 }, (_, index) => ({ timestamp: Number(query.to) - (120 - index) * 60_000,
        open: price, high: price, low: price, close: price })) });
  }
  if (pathname === "/api/v1/spread-history" && method === "GET") {
    const source = url.searchParams.get("source") || "opportunity";
    const id = url.searchParams.get("id") || "mock";
    const period = url.searchParams.get("period") || "5m";
    const from = Number(url.searchParams.get("from"));
    const to = Number(url.searchParams.get("to"));
    assert(from > 0 && to > from && to - from <= 30 * 86400_000, "history reads require an explicit bounded window");
    (state.historyRequests ??= []).push({ source, id, period, from, to });
    if (source === "opportunity") {
      const periodMilliseconds = {
        "1m": 60_000,
        "5m": 5 * 60_000,
        "15m": 15 * 60_000,
        "30m": 30 * 60_000,
        "1h": 60 * 60_000,
        "4h": 4 * 60 * 60_000,
        "12h": 12 * 60 * 60_000,
        "1d": 24 * 60 * 60_000,
      }[period] || 5 * 60_000;
      const sampleCount = state.historySampleCount ?? 5;
      const lastBucket = Math.ceil(to / periodMilliseconds) * periodMilliseconds - periodMilliseconds;
      const timestamps = (state.sparseHistory
        ? [lastBucket - 5 * periodMilliseconds, lastBucket - 4 * periodMilliseconds, lastBucket]
        : Array.from({ length: sampleCount }, (_, index) => lastBucket - (sampleCount - 1 - index) * periodMilliseconds))
        .filter((timestamp) => timestamp >= from);
      const bbo = (bid, ask, timestamp) => ({
        bid_price: String(bid),
        bid_size: "1",
        ask_price: String(ask),
        ask_size: "1",
        source_timestamp: timestamp,
        received_timestamp: timestamp,
      });
      return responseJson(route, {
        source,
        id,
        period,
        from,
        to,
        buckets: timestamps.flatMap((timestamp, index) => [
          ["buy_first_sell_second", [["100", "150", "50", "110"], ["-5", "20", "-20", "0"], ["-20", "0", "-30", "-10"], ["10", "40", "-10", "30"], ["5", "25", "-20", "-10"]][index % 5]],
          ["sell_first_buy_second", [["-100", "-50", "-150", "-80"], ["-5", "20", "-20", "0"], ["10", "40", "-30", "-15"], ["-20", "40", "-40", "30"], ["-10", "40", "-30", "25"]][index % 5]],
        ].map(([direction, [open_bps, high_bps, low_bps, close_bps]]) => ({
          direction, timestamp, open_bps, high_bps, low_bps, close_bps, sample_count: 3,
        }))),
        price_points: timestamps.map((timestamp, index) => ({
          timestamp,
          first: bbo(3005 + index % 5, 3006 + index % 5, timestamp),
          second: bbo(3011 + index % 5, 3012 + index % 5, timestamp),
        })),
        key_points: state.sparseHistory ? [{ timestamp: timestamps[0], direction: "buy_first_sell_second", reason: "threshold_crossing" }] : [],
      });
    }
    return responseJson(route, {
      source,
      id,
      period,
      from,
      to,
      buckets: [],
      price_points: [],
      key_points: [],
    });
  }
  if (pathname === "/api/v1/opportunities" && method === "POST") {
    const body = jsonBody(request);
    recordMutation(body);
    const first = findMarket(body.first.instrument, body.first.venue, body.first.market_type) || body.first;
    const second = findMarket(body.second.instrument, body.second.venue, body.second.market_type) || body.second;
    const created = opportunityFrom(first, second, "opp-created", String(body.key_spread_threshold_bps || ""));
    state.opportunities = [...state.opportunities, created];
    broadcast(state);
    return responseJson(route, {
      opportunity_id: created.id,
      first: body.first,
      second: body.second,
      state: "starting",
    });
  }
  const opportunityMatch = pathname.match(/^\/api\/v1\/opportunities\/([^/]+)$/);
  if (opportunityMatch && method === "PUT") {
    const body = jsonBody(request);
    recordMutation(body);
    const id = decodeURIComponent(opportunityMatch[1]);
    const current = state.opportunities.find((item) => item.id === id);
    assert(current, `unknown mocked opportunity ${id}`);
    const first = findMarket(body.first.instrument, body.first.venue, body.first.market_type) || body.first;
    const second = findMarket(body.second.instrument, body.second.venue, body.second.market_type) || body.second;
    state.opportunities = state.opportunities.map((item) => item.id === id
      ? { ...opportunityFrom(first, second, id, String(body.key_spread_threshold_bps || "")), id }
      : item);
    broadcast(state);
    return responseJson(route, { opportunity_id: id, first: body.first, second: body.second, state: "starting" });
  }
  if (pathname === "/api/v1/hedgings" && method === "POST") {
    const body = jsonBody(request);
    recordMutation(body);
    const id = `hedge-${state.hedgings.length + 1}`;
    state.hedgings = [...state.hedgings, hedgingFromRequest(body, id)];
    broadcast(state);
    return responseEmpty(route);
  }
  const closeHedgingMatch = pathname.match(/^\/api\/v1\/hedgings\/([^/]+)\/close$/);
  if (closeHedgingMatch && method === "POST") {
    assert.equal(request.postData(), null, "one-click close must use the independent bodyless close endpoint");
    const id = decodeURIComponent(closeHedgingMatch[1]);
    assert(state.hedgings.some((record) => record.hedging.id === id), `unknown mocked hedging ${id}`);
    recordMutation(null);
    updateMockHedging(state, id, { hedging: { status: "reduce-only", quantity: 0 } });
    return responseEmpty(route, 202);
  }
  const hedgingMatch = pathname.match(/^\/api\/v1\/hedgings\/([^/]+)$/);
  if (hedgingMatch && method === "PUT") {
    const body = jsonBody(request);
    recordMutation(body);
    const delayMs = body.status === undefined ? 0 : state.nextStatusUpdateDelayMs;
    const failure = body.status === undefined ? null : state.nextStatusUpdateFailure;
    state.nextStatusUpdateDelayMs = 0;
    state.nextStatusUpdateFailure = null;
    if (delayMs > 0) await new Promise((resolve) => setTimeout(resolve, delayMs));
    if (failure) return responseJson(route, { error: { code: "mock_status_update_failed", message: failure } }, 503);
    const id = decodeURIComponent(hedgingMatch[1]);
    let found = false;
    state.hedgings = state.hedgings.map((record) => {
      if (record.hedging.id !== id) return record;
      found = true;
      const changedLegs = body.long !== undefined || body.short !== undefined;
      const nextLong = body.long ?? record.hedging.long;
      const nextShort = body.short ?? record.hedging.short;
      const ratioStrategy = body.strategy === "futures-ratio-position";
      const params = body.params.map((value) => value == null ? null : Number(value));
      const next = {
        ...record,
        name: body.name ?? record.name,
        hedging: {
          ...record.hedging,
          long: nextLong,
          short: nextShort,
          status: body.status,
          strategy: body.strategy,
          scale: Number(body.scale),
          quantity: Number(body.quantity),
          params,
          positionLadder: Object.hasOwn(body, "position_ladder")
            ? body.position_ladder
            : (record.hedging.positionLadder ?? null),
        },
        execution: {
          ...record.execution,
          full_to_disable_open: body.full_to_disable_open ?? record.execution.full_to_disable_open ?? false,
          mode: Object.hasOwn(body, "execution_mode") ? body.execution_mode : (record.execution.mode ?? "standard"),
          max_position_notional: Number(body.max_position_notional),
          min_order_notional: Object.hasOwn(body, "min_order_notional")
            ? body.min_order_notional : (record.execution.min_order_notional ?? "12"),
          max_order_notional: Object.hasOwn(body, "max_order_notional")
            ? body.max_order_notional : (record.execution.max_order_notional ?? "100"),
          slippage_ticks: Number(body.slippage_ticks),
          ...(body.long_leverage === undefined ? {} : { long_leverage: body.long_leverage }),
          ...(body.short_leverage === undefined ? {} : { short_leverage: body.short_leverage }),
        },
      };
      if (ratioStrategy) {
        next.futures_ratio = {
          open_ratio: Number(params[1]),
          close_ratio: Number(params[2]),
          open_spread_bps: null,
          close_spread_bps: null,
        };
        next.latest_episode = next.latest_episode ? {
          ...next.latest_episode,
          open_spread_bps: null,
          close_spread_bps: null,
          open_ratio: Number(params[1]),
          close_ratio: Number(params[2]),
        } : next.latest_episode;
      } else if (record.hedging.strategy === "futures-ratio-position") {
        delete next.futures_ratio;
      }
      if (changedLegs) {
        next.long = { ...next.long, leg: nextLong, pair: pairFromLeg(nextLong) };
        next.short = { ...next.short, leg: nextShort, pair: pairFromLeg(nextShort) };
        if (body.long_leverage === undefined && nextLong.market.endsWith("-spot")) delete next.execution.long_leverage;
        if (body.short_leverage === undefined && nextShort.market.endsWith("-spot")) delete next.execution.short_leverage;
      }
      if (body.swap_legs) {
        const long = next.hedging.long;
        next.hedging.long = next.hedging.short;
        next.hedging.short = long;
        const longLeg = next.long;
        next.long = next.short;
        next.short = longLeg;
      }
      return next;
    });
    assert(found, `unknown mocked hedging ${id}`);
    broadcast(state);
    return responseEmpty(route);
  }
  if (pathname === "/api/v1/setup" && method === "POST") {
    recordMutation(jsonBody(request));
    return responseJson(route, { secret: "MOCKSECRET", otpauth_uri: "otpauth://totp/mock" });
  }
  if (pathname === "/api/v1/setup/confirm" && method === "POST") {
    recordMutation(jsonBody(request));
    return responseJson(route, { totp_enabled: true });
  }

  return responseJson(route, { error: { code: "mock_not_found", message: `Unhandled mock endpoint ${method} ${pathname}` } }, 404);
}

function contentType(filePath) {
  return {
    ".html": "text/html; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".json": "application/json; charset=utf-8",
    ".svg": "image/svg+xml",
    ".mp3": "audio/mpeg",
  }[path.extname(filePath)] || "application/octet-stream";
}

function startStaticServer() {
  assert(fs.existsSync(path.join(DIST_ROOT, "index.html")), "web/control-ui/dist is missing; run `npm run build` first");
  const server = http.createServer((request, response) => {
    const parsed = new URL(request.url || "/", "http://127.0.0.1");
    let relative = decodeURIComponent(parsed.pathname).replace(/^\/+/, "");
    let filePath = path.resolve(DIST_ROOT, relative || "index.html");
    if (!filePath.startsWith(DIST_ROOT + path.sep) && filePath !== DIST_ROOT) {
      response.writeHead(403);
      response.end("forbidden");
      return;
    }
    if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) filePath = path.join(DIST_ROOT, "index.html");
    response.writeHead(200, { "content-type": contentType(filePath), "cache-control": "no-store" });
    fs.createReadStream(filePath).pipe(response);
  });
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      resolve({ server, origin: `http://127.0.0.1:${address.port}` });
    });
  });
}

async function waitForMutation(state, predicate, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    const match = state.mutations.find(predicate);
    if (match) return match;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}`);
}

async function waitForPreviewGets(state, expected, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    if (state.previewGetCount >= expected) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}; saw ${state.previewGetCount} preview GETs`);
}

async function waitForLeverageGets(state, expected, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    if (state.leverageRequests.length >= expected) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}; saw ${state.leverageRequests.length} leverage GETs`);
}

async function waitForCatalogRequest(state, predicate, description, start = 0) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    if (state.catalogRequests.slice(start).some(predicate)) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}; saw ${state.catalogRequests.length} catalog GETs`);
}

async function waitForEpisodeRequests(state, expected, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    if (state.episodePageRequests.length >= expected) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}; saw ${state.episodePageRequests.length} episode pages`);
}

async function assertVisible(locator, description) {
  await locator.waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT })
    .catch((error) => assert.fail(`${description} should be visible: ${error.message}`));
}

async function assertAccountVerificationWorkflow(page, state) {
  const panel = await switchMainTab(page, "交易所");
  const settings = panel.locator(".account-settings");
  const form = settings.locator("form.account-form");
  await assertVisible(form, "account creation form");

  const chooseOkx = async () => {
    await form.locator(".venue-select__trigger").click();
    await form.getByRole("option", { name: "OKX", exact: true }).click();
  };
  const fillFailedOkxCredentials = async (alias) => {
    await chooseOkx();
    await form.locator('input[name="alias"]').fill(alias);
    await form.locator('input[name="api_key"]').fill("bad-key");
    await form.locator('input[name="api_secret"]').fill("bad-secret");
    await form.locator('input[name="passphrase"]').fill("bad-pass");
  };

  const firstAlias = "短密钥仍保存";
  await fillFailedOkxCredentials(firstAlias);
  const createsBeforeFirst = state.accountCreates.length;
  await form.getByRole("button", { name: "保存账户", exact: true }).click();
  const firstCreate = await waitForMutation(state,
    (item) => item.method === "POST" && item.url === "/api/v1/accounts"
      && item.body?.alias === firstAlias,
    "failed account save");
  assert.equal(state.accountCreates.length, createsBeforeFirst + 1);
  assert.equal(firstCreate.body.credential.apiKey, "bad-key");
  const firstFailed = state.accounts.find((account) => account.alias === firstAlias);
  assert(firstFailed, "failed account should remain in the diagnostics list");
  assert.equal(firstFailed.verification_status, "unverified");
  assert.equal(firstFailed.exchange_account_id, "");
  assert.deepEqual(firstFailed.enabled_markets, []);
  assert.deepEqual(firstFailed.available_markets, []);
  assert.equal(firstFailed.runtime, undefined);

  const firstRow = settings.locator(".account-row").filter({ hasText: firstAlias });
  await assertVisible(firstRow, "saved unverified account row");
  const firstRowText = (await firstRow.textContent()) ?? "";
  assert.match(firstRowText, /已保存 · 验证失败/);
  assert.match(firstRowText, /OKX API 凭据验证失败：API key 无效/);
  assert.doesNotMatch(firstRowText, /已就绪|Ready/);
  await firstRow.click();

  const firstDetail = settings.locator(".account-detail");
  await assertVisible(firstDetail, "unverified account detail");
  assert.equal(await firstDetail.getByText("已保存 · 验证失败", { exact: true }).count(), 1);
  assert.equal(await firstDetail.getByText("OKX API 凭据验证失败：API key 无效", { exact: true }).count(), 1);
  assert.equal(await firstDetail.getByText("尚未验证", { exact: true }).count(), 1);
  assert.equal(await firstDetail.locator(".account-runtime-markets").count(), 0);
  assert.doesNotMatch((await firstDetail.textContent()) ?? "", /已就绪|正常同步|账户同步中|Ready/);

  const firstLocalId = firstFailed.id;
  await firstDetail.getByRole("button", { name: "重试验证", exact: true }).click();
  const retry = await waitForMutation(state,
    (item) => item.method === "POST" && item.url === `/api/v1/accounts/${firstLocalId}/refresh`,
    "account verification retry by local id");
  assert.equal(retry.url, `/api/v1/accounts/${firstLocalId}/refresh`);
  await assertVisible(firstDetail.getByText("okx-real-account", { exact: true }), "verified account identity after retry");
  assert.equal(await firstDetail.getByText("已保存 · 验证失败", { exact: true }).count(), 0);
  assert.equal(state.accounts.filter((account) => account.alias === firstAlias).length, 1);
  assert.equal(state.accounts.find((account) => account.alias === firstAlias).id, "account-okx-verified");
  assert.equal(state.accounts.find((account) => account.alias === firstAlias).exchange_account_id, "okx-real-account");

  await settings.getByRole("button", { name: "返回账户列表", exact: true }).click();
  const verifiedRows = settings.locator(".account-row").filter({ hasText: firstAlias });
  await assertVisible(verifiedRows, "single updated account row after retry");
  assert.equal(await verifiedRows.count(), 1, "successful retry must replace the row instead of adding a duplicate");

  const secondAlias = "删除验证失败账户";
  await fillFailedOkxCredentials(secondAlias);
  await form.getByRole("button", { name: "保存账户", exact: true }).click();
  await waitForMutation(state,
    (item) => item.method === "POST" && item.url === "/api/v1/accounts"
      && item.body?.alias === secondAlias,
    "second failed account save");
  const secondFailed = state.accounts.find((account) => account.alias === secondAlias);
  assert(secondFailed, "second failed account should remain available for deletion");
  const secondRow = settings.locator(".account-row").filter({ hasText: secondAlias });
  await assertVisible(secondRow, "second unverified account row");
  await secondRow.click();
  const secondDetail = settings.locator(".account-detail");
  await assertVisible(secondDetail, "second unverified account detail");
  const secondLocalId = secondFailed.id;
  page.once("dialog", async (dialog) => {
    assert.equal(dialog.type(), "confirm", "failed account deletion should ask for confirmation");
    assert.match(dialog.message(), /删除账户/);
    await dialog.accept();
  });
  await secondDetail.getByRole("button", { name: "删除账户记录", exact: true }).click();
  const deletion = await waitForMutation(state,
    (item) => item.method === "DELETE" && item.url === `/api/v1/accounts/${secondLocalId}`,
    "failed account deletion by local id");
  assert.equal(deletion.url, `/api/v1/accounts/${secondLocalId}`);
  await assertVisible(form, "account form after failed account deletion");
  assert.equal(await settings.locator(".account-row").filter({ hasText: secondAlias }).count(), 0);
  assert.equal(state.accounts.some((account) => account.id === secondLocalId), false);
}

function mainTab(page, label) {
  return page.getByRole("tab", { name: label, exact: true });
}

async function switchMainTab(page, label, previousLabel = null) {
  const previousPanel = previousLabel && previousLabel !== label
    ? await page.getByRole("tabpanel").elementHandle()
    : null;
  await mainTab(page, label).click();
  await assertVisible(mainTab(page, label), `${label} tab`);
  assert.equal(await mainTab(page, label).getAttribute("aria-selected"), "true", `${label} tab should be selected`);
  const panel = page.getByRole("tabpanel");
  await panel.first().waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT });
  assert.equal(await panel.count(), 1, "main navigation should expose one active tabpanel");
  if (previousPanel) {
    await page.waitForFunction((element) => !element.isConnected, previousPanel, { timeout: DEFAULT_TIMEOUT });
  }
  return panel;
}

async function assertNoHorizontalOverflow(page, description) {
  const dimensions = await page.evaluate(() => ({
    body: document.body.scrollWidth,
    document: document.documentElement.scrollWidth,
    viewport: window.innerWidth,
  }));
  assert(dimensions.body <= dimensions.viewport, `${description} body overflows horizontally: ${JSON.stringify(dimensions)}`);
  assert(dimensions.document <= dimensions.viewport, `${description} document overflows horizontally: ${JSON.stringify(dimensions)}`);
}

async function assertStrategyDetailLayout(page, detailLocator, description) {
  const report = await detailLocator.evaluate((detail) => {
    const body = detail.querySelector(".strategy-detail__body");
    const analysis = detail.querySelector(".strategy-detail__analysis");
    const chart = analysis?.querySelector(".spread-line-chart");
    const footer = detail.querySelector(".strategy-detail__foot");
    const close = detail.querySelector(".workspace-modal__close");
    const paneRects = [...(chart?.querySelectorAll(":scope > [data-chart-series]") || [])]
      .map((pane) => {
        const rect = pane.getBoundingClientRect();
        return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, width: rect.width, height: rect.height };
      });
    const rectOf = (element) => {
      if (!element) return null;
      const rect = element.getBoundingClientRect();
      return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, width: rect.width, height: rect.height };
    };
    return {
      detail: rectOf(detail),
      body: rectOf(body),
      analysis: rectOf(analysis),
      chart: rectOf(chart),
      footer: rectOf(footer),
      close: rectOf(close),
      paneRects,
      bodyVerticalOverflow: body ? body.scrollHeight - body.clientHeight : null,
      bodyBottomGap: body && analysis ? body.getBoundingClientRect().bottom - analysis.getBoundingClientRect().bottom : null,
      bodyHorizontalOverflow: body ? body.scrollWidth - body.clientWidth : null,
      actionRects: [...(footer?.querySelectorAll(".detail-footer-action") || [])].map(rectOf),
      viewport: { width: window.innerWidth, height: window.innerHeight },
    };
  });
  const tolerance = 2;
  const within = (inner, outer) => inner && outer
    && inner.left >= outer.left - tolerance
    && inner.right <= outer.right + tolerance
    && inner.top >= outer.top - tolerance
    && inner.bottom <= outer.bottom + tolerance;
  const visibleInScrollable = (inner, outer) => inner && outer
    && inner.left >= outer.left - tolerance
    && inner.right <= outer.right + tolerance
    && inner.top >= outer.top - tolerance;
  assert(report.body && report.analysis && report.chart && report.footer && report.close,
    `${description} should render body, analysis, chart, close button, and footer: ${JSON.stringify(report)}`);
  assert(report.bodyBottomGap <= 13, `${description} must not leave unused space below analysis: ${JSON.stringify(report)}`);
  assert(report.bodyHorizontalOverflow <= 320,
    `${description} detail body horizontal scroll should stay within the compact modal budget: ${JSON.stringify(report)}`);
  assert(visibleInScrollable(report.chart, report.body), `${description} chart must stay within the detail body width and scroll origin: ${JSON.stringify(report)}`);
  assert(within(report.footer, report.detail), `${description} footer must stay inside the detail modal: ${JSON.stringify(report)}`);
  assert(report.footer.bottom <= report.viewport.height + tolerance,
    `${description} footer actions must remain in the viewport: ${JSON.stringify(report)}`);
  assert(report.close.width > 0 && report.close.height > 0 && within(report.close, report.detail)
    && report.close.top >= -tolerance && report.close.bottom <= report.viewport.height + tolerance,
  `${description} close entry must remain visible: ${JSON.stringify(report)}`);
  assert.equal(report.paneRects.length, 3, `${description} chart must retain all three panes`);
  assert(report.paneRects.every((pane) => pane.width > 0 && pane.height > 0 && visibleInScrollable(pane, report.analysis)),
    `${description} every chart pane must be visible inside the analysis area: ${JSON.stringify(report)}`);
  assert.equal(report.actionRects.length, 4, `${description} footer must retain all four actions`);
  assert(report.actionRects.every((action) => action.width > 0 && action.height > 0 && within(action, report.footer)),
    `${description} footer actions must remain visible inside the footer: ${JSON.stringify(report)}`);
  return report;
}

async function waitForAdjustmentRequests(state, expected, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    if (state.adjustmentRequests.length >= expected) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}; saw ${state.adjustmentRequests.length} adjustment GETs`);
}

async function assertStrategyCardContentBounds(cardLocator, description) {
  const report = await cardLocator.evaluate((card) => {
    const tolerance = 1.5;
    const cardRect = card.getBoundingClientRect();
    const article = card.querySelector(".strategy-card");
    const articleRect = article?.getBoundingClientRect() || null;
    const within = (rect, boundary) => rect.left >= boundary.left - tolerance
      && rect.right <= boundary.right + tolerance
      && rect.top >= boundary.top - tolerance
      && rect.bottom <= boundary.bottom + tolerance;
    const number = (value) => Number.parseFloat(value) || 0;
    const sectionFor = (element) => element.closest(
      ".strategy-card__head, .strategy-card__body, .strategy-card__footer, .strategy-card__diagnostic, .strategy-position-notice",
    ) || card;
    const visible = (element) => {
      const style = getComputedStyle(element);
      return style.display !== "none" && style.visibility !== "hidden" && Number(style.opacity) !== 0;
    };
    const textViolations = [];
    const walker = document.createTreeWalker(card, NodeFilter.SHOW_TEXT);
    let node;
    while ((node = walker.nextNode())) {
      const text = node.nodeValue?.trim();
      const parent = node.parentElement;
      if (!text || !parent || parent.closest("svg,[aria-hidden=\"true\"]") || !visible(parent)) continue;
      const titleStrong = parent.matches(".strategy-card__name strong") ? parent : null;
      const titleButton = titleStrong?.parentElement?.matches("button") ? titleStrong.parentElement : null;
      const titleStyle = titleStrong ? getComputedStyle(titleStrong) : null;
      if (titleStrong
        && titleButton?.getAttribute("title") === titleStrong.textContent?.trim()
        && titleStyle?.textOverflow === "ellipsis") {
        const strongRect = titleStrong.getBoundingClientRect();
        if (!within(strongRect, cardRect)) {
          textViolations.push({ text, reason: "ellipsis-title-outside-card", rect: { left: strongRect.left, right: strongRect.right, top: strongRect.top, bottom: strongRect.bottom } });
        }
        continue;
      }
      const range = document.createRange();
      range.selectNodeContents(node);
      const section = sectionFor(parent);
      const sectionRect = section.getBoundingClientRect();
      const sectionStyle = getComputedStyle(section);
      const content = {
        left: sectionRect.left + number(sectionStyle.paddingLeft),
        right: sectionRect.right - number(sectionStyle.paddingRight),
        top: sectionRect.top + number(sectionStyle.paddingTop),
        bottom: sectionRect.bottom - number(sectionStyle.paddingBottom),
      };
      for (const fragment of range.getClientRects()) {
        if (fragment.width <= 0 || fragment.height <= 0) continue;
        if (!within(fragment, cardRect)) {
          textViolations.push({ text, reason: "outside-card", fragment: { left: fragment.left, right: fragment.right, top: fragment.top, bottom: fragment.bottom } });
          continue;
        }
        if (!within(fragment, content)) {
          textViolations.push({ text, reason: "outside-section-padding", fragment: { left: fragment.left, right: fragment.right, top: fragment.top, bottom: fragment.bottom }, content });
        }
        for (let ancestor = parent; ancestor && ancestor !== card; ancestor = ancestor.parentElement) {
          const style = getComputedStyle(ancestor);
          if (!["hidden", "clip", "auto", "scroll"].includes(style.overflowX)) continue;
          const ancestorRect = ancestor.getBoundingClientRect();
          if (!within(fragment, ancestorRect)) {
            textViolations.push({ text, reason: "clipped-by-parent", fragment: { left: fragment.left, right: fragment.right, top: fragment.top, bottom: fragment.bottom }, ancestor: ancestor.className || ancestor.tagName });
            break;
          }
        }
      }
    }
    const tools = [...(article?.querySelectorAll(".strategy-card__tools button") || [])].map((button) => {
      const rect = button.getBoundingClientRect();
      return { label: button.getAttribute("aria-label"), rect: { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom }, inside: within(rect, cardRect) };
    });
    return {
      articleInsideCard: articleRect == null || within(articleRect, cardRect),
      tools,
      textViolations,
    };
  });
  assert.equal(report.articleInsideCard, true, `${description} article must stay inside its outer card`);
  assert.equal(report.tools.length, 5, `${description} title bar should expose five tools including copy`);
  assert(report.tools.every((tool) => tool.inside), `${description} title bar tools must stay inside the outer card: ${JSON.stringify(report.tools)}`);
  assert.deepEqual(report.textViolations, [], `${description} visible text must stay within card padding and unclipped parents`);
}

async function setCssZoom(page, zoom) {
  await page.evaluate((value) => {
    document.documentElement.style.zoom = value === 1 ? "" : String(value);
  }, zoom);
}

async function dismissSetupOffer(page) {
  await page.waitForFunction(() => Boolean(document.querySelector(".app-shell, .auth-gate__secondary")));
  const postpone = page.getByRole("button", { name: "稍后设置" });
  if (await postpone.count() > 0 && await postpone.first().isVisible()) await postpone.first().click();
}

async function assertExecutionApiLatency(page, state) {
  const original = state.executionApiLatency;
  const fixtures = [
    {
      name: "真实确认样本",
      response: executionLatencyFixture("order_request", {
        binance: { status: "acknowledged", rtt_ms: 42, measured_at: isoNow() },
      }),
      check: async (footer) => {
        const item = footer.locator('.execution-api-latency__item').filter({ hasText: "Binance" });
        assert.equal(await item.locator('[data-status="acknowledged"]').count(), 1);
        assert.match(await item.locator("output").textContent(), /^42 ms$/);
        assert.equal(await footer.locator(".execution-api-latency__item").count(), 1, "only the exchange with a sample is displayed");
        assert.match(await item.getAttribute("title"), /样本时间 .* 产品 U 本位合约 · 状态 已受理/);
      },
    },
    {
      name: "无样本",
      response: executionLatencyFixture(),
      check: async (footer) => {
        assert.equal(await footer.locator(".execution-api-latency__item").count(), 0, "exchanges without order samples stay hidden");
        assert.doesNotMatch(await footer.textContent(), /暂无样本|Binance|Bybit/);
        assert.doesNotMatch(await footer.textContent(), /\d+ ms/);
      },
    },
    {
      name: "失败样本",
      response: executionLatencyFixture("order_request", {
        bybit: { status: "failed", rtt_ms: 17, measured_at: isoNow() },
      }),
      check: async (footer) => {
        const item = footer.locator('.execution-api-latency__item').filter({ hasText: "Bybit" });
        assert.equal(await item.locator('[data-status="failed"]').count(), 1);
        assert.match(await item.locator("output").textContent(), /^17 ms$/);
        assert.match(await item.getAttribute("title"), /状态 失败/);
      },
    },
    {
      name: "旧来源",
      response: executionLatencyFixture("https_request", {
        binance: { status: "acknowledged", rtt_ms: 999, measured_at: isoNow() },
      }),
      check: async (footer) => {
        assert.match(await footer.textContent(), /等待后端更新/);
        assert.doesNotMatch(await footer.textContent(), /999 ms/);
        assert.equal(await footer.locator(".execution-api-latency__item").count(), 0);
      },
    },
  ];

  try {
    for (const fixture of fixtures) {
      state.executionApiLatency = fixture.response;
      await page.reload({ waitUntil: "domcontentloaded" });
      await dismissSetupOffer(page);
      const footer = page.locator("footer.execution-api-latency");
      await assertVisible(footer, `${fixture.name} footer`);
      assert.equal(await footer.locator(".execution-api-latency__title").textContent(), "延迟");
      assert.equal(await footer.getAttribute("title"), null);
      assert.doesNotMatch(await footer.textContent(), /最近|上次|平均/);
      await fixture.check(footer);
    }

    state.executionApiLatency = executionLatencyFixture();
    const requestsBeforeRefresh = state.executionApiLatencyRequests;
    await page.reload({ waitUntil: "domcontentloaded" });
    await dismissSetupOffer(page);
    await page.clock.fastForward(5_000);
    const refreshDeadline = Date.now() + DEFAULT_TIMEOUT;
    while (state.executionApiLatencyRequests < requestsBeforeRefresh + 2 && Date.now() < refreshDeadline) {
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    assert(state.executionApiLatencyRequests >= requestsBeforeRefresh + 2, "order-request latency should refresh every 5 seconds");
  } finally {
    state.executionApiLatency = original;
    await page.reload({ waitUntil: "domcontentloaded" });
    await dismissSetupOffer(page);
  }
}

function testBeijingDay(timestamp) {
  return new Intl.DateTimeFormat("en-CA", {
    timeZone: "Asia/Shanghai", year: "numeric", month: "2-digit", day: "2-digit",
  }).format(new Date(timestamp));
}

function testBeijingDayOffset(day, offset) {
  const timestamp = new Date(`${day}T12:00:00+08:00`).getTime() + offset * 86_400_000;
  return testBeijingDay(timestamp);
}

function profitEpisodeFixture({ id, net = 0, status = "closed", closeTime, quote = "USDT", hedging = "profit-strategy", unknown = false, pairMetadata = true }) {
  const long = { market: "binance-futures", pair: "BTCUSDT", account: "account-binance-mock" };
  const short = { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "account-okx-mock" };
  const episode = {
    id, hedging, long, short, status,
    openTime: closeTime ?? Date.now(), closeTime: status === "closed" ? closeTime : null,
    longCashFlow: net, longBasisNotional: 0, longBaseFee: 0, longFee: unknown ? null : 0, longFunding: 0,
    longOpenQuantity: 1, longOpenNotional: 1, longCloseQuantity: status === "closed" ? 1 : 0, longCloseNotional: status === "closed" ? 1 : 0,
    longPeakQuantity: 1, longPeakNotional: 1, longCount: 1,
    shortCashFlow: 0, shortBasisNotional: 0, shortBaseFee: 0, shortFee: 0, shortFunding: 0,
    shortOpenQuantity: 1, shortOpenNotional: 1, shortCloseQuantity: status === "closed" ? 1 : 0, shortCloseNotional: status === "closed" ? 1 : 0,
    shortOpenScaledQuantity: null, shortCloseScaledQuantity: null, shortPeakScaledQuantity: null,
    shortPeakQuantity: 1, shortPeakNotional: 1, shortCount: 1,
  };
  const pair = (leg) => ({ ...pairFromLeg(leg), quote });
  return {
    episode,
    quoteAsset: quote,
    longPair: pairMetadata ? pair(long) : null,
    shortPair: pairMetadata ? pair(short) : null,
    longLastPrice: null,
    shortLastPrice: null,
  };
}

async function assertStrategyEpisodes(page, state) {
  const original = state.hedgings;
  const writes = state.mutations.length;
  const minuteReads = state.minuteRequests.length;
  const record = hedgingFromRequest({ name: "Round history fixture", enabled: false,
    long: { market: "binance-futures", pair: "BTCUSDT", account: "account-binance-mock" },
    short: { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "account-okx-mock" },
    entry_spread_bps: "100", exit_spread_bps: "80", max_position_notional: "200",
  }, "round-strategy");
  const episode = { id: "round-closed", hedging: record.hedging.id, long: record.hedging.long, short: record.hedging.short,
    status: "closed", openTime: 1789317372617, closeTime: 1789317386435,
    longCashFlow: -.05511, shortCashFlow: .03674, longFee: -.00703704, shortFee: -.00655626,
  };
  for (const side of ["long", "short"]) Object.assign(episode, {
    [`${side}BasisNotional`]: 0, [`${side}BaseFee`]: 0, [`${side}Funding`]: 0,
    [`${side}OpenQuantity`]: 167, [`${side}CloseQuantity`]: 167,
    [`${side}OpenNotional`]: side === "long" ? 5.89176 : 5.9786,
    [`${side}CloseNotional`]: side === "long" ? 5.83665 : 5.94186,
    [`${side}PeakQuantity`]: 167, [`${side}PeakNotional`]: 6, [`${side}Count`]: 2,
  });
  const row = { episode, longPair: record.long.pair, shortPair: record.short.pair, longLastPrice: null, shortLastPrice: null };
  record.episode_count = 0;
  state.hedgings = [record];
  state.episodes = [row, { ...row, episode: { ...episode, id: "round-older", openTime: episode.openTime - 60000 } },
    { ...row, episode: { ...episode, id: "another-strategy-round", hedging: "another-strategy" } }];
  try {
    const scopedPageStart = state.episodePageRequests.length;
    await page.goto("/#trading");
    await dismissSetupOffer(page);
    const card = strategyCard(page, record.name, state);
    await card.getByRole("button", { name: "卡片数据说明", exact: true }).click();
    await assertVisible(page.locator(".strategy-card__help:visible").getByRole("button", { name: "交易轮次 · 0", exact: true }), "zero round count");
    record.episode_count = 2;
    await page.clock.fastForward(1_000);
    await assertVisible(page.locator(".strategy-card__help:visible").getByRole("button", { name: "交易轮次 · 2", exact: true }), "count refresh from Hedging API");
    assert.equal(state.episodePageRequests.length, scopedPageStart, "card count must not fetch episode history pages");
    await page.locator(".strategy-card__help:visible").getByRole("button", { name: "交易轮次 · 2", exact: true }).click();
    await assertVisible(page.getByRole("heading", { name: /BTC · 交易轮次/ }), "strategy round scope");
    assert.equal(state.episodeRequests.at(-1), record.hedging.id);
    await waitForEpisodeRequests(state, scopedPageStart + 2, "scoped round pagination");
    const scopedPages = state.episodePageRequests.slice(scopedPageStart);
    assert.equal(scopedPages.length, 2, "strategy round scope should fetch both mock pages");
    assert(scopedPages.every((query) => query.limit === "200" && query.hedging === record.hedging.id),
      "strategy round scope should request 200 rows with the exact Hedging filter");
    assert.equal(scopedPages[0].cursor, undefined);
    assert.equal(scopedPages[1].cursor, "1");
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByRole("button", { name: "查看明细", exact: true }).first().click();
    const summary = page.getByRole("region", { name: "本轮收益" });
    await assertVisible(summary, "settled round summary");
    assert.match(await summary.textContent(), /本轮净收益 · USDT/);
    assert.equal(await summary.locator("strong").textContent(), "-0.0319633");
    assert.equal(await summary.locator("strong").getAttribute("data-profit"), "loss");
    assert.match(await summary.textContent(), /-0.01837/);
    assert.match(await summary.textContent(), /-0.0135933/);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, "round detail fits narrow viewport");
    await page.setViewportSize({ width: 1440, height: 900 });
    await assertVisible(page.getByText("开 / 平均价").first(), "round entry and exit average prices");
    for (const [id, label, exchangeSide] of [
      ["round-fill-1", "买入（开仓）", "买入"],
      ["round-fill-2", "卖出（平仓）", "卖出"],
      ["round-fill-3", "买入（开仓）", "卖出"],
      ["round-fill-4", "卖出（平仓）", "买入"],
    ]) {
      const cell = page.locator(`.episode-events .ag-row[row-id="${id}"] [col-id="type"] span[title]`);
      await assertVisible(cell, `${id} position action`);
      assert.equal(await cell.textContent(), label);
      assert.equal(await cell.getAttribute("title"), `交易所实际方向：${exchangeSide}`);
    }
    await page.getByRole("button", { name: "返回轮次", exact: true }).click();
    await page.getByRole("button", { name: "查看明细", exact: true }).first().waitFor();
    assert.equal(await page.getByRole("button", { name: "查看明细", exact: true }).count(), 2, "older rounds survive refresh");
    await page.getByRole("button", { name: "返回策略", exact: true }).click();
    await strategyCard(page, record.name, state).getByRole("button", { name: "查看策略详情", exact: true }).click();
    await page.locator(".strategy-detail").getByRole("button", { name: "交易轮次 · 2", exact: true }).click();
    await page.getByRole("button", { name: "查看明细", exact: true }).first().click();
    episode.status = "settling"; episode.shortFee = null;
    await page.clock.fastForward(30_000);
    await page.getByText("暂计净收益 · USDT", { exact: true }).waitFor();
    assert.equal(await page.getByRole("region", { name: "本轮收益" }).locator("strong").textContent(), "缺数");
    await page.getByRole("button", { name: "全部策略", exact: true }).click();
    await assertVisible(page.getByRole("heading", { name: "交易轮次与收益", exact: true }), "all strategy rounds");
    await page.getByRole("button", { name: "查看明细", exact: true }).first().waitFor();
    assert.equal(state.episodeRequests.at(-1), null, "all strategies clears Hedging filter");
    assert.equal(state.mutations.length, writes, "round browsing is read-only");
  } finally {
    state.hedgings = original;
    state.episodes = [];
    await page.goto("/#trading");
    await dismissSetupOffer(page);
    state.minuteRequests.splice(minuteReads);
  }
}

async function assertProfitDashboard(page, state) {
  const originalEpisodes = state.episodes;
  const originalFailure = state.episodeListFailure;
  const today = testBeijingDay(Date.now());
  const currentMonthDays = Number(today.slice(8));
  const profitRows = Array.from({ length: 22 }, (_, index) => {
    const dayOffset = index < 2 ? 0 : index < 14 ? Math.min(index - 1, currentMonthDays - 1) : 40 + index - 14;
    const day = testBeijingDayOffset(today, -dayOffset);
    return profitEpisodeFixture({
      id: `profit-${index + 1}`,
      net: index + 1,
      closeTime: new Date(`${day}T12:${String(index).padStart(2, "0")}:00+08:00`).getTime(),
      pairMetadata: index !== 0,
    });
  });
  const usdcRow = profitEpisodeFixture({
    id: "profit-usdc", net: 9_000, quote: "USDC",
    closeTime: new Date(`${today}T14:00:00+08:00`).getTime(),
  });
  const openRow = profitEpisodeFixture({
    id: "profit-open", status: "open", unknown: true,
    closeTime: new Date(`${today}T15:00:00+08:00`).getTime(),
  });
  assert.equal(profitRows[0].longPair, null, "profit fixture exercises missing long pair metadata");
  assert.equal(profitRows[0].shortPair, null, "profit fixture exercises missing short pair metadata");
  assert.equal(profitRows[0].quoteAsset, "USDT", "profit fixture uses catalog quote asset when pair metadata is missing");
  state.episodes = [...profitRows, usdcRow, openRow];
  state.episodeListFailure = false;
  const detailButtons = () => page.getByRole("button", { name: "查看明细", exact: true });
  const trendTotal = () => page.locator(".profit-trend-total").textContent();
  const todayTotal = () => page.getByRole("region", { name: "今日利润" }).locator(":scope > strong").textContent();
  const records = page.getByRole("region", { name: "利润记录" });
  const waitForPageRows = async (expected) => {
    const deadline = Date.now() + DEFAULT_TIMEOUT;
    while (Date.now() < deadline) {
      if (await detailButtons().count() === expected) return;
      await new Promise((resolve) => setTimeout(resolve, 25));
    }
    throw new Error(`Timed out waiting for ${expected} visible profit rows; saw ${await detailButtons().count()}`);
  };
  const pageStart = state.episodePageRequests.length;
  try {
    await page.goto("/#profits");
    await dismissSetupOffer(page);
    await assertVisible(page.getByRole("region", { name: "今日利润" }), "today profit summary");
    await assertVisible(page.getByRole("region", { name: "利润趋势" }), "profit trend summary");
    await waitForEpisodeRequests(state, pageStart + state.episodes.length, "complete profit pagination");
    const pages = state.episodePageRequests.slice(pageStart);
    assert.equal(pages.length, state.episodes.length, "profit list should fetch every one-item mock page");
    assert(pages.every((query) => query.limit === "200"), "profit pagination must request 200 rows per page");
    assert.equal(pages[0].cursor, undefined, "first profit page has no cursor");
    assert.deepEqual(pages.slice(1).map((query) => query.cursor), Array.from({ length: state.episodes.length - 1 }, (_, index) => String(index + 1)),
      "profit pagination must advance the cursor across every page");
    await waitForPageRows(20);
    assert.equal(await detailButtons().count(), 20, "default profit page size is 20");
    const expectedToday = profitRows
      .filter((row) => testBeijingDay(row.episode.closeTime) === today)
      .reduce((total, row) => total + row.episode.longCashFlow, 0);
    const monthStart = `${today.slice(0, 7)}-01`;
    const expectedMonth = profitRows
      .filter((row) => {
        const day = testBeijingDay(row.episode.closeTime);
        return day >= monthStart && day <= today;
      })
      .reduce((total, row) => total + row.episode.longCashFlow, 0);
    const expectedDateRows = profitRows.filter((row) => testBeijingDay(row.episode.closeTime) === today).length + 1;
    assert.match(await todayTotal(), new RegExp(`^${expectedToday.toFixed(2)} USDT$`), "today only sums closed USDT rounds by Beijing close date");
    assert.match(await trendTotal(), new RegExp(`^${expectedMonth.toFixed(2)} USDT$`), "month total includes closed rounds from later pages");
    const headers = await page.locator(".episode-grid .ag-header-cell").evaluateAll((cells) => cells.map((cell) => cell.textContent?.replace(/\s+/g, " ").trim()));
    for (const header of ["币种", "利润", "交易所", "时间", "备注"]) {
      assert(headers.some((value) => value.includes(header)), `profit grid should expose ${header} column`);
    }
    assert.equal(await page.locator(".episode-grid .ag-header-cell-first-right-pinned").filter({ hasText: "明细" }).count(), 1,
      "profit detail column should remain pinned on the right");

    const monthTotal = await trendTotal();
    await page.locator(".profit-trend .ant-segmented-item").filter({ hasText: "累计利润" }).click();
    assert.match(await trendTotal(), /^253\.00 USDT$/, "all mode includes older closed pages");
    await page.locator(".profit-trend .ant-segmented-item").filter({ hasText: "当月利润" }).click();
    assert.equal(await trendTotal(), monthTotal, "month mode remains selectable");

    const sizeChanger = records.locator(".ant-pagination-options-size-changer");
    await assertVisible(sizeChanger, "profit page size changer");
    assert.match(await sizeChanger.textContent(), /^20/, "profit pagination starts at 20 rows");
    await sizeChanger.click();
    const sizeOptions = page.locator(".ant-select-dropdown:not(.ant-select-dropdown-hidden) .ant-select-item-option");
    await sizeOptions.first().waitFor({ state: "visible" });
    const sizeLabels = await sizeOptions.allTextContents();
    for (const size of ["20", "50", "100"]) assert(sizeLabels.some((label) => label.trim().startsWith(size)), `pagination should offer ${size} rows, saw ${JSON.stringify(sizeLabels)}`);
    await page.keyboard.press("Escape");
    await sizeChanger.click();
    await page.locator(".ant-select-dropdown:not(.ant-select-dropdown-hidden) .ant-select-item-option").filter({ hasText: /^50/ }).click();
    await waitForPageRows(23);
    await sizeChanger.click();
    await page.locator(".ant-select-dropdown:not(.ant-select-dropdown-hidden) .ant-select-item-option").filter({ hasText: /^20/ }).click();
    await waitForPageRows(20);
    await records.locator(".ant-pagination-item").filter({ hasText: "2" }).click();
    await waitForPageRows(3);
    assert.equal(await records.locator(".ant-pagination-total-text").textContent(), "第 21–23 条，共 23 条", "profit page 2 exposes rows beyond the first page");

    const sortButton = page.getByRole("button", { name: /利润排序/ });
    await sortButton.click();
    await waitForPageRows(20);
    assert.equal(await page.locator(".episode-grid .profit-amount strong").first().textContent(), "+22",
      "descending profit sort must sort the full list before local pagination");
    await sortButton.click();
    await records.locator(".ant-pagination-item").filter({ hasText: "2" }).click();
    await waitForPageRows(3);
    assert.equal(await page.locator(".episode-grid .profit-amount strong").last().textContent(), "缺数",
      "unknown profit values remain at the end of a sorted full list");

    const statusSelect = records.getByRole("combobox", { name: "轮次状态", exact: true });
    await statusSelect.selectOption("closed");
    await waitForPageRows(20);
    assert.equal(await records.locator(".ant-pagination-total-text").textContent(), "第 1–20 条，共 22 条", "status filter keeps only closed rounds");
    await statusSelect.selectOption("all");
    await waitForPageRows(20);
    const dateInput = records.getByLabel("利润记录日期", { exact: true });
    await dateInput.fill(today);
    await waitForPageRows(expectedDateRows);
    assert.equal(await records.locator(".ant-pagination-total-text").textContent(), `第 1–${expectedDateRows} 条，共 ${expectedDateRows} 条`, "date filter uses Beijing settlement/open time per status");
    await records.getByRole("button", { name: "清除日期", exact: true }).click();
    await waitForPageRows(20);

    const failedStart = state.episodePageRequests.length;
    state.episodeListFailure = true;
    await records.getByRole("button", { name: "刷新", exact: true }).click();
    await waitForEpisodeRequests(state, failedStart + 1, "manual profit refresh failure");
    await assertVisible(records.getByRole("alert"), "profit list error");
    assert.equal(await todayTotal(), "-- USDT", "failed profit reads must not display zero today");
    assert.equal(await trendTotal(), "-- USDT", "failed profit reads must not display zero total");
    assert.match(await page.getByText("利润读取失败，请刷新重试", { exact: true }).textContent(), /利润读取失败/);
    state.episodeListFailure = false;
    const recoveredStart = state.episodePageRequests.length;
    await records.getByRole("button", { name: "刷新", exact: true }).click();
    await waitForEpisodeRequests(state, recoveredStart + state.episodes.length, "manual profit refresh");
    await waitForPageRows(20);
    assert.match(await todayTotal(), new RegExp(`^${expectedToday.toFixed(2)} USDT$`));

    const beforeTimer = state.episodePageRequests.length;
    profitRows[0].episode.longCashFlow = 10;
    await page.clock.fastForward(2_500);
    assert.equal(state.episodePageRequests.length, beforeTimer, "profit refresh must not run on the old 2.5 second cadence");
    await page.clock.fastForward(27_500);
    await waitForEpisodeRequests(state, beforeTimer + state.episodes.length, "30 second profit refresh");
    await waitForPageRows(20);
    assert.match(await todayTotal(), new RegExp(`^${(expectedToday + 9).toFixed(2)} USDT$`), "completed 30 second refresh republishes updated totals");

    for (const [index, width] of [1366, 390, 320].entries()) {
      await page.setViewportSize({ width, height: width === 1366 ? 768 : 844 });
      await assertNoHorizontalOverflow(page, `${width}px profit page`);
      await page.screenshot({ path: PROFIT_SCREENSHOT_PATHS[index], fullPage: false });
    }
  } finally {
    state.episodes = originalEpisodes;
    state.episodeListFailure = originalFailure;
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/#trading");
    await dismissSetupOffer(page);
  }
}

async function assertCombinedPnl(page, state, recordName) {
  const card = strategyCard(page, recordName, state);
  await assertVisible(card, `${recordName} combined PnL card`);
  const metricFields = await card.locator(".strategy-card__metrics dt").evaluateAll((dts) => dts.map((dt) => ({
    label: [...dt.childNodes].filter((node) => node.nodeType === Node.TEXT_NODE).map((node) => node.textContent || "").join("").replace(/\s+/g, " ").trim(),
    small: dt.querySelector("small")?.textContent?.replace(/\s+/g, " ").trim() || "",
  })));
  assert.deepEqual(metricFields.map((field) => field.label), [
    "实时开清", "仓位价值(U)", "开清条件", "实开实清", "开仓均价", "仓位数量", "仓位限额(U)", "下单范围",
    "实时指数", "实时费率", "结算周期", "费率结算", "实时MMR", "ADL",
  ], `${recordName} Astro primary metric order`);
  assert.match(await strategyMetricRow(card, "仓位限额(U)").locator("dt").getAttribute("data-hint"), /逐腿仓位限额/);
  for (const label of ["开清条件", "实开实清"]) {
    assert.match(await strategyMetricRow(card, label).locator("dd").textContent(), /%/);
  }
  const orderRange = strategyMetricRow(card, "下单范围");
  assert.equal(await orderRange.locator("dd").textContent(), "12–100", `${recordName} should show the configured single-order range`);
  assert.match(await orderRange.getAttribute("data-hint"), /每腿参考金额/);
  const funding = strategyMetricRow(card, "实时费率");
  assert.deepEqual(await funding.locator("dd span").allTextContents(), ["+0.04%", "-0.08%"]);
  assert.match(await funding.locator('[data-field="funding-0"]').getAttribute("data-hint"), /费率下限\/上限/);
  const fundingHint = funding.locator('[data-field="funding-0"]');
  assert.equal(await fundingHint.getAttribute("title"), null, "native delayed tooltip must be removed");
  await fundingHint.hover();
  const tooltip = page.getByRole("tooltip").filter({ hasText: "A 费率下限/上限" });
  await tooltip.waitFor({ state: "visible", timeout: 500 });
  await card.locator(".strategy-card__head").hover();
  await tooltip.waitFor({ state: "hidden" });
  await fundingHint.focus();
  await tooltip.waitFor({ state: "visible", timeout: 500 });
  await fundingHint.evaluate((el) => el.blur());
  await tooltip.waitFor({ state: "hidden" });
  assert.equal(await card.locator(".strategy-card__funding-head").count(), 0);
  assert.equal(await funding.locator("dd").textContent(), "+0.04% / -0.08%");
  assert.equal(await funding.locator('[data-field="funding-0"]').evaluate((el) => getComputedStyle(el).textDecorationLine), "underline");
  assert.deepEqual(await strategyMetricRow(card, "结算周期").locator("dd span").allTextContents(), ["4h", "4h"]);
  assert.equal(await card.locator('.strategy-card__funding-delta').textContent(), "费差（B−A）：-0.12%");
  const explanationButton = card.getByRole("button", { name: "卡片数据说明", exact: true });
  await explanationButton.click();
  const extra = page.locator(".strategy-card__extra:visible").last();
  await assertVisible(extra, `${recordName} card extra metrics`);
  const summary = extra.locator('[data-field="combined-pnl"]');
  const value = summary.locator("dd");
  await assertVisible(summary, `${recordName} total PnL in menu`);
  assert.match((await summary.locator("dt").textContent()).replace(/\s+/g, " ").trim(), /^总盈亏 USDT · 未含费用$/);
  assert.match(await summary.getAttribute("data-hint"), /不含已实现损益、手续费和资金费/);
  assert.doesNotMatch(await summary.textContent(), /A|B|\//);
  assert.deepEqual(await extra.evaluate((element) => [...element.querySelectorAll("dt")].map((dt) => [...dt.childNodes]
    .filter((node) => node.nodeType === Node.TEXT_NODE).map((node) => node.textContent || "").join("").replace(/\s+/g, " ").trim())),
    ["总盈亏", "强平价格", "强平距离", "账户风险率", "杠杆"], "existing extra metrics remain reachable");

  const originalHedgings = state.hedgings;
  const original = originalHedgings.find((record) => record.name === recordName);
  assert(original, `unknown mocked hedging ${recordName}`);
  assert(original.latest_episode, `${recordName} fixture should keep a historical latest episode`);
  for (const [field, side] of [["long-quantity", "long"], ["short-quantity", "short"]]) {
    const quantity = card.locator(`[data-field="${field}"]`);
    assert.equal(await quantity.locator("span").textContent(), String(original[side].position.quantity));
    assert.equal(await quantity.locator("small").count(), 0, "card quantities should not append the base asset");
    const quantityTitle = await quantity.getAttribute("data-hint");
    assert.match(quantityTitle, new RegExp(original[side].pair.base), "quantity tooltip should preserve the base asset");
    assert.match(quantityTitle, new RegExp(side === "long" ? "多头" : "空头"), "quantity tooltip should preserve actual direction");
  }
  await assertVisible(card.locator('[data-field="open-spread"][aria-label="开仓价差"]'), "explicit entry spread label");
  await assertVisible(card.locator('[data-field="close-spread"][aria-label="平仓价差"]'), "explicit exit spread label");
  assert.equal(await card.locator('.strategy-card__markets [data-field="open-spread"], .strategy-card__markets [data-field="close-spread"]').count(), 0,
    "current percentages no longer share the exchange row");
  const liveRow = card.locator('[data-field="current-open-close"]');
  assert.equal(await liveRow.locator("dt").textContent(), "实时开清");
  assert.equal(await liveRow.locator('[data-field="open-spread"]').getAttribute("aria-label"), "开仓价差");
  assert.equal(await liveRow.locator('[data-field="close-spread"]').getAttribute("aria-label"), "平仓价差");
  assert.equal(await liveRow.evaluate((row) => row.nextElementSibling?.getAttribute("data-field")), "position-notional",
    "current open/close values must sit immediately before position value");
  const quantityLabel = await card.locator('[data-field="position-quantities"] dt').textContent();
  assert.equal(quantityLabel?.trim(), "仓位数量");
  const mutationsBefore = state.mutations.length;
  const positions = {
    long: original.long.position,
    short: original.short.position,
  };
  const cases = [
    { label: "+5 / -7", long: { ...positions.long, unrealizedPnl: 5 }, short: { ...positions.short, unrealizedPnl: -7 }, expected: -2, profit: "loss" },
    { label: "+5 / +7", long: { ...positions.long, unrealizedPnl: 5 }, short: { ...positions.short, unrealizedPnl: 7 }, expected: 12, profit: "gain" },
    { label: "+5 / -5", long: { ...positions.long, unrealizedPnl: 5 }, short: { ...positions.short, unrealizedPnl: -5 }, expected: 0, profit: null },
    { label: "missing PnL", long: { ...positions.long, unrealizedPnl: 5 }, short: { ...positions.short, unrealizedPnl: null }, expected: null, profit: null },
    { label: "missing position", long: { ...positions.long, unrealizedPnl: 5 }, short: null, expected: null, profit: null },
    { label: "positions not yet synchronized", long: null, short: null, expected: null, profit: null },
    { label: "confirmed empty positions", long: { ...positions.long, quantity: 0, unrealizedPnl: null }, short: { ...positions.short, quantity: 0, unrealizedPnl: null }, expected: 0, profit: null },
  ];
  const updatePositions = (long, short) => {
    state.hedgings = originalHedgings.map((record) => record.name === recordName
      ? { ...record, long: { ...record.long, position: long }, short: { ...record.short, position: short } }
      : record);
    broadcast(state);
  };
  try {
    for (const testCase of cases) {
      updatePositions(testCase.long, testCase.short);
      const hasPosition = (testCase.long?.quantity ?? 0) > 0 || (testCase.short?.quantity ?? 0) > 0;
      await page.waitForFunction(({ name, expected, profit, hasPosition }) => {
        const card = [...document.querySelectorAll("article.strategy-card")]
          .find((item) => item.getAttribute("aria-label")?.includes(name));
        const value = document.querySelector('.ant-popover:not(.ant-popover-hidden) [data-field="combined-pnl"] dd');
        if (!value) return false;
        const rendered = value.textContent?.trim();
        const matchesValue = expected === null ? rendered === "--" : rendered === String(expected);
        const profitValue = value.querySelector("[data-profit]")?.getAttribute("data-profit") ?? null;
        const close = card?.querySelector('button[aria-label="一键清仓"]');
        const actualRow = [...(card?.querySelectorAll("dt") || [])]
          .find((dt) => dt.textContent?.trim() === "实开实清");
        return matchesValue && profitValue === profit && close?.disabled === !hasPosition
          && Boolean(actualRow) === hasPosition;
      }, { name: recordName, expected: testCase.expected, profit: testCase.profit, hasPosition }, { timeout: DEFAULT_TIMEOUT });
      assert.equal(await card.getByRole("button", { name: "一键清仓", exact: true }).isDisabled(), !hasPosition, `${testCase.label} close availability`);
      assert.equal(await card.locator("dt").filter({ hasText: "实开实清" }).count(), hasPosition ? 1 : 0,
        `${testCase.label} actual open/close row visibility`);
      const rendered = (await value.textContent()).trim();
      if (testCase.expected === null) assert.equal(rendered, "--", `${testCase.label} should show a placeholder`);
      else assert.equal(Number(rendered.replaceAll(",", "")), testCase.expected, `${testCase.label} should sum signed PnL`);
      assert.equal(await value.locator("span").getAttribute("data-profit"), testCase.profit,
        `${testCase.label} should expose the expected gain/loss state`);
    }
    await explanationButton.click();
    await openStrategyCard(page, card);
    const detail = page.locator(".strategy-detail");
    assert.equal(await detail.getByRole("button", { name: "平仓", exact: true }).isDisabled(), true, "detail shares the empty-position close rule");
    await detail.getByRole("button", { name: "关闭", exact: true }).click();
    assert.match(await card.getByRole("button", { name: "一键开仓", exact: true }).textContent(), /未接入/);
    state.hedgings = originalHedgings.map((record) => record.name === recordName
      ? { ...record, metrics: record.metrics.map((value, index) => index === 9 ? 8 * 3_600_000 : index === 12 || index === 14 ? null : value) }
      : record);
    broadcast(state);
    await card.locator(".strategy-card__funding-delta").waitFor({ state: "hidden" });
    assert.equal(await card.locator('.strategy-card__funding-delta').count(), 0, "different funding periods must not show a direct fee difference");
    assert.equal(await funding.locator('[data-field="funding-0"]').getAttribute("data-hint"), null);
    assert.equal(await funding.locator('[data-field="funding-0"]').evaluate((el) => getComputedStyle(el).textDecorationLine), "none", "missing bounds must not imply a tooltip");
  } finally {
    state.hedgings = originalHedgings;
    broadcast(state);
    if (await page.locator(".strategy-card__extra:visible").count() > 0) {
      await explanationButton.click();
      await page.locator(".ant-popover").filter({ has: page.locator(".strategy-card__extra") }).waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
    }
  }
  assert.equal(state.mutations.length, mutationsBefore, "combined PnL display checks must not write strategies");
  await assertCurrentRoundProfit(page, state, recordName);
}

async function assertUnavailableMarketCard(page, state, recordName) {
  const originalHedgings = state.hedgings;
  const original = originalHedgings.find((record) => record.name === recordName);
  assert(original, `unknown mocked hedging ${recordName}`);
  const card = strategyCard(page, recordName, state);
  const body = card.locator('.strategy-card__metrics[aria-label="策略只读指标"]');
  const diagnostic = card.locator(".strategy-card__diagnostic, .strat-row__diagnostic");
  const unavailableCodes = [
    "missing-market", "missing-bbo-field", "mixed-frame-version",
    "invalid-bbo", "timestamp-overflow", "stale-bbo", "astro-book-freshness",
  ];
  const metricColors = async (metrics) => metrics.evaluate((element) => Object.fromEntries(
    [...element.querySelectorAll("dl > div, .strategy-card__funding-delta")].map((row) => {
      const values = [
        ...(row.matches(".strategy-card__funding-delta") ? [row] : []),
        ...row.querySelectorAll("dd, dd *, .strategy-card__funding-delta, .strategy-card__funding-delta *"),
      ].filter((item) => getComputedStyle(item).display !== "none");
      const key = row.getAttribute("data-field") || row.querySelector("dt")?.textContent?.trim() || row.className;
      return [key, {
        label: row.querySelector("dt") ? getComputedStyle(row.querySelector("dt")).color : null,
        values: values.map((item) => getComputedStyle(item).color),
      }];
    }),
  ));
  let initialMetricColors;
  const assertUnavailableColors = async (description) => {
    const colors = await metricColors(body);
    const current = colors["current-open-close"];
    assert(current?.label && current.values.length > 0, `${description} should expose current open/close colors`);
    assert(current.values.every((color) => color === current.label), `${description} current open/close values should use the muted label color`);
    for (const [key, expected] of Object.entries(initialMetricColors)) {
      if (key !== "current-open-close") assert.deepEqual(colors[key], expected, `${description} ${key} color should remain unchanged`);
    }
  };
  const waitForUnavailable = async (unavailable) => page.waitForFunction(({ name, unavailable: expected }) => {
    const cardElement = [...document.querySelectorAll("article.strategy-card")]
      .find((item) => item.getAttribute("aria-label")?.includes(name));
    const metrics = cardElement?.querySelector('.strategy-card__metrics[aria-label="策略只读指标"]');
    return (metrics?.getAttribute("data-market-unavailable") === "true") === expected;
  }, { name: recordName, unavailable });
  try {
    updateMockHedging(state, original.hedging.id, {
      hedging: { status: "running" },
      execution_diagnostic: { code: "opening-amount-below-minimum", message: "mock market color baseline" },
    });
    await assertVisible(card.getByText("mock market color baseline", { exact: true }), "rendered baseline before market color checks");
    initialMetricColors = await metricColors(body);
    for (const code of unavailableCodes) {
      updateMockHedging(state, original.hedging.id, {
        hedging: { status: "running" },
        execution_diagnostic: { code, message: `mock ${code} message` },
      });
      await waitForUnavailable(true);
      await assertUnavailableColors(`${code} card metrics`);
      assert.equal(await diagnostic.count(), 0, `${code} must hide the card diagnostic`);
      await openStrategyCard(page, card);
      const detail = page.locator(".strategy-detail:visible");
      await assertVisible(detail, `${code} strategy detail`);
      assert.equal(await detail.locator(".execution-diagnostic").count(), 0, `${code} must hide the detail diagnostic`);
      await detail.getByRole("button", { name: "关闭", exact: true }).click();
    }

    updateMockHedging(state, original.hedging.id, { execution_diagnostic: null });
    await waitForUnavailable(false);
    assert.deepEqual(await metricColors(body), initialMetricColors, "restored card metric colors");

    updateMockHedging(state, original.hedging.id, {
      hedging: { status: "disabled" },
      execution_diagnostic: { code: "astro-book-freshness", message: "mock stale disabled diagnostic" },
    });
    await card.locator('.strategy-card__status[data-status="disabled"]').waitFor();
    await waitForUnavailable(false);
    assert.deepEqual(await metricColors(body), initialMetricColors, "disabled cards ignore residual freshness diagnostics");
    assert.equal(await diagnostic.count(), 0);

    updateMockHedging(state, original.hedging.id, {
      hedging: { status: "running" },
      execution_diagnostic: { code: "opening-amount-below-minimum", message: "mock actionable blocker" },
    });
    await waitForUnavailable(false);
    await assertVisible(diagnostic, "non-market diagnostic in strategy card");
    assert.match(await diagnostic.textContent(), /mock actionable blocker/);
  } finally {
    state.hedgings = originalHedgings;
    broadcast(state);
    if (await page.locator(".strategy-detail:visible").count()) {
      await page.locator(".strategy-detail:visible").getByRole("button", { name: "关闭", exact: true }).click();
    }
  }
}

async function assertCurrentRoundProfit(page, state, recordName) {
  const originalHedgings = state.hedgings;
  const original = originalHedgings.find((record) => record.name === recordName);
  const card = strategyCard(page, recordName, state);
  const accounting = {
    longCashFlow: -100, longBasisNotional: 104, longFee: -1, longFunding: -2,
    shortCashFlow: 100, shortBasisNotional: -102, shortFee: -1, shortFunding: 1,
  };
  const active = { ...original.latest_episode, status: "open", accounting };
  const long = { ...original.long.position, quantity: 0.5, unrealizedPnl: 5 };
  const short = { ...original.short.position, quantity: 0.5, unrealizedPnl: 7 };
  const cases = [
    { label: "net gain after realized profit, fees and signed funding", expected: "11", profit: "gain" },
    { label: "net loss", long: { ...long, unrealizedPnl: -10 }, short: { ...short, unrealizedPnl: 1 }, expected: "-10", profit: "loss" },
    { label: "zero", long: { ...long, unrealizedPnl: 1 }, short: { ...short, unrealizedPnl: 0 }, expected: "0" },
    { label: "missing fee", episode: { ...active, accounting: { ...accounting, longFee: null } }, expected: "--" },
    { label: "missing funding", episode: { ...active, accounting: { ...accounting, shortFunding: null } }, expected: "--" },
    { label: "missing unrealized", long: { ...long, unrealizedPnl: null }, expected: "--" },
    { label: "previous closed round", episode: { ...active, status: "closed" }, expected: "--" },
    { label: "previous settling round", episode: { ...active, status: "settling" }, expected: "--" },
    { label: "missing current round", episode: null, expected: "--" },
    { label: "old API without accounting", episode: { ...active, accounting: undefined }, expected: "--" },
    { label: "different currencies", shortQuote: "USDC", expected: "--" },
    { label: "flat", long: { ...long, quantity: 0 }, short: { ...short, quantity: 0 }, hidden: true },
    { label: "positions not synchronized", long: null, short: null, hidden: true },
    { label: "futures ratio net gain", strategy: "futures-ratio-position", expected: "11", profit: "gain" },
  ];
  const before = state.mutations.length;
  const viewport = page.viewportSize();
  try {
    for (const item of cases) {
      state.hedgings = originalHedgings.map((record) => record !== original ? record : {
        ...record,
        hedging: { ...record.hedging, strategy: item.strategy ?? record.hedging.strategy },
        latest_episode: Object.hasOwn(item, "episode") ? item.episode : active,
        long: { ...record.long, position: Object.hasOwn(item, "long") ? item.long : long },
        short: { ...record.short, position: Object.hasOwn(item, "short") ? item.short : short,
          pair: { ...record.short.pair, quote: item.shortQuote ?? record.short.pair.quote } },
      });
      broadcast(state);
      await page.waitForFunction(({ name, expected, hidden, profit }) => {
        const card = [...document.querySelectorAll("article.strategy-card")].find((element) => element.getAttribute("aria-label")?.includes(name));
        const value = card?.querySelector('[data-field="position-notional"] [data-field="round-profit"]');
        return hidden ? !value : value?.textContent === expected
          && (value.querySelector("span")?.getAttribute("data-profit") ?? null) === profit;
      }, { name: recordName, expected: item.expected, hidden: item.hidden, profit: item.profit ?? null });
      if (item.profit) {
        const color = await card.locator('[data-field="round-profit"] span').evaluate((value) => getComputedStyle(value).color);
        const [red, green, blue] = color.match(/[\d.]+/g).map(Number);
        assert(item.profit === "gain" ? green > red && green > blue : red > green && red > blue, `${item.label}: ${color}`);
      }
    }
    for (const width of [1366, 390, 320]) {
      await page.setViewportSize({ width, height: 900 });
      await assertNoHorizontalOverflow(page, `${width}px current round profit`);
      assert(await card.evaluate((element) => element.scrollWidth <= element.clientWidth), "profit must fit the card");
      await card.screenshot({ path: `/tmp/arbitern-round-profit-${width}.png` });
    }
  } finally {
    state.hedgings = originalHedgings;
    broadcast(state);
    await page.setViewportSize(viewport);
  }
  assert.equal(state.mutations.length, before, "round profit display never writes strategies");
}

async function assertUnifiedPairCardLayout(page, initialTab, state) {
  const originalViewport = page.viewportSize() || { width: 1440, height: 900 };
  const originalOpportunities = state.opportunities;
  let currentTab = initialTab;
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 640 }]) {
      await page.setViewportSize(viewport);
      const tradingPanel = await switchMainTab(page, "交易", currentTab);
      currentTab = "交易";
      const strategyCard = tradingPanel.locator(".arbitern-hedging-list > li").first();
      await assertVisible(strategyCard, `${viewport.width}px strategy card`);
      const trading = await strategyCard.evaluate((card) => {
        const inner = card.querySelector(".strategy-card");
        const style = getComputedStyle(card);
        const innerStyle = inner ? getComputedStyle(inner) : null;
        const rect = card.getBoundingClientRect();
        return {
          width: rect.width,
          background: style.backgroundColor,
          border: [style.borderTopWidth, style.borderTopStyle, style.borderTopColor].join(" "),
          radius: style.borderRadius,
          padding: innerStyle ? [innerStyle.paddingTop, innerStyle.paddingRight, innerStyle.paddingBottom, innerStyle.paddingLeft].join(" ") : "",
          titleSize: inner?.querySelector(".strategy-card__name strong") ? getComputedStyle(inner.querySelector(".strategy-card__name strong")).fontSize : "",
          focusSizes: [...(inner?.querySelectorAll('[data-field="position-notional"] dd > span:not([data-field="round-profit"])') || [])].map((element) => getComputedStyle(element).fontSize),
          riskSizes: [...(inner?.querySelectorAll('.strategy-card__risk dd > span') || [])].map((element) => getComputedStyle(element).fontSize),
          overflow: card.scrollWidth > card.clientWidth,
        };
      });
      assert.equal(await tradingPanel.locator(".arbitern-hedging-list").evaluate((list) => {
        const style = getComputedStyle(list);
        return `${style.columnGap}/${style.rowGap}`;
      }), "8px/8px", `${viewport.width}px trading grid gap`);
      await assertStrategyCardContentBounds(strategyCard, `${viewport.width}px trading card`);

      const monitoringPanel = await switchMainTab(page, "监控", currentTab);
      currentTab = "监控";
      const monitoringCard = monitoringPanel.locator(".pair-list > li").first();
      await assertVisible(monitoringCard, `${viewport.width}px monitoring card`);
      const monitorOpen = monitoringCard.locator(".pair-row__open");
      assert.equal(await monitorOpen.count(), 1, "monitor card should keep one detail button");
      assert.equal(await monitorOpen.getAttribute("type"), "button", "monitor detail entry should remain a button");
      assert.equal(await monitoringCard.locator(".pair-row__summary").count(), 0, "monitor card must not copy the strategy summary layout");
      assert.doesNotMatch(await monitoringCard.textContent(), /开仓|阈值|仓位|浮盈/, "monitor card must only display market data, not strategy settings or signals");
      assert.equal(await monitoringCard.locator(".pair-row__state").textContent(), "实时", "crossing the recording threshold must not become an opening signal");
      assert.equal(await monitoringCard.locator(".pair-row__state").count(), 1, "monitor card should expose its header state");
      const monitoringFooter = monitoringCard.locator(".pair-row__foot");
      assert.match(await monitoringFooter.textContent(), /更新/, "monitor footer should show its update time");
      await assertVisible(monitoringCard.locator(".pair-row__detail"), "monitor detail entry");
      await assertVisible(monitoringCard.locator('.pair-leg[data-side="a"]'), "monitor A leg");
      await assertVisible(monitoringCard.locator('.pair-leg[data-side="b"]'), "monitor B leg");
      const monitoring = await monitoringCard.evaluate((card) => {
        const inner = card.querySelector(".pair-row__open");
        const style = getComputedStyle(card);
        const innerStyle = inner ? getComputedStyle(inner) : null;
        const title = card.querySelector(".pair-row__id strong");
        const rect = card.getBoundingClientRect();
        return {
          width: rect.width,
          background: style.backgroundColor,
          border: [style.borderTopWidth, style.borderTopStyle, style.borderTopColor].join(" "),
          radius: style.borderRadius,
          padding: innerStyle ? [innerStyle.paddingTop, innerStyle.paddingRight, innerStyle.paddingBottom, innerStyle.paddingLeft].join(" ") : "",
          titleSize: title ? getComputedStyle(title).fontSize : "",
          focusSizes: [...card.querySelectorAll(".pair-row__spread b")].map((element) => getComputedStyle(element).fontSize),
          overflow: card.scrollWidth > card.clientWidth,
        };
      });
      assert.equal(await monitoringPanel.locator(".pair-list").evaluate((list) => {
        const style = getComputedStyle(list);
        return `${style.columnGap}/${style.rowGap}`;
      }), "8px/8px", `${viewport.width}px monitoring grid gap`);
      assert.equal(trading.background, "rgb(20, 20, 20)", `${viewport.width}px reference trading card background`);
      assert.equal(trading.radius, "8px", `${viewport.width}px reference trading card radius`);
      assert.equal(trading.padding, "0px 0px 0px 0px", `${viewport.width}px trading header and body own their spacing`);
      assert.equal(monitoring.padding, "5px 10px 5px 10px", `${viewport.width}px monitor spacing is unchanged`);
      assert.equal(trading.titleSize, "13px", `${viewport.width}px trading title size`);
      assert.equal(monitoring.titleSize, "14px", `${viewport.width}px monitoring title size`);
      assert.deepEqual(trading.focusSizes, ["13px", "13px"], `${viewport.width}px trading values use compact inline rows`);
      assert.deepEqual(trading.riskSizes, ["13px", "13px", "13px", "13px"], `${viewport.width}px trading risk values use compact inline rows`);
      assert.deepEqual(monitoring.focusSizes, ["18px"], `${viewport.width}px monitor should highlight only its market spread`);
      assert(trading.width >= 260 && monitoring.width >= 280, `${viewport.width}px cards should honor their independent minimum widths`);
      assert.equal(trading.overflow || monitoring.overflow, false, `${viewport.width}px cards must not overflow internally`);
      await assertNoHorizontalOverflow(page, `${viewport.width}x${viewport.height} paired card pages`);

      if (viewport.width === 1440) {
        await monitorOpen.click();
        await assertVisible(page.locator(".watch-detail"), "monitor card detail button");
        await page.locator(".watch-detail").getByRole("button", { name: "关闭", exact: true }).click();
        await page.locator(".watch-detail").waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
      }
    }

    // The trading card has a smaller 260px floor than monitoring. Exercise the
    // floor and the two desktop widths that previously exposed a clipped tool
    // bar. CSS zoom approximates a browser zoom without changing the viewport.
    for (const viewport of [
      { width: 320, height: 900 },
      { width: 390, height: 640 },
      { width: 1366, height: 768 },
      { width: 1514, height: 768 },
    ]) {
      for (const zoom of [1, 1.1]) {
        await page.setViewportSize(viewport);
        await setCssZoom(page, zoom);
        const tradingPanel = await switchMainTab(page, "交易", currentTab);
        currentTab = "交易";
        const strategyCard = tradingPanel.locator(".arbitern-hedging-list > li").first();
        await assertVisible(strategyCard, `${viewport.width}px ${zoom * 100}% trading card`);
        await assertStrategyCardContentBounds(strategyCard, `${viewport.width}px ${zoom * 100}% trading card`);
        const width = await strategyCard.evaluate((card) => card.getBoundingClientRect().width);
        assert(width >= 260, `${viewport.width}px ${zoom * 100}% trading card must keep its 260px floor: ${width}`);
      }
    }
    await setCssZoom(page, 1);
    const monitoringPanel = await switchMainTab(page, "监控", currentTab);
    currentTab = "监控";
    await assertVisible(monitoringPanel.locator(".pair-list > li").first(), "monitoring panel after trading zoom checks");

    // Isolated fixture only: exercise two narrow cards, long identities and depth values.
    state.opportunities = [originalOpportunities[0], ...["ANTHROPIC_USDT", "USDEUSDC"].map((instrument, index) => ({
      ...originalOpportunities[0], id: `layout-${index}`,
      a_leg: { ...originalOpportunities[0].a_leg, instrument, price: "2067.81", size: "186188" },
      b_leg: { ...originalOpportunities[0].b_leg, instrument: instrument.replace("_", ""), price: "2040.07", size: "0.000123" },
      status: index === 0 ? "blocked" : "live",
    }))];
    broadcast(state);
    const cards = page.locator("#page-monitoring .pair-list > li");
    await page.waitForFunction(() => document.querySelectorAll("#page-monitoring .pair-list > li").length === 3);
    for (const [width, columns] of [[320, 1], [390, 1], [600, 2], [631, 2], [700, 2], [701, 2], [1440, 4]]) {
      await page.setViewportSize({ width, height: 885 });
      const layout = await cards.evaluateAll((items) => {
        const rects = items.map((item) => item.getBoundingClientRect());
        return {
          columns: getComputedStyle(items[0].parentElement).gridTemplateColumns.split(" ").length,
          sameRow: Math.abs(rects[0].top - rects[1].top) < 1,
          overflow: items.filter((item) => item.scrollWidth > item.clientWidth).map((item) => ({
            width: item.clientWidth, scroll: item.scrollWidth,
            children: [...item.querySelectorAll("span")].filter((child) => child.getBoundingClientRect().right > item.getBoundingClientRect().right)
              .map((child) => child.className),
          })),
          clippedValues: items.flatMap((item) => [...item.querySelectorAll(".pair-leg__price, .pair-leg__size, .pair-row__spread")])
            .filter((value) => value.scrollWidth > value.clientWidth).map((value) => value.textContent),
        };
      });
      assert.equal(layout.columns, columns, `${width}px monitoring column count`);
      assert.equal(layout.sameRow, columns > 1, `${width}px first two cards should follow the grid`);
      assert.deepEqual(layout.overflow, [], `${width}px monitoring card overflow`);
      assert.deepEqual(layout.clippedValues, [], `${width}px prices, depth and spread must remain readable`);
      await assertNoHorizontalOverflow(page, `${width}px monitoring grid`);
      if ([390, 631, 1440].includes(width)) await page.screenshot({ path: `/tmp/arbitern-monitoring-${width}.png` });
      if (width === 631) {
        await cards.first().locator(".pair-row__open").focus();
        await page.keyboard.press("Enter");
        await assertVisible(page.locator(".watch-detail"), "narrow monitoring card keyboard detail entry");
        await page.locator(".watch-detail").getByRole("button", { name: "关闭", exact: true }).click();
        await page.locator(".watch-detail").waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
      }
    }
  } finally {
    state.opportunities = originalOpportunities;
    broadcast(state);
    await setCssZoom(page, 1);
    await page.setViewportSize(originalViewport);
    if (currentTab !== initialTab) await switchMainTab(page, initialTab, currentTab);
  }
}

async function assertSettingsPageScrollLayout(page, description) {
  const settingsPage = page.locator("#page-settings");
  await settingsPage.evaluate((element) => { element.scrollTop = 0; });
  const layout = await settingsPage.locator(".settings-list").evaluate((list) => Array.from(list.querySelectorAll(".setting-row")).map((row) => {
    const group = row.closest(".settings-group");
    const rowRect = row.getBoundingClientRect();
    const groupRect = group?.getBoundingClientRect();
    return {
      label: row.textContent?.trim(),
      insideGroup: Boolean(groupRect)
        && rowRect.top >= groupRect.top
        && rowRect.bottom <= groupRect.bottom
        && rowRect.left >= groupRect.left
        && rowRect.right <= groupRect.right,
    };
  }));
  assert(layout.length > 0, `${description} should render setting rows`);
  assert(layout.every((row) => row.insideGroup), `${description} setting rows must fit their groups: ${JSON.stringify(layout)}`);

  const beforeScroll = await settingsPage.evaluate((element) => element.scrollTop);
  await settingsPage.hover();
  await page.mouse.wheel(0, 800);
  await page.waitForFunction(() => {
    const element = document.querySelector("#page-settings");
    return element !== null && element.scrollTop >= element.scrollHeight - element.clientHeight;
  }, null, { timeout: DEFAULT_TIMEOUT });
  const afterScroll = await settingsPage.evaluate((element) => element.scrollTop);
  assert(afterScroll > beforeScroll, `${description} wheel input should scroll #page-settings`);

  const lastRow = settingsPage.locator(".setting-row").last();
  const lastRowPosition = await lastRow.evaluate((row) => {
    const rowRect = row.getBoundingClientRect();
    const pageRect = row.closest("#page-settings").getBoundingClientRect();
    return { top: rowRect.top, bottom: rowRect.bottom, pageTop: pageRect.top, pageBottom: pageRect.bottom };
  });
  assert(lastRowPosition.top >= lastRowPosition.pageTop && lastRowPosition.bottom <= lastRowPosition.pageBottom,
    `${description} last setting row should be fully reachable: ${JSON.stringify(lastRowPosition)}`);
  await lastRow.click({ trial: true });
}

async function assertStrategyFormLayout(form, description, expectedReduceOnly) {
  const layout = await form.evaluate(async (formElement) => {
    // Measure the final layout, not the modal's temporary opening scale.
    await Promise.all((formElement.closest(".ant-modal") ?? formElement)
      .getAnimations({ subtree: true })
      .filter((animation) => animation.effect?.getTiming().iterations !== Infinity)
      .map((animation) => animation.finished.catch(() => {})));
    const options = formElement.querySelector(".strategy-options-grid");
    const unit = formElement.querySelector(".spread-unit-control");
    const status = formElement.querySelector(".strategy-status-switch");
    const checkboxInput = status?.querySelector('input[type="checkbox"]');
    const checkbox = checkboxInput?.closest(".ant-checkbox");
    const rect = (element) => element?.getBoundingClientRect();
    const optionsRect = rect(options);
    const unitRect = rect(unit);
    const statusRect = rect(status);
    const inputRect = rect(checkboxInput);
    const checkboxRect = rect(checkbox);
    return {
      modalWidth: rect(formElement.closest(".ant-modal"))?.width,
      optionsBottom: optionsRect?.bottom,
      unitTop: unitRect?.top,
      statusHeight: statusRect?.height,
      reduceOnly: checkboxInput?.checked,
      checkbox: checkboxInput && checkboxRect ? {
        opacity: getComputedStyle(checkboxInput).opacity,
        inputWidth: inputRect.width,
        inputHeight: inputRect.height,
        boxWidth: checkboxRect.width,
        boxHeight: checkboxRect.height,
      } : null,
    };
  });
  assert(Number.isFinite(layout.unitTop) && Number.isFinite(layout.optionsBottom),
    `${description} should expose the strategy options and spread unit controls: ${JSON.stringify(layout)}`);
  const gap = layout.unitTop - layout.optionsBottom;
  assert(layout.modalWidth <= 560, `${description} strategy modal should stay within 560px: ${JSON.stringify(layout)}`);
  assert(gap >= 6, `${description} spread unit control should be at least 6px below options: ${JSON.stringify({ ...layout, gap })}`);
  assert(layout.statusHeight <= 34, `${description} status control should stay on one row: ${JSON.stringify(layout)}`);
  if (expectedReduceOnly !== undefined) {
    assert.equal(layout.reduceOnly, expectedReduceOnly, `${description} reduce-only checkbox state`);
    assert(layout.checkbox, `${description} should expose the Ant Design checkbox input and visual box`);
    assert.equal(layout.checkbox.opacity, "0", `${description} checkbox input should remain transparent`);
    assert(Math.abs(layout.checkbox.inputWidth - layout.checkbox.boxWidth) <= 2
      && Math.abs(layout.checkbox.inputHeight - layout.checkbox.boxHeight) <= 2,
    `${description} checkbox input should match the visual box: ${JSON.stringify(layout.checkbox)}`);
  }
}

async function clickMarketOption(page, venue, instrument) {
  const option = page.locator(".instrument-options--portal li[role=option]").filter({ hasText: venue });
  await option.filter({ hasText: instrument }).first().click();
}

function venueFromMarketLabel(label) {
  const venueLabel = label.split(" · ", 1)[0];
  const venue = Object.entries({
    Binance: "binance", OKX: "okx", Bybit: "bybit", Bitget: "bitget", Gate: "gate",
    Hyperliquid: "hyperliquid", Aster: "aster", Kraken: "kraken",
  }).find(([name]) => name === venueLabel)?.[1];
  assert(venue, `unknown market label venue ${venueLabel}`);
  return { venueLabel, venue };
}

async function selectLeverage(page, form, label, value) {
  const combobox = form.getByRole("combobox", { name: label, exact: true });
  const optionName = `${value}×`;
  await combobox.click();
  await combobox.fill(String(value));
  await page.locator(`.ant-select-item-option[title="${optionName}"]:visible`).click();
}

async function selectNativeOption(page, form, label, optionText) {
  const combobox = form.getByRole("combobox", { name: label, exact: true });
  await combobox.click();
  const option = page.locator(".ant-select-item-option:visible").filter({ hasText: optionText }).last();
  await assertVisible(option, `${label} option ${optionText}`);
  await option.click();
}

async function selectTradingMode(page, form, label) {
  const labels = ["标准", "抢单", "慢速"];
  const targetIndex = labels.indexOf(label);
  assert(targetIndex >= 0, `unknown trading mode ${label}`);
  await form.getByRole("radiogroup", { name: "交易模式", exact: true })
    .getByRole("radio", { name: label, exact: true }).check();
  await page.waitForTimeout(100);
}

function marketPicker(form, leg) {
  return form.getByRole("combobox", { name: `${leg} 腿交易所`, exact: true });
}

async function assertNoCustomStrategyName(form) {
  assert.equal(await form.locator("input[name=strategy_name]").count(), 0, "strategy names are generated from actual legs");
  assert.equal(await form.locator("details.strategy-name-options").count(), 0, "custom name controls are removed");
}

async function assertNoDisplayMultiplier(form) {
  assert.equal(await form.getByRole("group", { name: "汇率显示倍数", exact: true }).count(), 0);
  assert.equal(await form.locator("input[name=rate_multiply]").count(), 0, "display multiplier has no visible or hidden control");
}

function selectedMarket(form, leg) {
  const dataLeg = leg === "A" ? "long" : "short";
  return form.locator(`.strategy-exchange-leg[data-leg="${dataLeg}"] .market-picker__selected-meta`).first();
}

async function selectMarketOption(page, form, leg, label) {
  const picker = marketPicker(form, leg);
  const { venueLabel } = venueFromMarketLabel(label);
  const instrument = label.split(" · ").at(-1);
  assert.equal(await form.getByRole("combobox", { name: `${leg} 腿交易所币对`, exact: true }).count(), 0,
    `${leg} should expose a venue selector instead of a pair selector`);
  await picker.click();
  const option = page.locator(`.ant-select-item-option[title="${venueLabel}"]:visible`).last();
  await option.waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT });
  await option.click();
  await page.waitForTimeout(300);
  const selected = selectedMarket(form, leg);
  await selected.waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT });
  assert.match((await selected.textContent()).trim(), new RegExp(instrument.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")),
    `${leg} should auto-match ${instrument} after choosing ${venueLabel}`);
  const wallet = form.locator(`.strategy-exchange-leg[data-leg="${leg === "A" ? "long" : "short"}"] .strategy-default-wallet`);
  await assertVisible(wallet, `${leg} default wallet`);
  assert.match(await wallet.textContent(), /默认钱包/);
  assert.equal(await form.getByRole("combobox", { name: `${leg} 腿执行账户`, exact: true }).count(), 0,
    `${leg} should not expose an account selector`);
}

async function visibleCatalogOptionLabels(page) {
  return page.locator(".ant-select-dropdown:visible .ant-select-item-option").evaluateAll((options) => options.map((option) => (
    option.getAttribute("title") || option.textContent || ""
  ).trim()).filter(Boolean));
}

function strategyTypeButton(form, type) {
  return form.getByRole("button", { name: new RegExp(`^${type} `), exact: false });
}

function editorLegPair(form, dataLeg) {
  return form.locator(`.strategy-exchange-leg[data-leg="${dataLeg}"] .market-picker__selected-meta`).first();
}

function leverageShortcut(group, value) {
  return group.getByRole("button", { name: `${value}×`, exact: true });
}

function strategyCard(page, name, state) {
  const record = state.hedgings.findLast((item) => item.hedging.id === name || item.name === name);
  assert(record, `unknown strategy fixture ${name}`);
  return page.locator(`article.strategy-card[data-hedging-id="${record.hedging.id}"]`);
}

function strategyMetricRow(card, label) {
  return card.locator("dt").filter({ hasText: label }).first().locator("..");
}

async function openStrategyCard(page, card) {
  await card.getByRole("button", { name: "查看策略详情", exact: true }).click();
}

async function assertPositionLadderWorkflow(page, state) {
  const writes = state.mutations.length;
  const leverageReads = state.leverageRequests.length;
  const previewReads = state.previewGetCount;
  await switchMainTab(page, "交易");
  await page.getByRole("button", { name: "添加策略", exact: true }).click();
  const form = page.locator(".config-form--creator");
  await assertVisible(form, "position ladder strategy draft");
  await strategyTypeButton(form, "FF").click();
  const coin = form.getByRole("searchbox", { name: "策略币种", exact: true });
  await coin.fill("BTC");
  await selectMarketOption(page, form, "A", "Binance · U 本位合约 · BTCUSDT");
  await waitForCatalogRequest(state, (request) => request.search === "BTC"
    && request.venue === "binance" && request.kind === "contract",
    "Binance contract catalog for position ladder strategy");
  await selectMarketOption(page, form, "B", "OKX · 永续合约 · BTC-USDT-SWAP");
  await waitForCatalogRequest(state, (request) => request.search === "BTC"
    && request.venue === "okx" && request.kind === "contract",
    "OKX contract catalog for position ladder strategy");
  await waitForLeverageGets(state, leverageReads + 2, "position ladder contract leverage reads");
  await waitForPreviewGets(state, previewReads + 1, "position ladder pair minimum read");
  await assertNoCustomStrategyName(form);
  const maxPosition = form.locator("input[name=max_position_notional]");
  await maxPosition.fill("500.01");
  await selectTradingMode(page, form, "抢单");
  assert.equal(await form.locator('input[name="execution_mode"]:checked').inputValue(), "boost", "new strategy should submit the selected boost mode");

  const unitControl = form.locator('[role="radiogroup"][aria-label="价差输入单位"]');
  const percentRadio = unitControl.locator('input[type="radio"]').nth(0);
  const bpsRadio = unitControl.locator('input[type="radio"]').nth(1);
  const percentUnit = unitControl.locator("label").filter({ hasText: "百分比 (%)" }).first();
  const bpsUnit = unitControl.locator("label").filter({ hasText: "bps" }).first();
  assert.equal(await percentRadio.isChecked(), true, "ordinary ladder should default to percent input");
  const openEnabled = form.getByRole("checkbox", { name: "启用开仓仓位阶梯", exact: true });
  const closeEnabled = form.getByRole("checkbox", { name: "启用清仓仓位阶梯", exact: true });
  assert.equal(await openEnabled.isChecked(), true, "new ordinary strategies should enable the open ladder by default");
  assert.equal(await closeEnabled.isChecked(), true, "new ordinary strategies should enable the close ladder by default");
  assert.equal((await form.locator('[data-side="open"] .position-ladder-fields__side-header .strategy-form-row__label').textContent()).replace("*", "").trim(),
    "开仓价差", "open ladder should use the price-spread heading");
  assert.equal((await form.locator('[data-side="close"] .position-ladder-fields__side-header .strategy-form-row__label').textContent()).replace("*", "").trim(),
    "清仓价差", "close ladder should use the price-spread heading");
  assert.equal(await form.getByText("1阶段", { exact: true }).count(), 2, "both enabled ladders should render their first stage");
  assert.equal(await form.getByText("2阶段", { exact: true }).count(), 2, "both enabled ladders should render their second stage");
  assert.match(await form.locator('[data-side="open"] .position-ladder-fields__direction').textContent(), /↑/,
    "open ladder should show increasing direction");
  assert.match(await form.locator('[data-side="close"] .position-ladder-fields__direction').textContent(), /↓/,
    "close ladder should show decreasing direction");
  const open1 = form.getByRole("spinbutton", { name: "开仓第1行阈值（%）", exact: true });
  const open1Amount = form.getByRole("spinbutton", { name: "开仓第1行目标仓位金额", exact: true });
  const close1 = form.getByRole("spinbutton", { name: "清仓第1行阈值（%）", exact: true });
  const close1Amount = form.getByRole("spinbutton", { name: "清仓第1行目标仓位金额", exact: true });
  await assertVisible(open1, "first open ladder threshold");
  await assertVisible(close1, "first close ladder threshold");
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第2行阈值（%）", exact: true }).count(), 1,
    "new ordinary strategies should start with two open stages");
  assert.equal(await form.getByRole("spinbutton", { name: "清仓第2行阈值（%）", exact: true }).count(), 1,
    "new ordinary strategies should start with two close stages");
  assert.equal(await open1.inputValue(), "1", "first open threshold should use the entry spread");
  assert.equal(await close1.inputValue(), "0.8", "first close threshold should use the exit spread");
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第1行目标仓位金额", exact: true }).inputValue(), "250.005",
    "first open stage should default to half of the position limit");
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第2行目标仓位金额", exact: true }).inputValue(), "500.01",
    "second open stage should default to the full position limit");
  assert.equal(await form.getByRole("spinbutton", { name: "清仓第1行目标仓位金额", exact: true }).inputValue(), "250.005",
    "first close stage should default to half of the position limit");
  assert.equal(await form.getByRole("spinbutton", { name: "清仓第2行目标仓位金额", exact: true }).inputValue(), "0",
    "second close stage should default to zero remaining position");
  assert.deepEqual(JSON.parse(await form.locator('input[name="position_ladder"]').inputValue()), {
    open: [{ threshold: "100", target_notional: "250.005" }, { threshold: "120", target_notional: "500.01" }],
    close: [{ threshold: "80", target_notional: "250.005" }, { threshold: "60", target_notional: "0" }],
  }, "default ladder amounts should serialize exact decimal halves and full limits");
  await open1Amount.fill("120");
  await maxPosition.fill("500");
  assert.equal(await open1Amount.inputValue(), "120", "manual first-stage amount should survive a position-limit change");
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第2行目标仓位金额", exact: true }).inputValue(), "500",
    "automatic full-position amount should follow the restored position limit");
  assert.equal(await form.getByRole("spinbutton", { name: "清仓第1行目标仓位金额", exact: true }).inputValue(), "250",
    "automatic close half amount should follow the restored position limit");
  await open1.fill("1.2345");
  await form.getByRole("spinbutton", { name: "开仓第2行阈值（%）", exact: true }).fill("2.5");
  await form.getByRole("spinbutton", { name: "开仓第2行目标仓位金额", exact: true }).fill("250");
  await close1.fill("0.6");
  await close1Amount.fill("250");
  await form.getByRole("spinbutton", { name: "清仓第2行阈值（%）", exact: true }).fill("0.1234");
  await form.getByRole("spinbutton", { name: "清仓第2行目标仓位金额", exact: true }).fill("80");
  await form.getByRole("button", { name: "新增开仓阶梯行", exact: true }).click();
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第3行阈值（%）", exact: true }).count(), 1,
    "the existing append action should add a stage");
  await form.getByRole("button", { name: "删除开仓第3行", exact: true }).click();
  await form.getByRole("button", { name: "顶部插入开仓阶梯行", exact: true }).click();
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第3行阈值（%）", exact: true }).count(), 1,
    "the top insertion action should add a stage");
  await form.getByRole("button", { name: "删除开仓第1行", exact: true }).click();
  assert.equal(await form.getByRole("spinbutton", { name: "开仓价差（%）", exact: true }).count(), 0,
    "enabling an open ladder should hide the single open threshold");
  assert.equal(await form.getByRole("spinbutton", { name: "平仓价差（%）", exact: true }).count(), 0,
    "enabling a close ladder should hide the single close threshold");

  await bpsUnit.click();
  assert.equal(await bpsRadio.isChecked(), true, "bps should be the selected ladder input unit");
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第1行阈值（bps）", exact: true }).inputValue(), "123.45");
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第2行阈值（bps）", exact: true }).inputValue(), "250");
  assert.equal(await form.getByRole("spinbutton", { name: "清仓第1行阈值（bps）", exact: true }).inputValue(), "60");
  assert.equal(await form.getByRole("spinbutton", { name: "清仓第2行阈值（bps）", exact: true }).inputValue(), "12.34");
  await percentUnit.click();
  assert.equal(await percentRadio.isChecked(), true, "percent should be restored as the selected ladder input unit");
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第1行阈值（%）", exact: true }).inputValue(), "1.2345");
  assert.equal(await form.getByRole("spinbutton", { name: "开仓第2行阈值（%）", exact: true }).inputValue(), "2.5");
  assert.equal(await form.getByRole("spinbutton", { name: "清仓第1行阈值（%）", exact: true }).inputValue(), "0.6");
  assert.equal(await form.getByRole("spinbutton", { name: "清仓第2行阈值（%）", exact: true }).inputValue(), "0.1234");

  await form.getByRole("button", { name: "创建策略", exact: true }).click();
  const create = await waitForMutation(state, (item) => item.method === "POST"
    && item.url === "/api/v1/hedgings" && item.body.name === "BTC" && state.mutations.indexOf(item) >= writes, "position ladder strategy creation");
  const ladder = {
    open: [{ threshold: "123.45", target_notional: "120" }, { threshold: "250", target_notional: "250" }],
    close: [{ threshold: "60", target_notional: "250" }, { threshold: "12.34", target_notional: "80" }],
  };
  assert.deepEqual(create.body.position_ladder, ladder, "ordinary ladder should submit native bps thresholds and both sides");
  assert.equal(create.body.execution_mode, "boost", "strategy creation should submit the selected execution mode");
  assert.equal(String(create.body.entry_spread_bps), "100", "ladder creation should retain the legacy entry value only in the request");
  assert.equal(String(create.body.exit_spread_bps), "80", "ladder creation should retain the legacy close value only in the request");
  assert.equal(state.mutations.length, writes + 1, "creating an ordinary ladder should make one write");
  const ladderRecord = state.hedgings.at(-1);
  assert.deepEqual(state.hedgings.find((record) => record.hedging.id === ladderRecord.hedging.id)?.hedging.positionLadder, ladder,
    "mock GET state should expose the saved ladder as hedging.positionLadder");

  const card = strategyCard(page, ladderRecord.hedging.id, state);
  await assertVisible(card, "created position ladder card");
  assert.equal(await card.locator(".strategy-card__type").filter({ hasText: "抢单" }).count(), 1, "strategy card should show the execution mode");
  await openStrategyCard(page, card);
  const detail = page.locator(".strategy-detail");
  await assertVisible(detail, "position ladder strategy detail");
  await detail.getByRole("button", { name: "编辑", exact: true }).click();
  const editor = page.locator(".config-form--editor");
  await assertVisible(editor, "position ladder editor");
  assert.equal(await editor.getByRole("checkbox", { name: "启用开仓仓位阶梯", exact: true }).isChecked(), true);
  assert.equal(await editor.getByRole("checkbox", { name: "启用清仓仓位阶梯", exact: true }).isChecked(), true);
  assert.equal(await editor.locator('input[name="execution_mode"]:checked').inputValue(), "boost", "editor should refill the saved execution mode");
  await selectTradingMode(page, editor, "慢速");
  assert.equal(await editor.locator('input[name="execution_mode"]:checked').inputValue(), "slow", "editor should update the execution mode");
  assert.equal(await editor.getByRole("spinbutton", { name: "开仓第1行阈值（%）", exact: true }).inputValue(), "1.2345");
  assert.equal(await editor.getByRole("spinbutton", { name: "开仓第2行目标仓位金额", exact: true }).inputValue(), "250");
  assert.equal(await editor.getByRole("spinbutton", { name: "清仓第1行阈值（%）", exact: true }).inputValue(), "0.6");
  assert.equal(await editor.getByRole("spinbutton", { name: "清仓第2行目标仓位金额", exact: true }).inputValue(), "80");
  for (const width of [1366, 320]) {
    await page.setViewportSize({ width, height: 900 });
    await assertNoHorizontalOverflow(page, `${width}px position ladder editor`);
  }
  await page.setViewportSize({ width: 1366, height: 900 });
  await editor.screenshot({ path: POSITION_LADDER_DESKTOP_SCREENSHOT_PATH, fullPage: false });
  await page.setViewportSize({ width: 320, height: 900 });
  await editor.screenshot({ path: POSITION_LADDER_MOBILE_SCREENSHOT_PATH, fullPage: false });
  await page.setViewportSize({ width: 1440, height: 900 });

  // Disabling one side submits an explicit empty side while preserving the other side.
  await editor.getByRole("checkbox", { name: "启用清仓仓位阶梯", exact: true }).click();
  assert.equal(await editor.getByRole("spinbutton", { name: "清仓第1行阈值（%）", exact: true }).count(), 0,
    "disabling the close side should remove its ladder rows from the visible form");
  assert.equal(await editor.getByRole("spinbutton", { name: "平仓价差（%）", exact: true }).count(), 1,
    "disabling the close side should restore the single close threshold");
  await editor.getByRole("button", { name: "保存修改", exact: true }).click();
  const closeSideUpdate = await waitForMutation(state, (item) => item.method === "PUT"
    && item.url === `/api/v1/hedgings/${state.hedgings.find((record) => record.hedging.id === ladderRecord.hedging.id).hedging.id}`
    && item.body.name === "BTC", "position ladder close-side update");
  assert.deepEqual(closeSideUpdate.body.position_ladder, { open: ladder.open, close: [] },
    "disabling one ladder side should submit an empty close side");
  assert.equal(closeSideUpdate.body.execution_mode, "slow", "ladder edits should preserve the selected slow mode");
  assert.deepEqual(state.hedgings.find((record) => record.hedging.id === ladderRecord.hedging.id)?.hedging.positionLadder,
    { open: ladder.open, close: [] }, "mock GET should preserve the remaining open ladder");
  await editor.waitFor({ state: "hidden" });
  await detail.getByRole("button", { name: "关闭", exact: true }).click();

  const updatedCard = strategyCard(page, ladderRecord.hedging.id, state);
  await openStrategyCard(page, updatedCard);
  const updatedDetail = page.locator(".strategy-detail");
  await updatedDetail.getByRole("button", { name: "编辑", exact: true }).click();
  const clearedEditor = page.locator(".config-form--editor");
  await assertVisible(clearedEditor, "position ladder editor after close-side update");
  assert.equal(await clearedEditor.getByRole("checkbox", { name: "启用清仓仓位阶梯", exact: true }).isChecked(), false);
  assert.equal(await clearedEditor.getByRole("spinbutton", { name: "清仓第1行阈值（%）", exact: true }).count(), 0);
  assert.equal(await clearedEditor.getByRole("spinbutton", { name: "平仓价差（%）", exact: true }).count(), 1,
    "a cleared close ladder should remain editable through the single close threshold");
  await clearedEditor.getByRole("button", { name: "删除开仓第1行", exact: true }).click();
  await clearedEditor.getByRole("button", { name: "删除开仓第1行", exact: true }).click();
  assert.equal(await clearedEditor.getByRole("checkbox", { name: "启用开仓仓位阶梯", exact: true }).isChecked(), false,
    "deleting the final open ladder row should disable the open side");
  assert.equal(await clearedEditor.locator('input[name="position_ladder"]').inputValue(), "null",
    "removing the final ladder row on both sides should serialize null");
  await clearedEditor.getByRole("button", { name: "保存修改", exact: true }).click();
  const clearUpdate = await waitForMutation(state, (item) => item.method === "PUT"
    && item.url === closeSideUpdate.url && item.body.name === "BTC"
    && item.body.position_ladder === null, "position ladder null clear");
  assert.equal(clearUpdate.body.position_ladder, null, "clearing the final ladder side should submit null");
  assert.equal(state.hedgings.find((record) => record.hedging.id === ladderRecord.hedging.id)?.hedging.positionLadder, null,
    "mock GET should return null after clearing the ladder");
  assert.equal(state.mutations.length, writes + 3, "ladder create, side disable, and null clear should make three writes");
  await clearedEditor.waitFor({ state: "hidden" });
  await updatedDetail.getByRole("button", { name: "关闭", exact: true }).click();
}

async function assertStrategyCoinVenueWorkflow(page, state) {
  const writes = state.mutations.length;
  await page.getByRole("button", { name: "添加策略", exact: true }).click();
  const form = page.locator(".config-form--creator");
  await assertVisible(form, "coin and venue strategy draft");
  for (const [type, label] of [["SF", "现货 / 合约"], ["FF", "合约 / 合约"], ["FR", "期汇"], ["FS", "合约 / 现货"], ["SS", "现货 / 现货"]]) {
    assert.equal(await strategyTypeButton(form, type).getAttribute("aria-label"), `${type} ${label}`,
      `${type} should keep its accessible full name`);
  }
  await strategyTypeButton(form, "FF").click();
  const coin = form.getByRole("searchbox", { name: "策略币种", exact: true });
  const beforeXau = state.catalogRequests.length;
  await coin.fill("XAU-CL");
  await page.waitForTimeout(250);
  assert.equal(state.catalogRequests.length, beforeXau, "XAU-CL input must wait for venue selection");
  await selectMarketOption(page, form, "A", "Binance · U 本位合约 · XAUUSDT");
  await waitForCatalogRequest(state, (request) => request.search === "XAU" && request.venue === "binance" && request.kind === "contract",
    "XAU contract lookup", beforeXau);
  await selectMarketOption(page, form, "B", "Binance · U 本位合约 · CLUSDT");
  await waitForCatalogRequest(state, (request) => request.search === "CL" && request.venue === "binance" && request.kind === "contract",
    "CL contract lookup", beforeXau);
  assert.equal(await selectedMarket(form, "A").textContent(), "XAUUSDT");
  assert.equal(await selectedMarket(form, "B").textContent(), "CLUSDT");
  await page.setViewportSize({ width: 1366, height: 900 });
  await form.screenshot({ path: STRATEGY_XAU_CL_DESKTOP_SCREENSHOT_PATH, fullPage: false });
  await page.setViewportSize({ width: 320, height: 900 });
  await form.screenshot({ path: STRATEGY_XAU_CL_MOBILE_SCREENSHOT_PATH, fullPage: false });
  await page.setViewportSize({ width: 1366, height: 900 });

  // Editing the coin clears both products/routes, then reuses existing venues
  // to match each side. A later venue change rematches only that side.
  const beforeBtcEth = state.catalogRequests.length;
  await coin.fill("BTC-ETH");
  await waitForCatalogRequest(state, (request) => request.search === "BTC" && request.venue === "binance" && request.kind === "contract",
    "BTC contract lookup after coin change", beforeBtcEth);
  await waitForCatalogRequest(state, (request) => request.search === "ETH" && request.venue === "binance" && request.kind === "contract",
    "ETH contract lookup after coin change", beforeBtcEth);
  assert.equal(await selectedMarket(form, "A").textContent(), "BTCUSDT");
  assert.equal(await selectedMarket(form, "B").textContent(), "ETHUSDT");
  await selectMarketOption(page, form, "B", "OKX · 永续合约 · ETH-USDT-SWAP");
  await waitForCatalogRequest(state, (request) => request.search === "ETH" && request.venue === "okx" && request.kind === "contract",
    "ETH OKX rematch", beforeBtcEth);
  assert.equal(await selectedMarket(form, "B").textContent(), "ETH-USDT-SWAP");
  await page.setViewportSize({ width: 1366, height: 900 });
  await form.screenshot({ path: STRATEGY_BTC_ETH_DESKTOP_SCREENSHOT_PATH, fullPage: false });
  await page.setViewportSize({ width: 320, height: 900 });
  await form.screenshot({ path: STRATEGY_BTC_ETH_MOBILE_SCREENSHOT_PATH, fullPage: false });
  await page.setViewportSize({ width: 1440, height: 900 });
  await form.getByRole("button", { name: "取消", exact: true }).click();
  await form.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
  assert.equal(state.mutations.length, writes, "coin and venue matching must not write before confirmation");
}

async function assertStrategyPairIdentityWorkflow(page, state) {
  const record = hedgingFromRequest({
    name: "CL-PAXG", enabled: false,
    long: { market: "binance-futures", pair: "XAUUSDT", account: "mock-binance-account" },
    short: { market: "binance-futures", pair: "CLUSDT", account: "mock-binance-account" },
    max_position_notional: "30", min_order_notional: "10", max_order_notional: "12",
    long_leverage: "1", short_leverage: "1",
    futures_ratio: { entry_ratio: "0.0448", exit_ratio: "0.046", position_value_ratio: "1", regression_ratio: null },
  }, "pair-identity-fixture");
  record.execution.card_options = { rate_multiply: "1000" };
  record.futures_ratio = { ...record.futures_ratio, open_ratio: 46.233873, close_ratio: 46.226601 };
  state.hedgings = [record];
  await page.reload({ waitUntil: "domcontentloaded" });
  await dismissSetupOffer(page);
  const card = strategyCard(page, record.hedging.id, state);
  await assertVisible(card, "card with stale custom name");
  assert.equal(await card.locator(".strategy-card__name strong").textContent(), "XAU - CL");
  assert.equal(await card.getAttribute("aria-label"), "XAU - CL");
  assert.equal(await card.locator('[data-field="open-ratio"]').textContent(), "46.233873");
  assert.equal(await card.locator('[data-field="close-ratio"]').textContent(), "46.226601");
  assert.match(await strategyMetricRow(card, "开清条件").textContent(), /0\.0448\s*\/\s*0\.046/);
  assert.equal(await card.locator(".strategy-card__custom-name").count(), 0);
  assert.doesNotMatch(await card.textContent(), /CL-PAXG|自定义名称/);
  for (const width of [1366, 320]) {
    await page.setViewportSize({ width, height: 900 });
    await assertNoHorizontalOverflow(page, `${width}px actual pair label`);
    await card.screenshot({ path: `/tmp/arbitern-pair-identity-${width}.png` });
  }
  await page.setViewportSize({ width: 1440, height: 900 });
  await openStrategyCard(page, card);
  const detail = page.locator(".strategy-detail");
  assert.equal(await detail.locator(".workspace-modal__identity > strong").textContent(), "XAU - CL");
  await detail.getByRole("button", { name: "关闭", exact: true }).click();
  assert.equal(state.mutations.length, 0, "displaying actual pairs must not rewrite saved trading configuration");

  await card.getByRole("button", { name: "编辑策略", exact: true }).click();
  const editor = page.locator(".config-form--editor");
  const coin = editor.getByRole("searchbox", { name: "策略币种", exact: true });
  await page.waitForFunction(() => document.querySelector('[aria-label="策略币种"]')?.value === "XAU - CL");
  await assertNoDisplayMultiplier(editor);
  assert.equal(await editor.getByRole("spinbutton", { name: "开仓汇率", exact: true }).inputValue(), "0.0448");
  assert.equal(await editor.getByRole("spinbutton", { name: "清仓汇率", exact: true }).inputValue(), "0.046");
  await coin.fill("XAU / CL");
  await assertVisible(editor.getByRole("alert").filter({ hasText: "不支持 / 分隔" }), "slash separator validation");
  assert.equal(await editor.getByRole("button", { name: "保存修改", exact: true }).isDisabled(), true);
  assert.equal(state.mutations.length, 0, "slash input cannot write a strategy");
  await coin.fill("cl-xau");
  await coin.blur();
  assert.equal(await coin.inputValue(), "CL - XAU");
  await page.waitForFunction(() => !document.querySelector('.config-form--editor button[type="submit"]')?.disabled);
  await assertNoCustomStrategyName(editor);
  await editor.getByRole("button", { name: "保存修改", exact: true }).click();
  await editor.waitFor({ state: "hidden" });
  const updated = state.hedgings.find((item) => item.hedging.id === record.hedging.id);
  assert.equal(updated.name, "CL - XAU", "changing the pair regenerates its name");
  assert.equal(updated.hedging.long.pair, "CLUSDT");
  assert.equal(updated.hedging.short.pair, "XAUUSDT");
  assert.equal(state.mutations.length, 1);
  assert.equal(state.mutations[0].body.swap_legs, true);
  assert.deepEqual(state.mutations[0].body.params, ["30", "0.0448", "0.046", "1", null]);
  assert.equal(state.mutations[0].body.card_options.rate_multiply, "1");

  const updatedCard = strategyCard(page, record.hedging.id, state);
  await updatedCard.getByRole("button", { name: "编辑策略", exact: true }).click();
  await page.waitForFunction(() => document.querySelector('[aria-label="策略币种"]')?.value === "CL - XAU");
  await editor.getByRole("button", { name: /互换 A \/ B/ }).click();
  assert.equal(await coin.inputValue(), "XAU - CL");
  await assertNoCustomStrategyName(editor);
  await editor.getByRole("button", { name: "取消", exact: true }).click();
  assert.equal(state.mutations.length, 1, "canceling a swap does not persist its name or identities");

  await updatedCard.getByRole("button", { name: "复制策略", exact: true }).click();
  const copy = page.locator(".config-form--creator");
  await page.waitForFunction(() => document.querySelector('[aria-label="策略币种"]')?.value === "CL - XAU");
  await copy.getByRole("searchbox", { name: "策略币种", exact: true }).fill("BTC-ETH");
  await copy.getByRole("searchbox", { name: "策略币种", exact: true }).blur();
  await page.waitForFunction(() => !document.querySelector('.config-form--creator button[type="submit"]')?.disabled);
  await assertNoCustomStrategyName(copy);
  await copy.getByRole("button", { name: "创建策略", exact: true }).click();
  await copy.waitFor({ state: "hidden" });
  assert.equal(state.mutations.length, 2);
  assert.equal(state.mutations[1].body.name, "BTC - ETH");
  assert.equal(state.mutations[1].body.long.pair, "BTCUSDT");
  assert.equal(state.mutations[1].body.short.pair, "ETHUSDT");
  assert.equal(state.hedgings.find((item) => item.hedging.id === record.hedging.id).name, "CL - XAU");
}

async function assertAstroImportWorkflow(page, state) {
  const originalCount = MARKETS.length;
  const originalAccountCount = ACCOUNTS.length;
  const writes = state.mutations.length;
  const sample = { type: "FR", name: "SKHYNIX-SKHY", buyEx: "binance", sellEx: "binance",
    openPosition: 7.293558149589278, closePosition: 7.414018284719199, regressionValue: 10000000,
    positionValueRatio: 2,
    maxTradeUSDT: 500, minNotional: 50, maxNotional: 100, leverage: 2, rateMultiply: "M",
    startTime: 0, status: false, disableClose: false, disableOpen: false, boostMode: true, slowMode: false,
    preventAutoDelete: false,
    priceAlert: null, adjustParams: null,
    stopLoss: "", aMaxPos: 0, bMaxPos: 0 };
  const native = (base) => ({ ...market("binance", "usdm_futures", `${base}USDT`, base), base_asset: base });
  // A prefix match must never win over the exact B asset, even across catalog pages.
  MARKETS.push(native("SKHYNIX"), ...Array.from({ length: 80 }, (_, i) => native(`SKHYNOISE${i}`)), native("SKHY"));
  try {
    await page.getByRole("button", { name: "添加策略", exact: true }).click();
    const form = page.locator(".config-form--creator");
    assert.equal(await form.locator(".astro-import").count(), 0, "JSON import is no longer inside Add Strategy");
    const fullToDisableOpen = form.locator("input[name=full_to_disable_open]");
    assert.equal(await fullToDisableOpen.count(), 1, "normal strategy forms expose the full-position open control");
    assert.equal(await fullToDisableOpen.isChecked(), false, "new strategy drafts leave full-position open enabled");
    await form.getByRole("button", { name: "取消", exact: true }).click();
    await page.getByRole("button", { name: "导入策略", exact: true }).click();
    const text = form.getByRole("textbox", { name: "Astro 配置", exact: true });
    const importButton = form.getByRole("button", { name: "导入并创建", exact: true });
    assert.equal(await form.locator("input[name=full_to_disable_open]").count(), 0,
      "the independent Astro import form has no unrelated strategy controls");
    for (const [input, problem] of [
      ["ASTRO-QUICK-COPY: {broken}", null],
      [JSON.stringify({ ...sample, unknownTradingOption: true }), "unknownTradingOption"],
      [JSON.stringify({ ...sample, name: "NO_SUCH_ASSET-SKHY" }), null],
    ]) {
      await text.fill(input);
      await importButton.click();
      await assertVisible(problem ? form.getByRole("alert").filter({ hasText: problem }) : form.getByRole("alert"), "invalid import stays open");
      assert.equal(await text.inputValue(), input, "failed import retains JSON for correction");
      assert.equal(state.mutations.length, writes, "invalid import must not create");
    }
    await text.fill(JSON.stringify(sample));
    await form.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(state.mutations.length, writes, "cancelled import does not create");
    await page.getByRole("button", { name: "导入策略", exact: true }).click();
    assert.equal(await text.inputValue(), "", "reopened import starts empty");
    await text.fill(`ASTRO-QUICK-COPY:&#x20;${JSON.stringify(sample)}`);
    for (const width of [1366, 390, 320]) {
      await page.setViewportSize({ width, height: 900 });
      await assertNoHorizontalOverflow(page, `independent JSON import ${width}px`);
      if (width === 1366) await form.screenshot({ path: ASTRO_POSITION_LADDER_DESKTOP_SCREENSHOT_PATH });
      if (width === 320) await form.screenshot({ path: ASTRO_POSITION_LADDER_MOBILE_SCREENSHOT_PATH });
    }
    await page.setViewportSize({ width: 1366, height: 900 });
    await importButton.click();
    const mutation = await waitForMutation(state, (item) => item.method === "POST" && item.url === "/api/v1/hedgings"
      && item.body.name === "SKHYNIX - SKHY", "Astro imported creation");
    assert.deepEqual(mutation.body.futures_ratio, { entry_ratio: "7.293558149589278", exit_ratio: "7.414018284719199",
      position_value_ratio: "2", regression_ratio: "10" });
    assert.equal(mutation.body.position_ladder, null, "FR Astro import should omit unsupported ratio ladders");
    assert.equal(mutation.body.long.pair, "SKHYNIXUSDT");
    assert.equal(mutation.body.short.pair, "SKHYUSDT");
    assert.equal(mutation.body.long.account, "mock-binance-account");
    assert.equal(String(mutation.body.long_leverage), "2");
    assert.equal(String(mutation.body.short_leverage), "2");
    assert.equal(mutation.body.execution_mode, "boost", "Astro boostMode should reach the create request");
    assert.equal(mutation.body.min_order_notional, "50", "Astro minNotional should reach the execution settings");
    assert.equal(mutation.body.max_order_notional, "100", "Astro maxNotional should reach the execution settings");
    assert.equal(mutation.body.max_position_notional, "500");
    assert.equal(mutation.body.enabled, false);
    assert.equal(mutation.body.full_to_disable_open, false, "Astro ratio import keeps full-position open enabled");
    assert.equal(mutation.body.card_options.rate_multiply, "1");
    assert(state.catalogRequests.some((request) => request.search === "SKHY" && request.cursor === "80"));
    assert.equal(state.mutations.length, writes + 1);
    await form.waitFor({ state: "hidden" });
    const astroCard = strategyCard(page, "SKHYNIX - SKHY", state);
    await assertVisible(astroCard, "Astro FR strategy card");
    assert.equal(await astroCard.locator(".strategy-card__status").textContent(), "已暂停", "Astro disabled strategy should show the paused card status");
    assert.doesNotMatch(await astroCard.locator(".strategy-card__venues").textContent(), /\b[AB]\b/, "card venues should omit A/B labels");
    for (const field of ["open-ratio", "close-ratio"]) {
      const value = astroCard.locator(`[data-field="${field}"]`);
      assert.match(await value.textContent(), /^-?\d+(?:\.\d{1,6})?%$/, `${field} should be a percent value with at most six decimals`);
      assert.doesNotMatch(await value.textContent(), /^\+/, `${field} should not show a plus sign`);
    }
    const astroCondition = strategyMetricRow(astroCard, "开清条件");
    const astroConditionText = await astroCondition.locator("dd").evaluate((dd) => {
      const clone = dd.cloneNode(true);
      clone.querySelector(".strategy-card__regression")?.remove();
      return clone.textContent?.replace(/\s+/g, "").trim();
    });
    assert.equal(astroConditionText, "31.30%/29.70%",
      "Astro card conditions should show percent-only 31.30% / 29.70%");
    const astroRegressionBadge = astroCard.locator(".strategy-card__regression");
    assert.equal(await astroRegressionBadge.textContent(), "10", "FR card should show the regression value in its R badge");
    assert.match(await astroRegressionBadge.getAttribute("data-hint"), /回归值（归零点）/, "FR card regression badge should explain the regression value");
    assert.doesNotMatch(await astroCard.textContent(), /7\.293558149589278|7\.414018284719199/, "FR card should not expose raw ratio thresholds");
    await page.setViewportSize({ width: 1366, height: 900 });
    await astroCard.screenshot({ path: "/tmp/arbitern-astro-card.png", fullPage: false });
    await page.setViewportSize({ width: 390, height: 844 });
    await astroCard.screenshot({ path: "/tmp/arbitern-astro-card-mobile.png", fullPage: false });
    await page.setViewportSize({ width: 1366, height: 900 });
    await openStrategyCard(page, astroCard);
    const astroDetail = page.locator(".strategy-detail");
    await assertVisible(astroDetail, "Astro FR strategy detail");
    const astroDetailText = await astroDetail.textContent();
    assert.match(astroDetailText, /31\.30%/);
    assert.match(astroDetailText, /29\.70%/);
    assert.match(astroDetailText, /回归值（归零点）/);
    assert.match(astroDetailText, /\b10\b/);
    assert.doesNotMatch(astroDetailText, /7\.293558149589278|7\.414018284719199/, "FR detail should not expose raw ratio thresholds");
    await astroDetail.getByRole("button", { name: "关闭", exact: true }).click();
    await astroCard.getByRole("button", { name: "编辑策略", exact: true }).click();
    const editor = page.locator(".config-form--editor");
    assert.equal(await editor.locator("input[type=hidden][name=entry_raw_ratio]").inputValue(), "7.293558149589278");
    assert.equal(await editor.locator("input[type=hidden][name=exit_raw_ratio]").inputValue(), "7.414018284719199");
    assert.equal(await editor.locator("input[name=full_to_disable_open]").count(), 0,
      "FR editor omits the ordinary full-position open control");
    await editor.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(state.mutations.length, writes + 1);
    const crossQuoteSample = { type: "FR", name: "ANTHROPIC-ANTH", buyEx: "binance", sellEx: "hl", status: false,
      openPosition: 0.0168, closePosition: 0.016801, maxTradeUSDT: 1000, minNotional: 20, maxNotional: 100,
      positionValueRatio: 0.5, leverage: 2, rateMultiply: "1", boostMode: false, slowMode: true };
    MARKETS.push(
      { ...market("binance", "usdm_futures", "ANTHROPICUSDT", "ANTHROPIC / USDT U 本位合约"), base_asset: "ANTHROPIC", quote_asset: "USDT" },
      { ...market("hyperliquid", "futures", "io:ANTH", "io:ANTH 永续"), base_asset: "ANTH", quote_asset: "USDC" },
    );
    ACCOUNTS.push({
      ...ACCOUNTS[0],
      id: "account-hyperliquid-mock",
      venue: "hyperliquid",
      enabled_markets: ["futures"],
      available_markets: ["futures"],
      exchange_account_id: "mock-hyperliquid-account",
      alias: "Mock Hyperliquid",
      runtime: { ...ACCOUNTS[0].runtime, markets: [{ ...ACCOUNTS[0].runtime.markets[0], market_type: "futures" }] },
    });
    const crossQuoteWrites = state.mutations.length;
    await page.getByRole("button", { name: "导入策略", exact: true }).click();
    const crossQuoteForm = page.locator(".config-form--creator");
    await crossQuoteForm.getByRole("textbox", { name: "Astro 配置", exact: true }).fill(JSON.stringify(crossQuoteSample));
    await crossQuoteForm.getByRole("button", { name: "导入并创建", exact: true }).click();
    const crossQuoteMutation = await waitForMutation(state, (item) => item.method === "POST"
      && item.url === "/api/v1/hedgings" && item.body.name === "ANTHROPIC - ANTH", "cross-quote Astro creation");
    assert.equal(crossQuoteMutation.body.entry_spread_bps, "0");
    assert.deepEqual(crossQuoteMutation.body.futures_ratio, {
      entry_ratio: "0.0168", exit_ratio: "0.016801", position_value_ratio: "0.5", regression_ratio: null,
    });
    assert.deepEqual(crossQuoteMutation.body.long, {
      market: "binance-futures", pair: "ANTHROPICUSDT", account: "mock-binance-account",
    });
    assert.deepEqual(crossQuoteMutation.body.short, {
      market: "hyperliquid-futures", pair: "io:ANTH", account: "mock-hyperliquid-account",
    });
    assert.equal(String(crossQuoteMutation.body.long_leverage), "2");
    assert.equal(String(crossQuoteMutation.body.short_leverage), "2");
    assert.equal(crossQuoteMutation.body.execution_mode, "slow", "Astro slowMode should reach the create request");
    assert.equal(crossQuoteMutation.body.min_order_notional, "20", "cross-quote Astro minNotional should reach the execution settings");
    assert.equal(crossQuoteMutation.body.max_order_notional, "100", "cross-quote Astro maxNotional should reach the execution settings");
    assert.equal(crossQuoteMutation.body.max_position_notional, "1000");
    assert.equal(crossQuoteMutation.body.enabled, false);
    assert.equal(crossQuoteMutation.body.full_to_disable_open, false, "cross-quote import keeps full-position open enabled");
    assert.equal(state.mutations.length, crossQuoteWrites + 1);
  } finally {
    MARKETS.splice(originalCount);
    ACCOUNTS.splice(originalAccountCount);
  }
}

async function assertCoinNameMappingWorkflow(page, state) {
  const originalMarketCount = MARKETS.length;
  const originalAccountCount = ACCOUNTS.length;
  const hyperliquidMarket = {
    ...market("hyperliquid", "futures", "xyz:SKHX", "SKHX 永续", "contract", "SKHX"),
    quote_asset: "USDC",
  };
  MARKETS.push(
    { ...market("binance", "usdm_futures", "SKHYNIXUSDT", "SKHYNIX / USDT U 本位合约", "contract", "SKHYNIX"), quote_asset: "USDT" },
    hyperliquidMarket,
  );
  ACCOUNTS.push({
    ...ACCOUNTS[0],
    id: "account-hyperliquid-mapping-mock",
    venue: "hyperliquid",
    enabled_markets: ["futures"],
    available_markets: ["futures"],
    exchange_account_id: "mock-hyperliquid-mapping-account",
    alias: "Mock Hyperliquid Mapping",
    runtime: {
      ...ACCOUNTS[0].runtime,
      markets: [{ ...ACCOUNTS[0].runtime.markets[0], market_type: "futures" }],
    },
  });
  try {
    let activeTab = "交易";
    await switchMainTab(page, "交易所", activeTab);
    activeTab = "交易所";
    const exchangePanel = page.getByRole("tabpanel");
    await assertVisible(exchangePanel.getByText("币名映射", { exact: true }), "coin-name mapping section");
    const mappingGetsBeforeOpen = state.coinNameMappingRequests.length;
    const mappingSection = exchangePanel.locator(".coin-name-mappings");
    await mappingSection.scrollIntoViewIfNeeded();
    await mappingSection.getByRole("button", { name: "添加币名映射", exact: true }).click();
    const mappingUnified = page.getByRole("textbox", { name: "统一币名", exact: true });
    await assertVisible(mappingUnified, "coin-name mapping form");
    const mappingForm = mappingUnified.locator("xpath=ancestor::form[1]");
    await selectNativeOption(page, mappingForm, "映射交易所", "Hyperliquid");
    await selectNativeOption(page, mappingForm, "映射类型", "合约");
    const originalName = mappingForm.getByRole("combobox", { name: "映射原始名", exact: true });
    const catalogBeforeMapping = state.catalogRequests.length;
    await originalName.click();
    await originalName.fill("SKHX");
    await waitForCatalogRequest(state, (request) => request.search === "SKHX"
      && request.venue === "hyperliquid" && request.kind === "contract", "mapping native catalog search", catalogBeforeMapping);
    const nativeOption = page.locator(".ant-select-item-option:visible").filter({ hasText: "xyz:SKHX" }).last();
    await assertVisible(nativeOption, "native coin mapping option");
    await nativeOption.click();
    await mappingUnified.fill("SKHYNIX");
    const writesBeforeMapping = state.mutations.length;
    await mappingForm.getByRole("button", { name: "保存映射", exact: true }).click();
    const mappingCreate = await waitForMutation(state, (item) => item.method === "POST"
      && item.url === "/api/v1/coin-name-mappings", "coin-name mapping creation");
    assert.deepEqual(mappingCreate.body, {
      venue: "hyperliquid",
      kind: "contract",
      original_name: "xyz:SKHX",
      unified_name: "SKHYNIX",
    }, "mapping creation should preserve the native instrument and unified name");
    assert.equal(state.mutations.length, writesBeforeMapping + 1);
    const mappingRow = () => page.getByRole("tabpanel").locator(".coin-name-mappings__table tbody tr").filter({ hasText: "SKHYNIX" }).last();
    await assertVisible(mappingRow(), "saved coin-name mapping row");
    assert.match(await mappingRow().textContent(), /xyz:SKHX/);
    assert(mappingGetsBeforeOpen > 0, "exchange page should load mappings from the control API");

    // The mapping is server-backed state: remounting the exchange tab and a full
    // page refresh must keep the row available for a later strategy draft.
    await switchMainTab(page, "交易", activeTab);
    activeTab = "交易";
    await switchMainTab(page, "交易所", activeTab);
    activeTab = "交易所";
    await assertVisible(mappingRow(), "mapping after tab remount");
    const hashBeforeMappingReload = await page.evaluate(() => window.location.hash);
    await page.reload({ waitUntil: "domcontentloaded" });
    await dismissSetupOffer(page);
    await assertVisible(page.getByRole("button", { name: /控制服务已连接/ }), "connection after mapping reload");
    await assertVisible(page.getByRole("tabpanel").getByText("币名映射", { exact: true }), "mapping page after reload");
    assert.equal(await page.evaluate(() => window.location.hash), hashBeforeMappingReload, "mapping reload should preserve the exchange tab");
    await assertVisible(mappingRow(), "mapping after page refresh");

    // A cancelled mapping draft must not call POST, even after changing its fields.
    const writesBeforeCancel = state.mutations.length;
    await page.getByRole("tabpanel").getByRole("button", { name: "添加币名映射", exact: true }).click();
    const cancelledUnified = page.getByRole("textbox", { name: "统一币名", exact: true });
    const cancelledForm = cancelledUnified.locator("xpath=ancestor::form[1]");
    await cancelledUnified.fill("SHOULD-NOT-SAVE");
    await cancelledForm.getByRole("button", { name: "取消映射", exact: true }).click();
    await cancelledForm.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
    assert.equal(state.mutations.length, writesBeforeCancel, "cancelling a mapping draft must not write");
    assert.equal(state.coinNameMappings.length, 1, "cancelled mapping must not alter saved mappings");

    // The unified name is case-insensitive in the composer, while each side's
    // submitted leg remains the exact native catalog instrument.
    await switchMainTab(page, "交易", "交易所");
    activeTab = "交易";
    await page.getByRole("button", { name: "添加策略", exact: true }).click();
    const frForm = page.locator(".config-form--creator");
    await assertVisible(frForm, "mapped FR strategy draft");
    // The composer loads mappings alongside account diagnostics before its
    // venue-triggered catalog effects can translate a unified name.
    await page.waitForTimeout(250);
    await strategyTypeButton(frForm, "FR").click();
    const strategyCoin = frForm.getByRole("searchbox", { name: "策略币种", exact: true });
    const catalogBeforeStrategy = state.catalogRequests.length;
    await strategyCoin.fill("skhynix");
    await selectMarketOption(page, frForm, "A", "Binance · U 本位合约 · SKHYNIXUSDT");
    await waitForCatalogRequest(state, (request) => request.search === "SKHYNIX"
      && request.venue === "binance" && request.kind === "contract", "mapped Binance catalog search", catalogBeforeStrategy);
    await selectMarketOption(page, frForm, "B", "Hyperliquid · 永续合约 · xyz:SKHX");
    await waitForCatalogRequest(state, (request) => request.search === "xyz:SKHX"
      && request.venue === "hyperliquid" && request.kind === "contract", "mapped Hyperliquid native catalog search", catalogBeforeStrategy);
    assert.equal(await selectedMarket(frForm, "A").textContent(), "SKHYNIXUSDT");
    assert.equal(await selectedMarket(frForm, "B").textContent(), "xyz:SKHX");
    await assertNoCustomStrategyName(frForm);
    await frForm.locator("input[name=max_position_notional]").fill("100");
    const strategyWritesBeforeCreate = state.mutations.length;
    await frForm.getByRole("button", { name: "创建策略", exact: true }).click();
    const strategyCreate = await waitForMutation(state, (item) => item.method === "POST"
      && item.url === "/api/v1/hedgings" && item.body.name === "SKHYNIX - SKHX", "mapped FR strategy creation");
    assert.equal(strategyCreate.body.long.pair, "SKHYNIXUSDT", "mapped Binance leg should submit its native symbol");
    assert.equal(strategyCreate.body.short.pair, "xyz:SKHX", "mapped Hyperliquid leg should submit its native symbol");
    assert.equal(strategyCreate.body.long.account, "mock-binance-account");
    assert.equal(strategyCreate.body.short.account, "mock-hyperliquid-mapping-account");
    assert.equal(state.mutations.length, strategyWritesBeforeCreate + 1);
    const savedStrategy = state.hedgings.find((record) => record.name === "SKHYNIX - SKHX");
    assert(savedStrategy, "mapped FR strategy should be present in mock state");
    const savedStrategySnapshot = JSON.stringify(savedStrategy);
    await assertVisible(strategyCard(page, "SKHYNIX - SKHX", state), "saved mapped FR strategy card");
    await page.getByRole("tabpanel").getByRole("button", { name: "添加策略", exact: true }).click().catch(() => undefined);
    const strayDraft = page.locator(".config-form--creator");
    if (await strayDraft.count() && await strayDraft.isVisible()) {
      await strayDraft.getByRole("button", { name: "取消", exact: true }).click();
      await strayDraft.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
      assert.equal(state.mutations.length, strategyWritesBeforeCreate + 1, "cancelling a strategy draft must not write");
    }

    await switchMainTab(page, "交易所", activeTab);
    activeTab = "交易所";
    const savedMappingRow = mappingRow();
    await assertVisible(savedMappingRow, "mapping before deletion");
    const deleteButton = savedMappingRow.getByRole("button", { name: "删除币名映射 SKHYNIX", exact: true });
    await assertVisible(deleteButton, "coin-name mapping delete action");
    page.once("dialog", async (dialog) => {
      assert.equal(dialog.type(), "confirm", "mapping deletion should ask for confirmation");
      await dialog.accept();
    });
    await deleteButton.click();
    await waitForMutation(state, (item) => item.method === "DELETE"
      && item.url === "/api/v1/coin-name-mappings/coin-name-mapping-1", "coin-name mapping deletion");
    assert.equal(state.coinNameMappings.length, 0, "deleting the mapping should remove only that mapping");
    assert.equal(JSON.stringify(state.hedgings.find((record) => record.name === "SKHYNIX - SKHX")), savedStrategySnapshot,
      "deleting a mapping must not modify the saved strategy");
    await assertVisible(page.getByRole("tabpanel").getByText("币名映射", { exact: true }), "exchange page after mapping deletion");
    assert.equal(await mappingRow().count(), 0, "deleted mapping row should disappear");
    await switchMainTab(page, "交易", activeTab);
    await assertVisible(strategyCard(page, "SKHYNIX - SKHX", state), "saved strategy after mapping deletion");
  } finally {
    MARKETS.splice(originalMarketCount);
    ACCOUNTS.splice(originalAccountCount);
  }
}

async function assertSignedSpreadWorkflow(page, state) {
  const before = state.mutations.length;
  const leverageReads = state.leverageRequests.length;
  const previewReads = state.previewGetCount;
  await page.getByRole("button", { name: "添加策略", exact: true }).click();
  const form = page.locator(".config-form--creator");
  await strategyTypeButton(form, "FF").click();
  await form.getByRole("searchbox", { name: "策略币种", exact: true }).fill("ETH");
  await selectMarketOption(page, form, "A", "Binance · U 本位合约 · ETHUSDT");
  await selectMarketOption(page, form, "B", "OKX · 永续合约 · ETH-USDT-SWAP");
  await waitForLeverageGets(state, leverageReads + 2, "signed spread leverage reads");
  await waitForPreviewGets(state, previewReads + 1, "signed spread amount preview");
  await assertNoCustomStrategyName(form);
  await form.locator("input[name=max_position_notional]").fill("200");
  // New ordinary drafts enable both ladders by default; this workflow targets
  // the legacy single-threshold controls, so explicitly disable both sides.
  for (const name of ["启用开仓仓位阶梯", "启用清仓仓位阶梯"]) {
    const checkbox = form.getByRole("checkbox", { name, exact: true });
    if (await checkbox.isChecked()) await checkbox.click();
  }
  const entry = form.getByRole("spinbutton", { name: "开仓价差（%）", exact: true });
  const exit = form.getByRole("spinbutton", { name: "平仓价差（%）", exact: true });
  await entry.fill("0");
  await exit.fill("-0.5");
  await form.getByRole("button", { name: "减少开仓差价", exact: true }).click();
  assert.equal(await entry.inputValue(), "-0.01", "entry decrement crosses zero");
  assert.equal(await entry.evaluate((element) => element.checkValidity()), true);
  await form.getByRole("button", { name: "增加开仓差价", exact: true }).click();
  assert.equal(await entry.inputValue(), "0", "zero entry remains valid");
  const units = form.locator('[role="radiogroup"][aria-label="价差输入单位"]');
  await units.locator("label").filter({ hasText: "bps" }).click();
  const entryBps = form.getByRole("spinbutton", { name: "开仓价差（bps）", exact: true });
  const exitBps = form.getByRole("spinbutton", { name: "平仓价差（bps）", exact: true });
  await entryBps.fill("-3300");
  await exitBps.fill("-3350");
  await units.locator("label").filter({ hasText: "百分比 (%)" }).click();
  assert.equal(await entry.inputValue(), "-33");
  assert.equal(await exit.inputValue(), "-33.5");
  await form.getByRole("button", { name: "创建策略", exact: true }).click();
  const create = await waitForMutation(state, (item) => item.method === "POST"
    && item.url === "/api/v1/hedgings" && item.body.name === "ETH" && state.mutations.indexOf(item) >= before, "negative spread create");
  assert.equal(create.body.entry_spread_bps, "-3300");
  assert.equal(create.body.exit_spread_bps, "-3350");
  const card = strategyCard(page, state.hedgings.at(-1).hedging.id, state);
  await assertVisible(card, "negative spread card");
  await card.getByRole("button", { name: "编辑策略", exact: true }).click();
  const editor = page.locator(".config-form--editor");
  const editedEntry = editor.getByRole("spinbutton", { name: "开仓价差（%）", exact: true });
  const editedExit = editor.getByRole("spinbutton", { name: "平仓价差（%）", exact: true });
  assert.equal(await editedEntry.inputValue(), "-33");
  assert.equal(await editedExit.inputValue(), "-33.5");
  await editedExit.fill("-32");
  await editor.getByRole("button", { name: "保存修改", exact: true }).click();
  await assertVisible(editor.getByText("平仓价差必须小于开仓价差。", { exact: true }), "invalid threshold ordering");
  assert.equal(state.mutations.length, before + 1, "invalid threshold ordering makes no write");
  await editedEntry.fill("0");
  await editedExit.fill("-0.5");
  await editor.getByRole("button", { name: "保存修改", exact: true }).click();
  const update = await waitForMutation(state, (item) => item.method === "PUT"
    && item.body.name === "ETH" && state.mutations.indexOf(item) >= before + 1, "zero entry update");
  assert.deepEqual(update.body.params, ["200", "0", "-50"]);
  await card.getByRole("button", { name: "编辑策略", exact: true }).click();
  assert.equal(await editedEntry.inputValue(), "0");
  assert.equal(await editedExit.inputValue(), "-0.5");
  await editor.getByRole("button", { name: "取消", exact: true }).click();
  assert.equal(state.mutations.length, before + 2, "one create and one valid edit only");
}

async function assertCopyStrategyWorkflow(page, state) {
  const before = state.mutations.length;
  const requests = [false, true].map((ratio) => ({
    name: ratio ? "Copy FR source" : "Copy spread source", enabled: true,
    long: { market: "binance-futures", pair: "ETHUSDT", account: "mock-binance-account" },
    short: { market: "okx-futures", pair: "ETH-USDT-SWAP", account: "mock-okx-account" },
    entry_spread_bps: ratio ? "0" : "125.125", exit_spread_bps: ratio ? "0" : "75.25",
    max_position_notional: "250.125", min_order_notional: "12", max_order_notional: "30",
    execution_mode: ratio ? "slow" : "boost",
    slippage_ticks: 7, long_leverage: 3, short_leverage: 7,
    position_ladder: {
      open: [{ threshold: ratio ? "0.951234567890123456" : "150.125", target_notional: "250.125" }],
      close: [{ threshold: ratio ? "1.051234567890123456" : "50.125", target_notional: "0" }],
    },
    ...(ratio ? { futures_ratio: { entry_ratio: "0.951234567890123456", exit_ratio: "1.051234567890123456",
      position_value_ratio: "2.5", regression_ratio: "1.001234567890123456" } } : {}),
  }));
  const sources = requests.map((request, index) => {
    const source = hedgingFromRequest(request, `copy-source-${index}`);
    // Match the API's decimal strings, including precision beyond JS Number.
    source.execution.max_position_notional = request.max_position_notional;
    source.hedging.params = request.futures_ratio
      ? [request.max_position_notional, ...Object.values(request.futures_ratio)]
      : [request.max_position_notional, request.entry_spread_bps, request.exit_spread_bps];
    source.execution.full_to_disable_open = false;
    source.hedging.quantity = "12";
    source.hedging.scale = "2.5";
    return source;
  });
  const originals = structuredClone(sources);
  state.hedgings.unshift(...sources);
  broadcast(state);
  await page.getByRole("tab", { name: "交易", exact: true }).click();
  await page.clock.fastForward(1_100);
  for (const [index, source] of sources.entries()) {
    const card = strategyCard(page, source.name, state);
    await assertVisible(card, "copy source card");
    await card.getByRole("button", { name: "复制策略", exact: true }).click();
    let form = page.locator(".config-form--creator");
    await assertVisible(form, "copy draft");
    await assertNoCustomStrategyName(form);
    const fullToDisableOpen = form.locator("input[name=full_to_disable_open]");
    if (requests[index].futures_ratio) {
      assert.equal(await fullToDisableOpen.count(), 0,
        "FR copies should omit the ordinary full-position open control");
    } else {
      assert.equal(await fullToDisableOpen.isChecked(), false,
        "ordinary copies keep full-position open enabled by default");
    }
    assert.equal(await form.getByRole("switch", { name: "策略启用", exact: true }).getAttribute("aria-checked"), "false");
    assert.equal(state.mutations.length, before + index, "opening a copy must not write");
    await form.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(state.mutations.length, before + index, "cancelling a copy must not write");
    await card.getByRole("button", { name: "复制策略", exact: true }).click();
    form = page.locator(".config-form--creator");
    const name = "ETH";
    await assertNoCustomStrategyName(form);
    await page.waitForFunction(() => {
      const button = [...document.querySelectorAll(".config-form--creator button")].find((item) => item.textContent === "创建策略");
      return button && !button.disabled;
    });
    for (const width of [1366, 320]) {
      await page.setViewportSize({ width, height: 900 });
      await assertNoHorizontalOverflow(page, `${width}px copy form`);
    }
    await page.setViewportSize({ width: 1440, height: 900 });
    await form.getByRole("button", { name: "创建策略", exact: true }).click();
    const write = await waitForMutation(state, (item) => item.method === "POST"
      && item.url === "/api/v1/hedgings" && item.body.name === name && state.mutations.indexOf(item) >= before + index, "independent strategy copy");
    assert.equal(write.body.name, name, "copy derives its name from the actual pair");
    assert.equal(write.body.enabled, false, "copy starts disabled");
    assert.equal(write.body.full_to_disable_open, false, "copy keeps full-position open enabled");
    assert.equal(Object.hasOwn(write.body, "single_round"), false, "copy does not submit the removed single-round control");
    for (const field of ["long", "short", "entry_spread_bps", "exit_spread_bps", "max_position_notional",
      "min_order_notional", "max_order_notional", "execution_mode", "slippage_ticks"]) {
      assert.deepEqual(write.body[field], requests[index][field], `copy preserves ${field}`);
    }
    if (requests[index].futures_ratio) {
      assert.deepEqual(write.body.futures_ratio, requests[index].futures_ratio, "copy preserves futures ratio");
      assert.deepEqual(write.body.position_ladder, requests[index].position_ladder, "FR copies preserve every ladder threshold and amount exactly");
    }
    await assertVisible(strategyCard(page, state.hedgings.at(-1).hedging.id, state), "new copy card");
    const copy = state.hedgings.find((item) => item.name === name);
    assert.notEqual(copy.hedging.id, source.hedging.id);
    assert.equal(copy.hedging.quantity, 0);
    assert.equal(copy.hedging.scale, 1);
    assert.equal(copy.hedging.status, "disabled");
    assert.deepEqual(state.hedgings.find((item) => item.hedging.id === source.hedging.id), originals[index], "original strategy unchanged");
  }
  assert.equal(state.mutations.length, before + 2, "one POST per saved copy, no source updates");
}

async function assertFrLadderCreateWorkflow(page, state) {
  const writes = state.mutations.length;
  await page.getByRole("button", { name: "添加策略", exact: true }).click();
  const form = page.locator(".config-form--creator");
  await strategyTypeButton(form, "FR").click();
  assert.equal(await form.locator('input[name="regression_value"]').inputValue(), "1");
  await form.getByRole("searchbox", { name: "策略币种", exact: true }).fill("ETH");
  await selectMarketOption(page, form, "A", "Binance · U 本位合约 · ETHUSDT");
  await selectMarketOption(page, form, "B", "OKX · 永续合约 · ETH-USDT-SWAP");
  await assertNoCustomStrategyName(form);
  await form.locator('input[name="max_position_notional"]').fill("100");
  for (const [side, values] of [["开仓", ["1", "2"]], ["清仓", ["0", "-1"]]]) {
    assert.equal(await form.getByRole("checkbox", { name: `启用${side}仓位阶梯`, exact: true }).isChecked(), true);
    for (const [index, value] of values.entries()) {
      await form.getByRole("spinbutton", { name: `${side}第${index + 1}行阈值（%）`, exact: true }).fill(value);
    }
  }
  const expected = JSON.parse(await form.locator('input[name="position_ladder"]').inputValue());
  assert.deepEqual(expected.open.map(row => row.target_notional), ["50", "100"]);
  assert.deepEqual(expected.close.map(row => row.target_notional), ["50", "0"]);
  for (const [side, values] of [["open", [1, 2]], ["close", [0, -1]]]) {
    for (const [index, percent] of values.entries()) {
      assert(Math.abs(Number(expected[side][index].threshold) - (200 - percent) / (200 + percent)) < 1e-14);
    }
  }
  for (const width of [1366, 390]) {
    await page.setViewportSize({ width, height: 1000 });
    await assertNoHorizontalOverflow(page, `${width}px FR ladder`);
    await form.getByRole("searchbox", { name: "策略币种", exact: true }).scrollIntoViewIfNeeded();
    await page.screenshot({ path: `/tmp/arbitern-fr-ladder-${width}.png` });
  }
  await page.setViewportSize({ width: 1440, height: 900 });
  await form.getByRole("button", { name: "创建策略", exact: true }).click();
  const created = await waitForMutation(state, item => item.method === "POST" && item.url === "/api/v1/hedgings"
    && item.body.name === "ETH" && state.mutations.indexOf(item) >= writes, "FR ladder create");
  assert.deepEqual(created.body.position_ladder, expected, "FR creation preserves both tiers and converted raw ratios");
  assert.equal(created.body.futures_ratio.regression_ratio, "1");
  await form.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
}

async function assertFuturesRatioWorkflow(page, state) {
  await assertFrLadderCreateWorkflow(page, state);
  // FR is an independent two-contract strategy. Keep this workflow fully
  // isolated: only the mocked catalog, leverage, pair-minimum, and write
  // endpoints are exercised, and no real account or exchange is involved.
  const frPreviewBefore = state.previewGetCount;
  const frLeverageBefore = state.leverageRequests.length;
  const frWritesBefore = state.mutations.length;

  const legacyRecord = hedgingFromRequest({
    name: "Legacy FR ratio",
    enabled: false,
    long: { market: "binance-futures", pair: "ETHUSDT", account: "mock-binance-account" },
    short: { market: "okx-futures", pair: "ETH-USDT-SWAP", account: "mock-okx-account" },
    max_position_notional: "100", min_order_notional: "12", max_order_notional: "30",
    entry_spread_bps: "0", exit_spread_bps: "0", execution_mode: "standard", slippage_ticks: 5,
    futures_ratio: { entry_ratio: "1", exit_ratio: "2", position_value_ratio: "11", regression_ratio: null },
  }, "legacy-fr-ratio");
  state.hedgings.unshift(legacyRecord);
  broadcast(state);
  const legacyCard = strategyCard(page, "Legacy FR ratio", state);
  await assertVisible(legacyCard, "legacy out-of-range FR card");
  assert.equal(await legacyCard.locator(".strategy-card__status").textContent(), "已暂停", "legacy out-of-range FR must not run");
  assert.equal(await legacyCard.getByRole("status").filter({ hasText: "不在当前支持的 0.1 到 10 范围内" }).count(), 0,
    "legacy out-of-range FR should not be blocked by a UI migration notice");
  await openStrategyCard(page, legacyCard);
  const legacyDetail = page.locator(".strategy-detail");
  await assertVisible(legacyDetail, "legacy FR detail");
  assert.equal(await legacyDetail.getByRole("status").filter({ hasText: "不在当前支持的 0.1 到 10 范围内" }).count(), 0,
    "legacy FR detail should not be blocked by a UI migration notice");
  await legacyDetail.getByRole("button", { name: "编辑", exact: true }).click();
  const legacyEditor = page.locator(".config-form--editor");
  await assertVisible(legacyEditor, "legacy FR editor");
  assert.equal(await legacyEditor.locator("input[type=hidden][name=position_value_ratio]").inputValue(), "1",
    "legacy out-of-range FR editor should fall back to the default ratio");
  assert.equal(await legacyEditor.locator("input[name=position_value_ratio]:visible").count(), 0,
    "FR position value ratio should stay hidden in the editor");
  await legacyEditor.getByRole("button", { name: "取消", exact: true }).click();
  await legacyEditor.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
  await legacyDetail.getByRole("button", { name: "关闭", exact: true }).click();
  assert.equal(state.mutations.length, frWritesBefore, "inspecting legacy FR must not write");
  state.hedgings = state.hedgings.filter((record) => record.hedging.id !== legacyRecord.hedging.id);
  broadcast(state);

  // Existing legal non-one value ratios must survive an edit even though the
  // FR form no longer exposes the control.
  const preservedRecord = hedgingFromRequest({
    name: "Saved FR ratio", enabled: false,
    position_ladder: { open: [{ threshold: "0.0168", target_notional: "100" }], close: [{ threshold: "0.016801", target_notional: "0" }] },
    long: { market: "binance-futures", pair: "ETHUSDT", account: "mock-binance-account" },
    short: { market: "okx-futures", pair: "ETH-USDT-SWAP", account: "mock-okx-account" },
    max_position_notional: "100", min_order_notional: "12", max_order_notional: "30",
    entry_spread_bps: "0", exit_spread_bps: "0", execution_mode: "standard", slippage_ticks: 5,
    futures_ratio: { entry_ratio: "0.0168", exit_ratio: "0.016801", position_value_ratio: "2.5", regression_ratio: null },
  }, "saved-fr-ratio");
  preservedRecord.execution.card_options = { ...preservedRecord.execution.card_options, rate_multiply: "1000" };
  preservedRecord.hedging.positionLadder = {
    open: [{ threshold: "0.8058690744920993", target_notional: "100" }],
    close: [{ threshold: "0.7969451931716083", target_notional: "0" }],
  };
  state.hedgings.unshift(preservedRecord);
  broadcast(state);
  const preservedCard = strategyCard(page, "Saved FR ratio", state);
  await assertVisible(preservedCard, "saved legal non-one FR card");
  const preservedLeverageBefore = state.leverageRequests.length;
  await preservedCard.getByRole("button", { name: "编辑策略", exact: true }).click();
  const preservedEditor = page.locator(".config-form--editor");
  await assertVisible(preservedEditor, "saved non-one FR editor");
  await waitForLeverageGets(state, preservedLeverageBefore + 2, "saved non-one FR leverage reads");
  assert.equal(await preservedEditor.locator("input[type=hidden][name=position_value_ratio]").inputValue(), "2.5",
    "FR editor should preserve an existing non-one position value ratio");
  assert.equal(await preservedEditor.locator("input[name=position_value_ratio]:visible").count(), 0,
    "existing FR position value ratio should remain hidden");
  const savedLadder = JSON.stringify(preservedRecord.hedging.positionLadder);
  const ladderJson = preservedEditor.locator('input[name="position_ladder"]');
  const rawClose = preservedEditor.getByRole("spinbutton", { name: "清仓第1行阈值（比值）", exact: true });
  assert.equal(await rawClose.inputValue(), "0.7969451931716083");
  assert.match(await preservedEditor.locator('[data-side="open"] .position-ladder-fields__direction').textContent(), /比值 ↓ 递减/);
  assert.match(await preservedEditor.locator('[data-side="close"] .position-ladder-fields__direction').textContent(), /比值 ↑ 递增/);
  await rawClose.fill("0");
  assert.equal(await rawClose.evaluate(el => el.checkValidity()), false);
  await rawClose.fill("22.6");
  assert.equal(JSON.parse(await ladderJson.inputValue()).close[0].threshold, "22.6");
  await rawClose.fill("796.9451931716083");
  assert.equal(await rawClose.evaluate(el => el.checkValidity()), true, "raw ratios above 200 are valid");
  await rawClose.fill("0.7969451931716083");
  assert.equal(await ladderJson.inputValue(), savedLadder);
  await assertNoDisplayMultiplier(preservedEditor);
  const regressionField = preservedEditor.locator('input[name="regression_value"]');
  await regressionField.fill("1");
  const percentClose = preservedEditor.getByRole("spinbutton", { name: "清仓第1行阈值（%）", exact: true });
  assert.equal(await percentClose.inputValue(), "22.6");
  assert.equal(await ladderJson.inputValue(), savedLadder, "unit changes preserve canonical thresholds exactly");
  await percentClose.fill("200");
  assert.equal(await percentClose.evaluate(el => el.checkValidity()), false);
  await percentClose.fill("22.6");
  await regressionField.fill("");
  await rawClose.fill("0.7969451931716083");
  assert.equal(await rawClose.evaluate(el => el.checkValidity()), true, "switching mode clears stale percent validity");
  assert.equal(await ladderJson.inputValue(), savedLadder);
  await page.waitForFunction(() => {
    const button = [...document.querySelectorAll(".config-form--editor button")].find((item) => item.textContent?.trim() === "保存修改");
    return button && !button.disabled;
  });
  await preservedEditor.getByRole("button", { name: "保存修改", exact: true }).click();
  const preservedUpdate = await waitForMutation(state, (item) => item.method === "PUT"
    && item.url === "/api/v1/hedgings/" + preservedRecord.hedging.id
    && item.body.name === "ETH", "saved non-one FR update");
  assert.equal(String(preservedUpdate.body.params[1]), "0.0168", "FR edit should preserve the saved entry ratio");
  assert.equal(String(preservedUpdate.body.params[2]), "0.016801", "FR edit should preserve the saved exit ratio");
  assert.equal(String(preservedUpdate.body.params[3]), "2.5", "FR edit should preserve the saved non-one position value ratio");
  assert.equal(preservedUpdate.body.card_options.rate_multiply, "1");
  assert.deepEqual(preservedUpdate.body.position_ladder, preservedRecord.hedging.positionLadder, "FR editing must preserve the saved ladder");
  await preservedEditor.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
  const preservedDetail = page.locator(".strategy-detail");
  if (await preservedDetail.count() && await preservedDetail.isVisible()) {
    await preservedDetail.getByRole("button", { name: "关闭", exact: true }).click();
  }
  state.hedgings = state.hedgings.filter((record) => record.hedging.id !== preservedRecord.hedging.id);
  broadcast(state);

  await page.getByRole("button", { name: "添加策略", exact: true }).click();
  const frForm = page.locator(".config-form--creator");
  await assertVisible(frForm, "futures-ratio strategy draft");
  await strategyTypeButton(frForm, "FR").click();
  await frForm.getByRole("searchbox", { name: "策略币种", exact: true }).fill("ETH");
  assert.equal(await frForm.locator("input[name=full_to_disable_open]").count(), 0,
    "FR drafts should omit the ordinary full-position open control");
  const frEntry = frForm.locator("input[type=hidden][name=entry_raw_ratio]");
  const frExit = frForm.locator("input[type=hidden][name=exit_raw_ratio]");
  const frPositionValueRatio = frForm.locator("input[type=hidden][name=position_value_ratio]");
  const frRegression = frForm.locator("input[name=regression_value]");
  const frRegressionCanonical = frForm.locator("input[type=hidden][name=regression_ratio]");
  const frMinOrder = frForm.locator("input[name=min_order_notional]");
  const frMaxOrder = frForm.locator("input[name=max_order_notional]");
  const frEntryRate = frForm.locator('input[id$="-entry"]');
  const frExitRate = frForm.locator('input[id$="-exit"]');
  assert.equal(await frEntry.inputValue(), "1", "FR should default to a raw entry ratio");
  assert.equal(await frExit.inputValue(), "2", "FR should default to a raw exit ratio");
  assert.equal(await frForm.locator("input[name=entry_raw_ratio]:visible").count(), 0, "FR entry raw ratio should stay hidden");
  assert.equal(await frForm.locator("input[name=exit_raw_ratio]:visible").count(), 0, "FR exit raw ratio should stay hidden");
  assert.equal(await frPositionValueRatio.inputValue(), "1", "FR should default to a hidden 1:1 position value ratio");
  assert.equal(await frForm.locator("input[name=position_value_ratio]:visible").count(), 0,
    "FR position value ratio should stay hidden");
  assert.equal(await frRegression.count(), 1, "FR should expose one optional regression value");
  assert.equal(await frRegressionCanonical.count(), 1, "FR should keep the canonical regression ratio hidden");
  assert.equal(await frRegression.inputValue(), "1", "FR defaults to percent with regression base 1");
  assert.equal(await frMinOrder.inputValue(), "12", "FR should default to a 12 notional minimum");
  assert.equal(await frMaxOrder.inputValue(), "100", "FR should default to a 100 notional maximum");
  assert.equal(await frForm.locator("input[name=entry_spread_bps]").count(), 0, "FR should not render spread bps fields");
  for (const side of ["开仓", "清仓"]) {
    const enabled = frForm.getByRole("checkbox", { name: `启用${side}仓位阶梯`, exact: true });
    assert.equal(await enabled.isChecked(), true, "new FR starts with enabled ladders");
    for (const row of [1, 2]) await assertVisible(frForm.getByRole("spinbutton", { name: `${side}第${row}行阈值（%）`, exact: true }), "FR percent ladder");
    await enabled.uncheck();
  }
  assert.equal(await frForm.locator("input[name=position_ladder]").count(), 1, "one ladder serialization source");
  assert.equal(await frForm.locator("input[name=position_ladder]").inputValue(), "null", "explicitly disabled ladders serialize null");
  await frRegression.fill(""); // Continue the existing legacy raw-ratio conversion regression.


  const modeGroup = frForm.getByRole("group", { name: "交易模式", exact: true });
  const slowMode = modeGroup.getByRole("checkbox", { name: "慢速模式（滑点低）", exact: true });
  const boostMode = modeGroup.getByRole("checkbox", { name: "抢单模式（滑点高）", exact: true });
  const executionMode = frForm.locator("input[type=hidden][name=execution_mode]");
  assert.equal(await slowMode.isChecked(), false, "FR slow mode should start unchecked");
  assert.equal(await boostMode.isChecked(), false, "FR boost mode should start unchecked");
  assert.equal(await executionMode.inputValue(), "standard", "FR mode should default to standard");

  await selectMarketOption(page, frForm, "A", "Binance · U 本位合约 · ETHUSDT");
  // Same underlying on two contract venues is a valid FR configuration.
  await selectMarketOption(page, frForm, "B", "OKX · 永续合约 · ETH-USDT-SWAP");
  await waitForLeverageGets(state, frLeverageBefore + 2, "FR contract leverage reads");
  await waitForPreviewGets(state, frPreviewBefore + 1, "initial FR pair minimum read");
  assert.equal(state.previewRequests.at(-1).futures_ratio, "1", "initial FR minimum read should carry the default value ratio");

  const ratioToD = (ratio) => 200 * (1 - Number(ratio)) / (1 + Number(ratio));
  const requestedEntryRatio = "0.0168";
  const requestedExitRatio = "0.016801";
  await frEntryRate.fill(requestedEntryRatio);
  await frExitRate.fill(requestedExitRatio);
  assert.equal(await frEntry.inputValue(), requestedEntryRatio, "FR no-R entry should preserve raw decimal precision");
  assert.equal(await frExit.inputValue(), requestedExitRatio, "FR no-R exit should preserve raw decimal precision");
  assert.equal(await frEntryRate.inputValue(), requestedEntryRatio, "FR no-R entry should display the raw ratio at 1×");
  assert.equal(await frExitRate.inputValue(), requestedExitRatio, "FR no-R exit should display the raw ratio at 1×");
  assert.equal(await frRegressionCanonical.inputValue(), "", "blank FR regression should serialize as empty canonical value");

  await assertNoDisplayMultiplier(frForm);

  await frRegression.fill("1");
  assert.equal(await frRegressionCanonical.inputValue(), "1", "FR regression value should populate the canonical hidden ratio");
  assert.equal(await frEntry.inputValue(), requestedEntryRatio, "filling R must not alter the entry raw ratio");
  assert.equal(await frExit.inputValue(), requestedExitRatio, "filling R must not alter the exit raw ratio");
  assert(Math.abs(Number(await frEntryRate.inputValue()) - ratioToD(requestedEntryRatio)) < 1e-6,
    "FR entry should display the regression percentage from the raw ratio");
  assert(Math.abs(Number(await frExitRate.inputValue()) - ratioToD(requestedExitRatio)) < 1e-6,
    "FR exit should display the regression percentage from the raw ratio");
  await frRegression.fill("");
  assert.equal(await frRegressionCanonical.inputValue(), "", "clearing R should clear the canonical ratio");
  assert.equal(await frEntry.inputValue(), requestedEntryRatio, "clearing R must preserve the entry raw ratio");
  assert.equal(await frExit.inputValue(), requestedExitRatio, "clearing R must preserve the exit raw ratio");
  assert.equal(await frEntryRate.inputValue(), requestedEntryRatio, "clearing R should return to raw entry display");
  assert.equal(await frExitRate.inputValue(), requestedExitRatio, "clearing R should return to raw exit display");

  await frRegression.pressSequentially("0.0168");
  assert.equal(await frRegression.inputValue(), "0.0168", "FR regression input should preserve a typed decimal draft");
  assert.equal(await frRegressionCanonical.inputValue(), "0.0168", "typed regression value should update the canonical ratio");
  assert.equal(await frEntry.inputValue(), requestedEntryRatio, "typing R must not alter the entry raw ratio");
  await frRegression.fill("");

  // Leave R blank before creation so the saved card proves the no-regression
  // ratio display path and the original decimal strings reach the API.
  assert.equal(await frEntryRate.inputValue(), requestedEntryRatio, "R clear should restore the exact entry value before creation");
  assert.equal(await frExitRate.inputValue(), requestedExitRatio, "R clear should restore the exact exit value before creation");

  await boostMode.check();
  assert.equal(await slowMode.isChecked(), false, "checking boost must leave slow mode unchecked");
  assert.equal(await executionMode.inputValue(), "boost", "boost checkbox should submit the hidden boost mode");
  await slowMode.check();
  assert.equal(await boostMode.isChecked(), false, "checking slow must leave boost mode unchecked");
  assert.equal(await executionMode.inputValue(), "slow", "slow checkbox should submit the hidden slow mode");
  await boostMode.check();
  assert.equal(await slowMode.isChecked(), false, "checking boost again must clear slow mode");
  assert.equal(await executionMode.inputValue(), "boost", "FR create should use the final boost mode");

  const writesBeforeInvalidOrderRange = state.mutations.length;
  await frForm.locator("input[name=max_position_notional]").fill("100");
  await frMinOrder.fill("101");
  await frForm.getByRole("button", { name: "创建策略", exact: true }).click();
  await assertVisible(frForm.getByRole("alert").filter({ hasText: "单笔最小金额必须大于" }), "FR rejects a minimum greater than the maximum");
  assert.equal(state.mutations.length, writesBeforeInvalidOrderRange, "invalid single-order range must not create FR");
  await frMinOrder.fill("12");

  await assertNoCustomStrategyName(frForm);
  await frForm.locator("input[name=max_position_notional]").fill("100");
  const frCreateStart = state.mutations.length;
  await frForm.getByRole("button", { name: "创建策略", exact: true }).click();
  const frCreate = await waitForMutation(state, (item) => item.method === "POST"
    && item.url === "/api/v1/hedgings" && item.body.name === "ETH" && state.mutations.indexOf(item) >= frCreateStart, "FR strategy creation");
  assert.equal(frCreate.body.full_to_disable_open, false, "FR full-position open setting remains disabled");
  assert.equal(frCreate.body.entry_spread_bps, "0", "FR creation should zero the legacy spread threshold");
  assert.equal(frCreate.body.min_order_notional, "12", "FR creation should submit the default single-order minimum");
  assert.equal(frCreate.body.max_order_notional, "100", "FR creation should submit the default single-order maximum");
  assert.deepEqual(frCreate.body.futures_ratio, {
    entry_ratio: requestedEntryRatio,
    exit_ratio: requestedExitRatio,
    position_value_ratio: "1",
    regression_ratio: null,
  }, "FR creation should preserve raw ratio precision, blank regression, and hidden value ratio");
  assert.equal(frCreate.body.position_ladder, null, "explicitly disabled FR ladders remain disabled");
  assert.equal(frCreate.body.execution_mode, "boost", "FR checkboxes should submit boost mode");
  assert.equal(frCreate.body.disable_open, false, "FR new draft should leave open enabled");
  assert.equal(frCreate.body.disable_close, false, "FR new draft should leave close enabled");
  assert.equal(state.mutations.length, frWritesBefore + 2, "preservation edit and FR creation should make two writes");
  const frRecord = state.hedgings.at(-1);
  const frCard = strategyCard(page, frRecord.hedging.id, state);
  await assertVisible(frCard, "created FR strategy card");
  assert.equal(await frCard.locator(".strategy-card__type-marker").getAttribute("data-type"), "FR");
  assert(frRecord?.latest_episode, "FR fixture should keep a historical latest episode");
  assert.equal(await frCard.locator("dt").filter({ hasText: "实开实清" }).count(), 1,
    "FR card should show actual open/close values while a leg has position");

  // No-R cards and details keep the native ratio values visible.
  const frCardCondition = strategyMetricRow(frCard, "开清条件").locator("dd");
  assert.match(await frCardCondition.textContent(), /0\.0168\s*\/\s*0\.016801/,
    "FR card without R should show raw ratio conditions");
  assert.doesNotMatch(await frCardCondition.textContent(), /%/, "FR card without R should not show percentages");
  assert.equal(await frCard.locator(".strategy-card__regression").count(), 0,
    "FR card without R should hide the regression value");

  // Open the card to verify the no-R detail values, then edit the saved settings.
  await openStrategyCard(page, frCard);
  const frDetail = page.locator(".strategy-detail");
  await assertVisible(frDetail, "FR strategy detail");
  const frDetailThresholds = frDetail.locator(".strategy-stats__group").first();
  const frDetailNoR = await frDetailThresholds.textContent();
  assert.match(frDetailNoR, /0\.0168/);
  assert.match(frDetailNoR, /0\.016801/);
  assert.doesNotMatch(frDetailNoR, /回归值（归零点）/);
  assert.doesNotMatch(frDetailNoR, /%/);
  const frPositions = { long: frRecord.long.position, short: frRecord.short.position };
  state.hedgings = state.hedgings.map((record) => record.hedging.id === frRecord.hedging.id
    ? {
      ...record,
      long: { ...record.long, position: { ...record.long.position, quantity: 0 } },
      short: { ...record.short, position: { ...record.short.position, quantity: 0 } },
    }
    : record);
  broadcast(state);
  await page.waitForFunction(() => {
    const detail = document.querySelector(".strategy-detail");
    return detail && ![...detail.querySelectorAll("dt")].some((dt) => dt.textContent?.trim() === "实开实清");
  });
  assert.equal(await frCard.locator("dt").filter({ hasText: "实开实清" }).count(), 0,
    "FR card should hide historical actual open/close values when both legs are flat");
  assert.equal(await frDetail.locator("dt").filter({ hasText: "实开实清" }).count(), 0,
    "FR detail should hide historical actual open/close values when both legs are flat");
  state.hedgings = state.hedgings.map((record) => record.hedging.id === frRecord.hedging.id
    ? { ...record, long: { ...record.long, position: frPositions.long }, short: { ...record.short, position: frPositions.short } }
    : record);
  broadcast(state);
  await page.waitForFunction(() => {
    const detail = document.querySelector(".strategy-detail");
    return Boolean(detail && [...detail.querySelectorAll("dt")].some((dt) => dt.textContent?.trim() === "实开实清"));
  });
  const frDetailBeforeR = await frDetailThresholds.textContent();
  assert.match(frDetailBeforeR, /0\.0168/);
  assert.doesNotMatch(frDetailBeforeR, /%/);
  assert.equal(await frDetail.locator("dt").filter({ hasText: "回归值（归零点）" }).count(), 0,
    "FR detail without R should omit the regression row");
  assert.match(frDetailBeforeR, /实开实清/);
  await frDetail.getByRole("button", { name: "编辑", exact: true }).click();
  let frEditor = page.locator(".config-form--editor");
  await assertVisible(frEditor, "FR strategy editor");
  assert.equal(await frEditor.locator("input[name=full_to_disable_open]").count(), 0,
    "FR editor should omit the ordinary full-position open control");
  assert.equal(await frEditor.locator("input[type=hidden][name=entry_raw_ratio]").inputValue(), requestedEntryRatio, "FR editor should refill the saved entry ratio");
  assert.equal(await frEditor.locator("input[type=hidden][name=exit_raw_ratio]").inputValue(), requestedExitRatio, "FR editor should refill the saved exit ratio");
  assert.equal(await frEditor.locator("input[name=entry_raw_ratio]:visible").count(), 0, "FR editor should keep entry raw ratio hidden");
  assert.equal(await frEditor.locator("input[name=exit_raw_ratio]:visible").count(), 0, "FR editor should keep exit raw ratio hidden");
  assert.equal(await frEditor.locator("input[type=hidden][name=regression_ratio]").inputValue(), "", "FR editor should refill a blank canonical regression ratio");
  assert.equal(await frEditor.locator("input[name=regression_value]").inputValue(), "", "FR editor should refill a blank regression value");
  assert.equal(await frEditor.locator("input[type=hidden][name=position_value_ratio]").inputValue(), "1", "FR editor should refill the hidden position value ratio");
  assert.equal(await frEditor.locator("input[name=position_value_ratio]:visible").count(), 0, "FR editor should keep the position value ratio hidden");
  assert.equal(await frEditor.locator("input[name=disable_open]").count(), 1);
  assert.equal(await frEditor.locator("input[name=disable_close]").count(), 1);
  assert.equal(await frEditor.locator("input[name=position_ladder]").inputValue(), "null", "FR editor preserves disabled ladders");
  assert.equal(await frEditor.locator("input[name=min_order_notional]").inputValue(), "12", "FR editor should refill the saved single-order minimum");
  assert.equal(await frEditor.locator("input[name=max_order_notional]").inputValue(), "100", "FR editor should refill the saved single-order maximum");
  assert.equal(await frDetail.locator(".opportunity-charts").count(), 0, "FR detail must hide the ordinary spread history chart");
  const editorEntryRate = frEditor.locator('input[id$="-entry"]');
  const editorExitRate = frEditor.locator('input[id$="-exit"]');
  const editorRegression = frEditor.locator("input[name=regression_value]");
  await editorRegression.fill("1");
  assert.equal(await frEditor.locator("input[type=hidden][name=entry_raw_ratio]").inputValue(), requestedEntryRatio,
    "filling R in the editor must preserve the entry raw ratio");
  assert.equal(await frEditor.locator("input[type=hidden][name=exit_raw_ratio]").inputValue(), requestedExitRatio,
    "filling R in the editor must preserve the exit raw ratio");
  assert(Math.abs(Number(await editorEntryRate.inputValue()) - ratioToD(requestedEntryRatio)) < 1e-6,
    "FR editor should switch the entry field to regression percent");
  assert(Math.abs(Number(await editorExitRate.inputValue()) - ratioToD(requestedExitRatio)) < 1e-6,
    "FR editor should switch the exit field to regression percent");
  assert.equal(await frEditor.locator("input[type=hidden][name=entry_raw_ratio]").inputValue(), requestedEntryRatio,
    "switching to R should keep the exact raw entry string");
  await frEditor.getByRole("button", { name: "保存修改", exact: true }).click();
  const frUpdate = await waitForMutation(state, (item) => item.method === "PUT"
    && item.url === `/api/v1/hedgings/${frRecord.hedging.id}`
    && item.body.name === "ETH", "FR precision-preserving edit");
  assert.equal(String(frUpdate.body.params[1]), requestedEntryRatio, "FR save should preserve entry raw precision");
  assert.equal(String(frUpdate.body.params[2]), requestedExitRatio, "FR save should preserve exit raw precision");
  assert.equal(String(frUpdate.body.params[3]), "1", "FR save should preserve the hidden position value ratio");
  assert.equal(String(frUpdate.body.params[4]), "1", "FR save should persist the regression canonical value");
  assert.equal(frUpdate.body.position_ladder, null, "FR edit preserves disabled ladders");
  assert.equal(frUpdate.body.execution_mode, "boost", "FR edit should preserve the saved mode when unchanged");
  await frEditor.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
  const frDetailWithR = await frDetailThresholds.textContent();
  assert.match(frDetailWithR, /%/, "FR detail with R should show percentages");
  assert.match(frDetailWithR, /回归值（归零点）/, "FR detail should label the regression value");
  assert.doesNotMatch(frDetailWithR, /0\.0168\s*\/\s*0\.016801/, "FR detail with R should hide raw thresholds");
  const frRegressionBadge = frCard.locator(".strategy-card__regression");
  assert.equal(await frRegressionBadge.count(), 1, "FR card with R should show its regression badge");
  assert.match(await frRegressionBadge.getAttribute("data-hint"), /回归值（归零点）/, "FR card should label the regression value");
  assert.match(await frCardCondition.textContent(), /%/, "FR card with R should show percentages");
  assert.doesNotMatch(await frCardCondition.textContent(), /0\.0168\s*\/\s*0\.016801/, "FR card with R should hide raw thresholds");
  await frDetail.getByRole("button", { name: "编辑", exact: true }).click();
  frEditor = page.locator(".config-form--editor");
  await assertVisible(frEditor, "FR editor after precision-preserving save");
  await strategyTypeButton(frEditor, "FF").click();
  assert.equal(await frEditor.locator("input[type=hidden][name=entry_raw_ratio]").count(), 0, "switching FR to FF should remove raw ratio fields");
  assert.equal(await frEditor.locator("input[name=entry_spread_bps]").count(), 1, "switching FR to FF should restore spread fields");
  await frEditor.getByRole("button", { name: "取消", exact: true }).click();
  await frEditor.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
  assert.equal(state.mutations.length, frWritesBefore + 3, "FR preservation edit, create, and save should make three writes");
  await frDetail.getByRole("button", { name: "关闭", exact: true }).click();
}

async function assertCardControlsWorkflow(page, state) {
  await switchMainTab(page, "交易");
  const card = strategyCard(page, "Offline risk", state);
  await assertVisible(card, "status control strategy card");
  const toggle = card.getByRole("switch", { name: "策略启用", exact: true });
  await assertVisible(toggle, "accessible strategy status switch");
  const record = state.hedgings.find((item) => item.hedging.id === "risk-fixture");
  assert(record, "status control fixture should be loaded");
  const savedConfig = JSON.stringify({
    quantity: record.hedging.quantity,
    params: record.hedging.params,
    strategy: record.hedging.strategy,
    long: record.hedging.long,
    short: record.hedging.short,
    positionLadder: record.hedging.positionLadder,
    maxPosition: record.execution.max_position_notional,
    minOrder: record.execution.min_order_notional,
    maxOrder: record.execution.max_order_notional,
  });
  const writeStart = state.mutations.length;
  const waitForStatus = (status) => card.locator(`.strategy-card__status[data-status="${status}"]`).waitFor({ state: "visible" });
  const waitForStatusWrite = (start, status) => waitForMutation(state, (item) =>
    state.mutations.indexOf(item) >= start && item.method === "PUT"
      && item.url === "/api/v1/hedgings/risk-fixture" && item.body.status === status,
  `strategy status PUT ${status}`);
  const statusText = async () => (await card.locator(".strategy-card__status").textContent() || "").trim();
  const assertSwitchColor = async (color, description) => {
    await toggle.hover();
    await page.waitForFunction(({ element, expected }) => getComputedStyle(element).backgroundColor === expected,
      { element: await toggle.elementHandle(), expected: color }, { timeout: DEFAULT_TIMEOUT })
      .catch((error) => assert.fail(`${description}: ${error.message}`));
  };

  assert.equal(await toggle.isChecked(), false, "disabled status should start unchecked");
  assert.equal(await statusText(), "已暂停", "disabled status label should remain visible");
  await assertSwitchColor("rgb(185, 53, 63)", "disabled switch should use the red hover state");

  state.nextStatusUpdateDelayMs = 350;
  await toggle.click();
  const enable = await waitForStatusWrite(writeStart, "running");
  assert.equal(enable.body.status, "running", "checking the switch should request running status");
  assert.equal(await toggle.isDisabled(), true, "status switch should be disabled while the PUT is pending");
  assert.equal(await toggle.isChecked(), false, "pending status changes should not optimistically check the switch");
  assert.equal(await statusText(), "已暂停", "pending status changes should keep the saved label");
  await waitForStatus("running");
  assert.equal(await toggle.isChecked(), true, "successful enable should check the switch");
  assert.equal(await statusText(), "已启用", "running status label should remain visible");
  await assertSwitchColor("rgb(22, 133, 73)", "enabled switch should use the green hover state");
  await card.screenshot({ path: CARD_CONTROLS_DESKTOP_SCREENSHOT_PATH, fullPage: false });

  const disableStart = state.mutations.length;
  await toggle.click();
  const disable = await waitForStatusWrite(disableStart, "disabled");
  assert.equal(disable.body.status, "disabled", "unchecking the switch should request disabled status");
  await waitForStatus("disabled");
  assert.equal(await toggle.isChecked(), false, "successful disable should uncheck the switch");
  assert.equal(await statusText(), "已暂停", "disabled status label should remain visible");
  await assertSwitchColor("rgb(185, 53, 63)", "disabled switch should return to the red hover state");

  updateMockHedging(state, "risk-fixture", { hedging: { status: "reduce-only" } });
  await waitForStatus("reduce-only");
  assert.equal(await toggle.isChecked(), true, "reduce-only should count as enabled");
  assert.equal(await statusText(), "只减仓", "reduce-only status label should remain visible");
  await assertSwitchColor("rgb(22, 133, 73)", "reduce-only switch should use the enabled green hover state");

  state.nextStatusUpdateDelayMs = 150;
  state.nextStatusUpdateFailure = "模拟状态更新失败";
  state.expectedStatusUpdateFailures += 1;
  const failedStart = state.mutations.length;
  await toggle.click();
  const failed = await waitForStatusWrite(failedStart, "disabled");
  assert.equal(failed.body.status, "disabled", "switching reduce-only off should request disabled status");
  assert.equal(await toggle.isDisabled(), true, "failed status switch should remain disabled while its request is pending");
  assert.equal(await toggle.isChecked(), true, "failed status request should not optimistically uncheck the switch");
  const alert = page.getByRole("alert").filter({ hasText: "模拟状态更新失败" });
  await assertVisible(alert, "persistent status update failure alert");
  assert.equal(await toggle.isChecked(), true, "failed status should retain the saved reduce-only state");
  assert.equal(await statusText(), "只减仓", "failed status should retain its saved label");
  await page.clock.fastForward(1_100);
  await assertVisible(alert, "status update failure alert after a card refresh");

  const retryStart = state.mutations.length;
  await toggle.click();
  await waitForStatusWrite(retryStart, "disabled");
  await waitForStatus("disabled");
  assert.equal(await toggle.isChecked(), false, "a later successful request should clear the failed status");
  assert.equal(await card.getByRole("alert").count(), 0, "a later status request should clear the prior error");

  const updated = state.hedgings.find((item) => item.hedging.id === "risk-fixture");
  assert.equal(JSON.stringify({
    quantity: updated.hedging.quantity,
    params: updated.hedging.params,
    strategy: updated.hedging.strategy,
    long: updated.hedging.long,
    short: updated.hedging.short,
    positionLadder: updated.hedging.positionLadder,
    maxPosition: updated.execution.max_position_notional,
    minOrder: updated.execution.min_order_notional,
    maxOrder: updated.execution.max_order_notional,
  }), savedConfig, "status changes should preserve strategy quantity, ladder, legs, and configuration");
  assert.deepEqual(state.mutations.slice(writeStart).map(({ method, url }) => [method, url]), [
    ["PUT", "/api/v1/hedgings/risk-fixture"],
    ["PUT", "/api/v1/hedgings/risk-fixture"],
    ["PUT", "/api/v1/hedgings/risk-fixture"],
    ["PUT", "/api/v1/hedgings/risk-fixture"],
  ], "the status switch must not submit close or order commands");
  assert.equal(state.expectedStatusUpdateFailures, 0, "the mocked status failure should be observed");

  const diagnostic = card.locator(".strategy-card__diagnostic, .strat-row__diagnostic");
  try {
    updateMockHedging(state, "risk-fixture", {
      hedging: { status: "running" },
      execution_diagnostic: { code: "opening-leg-below-minimum", message: "opening-leg-below-minimum" },
    });
    await card.locator('.strategy-card__status[data-status="running"]').waitFor({ state: "visible" });
    await assertVisible(diagnostic, "running card opening-leg-below-minimum diagnostic");
    assert.match(await diagnostic.textContent(), /opening-leg-below-minimum/);

    updateMockHedging(state, "risk-fixture", {
      hedging: { status: "disabled" },
      execution_diagnostic: { code: "single-leg-position", message: "single-leg-position" },
    });
    await card.locator('.strategy-card__status[data-status="disabled"]').waitFor({ state: "visible" });
    await assertVisible(diagnostic, "disabled card single-leg-position diagnostic");
    assert.match(await diagnostic.textContent(), /single-leg-position/);
  } finally {
    updateMockHedging(state, "risk-fixture", {
      hedging: { status: "disabled" },
      execution_diagnostic: null,
    });
  }

  const raw = strategyCard(page, "Mock raw ratio precision", state);
  const percent = strategyCard(page, "Mock percent ratio precision", state);
  const checkDisplayedNumber = async (cardLocator, field, wantsPercent, description) => {
    const value = (await cardLocator.locator(`[data-field="current-open-close"] [data-field="${field}"]`).textContent() || "").trim();
    const match = value.match(/^[+-]?[\d,]+(?:\.(\d+))?(%)?$/);
    assert(match, `${description} should be a numeric display, saw ${JSON.stringify(value)}`);
    assert((match[1]?.length || 0) <= 6, `${description} should show at most six decimal places, saw ${value}`);
    assert.equal(Boolean(match[2]), wantsPercent, `${description} should ${wantsPercent ? "include" : "omit"} the percent sign`);
  };
  await checkDisplayedNumber(raw, "open-ratio", false, "raw ratio current open");
  await checkDisplayedNumber(raw, "close-ratio", false, "raw ratio current close");
  await checkDisplayedNumber(percent, "open-ratio", true, "regression percentage current open");
  await checkDisplayedNumber(percent, "close-ratio", true, "regression percentage current close");
  const rawConditions = (await strategyMetricRow(raw, "开清条件").locator("dd").textContent() || "").replace(/\s+/g, " ");
  assert.match(rawConditions, /1\.0123456789/, "raw ratio open condition should retain its saved precision");
  assert.match(rawConditions, /1\.0345678912/, "raw ratio close condition should retain its saved precision");
  const percentConditions = (await strategyMetricRow(percent, "开清条件").locator("dd").textContent() || "");
  assert.match(percentConditions, /%/, "regression conditions should remain percentage values");

  for (const width of [1440, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await assertNoHorizontalOverflow(page, `${width}px status and precision cards`);
    await assertStrategyCardContentBounds(card.locator(".."), `${width}px status control card`);
    if (width === 390) await card.screenshot({ path: CARD_CONTROLS_MOBILE_SCREENSHOT_PATH, fullPage: false });
  }
  return [CARD_CONTROLS_DESKTOP_SCREENSHOT_PATH, CARD_CONTROLS_MOBILE_SCREENSHOT_PATH];
}

async function assertRiskCard(page, state, riskRecord) {
    const card = strategyCard(page, riskRecord.hedging.id, state);
    const cardText = () => card.textContent();
    const explanationButton = card.getByRole("button", { name: "卡片数据说明", exact: true });
    await explanationButton.click();
    const extra = page.locator(".strategy-card__extra:visible").last();
    await assertVisible(extra, `${riskRecord.name} extra risk metrics`);
    const extraText = () => extra.textContent();
    const riskMetric = (kind, value, status = "fresh") => ({ kind, value, status, currency: null, observed_at_ns: Date.now() * 1_000_000, source: "offline risk fixture" });
    riskRecord.long.risk = {
      positionState: "active",
      positionMetrics: [riskMetric("maintenance_margin_rate", "0.015"), riskMetric("adl_rank1_to5", "3"), riskMetric("liquidation_price", "1800")],
      accountMetrics: [riskMetric("account_equity_to_maintenance", "3.377")],
      liquidationDistance: riskMetric("liquidation_distance", "0.1"),
    };
    riskRecord.short.risk = {
      positionState: "active",
      positionMetrics: [riskMetric("maintenance_margin_rate", null, "stale"), riskMetric("adl_fraction", "0.7")],
      accountMetrics: [], liquidationDistance: null,
    };
    broadcast(state);
    const mmrRow = strategyMetricRow(card, "实时MMR");
    const adlRow = strategyMetricRow(card, "ADL");
    const liquidationPriceRow = strategyMetricRow(extra, "强平价格");
    const liquidationDistanceRow = strategyMetricRow(extra, "强平距离");
    const accountRatioRow = strategyMetricRow(extra, "账户风险率");
    const leverageRow = strategyMetricRow(extra, "杠杆");
    await card.getByText("1.50", { exact: true }).waitFor();
    assert.equal((await mmrRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "1.50 / --",
      "MMR should keep the numeric value and use -- for a stale leg");
    assert.match(await mmrRow.locator("dd > span").nth(1).getAttribute("data-hint"), /已过期/, "stale MMR reason should remain in its title");
    assert.equal((await adlRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "60% / 70%",
      "ADL rank and fraction should display as percentages");
    assert.equal((await liquidationPriceRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "1,800 / --",
      "missing liquidation price should use --");
    assert.match(await liquidationPriceRow.locator("dd > span").nth(1).getAttribute("data-hint"), /未提供|未返回/, "missing liquidation price reason should remain in its title");
    assert.equal((await liquidationDistanceRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "10.00 / --",
      "liquidation distance should keep the percentage value without a unit");
    assert.match(await liquidationDistanceRow.locator("dd > span").nth(0).getAttribute("data-hint"), /强平距离|标记价/, "liquidation distance basis should remain in its title");
    assert.equal((await accountRatioRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "337.70 / --",
      "account ratio should keep values above 100% without a unit");
    assert.match(await accountRatioRow.locator("dd > span").nth(1).getAttribute("data-hint"), /暂无比率/, "missing account ratio reason should remain in its title");
    assert.equal((await leverageRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(),
      `${riskRecord.execution.long_leverage} / ${riskRecord.execution.short_leverage}`,
      "leverage should remain as a numeric extra metric");
    assert.match(await leverageRow.locator("dd > span").nth(0).getAttribute("data-hint"),
      new RegExp(`${riskRecord.execution.long_leverage}×|杠杆|现货`), "leverage applicability should remain in its title");
    const activeShortRisk = riskRecord.short.risk;
    riskRecord.short.risk = { positionState: "flat", positionMetrics: [], accountMetrics: [], liquidationDistance: null };
    broadcast(state);
    await page.clock.fastForward(1_100);
    await page.waitForFunction(() => [...document.querySelectorAll(".strategy-card__risk dd > span")]
      .some((span) => span.textContent?.trim().replace(/^\/\s*/, "") === "--" && (span.getAttribute("data-hint") || "").includes("无持仓")));
    assert.equal((await mmrRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "1.50 / --",
      "confirmed flat MMR should use --");
    assert.match(await mmrRow.locator("dd > span").nth(1).getAttribute("data-hint"), /无持仓/, "flat MMR reason should remain in its title");
    assert.equal((await liquidationPriceRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "1,800 / --",
      "confirmed flat liquidation price should use --");
    assert.match(await liquidationPriceRow.locator("dd > span").nth(1).getAttribute("data-hint"), /无持仓/, "flat liquidation reason should remain in its title");
    assert.match(await extraText(), /337\.70 \/ --/, "flat leg must not hide account risk");
    riskRecord.short.risk = { ...riskRecord.short.risk, positionState: "unavailable" };
    broadcast(state);
    await page.clock.fastForward(1_100);
    await page.waitForFunction(() => [...document.querySelectorAll(".strategy-card__risk dd > span")]
      .some((span) => span.textContent?.trim().replace(/^\/\s*/, "") === "--" && (span.getAttribute("data-hint") || "").includes("未同步")));
    assert.equal((await mmrRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "1.50 / --",
      "unavailable MMR should use --");
    assert.match(await mmrRow.locator("dd > span").nth(1).getAttribute("data-hint"), /未同步/, "unavailable MMR reason should remain in its title");
    riskRecord.short.risk = activeShortRisk;
    broadcast(state);
    await page.clock.fastForward(1_100);
    await page.waitForFunction(() => [...document.querySelectorAll(".strategy-card__risk dd > span")]
      .some((span) => span.textContent?.trim().replace(/^\/\s*/, "") === "70%"));

    const originalLegs = { long: riskRecord.long, short: riskRecord.short };
    const originalStatus = riskRecord.hedging.status;
    const minuteReads = state.minuteRequests.length;
    const mutationsBefore = state.mutations.length;
    const held = (side, direction, quantity) => ({ ...side.position, direction, quantity, notional: quantity * 100, entryPrice: 100, valuationSource: "entry" });
    const flatRisk = { positionState: "flat", positionMetrics: [], accountMetrics: [], liquidationDistance: null };
    const heldRisk = { ...flatRisk, positionState: "active", positionMetrics: [riskMetric("maintenance_margin_rate", "0.015"), riskMetric("adl_fraction", "0.081"), riskMetric("liquidation_price", null)] };
    try {
      riskRecord.hedging.status = "running";
      riskRecord.long = { ...riskRecord.long, position: held(riskRecord.long, "buy", 0), observedPositions: [{ position: held(riskRecord.long, "sell", 3), risk: riskRecord.long.risk }] };
      riskRecord.short = { ...riskRecord.short, position: held(riskRecord.short, "sell", 0), risk: flatRisk, observedPositions: [
        { position: held(riskRecord.short, "sell", 0), risk: flatRisk },
        { position: held(riskRecord.short, "buy", 3), risk: heldRisk },
      ] };
      broadcast(state);
      await page.clock.fastForward(1_100);
      assert.equal(await card.locator(".strategy-position-notice").count(), 0,
        "other cards' account holdings must not create a direction warning");
      await card.locator('[data-field="long-quantity"] > span').filter({ hasText: /^0$/ }).waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT });
      await card.locator('[data-field="short-quantity"] > span').filter({ hasText: /^0$/ }).waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT });
      assert.equal(await card.locator('[data-field="long-quantity"] > span').textContent(), "0");
      assert.equal(await card.locator('[data-field="short-quantity"] > span').textContent(), "0");
      assert.equal((await accountRatioRow.locator("dd").textContent()).replace(/\s+/g, " ").trim(), "337.70 / --",
        "card allocation does not isolate account risk");
      await explanationButton.click();
      await page.locator(".ant-popover").filter({ has: page.locator(".strategy-card__extra") }).waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
      await card.screenshot({ path: "/tmp/arbitern-actual-position-card.png" });
      await openStrategyCard(page, card);
      const detail = page.locator(".strategy-detail:visible");
      assert.equal(await detail.locator(".strategy-position-notice").count(), 0);
      await detail.getByRole("button", { name: "关闭", exact: true }).click();

      riskRecord.hedging.status = "disabled";
      broadcast(state);
      await page.clock.fastForward(1_100);
      assert.equal(await card.locator('[data-field="short-quantity"] > span').textContent(), "0",
        "disabled cards keep their own allocation, not aggregate account holdings");
      await openStrategyCard(page, card);
      assert.equal(await detail.locator(".strategy-position-notice").count(), 0);
      await detail.getByRole("button", { name: "关闭", exact: true }).click();
      assert.equal(state.mutations.length, mutationsBefore, "viewing actual positions must never rewrite legs or submit orders");
    } finally {
      riskRecord.hedging.status = originalStatus;
      Object.assign(riskRecord, originalLegs);
      state.minuteRequests.splice(minuteReads);
      broadcast(state);
      await page.clock.fastForward(1_100);
    }
    await card.locator("span").filter({ hasText: "70%", exact: true }).first().waitFor();
}

async function run() {
  const { server, origin } = await startStaticServer();
    const state = makeMockState();
    const accountsOnly = process.argv.includes("--accounts-only");
    const riskOnly = process.argv.includes("--risk-only");
    const cardsOnly = process.argv.includes("--cards-only");
    const profitsOnly = process.argv.includes("--profits-only");
    const frOnly = process.argv.includes("--fr-only");
    const ladderOnly = process.argv.includes("--ladder-only");
    const copyOnly = process.argv.includes("--copy-only");
    const astroOnly = process.argv.includes("--astro-only");
    const mappingOnly = process.argv.includes("--mapping-only");
    const cardControlsOnly = process.argv.includes("--card-controls-only");
    const pairIdentityOnly = process.argv.includes("--pair-identity-only");
    if (riskOnly || cardsOnly || cardControlsOnly) {
      const record = hedgingFromRequest({
        name: "Offline risk", enabled: false,
        long: { market: "binance-futures", pair: "ETHUSDT", account: "account-binance-mock" },
        short: { market: "okx-futures", pair: "ETH-USDT-SWAP", account: "account-okx-mock" },
        entry_spread_bps: "100", exit_spread_bps: "80",
        max_position_notional: "200",
        long_leverage: "3", short_leverage: "7",
      }, "risk-fixture");
      if (cardControlsOnly) {
        record.hedging.quantity = 0.31415926;
        record.hedging.positionLadder = {
          open: [{ threshold: "0.123456789", target_notional: "60" }],
          close: [{ threshold: "0.0123456789", target_notional: "10" }],
        };
      }
      state.hedgings.push(record);
    }
    if (cardControlsOnly) {
      for (const [name, id, regressionRatio] of [
        ["Mock raw ratio precision", "raw-ratio-fixture", null],
        ["Mock percent ratio precision", "percent-ratio-fixture", "1"],
      ]) {
        state.hedgings.push(hedgingFromRequest({
          name, enabled: false,
          long: { market: "binance-futures", pair: "BTCUSDT", account: "account-binance-mock" },
          short: { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "account-okx-mock" },
          max_position_notional: "200",
          futures_ratio: {
            entry_ratio: "1.0123456789", exit_ratio: "1.0345678912",
            position_value_ratio: "1", regression_ratio: regressionRatio,
          },
        }, id));
      }
    }
    const expectedWebSocketHost = new URL(origin).host;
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
    await page.clock.install();
    page.setDefaultTimeout(DEFAULT_TIMEOUT);
    page.on("pageerror", (error) => pageErrors.push(String(error.stack || error)));
    page.on("response", (response) => {
      const responseUrl = new URL(response.url());
      const expectedMinimumFailure = responseUrl.pathname === "/api/v1/markets/minimum-pair-order-amount"
        && response.status() === 503;
      const expectedEpisodeFailure = responseUrl.pathname === "/api/v1/episodes"
        && response.status() === 503 && state.episodeListFailure;
      const expectedStatusFailure = responseUrl.pathname === "/api/v1/hedgings/risk-fixture"
        && response.status() === 503 && state.expectedStatusUpdateFailures > 0;
      if (expectedStatusFailure) state.expectedStatusUpdateFailures -= 1;
      if (response.status() >= 400 && !expectedMinimumFailure && !expectedEpisodeFailure && !expectedStatusFailure) {
        httpErrors.push(`${response.status()} ${response.url()}`);
      }
    });
    page.on("requestfailed", (request) => {
      const error = request.failure()?.errorText || "failed";
      // Changed/unmounted views cancel their obsolete read-only requests.
      if (error === "net::ERR_ABORTED" && request.method() === "GET"
        && new URL(request.url()).pathname.startsWith("/api/v1/")) return;
      failedRequests.push(`${request.method()} ${request.url()} · ${error}`);
    });
    await page.route("**/*", async (route) => {
      const requestUrl = new URL(route.request().url());
      if (requestUrl.origin !== origin) {
        externalRequests.push(route.request().url());
        await route.abort();
        return;
      }
      if (requestUrl.pathname.startsWith("/api/v1/")) {
        try {
          await handleApi(route, state);
        } catch (error) {
          await route.abort();
          throw error;
        }
        return;
      }
      await route.continue();
    });
    await context.routeWebSocket(() => true, async (websocket) => {
      const websocketUrl = new URL(websocket.url());
      if (websocketUrl.host !== expectedWebSocketHost || websocketUrl.pathname !== "/api/v1/stream") {
        unexpectedWebsockets.push(websocket.url());
        await websocket.close({ code: 1008, reason: "blocked by isolated UI workflow test" });
        return;
      }
      state.websocketRoutes.add(websocket);
      websocket.onClose(() => state.websocketRoutes.delete(websocket));
      websocket.send(snapshotEvent(state));
    });

    const completed = [];
    const cardLayouts = [];
    const compactEditorScrolls = [];
    await page.goto(`${origin}/`, { waitUntil: "domcontentloaded" });
    await assertVisible(page.getByText("增强账户安全", { exact: true }), "optional TOTP offer");
    await page.getByRole("button", { name: "稍后设置" }).click();
    completed.push("TOTP 初始引导可跳过");
    if (!profitsOnly && !accountsOnly) {
      await assertExecutionApiLatency(page, state);
      completed.push("延迟：只展示有真实样本的交易所和毫秒数，无样本隐藏，失败状态保留提示，5 秒本机快照刷新无写请求");
    }

    if (!cardsOnly && !riskOnly && !profitsOnly && !copyOnly && !ladderOnly && !frOnly
      && !cardControlsOnly && !pairIdentityOnly && !accountsOnly) {
      await assertStrategyEpisodes(page, state);
      completed.push("策略轮次入口、精确策略筛选、已结算净收益分解、成交方向、历史分页和未结算缺数展示通过，零写请求");
      await assertProfitDashboard(page, state);
      completed.push("利润专项：全量分页净收益统计、月度/累计切换、状态/日期筛选、跨页排序、手动/30 秒刷新、失败不归零及 1366/390/320 无溢出通过");
    }
    const connection = page.getByRole("button", { name: /控制服务已连接/ });
    await assertVisible(connection, "mock control connection badge");
    if (accountsOnly) {
      await assertAccountVerificationWorkflow(page, state);
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
      console.log(JSON.stringify({
        ok: true,
        check: "failed OKX credentials are saved as unverified, diagnosed, retried by local id, updated without duplication, and deleted by local id",
        creates: state.accountCreates.length,
        retries: state.accountRefreshes.length,
        deletes: state.accountDeletes.length,
        writes: state.mutations.length,
      }));
      return;
    }
    if (pairIdentityOnly) {
      await assertStrategyPairIdentityWorkflow(page, state);
      await assertStrategyCoinVenueWorkflow(page, state);
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "actual pair card/detail labels, dash-only input, edit/swap/copy names, canceled drafts and native identity matching", writes: state.mutations.length }));
      return;
    }
    if (cardControlsOnly) {
      const screenshots = await assertCardControlsWorkflow(page, state);
      await assertRiskCard(page, state, state.hedgings.find((record) => record.hedging.id === "risk-fixture"));
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "mocked strategy switch status PUT, card execution diagnostics, pending/failure behavior, preserved config, live ratio precision, ADL percentages, and no close/order commands", screenshots, writes: state.mutations.length }));
      return;
    }
    if (profitsOnly) {
      await assertProfitDashboard(page, state);
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets, state.mutations], [[], [], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "profit pagination, Beijing net-profit summaries, filters, sorting, refresh and responsive layout", screenshots: PROFIT_SCREENSHOT_PATHS, writes: 0 }));
      return;
    }
    if (copyOnly) {
      await assertCopyStrategyWorkflow(page, state);
      await assertSignedSpreadWorkflow(page, state);
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "strategy copy and signed spreads: independent copies, negative create, zero-entry edit, unit conversion and invalid ordering", writes: state.mutations.length }));
      return;
    }
    if (mappingOnly) {
      await assertCoinNameMappingWorkflow(page, state);
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "coin-name mapping CRUD, refresh/tab persistence, case-insensitive FR native-symbol matching and delete isolation", writes: state.mutations.length }));
      return;
    }
    if (ladderOnly) {
      await assertPositionLadderWorkflow(page, state);
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "ordinary position ladder defaults, append/top insertion, exact unit conversion, side disable and null clear", writes: state.mutations.length }));
      return;
    }
    if (cardsOnly) {
      await assertStrategyEpisodes(page, state);
      await assertUnifiedPairCardLayout(page, "交易", state);
      await assertCombinedPnl(page, state, "Offline risk");
      await assertUnavailableMarketCard(page, state, "Offline risk");
      const ordinary = state.hedgings.find((record) => record.name === "Offline risk");
      state.hedgings.push(hedgingFromRequest({
        name: "Offline FR freshness", enabled: true,
        long: ordinary.hedging.long, short: ordinary.hedging.short,
        max_position_notional: "200",
        futures_ratio: { entry_ratio: "1.01", exit_ratio: "1.05", position_value_ratio: "1", regression_ratio: null },
      }, "fr-freshness-fixture"));
      broadcast(state);
      await assertUnavailableMarketCard(page, state, "Offline FR freshness");
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets, state.mutations], [[], [], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "strategy round counts/navigation, responsive cards, numeric visibility, keyboard detail entry, and muted unavailable-market open/close values", writes: 0 }));
      return;
    }
    if (riskOnly) {
      await assertRiskCard(page, state, state.hedgings[0]);
      const original = state.hedgings[0];
      state.hedgings = Array.from({ length: 16 }, (_, index) => ({ ...original, name: `Risk ${index}`, hedging: { ...original.hedging, id: `risk-${index}` } }));
      broadcast(state);
      await page.waitForFunction(() => document.querySelectorAll(".strategy-card").length === 16);
      for (const [width, height] of [[1514, 768], [1366, 768], [1066, 900], [390, 900]]) {
        await page.setViewportSize({ width, height });
        await assertNoHorizontalOverflow(page, `${width}px risk card`);
        const layout = await page.locator(".strategy-card").evaluateAll((cards) => {
          const rects = cards.map((card) => card.getBoundingClientRect());
          const columns = rects.filter((rect) => Math.abs(rect.top - rects[0].top) < 1).length;
          return { overflow: cards.some((card) => card.scrollWidth > card.clientWidth), firstRowBottom: rects[columns - 1].bottom,
            visibleBottom: Math.min(window.innerHeight, document.querySelector("#page-trading").getBoundingClientRect().bottom) };
        });
        assert.equal(layout.overflow, false, `${width}px risk cards must not overflow`);
        if (width >= 1366) assert(layout.firstRowBottom <= layout.visibleBottom, `${width}px must show a complete risk card with its actions: ${JSON.stringify(layout)}`);
      }
      await page.screenshot({ path: "/tmp/arbitern-risk-card.png" });
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets, state.mutations], [[], [], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "risk card units, scope, freshness, native ADL and responsive layout", writes: 0 }));
      return;
    }
    if (astroOnly) {
      await assertAstroImportWorkflow(page, state);
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "independent Astro JSON direct creation, exact paged matching, precision, invalid/cancel no-write, ratio controls, responsive layout", writes: state.mutations.length }));
      return;
    }
    if (frOnly) {
      await assertFuturesRatioWorkflow(page, state);
      assert.deepEqual([pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets], [[], [], [], [], []]);
      console.log(JSON.stringify({ ok: true, check: "isolated futures-ratio create, conversion, minimum preview, edit refill, FF switch, and card ratios", writes: state.mutations.length }));
      return;
    }
    const tabList = page.getByRole("tablist", { name: "主导航", exact: true });
    await assertVisible(tabList, "main navigation tablist");
    assert.deepEqual(
      await tabList.getByRole("tab").evaluateAll((tabs) => tabs.map((tab) => tab.textContent?.trim())),
      MAIN_TABS,
      "main navigation should expose the seven tabs in order",
    );
    const tabMarkers = {
      交易: ".panel-header",
      监控: ".pair-list",
      利润: ".episode-surface",
      交易所: ".position-surface",
      事件: ".record-grid",
      设置: ".settings-list",
      日志: ".log-panel",
    };
    let activeTab = "交易";
    let activePanel = await switchMainTab(page, activeTab);
    await assertVisible(activePanel.locator(tabMarkers[activeTab]), "default trading page");
    assert.equal(await mainTab(page, activeTab).getAttribute("aria-selected"), "true", "交易 should be selected by default");
    await mainTab(page, "交易").focus();
    await mainTab(page, "交易").press("ArrowRight");
    assert.equal(await mainTab(page, "监控").getAttribute("aria-selected"), "true", "ArrowRight should move focus and selection to 监控");
    await assertVisible(page.getByRole("tabpanel").locator(tabMarkers.监控), "keyboard-selected monitoring page");
    await mainTab(page, "监控").press("Home");
    assert.equal(await mainTab(page, "交易").getAttribute("aria-selected"), "true", "Home should move focus and selection to 交易");
    await assertVisible(page.getByRole("tabpanel").locator(tabMarkers.交易), "keyboard-selected trading page");
    const navigationWrites = state.mutations.length;
    for (const label of [...MAIN_TABS.slice(1), "交易"]) {
      activePanel = await switchMainTab(page, label, activeTab);
      await assertVisible(activePanel.locator(tabMarkers[label]), `${label} page`);
      if (label === "交易所") {
        await assertVisible(activePanel.locator(".account-settings"), "exchange account page");
        assert.equal(await activePanel.locator(".record-view-switch").count(), 0, "exchange page must not embed the old records switch");
        await assertVisible(activePanel.getByText("1 个非零仓位", { exact: true }), "initial holdings read");
        await page.screenshot({ path: "/tmp/arbitern-tabs-exchanges.png", fullPage: true });
      }
      if (label === "事件" || label === "利润") {
        assert.equal(await activePanel.locator(".record-view-switch").count(), 0, `${label} must be a direct page, not a records sub-view`);
      }
      if (label === "设置") {
        assert.equal(await page.locator(".ant-drawer").count(), 0, "settings must be a page, not a Drawer");
        const settingsWidth = await activePanel.evaluate((element) => element.getBoundingClientRect().width);
        const viewportWidth = await page.evaluate(() => window.innerWidth);
        assert(settingsWidth >= viewportWidth * 0.8, `settings page should be full width, got ${settingsWidth}px of ${viewportWidth}px`);
        await page.screenshot({ path: "/tmp/arbitern-tabs-settings.png", fullPage: true });
      }
      activeTab = label;
    }
    assert.equal(state.mutations.length, navigationWrites, "switching tabs must not issue write requests");
    await switchMainTab(page, "利润", activeTab);
    activeTab = "利润";
    const hashBeforeReload = await page.evaluate(() => window.location.hash);
    assert.notEqual(hashBeforeReload, "", "active tab should be represented in the URL hash");
    await page.reload({ waitUntil: "domcontentloaded" });
    const setupOfferAfterReload = page.getByText("增强账户安全", { exact: true });
    await setupOfferAfterReload.waitFor({ state: "visible", timeout: DEFAULT_TIMEOUT }).catch(() => {});
    if (await setupOfferAfterReload.isVisible().catch(() => false)) {
      await page.getByRole("button", { name: "稍后设置" }).click();
    }
    await assertVisible(page.getByRole("button", { name: /控制服务已连接/ }), "connection after hash reload");
    await assertVisible(page.getByRole("tablist", { name: "主导航", exact: true }), "navigation after hash reload");
    assert.equal(await page.evaluate(() => window.location.hash), hashBeforeReload, "reload should preserve the active tab hash");
    assert.equal(await mainTab(page, "利润").getAttribute("aria-selected"), "true", "reload should restore the hashed tab");
    await assertVisible(page.getByRole("tabpanel").locator(".episode-surface"), "hashed profit page after reload");
    activePanel = await switchMainTab(page, "监控", activeTab);
    activeTab = "监控";

    const navigationViewport = page.viewportSize() || { width: 1440, height: 900 };
    await page.setViewportSize({ width: 390, height: navigationViewport.height });
    for (const label of MAIN_TABS) {
      activePanel = await switchMainTab(page, label, activeTab);
      await assertNoHorizontalOverflow(page, `${label} mobile page`);
      if (label === "监控") {
        await page.screenshot({ path: "/tmp/arbitern-tabs-mobile.png", fullPage: true });
      }
      activeTab = label;
    }
    await page.setViewportSize(navigationViewport);
    for (const viewport of [{ width: 390, height: 640 }, { width: 600, height: 886 }]) {
      await page.setViewportSize(viewport);
      activePanel = await switchMainTab(page, "设置", activeTab);
      await assertNoHorizontalOverflow(page, `settings ${viewport.width}x${viewport.height}`);
      await assertSettingsPageScrollLayout(page, `settings ${viewport.width}x${viewport.height}`);
      activeTab = "设置";
    }
    await page.setViewportSize(navigationViewport);
    // Empty holdings must replace the initial loading overlay, not leave its first HTML template visible.
    state.emptyPositions = true;
    activePanel = await switchMainTab(page, "交易所", activeTab);
    await assertVisible(activePanel.getByText("正在读取持仓…", { exact: true }), "holdings loading overlay");
    await assertVisible(activePanel.getByText("AccountMirror 当前没有非零仓位", { exact: true }), "settled empty holdings overlay");
    state.emptyPositions = false;
    activeTab = "交易所";
    activePanel = await switchMainTab(page, "监控", activeTab);
    activeTab = "监控";
    assert.equal(state.mutations.length, navigationWrites, "navigation and empty holdings reads must not issue writes");
    completed.push("七 Tab 导航：默认交易、键盘 ArrowRight/Home、切换卸载旧页、刷新保留 hash、移动端无溢出、不写入，持仓加载完成后更新空状态");

    activePanel = await switchMainTab(page, "交易所", activeTab);
    activeTab = "交易所";
    const resetWrites = state.mutations.filter((item) => item.url === "/api/v1/trading-reset").length;
    await activePanel.getByRole("button", { name: "全部平仓并重置", exact: true }).click();
    const resetDialog = page.locator(".workspace-modal--form .ant-modal").last();
    await assertVisible(resetDialog.getByText(/包括停用的账户和产品/), "reset covers disabled accounts");
    await resetDialog.getByRole("button", { name: "取消清理", exact: true }).click();
    assert.equal(state.mutations.filter((item) => item.url === "/api/v1/trading-reset").length, resetWrites);
    await activePanel.getByRole("button", { name: "全部平仓并重置", exact: true }).click();
    await resetDialog.getByRole("button", { name: "确认卖出并重置", exact: true }).click();
    await page.waitForFunction(() => [...document.querySelectorAll("button")].some((button) => button.textContent.includes("正在清理") && button.disabled));
    state.tradingReset = { phase: "failed", message: "部分账户产品尚未清理完成；未清空状态", results: [{ account: "Offline", market: "spot", message: "原单尚未确认", succeeded: false }] };
    await assertVisible(activePanel.getByText("Offline / spot：原单尚未确认", { exact: true }), "reset per-product failure");
    await activePanel.getByRole("button", { name: "重试全部清理", exact: true }).click();
    await resetDialog.getByRole("button", { name: "确认卖出并重置", exact: true }).click();
    assert.equal(state.mutations.filter((item) => item.url === "/api/v1/trading-reset").length, resetWrites + 2);
    state.tradingReset = { phase: "idle", message: "", results: [] };
    activePanel = await switchMainTab(page, "监控", activeTab);
    activeTab = "监控";
    completed.push("全账户清理：确认范围、取消无写入、执行中禁止重复、逐产品失败提示与显式重试；仅 mock API");

    completed.push("本地静态控制台通过 mock WebSocket 收到权威 snapshot");

    // Create a monitor using the default percent input and assert the hidden
    // request is normalized to bps before it reaches the API.
    const opportunityPanel = page.getByRole("tabpanel");
    await opportunityPanel.getByRole("button", { name: "添加监控" }).click();
    const watchForm = page.locator(".config-form--watch");
    await assertVisible(watchForm, "monitor composer");
    const watchComboboxes = watchForm.locator("input[role=combobox]");
    await watchComboboxes.nth(0).fill("ETH");
    await page.waitForTimeout(250);
    await clickMarketOption(page, "Binance", "ETHUSDT");
    const selectedMonitorA = watchForm.locator('.market-picker[data-leg="A"] .market-picker__selected-meta');
    await assertVisible(selectedMonitorA, "selected Binance monitor metadata");
    assert.match(await selectedMonitorA.textContent(), /Binance/, "selected A monitor should show its exchange");
    await watchComboboxes.nth(1).fill("ETH");
    await page.waitForTimeout(250);
    await clickMarketOption(page, "OKX", "ETH-USDT-SWAP");
    const selectedMonitorB = watchForm.locator('.market-picker[data-leg="B"] .market-picker__selected-meta');
    await assertVisible(selectedMonitorB, "selected OKX monitor metadata");
    assert.match(await selectedMonitorB.textContent(), /OKX/, "selected B monitor should show its exchange");
    const watchThreshold = watchForm.getByRole("spinbutton", { name: "越线记录阈值（%）" });
    await watchThreshold.fill("0.2");
    const beforeMonitorCreate = state.mutations.length;
    await watchForm.getByRole("button", { name: "添加监控" }).click();
    const monitorCreate = await waitForMutation(state, (item) => item.method === "POST" && item.url === "/api/v1/opportunities", "monitor creation");
    assert.equal(String(monitorCreate.body.key_spread_threshold_bps), "20", "0.2% monitor threshold should be submitted as 20 bps");
    assert.equal(monitorCreate.body.first.instrument, "ETHUSDT");
    assert.equal(monitorCreate.body.second.instrument, "ETH-USDT-SWAP");
    assert.equal(state.mutations.length, beforeMonitorCreate + 1, "creating a monitor should make one write");
    completed.push("创建监控：默认百分比 0.2% 转为内部 20 bps");

    const createdWatchRow = opportunityPanel.locator(".pair-row").filter({ hasText: "ETHUSDT" });
    await assertVisible(createdWatchRow, "created monitor row");
    await createdWatchRow.locator(".pair-row__open").click();
    const watchDetail = page.locator(".watch-detail");
    await assertVisible(watchDetail, "monitor detail");
    const lineChart = watchDetail.locator(".spread-line-chart");
    await assertVisible(lineChart, "monitor spread line chart");
    assert.equal(await lineChart.locator(":scope > div[data-chart-series]").count(), 3,
      "monitor history should render first, second, and spread chart panes");
    for (const series of ["first", "second", "spread"]) {
      assert.equal(await lineChart.locator(`:scope > div[data-chart-series="${series}"]`).count(), 1,
        `monitor history should render the ${series} chart pane`);
    }
    await assertVisible(lineChart.locator("path.recharts-line-curve").first(), "Recharts history line");
    const initialHistoryRequest = state.historyRequests.at(-1);
    assert(initialHistoryRequest.to - initialHistoryRequest.from <= 6 * 3600_000
      && initialHistoryRequest.to - initialHistoryRequest.from > 6 * 3600_000 - 5 * 60_000,
    `first monitor history read should cover at most six hours after 5-minute boundary alignment: ${initialHistoryRequest.to - initialHistoryRequest.from}ms`);
    await assertVisible(watchDetail.getByText("历史周期末值 · 非实时报价", { exact: true }), "history values are labelled separately from live quotes");
    assert.equal(await lineChart.locator(".recharts-line-dots").count(), 0, "ordinary line samples must not create per-point dots");
    assert.equal(await lineChart.locator("path.recharts-line-curve").count(), 3,
      "monitor history should render one Recharts line per series");
    assert.equal(await lineChart.locator('[data-slot="chart"]').count(), 3,
      "each monitor history series should use a shadcn ChartContainer");
    assert.equal(await watchDetail.locator(".tv-lightweight-charts").count(), 0,
      "monitor history should not mount lightweight-charts");
    const secondChartSurface = lineChart.locator('[data-chart-series="second"] svg.recharts-surface');
    await secondChartSurface.click({ position: { x: 100, y: 40 } });
    assert.equal(await secondChartSurface.evaluate((element) => getComputedStyle(element).outlineStyle), "none",
      "clicking a chart must not show a selection-like focus rectangle");
    await page.keyboard.press("Tab");
    await page.keyboard.press("Shift+Tab");
    assert(await secondChartSurface.evaluate((element) => element.matches(":focus-visible")
      && getComputedStyle(element).outlineStyle !== "none"), "keyboard navigation must retain the chart focus indicator");
    const chartLegendValue = async (series) => (await watchDetail
      .locator(`.opportunity-chart__legend [data-series="${series}"] output`).textContent())
      .replaceAll(",", "")
      .trim();
    assert.equal(await chartLegendValue("a"), "3010", "buy A legend should use the latest ask price");
    assert.equal(await chartLegendValue("b"), "3015", "sell B legend should use the latest bid price");
    assert.equal(await chartLegendValue("spread"), "-0.1%",
      "spread legend should use the selected direction's latest close_bps / 100");
    const spreadPane = lineChart.locator('[data-chart-series="spread"]');
    const spreadPath = await spreadPane.locator("path.recharts-line-curve").getAttribute("d");
    const zeroPoint = spreadPath.split(/[ML]/).filter(Boolean)[1].split(",").map(Number);
    const spreadSvg = await spreadPane.locator("svg.recharts-surface").boundingBox();
    await page.mouse.move(spreadSvg.x + zeroPoint[0], spreadSvg.y + zeroPoint[1]);
    await assertVisible(spreadPane.locator(".chart-tooltip"), "zero spread tooltip");
    assert.equal(await spreadPane.locator(".chart-tooltip strong").textContent(), "0.0000%",
      "zero close must remain a valid spread sample, not missing data");
    await page.mouse.move(0, 0);
    await page.screenshot({ path: SPREAD_LINE_DESKTOP_SCREENSHOT_PATH, fullPage: false });
    await watchDetail.getByRole("button", { name: "卖 A / 买 B", exact: true }).click();
    assert.equal(await chartLegendValue("a"), "3009", "sell A legend should switch to the latest bid price");
    assert.equal(await chartLegendValue("b"), "3016", "buy B legend should switch to the latest ask price");
    assert.equal(await chartLegendValue("spread"), "+0.25%",
      "direction switch should select the other direction's latest close_bps / 100");
    await watchDetail.getByRole("button", { name: "买 A / 卖 B", exact: true }).click();
    assert.equal(await watchDetail.getByRole("button", { name: "5分", exact: true }).getAttribute("data-selected"), "true",
      "history should default to five-minute aggregation");
    await watchDetail.getByRole("button", { name: "1分", exact: true }).click();
    assert.equal(await watchDetail.getByRole("button", { name: "1分", exact: true }).getAttribute("data-selected"), "true",
      "period switch should still allow one-minute history");
    await assertVisible(lineChart.locator("path.recharts-line-curve").first(), "Recharts history line after period switch");
    assert.equal(await lineChart.locator("path.recharts-line-curve").count(), 3,
      "period switch should keep the three Recharts history lines");
    const detailViewport = page.viewportSize() || { width: 1440, height: 900 };
    await page.setViewportSize({ width: 390, height: 640 });
    await assertNoHorizontalOverflow(page, "390px monitor spread line chart");
    await lineChart.scrollIntoViewIfNeeded();
    const mobileChartHeight = await lineChart.evaluate((element) => element.clientHeight);
    assert(mobileChartHeight >= 320, "short mobile dialogs must scroll instead of crushing the chart");
    const mobileScroll = await watchDetail.evaluate((element) => ({
      top: element.scrollTop, total: element.scrollHeight, visible: element.clientHeight,
    }));
    assert(mobileScroll.total > mobileScroll.visible && mobileScroll.top > 0,
      "short mobile chart should be reachable by scrolling the detail dialog");
    await page.screenshot({ path: SPREAD_LINE_MOBILE_SCREENSHOT_PATH, fullPage: false });
    await page.setViewportSize(detailViewport);
    completed.push("监控历史折线：三条 Recharts 线/ChartContainer、close_bps 末值和零值提示、方向与周期切换，390×640 图表可滚动且无横向溢出");
    await watchDetail.getByRole("button", { name: "关闭", exact: true }).click();
    state.historySampleCount = 7100;
    const originalOpportunities = state.opportunities;
    const streaming = setInterval(() => {
      state.opportunities = state.opportunities.map((watch) => ({ ...watch, gross_spread_bps: String(120 + state.revision % 2) }));
      broadcast(state);
    }, 100);
    try {
      const beforeReopen = state.historyRequests.length;
      await createdWatchRow.locator(".pair-row__open").click();
      await assertVisible(watchDetail.locator("path.recharts-line-curve").first(), "cached history line");
      await page.waitForTimeout(200);
      assert.equal(state.historyRequests.length, beforeReopen, "reopening the fresh six-hour cache must not refetch");
      await watchDetail.getByRole("button", { name: "1分", exact: true }).click();
      await watchDetail.getByRole("combobox", { name: "历史时间范围" }).selectOption("24");
      await assertVisible(watchDetail.locator("path.recharts-line-curve").first(), "24-hour history during live updates");
      const fullRequest = state.historyRequests.at(-1);
      assert.equal(fullRequest.period, "1m");
      assert(fullRequest.to - fullRequest.from <= 24 * 3600_000, "larger window is fetched only when requested");
      const beforeRefresh = state.historyRequests.length;
      await page.clock.fastForward(61_000);
      await page.waitForFunction(() => document.querySelectorAll('.watch-detail path.recharts-line-curve').length === 3);
      await page.waitForTimeout(300);
      assert(state.historyRequests.length > beforeRefresh, "history should refresh on its minute cadence");
      const tailRequest = state.historyRequests.at(-1);
      assert(tailRequest.from > fullRequest.from && tailRequest.from < fullRequest.to,
        "refresh should overlap the previous bucket without refetching the old window");
      assert(tailRequest.to - tailRequest.from < tailRequest.to - fullRequest.to + 2 * 60_000,
        "refresh should read only elapsed time plus the current and previous minute buckets");
      const mergedPath = await watchDetail.locator('[data-chart-series="first"] path.recharts-line-curve').getAttribute("d");
      assert((mergedPath.match(/[ML]/g) || []).length > 1400, "tail refresh must keep earlier samples, not replace the chart with only the tail");
      await watchDetail.getByRole("combobox", { name: "历史时间范围" }).selectOption("720");
      await assertVisible(watchDetail.locator("path.recharts-line-curve").first(), "30-day history remains accessible");
      assert.equal(state.historyRequests.at(-1).period, "30m", "30-day view automatically uses a bounded aggregation size");
      assert(await watchDetail.getByRole("button", { name: "1分", exact: true }).isDisabled(),
        "fine resolution asks users to narrow the range instead of rendering 43,200 points");
      state.sparseHistory = true;
      await watchDetail.getByRole("combobox", { name: "历史时间范围" }).selectOption("168");
      await assertVisible(watchDetail.locator('.recharts-reference-dot circle').first(), "sparse history markers remain visible");
      assert.equal(await watchDetail.locator('.recharts-reference-dot circle').count(), 4,
        "three isolated leg/spread samples plus a crossing must survive disabling ordinary dots");
      assert.equal(await watchDetail.locator('.recharts-reference-dot title').filter({ hasText: "记录阈值越线" }).count(), 1);
      state.sparseHistory = false;
      await watchDetail.getByRole("button", { name: "关闭", exact: true }).click({ timeout: DEFAULT_TIMEOUT });
      await watchDetail.waitFor({ state: "detached", timeout: DEFAULT_TIMEOUT });
      await assertVisible(createdWatchRow, "monitor remains responsive after closing large history");
      const afterClose = state.historyRequests.length;
      await page.clock.fastForward(61_000);
      await page.waitForTimeout(100);
      assert.equal(state.historyRequests.length, afterClose, "closed charts must stop refreshing");
    } finally {
      clearInterval(streaming);
      state.sparseHistory = false;
      state.historySampleCount = 5;
      state.opportunities = originalOpportunities;
      broadcast(state);
    }
    completed.push("历史按需加载：默认 6 小时、缓存重开、24 小时尾部增量合并、30 天自动聚合、关闭停止刷新；100ms 实时流下保持可操作");
    await createdWatchRow.locator(".pair-row__open").click();
    await watchDetail.getByRole("button", { name: "修改" }).click();
    const watchEdit = page.locator(".config-form--watch");
    await assertVisible(watchEdit, "monitor editor");
    await watchEdit.getByRole("spinbutton", { name: "越线记录阈值（%）" }).fill("0.3");
    const beforeMonitorCancel = state.mutations.length;
    await watchEdit.getByRole("button", { name: "取消" }).click();
    assert.equal(state.mutations.length, beforeMonitorCancel, "cancelling monitor edit should not write");
    completed.push("监控编辑取消不会保存");

    await createdWatchRow.locator(".pair-row__open").click();
    await page.locator(".watch-detail").getByRole("button", { name: "修改" }).click();
    const savedWatchEdit = page.locator(".config-form--watch");
    await savedWatchEdit.getByRole("spinbutton", { name: "越线记录阈值（%）" }).fill("0.3");
    await savedWatchEdit.getByRole("button", { name: "保存修改" }).click();
    const monitorUpdate = await waitForMutation(state, (item) => item.method === "PUT" && item.url === "/api/v1/opportunities/opp-created", "monitor update");
    assert.equal(String(monitorUpdate.body.key_spread_threshold_bps), "30", "0.3% monitor threshold should be submitted as 30 bps");
    completed.push("监控创建/编辑复用同一表单，并保留 ID");

    // A blank strategy draft starts as SF. It exposes only two venue selectors;
    // selecting a venue performs the complete catalog match and binds the
    // first usable wallet by stable account ID.
    await switchMainTab(page, "交易", activeTab);
    activeTab = "交易";
    const noPrefillWrites = state.mutations.length;
    await page.getByRole("button", { name: "添加策略", exact: true }).click();
    const noPrefillForm = page.locator(".config-form--creator");
    await assertVisible(noPrefillForm, "blank strategy draft");
    const topActions = noPrefillForm.locator(".workspace-modal__actions");
    await assertVisible(topActions, "strategy top actions");
    await assertVisible(topActions.getByRole("button", { name: "取消", exact: true }), "strategy top cancel");
    await assertVisible(topActions.getByRole("button", { name: "创建策略", exact: true }), "strategy top submit");
    const rowLabels = await noPrefillForm.locator("fieldset .strategy-form-row").evaluateAll((rows) => rows.map((row) => (
      row.querySelector(".strategy-form-row__label")?.textContent?.replace("*", "").trim() || ""
    )));
    const positionIndex = rowLabels.indexOf("仓位限额");
    const leverageIndex = rowLabels.indexOf("杠杆");
    const exchangeIndex = rowLabels.indexOf("交易所");
    const typeIndex = rowLabels.indexOf("类型");
    assert(positionIndex >= 0 && typeIndex >= 0 && exchangeIndex > typeIndex && leverageIndex > exchangeIndex,
    `type, exchange, amount, and leverage rows should be ordered, saw ${rowLabels.join(" > ")}`);
    assert.equal(await strategyTypeButton(noPrefillForm, "SF").getAttribute("aria-pressed"), "true", "new strategy should default to SF");
    const noPrefillStatus = noPrefillForm.getByRole("switch", { name: "策略启用", exact: true });
    await assertVisible(noPrefillStatus, "strategy status switch");
    assert.equal(await noPrefillStatus.isChecked(), true, "new strategy should default to enabled");
    assert.equal(await noPrefillForm.locator('input[name="execution_mode"]:checked').inputValue(), "standard", "new strategy should default to standard mode");

    assert.equal(await noPrefillForm.getByRole("combobox", { name: "A 腿交易所币对", exact: true }).count(), 0);
    assert.equal(await noPrefillForm.getByRole("combobox", { name: "B 腿交易所币对", exact: true }).count(), 0);
    assert.equal(await noPrefillForm.getByRole("combobox", { name: "A 腿执行账户", exact: true }).count(), 0);
    assert.equal(await noPrefillForm.getByRole("combobox", { name: "B 腿执行账户", exact: true }).count(), 0);

    const noPrefillCoin = noPrefillForm.getByRole("searchbox", { name: "策略币种", exact: true });
    const catalogBeforeCoin = state.catalogRequests.length;
    await noPrefillCoin.fill("BTC");
    await page.waitForTimeout(250);
    assert.equal(state.catalogRequests.length, catalogBeforeCoin, "typing a coin must wait for venue selection before catalog reads");

    const noPrefillA = marketPicker(noPrefillForm, "A");
    const noPrefillB = marketPicker(noPrefillForm, "B");
    assert.equal(await noPrefillA.getAttribute("aria-label"), "A 腿交易所");
    assert.equal(await noPrefillB.getAttribute("aria-label"), "B 腿交易所");
    await selectMarketOption(page, noPrefillForm, "A", "Binance · 现货 · BTCUSDT");
    await waitForCatalogRequest(state, (request) => request.search === "BTC" && request.venue === "binance" && request.kind === "spot",
      "spot catalog search after selecting A venue", catalogBeforeCoin);
    await assertNoCustomStrategyName(noPrefillForm);
    const noPrefillLeverageBeforeB = state.leverageRequests.length;
    await selectMarketOption(page, noPrefillForm, "B", "OKX · 永续合约 · BTC-USDT-SWAP");
    await waitForCatalogRequest(state, (request) => request.search === "BTC" && request.venue === "okx" && request.kind === "contract",
      "contract catalog search after selecting B venue", catalogBeforeCoin);
    await waitForLeverageGets(state, noPrefillLeverageBeforeB + 1, "SF contract leg leverage read");
    assert.equal(await selectedMarket(noPrefillForm, "B").textContent(), "BTC-USDT-SWAP");

    // Type changes keep each venue and rematch the product for the new kind.
    await strategyTypeButton(noPrefillForm, "FF").click();
    await selectedMarket(noPrefillForm, "A").waitFor({ state: "visible" });
    assert.equal(await selectedMarket(noPrefillForm, "A").textContent(), "BTCUSDT", "SF to FF should rematch A as a contract");
    assert.equal(await selectedMarket(noPrefillForm, "B").textContent(), "BTC-USDT-SWAP", "SF to FF should retain B contract");
    await strategyTypeButton(noPrefillForm, "SS").click();
    await selectedMarket(noPrefillForm, "A").waitFor({ state: "visible" });
    await selectedMarket(noPrefillForm, "B").waitFor({ state: "visible" });
    assert.equal(await selectedMarket(noPrefillForm, "A").textContent(), "BTCUSDT", "FF to SS should rematch A as spot");
    assert.equal(await selectedMarket(noPrefillForm, "B").textContent(), "BTC-USDT", "FF to SS should rematch B as spot");
    const noPrefillLeverageBeforeSs = state.leverageRequests.length;
    await page.waitForTimeout(300);
    assert.equal(await noPrefillForm.locator(".leverage-field").count(), 0, "SS should not display leverage fields");
    assert.equal(state.leverageRequests.length, noPrefillLeverageBeforeSs, "SS should not request leverage limits");
    await noPrefillForm.getByRole("button", { name: "取消", exact: true }).click();
    await noPrefillForm.waitFor({ state: "hidden" });
    assert.equal(state.mutations.length, noPrefillWrites, "cancelling a blank strategy draft should not write");
    completed.push("策略配置：币种先填后选交易所、自动精确匹配产品、无币对/账户下拉、默认钱包、类型切换重匹配且取消不写入");
    await assertStrategyCoinVenueWorkflow(page, state);
    completed.push("策略币种匹配：XAU-CL 与 BTC-ETH 自动拆分双腿、交易所切换重匹配、类型按钮保留完整无障碍名称，桌面/320px 表单通过");

    await switchMainTab(page, "监控", activeTab);
    activeTab = "监控";

    // A monitor's one-click prefill must open only a strategy draft. It must
    // not create/enable a strategy or submit an order by itself.
    const beforeStrategyPrefill = state.mutations.length;
    const strategyWritesBeforePrefill = state.mutations.filter((item) => item.url === "/api/v1/hedgings").length;
    const previewGetsBeforeFirstPrefill = state.previewGetCount;
    state.previewUnavailable = true;
    const leverageGetsBeforeFirstPrefill = state.leverageRequests.length;
    await createdWatchRow.locator(".pair-row__open").click();
    await page.locator(".watch-detail").getByRole("button", { name: "填入策略" }).click();
    const strategyForm = page.locator(".config-form--creator");
    await assertVisible(strategyForm, "strategy draft prefilled from monitor");
    const minOrder = strategyForm.locator("input[name=min_order_notional]");
    const maxOrder = strategyForm.locator("input[name=max_order_notional]");
    assert.equal(await minOrder.inputValue(), "12", "new strategy should default to a 12 single-order minimum");
    assert.equal(await maxOrder.inputValue(), "100", "new strategy should default to a 100 single-order maximum");
    assert.notEqual(await strategyForm.getByRole("searchbox", { name: "策略币种", exact: true }).inputValue(), "", "prefilled native pairs must remain visible in the coin row");
    assert.equal(await mainTab(page, "交易").getAttribute("aria-selected"), "true", "strategy prefill should move to the trading tab");
    activeTab = "交易";
    await waitForLeverageGets(state, leverageGetsBeforeFirstPrefill + 2, "initial exchange leverage limits");
    const afterStrategyPrefill = state.mutations.length;
    assert.equal(afterStrategyPrefill, beforeStrategyPrefill, "strategy prefill should not write while opening the draft");
    assert.equal(strategyWritesBeforePrefill, 0, "strategy prefill should not create or enable a strategy");
    await assertNoCustomStrategyName(strategyForm);
    const strategyStatus = strategyForm.getByRole("switch", { name: "策略启用", exact: true });
    await assertVisible(strategyStatus, "strategy status switch");
    assert.equal(await strategyStatus.isChecked(), true, "strategy drafts should default to enabled");
    const entry = strategyForm.getByRole("spinbutton", { name: "开仓价差（%）" });
    const exit = strategyForm.getByRole("spinbutton", { name: "平仓价差（%）" });
    const preview = strategyForm.getByRole("status", { name: "交易所最低开仓金额" });
    await waitForPreviewGets(state, previewGetsBeforeFirstPrefill + 1, "initial pair minimum read");
    assert.equal(state.previewGetCount, previewGetsBeforeFirstPrefill + 1, "opening a draft should make exactly one pair minimum request");
    await assertVisible(preview.getByText(/获取失败|重新打开/), "initial unavailable opening estimate");
    assert.doesNotMatch(await preview.textContent(), /10\.05024/);
    await strategyForm.getByRole("button", { name: "取消" }).click();
    await strategyForm.waitFor({ state: "hidden" });
    state.previewUnavailable = false;
    await switchMainTab(page, "监控", activeTab);
    activeTab = "监控";
    const previewGetsBeforeReopen = state.previewGetCount;
    const leverageGetsBeforeReopen = state.leverageRequests.length;
    await createdWatchRow.locator(".pair-row__open").click();
    await page.locator(".watch-detail").getByRole("button", { name: "填入策略" }).click();
    await assertVisible(strategyForm, "reopened strategy draft");
    assert.equal(await mainTab(page, "交易").getAttribute("aria-selected"), "true", "reopened strategy draft should stay on the trading tab");
    activeTab = "交易";
    await waitForLeverageGets(state, leverageGetsBeforeReopen + 2, "reopened exchange leverage limits");
    await waitForPreviewGets(state, previewGetsBeforeReopen + 1, "reopened pair minimum read");
    assert.equal(state.previewGetCount, previewGetsBeforeReopen + 1, "reopening a draft should make exactly one pair minimum request");
    await assertVisible(preview.getByText(/逐腿限额最低 10\.05024 计价币；下单金额按实时盘口和交易所限制自动定量/), "reopened draft opening estimate");
    assert.deepEqual(state.previewRequests[state.previewRequests.length - 1], {
      long_market: "binance-futures",
      long_pair: "ETHUSDT",
      short_market: "okx-futures",
      short_pair: "ETH-USDT-SWAP",
    }, "pair minimum request should include both selected legs");
    await assertNoCustomStrategyName(strategyForm);
    const previewGetsBeforeWebSocket = state.previewGetCount;
    broadcast(state);
    await page.waitForTimeout(300);
    assert.equal(state.previewGetCount, previewGetsBeforeWebSocket, "a WebSocket snapshot must not request another minimum read");
    assert.equal(state.leverageRequests.length, leverageGetsBeforeReopen + 2, "a WebSocket snapshot must not request more leverage limits");
    assert.match(await preview.textContent(), /逐腿限额最低 10\.05024 计价币；下单金额按实时盘口和交易所限制自动定量/, "a WebSocket snapshot must retain the opening reference");
    // Ordinary drafts enable both ladders by default. This workflow validates
    // the legacy single-threshold controls, so disable those sides first.
    for (const name of ["启用开仓仓位阶梯", "启用清仓仓位阶梯"]) {
      const checkbox = strategyForm.getByRole("checkbox", { name, exact: true });
      if (await checkbox.isChecked()) await checkbox.click();
    }
    assert.equal(await entry.inputValue(), "1", "strategy entry input should default to percent");
    assert.equal(await exit.inputValue(), "0.8", "strategy exit input should default to percent");
    const entryBps = strategyForm.locator("input[name=entry_spread_bps]");
    const exitBps = strategyForm.locator("input[name=exit_spread_bps]");
    await strategyForm.getByRole("button", { name: "增加开仓差价", exact: true }).click();
    assert.equal(await entry.inputValue(), "1.01", "increasing entry spread should move by 0.01 percent");
    assert.equal(await entryBps.inputValue(), "101", "increasing entry spread should update the hidden bps value");
    await strategyForm.getByRole("button", { name: "减少开仓差价", exact: true }).click();
    assert.equal(await entry.inputValue(), "1", "decreasing entry spread should restore the default percent");
    assert.equal(await entryBps.inputValue(), "100", "decreasing entry spread should restore the hidden bps value");
    await exit.fill("0");
    await strategyForm.getByRole("button", { name: "减少清仓差价", exact: true }).click();
    assert.equal(await exit.inputValue(), "-0.01", "decreasing exit spread may cross below zero");
    assert.equal(await exitBps.inputValue(), "-1", "negative exit spread should remain represented in bps");
    await exit.fill("0.8");
    const longLeverage = strategyForm.locator("input[name=long_leverage]");
    const shortLeverage = strategyForm.locator("input[name=short_leverage]");
    const longLeveragePicker = strategyForm.getByRole("combobox", { name: "A 腿杠杆", exact: true });
    const shortLeveragePicker = strategyForm.getByRole("combobox", { name: "B 腿杠杆", exact: true });
    assert.equal(await longLeverage.inputValue(), "1", "A leverage should default to 1x");
    assert.equal(await shortLeverage.inputValue(), "1", "B leverage should default to 1x");
    assert.equal(await longLeverage.getAttribute("type"), "hidden", "A leverage value should remain a hidden form input");
    assert.equal(await shortLeverage.getAttribute("type"), "hidden", "B leverage value should remain a hidden form input");
    assert.equal(await longLeveragePicker.count(), 1, "A leverage should use the labelled selection UI");
    assert.equal(await shortLeveragePicker.count(), 1, "B leverage should use the labelled selection UI");
    assert.deepEqual(state.leverageRequests.slice(-2).map(({ market, pair, account }) => ({ market, pair, account })).sort((a, b) => a.market.localeCompare(b.market)), [
      { market: "binance-futures", pair: "ETHUSDT", account: "mock-binance-account" },
      { market: "okx-futures", pair: "ETH-USDT-SWAP", account: "mock-okx-account" },
    ], "leverage limits should use each leg's arbitern market, pair, and exchange account ID");
    const leverageGetsBeforeEdit = state.leverageRequests.length;
    const previewGetsBeforeLeverageEdit = state.previewGetCount;
    const mutationsBeforeInvalidLeverageSearch = state.mutations.length;
    await longLeveragePicker.click();
    await longLeveragePicker.fill("26");
    assert.equal(await page.getByRole("option", { name: "26×", exact: true }).count(), 0, "A must not offer a custom value above the exchange max");
    assert.equal(await page.locator('.ant-select-item-option[title="26×"]:visible').count(), 0, "A must not render an option above the exchange max");
    await longLeveragePicker.press("Enter");
    assert.equal(await longLeverage.inputValue(), "1", "searching an unavailable A leverage must not change the hidden value");
    assert.equal(state.mutations.length, mutationsBeforeInvalidLeverageSearch, "entering an unavailable leverage must not submit the form");
    // Only dismiss an open select; otherwise Escape closes the entire strategy modal.
    if (await page.locator(".ant-select-dropdown:visible").count()) await longLeveragePicker.press("Escape");
    await selectLeverage(page, strategyForm, "A 腿杠杆", 25);
    await selectLeverage(page, strategyForm, "B 腿杠杆", 50);
    assert.equal(await longLeverage.inputValue(), "25", "A should allow the exchange range upper bound");
    assert.equal(await shortLeverage.inputValue(), "50", "B should allow the exchange range upper bound");
    await selectLeverage(page, strategyForm, "A 腿杠杆", 7);
    assert.equal(await longLeverage.inputValue(), "7", "A should allow a legal non-shortcut middle value");
    const aQuickLeverage = strategyForm.locator('[aria-label="A 腿常用杠杆"]');
    const bQuickLeverage = strategyForm.locator('[aria-label="B 腿常用杠杆"]');
    for (const value of ["1", "2", "3", "5", "10", "20"]) {
      assert.equal(await leverageShortcut(aQuickLeverage, value).count(), 1, `A should show ${value}x shortcut`);
      assert.equal(await leverageShortcut(bQuickLeverage, value).count(), 1, `B should show ${value}x shortcut`);
    }
    assert.equal(await leverageShortcut(aQuickLeverage, "7").count(), 0, "A's non-shortcut 7x value should not become a shortcut");
    const beforeQuickLeverage = state.mutations.length;
    await leverageShortcut(aQuickLeverage, "2").click();
    await leverageShortcut(bQuickLeverage, "10").click();
    assert.equal(await longLeverage.inputValue(), "2", "A shortcut should update the hidden value");
    assert.equal(await shortLeverage.inputValue(), "10", "B shortcut should update the hidden value");
    assert.equal(await leverageShortcut(aQuickLeverage, "2").getAttribute("aria-pressed"), "true", "A shortcut should expose pressed state");
    assert.equal(await leverageShortcut(bQuickLeverage, "10").getAttribute("aria-pressed"), "true", "B shortcut should expose pressed state");
    assert.equal(state.mutations.length, beforeQuickLeverage, "leverage shortcuts must not submit the form");
    assert.equal(state.leverageRequests.length, leverageGetsBeforeEdit, "leverage edits must not refetch exchange limits");
    assert.equal(state.previewGetCount, previewGetsBeforeLeverageEdit, "leverage edits must not refetch the amount minimum");
    await page.screenshot({ path: LEVERAGE_SELECTOR_SCREENSHOT_PATH, fullPage: false });
    const originalViewport = page.viewportSize() || { width: 1440, height: 900 };
    await page.setViewportSize({ width: 390, height: originalViewport.height });
    await page.waitForTimeout(250);
    await page.screenshot({ path: LEVERAGE_SELECTOR_NARROW_SCREENSHOT_PATH, fullPage: false });
    await page.setViewportSize(originalViewport);
    await leverageShortcut(aQuickLeverage, "1").click();
    completed.push("杠杆选择：按交易所范围选择、拒绝自定义超范围值；上限/7×可选，快捷按钮不提交且不重拉范围或最低金额");
    await entry.fill("1");
    await exit.fill("0.8");
    const maxPosition = strategyForm.locator("input[name=max_position_notional]");
    const writesBeforeInvalidOrderRange = state.mutations.length;
    await maxPosition.fill("200");
    await minOrder.fill("101");
    await strategyForm.getByRole("button", { name: "创建策略" }).click();
    await assertVisible(strategyForm.getByRole("alert").filter({ hasText: "单笔最小金额必须大于" }), "strategy rejects a minimum greater than the maximum");
    assert.equal(state.mutations.length, writesBeforeInvalidOrderRange, "invalid single-order range must prevent strategy POST");
    await minOrder.fill("12");
    const previewGetsAfterLegs = state.previewGetCount;
    await maxPosition.fill("10.05024");
    await page.waitForTimeout(100);
    assert.equal(state.previewGetCount, previewGetsAfterLegs, "amount edits must not request another pair minimum read");
    assert.equal(await maxPosition.evaluate((input) => input.checkValidity()), true, "exact pair position boundary should be valid");

    await maxPosition.fill("6");
    assert.equal(await maxPosition.evaluate((input) => input.checkValidity()), false, "below-pair minimum position should be natively invalid");
    const beforeBelowPairMinimumCreate = state.mutations.length;
    await strategyForm.getByRole("button", { name: "创建策略" }).click();
    await page.waitForTimeout(250);
    assert.equal(state.mutations.length, beforeBelowPairMinimumCreate, "below-pair amount validation should prevent strategy POST");

    await maxPosition.fill("20");
    assert.equal(await maxPosition.evaluate((input) => input.checkValidity()), true, "any position above the market minimum should be valid");
    await maxPosition.fill("200");
    assert.equal(await maxPosition.inputValue(), "200", "position budget should remain the user value");
    assert.equal(await maxPosition.evaluate((input) => input.checkValidity()), true, "larger position budget should be valid");
    assert.equal(state.previewGetCount, previewGetsAfterLegs, "amount edits must not request another pair minimum read");
    assert.equal(state.mutations.length, beforeStrategyPrefill, "opening estimate must not save or enable a strategy");
    assert.equal(await strategyForm.getByRole("button", { name: "创建策略" }).isEnabled(), true, "native input validation handles exchange minimum limits");
    await page.screenshot({ path: "/tmp/arbitern-opening-preview.png", fullPage: false });

    const idlePreviewGets = state.previewGetCount;
    const referenceText = await preview.textContent();
    await page.waitForTimeout(2_300);
    assert.equal(state.previewGetCount, idlePreviewGets, "idle form must not poll for opening estimates");
    assert.equal(state.leverageRequests.length, leverageGetsBeforeEdit, "amount edits and an idle form must not poll leverage limits");
    assert.equal(await preview.textContent(), referenceText, "idle form must retain the opening reference");

    completed.push("开仓金额：每次打开双腿读取一次；金额编辑和静置/WS不读取；交易所下限阻止无效保存，仓位限额原值提交");
    const beforeStrategyCreate = state.mutations.length;
    await strategyForm.getByRole("button", { name: "创建策略" }).click();
    const strategyCreate = await waitForMutation(state, (item) => item.method === "POST" && item.url === "/api/v1/hedgings", "strategy creation");
    assert.equal(String(strategyCreate.body.entry_spread_bps), "100", "1% strategy entry should be submitted as 100 bps");
    assert.equal(String(strategyCreate.body.exit_spread_bps), "80", "0.8% strategy exit should be submitted as 80 bps");
    assert.equal(strategyCreate.body.max_position_notional, "200", "position budget should be submitted unchanged");
    assert.equal(strategyCreate.body.min_order_notional, "12", "strategy creation should submit the default single-order minimum");
    assert.equal(strategyCreate.body.max_order_notional, "100", "strategy creation should submit the default single-order maximum");
    assert.equal(String(strategyCreate.body.long_leverage), "1", "A leverage should submit the selected 1x value");
    assert.equal(String(strategyCreate.body.short_leverage), "10", "B leverage should submit the selected 10x value");
    assert.equal(strategyCreate.body.enabled, true, "creation keeps the explicit default enabled state");
    assert.equal(String(state.hedgings[0].execution.long_leverage), "1", "A leverage should persist in the created record");
    assert.equal(String(state.hedgings[0].execution.short_leverage), "10", "B leverage should persist in the created record");
    assert.equal(state.mutations.length, beforeStrategyCreate + 1, "strategy creation should make one write");
    completed.push("监控一键填入策略只生成草稿；策略百分比转为 bps 后单次创建");

    const strategyRow = strategyCard(page, "ETH", state);
    await assertVisible(strategyRow, "created strategy row");
    const cardConsistencyWritesBefore = state.mutations.length;
    await assertUnifiedPairCardLayout(page, activeTab, state);
    assert.equal(state.mutations.length, cardConsistencyWritesBefore, "paired card layout checks must not issue writes");
    completed.push("交易/监控卡片：1440×900 与 390×640 共用 320px/8px 网格、卡面、内边距、标题/重点数字层级，监控两腿与详情入口可达且无横向溢出");
    completed.push("监控响应式：600/631/700/701px 双列，320/390px 单列，1440px 四列；长币对、报价/深度无数值裁切，键盘可打开详情");

    assert.equal(await strategyRow.getAttribute("data-status"), "running", "strategy card keeps its status data attribute");
    for (const label of ["查看策略详情", "编辑策略", "删除策略", "置顶策略", "一键开仓", "一键清仓"]) {
      assert.equal(await strategyRow.getByRole("button", { name: label, exact: true }).count(), 1,
        `strategy card should expose ${label}`);
    }
    assert.deepEqual(
      await strategyRow.locator(".strategy-card__actions button").evaluateAll((buttons) => buttons.map((button) => button.getAttribute("aria-label") || button.textContent?.trim())),
      ["一键开仓", "一键清仓"],
      "strategy card footer actions should follow open, close, round order",
    );
    const cardText = () => strategyRow.textContent();
    assert.equal(await strategyRow.locator('[data-field="open-spread"]').textContent(), "1.23%", "card should display the opening percentage");
    assert.equal(await strategyRow.locator('[data-field="close-spread"]').textContent(), "0.88%", "card should display the closing percentage");
    assert.match(await cardText(), /0\.12(?!%)/, "card should display the mocked premium-index percentage value without a unit");
    assert.match(await cardText(), /-0\.07(?!%)/, "card should display the mocked premium-index percentage value without a unit");
    assert.deepEqual(await strategyMetricRow(strategyRow, "实时费率").locator("dd span").allTextContents(), ["+0.04%", "-0.08%"], "funding rates retain A/B order");
    assert.match(await strategyMetricRow(strategyRow, "费率结算").locator("dd").textContent(), /^\d{2}:\d{2}:\d{2} \/ \d{2}:\d{2}:\d{2}$/, "future settlement times should display two countdowns");
    assert.match(await strategyMetricRow(strategyRow, "仓位限额(U)").locator("dt").getAttribute("data-hint"), /逐腿仓位限额/, "notional tooltip preserves per-leg semantics");
    assert.match(await cardText(), /200/, "card should display the mocked two-leg amount");
    assert.match(await cardText(), /MMR[^\n]*--/, "legacy API fixtures do not confirm a position snapshot");
    assert.match(await cardText(), /ADL[^\n]*--/, "legacy API fixtures do not confirm a position snapshot");
    await assertCombinedPnl(page, state, "ETH");
    await assertRiskCard(page, state, state.hedgings.find((record) => record.name === "ETH"));
    completed.push("风险卡片：MMR 单位、过期腿、原生 ADL 刻度、未截断账户风险率与强平距离只读展示");
    const cardTypography = await strategyRow.evaluate((card) => {
      const amount = card.querySelector('[data-field="position-quantities"] dd');
      const value = amount.querySelector("span");
      const label = card.querySelector('[data-field="position-quantities"] dt');
      return {
        valueSize: getComputedStyle(value).fontSize,
        amountSize: getComputedStyle(amount).fontSize,
        valueColor: getComputedStyle(value).color,
        amountColor: getComputedStyle(amount).color,
        labelSize: getComputedStyle(label).fontSize,
        groups: card.querySelectorAll(".strategy-card__metric-group").length,
      };
    });
    assert.equal(cardTypography.valueSize, cardTypography.amountSize, "generic list styles must not shrink nested financial values");
    assert.equal(cardTypography.valueColor, cardTypography.amountColor, "generic list styles must not mute nested financial values");
    assert.equal(cardTypography.valueSize, "13px", "position values use the compact card inline type size");
    assert.equal(cardTypography.groups, 4, "execution, index, funding and risk data should remain grouped");

    const cardWritesBeforeLocalActions = state.mutations.length;
    await strategyRow.getByRole("button", { name: "置顶策略", exact: true }).click();
    assert.equal(await strategyRow.getByRole("button", { name: "取消置顶", exact: true }).count(), 1,
      "pinning a card should only change the local button label");
    assert.equal(state.mutations.length, cardWritesBeforeLocalActions, "pinning a card must not write to the API");
    await strategyRow.getByRole("button", { name: "取消置顶", exact: true }).click();
    assert.equal(await strategyRow.getByRole("button", { name: "置顶策略", exact: true }).count(), 1,
      "unpinning a card should restore the local button label");
    assert.equal(state.mutations.length, cardWritesBeforeLocalActions, "unpinning a card must not write to the API");

    const cardEditor = page.locator(".strategy-editor-form");
    await strategyRow.getByRole("button", { name: "编辑策略", exact: true }).click();
    await assertVisible(cardEditor, "strategy card editor action");
    assert.equal(await cardEditor.locator("input[name=max_position_notional]").inputValue(), "200",
      "card edit should preserve the mocked position limit");
    assert.equal(await cardEditor.locator("input[name=min_order_notional]").inputValue(), "12",
      "card edit should preserve the configured single-order minimum");
    assert.equal(await cardEditor.locator("input[name=max_order_notional]").inputValue(), "100",
      "card edit should preserve the configured single-order maximum");
    await page.locator(".config-form--editor .workspace-modal__actions").getByRole("button", { name: "取消", exact: true }).click();
    await cardEditor.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
    await strategyRow.getByRole("button", { name: "修改仓位限额", exact: true }).click();
    await assertVisible(cardEditor, "修改仓位限额 editor action");
    assert.equal(await cardEditor.locator("input[name=min_order_notional]").inputValue(), "12",
      "editor should refill the configured single-order minimum");
    assert.equal(await cardEditor.locator("input[name=max_order_notional]").inputValue(), "100",
      "editor should refill the configured single-order maximum");
    assert.equal(await cardEditor.locator("input[name=max_position_notional]").inputValue(), "200",
      "editor should preserve the mocked position limit");
    assert.equal(state.mutations.length, cardWritesBeforeLocalActions, "editing the position limit must not write immediately");
    await page.locator(".config-form--editor .workspace-modal__actions").getByRole("button", { name: "取消", exact: true }).click();
    await cardEditor.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });

    await openStrategyCard(page, strategyRow);
    const strategyCardDetail = page.locator(".strategy-detail");
    await assertVisible(strategyCardDetail, "strategy detail from title button");
    const detailOrderRange = strategyCardDetail.locator("dt").filter({ hasText: "下单范围" }).locator("..");
    assert.equal(await detailOrderRange.locator("dd").textContent(), "12–100", "strategy detail should show the configured single-order range");
    assert.match(await detailOrderRange.getAttribute("title"), /每腿参考金额/);
    await strategyCardDetail.getByRole("button", { name: "关闭", exact: true }).click();
    await strategyRow.locator('[data-field="position-notional"] dd').click();
    await assertVisible(strategyCardDetail, "strategy detail from card body");
    await strategyCardDetail.getByRole("button", { name: "关闭", exact: true }).click();

    const explanationButton = strategyRow.getByRole("button", { name: "卡片数据说明", exact: true });
    await explanationButton.click();
    const extra = page.locator(".strategy-card__extra:visible").last();
    await assertVisible(extra, "strategy extra metrics before missing-position check");
    const restoredPnl = await extra.locator('[data-field="combined-pnl"] dd').textContent();
    const cardRecord = state.hedgings[0];
    state.hedgings = state.hedgings.map((record) => record.hedging.id === cardRecord.hedging.id
      ? {
        ...record,
        latest_episode: null,
        metrics: record.metrics.map((value, index) => index === 5 ? null : value),
        short: { ...record.short, position: null },
      }
      : record);
    broadcast(state);
    await page.waitForFunction(() => /--/.test(document.querySelector("article.strat-row.strategy-card")?.textContent || ""),
      { timeout: DEFAULT_TIMEOUT });
    assert.match(await cardText(), /--/, "card should show a placeholder when position data is unavailable");
    state.hedgings = [cardRecord];
    broadcast(state);
    await page.waitForFunction((value) => document.querySelector('.ant-popover:not(.ant-popover-hidden) [data-field="combined-pnl"] dd')?.textContent === value,
      restoredPnl, { timeout: DEFAULT_TIMEOUT });
    await explanationButton.click();
    await page.locator(".ant-popover").filter({ has: page.locator(".strategy-card__extra") }).waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });

    // Populate the existing mock API, not the DOM or any real strategy account.
    const savedStrategies = state.hedgings;
    const densityWritesBefore = state.mutations.length;
    state.hedgings = Array.from({ length: 16 }, (_, index) => ({
      ...savedStrategies[0],
      name: `Density ${index + 1}`,
      hedging: { ...savedStrategies[0].hedging, id: `density-${index + 1}` },
      execution_diagnostic: null,
    }));
    await switchMainTab(page, "监控", "交易");
    await switchMainTab(page, "交易", "监控");
    await page.waitForFunction(() => document.querySelectorAll(".strategy-card").length === 16);
    for (const [width, height] of [[320, 888], [390, 888], [1066, 888], [1514, 768], [1366, 768], [1920, 900]]) {
      await page.setViewportSize({ width, height });
      const layout = await page.locator(".arbitern-hedging-list").evaluate((list) => {
        const panel = list.closest(".workspace-page");
        panel.scrollTop = 0;
        const items = [...list.children];
        const cards = items.map((item) => item.querySelector(".strategy-card")).filter(Boolean);
        const rects = items.map((item) => item.getBoundingClientRect());
        const columns = rects.filter((rect) => Math.abs(rect.top - rects[0].top) < 1).length;
        const rowTops = rects.reduce((tops, rect) => tops.some((top) => Math.abs(top - rect.top) < 1) ? tops : [...tops, rect.top], []);
        const secondRow = rowTops[1] == null ? [] : rects.filter((rect) => Math.abs(rect.top - rowTops[1]) < 1);
        const listStyle = getComputedStyle(list);
        const columnGap = Number.parseFloat(listStyle.columnGap) || 0;
        return {
          count: cards.length,
          columns,
          listWidth: list.getBoundingClientRect().width,
          columnGap,
          minCardWidth: Math.min(...rects.map((rect) => rect.width)),
          cardHeight: rects[0].height,
          firstTop: rects[0].top,
          firstRowBottom: Math.max(...rects.slice(0, columns).map((rect) => rect.bottom)),
          secondRowBottom: secondRow.length ? Math.max(...secondRow.map((rect) => rect.bottom)) : null,
          visibleTop: panel.getBoundingClientRect().top,
          visibleBottom: Math.min(window.innerHeight, panel.getBoundingClientRect().bottom),
          metricCounts: cards.map((card) => card.querySelectorAll(".strategy-card__metrics dt").length),
          overflow: items.some((item) => item.scrollWidth > item.clientWidth)
            || cards.some((card) => card.scrollWidth > card.clientWidth),
          listOverflow: list.scrollWidth > list.clientWidth,
        };
      });
      assert.equal(layout.count, 16, "density changes must retain every strategy card");
      const expectedColumns = width <= 700
        ? 1
        : Math.max(1, Math.floor((layout.listWidth + layout.columnGap) / (260 + layout.columnGap)));
      assert.equal(layout.columns, expectedColumns, `${width}px strategy grid should use the 260px minimum`);
      assert(layout.minCardWidth >= 260, `${width}px strategy cards must keep their 260px minimum: ${JSON.stringify(layout)}`);
      assert.equal(layout.overflow || layout.listOverflow, false, `${width}px strategy cards must not overflow`);
      assert(layout.metricCounts.every((count) => count === 14), "cards retain the 14 Astro primary rows; PnL is in the menu and funding periods have their own row");
      assert(layout.firstTop >= layout.visibleTop && layout.firstRowBottom <= layout.visibleBottom,
        `${width}×${height} must show a complete card including its actions: ${JSON.stringify(layout)}`);
      cardLayouts.push({ width, height, ...layout });
      await assertNoHorizontalOverflow(page, `${width}px compact strategy grid`);
      await page.screenshot({ path: `/tmp/arbitern-trading-density-${width}.png`, fullPage: false });
    }
    state.hedgings = savedStrategies;
    await page.setViewportSize({ width: 1440, height: 900 });
    await switchMainTab(page, "监控", "交易");
    await switchMainTab(page, "交易", "监控");
    await assertVisible(strategyRow, "restored strategy after density check");
    assert.equal(state.mutations.length, densityWritesBefore, "density checks must not write strategies");
    completed.push("Astro 卡片：14 项主指标、说明弹层 5 项额外指标与交易轮次入口，当前/条件百分比与 R 徽标，260px 最小宽度、13px 指标与 110% 缩放无文字/工具越界，完整卡片及操作可见");

    await page.screenshot({ path: "/tmp/arbitern-tabs-trading.png", fullPage: true });
    const strategyFilterGroup = page.getByRole("group", { name: "策略状态筛选", exact: true });
    const strategySearch = page.getByRole("searchbox", { name: "搜索策略", exact: true });
    const filterWritesBefore = state.mutations.length;
    await strategySearch.fill("does-not-exist");
    await assertVisible(page.getByText("没有匹配策略", { exact: true }), "empty strategy search result");
    assert.equal(await strategyRow.count(), 0, "a non-matching strategy search should hide all strategy rows");
    await strategySearch.fill("");
    await assertVisible(strategyRow, "cleared strategy search result");

    const runningFilter = strategyFilterGroup.getByRole("button", { name: "运行", exact: true });
    const disabledFilter = strategyFilterGroup.getByRole("button", { name: "停用", exact: true });
    await runningFilter.click();
    await assertVisible(strategyRow, "running strategy filter result");
    updateMockHedging(state, "hedge-1", { hedging: { status: "disabled" } });
    await disabledFilter.click();
    await assertVisible(strategyRow.and(page.locator('[data-status="disabled"]')), "disabled strategy filter result");
    assert.equal(await strategyRow.getAttribute("data-status"), "disabled", "disabled filter should return the disabled strategy");
    updateMockHedging(state, "hedge-1", { hedging: { status: "running" } });
    await runningFilter.click();
    await assertVisible(strategyRow.and(page.locator('[data-status="running"]')), "restored running strategy filter result");
    assert.equal(await strategyRow.getAttribute("data-status"), "running", "running filter should return the running strategy");
    await strategyFilterGroup.getByRole("button", { name: "全部", exact: true }).click();
    await assertVisible(strategyRow, "restored all strategy filter result");
    assert.equal(state.mutations.length, filterWritesBefore, "strategy search and status filters must not issue write requests");
    completed.push("策略搜索与状态筛选：不匹配显示空态、清空恢复，运行/停用按 API 筛选且不写入");
    const rowDiagnostic = strategyRow.locator(".strategy-card__diagnostic, .strat-row__diagnostic");
    await assertVisible(rowDiagnostic, "missing-cash diagnostic in strategy list");
    assert.match(await rowDiagnostic.textContent(), /缺少结算\/计价币可用余额/);
    await openStrategyCard(page, strategyRow);
    const strategyDetail = page.locator(".strategy-detail");
    await assertVisible(strategyDetail, "strategy detail");
    const savedLongLeverage = state.hedgings[0].execution.long_leverage;
    state.hedgings[0].execution.long_leverage = 1.25;
    broadcast(state);
    await assertVisible(strategyDetail.getByText(/杠杆 1\.25×/), "fractional configured leverage in strategy detail");
    const legacyEditorLeverageGets = state.leverageRequests.length;
    const legacyEditorMutations = state.mutations.length;
    await strategyDetail.getByRole("button", { name: "编辑" }).click();
    const legacyEditor = page.locator(".strategy-editor-form");
    await assertVisible(legacyEditor, "legacy fractional leverage editor");
    await waitForLeverageGets(state, legacyEditorLeverageGets + 2, "legacy editor exchange leverage limits");
    const legacyLongLeverage = legacyEditor.locator("input[name=long_leverage]");
    const legacyLongPicker = legacyEditor.getByRole("combobox", { name: "A 腿杠杆", exact: true });
    assert.equal(await legacyLongLeverage.inputValue(), "1.25", "legacy fractional leverage must remain readable in the editor");
    await legacyLongPicker.click();
    await legacyLongPicker.fill("1.25");
    assert.equal(await page.getByRole("option", { name: "1.25×", exact: true }).count(), 0, "legacy editor must not offer the old fractional value");
    assert.equal(await page.locator('.ant-select-item-option[title="1.25×"]:visible').count(), 0, "legacy editor must not render the old fractional option");
    await legacyLongPicker.press("Enter");
    assert.equal(await legacyLongLeverage.inputValue(), "1.25", "an old fractional value must not be changed by an unavailable search");
    assert.equal(state.mutations.length, legacyEditorMutations, "editing a legacy fractional value must not submit a write");
    await legacyLongPicker.press("Escape");
    await selectLeverage(page, legacyEditor, "A 腿杠杆", 1);
    assert.equal(await legacyLongLeverage.inputValue(), "1", "legacy editor should require an integer selection before saving");
    await page.locator(".config-form--editor .workspace-modal__actions").getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(state.mutations.length, legacyEditorMutations, "cancelling a legacy fractional edit must not write");
    assert.equal(String(state.hedgings[0].execution.long_leverage), "1.25", "cancelling must preserve the stored legacy fractional value");
    state.hedgings[0].execution.long_leverage = savedLongLeverage;
    broadcast(state);
    const detailDiagnostic = strategyDetail.locator(".execution-diagnostic");
    await assertVisible(detailDiagnostic, "missing-cash diagnostic in strategy detail");
    assert.match(await detailDiagnostic.textContent(), /缺少结算\/计价币可用余额/);

    // Execution diagnostics are live read state: internal pair-lock state
    // disappears from both views, actionable blockers remain visible, and
    // disabled strategies never surface an expired one.
    updateMockHedging(state, "hedge-1", {
      execution_diagnostic: {
        code: "pair-lock-busy",
        message: "交易组合正在执行或修复，等待组合锁释放。",
      },
    });
    await rowDiagnostic.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
    await detailDiagnostic.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });

    updateMockHedging(state, "hedge-1", {
      execution_diagnostic: {
        code: "opening-amount-below-minimum",
        message: "本批两腿金额 5.99488，低于双腿最低开仓金额 10.05024（含最小数量、minNotional 和共同步长），未下单。",
      },
    });
    await assertVisible(rowDiagnostic, "batch-too-small diagnostic in strategy list");
    assert.match(await rowDiagnostic.textContent(), /双腿最低开仓金额 10\.05024/);
    await assertVisible(detailDiagnostic, "batch-too-small diagnostic in strategy detail");
    assert.match(await detailDiagnostic.textContent(), /双腿最低开仓金额 10\.05024/);
    await page.screenshot({ path: DIAGNOSTIC_SCREENSHOT_PATH, fullPage: false });

    updateMockHedging(state, "hedge-1", {
      hedging: { status: "disabled" },
    });
    await rowDiagnostic.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
    await detailDiagnostic.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
    await assertVisible(strategyDetail.getByText("交易所分钟历史 · 最近 24 小时"), "disabled minute history source");
    await assertVisible(strategyDetail.locator(".opportunity-chart__legend output").filter({ hasText: "123.45" }), "disabled REST price A");
    assert.equal(state.minuteRequests.length, 2, "disabled detail reads each leg exactly once");
    const minuteChart = strategyDetail.locator(".spread-line-chart");
    await assertVisible(minuteChart, "disabled detail renders minute price lines without BBO samples");
    assert.equal(await strategyDetail.locator('[data-series="spread"] output').textContent(), "暂无", "minute OHLC must not manufacture executable spread");
    await strategyDetail.getByRole("button", { name: "5分", exact: true }).click();
    broadcast(state);
    await page.waitForTimeout(300);
    assert.equal(state.minuteRequests.length, 2, "period change and WS do not refetch minutes");
    await page.screenshot({ path: "/tmp/arbitern-minute-history-mock.png", fullPage: false });
    await strategyDetail.getByRole("button", { name: "关闭", exact: true }).click();
    await openStrategyCard(page, strategyRow);
    await assertVisible(strategyDetail.locator(".opportunity-chart__legend output").filter({ hasText: "123.45" }), "reopened disabled REST price A");
    assert.equal(state.minuteRequests.length, 4, "reopening disabled detail obtains two fresh snapshots");
    assert.deepEqual(state.minuteRequests.slice(0, 2).map(({ market, pair }) => ({ market, pair })).sort((a,b) => a.market.localeCompare(b.market)), [
      { market: "binance-futures", pair: "ETHUSDT" }, { market: "okx-futures", pair: "ETH-USDT-SWAP" },
    ]);
    completed.push("停用策略分钟历史：两腿各读取一次、绘制价格、不伪造 BBO 价差，周期与实时更新不重新拉取");
    // The detail view keeps the summary and controls fixed while its desktop
    // analysis area fits the three chart panes without a body scrollbar.
    for (const { width, height, zoom } of [
      { width: 1366, height: 900, zoom: 1 },
      { width: 796, height: 884, zoom: 1 },
      { width: 1280, height: 800, zoom: 1.1 },
    ]) {
      await page.setViewportSize({ width, height });
      await setCssZoom(page, zoom);
      await assertStrategyDetailLayout(page, strategyDetail, `${width}×${height} at ${zoom * 100}% strategy detail`);
      await assertNoHorizontalOverflow(page, `${width}×${height} at ${zoom * 100}% strategy detail`);
      await page.screenshot({ path: `/tmp/arbitern-strategy-detail-${width}-${zoom * 100}.png`, fullPage: false });
    }
    await setCssZoom(page, 1);
    await page.setViewportSize({ width: 1440, height: 900 });

    const liveValues = strategyDetail.locator(".strategy-detail__live-values");
    assert.deepEqual(await liveValues.locator("strong").allTextContents(), ["+1.23%", "+0.88%"],
      "strategy detail must read current open/close values from metrics[0]/metrics[3]");

    const analysis = strategyDetail.locator(".strategy-detail__analysis");
    const analysisTabs = analysis.locator(".strategy-detail__tabs");
    await assertVisible(analysisTabs, "strategy detail analysis tabs");
    const analysisTab = (label) => analysisTabs.locator(".ant-segmented-item").filter({ hasText: label }).first();
    await assertVisible(analysisTab("价格与价差"), "strategy detail chart tab");
    await assertVisible(analysis.locator(".spread-line-chart"), "strategy detail chart before adjustment tab");
    const adjustmentReadsBeforeTab = state.adjustmentRequests.length;
    await analysisTab("调仓记录").click();
    await waitForAdjustmentRequests(state, adjustmentReadsBeforeTab + 1, "strategy detail adjustment tab");
    assert.deepEqual(state.adjustmentRequests.at(-1), {
      path: "/api/v1/hedgings/hedge-1/adjustments",
      query: { limit: "20" },
    }, "adjustment tab should read only the selected hedging scope");
    assert.equal(await analysis.locator(".spread-line-chart").count(), 0, "adjustment tab should unmount the chart");
    await analysisTab("价格与价差").click();
    await assertVisible(analysis.locator(".spread-line-chart"), "strategy detail chart after adjustment tab");
    assert.equal(state.adjustmentRequests.length, adjustmentReadsBeforeTab + 1,
      "returning to the chart tab should not refetch adjustments");

    // On narrow screens the card remains the reachable entry point. The modal
    // itself must close cleanly before the underlying entry is checked.
    await strategyDetail.getByRole("button", { name: "关闭", exact: true }).click();
    for (const width of [390, 320]) {
      await page.setViewportSize({ width, height: 844 });
      await assertNoHorizontalOverflow(page, `${width}px strategy detail entry`);
      const entry = strategyRow.getByRole("button", { name: "查看策略详情", exact: true });
      await assertVisible(entry, `${width}px strategy detail entry`);
      const entryBounds = await entry.evaluate((button) => {
        const card = button.closest(".strategy-card");
        const rect = button.getBoundingClientRect();
        const cardRect = card?.getBoundingClientRect();
        return cardRect ? { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom,
          cardLeft: cardRect.left, cardRight: cardRect.right, cardTop: cardRect.top, cardBottom: cardRect.bottom } : null;
      });
      assert(entryBounds && entryBounds.left >= entryBounds.cardLeft - 2 && entryBounds.right <= entryBounds.cardRight + 2
        && entryBounds.top >= entryBounds.cardTop - 2 && entryBounds.bottom <= entryBounds.cardBottom + 2,
      `${width}px strategy detail entry must stay inside its card: ${JSON.stringify(entryBounds)}`);
    }
    await page.setViewportSize({ width: 1440, height: 900 });
    await openStrategyCard(page, strategyRow);
    await assertVisible(strategyDetail, "strategy detail after responsive entry checks");
    completed.push("策略详情布局：1366×900 与 1280×800/110% 无正文纵向溢出，三轨图与底部操作可见；调仓记录按页签按需读取，390/320px 入口无裁切/横向溢出");
    completed.push("策略执行诊断：缺失余额与批次过小在列表/详情显示，恢复和停用隐藏");
    updateMockHedging(state, "hedge-1", { hedging: { status: "running" }, execution_diagnostic: null });

    const beforeClose = state.mutations.length;
    const closeExecutionBefore = { ...state.hedgings.find((record) => record.hedging.id === "hedge-1").execution };
    page.once("dialog", async (dialog) => {
      assert.match(dialog.message(), /目标清零.*只减仓.*IOC/);
      await dialog.accept();
    });
    await strategyDetail.getByRole("button", { name: "平仓", exact: true }).click();
    const closeMutation = await waitForMutation(
      state,
      (item) => item.method === "POST"
        && item.url === "/api/v1/hedgings/hedge-1/close",
      "one-click pair close",
    );
    assert.equal(closeMutation.body, null, "manual close must not submit strategy configuration");
    assert.equal(state.mutations.length, beforeClose + 1, "one-click close should make one bodyless POST");
    const closedRecord = state.hedgings.find((record) => record.hedging.id === "hedge-1");
    assert.equal(closedRecord.hedging.status, "reduce-only");
    assert.equal(closedRecord.hedging.quantity, 0);
    assert.deepEqual(closedRecord.execution, closeExecutionBefore, "closing must preserve the saved execution settings");
    await strategyDetail.locator('.strategy-status[data-status="reduce-only"]').waitFor({ state: "visible" });
    completed.push("策略一键清仓：详情确认后单次调用无 body 的 /close，进入只减仓并保留配置");

    state.previewDelayMs = 900;
    const previewGetsBeforeEditorOpen = state.previewGetCount;
    const leverageGetsBeforeEditorOpen = state.leverageRequests.length;
    await strategyDetail.getByRole("button", { name: "编辑" }).click();
    const editor = page.locator(".strategy-editor-form");
    await assertVisible(editor, "strategy editor");
    const editorStatus = editor.getByRole("switch", { name: "策略启用", exact: true });
    const editorReduceOnly = editor.getByRole("checkbox", { name: "只减仓", exact: true });
    assert.equal(await editorStatus.isChecked(), true, "reduce-only strategy should keep the editor switch enabled");
    assert.equal(await editorReduceOnly.isChecked(), true, "reduce-only strategy should keep the checkbox selected while editing");
    const editorLongLeverage = editor.locator("input[name=long_leverage]");
    const editorShortLeverage = editor.locator("input[name=short_leverage]");
    await waitForLeverageGets(state, leverageGetsBeforeEditorOpen + 2, "editor exchange leverage limits");
    assert.equal(state.leverageRequests.length, leverageGetsBeforeEditorOpen + 2, "opening an editor should make one leverage read per leg");
    assert.equal(await editorLongLeverage.inputValue(), "1", "editor should restore A leverage");
    assert.equal(await editorShortLeverage.inputValue(), "10", "editor should restore B leverage");
    const originalLong = (await editorLegPair(editor, "long").textContent()).trim();
    const originalShort = (await editorLegPair(editor, "short").textContent()).trim();
    await waitForPreviewGets(state, previewGetsBeforeEditorOpen + 1, "editor pair minimum read");
    assert.equal(state.previewGetCount, previewGetsBeforeEditorOpen + 1, "opening an editor should make exactly one pair minimum request");
    const beforeDraftSwap = state.mutations.length;
    const editorPreview = editor.getByRole("status", { name: "交易所最低开仓金额" });
    state.previewDelayMs = 0;
    state.previewUnavailable = true;
    const previewGetsBeforeFailedSwap = state.previewGetCount;
    await editor.locator(".hedging-pair-swap").click();
    assert.equal(await editorLongLeverage.inputValue(), "10", "draft swap should carry B leverage into A");
    assert.equal(await editorShortLeverage.inputValue(), "1", "draft swap should carry A leverage into B");
    await waitForPreviewGets(state, previewGetsBeforeFailedSwap + 1, "swapped editor pair minimum read");
    assert.equal(state.previewGetCount, previewGetsBeforeFailedSwap + 1, "swapping an editor should make exactly one pair minimum request");
    await assertVisible(editorPreview.getByText(/获取失败|重新打开|不可用/), "swapped draft with no data must not inherit the previous direction's reference");
    assert.doesNotMatch(await editorPreview.textContent(), /10\.05024/);
    await page.waitForTimeout(1_000);
    assert.doesNotMatch(await editorPreview.textContent(), /10\.05024/, "late original-pair response must not overwrite the failed swap");
    state.previewUnavailable = false;
    await page.locator(".config-form--editor .workspace-modal__actions").getByRole("button", { name: "取消", exact: true }).click();
    await editor.waitFor({ state: "hidden" });

    const previewGetsBeforeEditorReopen = state.previewGetCount;
    const leverageGetsBeforeEditorReopen = state.leverageRequests.length;
    await strategyDetail.getByRole("button", { name: "编辑" }).click();
    const editorAfterFailure = page.locator(".strategy-editor-form");
    await assertVisible(editorAfterFailure, "reopened strategy editor");
    const editorAfterFailureLongLeverage = editorAfterFailure.locator("input[name=long_leverage]");
    const editorAfterFailureShortLeverage = editorAfterFailure.locator("input[name=short_leverage]");
    await waitForLeverageGets(state, leverageGetsBeforeEditorReopen + 2, "reopened editor exchange leverage limits");
    assert.equal(state.leverageRequests.length, leverageGetsBeforeEditorReopen + 2, "reopening an editor should make one leverage read per leg");
    assert.equal(await editorAfterFailureLongLeverage.inputValue(), "1", "cancelled leverage swap should restore A");
    assert.equal(await editorAfterFailureShortLeverage.inputValue(), "10", "cancelled leverage swap should restore B");
    await waitForPreviewGets(state, previewGetsBeforeEditorReopen + 1, "reopened editor pair minimum read");
    assert.equal(state.previewGetCount, previewGetsBeforeEditorReopen + 1, "reopening an editor should make exactly one pair minimum request");
    const editorPreviewAfterFailure = editorAfterFailure.getByRole("status", { name: "交易所最低开仓金额" });
    await assertVisible(editorPreviewAfterFailure.getByText(/逐腿限额最低 10\.05024 计价币；下单金额按实时盘口和交易所限制自动定量/), "reopened editor restores the original estimate");
    const previewGetsBeforeSuccessfulSwap = state.previewGetCount;
    await editorAfterFailure.locator(".hedging-pair-swap").click();
    assert.equal(await editorAfterFailureLongLeverage.inputValue(), "10", "successful draft swap should carry B leverage into A");
    assert.equal(await editorAfterFailureShortLeverage.inputValue(), "1", "successful draft swap should carry A leverage into B");
    await waitForPreviewGets(state, previewGetsBeforeSuccessfulSwap + 1, "successful swapped editor pair minimum read");
    assert.equal(state.previewGetCount, previewGetsBeforeSuccessfulSwap + 1, "a successful editor swap should make exactly one pair minimum request");
    assert.deepEqual(state.previewRequests[state.previewRequests.length - 1], {
      long_market: "okx-futures",
      long_pair: "ETH-USDT-SWAP",
      short_market: "binance-futures",
      short_pair: "ETHUSDT",
    }, "swapping legs should reverse the pair minimum request parameters");
    await assertVisible(editorPreviewAfterFailure.getByText(/逐腿限额最低 10\.05024 计价币；下单金额按实时盘口和交易所限制自动定量/), "swapped draft direction refreshes the pair minimum");
    assert.equal((await editorLegPair(editorAfterFailure, "long").textContent()).trim(), originalShort, "draft swap should move B into A");
    assert.equal((await editorLegPair(editorAfterFailure, "short").textContent()).trim(), originalLong, "draft swap should move A into B");
    assert.equal(state.mutations.length, beforeDraftSwap, "swapping legs in editor should not write immediately");
    await assertNoCustomStrategyName(editorAfterFailure);
    await page.locator(".config-form--editor .workspace-modal__actions").getByRole("button", { name: "取消", exact: true }).click();
    const afterDraftSwapAndCancel = state.mutations.length;
    assert.equal(afterDraftSwapAndCancel, beforeDraftSwap, "cancelling swapped strategy draft should not write");
    completed.push("策略互换只修改草稿；取消不保存");

    // Re-open to prove the cancelled draft did not alter saved state, then save
    // the swap together in one stable-ID PUT.
    await strategyDetail.getByRole("button", { name: "编辑" }).click();
    const editorAfterCancel = page.locator(".strategy-editor-form");
    await assertNoCustomStrategyName(editorAfterCancel);
    assert.equal((await editorLegPair(editorAfterCancel, "long").textContent()).trim(), originalLong);
    assert.equal((await editorLegPair(editorAfterCancel, "short").textContent()).trim(), originalShort);
    await assertNoCustomStrategyName(editorAfterCancel);
    await editorAfterCancel.locator(".hedging-pair-swap").click();
    const beforeStrategyUpdate = state.mutations.length;
    await page.locator(".config-form--editor .workspace-modal__actions").getByRole("button", { name: "保存修改", exact: true }).click();
    const strategyUpdate = await waitForMutation(state, (item) => item.method === "PUT" && item.url === "/api/v1/hedgings/hedge-1" && item.body.swap_legs === true, "strategy update");
    const afterStrategyUpdate = state.mutations.length;
    assert.equal(afterStrategyUpdate, beforeStrategyUpdate + 1, "saving generated name and legs should make one PUT");
    assert.equal(strategyUpdate.body.name, "ETH");
    assert.equal(strategyUpdate.body.swap_legs, true);
    assert.equal(String(strategyUpdate.body.long_leverage), "10", "saved swapped A should keep B's leverage");
    assert.equal(String(strategyUpdate.body.short_leverage), "1", "saved swapped B should keep A's leverage");
    assert.equal(state.hedgings[0].hedging.id, "hedge-1", "strategy ID must remain stable after edit");
    assert.equal(String(state.hedgings[0].execution.long_leverage), "10", "saved swapped A leverage should persist");
    assert.equal(String(state.hedgings[0].execution.short_leverage), "1", "saved swapped B leverage should persist");
    assert.equal(state.hedgings[0].hedging.long.pair, originalShort, "saved swap should persist B as the new A leg");
    const savedLegA = strategyDetail.locator('.strategy-leg-summary [data-leg="a"]');
    const savedLegB = strategyDetail.locator('.strategy-leg-summary [data-leg="b"]');
    await assertVisible(savedLegA, "saved swapped A strategy leg");
    await assertVisible(savedLegB, "saved swapped B strategy leg");
    assert.match(await savedLegA.textContent(), new RegExp(`${originalShort}.*OKX`, "s"), "saved A DOM should show the swapped OKX leg");
    assert.match(await savedLegB.textContent(), new RegExp(`${originalLong}.*Binance`, "s"), "saved B DOM should show the swapped Binance leg");
    completed.push("策略保存一次提交名称+换腿，并保持稳定 ID");

    // Ordinary spot has no leverage field or query. A mixed strategy only
    // queries/submits the contract leg, including after an unsaved draft swap.
    await strategyDetail.getByRole("button", { name: "关闭", exact: true }).click();
    const leverageGetsBeforeSpot = state.leverageRequests.length;
    await page.getByRole("button", { name: "添加策略", exact: true }).click();
    const mixedForm = page.locator(".config-form--creator");
    await mixedForm.getByRole("searchbox", { name: "策略币种", exact: true }).fill("BTC");
    await strategyTypeButton(mixedForm, "SS").click();
    await selectMarketOption(page, mixedForm, "A", "Binance · 现货 · BTCUSDT");
    await selectMarketOption(page, mixedForm, "B", "OKX · 现货 · BTC-USDT");
    broadcast(state);
    await page.waitForTimeout(300);
    assert.equal(await mixedForm.locator(".leverage-field").count(), 0, "ordinary spot must not display a leverage field, including a disabled 1x");
    assert.equal(state.leverageRequests.length, leverageGetsBeforeSpot, "a spot/spot draft must not query leverage");

    await strategyTypeButton(mixedForm, "SF").click();
    await selectMarketOption(page, mixedForm, "B", "OKX · 永续合约 · BTC-USDT-SWAP");
    await waitForLeverageGets(state, leverageGetsBeforeSpot + 1, "mixed contract leverage read");
    const mixedLeverage = mixedForm.locator("input[name=short_leverage]");
    await mixedLeverage.waitFor({ state: "attached" });
    assert.equal(await mixedForm.locator("input[name=long_leverage]").count(), 0, "spot A must remain without leverage after B changes to a contract");
    assert.equal(await mixedLeverage.inputValue(), "1", "new contract B must default to 1x");
    await selectLeverage(page, mixedForm, "B 腿杠杆", 5);
    assert.equal(await mixedLeverage.inputValue(), "5", "contract B should use the selected shortcut value");
    await assertNoCustomStrategyName(mixedForm);
    await mixedForm.locator("input[name=max_position_notional]").fill("200");
    broadcast(state);
    await page.waitForTimeout(300);
    assert.equal(state.leverageRequests.length, leverageGetsBeforeSpot + 1, "mixed configuration must read only once for the contract, not per amount edit or snapshot");
    const mixedCreateStart = state.mutations.length;
    await mixedForm.getByRole("button", { name: "创建策略" }).click();
    const mixedCreate = await waitForMutation(state, (item) => item.method === "POST"
      && item.url === "/api/v1/hedgings" && item.body.name === "ETH" && state.mutations.indexOf(item) >= mixedCreateStart, "mixed strategy creation");
    assert.equal(Object.hasOwn(mixedCreate.body, "long_leverage"), false, "spot A must omit leverage entirely from POST");
    assert.equal(mixedCreate.body.short_leverage, 5, "contract B must submit its selected leverage");
    const mixedCard = strategyCard(page, state.hedgings.at(-1).hedging.id, state);
    await assertVisible(mixedCard, "mixed strategy card");
    const mixedFundingRow = strategyMetricRow(mixedCard, "实时费率");
    const mixedSettlementRow = strategyMetricRow(mixedCard, "费率结算");
    assert.equal(await mixedFundingRow.locator('[data-field="funding-0"]').textContent(), "--",
      "spot rate remains unavailable");
    assert.equal(await mixedCard.locator('.strategy-card__funding-delta').count(), 0, "unavailable legs cannot produce a fee difference");
    assert.match((await mixedSettlementRow.locator("dd").textContent()).trim(), /^--\s*\/\s*\d{2}:/);
    assert.match(await mixedFundingRow.locator('[data-field="funding-0"]').getAttribute("data-hint"), /不适用|普通现货/);
    await openStrategyCard(page, mixedCard);
    assert.doesNotMatch(await strategyDetail.locator('.strategy-leg-summary [data-leg="a"]').textContent(), /杠杆|×/, "spot details must not imply a configured contract leverage");

    await strategyDetail.getByRole("button", { name: "编辑" }).click();
    const mixedEditor = page.locator(".strategy-editor-form");
    await waitForLeverageGets(state, leverageGetsBeforeSpot + 2, "mixed editor contract read");
    assert.equal(await mixedEditor.locator("input[name=long_leverage]").count(), 0, "spot editor must not offer A leverage");
    assert.equal(await mixedEditor.locator("input[name=short_leverage]").inputValue(), "5");
    const writesBeforeMixedSwap = state.mutations.length;
    await mixedEditor.locator(".hedging-pair-swap").click();
    await waitForLeverageGets(state, leverageGetsBeforeSpot + 3, "swapped mixed editor contract read");
    assert.equal(await mixedEditor.locator("input[name=long_leverage]").inputValue(), "5", "leverage must follow the contract from B to A");
    assert.equal(await mixedEditor.locator("input[name=short_leverage]").count(), 0, "the swapped spot B must not retain a leverage input");
    await page.locator(".config-form--editor .workspace-modal__actions").getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(state.mutations.length, writesBeforeMixedSwap, "mixed swap and cancel must not write");
    await strategyDetail.getByRole("button", { name: "编辑" }).click();
    await waitForLeverageGets(state, leverageGetsBeforeSpot + 4, "reopened mixed editor contract read");
    assert.equal(await mixedEditor.locator("input[name=long_leverage]").count(), 0);
    await selectLeverage(page, mixedEditor, "B 腿杠杆", 3);
    await page.locator(".config-form--editor .workspace-modal__actions").getByRole("button", { name: "保存修改", exact: true }).click();
    const mixedUpdate = await waitForMutation(state, (item) => item.method === "PUT"
      && item.url === "/api/v1/hedgings/hedge-2", "mixed strategy update");
    assert.equal(Object.hasOwn(mixedUpdate.body, "long_leverage"), false, "spot A must omit leverage entirely from PUT");
    assert.equal(mixedUpdate.body.short_leverage, 3);
    assert.equal(state.leverageRequests.length, leverageGetsBeforeSpot + 4, "each mixed editor opening/swap must read only its one contract");
    completed.push("现货不展示/不请求/不提交杠杆；混合策略只查合约腿，默认 1×，换腿跟随合约且取消不保存");

    // Re-open one fresh draft with a fractional exchange grid without
    // changing the integer-range scenarios above.
    await strategyDetail.getByRole("button", { name: "关闭", exact: true }).click();
    state.fractionalLeverageMode = true;
    const leverageGetsBeforeFractional = state.leverageRequests.length;
    await page.getByRole("button", { name: "添加策略", exact: true }).click();
    const fractionalForm = page.locator(".config-form--creator");
    await assertVisible(fractionalForm, "fractional leverage strategy draft");
    await fractionalForm.getByRole("searchbox", { name: "策略币种", exact: true }).fill("ETH");
    await strategyTypeButton(fractionalForm, "FF").click();
    await selectMarketOption(page, fractionalForm, "A", "Binance · U 本位合约 · ETHUSDT");
    await selectMarketOption(page, fractionalForm, "B", "OKX · 永续合约 · ETH-USDT-SWAP");
    await waitForLeverageGets(state, leverageGetsBeforeFractional + 2, "fractional exchange leverage limits");
    const fractionalLong = fractionalForm.locator("input[name=long_leverage]");
    const fractionalShort = fractionalForm.locator("input[name=short_leverage]");
    assert.equal(await fractionalLong.inputValue(), "1", "fractional A leverage should default to 1x");
    assert.equal(await fractionalShort.inputValue(), "1", "fractional B leverage should default to 1x");
    const fractionalLongPicker = fractionalForm.getByRole("combobox", { name: "A 腿杠杆", exact: true });
    const fractionalMutationsBeforeSearch = state.mutations.length;
    await fractionalLongPicker.click();
    await fractionalLongPicker.fill("1.25");
    assert.equal(await page.getByRole("option", { name: "1.25×", exact: true }).count(), 0, "fractional exchange step must not create a fractional UI option");
    assert.equal(await page.locator('.ant-select-item-option[title="1.25×"]:visible').count(), 0, "fractional exchange step must not render a fractional UI option");
    await fractionalLongPicker.press("Enter");
    assert.equal(await fractionalLong.inputValue(), "1", "searching 1.25x must not change the hidden value");
    assert.equal(state.mutations.length, fractionalMutationsBeforeSearch, "entering 1.25x must not submit the form");
    await fractionalLongPicker.press("Escape");
    await fractionalLongPicker.click();
    await fractionalLongPicker.fill("1.1");
    assert.equal(await page.getByRole("option", { name: "1.1×", exact: true }).count(), 0, "fractional A must not offer an off-grid value");
    assert.equal(await page.locator('.ant-select-item-option[title="1.1×"]:visible').count(), 0, "fractional A must not render an off-grid option");
    await fractionalLongPicker.press("Enter");
    assert.equal(await fractionalLong.inputValue(), "1", "searching 1.1x must not change the hidden value");
    assert.equal(state.mutations.length, fractionalMutationsBeforeSearch, "entering 1.1x must not submit the form");
    await fractionalLongPicker.press("Escape");
    await selectLeverage(page, fractionalForm, "A 腿杠杆", 2);
    assert.equal(await fractionalLong.inputValue(), "2", "fractional exchange range should still allow integer 2x");
    const fractionalQuick = fractionalForm.locator('[aria-label="A 腿常用杠杆"]');
    assert.equal(await leverageShortcut(fractionalQuick, "1").count(), 1, "fractional A should show the legal 1x shortcut");
    assert.equal(await leverageShortcut(fractionalQuick, "2").count(), 1, "fractional A should show the legal 2x shortcut");
    assert.equal(await leverageShortcut(fractionalQuick, "3").count(), 0, "fractional A should hide shortcuts above max");
    await fractionalLongPicker.press("Escape");
    await fractionalForm.screenshot({ path: FRACTIONAL_LEVERAGE_SELECTOR_SCREENSHOT_PATH });
    completed.push("小数交易所范围仍为 1–2×、步长 0.25×；UI 只可选整数 1×/2×，1.25×/1.1×搜索与 Enter 均不提交");

    // Rebind one saved FF strategy to fresh BTC SF legs. This is a single
    // isolated mock workflow: an invalid draft and a cancelled draft never
    // reach the mock write endpoint, while the final rebind sends exact legs.
    await fractionalForm.locator(".workspace-modal__actions").getByRole("button", { name: "取消", exact: true }).click();
    await fractionalForm.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
    state.fractionalLeverageMode = false;
    const editableRow = strategyCard(page, "hedge-1", state);
    await assertVisible(editableRow, "saved strategy for end-to-end editor rebind");
    await openStrategyCard(page, editableRow);
    const compactDetail = page.locator(".strategy-detail");
    await assertVisible(compactDetail, "saved strategy detail before editor rebind");
    const savedBeforeRebind = state.hedgings.find((record) => record.hedging.id === "hedge-1");
    assert(savedBeforeRebind, "saved strategy should exist in isolated mock state");
    const savedIdentity = {
      name: savedBeforeRebind.name,
      long: { ...savedBeforeRebind.hedging.long },
      short: { ...savedBeforeRebind.hedging.short },
      execution: { ...savedBeforeRebind.execution },
      params: [...savedBeforeRebind.hedging.params],
      quantity: savedBeforeRebind.hedging.quantity,
    };
    const initialEditorPreview = state.previewGetCount;
    const initialEditorLeverage = state.leverageRequests.length;
    await compactDetail.getByRole("button", { name: "编辑", exact: true }).click();
    const compactEditor = page.locator(".config-form--editor");
    const compactForm = compactEditor.locator("form.strategy-editor-form");
    await assertVisible(compactEditor, "compact strategy editor");
    await assertVisible(page.locator(".workspace-modal--strategy-form .ant-modal").last(), "strategy form modal shell");
    const compactCoin = compactForm.getByRole("searchbox", { name: "策略币种", exact: true });
    await assertNoCustomStrategyName(compactForm);
    assert.equal(await strategyTypeButton(compactForm, "FF").getAttribute("aria-pressed"), "true", "saved ETH strategy should open as FF");
    await waitForPreviewGets(state, initialEditorPreview + 1, "initial compact editor pair minimum");
    await waitForLeverageGets(state, initialEditorLeverage + 2, "initial compact editor leverage reads");
    for (const width of [1198, 1139, 793]) {
      await page.setViewportSize({ width, height: 888 });
      await assertNoHorizontalOverflow(page, `${width}px filled FF editor`);
      await assertStrategyFormLayout(compactForm, `${width}px enabled compact editor`, true);
      const bodyScroll = await compactEditor.locator(".config-form__body").evaluate((body) => ({
        scrollDelta: Math.max(0, body.scrollHeight - body.clientHeight),
        clientWidth: body.clientWidth,
        scrollWidth: body.scrollWidth,
      }));
      compactEditorScrolls.push({ phase: "ff", width, ...bodyScroll });
      assert(bodyScroll.scrollDelta <= 320, `${width}px filled FF editor body scroll delta should stay within the compact modal budget: ${JSON.stringify(bodyScroll)}`);
      assert(bodyScroll.scrollWidth <= bodyScroll.clientWidth, `${width}px filled FF editor body should not overflow horizontally: ${JSON.stringify(bodyScroll)}`);
      await page.screenshot({ path: `/tmp/arbitern-compact-editor-${width}.png`, fullPage: false });
    }
    await page.setViewportSize({ width: 390, height: 888 });
    await assertNoHorizontalOverflow(page, "390px filled FF editor");
    await page.screenshot({ path: "/tmp/arbitern-compact-editor-390.png", fullPage: false });
    await page.setViewportSize({ width: 1440, height: 900 });

    await strategyTypeButton(compactForm, "SF").click();
    await page.waitForTimeout(350);
    assert.equal(await editorLegPair(compactForm, "long").count(), 0, "FF to SF should clear only the incompatible long leg");
    assert.equal((await editorLegPair(compactForm, "short").textContent()).trim(), savedIdentity.short.pair);
    const catalogBeforeRebind = state.catalogRequests.length;
    await compactCoin.fill("BTC");
    await waitForCatalogRequest(state, (request) => request.search === "BTC" && request.venue === "okx" && request.kind === "spot",
      "spot catalog search for edited strategy", catalogBeforeRebind);
    await waitForCatalogRequest(state, (request) => request.search === "BTC" && request.venue === "binance" && request.kind === "contract",
      "contract catalog search for edited strategy", catalogBeforeRebind);
    await editorLegPair(compactForm, "long").waitFor({ state: "visible" });
    await editorLegPair(compactForm, "short").waitFor({ state: "visible" });
    assert.equal((await editorLegPair(compactForm, "long").textContent()).trim(), "BTC-USDT", "changing the coin should rematch A using its existing OKX venue");
    assert.equal((await editorLegPair(compactForm, "short").textContent()).trim(), "BTCUSDT", "changing the coin should rematch B using its existing Binance venue");

    const writesBeforeInvalidRebind = state.mutations.length;
    await strategyTypeButton(compactForm, "FF").click();
    assert.equal(await compactEditor.getByRole("button", { name: "保存修改", exact: true }).isDisabled(), true,
      "incomplete changed-leg draft must not be saveable");
    await page.waitForTimeout(250);
    assert.equal(state.mutations.length, writesBeforeInvalidRebind, "invalid changed-leg draft must not write");
    await strategyTypeButton(compactForm, "SF").click();
    const rebindLeverageBeforePairs = state.leverageRequests.length;
    const rebindPreviewBeforePairs = state.previewGetCount;
    await selectMarketOption(page, compactForm, "A", "Binance · 现货 · BTCUSDT");
    await assertVisible(compactForm.locator('.strategy-exchange-leg[data-leg="long"] .strategy-default-wallet'), "fresh Binance spot default wallet");
    assert.match(await compactForm.locator('.strategy-exchange-leg[data-leg="long"] .strategy-default-wallet').textContent(), /Mock Binance/, "fresh Binance spot account should auto-bind");
    await selectMarketOption(page, compactForm, "B", "OKX · 永续合约 · BTC-USDT-SWAP");
    await waitForLeverageGets(state, rebindLeverageBeforePairs + 1, "fresh BTC contract leverage read");
    assert.equal(await compactForm.locator("input[name=long_leverage]").count(), 0, "fresh spot long leg must not expose leverage");
    assert.equal(await compactForm.locator("input[name=short_leverage]").inputValue(), "1", "fresh contract leg defaults to 1x");
    assert.match(await compactForm.locator('.strategy-exchange-leg[data-leg="short"] .strategy-default-wallet').textContent(), /Mock OKX/, "fresh OKX contract account should auto-bind");
    await waitForPreviewGets(state, rebindPreviewBeforePairs + 1, "fresh BTC pair minimum read");
    assert.deepEqual(state.previewRequests.at(-1), {
      long_market: "binance-spot", long_pair: "BTCUSDT", short_market: "okx-futures", short_pair: "BTC-USDT-SWAP",
    }, "automatic type and venue rematches must leave the minimum preview bound to the final pair");
    assert.equal(state.leverageRequests.length, rebindLeverageBeforePairs + 1, "fresh identities should make one contract leverage request");

    await assertNoCustomStrategyName(compactForm);
    const writesBeforeCancelRebind = state.mutations.length;
    await compactEditor.getByRole("button", { name: "取消", exact: true }).click();
    await compactEditor.waitFor({ state: "hidden", timeout: DEFAULT_TIMEOUT });
    assert.equal(state.mutations.length, writesBeforeCancelRebind, "cancelling a changed-leg draft must not write");
    assert.equal(state.hedgings[0].name, savedIdentity.name, "cancel must retain the saved strategy name");
    assert.deepEqual(state.hedgings[0].hedging.long, savedIdentity.long, "cancel must retain the saved long leg");
    assert.deepEqual(state.hedgings[0].hedging.short, savedIdentity.short, "cancel must retain the saved short leg");

    const reopenPreviewBefore = state.previewGetCount;
    const reopenLeverageBefore = state.leverageRequests.length;
    await compactDetail.getByRole("button", { name: "编辑", exact: true }).click();
    await assertVisible(compactEditor, "reopened compact strategy editor");
    await waitForPreviewGets(state, reopenPreviewBefore + 1, "reopened compact editor pair minimum");
    await waitForLeverageGets(state, reopenLeverageBefore + 2, "reopened compact editor leverage reads");
    await strategyTypeButton(compactForm, "SF").click();
    await compactCoin.fill("BTC");
    await selectMarketOption(page, compactForm, "A", "Binance · 现货 · BTCUSDT");
    await selectMarketOption(page, compactForm, "B", "OKX · 永续合约 · BTC-USDT-SWAP");
    await waitForLeverageGets(state, reopenLeverageBefore + 3, "reopened fresh BTC contract leverage read");
    await waitForPreviewGets(state, reopenPreviewBefore + 2, "reopened fresh BTC pair minimum read");
    assert.deepEqual(state.leverageRequests.at(-1), {
      market: "okx-futures", pair: "BTC-USDT-SWAP", account: "mock-okx-account",
    }, "reopened editor must load leverage for the final contract and default wallet");
    assert.deepEqual(state.previewRequests.at(-1), {
      long_market: "binance-spot", long_pair: "BTCUSDT", short_market: "okx-futures", short_pair: "BTC-USDT-SWAP",
    }, "reopened editor must preview the final automatically matched pair");
    const compactStatus = compactForm.getByRole("switch", { name: "策略启用", exact: true });
    assert.equal(await compactStatus.isChecked(), true, "saved strategy should reopen enabled");
    await compactStatus.click();
    assert.equal(await compactStatus.isChecked(), false, "editor switch should disable the saved strategy");
    await assertStrategyFormLayout(compactForm, "disabled compact editor", false);

    for (const width of [1198, 1139, 793]) {
      await page.setViewportSize({ width, height: 888 });
      await assertNoHorizontalOverflow(page, `${width}px compact editor`);
      await assertStrategyFormLayout(compactForm, `${width}px disabled compact editor`, false);
      const bodyScroll = await compactEditor.locator(".config-form__body").evaluate((body) => ({
        scrollDelta: Math.max(0, body.scrollHeight - body.clientHeight),
        clientWidth: body.clientWidth,
        scrollWidth: body.scrollWidth,
      }));
      compactEditorScrolls.push({ phase: "sf", width, ...bodyScroll });
      assert(bodyScroll.scrollDelta <= 320, `${width}px compact editor body scroll delta should stay within the compact modal budget: ${JSON.stringify(bodyScroll)}`);
      assert(bodyScroll.scrollWidth <= bodyScroll.clientWidth, `${width}px compact editor body should not overflow horizontally: ${JSON.stringify(bodyScroll)}`);
      await page.screenshot({ path: `/tmp/arbitern-compact-editor-sf-${width}.png`, fullPage: false });
    }
    await page.setViewportSize({ width: 390, height: 888 });
    await assertNoHorizontalOverflow(page, "390px compact editor");
    await page.setViewportSize({ width: 1440, height: 900 });

    const writesBeforeRebind = state.mutations.length;
    await compactEditor.getByRole("button", { name: "保存修改", exact: true }).click();
    const rebindUpdate = await waitForMutation(state, (item) => item.method === "PUT"
      && item.url === "/api/v1/hedgings/hedge-1"
      && item.body.status === "disabled"
      && item.body.long?.pair === "BTCUSDT"
      && item.body.short?.pair === "BTC-USDT-SWAP", "exact BTC strategy rebind");
    assert.equal(state.mutations.length, writesBeforeRebind + 1, "rebind should make one PUT");
    assert.deepEqual(rebindUpdate.body.long, {
      market: "binance-spot", pair: "BTCUSDT", account: "mock-binance-account",
    }, "rebind should submit the exact fresh spot long leg");
    assert.deepEqual(rebindUpdate.body.short, {
      market: "okx-futures", pair: "BTC-USDT-SWAP", account: "mock-okx-account",
    }, "rebind should submit the exact fresh contract short leg");
    assert.equal(Object.hasOwn(rebindUpdate.body, "long_leverage"), false, "rebound spot leg must omit leverage");
    assert.equal(String(rebindUpdate.body.short_leverage), "1", "rebound contract leg must submit default 1x");
    assert.equal(rebindUpdate.body.name, "BTC", "rebind should regenerate the name for the final pair and type");
    assert.equal(rebindUpdate.body.execution_mode, savedIdentity.execution.mode ?? "standard", "editor update should preserve the saved execution mode");
    assert.deepEqual(rebindUpdate.body.params.map(String), savedIdentity.params.map(String), "rebind should preserve current strategy params");
    assert.equal(String(rebindUpdate.body.max_position_notional), String(savedIdentity.execution.max_position_notional),
      "rebind should preserve the position limit");
    assert.equal(String(rebindUpdate.body.slippage_ticks), String(savedIdentity.execution.slippage_ticks),
      "rebind should preserve slippage ticks");
    assert.equal(String(rebindUpdate.body.min_order_notional), String(savedIdentity.execution.min_order_notional),
      "rebind should preserve the configured single-order minimum");
    assert.equal(String(rebindUpdate.body.max_order_notional), String(savedIdentity.execution.max_order_notional),
      "rebind should preserve the configured single-order maximum");
    assert.equal(state.hedgings[0].hedging.id, "hedge-1", "rebind must preserve the stable strategy ID");
    assert.deepEqual(state.hedgings[0].hedging.long, rebindUpdate.body.long, "mock should persist the fresh long leg");
    assert.deepEqual(state.hedgings[0].hedging.short, rebindUpdate.body.short, "mock should persist the fresh short leg");
    assert.equal(Object.hasOwn(state.hedgings[0].execution, "long_leverage"), false, "mock should clear the old spot leverage");
    completed.push("策略编辑端到端：类型/币种变更清空旧腿，非法/取消不写入，账户自动绑定，停用重绑单次精确 PUT、现货不带杠杆且稳定 ID 保留");

    await compactDetail.getByRole("button", { name: "关闭", exact: true }).click();
    state.hedgings = state.hedgings.map((record) => record.hedging.id === "hedge-1"
      ? { ...record, hedging: { ...record.hedging, status: "running" },
          long: { ...record.long, position: { ...record.long.position, quantity: 0.5 } },
          short: { ...record.short, position: { ...record.short.position, quantity: 0.5 } } }
      : record);
    broadcast(state);
    const savedCardExecution = { ...state.hedgings.find((record) => record.hedging.id === "hedge-1").execution };
    const incompleteCloseExecution = {
      ...savedCardExecution,
      max_position_notional: null,
      min_order_notional: null,
      max_order_notional: null,
    };
    updateMockHedging(state, "hedge-1", { execution: incompleteCloseExecution });
    const finalCard = strategyCard(page, "hedge-1", state);
    await assertVisible(finalCard, "final strategy card after editor flow");
    const finalCloseButton = finalCard.getByRole("button", { name: "一键清仓", exact: true });
    await page.waitForFunction((id) => {
      const card = [...document.querySelectorAll(".strategy-card")]
        .find((item) => item.getAttribute("data-hedging-id") === id);
      const button = card?.querySelector('button[aria-label="一键清仓"]');
      return button instanceof HTMLButtonElement && !button.disabled;
    }, "hedge-1", { timeout: DEFAULT_TIMEOUT });
    assert.equal(await finalCloseButton.isEnabled(), true,
      "known nonzero position should keep manual close available without opening notional settings");
    const cardCloseWrites = state.mutations.length;
    page.once("dialog", async (dialog) => {
      assert.match(dialog.message(), /目标清零.*只减仓|平掉.*仓位/);
      await dialog.dismiss();
    });
    await finalCloseButton.click();
    await page.waitForTimeout(250);
    assert.equal(state.mutations.length, cardCloseWrites, "cancelling card close must not write");
    page.once("dialog", async (dialog) => {
      assert.match(dialog.message(), /目标清零.*只减仓|平掉.*仓位/);
      await dialog.accept();
    });
    await finalCloseButton.click();
    const cardCloseMutation = await waitForMutation(
      state,
      (item) => item.method === "POST"
        && item.url === "/api/v1/hedgings/hedge-1/close",
      "one-click close from strategy card",
    );
    assert.equal(cardCloseMutation.body, null, "card close must not send incomplete strategy settings");
    assert.equal(state.mutations.length, cardCloseWrites + 1, "card close should make exactly one bodyless POST");
    const closedCardRecord = state.hedgings.find((record) => record.hedging.id === "hedge-1");
    assert.equal(closedCardRecord.hedging.status, "reduce-only", "card close must enter reduce-only mode");
    assert.equal(closedCardRecord.hedging.quantity, 0, "card close must clear the target quantity");
    assert.deepEqual(closedCardRecord.execution, incompleteCloseExecution,
      "the close command should preserve incomplete opening settings without validating them");
    await page.waitForTimeout(250);
    assert.doesNotMatch(await finalCard.textContent(), /已成交/, "card close must not claim a completed fill");
    updateMockHedging(state, "hedge-1", {
      hedging: { status: "running" },
      execution: savedCardExecution,
    });
    await page.waitForTimeout(250);
    await finalCard.screenshot({ path: STRATEGY_CARD_SCREENSHOT_PATH });
    completed.push("策略卡片操作：置顶本地生效、编辑/金额小编辑打开草稿、取消清仓不写入；不完整开仓金额配置下仍能以无 body 的 /close 清仓");

    await assertFuturesRatioWorkflow(page, state);
    completed.push("FR 策略：表单/卡片/详情统一百分比，未编辑原始阈值精度保留、回归基准转换、0.1–10 持仓价值比例、单笔金额范围、编辑保存与 FR→FF 切换通过 mock 浏览器验收");
    await assertPositionLadderWorkflow(page, state);
    completed.push("仓位阶梯：普通策略创建/编辑的百分比↔bps精确转换、双侧回填、单侧取消、删除最后一档与 null 清除，桌面/320px 无横溢出；FR Astro 拒绝不支持的 stepOpen/stepClose 梯度");
    await assertCopyStrategyWorkflow(page, state);
    completed.push("复制策略：取消零写入、普通/FR 配置与阶梯精度保留、独立停用创建和原策略不变通过");
    await assertSignedSpreadWorkflow(page, state);
    completed.push("普通负价差：加减跨零、百分比/bps换算、负阈值创建与回填、零开仓阈值编辑、清仓阈值次序校验通过");
    await assertAstroImportWorkflow(page, state);
    completed.push("独立 JSON 导入：直接创建、分页精确匹配、十进制精度、失败保留文本/取消零写入、比值策略控制字段与六类型解析通过；桌面与窄屏无溢出");

    await page.waitForTimeout(400);
    await page.screenshot({ path: SCREENSHOT_PATH, fullPage: false });
    assert.equal(externalRequests.length, 0, `non-test network requests were attempted: ${externalRequests.join(", ")}`);
    assert.equal(unexpectedWebsockets.length, 0, `unexpected WebSocket requests were attempted: ${unexpectedWebsockets.join(", ")}`);
    assert.equal(httpErrors.length, 0, `error HTTP responses were observed: ${httpErrors.join(", ")}`);
    assert.equal(failedRequests.length, 0, `failed requests were observed: ${failedRequests.join(", ")}`);
    assert.equal(pageErrors.length, 0, `pageerror events were observed: ${pageErrors.join("\n")}`);

    console.log(JSON.stringify({
      ok: true,
      steps: completed,
      screenshot: SCREENSHOT_PATH,
      strategyCardScreenshot: STRATEGY_CARD_SCREENSHOT_PATH,
      spreadLineDesktopScreenshot: SPREAD_LINE_DESKTOP_SCREENSHOT_PATH,
      spreadLineMobileScreenshot: SPREAD_LINE_MOBILE_SCREENSHOT_PATH,
      positionLadderDesktopScreenshot: POSITION_LADDER_DESKTOP_SCREENSHOT_PATH,
      positionLadderMobileScreenshot: POSITION_LADDER_MOBILE_SCREENSHOT_PATH,
      astroPositionLadderDesktopScreenshot: ASTRO_POSITION_LADDER_DESKTOP_SCREENSHOT_PATH,
      astroPositionLadderMobileScreenshot: ASTRO_POSITION_LADDER_MOBILE_SCREENSHOT_PATH,
      hedgingMetricRequestCount: state.hedgingMetricRequests.length,
      mutationCounts: {
        beforeStrategyPrefill,
        strategyWritesBeforePrefill,
        afterStrategyPrefill,
        beforeDraftSwap,
        afterDraftSwapAndCancel,
        beforeStrategyUpdate,
        afterStrategyUpdate,
        total: state.mutations.length,
      },
      diagnosticScreenshot: DIAGNOSTIC_SCREENSHOT_PATH,
      leverageSelectorScreenshot: LEVERAGE_SELECTOR_SCREENSHOT_PATH,
      leverageSelectorNarrowScreenshot: LEVERAGE_SELECTOR_NARROW_SCREENSHOT_PATH,
      fractionalLeverageSelectorScreenshot: FRACTIONAL_LEVERAGE_SELECTOR_SCREENSHOT_PATH,
      compactEditorScreenshots: [1198, 1139, 793, 390].map((width) => `/tmp/arbitern-compact-editor-${width}.png`),
      compactEditorSfScreenshots: [1198, 1139, 793].map((width) => `/tmp/arbitern-compact-editor-sf-${width}.png`),
      compactEditorScrolls,
      cardLayouts,
      pageErrors,
      httpErrors,
      failedRequests,
      externalRequests,
      unexpectedWebsockets,
      testSettings: {
        playwrightModule: PLAYWRIGHT_MODULE,
        browserPath: TEST_BROWSER_PATH || "Playwright default executable",
      },
      untested: [
        "真实 Rust control API、真实交易所行情/账户和下单链路",
        "已绑定 TOTP 后的登录/验证码校验（本次只验证未绑定时可跳过）",
        "账户设置写入与完整历史图表数据",
      ],
    }, null, 2));
  } catch (error) {
    if (page) {
      try { await page.screenshot({ path: SCREENSHOT_PATH, fullPage: false }); } catch { /* best effort */ }
    }
    console.error(JSON.stringify({
      ok: false,
      error: String(error.stack || error),
      screenshot: SCREENSHOT_PATH,
      pageErrors,
      httpErrors,
      failedRequests,
      externalRequests,
      unexpectedWebsockets,
      mutations: state.mutations,
    }, null, 2));
    process.exitCode = 1;
  } finally {
    await context?.close().catch(() => {});
    await browser?.close().catch(() => {});
    await new Promise((resolve) => server.close(resolve));
  }
}

if (require.main === module) {
  run().catch((error) => {
    console.error(error);
    process.exitCode = 1;
  });
}

module.exports = {
  DEFAULT_TIMEOUT,
  DIST_ROOT,
  MARKETS,
  ACCOUNTS,
  chromium,
  handleApi,
  makeMockState,
  hedgingFromRequest,
  snapshotEvent,
  startStaticServer,
  strategyCard,
};
