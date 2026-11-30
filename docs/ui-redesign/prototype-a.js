/* 方案 A 原型的状态与展示层：自选列表、价差图、两腿行情、底部终端、状态栏和每秒刷新。
   交互（规则编辑、添加价差、命令面板、菜单、快捷键）在 prototype-a-ui.js。 */
'use strict';

const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => [...r.querySelectorAll(s)];
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const norm = (s) => String(s ?? '').toUpperCase().replace(/[\s/\-_:]/g, '');
const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
const gaussR = () => gauss(Math.random);

const NF = {};
const nf = (d) => NF[d] || (NF[d] = new Intl.NumberFormat('en-US', { minimumFractionDigits: d, maximumFractionDigits: d }));
const fmt = (n, d = 2) => (n == null || !isFinite(n) ? '--' : nf(d).format(n));
const fmtS = (n, d = 2) => (n == null || !isFinite(n) ? '--' : (n > 0 ? '+' : n < 0 ? '−' : '') + nf(d).format(Math.abs(n)));
const pxDec = (p) => (p >= 1000 ? 1 : p >= 100 ? 2 : p >= 1 ? 3 : p >= 0.01 ? 5 : 8);
const fmtPx = (p) => fmt(p, pxDec(p));
const qtyDec = (q) => (q >= 1000 ? 0 : q >= 10 ? 2 : 4);
const pad = (n) => String(n).padStart(2, '0');
const hms = (t) => { const d = new Date(t); return `${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`; };
const hm = (t) => { const d = new Date(t); return `${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}`; };
const md = (t) => { const d = new Date(t); return `${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}`; };
const when = (t) => (new Date(t).toISOString().slice(0, 10) === new Date().toISOString().slice(0, 10) ? hms(t) : `${md(t)} ${hm(t)}`);
const sign = (n) => (n > 0 ? 'up' : n < 0 ? 'down' : '');

const LAYOUT_KEY = document.body.dataset.layoutKey || 'ta-layout';
const state = {
  spreads: [], orders: [], fills: [], fundings: [], episodes: [], logs: [],
  sel: null, tf: '15m', filter: 'all', q: '', sort: null, tab: 'pos', onlySel: false, unit: '%',
  draft: null, draftNew: false, drawer: false, dragLine: null, termMin: localStorage.getItem(`${LAYOUT_KEY}:term-min`) === '1', expanded: new Set(['s1', 's7']), stash: null,
  layer: null, add: null, pal: null, palItems: [], confirm: null,
  page: 'watch', opp: { coins: [], rows: [], kind: 'all', minVol: 0, q: '', venues: new Set(OPP_VENUES), onlyNew: false, sort: { k: 'mid', dir: -1 }, sel: null, order: [], hover: false, vis: '' },
  hover: null, mview: 'watch', gateDown: 18, layout: JSON.parse(localStorage.getItem(LAYOUT_KEY) || '{}'), seq: 0,
};

const current = () => state.spreads.find((s) => s.id === state.sel) || null;
const spreadById = (id) => state.spreads.find((s) => s.id === id) || null;
const statusOf = (s) => (s.err ? 'error' : isStale(s) ? 'stale' : !s.rule ? 'watch' : s.rule.status === 'running' ? 'run' : 'pause');
const STATUS_LABEL = { run: '运行中', pause: '已暂停', watch: '只看行情', error: '需处理', stale: '行情中断' };
const STATUS_TIP = { run: '规则运行中', pause: '规则已暂停', watch: '没有规则，只订阅行情', error: '执行错误，已自动暂停', stale: '行情中断，恢复前不下单' };
const openOf = (s) => s.live - s.h;
const closeOf = (s) => s.live + s.h;

function prices(s) {
  const aBase = s.aMid;
  const bBase = s.basis === 'ratio'
    ? aBase / (s.R * (1 + s.live / 100))
    : aBase * (BASE_PX[s.b.base] / BASE_PX[s.a.base]) * (1 + s.live / 100);
  const half = s.h / 200;
  const q = (base, m) => { const mid = base * m.unit; return { mid, bid: mid * (1 - half), ask: mid * (1 + half) }; };
  return { a: q(aBase, s.a), b: q(bBase, s.b) };
}
const currentRatio = (s) => (s.basis === 'ratio' ? s.R * (1 + s.live / 100) : prices(s).a.mid / prices(s).b.mid);

/** 差价按 % / bp 显示；比值始终显示相对基准 R 的偏离 %。 */
function fmtVal(s, v, basis = s.basis) {
  if (basis === 'ratio') return `${fmtS(v, 2)}%`;
  return state.unit === 'bp' ? `${fmtS(v * 100, 1)} bp` : `${fmtS(v, 3)}%`;
}
/** 中位线只用于显示；规则仍按可成交价判断：入场 A 卖一 / B 买一，出场 A 买一 / B 卖一。 */
function midTip(s) {
  const src = `来源：${VENUES[s.a.venue].name} / ${VENUES[s.b.venue].name} 盘口 · ${isStale(s) ? `最后收到 ${state.gateDown} 秒前` : `${hms(Date.now())} UTC`}`;
  const head = s.basis === 'ratio' ? `中位偏离：两腿中间价比值相对基准 R ${fmt(s.R, 4)} 的偏离` : '中位价差 = B 中间价 ÷ A 中间价 − 1';
  return `${head}\n规则按可成交价触发：入场 ${fmtVal(s, openOf(s))}，出场 ${fmtVal(s, closeOf(s))}\n${src}`;
}
const legPnl = (leg, px) => (leg.side === 'long' ? leg.qty * (px - leg.entry) : leg.qty * (leg.entry - px));
const liqDist = (leg, px) => (leg.liq == null ? null : leg.side === 'long' ? (px - leg.liq) / px * 100 : (leg.liq - px) / px * 100);

/* ---------- 派生指标：卡片、驾驶舱与监控表共用 ---------- */
function posFacts(s) {
  if (!s.pos) return null;
  const px = prices(s), P = s.pos;
  const upnl = legPnl(P.a, px.a.mid) + legPnl(P.b, px.b.mid), na = P.a.qty * px.a.mid, nb = P.b.qty * px.b.mid;
  const liq = [liqDist(P.a, px.a.mid), liqDist(P.b, px.b.mid)].filter((v) => v != null);
  return { notional: na + nb, na, nb, upnl, net: P.realized + upnl + P.funding + P.fee, liq: liq.length ? Math.min(...liq) : null };
}
/** 资金费差：两腿都是永续且周期相同才相减；只有一腿是永续时取该腿（空 B 收取、多 A 支付）。 */
function carryHTML2(s) {
  const fa = s.a.product === 'perp' ? FUNDING[s.a.venue] : null, fb = s.b.product === 'perp' ? FUNDING[s.b.venue] : null;
  if (fa && fb && fa[1] !== fb[1]) return '<span class="mute" data-tip="两腿结算周期不同，不直接相减">周期不同</span>';
  const v = fa && fb ? fb[0] - fa[0] : fb ? fb[0] : fa ? -fa[0] : null;
  if (v == null) return '<span class="mute">—</span>';
  return `<span class="${sign(v)}">${fmtS(v, 4)}%</span><span class="mute">/${(fb || fa)[1]}h</span>`;
}
const distText = (s, d) => (s.basis === 'ratio' ? `${fmt(d, 2)}%` : state.unit === 'bp' ? `${fmt(d * 100, 1)} bp` : `${fmt(d, 3)}%`);
/** 距触发：空仓看入场价差离入场线还差多少，持仓看出场价差离出场线还差多少；均按可成交价。 */
function triggerDist(s) {
  if (!s.rule) return null;
  return s.pos ? closeOf(s) - s.rule.exit : s.rule.entry - openOf(s);
}
/** 一句话状态，供卡片、驾驶舱与监控表共用。 */
function stateLine(s) {
  if (s.err) return ['err', '执行错误，已自动暂停'];
  if (isStale(s)) return ['warn', `${VENUES[staleVenue(s)].name} 行情中断，暂不下单`];
  if (s.rule?.oneClick === 'open') return !s.opening && openBlock(s, true) ? ['acc', '一键开仓 · 已开至上限'] : ['acc', '一键开仓中'];
  if (s.rule?.oneClick === 'close') return s.pos || s.closing ? ['info', '一键清仓中'] : ['', '已一键清仓 · 停止开仓'];
  if (s.closing) return ['info', '平仓已提交，等待确认'];
  if (!s.rule) return ['mute', '只看行情，没有规则'];
  const d = triggerDist(s);
  if (s.rule.status !== 'running') return ['mute', s.pos ? '规则已暂停 · 仍有持仓' : '规则已暂停'];
  if (s.pos) return d <= 0 ? ['exi', '已满足出场条件'] : ['', `持仓中 · 距出场还差 ${distText(s, d)}`];
  return d <= 0 ? ['acc', '已满足入场条件'] : ['', `空仓 · 距入场还差 ${distText(s, d)}`];
}

