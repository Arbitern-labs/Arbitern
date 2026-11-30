/* 方案 A 原型的模拟数据与纯函数：交易所、品种目录、钱包、价差序列和演示记录。
   全部为示意数据，不代表真实品种是否上线；数值用浮点，生产实现须改用十进制。 */
'use strict';

const VENUES = {
  binance: { name: 'Binance', short: 'BN', lat: 12 },
  okx: { name: 'OKX', short: 'OKX', lat: 18 },
  bybit: { name: 'Bybit', short: 'BYB', lat: 24 },
  bitget: { name: 'Bitget', short: 'BG', lat: 31 },
  gate: { name: 'Gate', short: 'GT', lat: null },
  hyperliquid: { name: 'Hyperliquid', short: 'HL', lat: 46 },
  aster: { name: 'Aster', short: 'AST', lat: 38 },
  kraken: { name: 'Kraken', short: 'KR', lat: 182 },
};
const VENUE_ORDER = Object.keys(VENUES);
const PRODUCTS = {
  spot: { name: '现货', short: '现' },
  perp: { name: '永续', short: '永' },
  delivery: { name: '交割', short: '交' },
};
const WALLETS = {
  'binance:spot': '主账户', 'binance:perp': '主账户', 'binance:delivery': '主账户',
  'okx:spot': 'okx-1', 'okx:perp': 'okx-1',
  'bybit:perp': 'bybit-uta', 'bybit:delivery': 'bybit-uta',
  'gate:spot': 'gate-1', 'gate:perp': 'gate-1',
  'bitget:perp': 'bitget-1',
  'hyperliquid:perp': 'hl-main',
};
/** 各交易所账户的示意权益与已用保证金（USDT）；状态栏的权益为合计，设置页按交易所展示。 */
const EQUITY = { binance: [52310.40, 14820], okx: [31205.88, 9310], bybit: [18940.12, 6120], gate: [9120.00, 2050], bitget: [8733.82, 2840], hyperliquid: [8120.00, 1960] };
/** 示意费率（%）：[挂单, 吃单]，按交易所与产品。 */
const FEES = {
  binance: { spot: [0.075, 0.075], perp: [0.018, 0.045], delivery: [0.018, 0.045] }, okx: { spot: [0.08, 0.1], perp: [0.02, 0.05] },
  bybit: { perp: [0.02, 0.055], delivery: [0.02, 0.055] }, gate: { spot: [0.09, 0.09], perp: [0.015, 0.05] }, bitget: { perp: [0.02, 0.06] },
  hyperliquid: { perp: [0.015, 0.045] }, aster: { perp: [0.01, 0.035] }, kraken: { spot: [0.25, 0.4] },
};
const BASE_PX = { BTC: 62400, ETH: 2420, XAU: 2652, CL: 68.84, PEPE: 0.00001234, SOL: 148.2, DOGE: 0.1234, SKHYNIX: 186.5 };
const FUNDING = { binance: [0.0100, 8], okx: [0.0082, 8], bybit: [0.0100, 8], bitget: [0.0065, 8], gate: [0.0071, 8], hyperliquid: [0.0013, 1], aster: [0.0100, 8], kraken: [0.0040, 1] };
const TFS = [['1m', 60], ['5m', 300], ['15m', 900], ['1h', 3600], ['4h', 14400], ['1d', 86400]];
const TABS = [['pos', '持仓'], ['orders', '订单'], ['fills', '成交'], ['funding', '资金费'], ['episodes', '回合'], ['logs', '日志']];
const SPEEDS = [['standard', '标准'], ['fast', '快速'], ['steady', '稳健']];

function mk(venue, product, symbol, base, quote, extra = {}) {
  return { id: `${venue}:${product}:${symbol}`, venue, product, symbol, base, quote, unit: 1, ...extra };
}

