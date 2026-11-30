/* 方案 B：自选页改为卡片墙。每个套利对一张卡片，外部直接展示中位价差、迷你走势、触发进度、持仓与风险；
   点卡片在右侧打开方案 A 的完整详情（图表、规则条、两腿行情、更多设置）。数据、机会页、添加流程、终端与规则逻辑全部复用 A。 */
'use strict';

const BSORTS = [['default', '默认'], ['trigger', '距触发'], ['pnl', '本回合'], ['notional', '名义价值']];
const BDENSE = [['std', '标准'], ['dense', '紧凑']];
Object.assign(state, { bsort: 'default', dense: false, border: [], bsortAt: 0, gridHover: false });

/* ---------- 卡片渲染：结构只在状态变化时重建，数值每秒原位刷新 ---------- */
function cardHTML(s) {
  const st = statusOf(s);
  return `<article class="card st-${st} ${s.rule ? '' : 'watch'} ${s.err ? 'err' : ''} ${isStale(s) ? 'stale' : ''} ${s.id === state.sel ? 'sel' : ''}" data-act="card" data-id="${s.id}" data-spread="${s.id}" tabindex="0" aria-label="${esc(labelOf(s))} ${legShort(s.a)} 对 ${legShort(s.b)}">
    <header class="ch">${s.rule ? miniToggle(s) : '<span class="cst">只看行情</span>'}
      <div class="cname"><b>${esc(labelOf(s))}</b><span class="clegs">${legShort(s.a)} ⇄ ${legShort(s.b)}</span></div>
      ${s.basis === 'ratio' ? '<span class="tagm">比值</span>' : ''}
      <button class="wmore" data-act="ctx" data-id="${s.id}" aria-label="更多操作">⋯</button></header>
    <div class="clive" data-live="${s.id}">${cardLive(s)}</div></article>`;
}
function cardAlerts(s) {
  const row = (k, html) => `<div class="alert ${k}"><i></i><div class="msg">${html}</div></div>`;
  let h = '';
  if (s.err) h += row('err', `<b>已自动暂停</b> ${esc(s.err.venue)} code ${esc(s.err.code)}`);
  if (s.imb && s.pos) h += row('warn', `<b>两腿不平衡</b> <span class="num">A ${fmt(s.pos.a.qty, 2)} · B ${fmt(s.pos.b.qty, 2)}</span>`);
  if (isStale(s)) h += row('warn', `<b>${VENUES[staleVenue(s)].name} 行情中断</b> <span class="num">${state.gateDown}s</span>`);
  if (s.closing) h += row('info', '<b>平仓已提交</b>，等待确认');
  if (s.hint === 'created') h += row('info', '<b>新规则暂停中</b>，确认后启用');
  const missing = [s.a, s.b].filter((m) => !wallet(m));
  if (!s.rule && missing.length) h += row('warn', `<b>缺少钱包</b> ${missing.map(legShort).join('、')}`);
  return h ? `<div class="calerts">${h}</div>` : '';
}
/** 卡片上半部：中位价差、入 / 出线、迷你走势与触发进度条。 */
function cardTop(s) {
  const r = s.rule;
  const hit = r && openOf(s) > r.entry ? 'hit' : r && s.pos && closeOf(s) < r.exit ? 'hitx' : '';
  return `<div class="ctop"><div class="cmid"><div class="v ${hit}" data-tip="${esc(midTip(s))}">${fmtVal(s, s.live)}</div>
      <div class="t">${r ? `入 ${fmtVal(s, r.entry)} · 出 ${fmtVal(s, r.exit)}` : '没有规则'}</div></div>
      <canvas class="cspark" data-spark="${s.id}" aria-hidden="true"></canvas></div>
    ${r ? gaugeHTML(s) : ''}`;
}
/** 卡片：上半部 + 中部（持仓、名义与关键指标）+ 告警。 */
function cardLive(s) { return `${cardTop(s)}${cardBody(s)}${cardAlerts(s)}`; }
/** 卡片中部：持仓、名义与关键指标。 */
function cardBody(s) {
  const r = s.rule, f = posFacts(s);
  const leg = (k) => `${k.toUpperCase()} ${fmt(s.pos[k].qty, qtyDec(s.pos[k].qty))} ${esc(s[k].base)}`;
  const qty = s.pos ? `${leg('a')} · ${leg('b')}` : '<span class="mute">空仓</span>';
  const bal = !s.pos ? '' : s.imb ? '<span class="pill warn" style="margin:0">不平衡</span>' : '<span class="pill ok" style="margin:0">平衡</span>';
  return `<div class="cpos"><span class="k">持仓</span><span class="v ${s.imb ? 'warn' : ''}">${qty}</span>${bal}</div>
    ${f ? `<div class="cpos"><span class="k">名义</span><span class="v">A ${fmt(f.na, 0)} · B ${fmt(f.nb, 0)} ${quoteLabel(s)}</span></div>` : ''}
    <div class="ckv">
      <div><span class="k">名义价值</span><span class="v">${f ? fmt(f.notional, 0) : '<span class="mute">—</span>'}</span></div>
      <div><span class="k">本回合</span><span class="v ${f ? sign(f.net) : ''}" data-tip="已实现 + 浮盈 + 资金费 + 手续费">${f ? fmtS(f.net, 2) : '<span class="mute">—</span>'}</span></div>
      <div><span class="k">成交价差</span><span class="v">${s.pos ? fmtVal(s, s.pos.fillIn) : '<span class="mute">—</span>'}</span></div>
      <div><span class="k">资金费差</span><span class="v">${carryHTML2(s)}</span></div>
      <div><span class="k">强平距离</span><span class="v ${f?.liq != null && f.liq < 20 ? 'warn' : ''}">${f?.liq != null ? `${fmt(f.liq, 1)}%` : '<span class="mute">—</span>'}</span></div>
      <div><span class="k">规模上限</span><span class="v">${r ? fmt(r.max, 0) : '<span class="mute">—</span>'}</span></div>
    </div>`;
}
const BSORT_KEY = {
  trigger: (s) => { const d = triggerDist(s); return d == null ? Infinity : d; },
  pnl: (s) => -(posFacts(s)?.net ?? -Infinity),
  notional: (s) => -(posFacts(s)?.notional ?? 0),
};
/** 排序后的卡片顺序；鼠标停在卡片墙上时保持原顺序，其余时间最多每 4 秒重排一次，避免卡片频繁跳动。 */
function orderedSpreads(force) {
  const list = visibleSpreads();
  if (state.bsort === 'default') return list;
  const keep = !force && state.border.length && (state.gridHover || Date.now() - state.bsortAt < 4000);
  if (keep) {
    const idx = new Map(state.border.map((id, i) => [id, i]));
    return list.sort((x, y) => (idx.get(x.id) ?? 1e9) - (idx.get(y.id) ?? 1e9));
  }
  const k = BSORT_KEY[state.bsort];
  list.sort((x, y) => k(x) - k(y));
  state.border = list.map((s) => s.id);
  state.bsortAt = Date.now();
  return list;
}
let cardSig = '';
renderWatch = function renderCards(force) {
  $('#watch-chips').innerHTML = FILTERS.map(([k, l, f]) => {
    const n = state.spreads.filter(f).length;
    return `<button class="chip ${state.filter === k ? 'on' : ''}" data-act="filter" data-v="${k}">${l}<span class="n ${k === 'attn' && n ? 'attn' : ''}">${n}</span></button>`;
  }).join('');
  $('#bsort').innerHTML = BSORTS.map(([k, l]) => `<button class="${state.bsort === k ? 'on' : ''}" data-act="bsort" data-v="${k}">${l}</button>`).join('');
  $('#bdense').innerHTML = BDENSE.map(([k, l]) => `<button class="${(state.dense ? 'dense' : 'std') === k ? 'on' : ''}" data-act="bdense" data-v="${k}">${l}</button>`).join('');
  $('#bspace').classList.toggle('has-detail', !!current());
  const grid = $('#watch-body');
  grid.classList.toggle('dense', state.dense);
  if (!state.spreads.length) {
    cardSig = '';
    grid.innerHTML = `<div class="cwrap-empty cempty"><div class="glyph" aria-hidden="true"></div><div class="big">还没有价差</div>
      <div>选两个市场组成一个价差，或者从机会页挑一个加入自选。</div>
      <div style="display:flex;gap:8px;margin-top:8px"><button class="btn primary" data-act="add-open">+ 添加价差</button><button class="btn" data-act="page" data-v="opps">看看当前机会</button></div></div>`;
    return;
  }
  const list = orderedSpreads(force === true);
  const sig = [state.sel, state.dense, state.unit, ...list.map((s) => `${s.id}:${statusOf(s)}:${s.basis}:${!!s.rule}`)].join('|');
  if (sig === cardSig && grid.querySelector('.card')) {
    for (const s of list) { const el = grid.querySelector(`[data-live="${s.id}"]`); if (el) el.innerHTML = cardLive(s); }
    drawSparks();
    return;
  }
  cardSig = sig;
  grid.innerHTML = list.length ? list.map(cardHTML).join('') : '<div class="cwrap-empty wempty">没有符合筛选的价差</div>';
  drawSparks();
};

