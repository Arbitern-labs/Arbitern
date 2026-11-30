/* 方案 I：卡片墙 3，在方案 B 的基础上优化（卡片内容、详情、规则逻辑与数据全部复用 B 与 A）。
   1. 卡片在 B 的基础上精简：上半部只留中位价差、一句话状态与入 / 出线，不画迷你走势和触发进度条；尺寸更紧凑。
   2. 不分类、位置固定：去掉状态筛选与自动重排；卡片可拖动排列并记在浏览器里，排序改为一次性整理。
   3. 顶部一条汇总：组数、运行、有持仓、需处理（点击让对应卡片闪一下，位置不变）、名义与本回合合计、最接近触发；墙尾一张“添加价差”卡片。
   4. 点卡片后三栏：左卡片墙（卡片大小固定，对齐整列）、中间详情（顶部报价条与本回合条、压矮的图表、两腿行情）、右侧固定窄栏（规则、最近记录）；
      底部持仓 / 订单等面板保留，可最小化。
   5. 卡片底部一键开仓 / 清仓：点一次在卡片上弹出确认面板（写明两腿方向与数量），5 秒内不确认自动取消；进行中显示进度并禁止重复点击。 */
'use strict';

const I_KEY = 'ti-order';
Object.assign(state, { iorder: JSON.parse(localStorage.getItem(I_KEY) || '[]'), pressActivate: false });
const saveOrder = () => localStorage.setItem(I_KEY, JSON.stringify(state.iorder));
const I_ARRANGE = [['trigger', '按距触发'], ['pnl', '按本回合'], ['notional', '按名义价值']];
/** 用户排定的顺序优先；没排过的按自选原顺序接在后面。 */
function iOrdered(list) {
  const idx = new Map(state.iorder.map((id, i) => [id, i])), at = (s) => idx.get(s.id) ?? 1e6 + state.spreads.indexOf(s);
  return list.sort((x, y) => at(x) - at(y));
}
function arrange(kind) {
  if (kind === 'default') state.iorder = [];
  else { const k = BSORT_KEY[kind]; state.iorder = [...state.spreads].sort((x, y) => k(x) - k(y)).map((s) => s.id); }
  saveOrder();
  renderWatch();
  toast(kind === 'default' ? '已恢复自选原顺序' : `已${I_ARRANGE.find((a) => a[0] === kind)[1]}整理一次，之后位置不再自动变化`, 'ok');
}

/* ---------- 顶部汇总：结构固定，每秒只改文字 ---------- */
function renderSummary() {
  const ss = state.spreads, fs = ss.map(posFacts).filter(Boolean);
  const attn = ss.filter((s) => groupOf(s) === 'attn');
  const near = ss.filter((s) => s.rule?.status === 'running' && !s.err && !isStale(s)).sort((x, y) => triggerDist(x) - triggerDist(y))[0];
  const net = fs.reduce((t, f) => t + f.net, 0);
  $('#is-total').textContent = ss.length;
  $('#is-run').textContent = ss.filter((s) => statusOf(s) === 'run').length;
  $('#is-pos').textContent = ss.filter((s) => s.pos).length;
  $('#is-attn').textContent = attn.length;
  $('#is-attn-b').classList.toggle('hot', attn.length > 0);
  $('#is-notional').textContent = fs.length ? fmt(fs.reduce((t, f) => t + f.notional, 0), 0) : '—';
  const n = $('#is-net');
  n.textContent = fs.length ? fmtS(net, 2) : '—';
  n.className = `num ${fs.length ? sign(net) : ''}`;
  const b = $('#is-near');
  b.dataset.id = near?.id ?? '';
  b.innerHTML = near ? `最接近触发：<b>${esc(labelOf(near))}</b> <span class="mute">${legShort(near.a)} ⇄ ${legShort(near.b)}</span> ${triggerDist(near) <= 0 ? '已满足' : `还差 <b class="num">${distText(near, triggerDist(near))}</b>`}` : '最接近触发：—';
}

/* ---------- 卡片上半部精简：去掉迷你走势与触发进度条，只留中位价差、一句话状态与入 / 出线 ---------- */
cardTop = function cardTopCompact(s) {
  const r = s.rule, [cls, txt] = stateLine(s);
  const hit = r && openOf(s) > r.entry ? 'hit' : r && s.pos && closeOf(s) < r.exit ? 'hitx' : '';
  return `<div class="ctop2"><div class="v ${hit} ${isStale(s) ? 'mute' : ''}" data-tip="${esc(midTip(s))}">${fmtVal(s, s.live)}</div>
      <div class="cs"><span class="st ${cls}">${esc(txt)}</span><span class="th">${!r ? '没有规则' : r.oneClick ? '' : `入 ${fmtVal(s, r.entry)} · 出 ${fmtVal(s, r.exit)}`}</span></div></div>`;
};