const CATALOG = [
  mk('binance', 'spot', 'BTCUSDT', 'BTC', 'USDT'), mk('binance', 'spot', 'BTCUSDC', 'BTC', 'USDC'),
  mk('binance', 'perp', 'BTCUSDT', 'BTC', 'USDT'), mk('binance', 'perp', 'BTCUSDC', 'BTC', 'USDC'),
  mk('binance', 'delivery', 'BTCUSDT_261225', 'BTC', 'USDT', { expiry: '2026-12-25' }),
  mk('okx', 'spot', 'BTC-USDT', 'BTC', 'USDT'), mk('okx', 'perp', 'BTC-USDT-SWAP', 'BTC', 'USDT'),
  mk('bybit', 'perp', 'BTCUSDT', 'BTC', 'USDT'), mk('bybit', 'delivery', 'BTCUSDT-25DEC26', 'BTC', 'USDT', { expiry: '2026-12-25' }),
  mk('gate', 'spot', 'BTC_USDT', 'BTC', 'USDT'), mk('gate', 'perp', 'BTC_USDT', 'BTC', 'USDT'),
  mk('bitget', 'perp', 'BTCUSDT', 'BTC', 'USDT'), mk('hyperliquid', 'perp', 'BTC', 'BTC', 'USDC'),
  mk('aster', 'perp', 'BTCUSDT', 'BTC', 'USDT'), mk('kraken', 'spot', 'XBTUSD', 'BTC', 'USD'),
  mk('binance', 'spot', 'ETHUSDT', 'ETH', 'USDT'), mk('binance', 'perp', 'ETHUSDT', 'ETH', 'USDT'),
  mk('binance', 'perp', 'ETHUSDC', 'ETH', 'USDC'), mk('binance', 'delivery', 'ETHUSDT_261225', 'ETH', 'USDT', { expiry: '2026-12-25' }),
  mk('okx', 'perp', 'ETH-USDT-SWAP', 'ETH', 'USDT'), mk('bybit', 'perp', 'ETHUSDT', 'ETH', 'USDT'), mk('gate', 'spot', 'ETH_USDT', 'ETH', 'USDT'),
  mk('bitget', 'perp', 'XAUUSDT', 'XAU', 'USDT'), mk('bybit', 'perp', 'XAUUSDT', 'XAU', 'USDT'),
  mk('bybit', 'perp', 'CLUSDT', 'CL', 'USDT'), mk('hyperliquid', 'perp', 'xyz:CL', 'CL', 'USDC'),
  mk('binance', 'spot', 'PEPEUSDT', 'PEPE', 'USDT'), mk('binance', 'perp', '1000PEPEUSDT', 'PEPE', 'USDT', { unit: 1000 }),
  mk('bybit', 'perp', '1000PEPEUSDT', 'PEPE', 'USDT', { unit: 1000 }), mk('okx', 'perp', 'PEPE-USDT-SWAP', 'PEPE', 'USDT'),
  mk('hyperliquid', 'perp', 'xyz:SKHX', 'SKHYNIX', 'USDC', { mapped: true }), mk('aster', 'perp', 'SKHYNIXUSDT', 'SKHYNIX', 'USDT'),
  mk('gate', 'spot', 'SOL_USDT', 'SOL', 'USDT'), mk('binance', 'spot', 'SOLUSDT', 'SOL', 'USDT'),
  mk('binance', 'perp', 'SOLUSDT', 'SOL', 'USDT'), mk('okx', 'perp', 'SOL-USDT-SWAP', 'SOL', 'USDT'),
  mk('binance', 'spot', 'DOGEUSDT', 'DOGE', 'USDT'), mk('bitget', 'perp', 'DOGEUSDT', 'DOGE', 'USDT'),
];