/** 按需要关注的程度分组：需处理 → 运行中 → 已暂停 → 只看行情。驾驶舱与监控表共用。 */
const ATTN_GROUPS = [
  ['attn', '需处理', (s) => !!(s.err || s.imb || isStale(s))],
  ['run', '运行中', (s) => !!s.rule && s.rule.status === 'running'],
  ['pause', '已暂停', (s) => !!s.rule],
  ['watch', '只看行情', () => true],
];
const groupOf = (s) => ATTN_GROUPS.find(([, , f]) => f(s))[0];
/** 触发进度条：紫色竖线为出场线、青色竖线为入场线、白色标记为当前中位价差；文字按可成交价给出距离。 */
function gaugeHTML(s) {
  const r = s.rule, vals = [s.live, r.entry, r.exit];
  let lo = Math.min(...vals), hi = Math.max(...vals);
  const pad = (hi - lo) * 0.18 || 0.05;
  lo -= pad; hi += pad;
  const P = (v) => clamp(((v - lo) / (hi - lo)) * 100, 0, 100).toFixed(2);
  const d = triggerDist(s);
  const left = s.pos
    ? (d <= 0 ? '<span class="hitx">已满足出场</span>' : `距出场 ${distText(s, d)}`)
    : (d <= 0 ? '<span class="hit">已满足入场</span>' : `距入场 ${distText(s, d)}`);
  const right = r.status !== 'running' ? '规则暂停' : s.pos ? '持仓中 · 等出场' : '空仓 · 等入场';
  return `<div class="gauge" data-tip="紫色竖线：出场线　青色竖线：入场线　白色标记：当前中位价差&#10;距离按可成交价计算，与规则触发一致">
    <div class="gbar"><span class="zx" style="width:${P(r.exit)}%"></span><span class="zi" style="left:${P(r.entry)}%"></span>
      <span class="tk out" style="left:${P(r.exit)}%"></span><span class="tk in" style="left:${P(r.entry)}%"></span><span class="mk" style="left:${P(s.live)}%"></span></div>
    <div class="glbl"><span>${left}</span><span>${right}</span></div></div>`;
}

/** 迷你走势：最近 72 个（rich 时 96 个）15 分钟点的中位价差与入场 / 出场虚线；rich 时加画入场 / 出场区与建平标记。卡片墙与看板共用。 */
function drawSpark(cv, s, rich = cv.dataset.rich === '1') {
  const w = cv.clientWidth, h = cv.clientHeight;
  if (!w || !h) return;
  const dpr = window.devicePixelRatio || 1;
  cv.width = Math.round(w * dpr); cv.height = Math.round(h * dpr);
  const g = cv.getContext('2d'), C = cssv();
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  const pts = series(s, '15m').slice(-(rich ? 96 : 72)), xs = pts.map((p) => p.x), r = s.rule;
  let lo = Math.min(...xs), hi = Math.max(...xs);
  if (r) { lo = Math.min(lo, r.exit); hi = Math.max(hi, r.entry); }
  const pad = (hi - lo) * 0.12 || 0.05;
  lo -= pad; hi += pad;
  const X = (i) => 2 + (i / (xs.length - 1)) * (w - 6), Y = (v) => 2 + ((hi - v) / (hi - lo)) * (h - 4);
  if (r && rich) {
    g.fillStyle = C.zIn; g.fillRect(0, 0, w, Y(r.entry));
    g.fillStyle = C.zOut; g.fillRect(0, Y(r.exit), w, h - Y(r.exit));
  }
  if (r) {
    g.setLineDash([3, 3]); g.lineWidth = 1;
    for (const [v, c] of [[r.entry, C.accent], [r.exit, C.exit]]) { const y = Math.round(Y(v)) + 0.5; g.strokeStyle = c; g.beginPath(); g.moveTo(0, y); g.lineTo(w, y); g.stroke(); }
    g.setLineDash([]);
  }
  g.strokeStyle = isStale(s) ? C.text3 : C.text; g.lineWidth = 1.3; g.lineJoin = 'round'; g.beginPath();
  xs.forEach((v, i) => (i ? g.lineTo(X(i), Y(v)) : g.moveTo(X(i), Y(v))));
  g.stroke();
  if (r && rich) {
    for (const f of fillsOf(s, pts, r)) {
      const x = X(f.i), y = Y(xs[f.i]), up = f.type === 'in';
      g.fillStyle = up ? C.accent : C.exit; g.beginPath();
      if (up) { g.moveTo(x, y + 3); g.lineTo(x - 4, y + 10); g.lineTo(x + 4, y + 10); } else { g.moveTo(x, y - 3); g.lineTo(x - 4, y - 10); g.lineTo(x + 4, y - 10); }
      g.closePath(); g.fill();
    }
  }
  g.fillStyle = isStale(s) ? C.text3 : C.text; g.beginPath(); g.arc(X(xs.length - 1), Y(xs[xs.length - 1]), 2.5, 0, Math.PI * 2); g.fill();
}

function drawSparks() {
  for (const cv of $$('#watch-body canvas[data-spark]')) { const s = spreadById(cv.dataset.spark); if (s) drawSpark(cv, s); }
}

/* ---------- 自选列表 ---------- */
const FILTERS = [
  ['all', '全部', () => true],
  ['run', '运行', (s) => statusOf(s) === 'run'],
  ['pos', '持仓', (s) => !!s.pos],
  ['watch', '只看行情', (s) => !s.rule],
  ['attn', '需处理', (s) => !!(s.err || s.imb || isStale(s))],
];
function visibleSpreads() {
  const q = norm(state.q);
  const f = FILTERS.find((x) => x[0] === state.filter)[2];
  let list = state.spreads.filter(f).filter((s) => !q || norm(labelOf(s) + symOf(s.a) + symOf(s.b) + legShort(s.a) + legShort(s.b)).includes(q));
  if (state.sort) list = [...list].sort((x, y) => (state.sort === 'desc' ? -1 : 1) * (x.live - y.live));
  return list;
}
function renderWatch() {
  const all = state.spreads;
  $('#watch-chips').innerHTML = FILTERS.map(([k, l, f]) => {
    const n = all.filter(f).length;
    return `<button class="chip ${state.filter === k ? 'on' : ''}" data-act="filter" data-v="${k}">${l}<span class="n ${k === 'attn' && n ? 'attn' : ''}">${n}</span></button>`;
  }).join('');
  $('#watch-count').textContent = all.length ? String(all.length) : '';
  $('#watch-sort').textContent = `中位价差${state.sort === 'desc' ? ' ↓' : state.sort === 'asc' ? ' ↑' : ''}`;
  const body = $('#watch-body');
  if (!all.length) {
    body.innerHTML = '<div class="wempty">还没有价差<br><button class="btn sm" data-act="add-open" style="margin-top:10px">+ 添加价差</button></div>';
    return;
  }
  const list = visibleSpreads();
  body.innerHTML = list.length ? list.map(rowHTML).join('') : '<div class="wempty">没有符合筛选的价差</div>';
}
function rowHTML(s) {
  const st = statusOf(s), r = s.rule;
  const hitIn = r && openOf(s) > r.entry, hitOut = r && s.pos && closeOf(s) < r.exit;
  const stTxt = st === 'error' ? '<span class="wst err">需处理</span>'
    : st === 'stale' ? '<span class="wst warn">行情中断</span>'
    : st === 'watch' ? '<span class="wst">只看行情</span>'
    : st === 'pause' ? '<span class="wst">暂停</span>' : '';
  const imb = s.imb && !s.err ? '<span class="wst warn">两腿不平衡</span>' : '';
  return `<div class="wrow st-${st} ${s.id === state.sel ? 'sel' : ''}" data-id="${s.id}" data-spread="${s.id}" role="option" aria-selected="${s.id === state.sel}">
    <div style="min-width:0"><div class="wname"><span class="dot ${st}" data-tip="${STATUS_TIP[st]}"></span><span>${esc(labelOf(s))}</span>${s.basis === 'ratio' ? '<span class="tagm">比值</span>' : ''}${stTxt}${imb}</div>
    <div class="wlegs">${legShort(s.a)}<span class="x">⇄</span>${legShort(s.b)}${s.pos ? ' · 持仓' : ''}</div></div>
    <div class="wr num"><div class="${hitIn ? 'hit' : hitOut ? 'hitx' : ''} ${s.flash || ''}" data-tip="${esc(midTip(s))}">${fmtVal(s, s.live)}</div><div class="v2" data-tip="${r ? '入场线 / 出场线' : '没有规则'}">${r ? `入 ${fmtVal(s, r.entry)} · 出 ${fmtVal(s, r.exit)}` : '—'}</div></div>
    <button class="wmore" data-act="ctx" data-id="${s.id}" aria-label="更多操作">⋯</button></div>`;
}