/* ---------- 卡片中部：两腿对照小表（持仓、名义、资金费率与结算周期各占一行，A / B 两列），下面 2×2 关键指标 ---------- */
cardBody = function cardBodyLegs(s) {
  const r = s.rule, f = posFacts(s), P = s.pos, q = quoteLabel(s);
  const bal = !P ? '' : s.imb ? '<span class="pill warn" style="margin:0">不平衡</span>' : '<span class="pill ok" style="margin:0">平衡</span>';
  const fund = (k) => {
    const m = s[k], fr = m.product === 'perp' ? FUNDING[m.venue] : null;
    return fr ? `<span class="${sign(fr[0])}">${fmtS(fr[0], 4)}%</span><i>/${fr[1]}h</i>` : `<i>${m.product === 'spot' ? '现货无' : '交割无'}</i>`;
  };
  const cell = (html, cls = '') => `<span class="c ${cls}">${html}</span>`;
  const na = '<i>—</i>';
  return `<div class="clegs2">
      <span class="h">${bal}</span>${cell(`<span class="legtag a">A</span>${legShort(s.a)}`, 'h')}${cell(`<span class="legtag b">B</span>${legShort(s.b)}`, 'h')}
      <span class="k">持仓</span>${P ? cell(`${fmt(P.a.qty, qtyDec(P.a.qty))} ${esc(s.a.base)}`, s.imb ? 'warn' : '') + cell(`${fmt(P.b.qty, qtyDec(P.b.qty))} ${esc(s.b.base)}`, s.imb ? 'warn' : '') : cell(na) + cell(na)}
      <span class="k">名义</span>${f ? cell(`${fmt(f.na, 0)} <i>${q}</i>`) + cell(`${fmt(f.nb, 0)} <i>${q}</i>`) : cell(na) + cell(na)}
      <span class="k">资金费</span>${cell(fund('a'))}${cell(fund('b'))}
    </div>
    <div class="ckv">
      <div><span class="k">本回合</span><span class="v ${f ? sign(f.net) : ''}" data-tip="已实现 + 浮盈 + 资金费 + 手续费">${f ? fmtS(f.net, 2) : '—'}</span></div>
      <div><span class="k">成交价差</span><span class="v">${P ? fmtVal(s, P.fillIn) : '—'}</span></div>
      <div><span class="k">强平距离</span><span class="v ${f?.liq != null && f.liq < 20 ? 'warn' : ''}">${f?.liq != null ? `${fmt(f.liq, 1)}%` : '—'}</span></div>
      <div><span class="k">规模上限</span><span class="v">${r ? fmt(r.max, 0) : '—'}</span></div>
    </div>`;
};

/* ---------- 卡片一键开仓 / 清仓：底部操作条；点一次弹出确认面板，5 秒内不确认自动取消 ---------- */
state.cconf = null;
let cconfTimer = 0;
const qtyTxt = (s, k, n) => `${fmt(n, qtyDec(n))} ${esc(s[k].base)}`;
function confHTML(s, kind) {
  const P = s.pos, r = s.rule, open = kind === 'open', q = quoteLabel(s), f = posFacts(s);
  /* 确认按钮放在与触发按钮相反的一侧：连点两下不会落到确认上 */
  const cancel = '<button class="btn ghost sm" data-act="c-cancel" data-tip="也可以按 Esc">取消</button>';
  const go = `<button class="btn sm go" data-act="c-ok" data-id="${s.id}">${open ? '确认开仓' : '确认清仓'}</button>`;
  const line = (k, side, n) => `<div class="ccl"><span class="legtag ${k}">${k.toUpperCase()}</span><span>${side}</span><b class="num">${n == null ? '' : qtyTxt(s, k, n)}</b><span class="cv">${legShort(s[k])}</span></div>`;
  const rem = Math.max(0, r.max - Math.max(f?.na ?? 0, f?.nb ?? 0));
  return `<div class="cconf ${kind}" role="alertdialog" aria-label="${open ? '确认开仓' : '确认清仓'}">
      <div class="cct"><b>${open ? `开仓至规模上限` : `清仓 ${esc(labelOf(s))}`}</b><span>${open ? `还可开约 ${fmt(rem, 0)} ${q}` : '两腿全部平掉'}</span></div>
      ${open ? line('a', '买入', null) + line('b', '卖出', null) : line('a', P.a.side === 'long' ? '卖出' : '买回', P.a.qty) + line('b', P.b.side === 'long' ? '卖出' : '买回', P.b.qty)}
      <div class="ccb">${open ? cancel + go : go + cancel}</div>
      <i class="ctimer" aria-hidden="true"></i></div>`;
}
function actsHTML(s) {
  const r = s.rule, oc = r?.oneClick, ob = oc === 'open' ? '' : openBlock(s), capped = oc === 'open' && !s.opening && openBlock(s, true);
  const cb = s.closing || (oc === 'close' && !s.pos) ? '' : s.pos ? '' : '空仓，没有可清的仓位';
  const open = oc === 'open' ? (capped ? '已开至上限' : '<span class="spin"></span>开仓中') : s.opening ? '<span class="spin"></span>开仓中' : `开仓${r ? '<small>至上限</small>' : ''}`;
  const close = s.closing ? '<span class="spin"></span>清仓中' : oc === 'close' && !s.pos ? '已清仓' : `清仓${s.pos ? `<small>${qtyTxt(s, 'a', s.pos.a.qty)}</small>` : ''}`;
  const conf = state.cconf?.id === s.id ? confHTML(s, state.cconf.kind) : '';
  return `<span class="cslot" ${ob && !s.opening ? `data-tip="${esc(ob)}"` : ''}><button class="cact open" data-act="c-open" data-id="${s.id}" ${ob || oc === 'open' ? 'disabled' : ''}>${open}</button></span>
    <span class="cslot" ${cb ? `data-tip="${esc(cb)}"` : ''}><button class="cact close" data-act="c-close" data-id="${s.id}" ${cb || s.closing || (oc === 'close' && !s.pos) ? 'disabled' : ''}>${close}</button></span>${conf}`;
}
const actsSig = (s) => [state.cconf?.id === s.id ? state.cconf.kind : '', openBlock(s), openBlock(s, true), s.rule?.oneClick, s.pos?.a.qty, s.closing, s.opening, s.rule?.max, state.unit].join('|');
function setConf(id, kind) {
  clearTimeout(cconfTimer);
  state.cconf = id ? { id, kind, at: Date.now() } : null;
  if (id) cconfTimer = setTimeout(() => setConf(null), 5000);
  renderWatch();
}