const M = (id) => CATALOG.find((m) => m.id === id);
const wallet = (m) => WALLETS[`${m.venue}:${m.product}`] || null;
const isContract = (m) => m.product !== 'spot';
const ratioAllowed = (a, b) => isContract(b);
const symOf = (m) => `${m.venue.toUpperCase()}:${m.symbol}`;
const legShort = (m) => `${VENUES[m.venue].short} ${PRODUCTS[m.product].short}`;
const legLong = (m) => `${VENUES[m.venue].name} ${PRODUCTS[m.product].name}`;
/** 价差名称：规则里填了名称就用名称，否则用两腿的币名。 */
const labelOf = (s) => s.rule?.name || (s.a.base === s.b.base ? s.a.base : `${s.a.base} / ${s.b.base}`);
const quoteOf = (s) => (s.a.quote === s.b.quote ? s.a.quote : `${s.a.quote}/${s.b.quote}（名义）`);
const isStale = (s) => VENUES[s.a.venue].lat == null || VENUES[s.b.venue].lat == null;
const staleVenue = (s) => (VENUES[s.a.venue].lat == null ? s.a.venue : s.b.venue);
/** 前端唯一的六类换算点：A 腿产品 × B 腿产品 × 开平依据。原型只用于自检，不在界面展示。 */
const backendType = (a, b, basis) => (basis === 'ratio'
  ? `${isContract(a) ? 'F' : 'S'}R`
  : `${isContract(a) ? 'F' : 'S'}${isContract(b) ? 'F' : 'S'}`);

function hash(str) {
  let h = 2166136261;
  for (const c of str) { h ^= c.charCodeAt(0); h = Math.imul(h, 16777619); }
  return h >>> 0;
}
function rng(seed) {
  let t = seed >>> 0;
  return () => {
    t += 0x6D2B79F5;
    let r = Math.imul(t ^ (t >>> 15), 1 | t);
    r ^= r + Math.imul(r ^ (r >>> 7), 61 | r);
    return ((r ^ (r >>> 14)) >>> 0) / 4294967296;
  };
}
function gauss(r) {
  let u = 0, v = 0;
  while (!u) u = r();
  while (!v) v = r();
  return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v);
}

/** 均值回归的价差序列；x 为差价（%）或相对基准 R 的偏离（%）。最后一点始终等于实时值。 */
function series(s, tf) {
  if (s.cache[tf]) return s.cache[tf];
  const step = TFS.find((t) => t[0] === tf)[1];
  const r = rng(s.seed ^ hash(tf));
  const k = 0.08, sd = s.vol * 2.2, sig = sd * Math.sqrt(2 * k - k * k);
  let x = s.center + gauss(r) * sd;
  const end = Math.floor(Date.now() / 1000 / step) * step;
  const pts = [];
  for (let i = 0; i < 160; i++) {
    x += k * (s.center - x) + sig * gauss(r);
    pts.push({ t: (end - (159 - i) * step) * 1000, x });
  }
  for (let pass = 0; pass < 2; pass++) {
    const xs = pts.map((p) => p.x);
    for (let i = 1; i < xs.length - 1; i++) pts[i].x = (xs[i - 1] + xs[i] * 2 + xs[i + 1]) / 4;
  }
  if (s.live != null) pts[pts.length - 1].x = s.live;
  s.cache[tf] = pts;
  return pts;
}

/** 规则的高级参数默认值（对应现有控制台的策略表单）；新建规则与示意规则共用。 */
const ruleExtra = () => ({
  trig: 'line', name: '', reduceOnly: false, disOpen: false, disClose: false, fullStop: false, ab: 'auto',
  mmrOpen: 0, mmrReduce: 0, liqOpen: 0, liqReduce: 0, start: '', transfer: 'none', noRevClose: false,
  ladder: { open: [], close: [] }, adjOn: false, adjAt: '', adjEntry: null, adjExit: null, adjMin: null, adjMax: null,
  alertPct: null, alertUp: false, alertHi: null, alertLo: null, regress: null, rateMul: 1,
});
/** 示意的交易所最低开仓金额（计价币）。 */
const EX_MIN = { binance: 5, okx: 2, bybit: 5, gate: 3, bitget: 5, hyperliquid: 10, aster: 5, kraken: 5 };
function defaultRule(s, basis = s.basis) {
  const ratio = basis === 'ratio';
  return {
    status: 'paused', entry: ratio ? 0.80 : 0.30, exit: ratio ? 0.10 : 0.05,
    R: ratio ? (s.R ?? marketRatio(s)) : null, vr: 1,
    max: 10000, omin: 12, omax: 30,
    levA: isContract(s.a) ? 1 : null, levB: isContract(s.b) ? 1 : null,
    speed: 'standard', slip: 5, single: true, stop: null, ...ruleExtra(),
  };
}
const marketRatio = (s) => +(BASE_PX[s.a.base] / BASE_PX[s.b.base]).toFixed(4);

