/**
 * 本地开发用的模拟控制 API（只在 `ARBITERN_MOCK=1 npm run dev` 时由 vite.config 挂载，不进入生产构建）。
 * 负责：按真实契约（src/api/contracts.ts）返回策略、价差历史、账户、记录与控制流快照，行情每秒漂移，
 * 支持策略的状态 / 参数更新与清仓，便于在没有交易所账户时验证界面。
 * 不负责：任何真实下单、鉴权或持久化；数据只在开发服务器进程内存中，重启即恢复初始样例。
 */
import { createHash } from "node:crypto";
import type { IncomingMessage, ServerResponse } from "node:http";
import type { Duplex } from "node:stream";
import type { Plugin } from "vite";

type Json = Record<string, unknown>;
const BASE = "/api/v1";
const H8 = 8 * 3_600_000;
const H1 = 3_600_000;

/* ---------- 市场与品种 ---------- */
interface MarketDef { venue: string; spot: boolean; quote: string; interval: number | null; funding: number | null }
const MARKETS: Record<string, MarketDef> = {
  "binance-spot": { venue: "binance", spot: true, quote: "USDT", interval: null, funding: null },
  "binance-futures": { venue: "binance", spot: false, quote: "USDT", interval: H8, funding: 0.0001 },
  "okx-spot": { venue: "okx", spot: true, quote: "USDT", interval: null, funding: null },
  "okx-futures": { venue: "okx", spot: false, quote: "USDT", interval: H8, funding: 0.000082 },
  "bybit-futures": { venue: "bybit", spot: false, quote: "USDT", interval: H8, funding: 0.0001 },
  "bitget-futures": { venue: "bitget", spot: false, quote: "USDT", interval: H8, funding: 0.000065 },
  "gate-futures": { venue: "gate", spot: false, quote: "USDT", interval: H8, funding: 0.000071 },
  "gate-spot": { venue: "gate", spot: true, quote: "USDT", interval: null, funding: null },
  "hyperliquid-futures": { venue: "hyperliquid", spot: false, quote: "USDC", interval: H1, funding: 0.000013 },
};
const PX: Record<string, number> = { BTC: 62400, ETH: 2420, SOL: 148.2, PEPE: 0.00001234, DOGE: 0.1234, XAU: 2652, CL: 68.84, PAXG: 2652 };

function pairView(market: string, pair: string, base: string) {
  const m = MARKETS[market];
  return {
    id: `${market}:${pair}`, market, name: pair,
    capabilities: { trade: { openLong: true, closeLong: true, openShort: !m.spot, closeShort: !m.spot }, settlesFunding: !m.spot, reduceExemptMinNotional: false,
      candles: { lastPrice: true, markPrice: !m.spot, indexPrice: !m.spot, premiumIndex: !m.spot } },
    base, quote: m.quote, settle: m.quote, tickSize: 0.01, lotSize: 0.0001, minNotional: 5,
    group: { name: base, underlying: base, divider: 1 },
  };
}