/* ---------- 卡片墙：B 的卡片 + 拖动 + 墙尾“添加价差”；结构变化才重建，平时原位刷新 ---------- */
let iSig = '';
renderWatch = function renderWall() {
  renderSummary();
  $('#bdense').innerHTML = BDENSE.map(([k, l]) => `<button class="${(state.dense ? 'dense' : 'std') === k ? 'on' : ''}" data-act="bdense" data-v="${k}">${l}</button>`).join('');
  const grid = $('#watch-body'), space = $('#bspace');
  /* 打开详情时锁定卡片宽度为打开前的尺寸：左栏变窄只减少列数，卡片本身不变大 */
  if (current() && !space.classList.contains('has-detail')) {
    const c = grid.querySelector('.card');
    if (c) grid.style.setProperty('--card-w', `${Math.round(c.getBoundingClientRect().width)}px`);
  }
  space.classList.toggle('has-detail', !!current());
  fitCards();
  grid.classList.toggle('dense', state.dense);
  if (!state.spreads.length) {
    iSig = '';
    grid.innerHTML = `<div class="cwrap-empty cempty"><div class="glyph" aria-hidden="true"></div><div class="big">还没有价差</div><div>选两个市场组成一个价差，或者从机会页挑一个加入自选。</div>
      <div style="display:flex;gap:8px;margin-top:8px"><button class="btn primary" data-act="add-open">+ 添加价差</button><button class="btn" data-act="page" data-v="opps">看看当前机会</button></div></div>`;
    return;
  }
  const q = norm(state.q);
  const list = iOrdered(state.spreads.filter((s) => !q || norm(labelOf(s) + symOf(s.a) + symOf(s.b) + legShort(s.a) + legShort(s.b)).includes(q)));
  const sig = [state.sel, state.dense, state.unit, q, ...list.map((s) => `${s.id}:${statusOf(s)}:${s.basis}:${!!s.rule}:${s.rule?.reduceOnly}:${s.rule?.name}`)].join('|');
  if (sig === iSig && grid.querySelector('.card')) {
    for (const s of list) {
      const el = grid.querySelector(`[data-live="${s.id}"]`), acts = grid.querySelector(`[data-acts="${s.id}"]`), sig = actsSig(s);
      if (el) el.innerHTML = cardLive(s);
      if (acts && acts.dataset.sig !== sig) { acts.dataset.sig = sig; acts.innerHTML = actsHTML(s); }
    }
    drawSparks();
    return;
  }
  iSig = sig;
  const add = q ? '' : '<button class="cadd" data-act="add-open"><span class="plus" aria-hidden="true">＋</span><b>添加价差</b><small>两条腿各自选择，或从「机会」页挑选</small></button>';
  grid.innerHTML = list.length || add
    ? list.map((s) => cardHTML(s).replace('<article ', '<article draggable="true" ').replace(/<\/article>$/, `<div class="cacts" data-acts="${s.id}" data-sig="${esc(actsSig(s))}">${actsHTML(s)}</div></article>`)).join('') + add
    : '<div class="cwrap-empty wempty">没有符合筛选的价差</div>';
  drawSparks();
};

/* ---------- 拖动排列 ---------- */
let dragId = null;
const clearMarks = () => $$('.card.drop-before, .card.drop-after').forEach((c) => c.classList.remove('drop-before', 'drop-after'));
document.addEventListener('dragstart', (e) => {
  const c = e.target.closest?.('.card');
  if (!c) return;
  dragId = c.dataset.id;
  e.dataTransfer.effectAllowed = 'move';
  e.dataTransfer.setData('text/plain', dragId);
  requestAnimationFrame(() => c.classList.add('dragging'));
});
document.addEventListener('dragover', (e) => {
  const c = e.target.closest?.('.card');
  if (!dragId || !c || c.dataset.id === dragId) return;
  e.preventDefault();
  const r = c.getBoundingClientRect(), after = e.clientX > r.left + r.width / 2;
  if (!c.classList.contains(after ? 'drop-after' : 'drop-before')) { clearMarks(); c.classList.add(after ? 'drop-after' : 'drop-before'); }
});
document.addEventListener('drop', (e) => {
  const c = e.target.closest?.('.card');
  if (!dragId || !c) return;
  e.preventDefault();
  const after = c.classList.contains('drop-after'), all = iOrdered([...state.spreads]).map((s) => s.id).filter((id) => id !== dragId);
  all.splice(all.indexOf(c.dataset.id) + (after ? 1 : 0), 0, dragId);
  state.iorder = all;
  saveOrder();
  iSig = '';
  renderWatch();
});
document.addEventListener('dragend', () => { dragId = null; clearMarks(); $$('.card.dragging').forEach((c) => c.classList.remove('dragging')); });