function mkSpread(id, aId, bId, o = {}) {
  const a = M(aId), b = M(bId);
  const s = {
    id, a, b, basis: 'spread', center: 0, vol: 0.04, h: 0.018, seed: hash(id + aId + bId), cache: {},
    rule: null, pos: null, err: null, imb: null, closing: false, R: null, aMid: BASE_PX[a.base], live: null, ...o,
  };
  if (s.basis === 'ratio' && s.R == null) s.R = s.rule?.R ?? marketRatio(s);
  const pts = series(s, '15m');
  s.live = pts[pts.length - 1].x;
  return s;
}

const RULE = (o = {}) => ({
  status: 'running', entry: 0.30, exit: 0.05, R: null, vr: 1, max: 20000, omin: 12, omax: 30,
  levA: 1, levB: 3, speed: 'standard', slip: 5, single: true, stop: null, ...ruleExtra(), ...o,
});

function demoData() {
  const now = Date.now();
  const ago = (sec) => now - sec * 1000;
  const spreads = [
    mkSpread('s1', 'binance:spot:BTCUSDT', 'okx:perp:BTC-USDT-SWAP', {
      center: 0.17, vol: 0.05, rule: RULE({ levA: null }),
      pos: { a: { side: 'long', qty: 0.25, entry: 62110.5, liq: null }, b: { side: 'short', qty: 0.25, entry: 62299.4, liq: 79850 }, funding: 3.10, fee: -4.86, realized: 0, fillIn: 0.304, ep: 12 },
    }),
    mkSpread('s2', 'okx:spot:BTC-USDT', 'binance:perp:ETHUSDT', {
      basis: 'ratio', R: 25.8, center: 0.42, vol: 0.11, h: 0.03,
      rule: RULE({ entry: 0.80, exit: 0.10, R: 25.8, max: 10000, levA: null, levB: 2 }),
      pos: { a: { side: 'long', qty: 0.08, entry: 61950.0, liq: null }, b: { side: 'short', qty: 2.06, entry: 2416.2, liq: 3120 }, funding: 0.44, fee: -1.92, realized: 0, fillIn: 0.86, ep: 3 },
    }),
    mkSpread('s3', 'bitget:perp:XAUUSDT', 'bybit:perp:CLUSDT', {
      basis: 'ratio', R: 38.52, center: 0.35, vol: 0.18, h: 0.04,
      rule: RULE({ status: 'paused', entry: 1.20, exit: 0.20, R: 38.52, max: 8000, levA: 2, levB: 2 }),
    }),
    mkSpread('s4', 'binance:perp:BTCUSDT', 'bybit:delivery:BTCUSDT-25DEC26', {
      center: 1.18, vol: 0.04, h: 0.02, rule: RULE({ entry: 1.50, exit: 0.40, max: 30000, levA: 3, levB: 3 }),
    }),
    mkSpread('s5', 'binance:spot:PEPEUSDT', 'binance:perp:1000PEPEUSDT', { center: 0.06, vol: 0.05, h: 0.05 }),
    mkSpread('s6', 'binance:perp:BTCUSDC', 'aster:perp:BTCUSDT', { center: 0.02, vol: 0.03, h: 0.02 }),
    mkSpread('s7', 'bybit:perp:ETHUSDT', 'okx:perp:ETH-USDT-SWAP', {
      center: 0.05, vol: 0.03, rule: RULE({ status: 'paused', entry: 0.12, exit: 0.01, max: 15000, levA: 3, levB: 3 }),
      pos: { a: { side: 'long', qty: 3.0, entry: 2418.6, liq: 1690 }, b: { side: 'short', qty: 2.4, entry: 2420.1, liq: 2790 }, funding: -0.21, fee: -3.40, realized: 0, fillIn: 0.071, ep: 5 },
      err: { venue: 'OKX', sym: 'ETH-USDT-SWAP', code: '51008', msg: 'Order failed. Insufficient USDT margin in account', at: ago(36) },
      imb: { leg: 'b', diff: 0.6, unit: 'ETH' },
    }),
    mkSpread('s8', 'gate:spot:SOL_USDT', 'binance:spot:SOLUSDT', {
      center: 0.04, vol: 0.03, rule: RULE({ entry: 0.25, exit: 0.02, max: 6000, levA: null, levB: null }),
    }),
  ];

  const orders = [
    { t: ago(12), sid: 's1', leg: 'a', side: 'buy', qty: 0.0004, px: 62411.2, status: 'unknown', cid: 'tl-81c2e4' },
    { t: ago(13), sid: 's1', leg: 'b', side: 'sell', qty: 0.0004, px: 62602.0, status: 'filled', cid: 'tl-81c2e5' },
    { t: ago(36), sid: 's7', leg: 'b', side: 'sell', qty: 0.6, px: 2421.3, status: 'rejected', code: '51008', cid: 'tl-7f3a91' },
    { t: ago(36.2), sid: 's7', leg: 'a', side: 'buy', qty: 0.6, px: 2420.9, status: 'filled', cid: 'tl-7f3a90' },
    { t: ago(410), sid: 's2', leg: 'a', side: 'buy', qty: 0.004, px: 61988.1, status: 'filled', cid: 'tl-66b012' },
    { t: ago(410.1), sid: 's2', leg: 'b', side: 'sell', qty: 0.103, px: 2414.8, status: 'filled', cid: 'tl-66b013' },
    { t: ago(1620), sid: 's1', leg: 'a', side: 'buy', qty: 0.0004, px: 62090.3, status: 'cancelled', cid: 'tl-5d9e21' },
    { t: ago(1620.2), sid: 's1', leg: 'b', side: 'sell', qty: 0.0004, px: 62281.9, status: 'cancelled', cid: 'tl-5d9e22' },
  ];
  const fills = [
    { t: ago(13), sid: 's1', leg: 'b', side: 'sell', qty: 0.0004, px: 62603.1, fee: -0.0125, role: '吃单' },
    { t: ago(36.2), sid: 's7', leg: 'a', side: 'buy', qty: 0.6, px: 2420.7, fee: -0.8714, role: '吃单' },
    { t: ago(410), sid: 's2', leg: 'a', side: 'buy', qty: 0.004, px: 61986.0, fee: -0.2479, role: '吃单' },
    { t: ago(410.1), sid: 's2', leg: 'b', side: 'sell', qty: 0.103, px: 2414.9, fee: -0.1244, role: '吃单' },
    { t: ago(7300), sid: 's1', leg: 'a', side: 'buy', qty: 0.0004, px: 62104.4, fee: -0.0248, role: '吃单' },
    { t: ago(7300.1), sid: 's1', leg: 'b', side: 'sell', qty: 0.0004, px: 62293.2, fee: -0.0125, role: '挂单' },
  ];
  const fundings = [
    { t: ago(9000), sid: 's1', leg: 'b', rate: 0.0100, amt: 1.56 },
    { t: ago(9000), sid: 's7', leg: 'a', rate: 0.0100, amt: -0.73 },
    { t: ago(9000), sid: 's7', leg: 'b', rate: 0.0082, amt: 0.52 },
    { t: ago(9000), sid: 's2', leg: 'b', rate: 0.0100, amt: 0.44 },
    { t: ago(37800), sid: 's1', leg: 'b', rate: 0.0091, amt: 1.54 },
  ];
  const episodes = [
    { id: 12, sid: 's1', status: 'open', start: ago(7560), end: null, fin: 0.304, fout: null, realized: 0, fee: -4.86, funding: 3.10 },
    { id: 11, sid: 's1', status: 'closed', start: ago(33800), end: ago(22300), fin: 0.318, fout: 0.041, realized: 31.20, fee: -9.72, funding: 1.93 },
    { id: 10, sid: 's1', status: 'closed', start: ago(100800), end: ago(68400), fin: 0.322, fout: 0.048, realized: 27.66, fee: -9.70, funding: 0.06 },
    { id: 3, sid: 's2', status: 'open', start: ago(5400), end: null, fin: 0.86, fout: null, realized: 0, fee: -1.92, funding: 0.44 },
    { id: 5, sid: 's7', status: 'open', start: ago(980), end: null, fin: 0.071, fout: null, realized: 0, fee: -3.40, funding: -0.21 },
    { id: 2, sid: 's3', status: 'closed', start: ago(260000), end: ago(190000), fin: 1.24, fout: 0.18, realized: 18.40, fee: -6.10, funding: -2.35 },
  ];
  const logs = [
    { t: ago(4), lv: 'info', msg: '订单 tl-81c2e4 结果未确认，4.8 秒后按原订单号查询' },
    { t: ago(13), lv: 'info', msg: 'BTC 现⇄永：建仓一批，A 买 0.0004 / B 卖 0.0004' },
    { t: ago(18), lv: 'warn', msg: 'Gate 行情连接中断，SOL 现⇄现 暂停下单' },
    { t: ago(36), lv: 'error', msg: 'OKX ETH-USDT-SWAP 下单被拒：Insufficient USDT margin（code 51008），ETH 永⇄永 已自动暂停' },
    { t: ago(410), lv: 'info', msg: 'BTC / ETH 比值：建仓一批，A 买 0.004 BTC / B 卖 0.103 ETH' },
    { t: ago(9000), lv: 'info', msg: '资金费结算：3 条腿，合计 +1.79 USDT' },
  ];
  return { spreads, orders, fills, fundings, episodes, logs };
}