/* ---------- 中间：价差图与两腿行情 ---------- */
function badges(s) {
  const st = statusOf(s), out = [];
  out.push(s.basis === 'ratio'
    ? `<span class="badge ratio" data-tip="按两腿价格比值相对基准 R 的偏离开平">比值 · R ${fmt(s.rule?.R ?? s.R, 4)}</span>`
    : '<span class="badge" data-tip="按两腿价格的百分比差开平">差价</span>');
  const cls = { run: 'run', error: 'err', stale: 'warn' }[st] || '';
  out.push(`<span class="badge ${cls}" data-tip="${STATUS_TIP[st]}">${STATUS_LABEL[st]}</span>`);
  if (s.rule?.single) out.push('<span class="badge" data-tip="完成一次建仓和平仓后自动暂停">单回合</span>');
  if (s.a.base !== s.b.base) out.push(`<span class="badge" data-tip="两腿标的不同：${esc(s.a.base)} / ${esc(s.b.base)}">异币</span>`);
  if (s.a.venue === s.b.venue) out.push('<span class="badge" data-tip="同一交易所内跨产品">同所</span>');
  if (s.a.quote !== s.b.quote) out.push(`<span class="badge warn" data-tip="两腿计价币不同，收益按名义金额合计，不换汇">${s.a.quote} / ${s.b.quote}</span>`);
  for (const [k, m] of [['A', s.a], ['B', s.b]]) {
    if (m.expiry) out.push(`<span class="badge" data-tip="交割合约，仓位按完整品种单独记账">${k} 腿 ${m.expiry.slice(5)} 到期</span>`);
    if (m.unit > 1) out.push(`<span class="badge" data-tip="1 单位 = ${m.unit} ${esc(m.base)}，数量按币名映射与交易所规则换算">${k} 腿 ×${m.unit}</span>`);
  }
  return out.join('');
}
const legTip = (m, role) => `${role}\n${legLong(m)} · ${m.symbol}\n计价 ${m.quote} · 钱包 ${wallet(m) || '未添加'}`;

function renderCenter() {
  const el = $('#center'), s = current();
  if (!state.spreads.length) {
    el.innerHTML = `<div class="cempty"><div class="glyph" aria-hidden="true"></div><div class="big">还没有价差</div>
      <div>选两个市场组成一个价差，系统才开始订阅它们的行情。<br>两条腿可以来自不同交易所、不同产品，也可以是不同的币。</div>
      <div style="display:flex;gap:8px;margin-top:8px"><button class="btn primary" data-act="add-open">+ 添加价差</button><button class="btn" data-act="page" data-v="opps">看看当前机会</button></div>
      <div class="keys"><span><kbd>N</kbd> 添加价差</span><span><kbd>⌘K</kbd> 命令面板</span><span><kbd>↑</kbd> <kbd>↓</kbd> 切换价差</span></div></div>`;
    return;
  }
  if (!s) {
    el.innerHTML = '<div class="cempty"><div class="big">选择一个价差</div><div>在左侧自选中点选，或按 ↑ ↓ 切换。</div></div>';
    return;
  }
  el.innerHTML = `<div class="chead">
      <div class="csym"><span class="num" data-tip="${esc(legTip(s.a, 'A · 买入腿'))}">${esc(symOf(s.a))}</span><span class="x">⇄</span><span class="num" data-tip="${esc(legTip(s.b, 'B · 卖出腿'))}">${esc(symOf(s.b))}</span><button class="btn ghost icon sm" data-act="copy" data-tip="复制品种代码" aria-label="复制品种代码">⧉</button></div>
      <div style="display:flex;gap:6px;flex-wrap:wrap">${badges(s)}</div>
      <div class="ctools"><span class="lg" id="lg-wrap"><i style="background:var(--text)"></i>中位 <b class="num" id="lg-mid"></b></span>
      <div class="seg" role="group" aria-label="周期">${TFS.map(([k]) => `<button class="${state.tf === k ? 'on' : ''}" data-act="tf" data-v="${k}">${k}</button>`).join('')}</div></div>
    </div>
    <div id="alerts"></div>
    <div class="rbar" id="rulebar" aria-label="规则"></div>
    <div class="chart-wrap" id="chart-wrap"><canvas id="chart" role="img" aria-label="价差走势图：中位价差、入场线、出场线与成交标记"></canvas><div class="xtip" id="xtip"></div></div>
    <div class="legs" id="legs"></div>
    <aside class="rdrawer" id="rdrawer" hidden aria-label="更多设置"></aside>`;
  bindChart();
  updateCenterLive();
  drawChart();
}
const nextSettle = (h) => Math.ceil(Date.now() / (h * 3600e3)) * h * 3600e3;
const countdown = (t) => { const d = Math.max(0, Math.floor((t - Date.now()) / 1000)); return `${pad(Math.floor(d / 3600))}:${pad(Math.floor(d / 60) % 60)}:${pad(d % 60)}`; };
function legsHTML(s) {
  const px = prices(s);
  const row = (m, q, key) => {
    const legStale = VENUES[m.venue].lat == null;
    const f = m.product === 'perp' ? FUNDING[m.venue] : null;
    const src = `来源：${VENUES[m.venue].name} · ${legStale ? `最后收到 ${state.gateDown} 秒前` : `${hms(Date.now())} UTC`}`;
    const w = wallet(m);
    return `<tr class="${legStale ? 'stale' : ''}"><td><span class="legtag ${key}">${key === 'a' ? 'A 买' : 'B 卖'}</span></td>
      <td>${legLong(m)}</td>
      <td class="num">${esc(m.symbol)}${m.mapped ? `<span class="pill info" data-tip="通过币名映射识别为 ${esc(m.base)}">映射</span>` : ''}${m.unit > 1 ? `<span class="pill" data-tip="1 单位 = ${m.unit} ${esc(m.base)}">×${m.unit}</span>` : ''}</td>
      <td class="r num" data-tip="${src}">${fmtPx(q.bid)}</td><td class="r num" data-tip="${src}">${fmtPx(q.ask)}</td>
      <td class="r num">${m.quote}</td>
      <td class="r num">${f ? `<span class="u-tip" data-tip="当前周期预估资金费率\n${src}">${fmtS(f[0], 4)}%</span>` : `<span class="mute" data-tip="${m.product === 'spot' ? '现货不适用' : '交割合约不收资金费'}">—</span>`}</td>
      <td class="r num">${f ? `${f[1]}h` : '—'}</td>
      <td class="r num">${m.expiry ? `<span data-tip="交割合约到期日">到期 ${m.expiry.slice(5)}</span>` : f ? countdown(nextSettle(f[1])) : '—'}</td>
      <td>${w ? esc(w) : '<span class="warn">未添加</span>'}</td></tr>`;
  };
  return `<table class="g"><thead><tr><th style="width:56px">腿</th><th>交易所 · 产品</th><th>原生品种</th><th class="r">买一</th><th class="r">卖一</th><th class="r">计价</th><th class="r">资金费率</th><th class="r">周期</th><th class="r">下次结算</th><th>钱包</th></tr></thead><tbody>${row(s.a, px.a, 'a')}${row(s.b, px.b, 'b')}</tbody></table>`;
}
function updateCenterLive() {
  const s = current();
  if (!s || !$('#legs')) return;
  const m = $('#lg-mid');
  m.textContent = fmtVal(s, s.live);
  m.className = `num ${isStale(s) ? 'mute' : ''}`;
  $('#lg-wrap').dataset.tip = midTip(s);
  $('#legs').innerHTML = legsHTML(s);
}