/* ---------- 右侧详情：中栏看行情与本回合（报价条、本回合条、图表、两腿行情），右栏做操作与回看（规则、最近记录） ---------- */
/** 本回合条：放在中栏报价条下方；资金费差已在报价条里，这里不重复。 */
function posHTML(s) {
  const f = posFacts(s), P = s.pos;
  const leg = (k) => `<span class="pl"><span class="legtag ${k}">${k.toUpperCase()}</span> ${fmt(P[k].qty, qtyDec(P[k].qty))} ${esc(s[k].base)} ≈ ${fmt(f[k === 'a' ? 'na' : 'nb'], 0)} ${quoteLabel(s)}</span>`;
  const kv = (k, v, cls = '') => `<div><span class="k">${k}</span><span class="v num ${cls}">${v}</span></div>`;
  return `<div class="pnl"><span class="k">本回合</span><span class="v num ${f ? sign(f.net) : 'mute'}">${f ? fmtS(f.net, 2) : '空仓'}</span></div>
    <div class="pkv">
      <div class="full"><span class="k">持仓</span><span class="v num ${s.imb ? 'warn' : ''}">${P ? `${leg('a')}${leg('b')}` : '<span class="mute">空仓，满足入场条件后开仓</span>'}</span></div>
      ${kv('名义价值', f ? fmt(f.notional, 0) : '—')}${kv('成交价差', P ? fmtVal(s, P.fillIn) : '—')}${kv('强平距离', f?.liq != null ? `${fmt(f.liq, 1)}%` : '—', f?.liq != null && f.liq < 20 ? 'warn' : '')}
      ${kv('浮盈', f ? fmtS(f.upnl, 2) : '—', f ? sign(f.upnl) : '')}${kv('资金费', P ? fmtS(P.funding, 2) : '—', P ? sign(P.funding) : '')}${kv('手续费', P ? fmtS(P.fee, 2) : '—')}
    </div>`;
}
/** 详情顶部报价条：中位价差只用于显示；入场 / 出场价差按可成交价计算，与规则触发一致。 */
function quoteHTML(s) {
  const r = s.rule, d = triggerDist(s), o = openOf(s), c = closeOf(s), oc = r?.oneClick;
  const cell = (k, v, sub, cls, tip) => `<div class="q"${tip ? ` data-tip="${esc(tip)}"` : ''}><span class="k">${k}</span><span class="v num ${cls}">${v}</span><span class="s num">${sub}</span></div>`;
  const line = (v, l) => (!r ? '没有规则' : oc ? (oc === 'open' ? '一键开仓' : '一键清仓') : `${l} ${fmtVal(s, v)}`);
  return cell('中位价差', fmtVal(s, s.live), '中间价', isStale(s) ? 'mute' : '', '')
    + cell('入场价差', fmtVal(s, o), line(r?.entry, '入场线'), !oc && r && o > r.entry ? 'acc' : '', '')
    + cell('出场价差', fmtVal(s, c), line(r?.exit, '出场线'), !oc && r && s.pos && c < r.exit ? 'exi' : '', '')
    + cell('距触发', oc || d == null ? '—' : d <= 0 ? '已满足' : distText(s, d), !r ? '—' : oc ? stateLine(s)[1] : s.pos ? '持仓中 · 看出场' : '空仓 · 看入场', !oc && d != null && d <= 0 ? (s.pos ? 'exi' : 'acc') : '', '')
    + cell('资金费差', carryHTML2(s), '当前周期预估', '', '');
}
function recentHTML(s) {
  const side = (x) => (x === 'buy' ? '买入' : '卖出');
  const ev = [
    ...state.orders.filter((o) => o.sid === s.id).map((o) => ({ t: o.t, k: '订单', leg: o.leg, txt: `${side(o.side)} ${fmt(o.qty, qtyDec(o.qty))} · ${ORDER_ST[o.status][0]}`, cls: ORDER_ST[o.status][1] })),
    ...state.fills.filter((f) => f.sid === s.id).map((f) => ({ t: f.t, k: '成交', leg: f.leg, txt: `${side(f.side)} ${fmt(f.qty, qtyDec(f.qty))} @ ${fmtPx(f.px)}`, cls: '' })),
    ...state.fundings.filter((f) => f.sid === s.id).map((f) => ({ t: f.t, k: '资金费', leg: f.leg, txt: fmtS(f.amt, 2), cls: sign(f.amt) })),
  ].sort((a, b) => b.t - a.t).slice(0, 12);
  return ev.length
    ? ev.map((e) => `<div class="ir"><span class="num mute">${when(e.t)}</span><span class="ik">${e.k}</span><span class="legtag ${e.leg}">${e.leg.toUpperCase()}</span><span class="${e.cls}">${esc(e.txt)}</span></div>`).join('')
    : '<div class="mute" style="font-size:12px">这一组还没有记录</div>';
}
function updateSide() {
  const s = current();
  if (!s || !$('#i-pos') || !$('#i-quote')) return;
  $('#i-quote').innerHTML = quoteHTML(s);
  $('#i-pos').innerHTML = posHTML(s);
  $('#i-rec-list').innerHTML = recentHTML(s);
}
/** 三栏：左卡片墙对齐到整列卡片（1–3 列），中间详情占其余宽度，右侧固定 300px。 */
const I_SIDE_W = 300, I_MIN_DETAIL = 480, I_AUTO_DETAIL = 640, I_COLS_KEY = 'ti-cols';
state.icols = +localStorage.getItem(I_COLS_KEY) || 0; /* 0 表示自动：优先保证详情至少 640px 宽 */
function cardMetrics() {
  const grid = $('#watch-body'), cs = getComputedStyle(grid);
  return {
    gap: parseFloat(cs.columnGap) || 8,
    cw: parseFloat(grid.style.getPropertyValue('--card-w')) || 278,
    chrome: Math.max(12, grid.offsetWidth - grid.clientWidth) + parseFloat(cs.paddingLeft) + parseFloat(cs.paddingRight) + 2,
  };
}
const maxCols = (m, total) => clamp(Math.floor((total - I_SIDE_W - 4 - I_MIN_DETAIL - m.chrome + m.gap) / (m.cw + m.gap)), 1, 4);
function fitCards() {
  const ws = $('#bspace');
  if (!ws.classList.contains('has-detail')) return;
  const m = cardMetrics(), auto = clamp(Math.floor((ws.clientWidth - I_SIDE_W - 4 - I_AUTO_DETAIL - m.chrome + m.gap) / (m.cw + m.gap)), 1, 3);
  const cols = clamp(state.icols || auto, 1, maxCols(m, ws.clientWidth));
  ws.style.setProperty('--cards-w', `${cols * m.cw + (cols - 1) * m.gap + m.chrome}px`);
}
/* 拖动左栏与详情之间的分隔条：按整列卡片吸附，卡片大小不变；列数记在浏览器里。 */
document.addEventListener('pointerdown', (e) => {
  const sp = e.target.closest?.('#bspace > .splitter');
  if (!sp || !$('#bspace').classList.contains('has-detail')) return;
  e.stopPropagation(); e.preventDefault();
  sp.setPointerCapture(e.pointerId); sp.classList.add('drag');
  const ws = $('#bspace'), m = cardMetrics(), left = ws.getBoundingClientRect().left;
  const move = (ev) => {
    const cols = clamp(Math.round((ev.clientX - left - m.chrome + m.gap) / (m.cw + m.gap)), 1, maxCols(m, ws.clientWidth));
    if (cols !== state.icols) { state.icols = cols; fitCards(); }
  };
  const up = () => { sp.classList.remove('drag'); sp.removeEventListener('pointermove', move); sp.removeEventListener('pointerup', up); localStorage.setItem(I_COLS_KEY, String(state.icols)); };
  sp.addEventListener('pointermove', move); sp.addEventListener('pointerup', up);
}, true);
const iBaseCenter = renderCenter;
renderCenter = function renderThreePane() {
  iBaseCenter();
  const s = current(), el = $('#center'), side = $('#iside');
  if (!s || !$('#chart-wrap')) { side.innerHTML = ''; return; }
  const body = document.createElement('div');
  body.className = 'cbody';
  body.innerHTML = `<section class="isec ichart"></section>
    <section class="isec ilegs"><div class="ish">两腿行情</div></section>`;
  body.querySelector('.ichart').append($('#chart-wrap'));
  body.querySelector('.ilegs').append($('#legs'));
  const quote = document.createElement('div');
  quote.className = 'iquote';
  quote.id = 'i-quote';
  const pos = document.createElement('div');
  pos.className = 'ipos';
  pos.id = 'i-pos';
  el.insertBefore(quote, $('#alerts'));
  el.insertBefore(pos, $('#alerts'));
  el.insertBefore(body, $('#rdrawer'));
  side.innerHTML = `<div class="ihead"><span class="pt">${esc(labelOf(s))} <span class="mute" style="font-weight:400">${legShort(s.a)} ⇄ ${legShort(s.b)}</span></span>
      <button class="btn sm" data-act="detail-close" data-tip="收起详情（Esc）">收起 ✕</button></div>
    <div class="sscroll"><section class="isec istrat" id="i-strat"></section><section class="isec irecs"><div class="ish">最近记录<button class="btn ghost sm" data-act="i-onlysel" data-tip="底部面板只看这一组">底部看全部 →</button></div><div class="irec" id="i-rec-list"></div></section></div>`;
  placeRuleForm();
  updateSide();
  updateStrat();
  drawChart();
};
/* ---------- 策略设置窗口：规则表单（常用 + 更多设置的全部分组）放进单独的大窗口；右栏只留摘要 ----------
   表单元素仍是方案 A 的 #rulebar / #rdrawer（同一份草稿、校验与保存），只是挪到窗口里显示；窗口关闭时收进隐藏容器。 */