/* ---------- 策略样例 ---------- */
interface Leg { market: string; pair: string; base: string }
interface Strategy {
  id: string; name: string; a: Leg; b: Leg; strategy: string; status: string; params: Array<number | null>;
  ladder: unknown; center: number; vol: number; width: number; qty: [number, number] | null;
  entry: [number, number]; diag: { code: string; message: string } | null; execution: Json; closingAt: number | null;
}
const leg = (market: string, pair: string, base: string): Leg => ({ market, pair, base });
function execution(over: Json = {}): Json {
  return {
    card_options: { start_time_ms: 0, adjustment: null, transfer: null, disable_hl_reverse_close: false, price_alert: null, price_alert_only_rise: false, greater_price_alert: null, less_price_alert: null, rate_multiply: "1" },
    disable_open: false, disable_close: false, stop_loss: null, full_to_disable_open: false, ab_first: null,
    max_position_notional: "20000", min_order_notional: "12", max_order_notional: "30", slippage_ticks: 5, mode: "standard",
    long_leverage: null, short_leverage: 3, mmr_forbid_open: "0", mmr_force_reduce: "0", liq_forbid_open: "0", liq_force_reduce: "0", ...over,
  };
}
const SPREAD = "spread-threshold-position";
const STRATEGIES: Strategy[] = [
  { id: "h-btc-sf", name: "BTC", a: leg("binance-spot", "BTCUSDT", "BTC"), b: leg("okx-futures", "BTC-USDT-SWAP", "BTC"), strategy: SPREAD, status: "running", params: [null, 30, 5], ladder: null,
    center: 14, vol: 6, width: 2, qty: [0.25, 0.25], entry: [62110.5, 62299.4], diag: null, execution: execution({ long_leverage: null, short_leverage: 3 }), closingAt: null },
  { id: "h-btc-ff", name: "BTC", a: leg("binance-futures", "BTCUSDT", "BTC"), b: leg("bybit-futures", "BTCUSDT", "BTC"), strategy: SPREAD, status: "running", params: [null, 150, 40], ladder: null,
    center: 118, vol: 8, width: 3, qty: null, entry: [0, 0], diag: null, execution: execution({ max_position_notional: "30000", long_leverage: 3, short_leverage: 3 }), closingAt: null },
  { id: "h-eth-sf", name: "ETH", a: leg("okx-spot", "ETH-USDT", "ETH"), b: leg("binance-futures", "ETHUSDT", "ETH"), strategy: SPREAD, status: "running", params: [null, -10, -40],
    ladder: { open: [{ threshold: "-10", target_notional: "8000" }], close: [{ threshold: "-30", target_notional: "6000" }, { threshold: "-40", target_notional: "3000" }, { threshold: "-50", target_notional: "0" }] },
    center: -22, vol: 7, width: 2, qty: [2.06, 2.06], entry: [2416.2, 2412.0], diag: null, execution: execution({ max_position_notional: "10000", short_leverage: 2 }), closingAt: null },
  { id: "h-sol-fs", name: "SOL", a: leg("okx-futures", "SOL-USDT-SWAP", "SOL"), b: leg("gate-spot", "SOL_USDT", "SOL"), strategy: SPREAD, status: "disabled", params: [null, 20, 2], ladder: null,
    center: 5, vol: 3, width: 2, qty: null, entry: [0, 0], diag: null, execution: execution({ max_position_notional: "6000", long_leverage: 2, short_leverage: null }), closingAt: null },
  { id: "h-eth-ff", name: "ETH", a: leg("bybit-futures", "ETHUSDT", "ETH"), b: leg("okx-futures", "ETH-USDT-SWAP", "ETH"), strategy: SPREAD, status: "running", params: [null, 12, 1], ladder: null,
    center: 7, vol: 3, width: 1, qty: [3.0, 2.4], entry: [2418.6, 2420.1], diag: { code: "order-rejected", message: "OKX 拒单 51008：可用保证金不足" },
    execution: execution({ max_position_notional: "15000", long_leverage: 3, short_leverage: 3 }), closingAt: null },
  { id: "h-doge-ff", name: "DOGE", a: leg("gate-futures", "DOGE_USDT", "DOGE"), b: leg("bitget-futures", "DOGEUSDT", "DOGE"), strategy: SPREAD, status: "running", params: [null, 25, 2], ladder: null,
    center: 4, vol: 3, width: 2, qty: null, entry: [0, 0], diag: { code: "stale-bbo", message: "Gate 行情中断" }, execution: execution({ long_leverage: 2, short_leverage: 2 }), closingAt: null },
  { id: "h-pepe-sf", name: "PEPE", a: leg("binance-spot", "PEPEUSDT", "PEPE"), b: leg("bybit-futures", "PEPEUSDT", "PEPE"), strategy: SPREAD, status: "reduce-only", params: [null, 30, 4], ladder: null,
    center: 19, vol: 7, width: 3, qty: [800_000_000, 800_000_000], entry: [0.0000122, 0.0000124], diag: null, execution: execution({ max_position_notional: "12000", short_leverage: 3 }), closingAt: null },
  { id: "h-btc-hl", name: "BTC", a: leg("hyperliquid-futures", "BTC", "BTC"), b: leg("binance-futures", "BTCUSDT", "BTC"), strategy: SPREAD, status: "running", params: [null, 25, 2], ladder: null,
    center: 9, vol: 4, width: 2, qty: null, entry: [0, 0], diag: null, execution: execution({ long_leverage: 3, short_leverage: 3 }), closingAt: null },
  // 期汇（比值）样例：回归比例 1，入场 / 出场以相对它的偏离 % 表示（原始比值 A/B 存在 params 里）。
  { id: "h-xau-fr", name: "XAU - PAXG", a: leg("binance-futures", "XAUUSDT", "XAU"), b: leg("bybit-futures", "PAXGUSDT", "PAXG"), strategy: "futures-ratio-position", status: "disabled",
    params: [null, 0.998501, 0.9998, 1, 1], ladder: null,
    center: 8, vol: 3, width: 2, qty: [0.5, 0.5], entry: [4157.2, 4163.4], diag: null, execution: execution({ max_position_notional: "5000", long_leverage: 2, short_leverage: 2, stop_loss: "0.9972" }), closingAt: null },
];

/* ---------- 实时派生：中位价差按均值回归漂移，价格、指标、仓位由此算出 ---------- */
const live = new Map<string, number>(STRATEGIES.map((s) => [s.id, s.center]));
let lastStep = Date.now();
function step() {
  const now = Date.now();
  const n = Math.min(10, Math.floor((now - lastStep) / 1000));
  if (n <= 0) return;
  lastStep += n * 1000;
  for (const s of STRATEGIES) {
    if (s.diag?.code === "stale-bbo") continue;
    let v = live.get(s.id)!;
    for (let i = 0; i < n; i++) v += 0.05 * (s.center - v) + s.vol * 0.35 * gauss();
    live.set(s.id, v);
  }
  for (const s of STRATEGIES) if (s.closingAt && now >= s.closingAt) { s.qty = null; s.closingAt = null; s.status = "disabled"; }
}
function gauss() { let u = 0; let v = 0; while (!u) u = Math.random(); while (!v) v = Math.random(); return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v); }