/** 图上的入场 / 出场线：编辑中的规则以草稿预览，否则用已保存规则。 */
function chartRule(s) {
  const d = state.draft;
  if (s.rule?.oneClick && state.layer !== 'strat') return null; /* 一键状态下不画阈值线；编辑时画进入一键前的设置 */
  const steps = (r) => (r.trig === 'ladder' ? { open: r.ladder.open.slice(1).map((x) => x.th).filter(isFinite), close: r.ladder.close.slice(1).map((x) => x.th).filter(isFinite) } : null);
  if (d && state.sel === s.id && d.basis === s.basis && isFinite(d.entry) && isFinite(d.exit)) return { entry: d.entry, exit: d.exit, preview: isDirty(), steps: steps(d) };
  if (s.rule) return { entry: s.rule.entry, exit: s.rule.exit, preview: false, steps: steps(s.rule) };
  return null;
}
function fillsOf(s, pts, rule) {
  const out = [];
  let held = false;
  for (let i = 1; i < pts.length; i++) {
    const o = pts[i].x - s.h, c = pts[i].x + s.h;
    if (!held && o > rule.entry) { out.push({ i, type: 'in', v: o }); held = true; }
    else if (held && c < rule.exit) { out.push({ i, type: 'out', v: c }); held = false; }
  }
  return out;
}
function niceTicks(lo, hi, n) {
  const step0 = (hi - lo) / n, mag = 10 ** Math.floor(Math.log10(step0)), e = step0 / mag;
  const step = (e >= 7.5 ? 10 : e >= 3.5 ? 5 : e >= 1.5 ? 2 : 1) * mag;
  const out = [];
  for (let v = Math.ceil(lo / step) * step; v <= hi + 1e-12; v += step) out.push(+v.toFixed(10));
  return { ticks: out, dec: clamp(-Math.floor(Math.log10(step)), 0, 4) };
}
let geom = null;
function cssv() {
  const cs = getComputedStyle(document.documentElement), g = (n) => cs.getPropertyValue(n).trim();
  return { accent: g('--accent'), exit: g('--exit'), line: g('--line'), line2: g('--line-2'), text2: g('--text-2'), text3: g('--text-3'), zIn: g('--zone-entry'), zOut: g('--zone-exit'), panel: g('--panel'), bg: g('--bg'), raise: g('--raise'), text: g('--text'), up: g('--up'), down: g('--down'), warn: g('--warn'), font: g('--font-num') };
}
function drawChart() {
  const cv = $('#chart');
  if (!cv) return;
  const wrap = cv.parentElement, W = wrap.clientWidth, H = wrap.clientHeight;
  if (W < 60 || H < 60) return;
  const dpr = window.devicePixelRatio || 1;
  if (cv.width !== Math.round(W * dpr) || cv.height !== Math.round(H * dpr)) { cv.width = Math.round(W * dpr); cv.height = Math.round(H * dpr); }
  const g = cv.getContext('2d');
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  g.clearRect(0, 0, W, H);
  const s = current();
  if (!s) return;
  const C = cssv(), pts = series(s, state.tf), n = pts.length, rule = chartRule(s), stale = isStale(s);
  const padL = 10, padR = 92, padT = 14, padB = 24, pw = W - padL - padR, ph = H - padT - padB;
  let lo = Infinity, hi = -Infinity;
  for (const p of pts) { lo = Math.min(lo, p.x); hi = Math.max(hi, p.x); }
  if (rule) { lo = Math.min(lo, rule.exit, ...(rule.steps?.close ?? [])); hi = Math.max(hi, rule.entry, ...(rule.steps?.open ?? [])); }
  const span = hi - lo || 0.1;
  lo -= span * 0.1; hi += span * 0.1;
  if (state.dragLine) ({ lo, hi } = state.dragLine.lock);
  const X = (i) => padL + (i / (n - 1)) * pw, Y = (v) => padT + ((hi - v) / (hi - lo)) * ph;
  geom = { padL, pw, padT, ph, lo, hi, n, X, Y, pts, s, rule };

  if (rule) {
    const ye = clamp(Y(rule.entry), padT, padT + ph), yx = clamp(Y(rule.exit), padT, padT + ph);
    g.fillStyle = C.zIn; g.fillRect(padL, padT, pw, ye - padT);
    g.fillStyle = C.zOut; g.fillRect(padL, yx, pw, padT + ph - yx);
  }
  const { ticks, dec } = niceTicks(lo, hi, Math.max(3, Math.floor(ph / 46)));
  g.font = `11px ${C.font}`; g.lineWidth = 1; g.textBaseline = 'middle'; g.textAlign = 'left';
  for (const t of ticks) {
    const y = Math.round(Y(t)) + 0.5;
    g.strokeStyle = Math.abs(t) < 1e-9 ? C.line2 : C.line;
    g.beginPath(); g.moveTo(padL, y); g.lineTo(padL + pw, y); g.stroke();
    g.fillStyle = C.text3; g.fillText(`${fmtS(t, dec)}%`, padL + pw + 8, y);
  }
  g.strokeStyle = C.line; g.beginPath(); g.moveTo(padL + pw + 0.5, padT); g.lineTo(padL + pw + 0.5, padT + ph); g.stroke();
  const step = TFS.find((t) => t[0] === state.tf)[1], every = Math.ceil(n / Math.max(2, Math.floor(pw / 86)));
  g.textBaseline = 'top'; g.textAlign = 'center'; g.fillStyle = C.text3;
  for (let i = n - 1; i >= 0; i -= every) { const x = X(i); if (x < padL + 24) break; g.fillText(step >= 86400 ? md(pts[i].t) : hm(pts[i].t), x, padT + ph + 7); }

  const plot = (off, color, w) => {
    g.strokeStyle = color; g.lineWidth = w; g.lineJoin = 'round'; g.beginPath();
    pts.forEach((p, i) => { const x = X(i), y = Y(p.x + off); i ? g.lineTo(x, y) : g.moveTo(x, y); });
    g.stroke();
  };
  plot(0, stale ? C.text3 : C.text, 1.6);

  if (rule) {
    g.setLineDash(rule.preview ? [2, 4] : [5, 4]); g.lineWidth = 1;
    for (const [v, col] of [[rule.entry, C.accent], [rule.exit, C.exit]]) {
      const y = Math.round(Y(v)) + 0.5; g.strokeStyle = col; g.beginPath(); g.moveTo(padL, y); g.lineTo(padL + pw, y); g.stroke();
    }
    /* 仓位梯度的其余档位：细点线，左侧标注档位序号 */
    if (rule.steps) {
      g.setLineDash([1, 3]); g.font = `10px ${C.font}`; g.textAlign = 'left'; g.textBaseline = 'bottom';
      for (const [list, col, k] of [[rule.steps.open, C.accent, '开'], [rule.steps.close, C.exit, '清']]) {
        list.forEach((v, i) => { const y = Math.round(Y(v)) + 0.5; g.strokeStyle = col; g.fillStyle = col; g.beginPath(); g.moveTo(padL, y); g.lineTo(padL + pw, y); g.stroke(); g.fillText(`${k}${i + 2}`, padL + 4, y - 2); });
      }
    }
    g.setLineDash([]);
    for (const f of fillsOf(s, pts, rule)) {
      const x = X(f.i), y = Y(pts[f.i].x), up = f.type === 'in';
      g.fillStyle = up ? C.accent : C.exit; g.strokeStyle = C.bg; g.lineWidth = 1.5; g.beginPath();
      if (up) { g.moveTo(x, y + 5); g.lineTo(x - 7, y + 17); g.lineTo(x + 7, y + 17); }
      else { g.moveTo(x, y - 5); g.lineTo(x - 7, y - 17); g.lineTo(x + 7, y - 17); }
      g.closePath(); g.stroke(); g.fill();
      g.font = `10px ${C.font}`; g.textAlign = 'center'; g.textBaseline = up ? 'top' : 'bottom';
      g.fillText(up ? '建' : '平', x, up ? y + 19 : y - 19);
    }
  }
  /* 右侧坐标轴标签：实时中位值为实心，入场 / 出场线为描边；按纵向位置排开，互不遮挡。 */
  const last = pts[n - 1].x;
  const tags = [{ v: last, color: stale ? C.text3 : C.text, filled: true, text: `${fmtS(last, dec + 1)}%` }];
  if (rule) {
    tags.push({ v: rule.entry, color: C.accent, filled: false, text: `${rule.preview ? '预览' : ''}入 ${fmtS(rule.entry, dec + 1)}%` });
    tags.push({ v: rule.exit, color: C.exit, filled: false, text: `${rule.preview ? '预览' : ''}出 ${fmtS(rule.exit, dec + 1)}%` });
  }
  tags.forEach((t) => { t.y = clamp(Y(t.v), padT + 9, padT + ph - 9); });
  tags.sort((x, y) => x.y - y.y);
  for (let i = 1; i < tags.length; i++) tags[i].y = Math.max(tags[i].y, tags[i - 1].y + 19);
  const over = tags[tags.length - 1].y - (padT + ph - 9);
  if (over > 0) tags.forEach((t) => { t.y -= over; });
  g.font = `11px ${C.font}`; g.textAlign = 'left'; g.textBaseline = 'middle';
  for (const t of tags) {
    const w = Math.max(padR - 6, g.measureText(t.text).width + 10);
    g.fillStyle = t.filled ? t.color : C.panel; g.fillRect(padL + pw + 1, t.y - 9, w, 18);
    if (!t.filled) { g.strokeStyle = t.color; g.lineWidth = 1; g.strokeRect(padL + pw + 1.5, t.y - 8.5, w - 1, 17); }
    g.fillStyle = t.filled ? C.bg : t.color; g.fillText(t.text, padL + pw + 6, t.y + 0.5);
  }
  if (state.hover != null && state.hover < n) {
    const x = Math.round(X(state.hover)) + 0.5;
    g.strokeStyle = C.text3; g.setLineDash([3, 3]); g.beginPath(); g.moveTo(x, padT); g.lineTo(x, padT + ph); g.stroke(); g.setLineDash([]);
    g.fillStyle = C.text; g.beginPath(); g.arc(x, Y(pts[state.hover].x), 3, 0, Math.PI * 2); g.fill();
  }
}
let chartRO = null;
function bindChart() {
  const cv = $('#chart'), wrap = $('#chart-wrap');
  chartRO?.disconnect();
  chartRO = new ResizeObserver(() => drawChart());
  chartRO.observe(wrap);
  /* 入场 / 出场线可以直接拖动：拖动时锁定纵轴范围，结果写进规则草稿，保存后才生效。 */
  const lineAt = (y) => {
    if (!geom?.rule || !state.draft) return null;
    for (const f of ['entry', 'exit']) if (Math.abs(geom.Y(geom.rule[f]) - y) <= 5) return f;
    return null;
  };
  cv.addEventListener('pointerdown', (e) => {
    const rect = cv.getBoundingClientRect(), f = lineAt(e.clientY - rect.top);
    if (!f) return;
    e.preventDefault();
    cv.setPointerCapture(e.pointerId);
    state.dragLine = { f, lock: { lo: geom.lo, hi: geom.hi } };
  });
  const endDrag = () => { if (!state.dragLine) return; state.dragLine = null; cv.style.cursor = ''; hideXtip(); };
  cv.addEventListener('pointerup', endDrag);
  cv.addEventListener('pointercancel', endDrag);
  cv.addEventListener('pointermove', (e) => {
    if (!geom) return;
    const rect = cv.getBoundingClientRect(), x = e.clientX - rect.left, y = e.clientY - rect.top;
    if (state.dragLine) {
      const { f, lock } = state.dragLine, d = state.draft;
      const raw = lock.hi - ((y - geom.padT) / geom.ph) * (lock.hi - lock.lo);
      d[f] = Math.round(raw / 0.005) * 0.005;
      if (d.trig === 'ladder') { const st = d.ladder[f === 'entry' ? 'open' : 'close'][0]; if (st) st.th = d[f]; } /* 梯度模式拖动的是首档 */
      const inp = $(`#f-${f}`);
      if (inp) inp.value = dispVal(d, d[f]);
      updateRuleState();
      drawChart();
      const tip = $('#xtip');
      tip.innerHTML = `<div class="r"><span class="${f === 'entry' ? 'acc' : 'exi'}">${f === 'entry' ? '入场线' : '出场线'}</span><span class="num">${fmtVal(geom.s, d[f])}</span></div><div class="mute" style="margin-top:2px">松开后点「保存」生效</div>`;
      tip.style.display = 'block';
      tip.style.left = `${clamp(x + 14, 4, rect.width - tip.offsetWidth - 70)}px`;
      tip.style.top = `${clamp(y - 40, 4, rect.height - tip.offsetHeight - 4)}px`;
      return;
    }
    cv.style.cursor = lineAt(y) ? 'ns-resize' : '';
    const i = Math.round(((x - geom.padL) / geom.pw) * (geom.n - 1));
    if (i < 0 || i >= geom.n || x > geom.padL + geom.pw) { hideXtip(); return; }
    state.hover = i;
    drawChart();
    const s = geom.s, p = geom.pts[i], rule = chartRule(s), f = rule && fillsOf(s, geom.pts, rule).find((z) => z.i === i);
    const tip = $('#xtip');
    tip.innerHTML = `<div class="mute num" style="margin-bottom:3px">${md(p.t)} ${hm(p.t)} UTC</div>
      <div class="r"><span>中位</span><span class="num">${fmtVal(s, p.x)}</span></div>
      ${f ? `<div class="r" style="margin-top:3px"><span class="${f.type === 'in' ? 'acc' : 'exi'}">${f.type === 'in' ? '▲ 建仓' : '▼ 平仓'}</span><span class="num">${f.type === 'in' ? '入场' : '出场'} ${fmtVal(s, f.v)}</span></div><div class="mute" style="margin-top:2px">按可成交价触发，标记画在中位线上</div>` : ''}`;
    tip.style.display = 'block';
    const tw = tip.offsetWidth, th = tip.offsetHeight;
    tip.style.left = `${x + 14 + tw > rect.width - 70 ? x - tw - 14 : x + 14}px`;
    tip.style.top = `${clamp(y + 14, 4, rect.height - th - 4)}px`;
  });
  cv.addEventListener('pointerleave', () => { if (!state.dragLine) hideXtip(); });
}
function hideXtip() {
  state.hover = null;
  const t = $('#xtip');
  if (t) t.style.display = 'none';
  drawChart();
}