Object.assign(state, { smAsk: false });
const iStore = () => $('#i-store') || document.body.appendChild(Object.assign(document.createElement('div'), { id: 'i-store', hidden: true }));
/** 把 renderCenter 新建的规则表单放到当前位置（窗口打开时放进窗口，否则收进隐藏容器），并移除旧的那份。 */
function placeRuleForm() {
  const bar = $('#center #rulebar'), dr = $('#center #rdrawer');
  if (!bar) return;
  $$('#i-store #rulebar, #i-store #rdrawer, #sm-common #rulebar, #sm-adv #rdrawer').forEach((e) => e.remove());
  if (state.layer === 'strat' && $('#sm-common')) {
    $('#sm-common').append(bar); $('#sm-adv').append(dr);
    const cw = $('.cbody .ichart #chart-wrap');
    if (cw) { $('#sm-chart #chart-wrap')?.remove(); $('#sm-chart').append(cw); }
  } else iStore().append(bar, dr);
}
const SM_LABEL = { basis: '开平依据', entry: '入场线', exit: '出场线', R: '基准值 R', max: '规模上限', omin: '单笔下限', omax: '单笔上限', stop: '止损', vr: '价值比例', levA: 'A 杠杆', levB: 'B 杠杆',
  speed: '执行速度', slip: '滑点', name: '名称', reduceOnly: '只减仓', single: '单回合', disOpen: '禁开', disClose: '禁清', fullStop: '满限额禁开', ab: '首腿偏好',
  mmrOpen: 'MMR 禁开', mmrReduce: 'MMR 强减', liqOpen: '强平距禁开', liqReduce: '强平距强减', start: '开始时间', transfer: '移仓方向', noRevClose: '禁止反向平仓',
  ladder: '仓位梯度', trig: '触发方式', adjOn: '定时调仓', alertPct: '涨跌幅提醒', alertHi: '价差高于提醒', alertLo: '价差低于提醒', regress: '回归比例', rateMul: '显示倍数' };