function quotes(s: Strategy) {
  const mid = live.get(s.id)!, w = s.width;
  const aMid = PX[s.a.base] * (1 + Math.sin(Date.now() / 600_000) * 0.002);
  const bMid = aMid * (PX[s.b.base] / PX[s.a.base]) * (1 + mid / 10_000);
  const half = w / 20_000;
  return { aBid: aMid * (1 - half), aAsk: aMid * (1 + half), bBid: bMid * (1 - half), bAsk: bMid * (1 + half), aMid, bMid };
}
const nextSettle = (interval: number) => Math.ceil(Date.now() / interval) * interval;
function metrics(s: Strategy) {
  const q = quotes(s), ma = MARKETS[s.a.market], mb = MARKETS[s.b.market];
  const open = 10_000 * 2 * (q.bBid - q.aAsk) / (q.aAsk + q.bBid);
  const close = 10_000 * 2 * (q.bAsk - q.aBid) / (q.aBid + q.bAsk);
  const f = (m: MarketDef, v: number | null) => (m.spot || v == null ? null : String(v));
  return [String(open), String(q.aAsk), String(q.bBid), String(close),
    f(ma, 0.0001 + Math.sin(Date.now() / 20_000) * 0.00005), f(mb, 0.00012 + Math.cos(Date.now() / 30_000) * 0.00006), f(ma, ma.funding), f(mb, mb.funding),
    f(ma, ma.interval), f(mb, mb.interval), f(ma, ma.interval ? nextSettle(ma.interval) : null), f(mb, mb.interval ? nextSettle(mb.interval) : null),
    f(ma, 0.003), f(mb, 0.003), f(ma, -0.003), f(mb, -0.003)];
}
function side(s: Strategy, k: 0 | 1) {
  const l = k === 0 ? s.a : s.b, m = MARKETS[l.market], q = quotes(s), px = k === 0 ? q.aMid : q.bMid;
  const qty = s.qty?.[k] ?? 0, entry = s.entry[k];
  const pnl = qty ? (k === 0 ? qty * (px - entry) : qty * (entry - px)) : 0;
  const liq = m.spot || !qty ? null : k === 0 ? px * 0.72 : px * 1.28;
  const now = Date.now() * 1e6;
  const metric = (kind: string, value: string | null) => ({ kind, value, currency: null, margin_mode: "cross", observed_at_ns: now, source: "mock", status: value == null ? "unavailable" : "fresh" });
  return {
    leg: { market: l.market, pair: l.pair, account: `${m.venue}-main` },
    pair: pairView(l.market, l.pair, l.base),
    position: { pair: l.pair, direction: m.spot ? null : k === 0 ? "buy" : "sell", quantity: qty, liqPrice: liq, notional: qty * px, entryPrice: qty ? entry : null,
      valuationPrice: px, valuationSource: "last", priceChangeRate: qty ? (px - entry) / entry : null, unrealizedPnl: qty ? pnl : 0 },
    risk: m.spot ? { positionState: "not_applicable", positionMetrics: [], accountMetrics: [], liquidationDistance: null }
      : { positionState: qty ? "active" : "flat", positionMetrics: qty ? [metric("liquidation_price", String(liq)), metric("maintenance_margin_rate", "0.004")] : [],
        accountMetrics: [metric("account_maintenance_ratio", "0.08")], liquidationDistance: qty ? metric("liquidation_distance", String(0.28)) : null },
    allocation: null,
  };
}
function record(s: Strategy) {
  const a = side(s, 0), b = side(s, 1), hasPos = !!s.qty;
  const notionalA = a.position.quantity * (s.entry[0] || 0), notionalB = b.position.quantity * (s.entry[1] || 0);
  return {
    name: s.name,
    hedging: { id: s.id, long: a.leg, short: b.leg, scale: 1, quantity: s.closingAt ? 0 : s.qty?.[0] ?? 0, status: s.status, strategy: s.strategy, params: s.params, positionLadder: s.ladder, createdAt: Date.now() - 86_400_000 },
    execution: s.execution,
    // 有平仓阶梯的卡片模拟后端运行时：第 2 档按最小数量单位无法下单，生效档为清零档。
    runtime_state: (s.ladder as { close?: Array<{ threshold: string }> } | null)?.close?.length
      ? { worker_running: true, stopped: false, single_leg: false, disable_open: false, risk_reduction: false, risk_recovery_used: false, ab_pending: null, pending: [], rebalance: null,
        close_ladder: { index: 2, threshold: (s.ladder as { close: Array<{ threshold: string }> }).close[2]?.threshold ?? null, unexecutable: [1] } }
      : null,
    execution_diagnostic: s.diag,
    episode_count: hasPos ? 3 : 1,
    latest_episode: hasPos ? { id: `${s.id}-ep`, status: "open",
      accounting: { longCashFlow: -notionalA, longBasisNotional: notionalA, longFee: -notionalA * 0.0004, longFunding: 0, shortCashFlow: notionalB, shortBasisNotional: -notionalB, shortFee: -notionalB * 0.0004, shortFunding: 3.1 },
      open_spread_bps: s.params[1], close_spread_bps: null, open_ratio: s.entry[0] / s.entry[1], close_ratio: null } : null,
    futures_ratio: s.strategy === "futures-ratio-position" ? (() => { const q = quotes(s); return { open_ratio: q.aAsk / q.bBid, close_ratio: q.aBid / q.bAsk, open_spread_bps: null, close_spread_bps: null }; })() : null,
    long: a, short: b,
    metrics: metrics(s),
  };
}