/* ---------- 机会（模拟上游推送）：本程序只接收和展示，不做扫描；加入自选后才由本程序订阅并执行 ---------- */
const OPP_COINS = ['BTC', 'ETH', 'SOL', 'XRP', 'DOGE', 'ADA', 'AVAX', 'LINK', 'SUI', 'APT', 'ARB', 'OP', 'TIA', 'SEI', 'WIF', 'PEPE',
  'ORDI', 'INJ', 'NEAR', 'FIL', 'LTC', 'BCH', 'DOT', 'TON', 'TRX', 'ENA', 'JUP', 'PYTH', 'WLD', 'NOT', 'LDO', 'AAVE', 'UNI', 'ATOM',
  'ETC', 'HBAR', 'FET', 'ONDO', 'KAITO', 'TRUMP'];
const OPP_VENUES = ['binance', 'okx', 'bybit', 'bitget', 'gate', 'hyperliquid', 'aster'];
const VENUE_LIQ = { binance: 1, okx: 0.55, bybit: 0.5, bitget: 0.3, gate: 0.2, hyperliquid: 0.15, aster: 0.06 };

function nativeSym(venue, product, base) {
  const k = ['PEPE'].includes(base) && product !== 'spot' && ['binance', 'bybit'].includes(venue) ? `1000${base}` : base;
  if (venue === 'okx') return product === 'spot' ? `${base}-USDT` : `${base}-USDT-SWAP`;
  if (venue === 'gate') return `${base}_USDT`;
  if (venue === 'hyperliquid') return base;
  if (product === 'delivery') return venue === 'bybit' ? `${base}USDT-25DEC26` : `${base}USDT_261225`;
  return `${k}USDT`;
}
/** 推送里的品种并入同一份目录，加入自选时与搜索选到的品种完全一致。 */
function catalogFor(venue, product, base) {
  const symbol = nativeSym(venue, product, base), id = `${venue}:${product}:${symbol}`;
  let m = CATALOG.find((x) => x.id === id);
  if (!m) {
    m = mk(venue, product, symbol, base, venue === 'hyperliquid' ? 'USDC' : 'USDT', {
      unit: symbol.startsWith('1000') ? 1000 : 1, ...(product === 'delivery' ? { expiry: '2026-12-25' } : {}),
    });
    CATALOG.push(m);
  }
  return m;
}
function genOpps() {
  const r = rng(hash('upstream-opportunities'));
  return OPP_COINS.map((base, ci) => {
    const tier = ci < 2 ? 0 : ci < 12 ? 1 : 2;
    const px = BASE_PX[base] ?? +(10 ** (r() * 4 - 2)).toPrecision(4);
    BASE_PX[base] ??= px;
    const sd = [0.00015, 0.0004, 0.0009][tier];
    const leg = (venue, product) => {
      const liq = VENUE_LIQ[venue] * (product === 'spot' ? 0.6 : product === 'delivery' ? 0.05 : 1);
      let dev0 = gauss(r) * sd + (product === 'delivery' ? 0.0045 : product === 'perp' ? 0.0003 : 0);
      if (tier && r() < 0.012) dev0 += (r() < 0.5 ? -1 : 1) * (0.004 + r() * 0.012);
      const fund = product !== 'perp' ? null : venue === 'hyperliquid' ? [0.0013 + (r() - 0.5) * 0.004, 1] : [0.01 + (r() - 0.5) * 0.04, 8];
      return { m: catalogFor(venue, product, base), dev0, dev: dev0, half: [0.00004, 0.00015, 0.0005][tier] / Math.sqrt(liq), v24: 10 ** ([8.7, 7.1, 5.9][tier] + r() * 1.2) * liq, fund };
    };
    const legs = [];
    for (const v of OPP_VENUES) {
      if (!['hyperliquid', 'aster'].includes(v) && (tier === 0 || r() < 0.8)) legs.push(leg(v, 'spot'));
      if (['binance', 'okx', 'bybit'].includes(v) || r() < 0.75) legs.push(leg(v, 'perp'));
    }
    if (tier === 0) { legs.push(leg('binance', 'delivery')); legs.push(leg('bybit', 'delivery')); }
    return { base, px, sd, legs, t: Date.now() - r() * 2000 };
  });
}
/** 模拟推送节奏：每秒约一半的币收到新推送。 */
function stepOpps(coins) {
  const now = Date.now();
  for (const c of coins) {
    if (Math.random() > 0.5) continue;
    for (const l of c.legs) l.dev += 0.25 * (l.dev0 - l.dev) + gauss(Math.random) * c.sd * 0.35;
    c.t = now - Math.random() * 300;
  }
}
const comboKind = (A, B) => (isContract(A) && isContract(B) ? 'cc' : !isContract(A) && !isContract(B) ? 'ss' : 'sc');
/** 某个币的全部两腿组合，每对只出现一次：A 为中间价较低的一腿（买入），B 为较高的一腿（卖出）。资金费周期不同不直接相减。 */
function oppPairs(coin) {
  const out = [], L = coin.legs;
  for (let i = 0; i < L.length; i++) for (let j = i + 1; j < L.length; j++) {
    let A = L[i], B = L[j];
    if (B.dev < A.dev) [A, B] = [B, A];
    let carry = null, period = null, mixed = false;
    if (A.fund && B.fund) { if (A.fund[1] === B.fund[1]) { carry = B.fund[0] - A.fund[0]; period = A.fund[1]; } else mixed = true; }
    else if (B.fund) { carry = B.fund[0]; period = B.fund[1]; }
    else if (A.fund) { carry = -A.fund[0]; period = A.fund[1]; }
    out.push({
      key: `${A.m.id}|${B.m.id}`, coin, base: coin.base, A, B, kind: comboKind(A.m, B.m),
      mid: ((1 + B.dev) / (1 + A.dev) - 1) * 100, vol: Math.min(A.v24, B.v24), carry, period, mixed,
    });
  }
  return out;
}