/* ---------- 底部终端 ---------- */
const ORDER_ST = { filled: ['已成交', 'up'], unknown: ['未确认 · 查询中', 'warn'], rejected: ['已拒绝', 'down'], cancelled: ['IOC 未成交', 'mute'] };
const EP_ST = { open: ['进行中', 'acc'], settling: ['结算中', 'warn'], closed: ['已结束', 'mute'] };
const spreadCell = (s) => `${esc(labelOf(s))} <span class="mute">${legShort(s.a)} ⇄ ${legShort(s.b)}</span>`;
const legCell = (s, leg) => `<span class="legtag ${leg}">${leg.toUpperCase()}</span> <span class="num">${esc(symOf(s[leg]))}</span>`;
function inScope(r) {
  if (!spreadById(r.sid)) return false;
  return !state.onlySel || r.sid === state.sel;
}
function posRows() {
  const list = state.spreads.filter((s) => s.pos && (!state.onlySel || s.id === state.sel));
  if (!list.length) return '<div class="tempty">没有持仓</div>';
  const rows = list.map((s) => {
    const px = prices(s), P = s.pos;
    const legs = [['a', P.a, px.a.mid], ['b', P.b, px.b.mid]];
    const upnl = legs.reduce((t, [, l, p]) => t + legPnl(l, p), 0);
    const notional = legs.reduce((t, [, l, p]) => t + l.qty * p, 0);
    const net = P.realized + upnl + P.funding + P.fee;
    const open = state.expanded.has(s.id);
    let html = `<tr class="grp clk ${s.id === state.sel ? 'selrow' : ''}" data-act="pos-select" data-id="${s.id}">
      <td><span class="caret" data-act="expand" data-id="${s.id}" aria-label="展开两腿">${open ? '▾' : '▸'}</span>${spreadCell(s)}${s.closing ? '<span class="pill warn">平仓中</span>' : ''}${s.imb ? '<span class="pill warn">不平衡</span>' : ''}</td>
      <td></td><td></td><td></td><td></td>
      <td class="r num">${fmt(notional, 2)}</td><td class="r num ${sign(upnl)}">${fmtS(upnl, 2)}</td><td class="r num ${sign(P.funding)}">${fmtS(P.funding, 2)}</td><td></td>
      <td class="r num">${fmtVal(s, P.fillIn)}</td>
      <td class="r num ${sign(net)}"><span class="u-tip" data-tip="已实现 + 浮盈 + 资金费 + 手续费\n手续费 ${fmtS(P.fee, 2)}；不预估未发生的平仓费用">${fmtS(net, 2)}</span></td></tr>`;
    if (open) {
      for (const [k, l, p] of legs) {
        const ld = liqDist(l, p), u = legPnl(l, p);
        html += `<tr><td style="padding-left:30px">${legCell(s, k)}</td><td class="${l.side === 'long' ? 'up' : 'down'}">${l.side === 'long' ? '多' : '空'}</td>
          <td class="r num">${fmt(l.qty, qtyDec(l.qty))}</td><td class="r num">${fmtPx(l.entry)}</td><td class="r num">${fmtPx(p)}</td>
          <td class="r num">${fmt(l.qty * p, 2)}</td><td class="r num ${sign(u)}">${fmtS(u, 2)}</td><td class="r mute">—</td>
          <td class="r num">${ld == null ? `<span class="mute" data-tip="${s[k].product === 'spot' ? '现货没有强平价' : '交易所未提供'}">—</span>` : `<span class="${ld < 20 ? 'warn' : ''}" data-tip="强平价 ${fmtPx(l.liq)}">${fmt(ld, 1)}%</span>`}</td><td></td><td></td></tr>`;
      }
    }
    return html;
  }).join('');
  return `<table class="g"><thead><tr><th>价差 / 腿</th><th>方向</th><th class="r">数量</th><th class="r">开仓均价</th><th class="r">现价</th><th class="r">名义价值</th><th class="r">浮盈</th><th class="r">资金费</th><th class="r">强平距离</th><th class="r">成交价差</th><th class="r">本回合净收益</th></tr></thead><tbody>${rows}</tbody></table>`;
}
function orderRows() {
  const list = state.orders.filter(inScope).sort((x, y) => y.t - x.t);
  if (!list.length) return '<div class="tempty">没有订单</div>';
  return `<table class="g"><thead><tr><th>时间 UTC</th><th>价差</th><th>腿</th><th>方向</th><th class="r">数量</th><th class="r">限价</th><th>类型</th><th>状态</th><th>订单号</th></tr></thead><tbody>${list.map((o) => {
    const s = spreadById(o.sid), [l, c] = ORDER_ST[o.status];
    const tip = o.status === 'unknown' ? '下单结果未确认。发出至少 4.8 秒后按原订单号查询，不换号重发。'
      : o.status === 'rejected' ? `交易所拒绝：${s.err?.msg || '资金不足'}（code ${o.code}）` : o.status === 'cancelled' ? 'IOC 限价未能成交，已自动撤销' : '已由私有流确认成交';
    return `<tr class="clk" data-act="pos-select" data-id="${o.sid}"><td class="num">${when(o.t)}</td><td>${spreadCell(s)}</td><td>${legCell(s, o.leg)}</td><td class="${o.side === 'buy' ? 'up' : 'down'}">${o.side === 'buy' ? '买入' : '卖出'}</td>
      <td class="r num">${fmt(o.qty, qtyDec(o.qty))}</td><td class="r num">${fmtPx(o.px)}</td><td class="dim">IOC 限价</td><td class="${c}"><span class="u-tip" data-tip="${esc(tip)}">${l}${o.code ? ` · ${o.code}` : ''}</span></td><td class="num mute">${o.cid}</td></tr>`;
  }).join('')}</tbody></table>`;
}
function fillRows() {
  const list = state.fills.filter(inScope).sort((x, y) => y.t - x.t);
  if (!list.length) return '<div class="tempty">没有成交</div>';
  return `<table class="g"><thead><tr><th>时间 UTC</th><th>价差</th><th>腿</th><th>方向</th><th class="r">数量</th><th class="r">成交价</th><th class="r">手续费</th><th>角色</th></tr></thead><tbody>${list.map((f) => {
    const s = spreadById(f.sid);
    return `<tr class="clk" data-act="pos-select" data-id="${f.sid}"><td class="num">${when(f.t)}</td><td>${spreadCell(s)}</td><td>${legCell(s, f.leg)}</td><td class="${f.side === 'buy' ? 'up' : 'down'}">${f.side === 'buy' ? '买入' : '卖出'}</td>
      <td class="r num">${fmt(f.qty, qtyDec(f.qty))}</td><td class="r num">${fmtPx(f.px)}</td><td class="r num down">${fmtS(f.fee, 4)}</td><td class="dim">${f.role}</td></tr>`;
  }).join('')}</tbody></table>`;
}
function fundingRows() {
  const list = state.fundings.filter(inScope).sort((x, y) => y.t - x.t);
  if (!list.length) return '<div class="tempty">没有资金费记录</div>';
  return `<table class="g"><thead><tr><th>时间 UTC</th><th>价差</th><th>腿</th><th class="r">费率</th><th class="r">金额</th></tr></thead><tbody>${list.map((f) => {
    const s = spreadById(f.sid);
    return `<tr class="clk" data-act="pos-select" data-id="${f.sid}"><td class="num">${when(f.t)}</td><td>${spreadCell(s)}</td><td>${legCell(s, f.leg)}</td><td class="r num">${fmtS(f.rate, 4)}%</td><td class="r num ${sign(f.amt)}">${fmtS(f.amt, 2)}</td></tr>`;
  }).join('')}</tbody></table>`;
}
function episodeRows() {
  const list = state.episodes.filter(inScope).sort((x, y) => y.start - x.start);
  if (!list.length) return '<div class="tempty">没有回合</div>';
  return `<table class="g"><thead><tr><th>回合</th><th>价差</th><th>状态</th><th>开始 UTC</th><th>结束 UTC</th><th class="r">成交价差 入 / 出</th><th class="r">已实现</th><th class="r">手续费</th><th class="r">资金费</th><th class="r">净收益</th></tr></thead><tbody>${list.map((e) => {
    const s = spreadById(e.sid), [l, c] = EP_ST[e.status];
    let net = e.realized + e.fee + e.funding, est = false;
    if (e.status === 'open' && s.pos) { const px = prices(s); net += legPnl(s.pos.a, px.a.mid) + legPnl(s.pos.b, px.b.mid); est = true; }
    return `<tr class="clk" data-act="pos-select" data-id="${e.sid}"><td class="num">#${e.id}</td><td>${spreadCell(s)}</td><td class="${c}">${l}</td><td class="num">${when(e.start)}</td><td class="num">${e.end ? when(e.end) : '—'}</td>
      <td class="r num">${fmtVal(s, e.fin)} / ${e.fout == null ? '—' : fmtVal(s, e.fout)}</td><td class="r num ${sign(e.realized)}">${fmtS(e.realized, 2)}</td><td class="r num down">${fmtS(e.fee, 2)}</td><td class="r num ${sign(e.funding)}">${fmtS(e.funding, 2)}</td>
      <td class="r num ${sign(net)}">${est ? '<span class="u-tip" data-tip="进行中：含当前浮盈，暂计">' : '<span>'}${fmtS(net, 2)}</span>${est ? ' <span class="mute">暂计</span>' : ''}</td></tr>`;
  }).join('')}</tbody></table>`;
}
function logRows() {
  const list = [...state.logs].sort((x, y) => y.t - x.t);
  if (!list.length) return '<div class="tempty">没有日志</div>';
  const LV = { info: ['信息', ''], warn: ['警告', 'warn'], error: ['错误', 'err'] };
  return `<table class="g"><thead><tr><th style="width:96px">时间 UTC</th><th style="width:64px">级别</th><th>内容</th></tr></thead><tbody>${list.map((l) =>
    `<tr><td class="num">${when(l.t)}</td><td><span class="pill ${LV[l.lv][1]}" style="margin:0">${LV[l.lv][0]}</span></td><td>${esc(l.msg)}</td></tr>`).join('')}</tbody></table>`;
}
function renderTerminal() {
  const el = $('#terminal'), prev = $('#tbody')?.scrollTop || 0, docked = !el.closest('.rpage');
  $('#app').classList.toggle('term-min', docked && state.termMin);
  const counts = {
    pos: state.spreads.filter((s) => s.pos && (!state.onlySel || s.id === state.sel)).length,
    orders: state.orders.filter(inScope).length, fills: state.fills.filter(inScope).length,
    funding: state.fundings.filter(inScope).length, episodes: state.episodes.filter(inScope).length, logs: state.logs.length,
  };
  const attn = { orders: state.orders.filter((o) => inScope(o) && (o.status === 'unknown' || o.status === 'rejected')).length };
  const body = { pos: posRows, orders: orderRows, fills: fillRows, funding: fundingRows, episodes: episodeRows, logs: logRows }[state.tab]();
  el.innerHTML = `<div class="tbar" role="tablist">${TABS.map(([k, l], i) => `<button class="tab ${state.tab === k ? 'on' : ''}" role="tab" aria-selected="${state.tab === k}" data-act="tab" data-v="${k}" data-tip="快捷键 ${i + 1}">${l}<span class="n ${attn[k] ? 'attn' : ''}">${counts[k]}</span></button>`).join('')}
    <div class="right"><label class="check" style="margin:0"><input type="checkbox" data-act="only-sel" ${state.onlySel ? 'checked' : ''}>只看当前价差</label>${docked ? `<button class="btn ghost sm" data-act="term-min" aria-label="${state.termMin ? '展开' : '最小化'}底部面板">${state.termMin ? '▴ 展开' : '▾ 收起'}</button>` : ''}</div></div>
    <div class="tbody" id="tbody">${body}</div>`;
  $('#tbody').scrollTop = prev;
}