/* ---------- 价差历史：按周期生成开 / 平两个方向的桶 ---------- */
const PERIOD: Record<string, number> = { "1m": 60_000, "5m": 300_000, "15m": 900_000, "30m": 1_800_000, "1h": H1, "4h": 4 * H1, "12h": 12 * H1, "1d": 24 * H1 };
function history(id: string, period: string) {
  const s = STRATEGIES.find((x) => x.id === id);
  const p = PERIOD[period] ?? 300_000, n = 120, to = Math.floor(Date.now() / p) * p, buckets: Json[] = [];
  let v = s ? s.center : 0, seed = id.length * 9301;
  const rnd = () => { seed = (seed * 9301 + 49297) % 233280; return seed / 233280 - 0.5; };
  for (let i = n - 1; i >= 0; i--) {
    v += 0.08 * ((s?.center ?? 0) - v) + (s?.vol ?? 3) * 0.9 * rnd();
    const t = to - i * p, w = s?.width ?? 2, val = i === 0 ? live.get(id) ?? v : v;
    // 与后端一致：“先卖 A”方向存的是卖 A 买 B 的可成交价差，即出场价差的相反数。
    for (const [direction, off, sign] of [["buy_first_sell_second", -w, 1], ["sell_first_buy_second", w, -1]] as const) {
      const c = String(sign * (val + off));
      buckets.push({ direction, timestamp: t, open_bps: c, high_bps: c, low_bps: c, close_bps: c, sample_count: 10 });
    }
  }
  return { source: "hedging", id, period, from: to - n * p, to, buckets, price_points: [], key_points: [] };
}

/* ---------- 账户、记录与快照 ---------- */
const ACCOUNTS = ["binance", "okx", "bybit", "bitget", "gate", "hyperliquid"].map((venue) => ({
  id: `${venue}-main`, venue, enabled_markets: venue === "hyperliquid" ? ["futures"] : ["spot", "futures"], available_markets: ["spot", "futures"], disabled: false,
  exchange_account_id: `${venue}-main`, alias: venue === "binance" ? "主账户" : `${venue}-1`, key_hint: "****", verification_status: "verified", verified_at: new Date().toISOString(),
  funds_permission_enabled: false, wallet_profile: "standard",
  runtime: { phase: "running", snapshot_revision: 1, stream_attempts: 1, stream_events: 10, last_snapshot_at: new Date().toISOString(),
    markets: (venue === "hyperliquid" ? ["futures"] : ["spot", "futures"]).map((market_type) => ({ market_type, phase: "running", status_message: "", snapshot_revision: 1, stream_attempts: 1, stream_events: 10 })) },
}));
const EQUITY: Record<string, number> = { binance: 52310.4, okx: 31205.88, bybit: 18940.12, gate: 9120, bitget: 8733.82, hyperliquid: 8120 };
let revision = 1;
const records: Json[] = [
  { id: "r1", kind: "fill", summary: "BTC 成交 · Binance 现货 买入 0.0004 @ 62,603.1", occurred_at: new Date(Date.now() - 60_000).toISOString() },
  { id: "r2", kind: "order", summary: "BTC 订单 · OKX 永续 卖出 0.0004 已成交", occurred_at: new Date(Date.now() - 62_000).toISOString() },
  { id: "r3", kind: "funding", summary: "ETH 资金费 · Binance 合约 +1.56 USDT", occurred_at: new Date(Date.now() - 3_600_000).toISOString() },
  { id: "r4", kind: "system", summary: "ETH 策略执行错误：OKX 拒单 51008", occurred_at: new Date(Date.now() - 600_000).toISOString() },
];
const settings = { indicators: 0, thresholds: 0, strategies: STRATEGIES.length, statistics: 0, accounts: ACCOUNTS.length, tokens: 0 };
/** 一个只看行情的自选组合（Aster 合约 ⇄ Gate 合约），/opportunity-metrics 按 HEDGING_CARD_METRICS 顺序给出两腿资金费。 */
const WATCH = { id: "mock-watch-1", symbol: "PTB", direction: "long_a_short_b",
  a_leg: { instrument: "PTBUSDT", venue: "aster", market_type: "futures", size: "100" },
  b_leg: { instrument: "PTB_USDT", venue: "gate", market_type: "futures", size: "100" } };