const SM_SPREAD = new Set(['entry', 'exit', 'stop', 'adjEntry', 'adjExit', 'alertHi', 'alertLo']);
function smVal(s, d, k, v) {
  if (v == null || v === '') return '—';
  if (typeof v === 'boolean') return v ? '开' : '关';
  if (k === 'ladder') return `开 ${v.open.length} 档 · 清 ${v.close.length} 档`;
  if (k === 'speed') return SPEEDS.find(([x]) => x === v)?.[1] ?? v;
  if (k === 'basis') return v === 'ratio' ? '比值' : '差价';
  if (k === 'trig') return v === 'ladder' ? '仓位梯度' : '入场 / 出场线';
  if (SM_SPREAD.has(k) && typeof v === 'number') return fmtVal(s, v, d.basis);
  return typeof v === 'number' ? fmt(v, Number.isInteger(v) ? 0 : 3) : String(v);
}
/** 草稿相对已保存规则的改动，按字段列出“旧 → 新”。 */
function smDiff(s, d) {
  if (!s.rule || state.draftNew) return null;
  const old = draftOf(s), out = [];
  for (const k of Object.keys(d)) if (JSON.stringify(d[k]) !== JSON.stringify(old[k])) out.push([SM_LABEL[k] ?? k, smVal(s, old, k, old[k]), smVal(s, d, k, d[k])]);
  return out;
}
/** 窗口右侧实时预览：按草稿的入场 / 出场线与当前可成交价差算距离，按规模上限算还能开几批。 */
function smPrevHTML(s) {
  const d = state.draft;
  if (!d) return '';
  const same = d.basis === s.basis, f = posFacts(s), legMax = Math.max(f?.na ?? 0, f?.nb ?? 0), rem = d.max - legMax, q = quoteLabel(s);
  const exMin = Math.max(EX_MIN[s.a.venue] ?? 0, EX_MIN[s.b.venue] ?? 0);
  const dist = (now, line, up) => (!isFinite(line) ? '—' : (up ? now >= line : now <= line) ? '<span class="acc">已满足</span>' : `还差 ${distText(s, Math.abs(line - now))}`);
  const diff = smDiff(s, d);
  return `<div class="ssh"><span>按当前盘口预览</span></div>
    ${same ? `<div class="skv">
      <span class="k">入场价差</span><span class="v">${fmtVal(s, openOf(s))}</span>
      <span class="k">入场线</span><span class="v">${isFinite(d.entry) ? fmtVal(s, d.entry, d.basis) : '—'}</span>
      <span class="k">距入场</span><span class="v">${dist(openOf(s), d.entry, true)}</span>
      <span class="k">出场价差</span><span class="v">${fmtVal(s, closeOf(s))}</span>
      <span class="k">出场线</span><span class="v">${isFinite(d.exit) ? fmtVal(s, d.exit, d.basis) : '—'}</span>
      <span class="k">距出场</span><span class="v">${s.pos ? dist(closeOf(s), d.exit, false) : '空仓'}</span></div>`
    : '<div class="pnote">切换了开平依据，保存后按新依据重新计算价差与图表。</div>'}
    <div class="ssh" style="margin-top:16px"><span>仓位</span></div>
    <div class="skv">
      <span class="k">较大一腿名义</span><span class="v">${fmt(legMax, 0)} ${q}</span>
      <span class="k">规模上限</span><span class="v">${isFinite(d.max) ? `${fmt(d.max, 0)} ${q}` : '—'}</span>
      <span class="k">还能开</span><span class="v">${isFinite(rem) && isFinite(d.omin) && d.omin > 0 ? (rem > 0 ? `${fmt(rem, 0)} ${q} · 约 ${Math.floor(rem / d.omin)} 批` : '<span class="warn">已到上限</span>') : '—'}</span>
      <span class="k">交易所最低</span><span class="v ${isFinite(d.omin) && d.omin < exMin ? 'warn' : ''}">${fmt(exMin, 0)} ${q}</span></div>
    ${diff ? `<div class="ssh" style="margin-top:16px"><span>本次改动</span><small>${diff.length} 项</small></div>
      ${diff.length ? `<div class="pdiff">${diff.slice(0, 8).map(([l, a, b]) => `<div><span>${l}</span><span class="num">${a} → <b>${b}</b></span></div>`).join('')}${diff.length > 8 ? `<div><span>其他 ${diff.length - 8} 项</span></div>` : ''}</div>` : '<div class="pnote">还没有修改</div>'}` : '<div class="pnote" style="margin-top:16px">新规则：保存后创建，默认暂停。</div>'}`;
}
/** 一键开仓 / 清仓状态下编辑：顶部提示保存后恢复为表单里的设置。 */
function smBanner() {
  $('#sm-common .smoc')?.remove();
  const oc = current()?.rule?.oneClick;
  if (oc) $('#sm-common').insertAdjacentHTML('afterbegin', `<div class="smoc">当前为一键${oc === 'open' ? '开仓' : '清仓'}状态，保存后按下面的设置运行。</div>`);
}
/** 差价类入场线为负时在标签旁标“负开”。 */
function smNegTag() {
  const d = state.draft, sf = $('#sm-common #f-entry')?.closest('.sf');
  if (sf) sf.classList.toggle('neg', !!d && d.basis === 'spread' && d.entry < 0);
}
/** 仓位梯度紧跟在入场 / 出场线之后（常用组里），不再单独成组。 */
function smPlaceLadder() {
  const lad = [...$$('#sm-adv .rsec')].find((x) => x.querySelector('h4')?.textContent === '仓位梯度'), at = $('#sm-common [data-f="trig"]')?.closest('.sf');
  if (lad && at) { lad.classList.add('sm-inline'); lad.hidden = false; at.after(lad); }
}
/** 窗口右侧的表单按标签页分组显示，一次只看一组。 */
const SM_TABS = [['常用', ['#common', '仓位梯度', '基本', '触发']], ['风控', ['杠杆', '风控']], ['执行', ['执行']], ['调仓与提醒', ['定时调仓', '提醒']], ['仓位', ['仓位']]];
state.smTab = '常用';
function smNav() {
  const nav = $('#sm-nav');
  if (!nav) return;
  const tab = SM_TABS.find(([k]) => k === state.smTab) || SM_TABS[0], secs = $$('#sm-adv .rsec');
  const inTab = (list, sec) => list.includes(sec.querySelector('h4')?.textContent);
  $('#sm-form .smsec').hidden = !tab[1].includes('#common');
  secs.forEach((sec) => { sec.hidden = !inTab(tab[1], sec); });
  nav.innerHTML = SM_TABS.map(([k, list]) => {
    const bad = (list.includes('#common') && $('#sm-common .inp.err, #sm-common .ferr:not(:empty)')) || secs.some((sec) => inTab(list, sec) && sec.querySelector('.inp.err, .ferr:not(:empty)'));
    return `<button class="${k === state.smTab ? 'on' : ''} ${bad ? 'bad' : ''}" data-act="sm-go" data-v="${k}">${k}</button>`;
  }).join('');
}
/** 底部：撤销 / 保存行常驻；关闭时有未保存修改则换成“放弃 / 继续编辑”提示，两者只切换显示，不互相销毁。 */
function smFoot() {
  const foot = $('#sm-foot');
  if (!foot) return;
  const act = $('#sm-common .rb-act');
  if (act) { foot.querySelector('.rb-act')?.remove(); foot.prepend(act); }
  if (!foot.querySelector('.smask')) foot.insertAdjacentHTML('beforeend', '<div class="smask"><span class="why">有未保存的修改，关闭会丢弃这些修改。</span><button class="btn" data-act="sm-keep">继续编辑</button><button class="btn danger" data-act="sm-discard">放弃修改</button></div>');
  foot.classList.toggle('asking', state.smAsk);
}
function openStrat() {
  const s = current();
  if (!s) return;
  if (!state.draft) { startNewRule(); if (!state.draft) return; }
  state.layer = 'strat';
  state.smAsk = false;
  state.drawer = true;
  renderLayer();
}
function closeStrat() {
  state.layer = null;
  state.smAsk = false;
  state.drawer = false;
  renderLayer();
  renderRule();
}
function askCloseStrat() {
  if (!isDirty()) { closeStrat(); return; }
  state.smAsk = true;
  smFoot();
}
const iBaseLayer = renderLayer;
renderLayer = function renderLayerWithStrategy() {
  $$('#layer #rulebar, #layer #rdrawer').forEach((e) => iStore().append(e));
  const back = $('#layer #chart-wrap');
  if (back) { $('.cbody .ichart')?.append(back); requestAnimationFrame(drawChart); }
  if (state.layer !== 'strat') { iBaseLayer(); return; }
  const s = current();
  $('#layer').innerHTML = `<div class="scrim" data-act="scrim"><div class="modal smodal" role="dialog" aria-modal="true" aria-label="策略设置">
      <div class="mhead"><h3>${state.draftNew ? '设置规则' : '编辑策略'} · ${esc(labelOf(s))} <span style="font-weight:400">${legShort(s.a)} ⇄ ${legShort(s.b)}</span></h3><button class="btn ghost icon" data-act="sm-close" aria-label="关闭" data-tip="关闭（Esc）">✕</button></div>
      <div class="sm-body">
        <div class="sm-left"><div class="sm-chart" id="sm-chart"></div><div class="sm-prev" id="sm-prev" aria-label="实时预览"></div></div>
        <div class="sm-right"><nav class="sm-tabs" id="sm-nav" aria-label="设置分组"></nav>
          <div class="sm-form" id="sm-form"><section class="smsec"><div id="sm-common"></div></section><div id="sm-adv"></div></div></div></div>
      <div class="mfoot" id="sm-foot"></div></div></div>`;
  $('#sm-common').append($('#rulebar'));
  $('#sm-adv').append($('#rdrawer'));
  const cw = $('#chart-wrap');
  if (cw) $('#sm-chart').append(cw);
  renderRule();
  requestAnimationFrame(drawChart);
  setTimeout(() => $('#f-entry')?.focus());
};
const iBaseRule = renderRule;
renderRule = function renderRuleWithStrategy() {
  iBaseRule();
  if (state.layer === 'strat') { smPlaceLadder(); smBanner(); smNegTag(); smFoot(); smNav(); $('#sm-prev').innerHTML = smPrevHTML(current()); }
  updateStrat();
};
const iBaseRuleState = updateRuleState;
updateRuleState = function updateRuleStateWithStrategy() {
  iBaseRuleState();
  if (state.layer === 'strat') { smNegTag(); smNav(); $('#sm-prev').innerHTML = smPrevHTML(current()); }
  else updateStrat();
};