/* ---------- 状态栏 ---------- */
function renderStatus() {
  const venues = Object.values(VENUES).map((v) => {
    if (v.lat == null) return `<span class="vs off" data-tip="${v.name} 行情连接中断 ${state.gateDown} 秒\n相关价差数值置灰，恢复前不下单"><i></i>${v.name} <span class="num">断开 ${state.gateDown}s</span></span>`;
    const lat = v.latNow ?? v.lat;
    return `<span class="vs ${lat > 150 ? 'slow' : ''}" data-tip="${v.name} 行情与私有流已连接\n延迟 ${lat}ms"><i></i>${v.name} <span class="num">${lat}ms</span></span>`;
  }).join('');
  const has = state.spreads.length > 0;
  $('#statusbar').innerHTML = `${venues}<span class="sb-sep"></span>
    <span>权益 <b class="num" style="font-weight:500;color:var(--text)">${has ? fmt(Object.values(EQUITY).reduce((n, [e]) => n + e, 0), 2) : '--'}</b> USDT</span>
    <span>今日净收益 <b class="num up" style="font-weight:500">${has ? '+412.80' : '--'}</b></span>
    <span data-tip="OKX 合约账户维持保证金率\n超过阈值时风控会禁止建仓或强制减仓">最高风险 <b class="num warn" style="font-weight:500">${has ? 'MMR 31%' : '--'}</b></span>
    <span class="sb-right"><span class="num">UTC ${hms(Date.now())}</span></span>`;
}
function renderMnav() {
  $('#app').dataset.mview = state.mview;
  $$('#mnav button').forEach((b) => b.classList.toggle('on', b.dataset.v === state.mview));
}
function renderAll() {
  renderPages();
  if (state.page === 'opps') renderOppPage();
  renderWatch(); renderCenter(); renderRule(); renderTerminal(); renderStatus(); renderMnav();
}