const watchOpportunity = () => ({ ...WATCH, status: "live", a_leg: { ...WATCH.a_leg, price: "0.0500" }, b_leg: { ...WATCH.b_leg, price: "0.0514" },
  gross_spread_bps: String(270 + Math.sin(Date.now() / 60_000) * 10), key_spread_threshold_bps: null, age_ms: 0, observed_at: new Date().toISOString() });
const watchMetrics = () => [{ id: WATCH.id, metrics: [null, null, null, null, "0.0001", "-0.0002", "0.00005", "-0.00042",
  String(8 * 3_600_000), String(4 * 3_600_000), String(nextSettle(8 * 3_600_000)), String(nextSettle(4 * 3_600_000)), null, null, null, null, null, null] }];
const bootstrap = () => ({ revision, generated_at: new Date().toISOString(), opportunities: [watchOpportunity()], records, settings });
const latency = () => ({ generated_at: new Date().toISOString(), source: "order_request",
  items: ACCOUNTS.map((a) => ({ venue: a.venue, label: a.venue, market_type: null, status: "acknowledged", rtt_ms: 10 + Math.round(Math.random() * 40), measured_at: new Date().toISOString() })) });

/* ---------- 路由 ---------- */
function send(res: ServerResponse, status: number, body?: unknown) {
  res.statusCode = status;
  res.setHeader("Content-Type", "application/json");
  res.end(body === undefined ? "" : JSON.stringify(body));
}
let mcpEnabled = false;
const MCP_TOOLS = [
  ["search_catalog", "read:catalog", true], ["list_catalog_groups", "read:catalog", true], ["get_market_specs", "read:catalog", true],
  ["get_market_snapshot", "read:markets", true], ["get_funding", "read:markets", true], ["get_candles", "read:markets", true],
  ["get_rate_history", "read:markets", true], ["list_granted_cards", "read:cards", true], ["get_card", "read:cards", true],
  ["card_command", "cmd:cards", false], ["get_self_check", "read:selfcheck", true], ["run_self_check", "run:selfcheck", false],
].map(([name, scope, readOnly]) => ({ name, scope, readOnly }));
function readBody(req: IncomingMessage): Promise<Json> {
  return new Promise((resolve) => {
    let data = "";
    req.on("data", (c) => { data += c; });
    req.on("end", () => { try { resolve(data ? JSON.parse(data) : {}); } catch { resolve({}); } });
  });
}
let enrolled = false, authed = false;
async function handle(req: IncomingMessage, res: ServerResponse) {
  step();
  const url = new URL(req.url ?? "/", "http://mock");
  const path = url.pathname.replace(BASE, "");
  const method = req.method ?? "GET";
  const hedging = path.match(/^\/hedgings\/([^/]+)(\/[a-z-]+)?$/);
  // ARBITERN_MOCK_AUTH=setup 走独立模式首次绑定（初始化码 ABCD-EFGH，验证码 123456）；=login 只走登录。
  const mockAuth = process.env.ARBITERN_MOCK_AUTH;
  if (mockAuth) {
    if (path === "/mock/reset-auth") { enrolled = false; authed = false; return send(res, 204); }
    if (path === "/setup/status") return send(res, 200, { standalone: true, auth_required: !authed, totp_enabled: mockAuth === "login" || enrolled });
    if (path === "/auth/session") return authed ? send(res, 200, { totp_enabled: true }) : send(res, 401, { error: { code: "totp_required", message: "需要验证" } });
    if (path === "/setup" && method === "POST") {
      const body = await readBody(req);
      if (String(body.setup_code ?? "").toUpperCase().replace(/[-\s]/g, "") !== "ABCDEFGH") return send(res, 400, { error: { code: "invalid_setup_code", message: "初始化码无效" } });
      return send(res, 200, { secret: "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXQ", otpauth_uri: "otpauth://totp/Arbitern:console?secret=JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXQ&issuer=Arbitern" });
    }
    if ((path === "/setup/confirm" || path === "/auth/login") && method === "POST") {
      const body = await readBody(req);
      if (String(body.code ?? body.totp_code) !== "123456") return send(res, 400, { error: { code: "invalid_totp_code", message: "验证码无效" } });
      if (path === "/setup/confirm") enrolled = true; else authed = true;
      return send(res, 200, { totp_enabled: true });
    }
  }
  if (path === "/setup/status") return send(res, 200, { totp_enabled: false, auth_required: false });
  if (path === "/auth/session") return send(res, 200, { totp_enabled: false });
  if (path === "/bootstrap") return send(res, 200, bootstrap());
  if (path === "/execution-api-latency") return send(res, 200, latency());
  if (path === "/records") return send(res, 200, records);
  if (path === "/hedgings" && method === "GET") {
    const search = (url.searchParams.get("search") ?? "").toUpperCase(), statuses = url.searchParams.getAll("statuses");
    const items = STRATEGIES.filter((s) => (!search || s.name.includes(search)) && (!statuses.length || statuses.includes(s.status))).map(record);
    return send(res, 200, { items, cursor: null });
  }
  if (hedging && method === "PUT" && !hedging[2]) {
    const s = STRATEGIES.find((x) => x.id === hedging[1]);
    if (!s) return send(res, 404, { error: { code: "not_found", message: "策略不存在" } });
    const body = await readBody(req);
    if (typeof body.name === "string") s.name = body.name;
    if (typeof body.status === "string") s.status = body.status;
    if (Array.isArray(body.params)) s.params = body.params.map((v) => (v == null ? null : Number(v)));
    if ("position_ladder" in body) s.ladder = body.position_ladder ?? null;
    for (const k of Object.keys(s.execution)) if (k in body) s.execution[k] = body[k];
    if (body.execution_mode) s.execution.mode = body.execution_mode;
    return send(res, 204);
  }
  if (hedging?.[2] === "/close" && method === "POST") {
    const s = STRATEGIES.find((x) => x.id === hedging[1]);
    // 与后端一致：人工全平先持久化为只减仓 + 数量 0，两腿平完后才落为暂停。
    if (s) { s.closingAt = Date.now() + 8000; s.status = "reduce-only"; }
    return send(res, 204);
  }
  const ep = path.match(/^\/episodes\/([^/]+)-ep\/(fills|fundings)$/);
  if (ep) {
    const s = STRATEGIES.find((x) => x.id === ep[1]);
    const t0 = Date.now();
    const items = !s?.qty ? [] : ep[2] === "fills"
      ? [0, 1].map((k) => ({ side: k ? "short" : "long", item: { id: `${s.id}-f${k}`, order: `o${k}`, pair: k ? s.b.pair : s.a.pair, quantity: s.qty![k], price: s.entry[k], fee: -0.4, feeAsset: "USDT", reason: "user", timestamp: t0 - 3_600_000 } }))
      : [{ side: "short", item: { id: `${s.id}-fd`, pair: s.b.pair, amount: 1.56, asset: "USDT", timestamp: t0 - 1_800_000 } }];
    return send(res, 200, { items, cursor: null });
  }
  if (hedging?.[2] === "/adjustments") return send(res, 200, { items: [], cursor: null });
  if (path === "/spread-history") return send(res, 200, history(url.searchParams.get("id") ?? "", url.searchParams.get("period") ?? "5m"));
  if (path === "/account-diagnostics") return send(res, 200, ACCOUNTS);
  const state = path.match(/^\/account-diagnostics\/([^/]+)\/state$/);
  if (state) return send(res, 200, { revision: 1, positions: [], balances: [], orders: [] });
  if (path === "/accounts/equity") {
    const body = await readBody(req), venue = String(body.venue ?? "");
    return send(res, 200, { items: [{ name: "统一账户", markets: ["spot", "futures"], equity: EQUITY[venue] ?? null }] });
  }
  if (path === "/host-metrics/history") {
    // 模拟历史：每分钟一点（7 天每 10 分钟），中间留一段停机缺口；CPU 白天高、夜里低，内存缓慢上涨，磁盘逐渐变满。
    const range = new URL(req.url ?? "", "http://x").searchParams.get("range") ?? "24h";
    const span = { "1h": 3_600_000, "24h": 86_400_000, "7d": 7 * 86_400_000 }[range] ?? 86_400_000;
    const step = range === "7d" ? 600_000 : 60_000, gb = 1024 ** 3, now = Date.now();
    const points = [];
    for (let at = Math.floor((now - span) / step) * step + step; at <= now; at += step) {
      const k = (at - (now - span)) / span;
      if (k > 0.42 && k < 0.47) continue;
      const h = at / 3_600_000;
      points.push({
        at_ms: at,
        cpu_percent: Math.round(Math.max(2, 22 + 14 * Math.sin(h / 3.8) + 9 * Math.sin(at / 410_000) + (Math.sin(at / 97_000) > 0.97 ? 50 : 0)) * 10) / 10,
        memory: { used_bytes: Math.round((5.6 + 1.2 * k + 0.25 * Math.sin(at / 900_000)) * gb), total_bytes: 16 * gb },
        disk: { used_bytes: Math.round((66 + 5.4 * k) * gb), total_bytes: 200 * gb },
      });
    }
    return send(res, 200, { range, step_ms: step, points });
  }
  if (path === "/host-metrics") {
    // 模拟一台 4 核 16 GB、200 GB 磁盘的机器：CPU 在 8–40% 之间缓慢起伏，内存与磁盘基本不变。
    const s = Date.now() / 1000, gb = 1024 ** 3;
    return send(res, 200, {
      cpu_percent: Math.round((24 + 16 * Math.sin(s / 9)) * 10) / 10,
      memory: { used_bytes: Math.round((6.2 + 0.3 * Math.sin(s / 30)) * gb), total_bytes: 16 * gb },
      disk: { used_bytes: Math.round(71.4 * gb), total_bytes: 200 * gb },
    });
  }
  if (path === "/account-routes" || path === "/market-routes" || path === "/coin-name-mappings" || path === "/log-levels") return send(res, 200, []);
  if (path === "/logs" || path === "/episodes") return send(res, 200, { items: [], cursor: null });
  if (path === "/catalog") {
    // 只模拟全目录搜索的一页：几个交易所的同一标的现货/永续，供添加价差弹窗演示。
    if (url.searchParams.get("venue")) return send(res, 200, { version: 1, total: 0, items: [] });
    const base = (url.searchParams.get("search") || "BTC").toUpperCase().replace(/USDT$/, "");
    const items = [
      { venue: "binance", market_type: "spot", kind: "spot", instrument: `${base}USDT` },
      { venue: "binance", market_type: "usdm_futures", kind: "contract", instrument: `${base}USDT` },
      { venue: "okx", market_type: "swap", kind: "contract", instrument: `${base}-USDT-SWAP` },
      { venue: "bybit", market_type: "futures", kind: "contract", instrument: `${base}USDT` },
      { venue: "gate", market_type: "futures", kind: "contract", instrument: `${base}_USDT` },
    ].map((m) => ({ ...m, base_asset: base, quote_asset: "USDT", name: `${base}/USDT` }));
    return send(res, 200, { version: 1, total: items.length, items });
  }
  if (path === "/catalog/stats") {
    // 与后端一致：现货没有持仓字段；gate 模拟“不支持”，不返回该品种。
    if (url.searchParams.get("venue") === "gate") return send(res, 200, []);
    const spot = url.searchParams.get("market_type") === "spot";
    return send(res, 200, (url.searchParams.get("instruments") ?? "").split(",").filter(Boolean).map((instrument, i) => ({
      instrument, last_price: "64000", base_volume_24h: String(12345.6 + i), quote_volume_24h: String(790_123_456 + i * 1e7),
      ...(spot ? {} : { open_interest: "40434.3", open_interest_value: "2587795200" }),
    })));
  }
  if (path === "/card/settings") return send(res, 200, { settings: { max_hold: "0", mmr_forbid_open: "0", mmr_force_reduce: "0", liq_forbid_open: "0", liq_force_reduce: "0", adl_liq_clean: false }, configured: false, held_cost: "0" });
  if (path === "/mcp") {
    if (method === "PUT") mcpEnabled = Boolean(((await readBody(req)) as { enabled?: boolean }).enabled);
    return send(res, 200, { enabled: mcpEnabled, path: "/api/core/v1/mcp", tools: MCP_TOOLS });
  }
  if (path === "/trading-reset") return send(res, 200, { phase: "idle", message: "", results: [] });
  if (path === "/markets/minimum-pair-order-amount" || path === "/markets/minimum-order-amount") return send(res, 200, "5");
  if (path === "/markets/leverage-limits") return send(res, 200, { min: "1", max: "50", step: "1" });
  if (path === "/opportunities" && method === "POST") return send(res, 201, { opportunity_id: `mock-opp-${Date.now()}` });
  if (path === "/opportunity-metrics") return send(res, 200, watchMetrics());
  if (path === "/markets/halted") return send(res, 200, []);
  if (path === "/markets/minute-candles") return minuteCandles(res, url.searchParams);
  if (path === "/markets/rate-history") return rateHistory(res, url.searchParams);
  return send(res, 404, { error: { code: "mock_missing", message: `模拟接口未实现：${method} ${path}` } });
}