/* ---------- 右栏策略摘要：运行开关、常用参数、已启用的高级项；图上拖线后在这里确认保存 ---------- */
function advTags(s, r) {
  const n = ['mmrOpen', 'mmrReduce', 'liqOpen', 'liqReduce'].filter((k) => r[k] > 0).length;
  return [r.reduceOnly && '只减仓', r.single && '单回合', r.stop != null && `止损 ${fmtVal(s, r.stop)}`, r.disOpen && '禁开', r.disClose && '禁清', r.fullStop && '满限额禁开',
    n && `风险阈值 ${n} 项`, r.adjOn && `定时调仓 ${r.adjAt}`,
    (r.alertPct != null || r.alertHi != null || r.alertLo != null) && '价格提醒', r.start && `开始 ${r.start}`, r.transfer !== 'none' && '移仓', r.noRevClose && '禁止反向平仓',
    r.ab !== 'auto' && `先下 ${r.ab.toUpperCase()} 腿`].filter(Boolean);
}
function stratHTML(s) {
  if (!s.rule) {
    const ok = [s.a, s.b].every(wallet);
    return `<div class="sthead"><b>策略</b></div><div class="pnote">只看行情，还没有规则。</div>
      <div class="acts">${ok ? '<button class="btn primary sm" data-act="strat-open">设置规则</button>' : '<span class="warn">缺少钱包，不能设置规则</span>'}</div>`;
  }
  const r = s.rule, q = quoteLabel(s), tags = advTags(s, r), d = state.draft, lad = r.trig === 'ladder';
  const dirty = state.layer !== 'strat' && !r.oneClick && isDirty();
  const row = (k, v) => `<div><span>${k}</span><b>${v}</b></div>`;
  return `<div class="sthead"><b>策略</b>${toggleHTML(s)}<button class="btn sm stedit" data-act="strat-open"><span aria-hidden="true">✎</span>编辑策略</button></div>
    ${r.oneClick ? `<div class="stoc"><span>${esc(stateLine(s)[1])}</span><button class="btn sm" data-act="oc-restore">恢复原设置</button></div>` : `<div class="stlines">
      <div><span>${lad ? '首档开仓' : '入场线'}${s.basis === 'spread' && r.entry < 0 ? '<i class="negtag">负开</i>' : ''}</span><b class="acc">${fmtVal(s, r.entry)}</b></div>
      <div><span>${lad ? '首档清仓' : '出场线'}</span><b class="exi">${fmtVal(s, r.exit)}</b></div></div>`}
    <div class="strows">
      ${r.oneClick ? '' : row('触发方式', lad ? `仓位梯度 · 开 ${r.ladder.open.length} / 清 ${r.ladder.close.length} 档` : '入场 / 出场线')}
      ${row('开平依据', s.basis === 'ratio' ? `比值 · R ${fmt(s.R, 4)}` : '差价')}
      ${row('规模上限', `${fmt(r.max, 0)} ${q} · ${s.basis === 'ratio' ? '较大腿' : '逐腿'}`)}
      ${row('单笔金额', `${fmt(r.omin, 0)}–${fmt(r.omax, 0)} ${q}`)}
      ${row('执行', `${SPEEDS.find(([k]) => k === r.speed)?.[1]} · 滑点 ${r.slip} tick`)}
      ${row('杠杆', `A ${r.levA ? `${r.levA}x` : '—'} · B ${r.levB ? `${r.levB}x` : '—'}`)}</div>
    ${tags.length ? `<div class="stags">${tags.map((x) => `<span>${esc(x)}</span>`).join('')}</div>` : ''}
    ${dirty ? `<div class="sdirty"><span>${(smDiff(s, d) || []).map(([l, , b]) => `${l} → ${b}`).join('，') || '有未保存的修改'}</span><span class="sp"></span>
      <button class="btn ghost sm" data-act="revert">撤销</button><button class="btn primary sm" data-act="save">保存</button></div>` : ''}
    ${s.pos ? `<button class="btn danger stclose" data-act="close-all" ${s.closing ? 'disabled' : ''}>${s.closing ? '平仓中…' : '平掉全部仓位'}</button>` : ''}`;
}
function updateStrat() {
  const el = $('#i-strat'), s = current();
  if (el && s) { el.innerHTML = stratHTML(s); el.parentElement.scrollLeft = 0; }
}

