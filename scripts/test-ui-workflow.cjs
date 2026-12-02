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
const DEFAULT_TIMEOUT = 8_000;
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
  "long.bid_price",
  "short.ask_price",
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
  const spot = leg.market.endsWith("-spot");
  return {
    id: `${leg.market}:${leg.pair}`,
    market: leg.market,
    name: leg.pair,
    capabilities: {
      trade: { openLong: true, closeLong: true, openShort: !spot, closeShort: !spot },
      settlesFunding: !spot,
      reduceExemptMinNotional: !spot,
      candles: { lastPrice: true, markPrice: !spot, indexPrice: !spot, premiumIndex: !spot },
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
  const ratioStrategy = ratioRequest != null;
  const spotRatio = ratioStrategy && long.market.endsWith("-spot");
  const basePrice = request.long.pair.startsWith("ETH") ? 3_000 : 50_000;
  const hedgePrice = basePrice + (request.short.pair.startsWith("ETH") ? 2 : 100);
  const longSpot = long.market.endsWith("-spot");
  const shortSpot = short.market.endsWith("-spot");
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
      strategy: !ratioStrategy
        ? "spread-threshold-position"
        : spotRatio
          ? "spot-ratio-position"
          : "futures-ratio-position",
      params: ratioStrategy
        ? [maxPosition, ratioRequest.entry_ratio, ratioRequest.exit_ratio, ratioRequest.position_value_ratio, ratioRequest.regression_ratio ?? null]
        : [maxPosition, entry, exit],
      positionLadder: request.position_ladder ?? null,
      createdAt: Date.now(),
    },
    execution: {
      card_options: request.card_options ?? {
        start_time_ms: 0,
        adjustment: null,
        transfer: null,
        disable_hl_reverse_close: false,
        price_alert: null,
        price_alert_only_rise: false,
        greater_price_alert: null,
        less_price_alert: null,
        rate_multiply: "1",
      },
      disable_open: request.disable_open ?? false,
      disable_close: request.disable_close ?? false,
      stop_loss: request.stop_loss ?? null,
      full_to_disable_open: request.full_to_disable_open ?? false,
      stop_after_round: request.stop_after_round ?? false,
      ab_first: request.ab_first ?? null,
      max_position_notional: maxPosition,
      min_order_notional: request.min_order_notional ?? "12",
      max_order_notional: request.max_order_notional ?? "100",
      slippage_ticks: Number(request.slippage_ticks ?? 5),
      mode: request.execution_mode ?? "standard",
      long_leverage: request.long_leverage,
      short_leverage: request.short_leverage,
      mmr_forbid_open: request.mmr_forbid_open ?? "0",
      mmr_force_reduce: request.mmr_force_reduce ?? "0",
      liq_forbid_open: request.liq_forbid_open ?? "0",
      liq_force_reduce: request.liq_force_reduce ?? "0",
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
        liqPrice: longSpot ? null : String(basePrice * 0.9),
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
        liqPrice: shortSpot ? null : String(hedgePrice * 1.1),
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
      longSpot ? null : 0.0012, shortSpot ? null : -0.0007,
      longSpot ? null : 0.0004, shortSpot ? null : -0.0008,
      longSpot ? null : 4 * 60 * 60 * 1000, shortSpot ? null : 4 * 60 * 60 * 1000,
      longSpot ? null : now + 4 * 60 * 60 * 1000, shortSpot ? null : now + 4 * 60 * 60 * 1000,
      longSpot ? null : 0.005, shortSpot ? null : 0.004,
      longSpot ? null : -0.002, shortSpot ? null : -0.003,
      basePrice - 1, hedgePrice + 1,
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
    xsecQuotes: [],
    coinNameMappings: [],
    coinNameMappingRequests: [],
    previewGetCount: 0,
    previewRequests: [],
    leverageRequests: [],
    fractionalLeverageMode: false,
    emptyPositions: false,
    minuteRequests: [],
    rateHistoryRequests: [],
    adjustmentRequests: [],
    executionApiLatency: executionLatencyFixture(),
    executionApiLatencyRequests: 0,
    nextStatusUpdateDelayMs: 0,
    nextStatusUpdateFailure: null,
    expectedStatusUpdateFailures: 0,
    cardGlobalSettings: {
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

  // The generated plugin registry is empty in the legacy UI fixture. Static
  // plugin tests override this response when they need installed panels.
  if (pathname === "/api/v1/plugin-registry" && method === "GET") return responseJson(route, []);
  if (pathname === "/api/v1/plugin-packages" && method === "GET") return responseJson(route, []);

  if (pathname === "/api/v1/ui-preferences" && method === "GET") {
    return responseJson(route, { language: state.uiLanguage ?? "zh-CN" });
  }
  if (pathname === "/api/v1/ui-preferences" && method === "PUT") {
    const body = jsonBody(request);
    recordMutation(body);
    state.uiLanguage = body.language ?? "zh-CN";
    return responseJson(route, { language: state.uiLanguage });
  }
  if (pathname === "/api/v1/egress-ip" && method === "GET") {
    return responseJson(route, { ip: "203.0.113.10" });
  }
  if (pathname === "/api/v1/markets/halted" && method === "GET") {
    return responseJson(route, state.haltedMarkets ?? []);
  }
  if (pathname === "/api/v1/markets/pair-quotes" && method === "GET") {
    const symbols = new URL(request.url()).searchParams.getAll("symbol");
    assert.equal(new Set(symbols).size, 2);
    await state.xsecQuoteGate;
    const received_at_ns = Date.now() * 1e6;
    const stale = state.xsecStale === true;
    state.xsecQuotes.push(symbols);
    return responseJson(route, {
      bbo: symbols.map((symbol, i) => ({
        symbol, status: i === 0 && stale ? "stale" : "fresh",
        data: { bid_price: "100", ask_price: "101", received_at_ns },
      })),
      funding: symbols.map((symbol, i) => ({
        symbol, status: "available", data: { rate: i === 0 ? "0.001" : "0.002", interval_ns: "28800000000000" },
      })),
    });
  }
  if (pathname === "/api/v1/opportunity-feed" && method === "GET") {
    if (state.opportunityFeed === null) return responseJson(route, { error: { code: "not_configured", message: "未接入" } }, 404);
    return responseJson(route, state.opportunityFeed ?? { source: "mock", coins: [] });
  }
  if (pathname === "/api/v1/opportunity-metrics" && method === "GET") {
    return responseJson(route, state.opportunities.map((o) => ({
      id: o.id,
      metrics: state.opportunityMetrics?.[o.id] ?? Array(18).fill(null),
    })));
  }
  if (pathname === "/api/v1/tokens") {
    if (method === "GET") return responseJson(route, { items: state.tokens ?? [] });
    const body = jsonBody(request);
    recordMutation(body);
    const item = { ...body, id: "token-fixture", createdAt: Date.now(), lastUsedAt: null };
    state.tokens = [item];
    return responseJson(route, { item, token: "mock-issued-token" }, 201);
  }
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
  if (pathname === "/api/v1/card/settings" && method === "GET") {
    return responseJson(route, state.cardGlobalSettings);
  }
  if (pathname === "/api/v1/card/settings" && method === "PUT") {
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
    state.cardGlobalSettings = { settings: body, configured: true, held_cost: state.cardGlobalSettings.held_cost };
    return responseJson(route, state.cardGlobalSettings);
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
    if (!row && (episodeMatch[2] === "fills" || episodeMatch[2] === "fundings")
      && state.hedgings.some((record) => record.latest_episode?.id === episodeMatch[1])) {
      return responseJson(route, { items: [], cursor: null });
    }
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
      "strategy list must request the fixed 18 metrics, including ns-to-ms settlement expressions and both-side BBO");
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
  if (pathname === "/api/v1/catalog/stats" && method === "GET") {
    const spot = url.searchParams.get("market_type") === "spot";
    const instruments = (url.searchParams.get("instruments") || "").split(",").filter(Boolean);
    return responseJson(route, instruments.map((instrument, index) => ({
      instrument,
      last_price: "50000",
      base_volume_24h: String(1000 + index),
      quote_volume_24h: String(50_000_000 + index * 1_000_000),
      ...(spot ? {} : { open_interest: "500", open_interest_value: "25000000" }),
    })));
  }
  const hedgingFactsMatch = pathname.match(/^\/api\/v1\/hedgings\/([^/]+)\/(fills|fundings|orders)$/);
  if (hedgingFactsMatch && method === "GET") {
    const id = decodeURIComponent(hedgingFactsMatch[1]);
    const kind = hedgingFactsMatch[2];
    const store = kind === "fills" ? state.hedgingFills : kind === "fundings" ? state.hedgingFundings : state.hedgingOrders;
    return responseJson(route, store?.[id] ?? { items: [], cursor: null });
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
    const interval = query.interval === "5m" ? "5m" : "1m";
    const allowedKeys = query.interval ? ["from", "interval", "market", "pair", "to"] : ["from", "market", "pair", "to"];
    assert.deepEqual(Object.keys(query).sort(), allowedKeys);
    const from = Number(query.from);
    const to = Number(query.to);
    assert(to > from && to - from <= (interval === "5m" ? 7 * 86_400_000 : 86_400_000),
      `unexpected minute-candles window: ${from}..${to} (${interval})`);
    state.minuteRequests.push(query);
    if ((state.xsecHistoryUnavailable && interval === "5m") || (state.minuteHistoryUnavailable && interval === "1m")) {
      return responseJson(route, { error: { code: "minute_candles_unavailable" } }, 503);
    }
    const price = query.market === "binance-futures" ? "123.45" : "124.56";
    const step = interval === "5m" ? 300_000 : 60_000;
    const xsec = state.xsecActive && interval === "5m"
      ? { BTCUSDT: [100, 0], XAUUSDT: [40, 1], CLUSDT: [15, 2] }[query.pair] : null;
    const slots = Math.max(1, Math.floor((to - from) / step));
    const count = xsec ? slots : Math.min(120, slots);
    return responseJson(route, {
      ...query,
      from,
      to,
      interval,
      last_minute: to - 60_000,
      candles: Array.from({ length: count }, (_, index) => {
        const timestamp = Math.floor(to / step) * step - (count - index) * step;
        const recent = timestamp >= state.xsecMoveAt;
        const move = recent ? [0.008, 0, -0.006][xsec?.[1]] : 0;
        const close = xsec ? (xsec[0] * (1 + move + 0.001 * Math.sin(timestamp / 7_200_000 + xsec[1]))).toFixed(6) : price;
        return { timestamp, open: close, high: close, low: close, close, volume: "1000" };
      }),
    });
  }
  if (pathname === "/api/v1/markets/rate-history" && method === "GET") {
    const query = Object.fromEntries(url.searchParams);
    const from = Number(query.from);
    const to = Number(query.to);
    state.rateHistoryRequests.push(query);
    if (String(query.market || "").endsWith("-spot")) {
      return responseJson(route, { error: { code: "rate_history_unsupported", message: "该市场没有公开的历史数据" } }, 501);
    }
    return responseJson(route, {
      market: query.market,
      pair: query.pair,
      kind: query.kind || "premium",
      from,
      to,
      points: [{ timestamp: Math.floor((from + to) / 2), value: "0.0001" }],
    });
  }
  if (pathname === "/api/v1/spread-history" && method === "GET") {
    const source = url.searchParams.get("source") || "opportunity";
    const id = url.searchParams.get("id") || "mock";
    const period = url.searchParams.get("period") || "5m";
    const from = Number(url.searchParams.get("from"));
    const to = Number(url.searchParams.get("to"));
    assert(from > 0 && to > from && to - from <= 30 * 86400_000, "history reads require an explicit bounded window");
    (state.historyRequests ??= []).push({ source, id, period, from, to });
    if (source === "opportunity" && !state.emptySpreadHistory) {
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
  if (pathname === "/api/v1/opportunities" && method === "GET") return responseJson(route, MARKETS);
  if (pathname === "/api/v1/opportunities" && method === "POST") {
    const body = jsonBody(request);
    recordMutation(body);
    const first = findMarket(body.first.instrument, body.first.venue, body.first.market_type) || body.first;
    const second = findMarket(body.second.instrument, body.second.venue, body.second.market_type) || body.second;
    const id = state.opportunities.length === 1 ? "opp-created" : `opp-created-${state.opportunities.length}`;
    const created = { ...opportunityFrom(first, second, id, body.key_spread_threshold_bps ?? null), regression_ratio: body.regression_ratio ?? null };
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
      ? { ...opportunityFrom(first, second, id, body.key_spread_threshold_bps ?? null), regression_ratio: body.regression_ratio ?? null }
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
      const params = body.params;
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

async function waitForLeverageGets(state, expected, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (Date.now() < deadline) {
    if (state.leverageRequests.length >= expected) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`Timed out waiting for ${description}; saw ${state.leverageRequests.length} leverage GETs`);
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

async function assertNoHorizontalOverflow(page, description) {
  const dimensions = await page.evaluate(() => ({
    body: document.body.scrollWidth,
    document: document.documentElement.scrollWidth,
    viewport: window.innerWidth,
  }));
  assert(dimensions.body <= dimensions.viewport, `${description} body overflows horizontally: ${JSON.stringify(dimensions)}`);
  assert(dimensions.document <= dimensions.viewport, `${description} document overflows horizontally: ${JSON.stringify(dimensions)}`);
}

async function dismissSetupOffer(page) {
  await page.waitForFunction(() => Boolean(document.querySelector(".wb, .auth-gate__secondary")));
  const postpone = page.getByRole("button", { name: "稍后设置" });
  if (await postpone.count() > 0 && await postpone.first().isVisible()) await postpone.first().click();
}

async function assertExecutionApiLatency(page, state) {
  const original = state.executionApiLatency;
  const writes = state.mutations.length;
  const footer = page.locator("footer.statusbar");
  const venues = footer.locator(".vs");
  try {
    const fixtures = [
      [executionLatencyFixture("order_request", {
        binance: { status: "acknowledged", rtt_ms: 42, measured_at: isoNow() },
      }), "Binance 42ms"],
      [executionLatencyFixture(), "Binance --"],
      [executionLatencyFixture("order_request", {
        bybit: { status: "failed", rtt_ms: 17, measured_at: isoNow() },
      }), "Bybit 断开"],
      [executionLatencyFixture("https_request", {
        binance: { status: "acknowledged", rtt_ms: 999, measured_at: isoNow() },
      }), null],
    ];
    for (const [response, expected] of fixtures) {
      state.executionApiLatency = response;
      const reads = state.executionApiLatencyRequests;
      await page.reload({ waitUntil: "domcontentloaded" });
      await dismissSetupOffer(page);
      await assertVisible(footer, "workbench status bar");
      if (expected) {
        const [venue, value] = expected.split(" ");
        const item = venues.filter({ hasText: venue });
        await assertVisible(item.getByText(value, { exact: true }), expected);
        if (value === "断开") assert.match(await item.getAttribute("title"), /下单接口失败/);
      } else {
        await waitForCount(() => state.executionApiLatencyRequests, reads + 1, "unsupported latency source read");
        assert.equal(await venues.count(), 0);
        assert.doesNotMatch(await footer.textContent(), /999ms/);
      }
    }
    const reads = state.executionApiLatencyRequests;
    state.executionApiLatency = fixtures[0][0];
    await page.clock.fastForward(5_000);
    await waitForCount(() => state.executionApiLatencyRequests, reads + 1, "five-second latency refresh");
    await assertVisible(venues.getByText("42ms", { exact: true }), "refreshed order latency");
    assert.equal(state.mutations.length, writes);
  } finally {
    state.executionApiLatency = original;
  }
}

async function waitForCount(count, expected, description) {
  const deadline = Date.now() + DEFAULT_TIMEOUT;
  while (count() < expected && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  assert(count() >= expected, description);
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

function strategyCard(page, name, state) {
  const record = state.hedgings.findLast((item) => item.hedging.id === name || item.name === name);
  assert(record, `unknown strategy fixture ${name}`);
  return page.locator(`[data-card="${record.hedging.id}"] article.wb-card`);
}

function workbenchTab(page, label) {
  return page.getByRole("tablist", { name: "页面" }).getByRole("tab", { name: new RegExp(`^${label}(?:\\s*\\d[\\d,]*)?$`) });
}

function button(scope, name) {
  return scope.getByRole("button", { name, exact: true });
}

async function assertWorkbenchNavigation(page, state) {
  const writes = state.mutations.length;
  const pages = [
    ["自选", page.getByRole("region", { name: "自选价差卡片" })],
    ["机会", page.getByRole("region", { name: "机会", exact: true })],
    ["进阶机会", page.locator('iframe[title="截面价差监控"]')],
    ["利润", page.getByRole("main", { name: "利润" })],
    ["设置", page.getByRole("tablist", { name: "交易所" })],
  ];
  assert.equal(await workbenchTab(page, "自选").getAttribute("aria-selected"), "true");
  for (const [label, marker] of pages) {
    await workbenchTab(page, label).click();
    assert.equal(await workbenchTab(page, label).getAttribute("aria-selected"), "true");
    await assertVisible(marker, `${label} page`);
  }
  await page.keyboard.press("/");
  const palette = page.getByRole("dialog", { name: "命令面板" });
  await palette.getByRole("textbox").fill("打开自选");
  await palette.getByRole("textbox").press("Enter");
  await assertVisible(pages[0][1], "keyboard navigation to watchlist");
  assert.equal(state.mutations.length, writes, "navigation is read-only");
}

async function assertWorkbenchReset(page, state) {
  await workbenchTab(page, "设置").click();
  await page.getByRole("tab", { name: /^全部交易所/ }).click();
  const writes = state.mutations.length;
  const reset = button(page, /全部平仓并重置/);
  const dialog = page.getByRole("dialog").filter({ hasText: "包括停用的账户和产品" });
  await reset.click();
  await assertVisible(dialog.getByText(/包括停用的账户和产品/), "reset covers disabled accounts");
  await button(dialog, "取消清理").click();
  assert.equal(state.mutations.length, writes);
  const confirm = async (name, count) => {
    await button(page, name).click();
    await button(dialog, "确认卖出并重置").click();
    await waitForCount(() => state.mutations.length, writes + count, "trading reset request");
    assert.deepEqual(state.mutations.at(-1), { method: "POST", url: "/api/v1/trading-reset", body: {} });
    await assertVisible(button(page, /正在清理/), "reset in progress");
    assert.equal(await button(page, /正在清理/).isDisabled(), true);
  };
  await confirm(/全部平仓并重置/, 1);
  state.tradingReset = { phase: "failed", message: "部分账户产品尚未清理完成；未清空状态", results: [{ account: "Offline", market: "spot", message: "原单尚未确认", succeeded: false }] };
  await page.clock.fastForward(2_000);
  await assertVisible(page.getByText("Offline / spot：原单尚未确认", { exact: true }), "reset per-product failure");
  await confirm("重试全部清理", 2);
  state.tradingReset = { phase: "idle", message: "", results: [] };
}

async function assertWorkbenchStrategy(page, state) {
  await workbenchTab(page, "自选").click();
  const writes = state.mutations.length;
  const add = page.getByRole("dialog", { name: "添加价差" });
  const editor = page.getByRole("dialog", { name: "策略设置" });
  const openAdd = () => button(page, /^\+ 添加价差/).click();
  const choose = (venue, instrument) => selectSpreadLeg(page, add, venue, instrument);
  await openAdd();
  await choose("Binance", "ETHUSDT");
  await choose("OKX", "ETH-USDT-SWAP");
  await button(add, "交换两腿").click();
  assert.match(await button(add, "A 买入腿").textContent(), /ETH-USDT-SWAP/);
  await button(add, "取消").click();
  assert.equal(state.mutations.length, writes, "swapping or canceling a draft does not write");
  await openAdd();
  await choose("Binance", "ETHUSDT");
  await choose("OKX", "ETH-USDT-SWAP");
  await button(add, "加入自选，只看行情").click();
  const watch = await waitForMutation(state, (item) => item.method === "POST" && item.url === "/api/v1/opportunities", "add watchlist spread");
  assert.deepEqual(watch.body, {
    first: { venue: "binance", market_type: "usdm_futures", instrument: "ETHUSDT" },
    second: { venue: "okx", market_type: "swap", instrument: "ETH-USDT-SWAP" },
  });
  assert.equal(state.mutations.length, writes + 1);
  const watchCard = page.locator('[data-card="w:opp-created"] article');
  await assertVisible(watchCard, "new watchlist card");
  assert.equal(await watchCard.getByRole("switch").count(), 0);
  const detail = page.getByRole("region", { name: "价差详情" });
  await assertVisible(detail, "watchlist chart");
  await waitForCount(() => state.historyRequests?.length ?? 0, 1, "watchlist spread history");
  const initial = state.historyRequests.at(-1);
  assert.equal(initial.id, "opp-created");
  assert.equal(initial.period, "5m");
  assert(initial.to - initial.from <= 86_400_000 && initial.to - initial.from > 86_100_000);
  await assertVisible(detail.locator(".wb-chart canvas").first(), "watchlist chart canvas");
  await button(detail.getByRole("group", { name: "回看范围" }), "3d").click();
  await waitForCount(() => state.historyRequests.filter((r) => r.id === "opp-created" && r.period === "15m").length, 1, "three-day chart request");
  const extended = state.historyRequests.findLast((r) => r.id === "opp-created" && r.period === "15m");
  assert(extended.to - extended.from <= 259_200_000 && extended.to - extended.from > 258_300_000);
  assert.equal(state.mutations.length, writes + 1, "changing history range is read-only");
  await button(page.getByRole("complementary", { name: "策略摘要" }), "设置规则").click();
  await assertVisible(editor, "strategy editor from watchlist");
  assert.equal(state.mutations.length, writes + 1, "opening rules only creates a draft");
  const field = (name) => editor.locator(`#f-${name}`);
  const create = button(editor, "创建规则");
  await waitForCount(() => state.previewRequests.length, 1, "minimum amount preview");
  assert.deepEqual(state.previewRequests.at(-1), {
    long_market: "binance-futures", long_pair: "ETHUSDT",
    short_market: "okx-futures", short_pair: "ETH-USDT-SWAP",
  });
  await button(editor, "入场 / 出场线").click();
  await field("max").fill("200");
  await field("entry").fill("-0.33");
  await field("exit").fill("-0.529");
  assert.equal(await create.isDisabled(), true, "a gap below 20 bps blocks creation");
  await field("exit").fill("-0.53");
  await editor.getByTitle("切换 % / bp").first().click();
  assert.equal(await field("entry").inputValue(), "-33");
  assert.equal(await field("exit").inputValue(), "-53");
  await editor.getByTitle("切换 % / bp").first().click();
  await field("omin").fill("12");
  await field("omax").fill("30");
  const leverage = editor.locator('input[inputmode="numeric"]');
  await waitForLeverageGets(state, 2, "leverage limits for both contract legs");
  await leverage.nth(0).fill("999");
  assert.equal(await create.isDisabled(), true, "leverage above maximum blocks creation");
  await leverage.nth(0).fill("3");
  await leverage.nth(1).fill("5");
  await create.click();
  const mutation = await waitForMutation(state, (item) => item.method === "POST" && item.url === "/api/v1/hedgings", "create signed spread rule");
  const request = mutation.body;
  assert.equal(request.enabled, false);
  assert.equal(request.entry_spread_bps, "-33");
  assert.equal(request.exit_spread_bps, "-53");
  assert.equal(request.max_position_notional, "200");
  assert.equal(request.min_order_notional, "12");
  assert.equal(request.max_order_notional, "30");
  assert.equal(request.long_leverage, 3);
  assert.equal(request.short_leverage, 5);
  assert.equal(request.position_ladder, null);
  assert.deepEqual(request.long, { market: "binance-futures", pair: "ETHUSDT", account: "mock-binance-account" });
  assert.deepEqual(request.short, { market: "okx-futures", pair: "ETH-USDT-SWAP", account: "mock-okx-account" });
  await editor.waitFor({ state: "hidden" });

  const record = state.hedgings.at(-1);
  const id = record.hedging.id;
  const card = strategyCard(page, id, state);
  const toggle = card.getByRole("switch");
  const url = `/api/v1/hedgings/${id}`;
  const update = (start, label) => waitForMutation(state, (item) =>
    item.method === "PUT" && item.url === url && state.mutations.indexOf(item) >= start, label);
  assert.equal(await toggle.getAttribute("aria-checked"), "false");
  let start = state.mutations.length;
  state.failedStatusId = id;
  state.nextStatusUpdateDelayMs = 500;
  state.nextStatusUpdateFailure = "模拟状态保存失败";
  state.expectedStatusUpdateFailures = 1;
  await toggle.click();
  const failed = await update(start, "failed enable request");
  assert.equal(failed.body.status, "running");
  assert.equal(await toggle.isDisabled(), true, "status is locked while saving");
  await assertVisible(page.getByText("模拟状态保存失败", { exact: true }), "failed status update feedback");
  assert.equal(await toggle.getAttribute("aria-checked"), "false");
  assert.equal(state.mutations.length, start + 1, "one status request on failure");

  start = state.mutations.length;
  await toggle.click();
  const enable = await update(start, "enable the same strategy");
  assert.equal(enable.body.status, "running");
  assert.deepEqual(enable.body.params.map(String), ["200", "-33", "-53"]);
  assert.equal(Number(enable.body.quantity), 0);
  assert.equal(enable.body.name, record.name);
  assert.equal(enable.body.strategy, "spread-threshold-position");
  assert.equal(enable.body.max_position_notional, record.execution.max_position_notional);
  assert.equal(enable.body.execution_mode, request.execution_mode);
  assert.equal(enable.body.slippage_ticks, request.slippage_ticks);
  assert.deepEqual(enable.body.card_options, request.card_options);
  assert.equal(Object.hasOwn(enable.body, "long"), false);
  assert.equal(Object.hasOwn(enable.body, "short"), false);
  await assertVisible(card.getByRole("switch", { checked: true }), "strategy enabled");
  const summary = page.getByRole("complementary", { name: "策略摘要与最近记录" });
  const edit = () => button(summary, "编辑策略").click();
  await edit();
  assert.equal(await field("entry").inputValue(), "-0.33");
  assert.equal(await field("exit").inputValue(), "-0.53");
  start = state.mutations.length;
  await field("exit").fill("1");
  assert.equal(await button(editor, "保存").isDisabled(), true);
  await button(editor, "关闭").click();
  await button(page.getByRole("alertdialog"), "放弃修改并关闭").click();
  assert.equal(state.mutations.length, start, "invalid changes and cancel do not write");

  await edit();
  await field("entry").fill("0");
  await field("exit").fill("-0.5");
  let releaseSave;
  const savePending = new Promise((resolve) => { releaseSave = resolve; });
  const holdSave = async (route) => {
    if (route.request().method() === "PUT") await savePending;
    await route.fallback();
  };
  await page.route(`**${url}`, holdSave);
  try {
    await button(editor, "保存").click();
    await button(editor, "正在保存…").waitFor();
    assert.equal(await editor.getByRole("switch").isDisabled(), true, "editor switch is locked while saving");
    assert.equal(await toggle.isDisabled(), true, "card switch shares the save lock");
    // The modal overlays the card. Dispatch the card's context-menu event to inspect its action.
    await card.dispatchEvent("contextmenu", { clientX: 200, clientY: 200 });
    const menuToggle = page.getByRole("menuitem", { name: "暂停规则", exact: true });
    await menuToggle.waitFor();
    assert.equal(await menuToggle.isDisabled(), true, "context menu status action shares the save lock");
    await menuToggle.dispatchEvent("click");
    await editor.getByRole("switch").dispatchEvent("click");
    assert.equal(state.mutations.length, start, "no competing write reaches the backend");
  } finally {
    releaseSave();
    await page.unroute(`**${url}`, holdSave);
  }
  const zero = await update(start, "zero entry update");
  assert.deepEqual(zero.body.params, ["200", "0", "-50"]);
  assert.equal(zero.body.status, "running");
  assert.equal(zero.body.position_ladder, null);
  assert.equal(state.mutations.length, start + 1, "only the editor save was sent");
  await editor.waitFor({ state: "hidden" });

  await edit();
  await button(editor, "仓位梯度").click();
  await editor.getByLabel("开仓第 1 档价差").fill("1.25125");
  await editor.getByLabel("开仓第 1 档金额").fill("200");
  await editor.getByLabel("清仓第 1 档价差").fill("0.7525");
  await editor.getByLabel("清仓第 1 档金额").fill("0");
  const openLadder = editor.locator(".lblk").filter({ has: page.getByLabel("开仓第 1 档价差") });
  await button(openLadder, "＋ 添加一档").click();
  await editor.getByLabel("开仓第 1 档金额").fill("100");
  await editor.getByLabel("开仓第 2 档价差").fill("1.75125");
  await editor.getByLabel("开仓第 2 档金额").fill("200");
  await editor.getByLabel("禁开", { exact: true }).check();
  start = state.mutations.length;
  await button(editor, "保存").click();
  const ladder = await update(start, "position ladder update");
  assert.equal(ladder.body.disable_open, true);
  assert.equal(ladder.body.disable_close, false);
  assert.deepEqual(ladder.body.position_ladder, {
    open: [{ threshold: "125.125", target_notional: "100" }, { threshold: "175.125", target_notional: "200" }],
    close: [{ threshold: "75.25", target_notional: "0" }],
  });
  await editor.waitFor({ state: "hidden" });

  await edit();
  assert.equal(await editor.getByLabel("开仓第 2 档价差").inputValue(), "1.75125");
  await button(editor, "入场 / 出场线").click();
  await field("entry").fill("1");
  await field("exit").fill("0.8");
  start = state.mutations.length;
  await button(editor, "保存").click();
  const clear = await update(start, "clear ladder");
  assert.equal(clear.body.position_ladder, null);
  assert.deepEqual(clear.body.params, ["200", "100", "80"]);
  await editor.waitFor({ state: "hidden" });

  await edit();
  await button(editor, "仓位").click();
  const close = button(editor, "平掉全部仓位");
  await close.click();
  const closeDialog = page.getByRole("alertdialog", { name: "平掉全部仓位？" });
  start = state.mutations.length;
  await button(closeDialog, "取消").click();
  assert.equal(state.mutations.length, start, "cancel close does not write");
  await close.click();
  await button(closeDialog, "平掉全部仓位").click();
  const closed = await waitForMutation(state, (item) => item.method === "POST" && item.url === `${url}/close`, "explicit close");
  assert.equal(closed.body, null);
  assert.equal(state.mutations.length, start + 1);
  assert.equal(state.hedgings.at(-1).hedging.status, "reduce-only");
  assert.equal(Number(state.hedgings.at(-1).hedging.quantity), 0);
  assert.equal(String(state.hedgings.at(-1).execution.max_position_notional), "200");
  await button(editor, "关闭").click();
}

async function assertWorkbenchTokens(page, state) {
  await workbenchTab(page, "设置").click();
  const settings = page.locator(".spage");
  await settings.getByRole("tab", { name: "访问令牌", exact: true }).click();
  await settings.getByRole("textbox", { name: "名称" }).fill("Events fixture");
  await settings.getByRole("checkbox", { name: /read:events/ }).check();
  await settings.getByRole("checkbox", { name: /read:cards/ }).check();
  await settings.getByRole("textbox", { name: "卡片 ID" }).fill("card-a, card-b card-a");
  await settings.getByRole("textbox", { name: "品种键" }).fill("okx:swap:BTC-USDT-SWAP");
  await button(settings, "签发").click();
  await assertVisible(settings.getByText("mock-issued-token", { exact: true }), "issued token");
  assert.deepEqual(state.mutations.at(-1), {
    method: "POST", url: "/api/v1/tokens",
    body: {
      alias: "Events fixture",
      scopes: ["read:events", "read:cards"],
      grants: { cardIds: ["card-a", "card-b"], symbolKeys: ["okx:swap:BTC-USDT-SWAP"] },
    },
  });
  await assertVisible(settings.getByRole("row").filter({ hasText: "Events fixture" }).getByText("card-b"), "issued grant");
  await button(settings, "我已保存").click();
  // Remount Settings on the next visit so it reads the account flow's fixtures.
  await workbenchTab(page, "自选").click();
  await settings.waitFor({ state: "detached" });
}

async function assertWorkbenchAccount(page, state) {
  const accounts = state.accounts;
  state.accounts = accounts.filter((account) => account.venue !== "okx");
  const settings = page.locator(".spage");
  const sidebar = settings.getByRole("tablist", { name: "交易所" });
  const okx = () => sidebar.getByRole("tab", { name: /^OKX/ });
  const main = settings.locator(".scontent");
  try {
    await workbenchTab(page, "设置").click();
    const add = async (alias) => {
      await okx().click();
      await main.getByPlaceholder("例如 主账户").fill(alias);
      await main.getByPlaceholder("粘贴 API Key", { exact: true }).fill("bad-key");
      await main.getByPlaceholder("粘贴 API Secret", { exact: true }).fill("bad-secret");
      await main.getByPlaceholder("粘贴 Passphrase", { exact: true }).fill("bad-pass");
      await button(main, "验证并保存").click();
      const created = await waitForMutation(state, (r) => r.method === "POST" && r.url === "/api/v1/accounts" && r.body.alias === alias, "save unverified account");
      assert.equal(created.body.credential.apiKey, "bad-key");
      const account = state.accounts.find((a) => a.alias === alias);
      assert.equal(account.verification_status, "unverified");
      assert.equal(account.exchange_account_id, "");
      assert.deepEqual(account.enabled_markets, []);
      assert.deepEqual(account.available_markets, []);
      assert.equal(account.runtime, undefined);
      await assertVisible(main.getByText(/已保存 · 验证失败.*API key 无效/), "saved account diagnostic");
      return account;
    };
    const failed = await add("删除验证失败账户");
    page.once("dialog", async (dialog) => {
      assert.equal(dialog.type(), "confirm");
      assert.match(dialog.message(), /移除.*账户/);
      await dialog.accept();
    });
    await button(main, "移除账户").click();
    await waitForMutation(state, (r) => r.method === "DELETE" && r.url === `/api/v1/accounts/${failed.id}`, "delete failed account by local ID");
    assert.equal(state.accounts.some((account) => account.id === failed.id), false);
    await assertVisible(settings.getByRole("heading", { name: "交易所", exact: true }), "account overview after deletion");
    const retry = await add("短密钥仍保存");
    await button(main, "重新验证").click();
    await waitForMutation(state, (r) => r.method === "POST" && r.url === `/api/v1/accounts/${retry.id}/refresh`, "retry by unverified local ID");
    await assertVisible(page.locator('.spage[data-tab="a:account-okx-verified"] .scontent .shead'), "verified account ID after retry");
    assert.equal(await okx().getAttribute("aria-selected"), "true");
    assert.equal(await okx().count(), 1);
    assert.deepEqual(state.accounts.filter((a) => a.alias === retry.alias).map((a) => [a.id, a.exchange_account_id]), [["account-okx-verified", "okx-real-account"]]);
  } finally {
    state.accounts = accounts;
    await workbenchTab(page, "自选").click();
  }
}

async function assertWorkbenchProfit(page, state) {
  const now = Date.now();
  const rows = [
    profitEpisodeFixture({ id: "profit-recent", net: 3, closeTime: now - 60_000, pairMetadata: false }),
    profitEpisodeFixture({ id: "profit-older", net: 7, closeTime: now - 45 * 86_400_000 }),
    profitEpisodeFixture({ id: "profit-usdc", net: 90, closeTime: now - 60_000, quote: "USDC" }),
    profitEpisodeFixture({ id: "profit-unknown", status: "closed", net: null, closeTime: now - 60_000, unknown: true }),
  ];
  state.episodes = rows;
  const writes = state.mutations.length;
  const start = state.episodePageRequests.length;
  try {
    await workbenchTab(page, "利润").click();
    const main = page.getByRole("main", { name: "利润" });
    const all = main.getByRole("region", { name: "累计利润" });
    await assertVisible(all.locator(".pf-big"), "profit total");
    assert.match(await all.locator(".pf-big").textContent(), /\+10\.00(?:00)?\s*USDT/);
    const queries = state.episodePageRequests.slice(start);
    assert.deepEqual(queries.map((query) => query.cursor), [undefined, "1", "2", "3"]);
    assert(queries.every((query) => query.limit === "200"));
    const range = main.getByRole("group", { name: "区间" });
    await button(range, "7 天").click();
    assert.match(await all.locator(".pf-big").textContent(), /\+3\.00(?:00)?\s*USDT/);
    await button(main.getByRole("group", { name: "计价币" }), "USDC").click();
    assert.match(await all.locator(".pf-big").textContent(), /\+90\.00(?:00)?\s*USDC/);
    await button(main.getByRole("group", { name: "计价币" }), "USDT").click();
    await button(range, "全部").click();
    const reads = state.episodePageRequests.length;
    await button(main, "刷新").click();
    await waitForEpisodeRequests(state, reads + rows.length, "refresh paginated profit");
    await assertVisible(button(main, "刷新"), "profit refresh finished");
    state.episodeListFailure = true;
    await page.clock.fastForward(30_000);
    await assertVisible(main.getByText("读取失败，显示上次结果", { exact: true }), "failed refresh retains profit data");
    assert.match(await all.locator(".pf-big").textContent(), /\+10\.00(?:00)?\s*USDT/);
    state.episodeListFailure = false;
    for (const width of [1366, 390, 320]) {
      await page.setViewportSize({ width, height: 900 });
      await assertNoHorizontalOverflow(page, `profit at ${width}px`);
    }
    assert.equal(state.mutations.length, writes);
  } finally {
    state.episodeListFailure = false;
    await page.setViewportSize({ width: 1440, height: 900 });
    await workbenchTab(page, "自选").click();
    state.episodes = [];
  }
}

async function assertWorkbenchRatio(page, state) {
  const request = {
    name: "Ratio fixture", enabled: false,
    long: { market: "binance-futures", pair: "BTCUSDT", account: "mock-binance-account" },
    short: { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "mock-okx-account" },
    futures_ratio: { entry_ratio: "1.0123456789", exit_ratio: "1.05", position_value_ratio: "1", regression_ratio: null },
    max_position_notional: "200", min_order_notional: "12", max_order_notional: "30",
  };
  const fixture = hedgingFromRequest(request, "ratio-fixture");
  fixture.long.position = null;
  fixture.short.position = null;
  state.hedgings.push(fixture);
  await workbenchTab(page, "自选").click();
  const card = strategyCard(page, fixture.hedging.id, state);
  await assertVisible(card.getByText("比值", { exact: true }), "ratio card basis");
  await card.focus();
  await card.press("Enter");
  const summary = page.getByRole("complementary", { name: "策略摘要与最近记录" });
  const editor = page.getByRole("dialog", { name: "策略设置" });
  const edit = () => button(summary, "编辑策略").click();
  const field = (name) => editor.locator(`#f-${name}`);
  const url = "/api/v1/hedgings/ratio-fixture";
  const save = async (start, label) => {
    await button(editor, "保存").click();
    const mutation = await waitForMutation(state, (r) => r.method === "PUT" && r.url === url && state.mutations.indexOf(r) >= start, label);
    await editor.waitFor({ state: "hidden" });
    assert.equal(state.mutations.length, start + 1);
    assert.equal(mutation.body.status, "disabled");
    return mutation.body;
  };
  await edit();
  assert.equal(await field("entry").inputValue(), "1.0123456789");
  assert.equal(await field("exit").inputValue(), "1.05");
  await field("vr").fill("10.1");
  assert.equal(await button(editor, "保存").isDisabled(), true);
  await field("vr").fill("2.5");
  let start = state.mutations.length;
  const ratio = await save(start, "FR original ratio precision");
  assert.equal(ratio.strategy, "futures-ratio-position");
  assert.deepEqual(ratio.params, ["200", "1.0123456789", "1.05", "2.5", null]);
  await edit();
  await field("R").fill("1");
  await field("entry").fill("1");
  await field("exit").fill("-1");
  start = state.mutations.length;
  const regression = await save(start, "FR regression deviation conversion");
  assert.deepEqual(regression.params, ["200", "0.9900497512437811", "1.0100502512562815", "2.5", "1"]);
  await edit();
  await button(editor, "差价").click();
  await field("entry").fill("1");
  await field("exit").fill("0.8");
  start = state.mutations.length;
  const spread = await save(start, "switch FR to spread with the same identity");
  assert.equal(spread.strategy, "spread-threshold-position");
  assert.deepEqual(spread.params, ["200", "100", "80"]);
  assert.equal(spread.position_ladder, null);
}

async function assertWorkbenchMapping(page, state) {
  await workbenchTab(page, "设置").click();
  await page.getByRole("tablist", { name: "交易所" }).getByRole("tab", { name: /^Binance · Mock Binance(?! Secondary)/ }).click();
  const panel = page.locator(".scontent");
  await button(panel, "+ 添加映射").click();
  await panel.getByPlaceholder("原生品种，如 1000PEPEUSDT").fill("1000PEPEUSDT");
  await panel.getByPlaceholder("统一币名，如 PEPE").fill("pepe");
  await panel.getByRole("row").filter({ has: page.getByPlaceholder("统一币名，如 PEPE") }).getByRole("button", { name: "保存", exact: true }).click();
  const create = await waitForMutation(state, (r) => r.method === "POST" && r.url === "/api/v1/coin-name-mappings", "create coin name mapping");
  assert.deepEqual(create.body, { venue: "binance", kind: "contract", original_name: "1000PEPEUSDT", unified_name: "PEPE" });
  await workbenchTab(page, "自选").click();
  await workbenchTab(page, "设置").click();
  await page.getByRole("tablist", { name: "交易所" }).getByRole("tab", { name: /^Binance · Mock Binance(?! Secondary)/ }).click();
  const row = panel.getByRole("row").filter({ hasText: "1000PEPEUSDT" });
  await assertVisible(row.getByText("PEPE", { exact: true }), "mapping persists when settings reopen");
  const id = state.coinNameMappings[0].id;
  await button(row, "删除").click();
  const deletion = await waitForMutation(state, (r) => r.method === "DELETE" && r.url === `/api/v1/coin-name-mappings/${id}`, "delete exact coin name mapping");
  assert.equal(deletion.body, null);
  await row.waitFor({ state: "hidden" });
  assert.deepEqual(state.coinNameMappings, []);
}

async function assertWorkbenchRisk(page, state) {
  const writes = state.mutations.length;
  const now = Date.now();
  const riskMetric = (kind, value, status = "fresh") => ({ kind, value, status, source: "rest", observedAt: now });
  const fixture = hedgingFromRequest({
    name: "Risk fixture", enabled: true,
    long: { market: "binance-futures", pair: "CLUSDT", account: "mock-binance-account" },
    short: { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "mock-okx-account" },
    entry_spread_bps: "100", exit_spread_bps: "80", max_position_notional: "200",
  }, "risk-fixture");
  fixture.long.risk = {
    positionState: "held", positionMetrics: [],
    liquidationDistance: riskMetric("liquidation_distance", "0.1"),
    accountMetrics: [riskMetric("account_maintenance_ratio", "1.25")],
  };
  fixture.short.risk = {
    positionState: "held", positionMetrics: [], liquidationDistance: null,
    accountMetrics: [riskMetric("account_maintenance_ratio", "2", "stale")],
  };
  fixture.execution_diagnostic = { code: "card-book-freshness", message: "one leg has stale BBO" };
  state.hedgings.push(fixture);
  await workbenchTab(page, "自选").click();
  const filter = page.getByRole("textbox", { name: "筛选自选" });
  await filter.fill("no fixture matches this");
  const grid = page.locator(".wb-grid");
  assert.equal(await grid.getByRole("article").count(), 0);
  await filter.fill("CLUSDT");
  const card = strategyCard(page, fixture.hedging.id, state);
  await assertVisible(card, "native instrument matches card filter");
  assert.equal(await grid.getByRole("article").count(), 1);
  const spreads = card.locator(".ctop .cv .v");
  assert.equal(await spreads.and(card.locator(".mute")).count(), 2);
  assert.doesNotMatch(await card.textContent(), /stale BBO/);
  assert.match(await card.locator(".wb-kv").textContent(), /强平距离\s*10\.0%/);
  await assertVisible(page.locator("footer.statusbar").getByText("MMR 125%", { exact: true }), "fresh MMR without clamping");
  updateMockHedging(state, fixture.hedging.id, { execution_diagnostic: null });
  await spreads.and(card.locator(".mute")).first().waitFor({ state: "hidden" });
  await filter.clear();
  await card.focus();
  await card.press("Enter");
  const detail = page.getByRole("region", { name: "价差详情" });
  await assertVisible(detail.getByText("BINANCE:CLUSDT", { exact: true }), "detail uses actual native pair");

  state.episodes = [profitEpisodeFixture({ id: "risk-round", net: -1.25, closeTime: now, hedging: fixture.hedging.id })];
  const terminal = page.getByRole("region", { name: "终端" });
  await terminal.getByRole("tab", { name: /^回合/ }).click();
  const round = terminal.getByRole("row").filter({ hasText: "#risk-r" });
  await assertVisible(round, "terminal settled episode row");
  assert.match(await round.textContent(), /已结束.*[−-]1\.25/);
  await terminal.getByRole("checkbox", { name: "只看当前价差" }).check();
  await assertVisible(round, "round belongs to selected strategy");
  await terminal.getByRole("tab", { name: /^日志/ }).click();
  await assertVisible(terminal.getByText("没有日志", { exact: true }), "logs available in terminal");
  assert.equal(state.mutations.length, writes);
}

async function selectSpreadLeg(page, dialog, venue, instrument) {
  await dialog.getByRole("textbox", { name: "搜索品种" }).fill(instrument);
  await dialog.getByRole("row").filter({ has: page.getByRole("cell", { name: venue, exact: true }) })
    .getByRole("cell", { name: instrument, exact: true }).click();
}

async function assertWorkbenchSpotRule(page, state) {
  await workbenchTab(page, "自选").click();
  const start = state.mutations.length;
  const reads = state.leverageRequests.length;
  const composer = page.getByRole("dialog", { name: "添加价差" });
  await button(page, /^\+ 添加价差/).click();
  await button(composer, "现货").click();
  await selectSpreadLeg(page, composer, "Binance", "XAUUSDT");
  await button(composer, "永续").click();
  await selectSpreadLeg(page, composer, "OKX", "BTC-USDT-SWAP");
  await assertVisible(composer.getByText(/两腿标的不同（XAU \/ BTC），默认按比值/), "different underlyings default to ratio");
  await button(composer, "加入并设置规则").click();
  const editor = page.getByRole("dialog", { name: "策略设置" });
  await assertVisible(editor, "mixed-market rule draft");
  const [watch] = state.mutations.slice(start);
  assert.deepEqual(watch, {
    method: "POST", url: "/api/v1/opportunities",
    body: {
      first: { venue: "binance", market_type: "spot", instrument: "XAUUSDT" },
      second: { venue: "okx", market_type: "swap", instrument: "BTC-USDT-SWAP" },
    },
  });
  const watchId = state.opportunities.at(-1).id;
  const regression = await waitForMutation(state, (r) => r.method === "PUT" && r.url === `/api/v1/opportunities/${watchId}`, "initial watch regression from the first live quote");
  assert.deepEqual(regression.body, { ...watch.body, key_spread_threshold_bps: null, regression_ratio: "0.9881" });
  assert.equal(state.mutations.length, start + 2, "prefill writes only the watch and its initial regression");
  await waitForLeverageGets(state, reads + 1, "leverage for derivative leg of mixed pair");
  assert.deepEqual(state.leverageRequests.slice(reads), [
    { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "mock-okx-account" },
  ]);
  assert.equal(await editor.locator('input[inputmode="numeric"]').count(), 1);
  assert.equal(await editor.locator("#f-vr").inputValue(), "1");
  assert.equal(await editor.locator("#f-vr").getAttribute("readonly"), "");
  await editor.locator("#f-R").fill("1");
  await editor.locator("#f-entry").fill("1");
  await editor.locator("#f-exit").fill("-1");
  await editor.locator("#f-max").fill("200");
  await editor.locator("#f-omin").fill("12");
  await editor.locator("#f-omax").fill("30");
  await editor.locator('input[inputmode="numeric"]').fill("4");
  await button(editor, "创建规则").click();
  const create = await waitForMutation(state, (r) => r.method === "POST" && r.url === "/api/v1/hedgings" && state.mutations.indexOf(r) > start, "create spot-ratio rule");
  assert.equal(state.mutations.length, start + 3);
  assert.deepEqual(create.body.long, { market: "binance-spot", pair: "XAUUSDT", account: "mock-binance-account" });
  assert.deepEqual(create.body.short, { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "mock-okx-account" });
  assert.equal(create.body.enabled, false);
  assert.equal(create.body.short_leverage, 4);
  assert.equal(Object.hasOwn(create.body, "long_leverage"), false);
  assert.deepEqual(create.body.futures_ratio, {
    entry_ratio: "0.9900497512437811",
    exit_ratio: "1.0100502512562815",
    position_value_ratio: "1",
    regression_ratio: "1",
  });
  await editor.waitFor({ state: "hidden" });
}

async function assertXsecPairQuotes(page, state) {
  const members = [MARKETS[0], MARKETS[6], MARKETS[7]];
  await page.evaluate((members) => {
    localStorage.setItem("arbitern.wb.xsec-groups", JSON.stringify([{ id: "p2d", name: "配对报价测试", members }]));
    localStorage.setItem("arbitern.wb.xsec-selected", JSON.stringify("p2d"));
    localStorage.setItem("xsec.view", "group");
  }, members);
  const opportunityFeeds = [];
  const recordFeed = (request) => {
    if (new URL(request.url()).pathname === "/api/v1/opportunity-feed") opportunityFeeds.push(request.url());
  };
  page.on("request", recordFeed);
  state.xsecActive = true;
  state.xsecMoveAt = Date.now() - 15 * 60_000;
  let releaseQuotes;
  state.xsecQuoteGate = new Promise((resolve) => { releaseQuotes = resolve; });
  try {
    await page.getByRole("tab", { name: "进阶机会" }).click();
    const monitor = page.frameLocator('iframe[title="截面价差监控"]');
    const validity = monitor.locator("#valBody");
    await monitor.locator("#status").filter({ hasText: "已更新" }).waitFor();
    const pairBoard = async () => ({
      order: await monitor.locator(".prow").evaluateAll((rows) => rows.map(({ dataset }) => [dataset.a, dataset.b])),
      count: await monitor.locator('#pairFilter [data-f="over"]').innerText(),
      summary: await monitor.locator("#vSub").innerText(),
    });
    const historical = await pairBoard();
    assert.equal(historical.count, "超阈值 3");
    releaseQuotes();
    await validity.getByText(/资金费（卖腿收/).waitFor();
    assert.match(await validity.innerText(), /取自实时盘口/);
    assert.deepEqual(await pairBoard(), historical);
    assert.match(await validity.innerText(), /− 盘口 1\.99%/);
    const first = state.xsecQuotes.at(-1);
    assert(first.every((symbol) => members.some((m) => symbol === `${m.venue}:${m.market_type}:${m.instrument}`)));
    const beforeSwitch = state.xsecQuotes.length;
    state.xsecStale = true;
    const next = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/v1/markets/pair-quotes");
    await monitor.locator(".prow:not(.sel)").first().click();
    await next;
    await validity.getByText(/某条腿没有最新报价/).waitFor();
    assert.match(await validity.innerText(), /手续费 0\.20%/);
    assert.equal(await validity.getByText(/资金费（卖腿收/).count(), 0);
    assert.equal(state.xsecQuotes.length, beforeSwitch + 1);
    const second = state.xsecQuotes.at(-1);
    assert.notDeepEqual(second, first);

    const start = state.mutations.length;
    await monitor.locator('button[data-act="add"]').click();
    const watch = await waitForMutation(state, (item) => item.method === "POST" && item.url === "/api/v1/opportunities"
      && state.mutations.indexOf(item) >= start, "xsec watch regression ratio");
    assert(Number(watch.body.regression_ratio) > 0);
    assert.deepEqual([watch.body.first, watch.body.second].map((m) => `${m.venue}:${m.market_type}:${m.instrument}`).sort(), second);
    assert.deepEqual(opportunityFeeds, []);
  } finally {
    releaseQuotes();
    state.xsecActive = false;
    page.off("request", recordFeed);
    await page.getByRole("tab", { name: /^自选/ }).click();
  }
}

async function assertCoreHistoryCharts(page, state) {
  // Earlier strategy flows cover the original BTC watch in the same direction.
  const watch = opportunityFrom(MARKETS[1], MARKETS[0], "opp-history");
  state.opportunities = [...state.opportunities, watch];
  await page.reload({ waitUntil: "domcontentloaded" });
  await button(page, "稍后设置").click();

  state.emptySpreadHistory = true;
  await workbenchTab(page, "自选").click();
  await page.locator(`[data-card="w:${watch.id}"] article`).click();
  const detail = page.getByRole("region", { name: "价差详情" });
  await assertVisible(detail.locator(".wb-chart canvas").first(), "detail chart with Core minute candles");
  await assertVisible(detail.locator(".wb-chart .note"), "estimated spread history from Core candles");
  assert(state.historyRequests.some((r) => r.id === watch.id));
  await page.keyboard.press("Escape");
  await detail.waitFor({ state: "hidden" });

  const strategy = hedgingFromRequest({
    name: "Core rate history fixture", enabled: false,
    long: { market: "okx-futures", pair: "BTC-USDT-SWAP", account: "mock-okx-account" },
    short: { market: "binance-futures", pair: "BTCUSDT", account: "mock-binance-account" },
    max_position_notional: "200", min_order_notional: "12", max_order_notional: "30",
  }, "core-rate-history");
  state.hedgings.push(strategy);
  const before = state.rateHistoryRequests.length;
  const card = strategyCard(page, strategy.hedging.id, state);
  await card.focus();
  await card.press("Enter");
  for (const [name, kind] of [["溢价指数", "premium"], ["资金费率", "funding"]]) {
    await detail.getByRole("checkbox", { name }).check();
    await waitForCount(
      () => new Set(state.rateHistoryRequests.slice(before).filter((r) => r.kind === kind).map((r) => r.market)).size,
      2, `Core ${kind} history for both legs`);
  }
  assert.equal(await detail.locator(".wb-ind .nohist").count(), 0);

  state.hedgings = state.hedgings.filter((record) => record !== strategy);
  state.minuteHistoryUnavailable = true;
  await page.reload({ waitUntil: "domcontentloaded" });
  await button(page, "稍后设置").click();
  await page.evaluate(() => {
    window.historyChartLabels = new Set();
    const original = CanvasRenderingContext2D.prototype.fillText;
    CanvasRenderingContext2D.prototype.fillText = function (label, ...args) {
      if (this.canvas.closest(".wb-chart")) window.historyChartLabels.add(label);
      return original.call(this, label, ...args);
    };
  });
  const minuteReadsBeforeOutage = state.minuteRequests.length;
  await workbenchTab(page, "自选").click();
  await page.locator(`[data-card="w:${watch.id}"] article`).click();
  await waitForCount(() => state.minuteRequests.length, minuteReadsBeforeOutage + 1, "unavailable Core minute history");
  await assertVisible(detail.locator(".wb-chart canvas").first(), "live chart without historical points");
  state.opportunities = state.opportunities.map((row) => row === watch ? { ...watch, gross_spread_bps: "543" } : row);
  broadcast(state);
  await page.waitForFunction(() => window.historyChartLabels.has("+5.43%"));
  assert.equal(await detail.locator(".wb-chart .empty").count(), 0);
}

async function run() {
  const flows = [
    ["latency", "status bar latency and polling", assertExecutionApiLatency],
    ["navigation", "top-level navigation and keyboard palette", assertWorkbenchNavigation],
    ["tokens", "access token scopes and grants", assertWorkbenchTokens],
    ["accounts", "account verification, retry, and deletion", assertWorkbenchAccount],
    ["profits", "profit pagination, currencies, date range, and failed refresh", assertWorkbenchProfit],
    ["mapping", "coin-name mapping create, reload, and exact deletion", assertWorkbenchMapping],
    ["reset", "all-account reset cancellation, failure, and retry", assertWorkbenchReset],
    ["strategy", "watchlist and chart, signed strategy create/edit, status, ladder, and explicit close", assertWorkbenchStrategy],
    ["spot", "native spot and futures selection, contract-only leverage, and mixed ratio create", assertWorkbenchSpotRule],
    ["fr", "futures-ratio precision, regression, and basis conversion", assertWorkbenchRatio],
    ["risk", "native-pair filtering, stale quotes, risk, and terminal", assertWorkbenchRisk],
    ["xsec", "selected pair quotes, stale BBO fallback, and regression-ratio watch", assertXsecPairQuotes],
    ["history", "Core spread history, minute backfill, rate history, and live chart", assertCoreHistoryCharts],
  ];
  const focused = new Map([
    ["--accounts-only", ["accounts"]],
    ["--tokens-only", ["tokens"]],
    ["--profits-only", ["profits"]],
    ["--mapping-only", ["mapping"]],
    ["--fr-only", ["fr"]],
    ["--ladder-only", ["strategy"]],
    ["--card-controls-only", ["strategy", "risk"]],
    ["--cards-only", ["risk"]],
    ["--pair-identity-only", ["spot", "risk"]],
    ["--risk-only", ["risk"]],
    ["--xsec-only", ["xsec"]],
    ["--history-only", ["history"]],
  ]);
  const args = process.argv.slice(2);
  for (const arg of args) assert(focused.has(arg), `unknown workflow mode ${arg}`);
  const selected = new Set(args.flatMap((arg) => focused.get(arg)));

  const { server, origin } = await startStaticServer();
  const state = makeMockState();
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
      const expectedEpisodeFailure = responseUrl.pathname === "/api/v1/episodes"
        && response.status() === 503 && state.episodeListFailure;
      const expectedStatusFailure = responseUrl.pathname === `/api/v1/hedgings/${state.failedStatusId}`
        && response.status() === 503 && state.expectedStatusUpdateFailures > 0;
      if (expectedStatusFailure) state.expectedStatusUpdateFailures -= 1;
      const expectedMinuteFailure = responseUrl.pathname === "/api/v1/markets/minute-candles"
        && response.status() === 503 && state.minuteHistoryUnavailable;
      if (response.status() >= 400 && !expectedEpisodeFailure && !expectedStatusFailure && !expectedMinuteFailure) {
        httpErrors.push(`${response.status()} ${response.url()}`);
      }
    });
    page.on("requestfailed", (request) => {
      const error = request.failure()?.errorText || "failed";
      // Changed/unmounted views cancel their obsolete read-only requests.
      const pathname = new URL(request.url()).pathname;
      if (error === "net::ERR_ABORTED" && (request.method() === "GET" && (pathname.startsWith("/api/v1/") || pathname === "/plugins/registry.json")
        || request.method() === "POST" && pathname === "/api/v1/accounts/equity")) return;
      failedRequests.push(`${request.method()} ${request.url()} · ${error}`);
    });
    await page.route("**/*", async (route) => {
      const requestUrl = new URL(route.request().url());
      // The iframe normally loads its chart library from a CDN. This flow
      // checks navigation only and keeps the run offline.
      if (requestUrl.href === "https://cdn.jsdelivr.net/npm/lightweight-charts@4.2.0/dist/lightweight-charts.standalone.production.js") {
        await route.fulfill({ contentType: "application/javascript", body: "" });
        return;
      }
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
    await page.goto(origin, { waitUntil: "domcontentloaded" });
    await assertVisible(page.getByText("增强账户安全", { exact: true }), "optional TOTP offer");
    await button(page, "稍后设置").click();
    for (const [id, label, flow] of flows) {
      if (selected.size && !selected.has(id)) continue;
      await flow(page, state);
      completed.push(label);
    }

    assert.deepEqual({ pageErrors, httpErrors, failedRequests, externalRequests, unexpectedWebsockets },
      { pageErrors: [], httpErrors: [], failedRequests: [], externalRequests: [], unexpectedWebsockets: [] });
    console.log(JSON.stringify({ ok: true, steps: completed, writes: state.mutations.length }, null, 2));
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