/* ---------- 溢价指数 / 已结算资金费率历史：Kraken 溢价与现货无公开历史（501）；gate-futures 模拟读取失败（503） ---------- */
function rateHistory(res: ServerResponse, q: URLSearchParams) {
  const market = q.get("market") ?? "", pair = q.get("pair") ?? "", kind = q.get("kind") ?? "premium";
  const from = Number(q.get("from")), to = Math.min(Number(q.get("to")), Date.now());
  if (market.endsWith("-spot") || (market === "kraken-futures" && kind === "premium"))
    return send(res, 501, { error: { code: "rate_history_unsupported", message: "该市场没有公开的历史数据" } });
  if (market === "gate-futures") return send(res, 503, { error: { code: "rate_history_unavailable", message: "该市场历史暂不可用" } });
  const seed = [...`${market}${pair}`].reduce((n, c) => n + c.charCodeAt(0), 0);
  const hourly = market === "hyperliquid-futures", points: Array<{ timestamp: number; value: string }> = [];
  if (kind === "premium") {
    const step = hourly ? 3_600_000 : 60_000;
    for (let t = Math.ceil(from / step) * step; t < to - 60_000; t += step)
      points.push({ timestamp: t, value: (0.0002 * Math.sin(t / 5_400_000 + seed) - 0.0001 + 0.00003 * Math.sin(t / 300_000 + seed * 3)).toFixed(8) });
  } else {
    const step = hourly ? 3_600_000 : 28_800_000;
    for (let t = Math.ceil(from / step) * step; t < to; t += step)
      points.push({ timestamp: t, value: ((hourly ? 0.0000125 : 0.0001) * (1 + 0.6 * Math.sin(t / 86_400_000 + seed))).toFixed(8) });
  }
  return send(res, 200, { market, pair, kind, from, to, points });
}