/* ---------- 每秒刷新：只动行情、数值和图，不重建规则表单 ---------- */
function tick() {
  state.gateDown++;
  for (const v of Object.values(VENUES)) if (v.lat != null) v.latNow = Math.max(4, Math.round(v.lat + (Math.random() - 0.5) * 6));
  for (const s of state.spreads) {
    if (isStale(s)) { s.flash = ''; continue; }
    const before = openOf(s), k = 0.03, sd = s.vol * 2.2, sig = sd * Math.sqrt(2 * k - k * k);
    s.live += k * (s.center - s.live) + sig * gaussR();
    s.aMid *= 1 + gaussR() * 0.00012;
    for (const tf in s.cache) { const p = s.cache[tf]; p[p.length - 1].x = s.live; }
    const d = Math.round(openOf(s) * 1000) - Math.round(before * 1000);
    s.flash = d > 0 ? 'fu' : d < 0 ? 'fd' : '';
  }
  stepOpps(state.opp.coins);
  computeOpps(false);
  renderPages();
  if (state.page === 'opps') { renderOppTable(); updateOppDrawer(); renderOppSource(); }
  renderWatch();
  for (const s of state.spreads) s.flash = '';
  if (current()) { updateCenterLive(); drawChart(); }
  if (state.tab === 'pos' || state.tab === 'episodes') renderTerminal();
  const st = $('#stale-s');
  if (st) st.textContent = String(state.gateDown);
  renderStatus();
  refreshTip();
}


/* ---------- 机会页：上游推送的全部两腿组合，整页表格；本程序只接收展示，加入自选后才订阅并执行 ---------- */
const VOL_STEPS = [[0, '不限'], [1e6, '≥ 100 万'], [1e7, '≥ 1000 万']];
const OPP_KINDS = [['all', '全部'], ['sc', '现货⇄合约'], ['cc', '合约⇄合约'], ['ss', '现货⇄现货']];
const OPP_COLS = [
  ['base', '币', ''], ['a', 'A 买', ''], ['b', 'B 卖', ''], ['mid', '中位价差', 'r'], ['carry', '资金费差', 'r'],
  ['vol', '成交额 · 较小腿 24h', 'r'], ['age', '推送', 'r'], ['act', '', 'r'],
];
const OPP_SORT = { base: (r) => r.base, mid: (r) => r.mid, carry: (r) => (r.carry == null ? -1e9 : r.carry), vol: (r) => r.vol, age: (r) => -r.coin.t };
const RH = 28;
const fmtVol = (v) => (v >= 1e8 ? `${fmt(v / 1e8, 1)} 亿` : v >= 1e4 ? `${fmt(v / 1e4, 0)} 万` : fmt(v, 0));
const pairKey = (s) => `${s.a.id}|${s.b.id}`;
const watchedKey = (key) => state.spreads.find((s) => pairKey(s) === key) || null;
const ageText = (t) => { const a = (Date.now() - t) / 1000; return a < 1 ? '<1s' : `${Math.round(a)}s`; };
const carryHTML = (x, big) => (x.mixed ? '<span class="mute" data-tip="两腿结算周期不同，不直接相减">周期不同</span>'
  : x.carry == null ? '<span class="mute">—</span>'
  : `<span class="${sign(x.carry)}">${fmtS(x.carry, 4)}%</span><span class="mute" style="font-size:${big ? 12 : 11}px"> / ${x.period}h</span>`);