const iBaseLive = updateCenterLive;
updateCenterLive = function updateRightDetail() { iBaseLive(); updateSide(); if (state.layer === 'strat' && $('#sm-prev')) $('#sm-prev').innerHTML = smPrevHTML(current()); };

Object.assign(ACTIONS, {
  'c-open': (b) => setConf(b.dataset.id, 'open'),
  'c-close': (b) => setConf(b.dataset.id, 'close'),
  'c-cancel': () => setConf(null),
  'c-ok': (b) => {
    if (Date.now() - (state.cconf?.at ?? 0) < 400) return; /* 面板刚弹出时的点击视为误触 */
    const s = state.spreads.find((x) => x.id === b.dataset.id), kind = state.cconf?.kind;
    setConf(null);
    if (s) oneClick(s, kind);
  },
  save: () => { saveRule(); if (state.layer === 'strat' && !isDirty()) closeStrat(); },
  'oc-restore': () => ocRestore(current()),
  'strat-open': openStrat,
  'new-rule': openStrat,
  'sm-close': askCloseStrat,
  'sm-keep': () => { state.smAsk = false; smFoot(); },
  'sm-discard': () => { revertRule(); closeStrat(); },
  'sm-go': (b) => { state.smTab = b.dataset.v; smNav(); $('#sm-form').scrollTop = 0; },
  'i-onlysel': () => { state.onlySel = true; setTab('fills'); },
  'i-arrange': (b) => arrange(b.dataset.v),
  'i-near': (b) => { if (b.dataset.id) select(b.dataset.id); },
  'i-ping': () => {
    const ids = state.spreads.filter((s) => groupOf(s) === 'attn').map((s) => s.id);
    for (const id of ids) { const c = $(`#watch-body .card[data-id="${id}"]`); if (c) { c.classList.remove('ping'); void c.offsetWidth; c.classList.add('ping'); } }
    $(`#watch-body .card[data-id="${ids[0]}"]`)?.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
  },
});
window.addEventListener('resize', () => { fitCards(); drawChart(); });
const iBaseScrim = ACTIONS.scrim;
ACTIONS.scrim = (b, e) => { if (state.layer === 'strat') { if (e.target === b) askCloseStrat(); return; } iBaseScrim(b, e); };
/* 策略窗口里 Esc：有未保存修改时先询问，否则直接关闭。 */
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && state.layer === 'strat') { e.preventDefault(); e.stopImmediatePropagation(); askCloseStrat(); }
}, true);
/* 卡片上有待确认的开仓 / 清仓时，Esc 只取消确认，不收起详情。 */
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && state.cconf && !state.layer) { e.preventDefault(); e.stopImmediatePropagation(); setConf(null); }
}, true);
/* 光标在详情的输入框里时，第一次 Esc 先离开输入框，再按一次收起详情。 */
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && e.target.matches?.('#center input, #iside input') && !state.layer && !state.drawer) e.target.blur();
}, true);
document.addEventListener('keydown', (e) => {
  if ((e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') || state.layer || e.target.matches?.('input, textarea') || state.page !== 'watch') return;
  e.preventDefault();
  moveSel(e.key === 'ArrowRight' ? 1 : -1);
});