/* ---------- 机会页的上游推送（模拟机会服务器）：每个币在若干交易所 / 产品上的一腿盘口，每次读取小幅漂移 ---------- */
/* ---------- 控制流 WebSocket：最小握手，只下发快照与心跳 ---------- */
function wsFrame(text: string): Buffer {
  const payload = Buffer.from(text);
  const len = payload.length;
  const head = len < 126 ? Buffer.from([0x81, len]) : len < 65_536 ? Buffer.from([0x81, 126, len >> 8, len & 255])
    : Buffer.concat([Buffer.from([0x81, 127]), Buffer.from([0, 0, 0, 0, (len >>> 24) & 255, (len >>> 16) & 255, (len >>> 8) & 255, len & 255])]);
  return Buffer.concat([head, payload]);
}
function upgrade(req: IncomingMessage, socket: Duplex) {
  const key = req.headers["sec-websocket-key"];
  if (typeof key !== "string") { socket.destroy(); return; }
  const accept = createHash("sha1").update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest("base64");
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  socket.write(wsFrame(JSON.stringify({ type: "snapshot", data: bootstrap() })));
  socket.on("data", (chunk: Buffer) => { if ((chunk[0] & 0x0f) === 0x8) socket.end(); });
  socket.on("error", () => socket.destroy());
}