/* ---------- 详情：复用 A 的图表区，加一个收起按钮 ---------- */
state.closableDetail = true;
const baseRenderCenter = renderCenter;
renderCenter = function renderDetail() { baseRenderCenter(); injectDetailClose(); };
moveSel = function moveCard(dir) {
  const ids = $$('#watch-body .card').map((c) => c.dataset.id);
  if (!ids.length) return;
  const i = ids.indexOf(state.sel);
  select(ids[i < 0 ? 0 : clamp(i + dir, 0, ids.length - 1)]);
  $(`#watch-body .card[data-id="${state.sel}"]`)?.scrollIntoView({ block: 'nearest' });
};
Object.assign(ACTIONS, {
  card: (b) => (state.sel === b.dataset.id ? closeDetail() : select(b.dataset.id)),
  'card-toggle': (b) => toggleStatus(spreadById(b.dataset.id)),
  bsort: (b) => { state.bsort = b.dataset.v; renderWatch(true); },
  bdense: (b) => { state.dense = b.dataset.v === 'dense'; renderWatch(true); },
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && e.target.matches('.card') && !state.layer) { e.preventDefault(); ACTIONS.card(e.target); }
});

/* 启动后默认不展开详情，先看全部卡片。 */
document.addEventListener('DOMContentLoaded', () => {
  const grid = $('#watch-body');
  grid.addEventListener('mouseenter', () => { state.gridHover = true; });
  grid.addEventListener('mouseleave', () => { state.gridHover = false; });
  new ResizeObserver(drawSparks).observe(grid);
  state.sel = null; state.draft = null;
  renderAll();
});