function oppRows() {
  const o = state.opp, q = norm(o.q);
  return o.coins.flatMap(oppPairs).filter((r) => (!q || norm(r.base).includes(q))
    && (o.kind === 'all' || r.kind === o.kind) && r.vol >= o.minVol
    && o.venues.has(r.A.m.venue) && o.venues.has(r.B.m.venue) && (!o.onlyNew || !watchedKey(r.key)));
}
/** 鼠标停在表格上时保持顺序、只刷新数值，避免点选时行跳走。 */
function computeOpps(force) {
  const o = state.opp, rows = oppRows();
  if (!force && o.hover && o.order.length) {
    const idx = new Map(o.order.map((k, i) => [k, i]));
    rows.sort((x, y) => (idx.get(x.key) ?? 1e9) - (idx.get(y.key) ?? 1e9));
  } else {
    const f = OPP_SORT[o.sort.k];
    rows.sort((x, y) => { const a = f(x), b = f(y); return (a < b ? -1 : a > b ? 1 : 0) * o.sort.dir; });
    o.order = rows.map((r) => r.key);
  }
  o.rows = rows;
}
function renderPages() {
  const pages = [['watch', '自选', state.spreads.length], ['opps', '机会', state.opp.rows.length]];
  if ($('#rpage')) pages.push(['records', '记录', null]);
  if ($('#spage')) pages.push(['settings', '设置', null]);
  $('#pages').innerHTML = pages.map(([k, l, n]) =>
    `<button class="page ${state.page === k ? 'on' : ''}" role="tab" aria-selected="${state.page === k}" data-act="page" data-v="${k}">${l}${n == null ? '' : `<span class="n">${fmt(n, 0)}</span>`}</button>`).join('');
  $('#app').dataset.page = state.page;
}
function renderOppPage() {
  const o = state.opp;
  $('#opage').innerHTML = `<div class="otool">
      <input id="opp-q" class="search" style="margin:0;width:150px" placeholder="搜索币" aria-label="搜索币" value="${esc(o.q)}">
      <div class="grp"><span>组合</span><div class="seg" id="opp-kind"></div></div>
      <div class="grp"><span>成交额</span><div class="seg" id="opp-vol"></div></div>
      <div class="grp"><span>交易所</span><div style="display:flex;gap:3px;flex-wrap:wrap" id="opp-venues"></div></div>
      <label class="check" style="margin:0"><input type="checkbox" data-act="opp-onlynew" ${o.onlyNew ? 'checked' : ''}>只看未加入自选</label>
      <div class="src" id="opp-src"></div></div>
    <div class="omain" id="omain"><div class="ovirt" id="ovirt"><table class="g"><thead id="othead"></thead><tbody id="otbody"></tbody></table></div><aside class="odrawer" id="odrawer" hidden aria-label="机会详情"></aside></div>`;
  renderOppFilters();
  $('#ovirt').addEventListener('scroll', () => requestAnimationFrame(() => renderOppTable(true)));
  $('#ovirt').addEventListener('mouseenter', () => { o.hover = true; });
  $('#ovirt').addEventListener('mouseleave', () => { o.hover = false; });
  renderOppTable(true);
  renderOppDrawer();
  renderOppSource();
}
function renderOppFilters() {
  const o = state.opp;
  $('#opp-kind').innerHTML = OPP_KINDS.map(([k, l]) => `<button class="${o.kind === k ? 'on' : ''}" data-act="opp-kind" data-v="${k}">${l}</button>`).join('');
  $('#opp-vol').innerHTML = VOL_STEPS.map(([v, l]) => `<button class="${o.minVol === v ? 'on' : ''}" data-act="opp-vol" data-v="${v}">${l}</button>`).join('');
  $('#opp-venues').innerHTML = OPP_VENUES.map((v) => `<button class="chip ${o.venues.has(v) ? 'on' : ''}" data-act="opp-venue" data-v="${v}" data-tip="两条腿都在所选交易所内才显示">${VENUES[v].name}</button>`).join('');
}
function renderOppSource() {
  const el = $('#opp-src');
  if (!el) return;
  const last = Math.max(...state.opp.coins.map((c) => c.t));
  el.innerHTML = `<i></i>上游推送 · ${fmt(state.opp.rows.length, 0)} 组 · 最近 ${ageText(last)}`;
}
function oppRowHTML(r) {
  const w = watchedKey(r.key), sel = state.opp.sel === r.key;
  return `<tr class="clk ${sel ? 'selrow' : ''}" data-act="opp-row" data-v="${esc(r.key)}">
    <td><b style="font-weight:500">${esc(r.base)}</b></td>
    <td>${legShort(r.A.m)} <span class="mute num" style="font-size:11px">${esc(r.A.m.symbol)}</span></td>
    <td>${legShort(r.B.m)} <span class="mute num" style="font-size:11px">${esc(r.B.m.symbol)}</span></td>
    <td class="r num c-mid ${r.mid >= 0.3 ? 'acc' : ''}">${fmtS(r.mid, 3)}%</td>
    <td class="r num c-carry">${carryHTML(r, false)}</td>
    <td class="r num c-vol">${fmtVol(r.vol)}</td>
    <td class="r num mute c-age">${ageText(r.coin.t)}</td>
    <td class="r c-act">${w ? `<button class="btn ghost sm" data-act="opp-open" data-v="${w.id}">已在自选 →</button>` : `<button class="btn sm" data-act="opp-quick" data-v="${esc(r.key)}">＋ 自选</button>`}</td></tr>`;
}
/** 只渲染可见区域。可见行与顺序不变时原位更新数值，按钮不被替换。 */
function renderOppTable(full) {
  const box = $('#ovirt');
  if (!box || state.page !== 'opps') return;
  const o = state.opp, rows = o.rows;
  $('#othead').innerHTML = `<tr>${OPP_COLS.map(([k, l, c]) => {
    const sortable = !!OPP_SORT[k], on = o.sort.k === k;
    return `<th class="${c} ${sortable ? 'sortable' : ''} ${on ? 'sorted' : ''}" ${sortable ? `data-act="opp-sort" data-v="${k}"` : ''}>${l}${on ? (o.sort.dir < 0 ? ' ↓' : ' ↑') : ''}</th>`;
  }).join('')}</tr>`;
  const start = Math.max(0, Math.floor(box.scrollTop / RH) - 8), end = Math.min(rows.length, start + Math.ceil(box.clientHeight / RH) + 16);
  const vis = rows.slice(start, end), sig = `${start}|${vis.map((r) => r.key).join(',')}|${o.sel}`;
  const body = $('#otbody');
  if (!full && sig === o.vis) {
    for (const r of vis) {
      const tr = body.querySelector(`tr[data-v="${CSS.escape(r.key)}"]`);
      if (!tr) continue;
      const mid = tr.querySelector('.c-mid');
      mid.textContent = `${fmtS(r.mid, 3)}%`; mid.classList.toggle('acc', r.mid >= 0.3);
      tr.querySelector('.c-carry').innerHTML = carryHTML(r, false);
      tr.querySelector('.c-vol').textContent = fmtVol(r.vol);
      tr.querySelector('.c-age').textContent = ageText(r.coin.t);
    }
    return;
  }
  o.vis = sig;
  body.innerHTML = rows.length
    ? `<tr class="sp"><td colspan="8" style="height:${start * RH}px"></td></tr>${vis.map(oppRowHTML).join('')}<tr class="sp"><td colspan="8" style="height:${(rows.length - end) * RH}px"></td></tr>`
    : '<tr><td colspan="8"><div class="oempty">没有符合条件的组合</div></td></tr>';
}
function currentOppRow() {
  const k = state.opp.sel;
  return k ? state.opp.coins.flatMap(oppPairs).find((r) => r.key === k) || null : null;
}
function renderOppDrawer() {
  const el = $('#odrawer'), r = currentOppRow();
  if (!el) return;
  $('#omain').classList.toggle('has-sel', !!r);
  el.hidden = !r;
  if (!r) return;
  const A = r.A.m, B = r.B.m, w = watchedKey(r.key), miss = [A, B].filter((m) => !wallet(m));
  const legRow = (L, k) => `<tr><td><span class="legtag ${k}">${k === 'a' ? 'A 买' : 'B 卖'}</span></td><td>${legShort(L.m)} <span class="mute num" style="font-size:11px">${esc(L.m.symbol)}</span></td>
    <td class="r num" id="od-bid-${k}"></td><td class="r num" id="od-ask-${k}"></td></tr>`;
  el.innerHTML = `<div class="ph"><span class="pt">${esc(r.base)}</span><span class="dim" style="font-size:12px">${legShort(A)} ⇄ ${legShort(B)}</span><span class="ph-r"><button class="btn ghost icon sm" data-act="opp-close" aria-label="关闭详情">✕</button></span></div>
    <div class="osnap" style="grid-template-columns:repeat(2,minmax(0,1fr))">
      <div style="border-bottom:1px solid var(--line)"><div class="k">中位价差</div><div class="v" id="od-mid"></div></div>
      <div style="border-bottom:1px solid var(--line);border-right:0"><div class="k">资金费差</div><div class="v" id="od-carry"></div></div>
      <div><div class="k">成交额 · 较小腿 24h</div><div class="v" id="od-vol"></div></div>
      <div style="border-right:0"><div class="k">上游推送</div><div class="v" id="od-age"></div></div></div>
    <div class="rsec"><h4>两腿</h4><table class="g"><thead><tr><th>腿</th><th>交易所 · 品种</th><th class="r">买一</th><th class="r">卖一</th></tr></thead><tbody>${legRow(r.A, 'a')}${legRow(r.B, 'b')}</tbody></table></div>
    <div class="rsec"><h4>加入前检查</h4><div class="notes">${pairNotes(A, B).map(([k, t]) => `<div class="note ${k}">${esc(t)}</div>`).join('')}</div></div>
    <div class="rsec"><h4>下一步</h4>${w
      ? `<p class="dim" style="margin:0 0 10px;font-size:12px">这一对已在自选中。</p><button class="btn primary" data-act="opp-open" data-v="${w.id}">打开自选中的价差</button>`
      : `<div class="dz"><button class="btn" data-act="opp-commit" data-v="watch">加入自选</button><span data-tip="${miss.length ? `${miss.map(legLong).join('、')} 没有可用钱包` : '加入后直接编辑规则'}"><button class="btn primary" data-act="opp-commit" data-v="rule" ${miss.length ? 'disabled' : ''}>加入并设置规则</button></span></div>`}
      <div class="fhint" style="margin-top:10px">机会由上游推送，这里只用于挑选。加入自选后，由本程序订阅两条腿的逐笔盘口并按规则执行。</div></div>`;
  updateOppDrawer();
}
function updateOppDrawer() {
  const r = currentOppRow();
  if (!r || !$('#od-mid')) return;
  $('#od-mid').textContent = `${fmtS(r.mid, 3)}%`;
  $('#od-carry').innerHTML = carryHTML(r, true);
  $('#od-vol').textContent = fmtVol(r.vol);
  $('#od-age').textContent = ageText(r.coin.t);
  for (const [k, L] of [['a', r.A], ['b', r.B]]) {
    const mid = r.coin.px * (1 + L.dev) * L.m.unit;
    $(`#od-bid-${k}`).textContent = fmtPx(mid * (1 - L.half));
    $(`#od-ask-${k}`).textContent = fmtPx(mid * (1 + L.half));
  }
}