export function devMock(): Plugin {
  return {
    name: "arbitern-dev-mock",
    apply: "serve",
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        if (!req.url?.startsWith(BASE)) return next();
        void handle(req, res);
      });
      server.httpServer?.on("upgrade", (req, socket) => {
        if (req.url?.startsWith(`${BASE}/stream`)) upgrade(req, socket);
      });
    },
  };
}

/** 模拟 1 分钟成交线：同一公共走势（几条正弦叠加）加每个品种自己的小幅偏离，供截面价差页演示共振与偏离；只按时间确定，刷新不跳变。 */
function minuteCandles(res: ServerResponse, q: URLSearchParams) {
  const pair = q.get("pair") ?? "", from = Number(q.get("from")), to = Math.min(Number(q.get("to")), Date.now());
  let h = 0;
  for (const c of pair) h = (h * 31 + c.charCodeAt(0)) >>> 0;
  const phase = (h % 1000) / 1000 * Math.PI * 2, base = 20 + (h % 400);
  const px = (t: number) => {
    const d = t / 86_400_000;
    const common = 0.04 * Math.sin(d * 2.1) + 0.015 * Math.sin(d * 9.7 + 1.3) + 0.006 * Math.sin(d * 41 + 0.4);
    const own = 0.008 * Math.sin(d * 5.3 + phase) + 0.004 * Math.sin(d * 23 + phase * 2);
    return base * Math.exp(common * (0.8 + (h % 5) / 10) + own);
  };
  // 与后端一致：interval=5m 时把闭合 1m 按 UTC 5 分钟桶聚合，并返回最新一根 1m 的开盘时间。
  const bucket = q.get("interval") === "5m" ? 300_000 : 60_000;
  // 成交额（计价币）：按纽约盘中放大，模拟时段差异；5m 为所含 1m 之和。
  const vol = (t: number) => { const hh = new Date(t).getUTCHours(); return (hh >= 14 && hh < 21 ? 5 : 1) * (1 + (h % 7) / 10) * 1000; };
  const candles: { timestamp: number; open: string; high: string; low: string; close: string; volume: string }[] = [];
  let last: number | null = null;
  for (let t = Math.ceil(from / 60_000) * 60_000; t + 60_000 <= to; t += 60_000) {
    const o = px(t), c = px(t + 60_000), start = Math.floor(t / bucket) * bucket, prev = candles[candles.length - 1];
    last = t;
    if (prev && prev.timestamp === start) {
      prev.high = Math.max(+prev.high, o, c).toFixed(4); prev.low = Math.min(+prev.low, o, c).toFixed(4); prev.close = c.toFixed(4); prev.volume = String(+prev.volume + vol(t));
    } else candles.push({ timestamp: start, open: o.toFixed(4), high: Math.max(o, c).toFixed(4), low: Math.min(o, c).toFixed(4), close: c.toFixed(4), volume: String(vol(t)) });
  }
  return send(res, 200, { market: q.get("market") ?? "", pair, interval: bucket === 60_000 ? "1m" : "5m", from, to, last_minute: last, candles });
}
