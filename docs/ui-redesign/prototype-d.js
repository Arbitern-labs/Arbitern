/* 方案 D：监控表。一张表看全部自选，按“需处理 → 运行中 → 已暂停 → 只看行情”分组，有问题的永远在最上面；
   每行一眼看到开关、中位价差、触发进度、持仓、名义价值、本回合、资金费差、强平距离；点一行在它下面展开方案 A 的详情。
   持仓、订单、成交等记录在顶部「记录」页。数据、规则、机会页与添加流程全部复用方案 A 的脚本。 */
'use strict';

state.closableDetail = true;
const D_COLS = [['状态', ''], ['价差', ''], ['中位价差', 'r'], ['触发', ''], ['持仓', ''], ['名义价值', 'r'], ['本回合', 'r'], ['资金费差', 'r c-carry'], ['强平距离', 'r'], ['', '']];

function dMsg(s) {
  const m = [];
  if (s.err) m.push(['err', `执行错误：${s.err.venue} ${s.err.sym}（code ${s.err.code}），已自动暂停`]);
  if (s.imb && s.pos) m.push(['warn', `两腿不平衡：A ${fmt(s.pos.a.qty, 2)} · B ${fmt(s.pos.b.qty, 2)} ${s.imb.unit}`]);
  if (isStale(s)) m.push(['warn', `${VENUES[staleVenue(s)].name} 行情中断 ${state.gateDown}s，暂不下单`]);
  if (s.closing) m.push(['info', '平仓已提交，等待账户确认']);
  if (s.hint === 'created') m.push(['info', '新规则处于暂停，确认后打开开关']);
  const missing = [s.a, s.b].filter((x) => !wallet(x));
  if (!s.rule && missing.length) m.push(['warn', `缺少钱包：${missing.map(legLong).join('、')}`]);
  return m.length ? `<div class="dmsg">${m.map(([k, t]) => `<span class="${k}">${esc(t)}</span>`).join('')}</div>` : '';
}
/** 每秒原位刷新的单元格；外层 display:contents，不影响行内网格。 */
function dRowLive(s) {
  const r = s.rule, f = posFacts(s), P = s.pos;
  const hit = r && openOf(s) > r.entry ? 'hit' : r && P && closeOf(s) < r.exit ? 'hitx' : '';
  const q = (k) => fmt(P[k].qty, qtyDec(P[k].qty));
  return `<div class="dmid ${hit} ${isStale(s) ? 'mute' : ''}" data-tip="${esc(midTip(s))}">${fmtVal(s, s.live)}</div>
    <div>${r ? gaugeHTML(s) : `<span class="mute" style="font-size:12px">${stateLine(s)[1]}</span>`}</div>
    <div class="dpos">${P ? `<span class="num">A ${q('a')} ${esc(s.a.base)} · B ${q('b')} ${esc(s.b.base)}</span><small class="${s.imb ? 'warn' : 'up'}">${s.imb ? '不平衡' : '平衡'}</small>` : '<span class="mute">空仓</span>'}</div>
    <div class="dnum">${f ? fmt(f.notional, 0) : '<span class="mute">—</span>'}</div>
    <div class="dnum ${f ? sign(f.net) : ''}" data-tip="已实现 + 浮盈 + 资金费 + 手续费">${f ? fmtS(f.net, 2) : '<span class="mute">—</span>'}</div>
    <div class="dnum c-carry">${carryHTML2(s)}</div>
    <div class="dnum ${f?.liq != null && f.liq < 20 ? 'warn' : ''}">${f?.liq != null ? `${fmt(f.liq, 1)}%` : '<span class="mute">—</span>'}</div>
    ${dMsg(s)}`;
}
function dRowHTML(s) {
  const r = s.rule, cls = s.err ? 'err' : s.imb || isStale(s) ? 'warn' : '';
  return `<div class="drow ${cls} ${s.id === state.sel ? 'sel' : ''}" data-act="drow" data-id="${s.id}" data-spread="${s.id}" tabindex="0" aria-expanded="${s.id === state.sel}">
    <div>${r ? miniToggle(s) : '<span class="cst">只看行情</span>'}</div>
    <div class="dname"><b>${esc(labelOf(s))}${s.basis === 'ratio' ? ' <span class="tagm">比值</span>' : ''}</b><small>${legShort(s.a)} ⇄ ${legShort(s.b)}${r ? ` · 入 ${fmtVal(s, r.entry)} / 出 ${fmtVal(s, r.exit)}` : ''}</small></div>
    <div style="display:contents" data-live="${s.id}">${dRowLive(s)}</div>
    <button class="wmore" style="grid-row:1;grid-column:-2/-1" data-act="ctx" data-id="${s.id}" aria-label="更多操作">⋯</button></div>`;
}

/* ---------- 监控表：分组或展开状态变化时重建，平时只刷新各行数值，展开的详情保持不动 ---------- */
let boardSig = '';
renderWatch = function renderBoard() {
  const body = $('#watch-body');
  if (!state.spreads.length) {
    boardSig = '';
    body.innerHTML = `<div class="cempty" style="padding:60px 20px"><div class="glyph" aria-hidden="true"></div><div class="big">还没有价差</div>
      <div>选两个市场组成一个价差，或者从机会页挑一个加入自选。</div>
      <div style="display:flex;gap:8px;margin-top:8px"><button class="btn primary" data-act="add-open">+ 添加价差</button><button class="btn" data-act="page" data-v="opps">看看当前机会</button></div></div>`;
    return;
  }
  const q = norm(state.q);
  const list = state.spreads.filter((s) => !q || norm(labelOf(s) + symOf(s.a) + symOf(s.b) + legShort(s.a) + legShort(s.b)).includes(q));
  const groups = ATTN_GROUPS.map(([k, l]) => [k, l, list.filter((s) => groupOf(s) === k)]).filter((g) => g[2].length);
  const sig = [state.sel, state.unit, ...groups.map(([k, , ss]) => `${k}:${ss.map((s) => `${s.id}:${statusOf(s)}:${s.basis}:${s.rule?.entry}:${s.rule?.exit}`).join(',')}`)].join('|');
  if (sig === boardSig && body.querySelector('.drow')) {
    for (const s of list) { const el = body.querySelector(`[data-live="${s.id}"]`); if (el) el.innerHTML = dRowLive(s); }
    return;
  }
  boardSig = sig;
  body.innerHTML = `<div class="dhead">${D_COLS.map(([l, c]) => `<div class="${c}">${l}</div>`).join('')}</div>${groups.length ? groups.map(([k, l, ss]) =>
    `<div class="dgroup"><div class="dg-h ${k === 'attn' ? 'attn' : ''}">${l}<span class="n">${ss.length}</span></div>${ss.map((s) =>
      dRowHTML(s) + (s.id === state.sel ? '<section class="pane center dx" id="center" aria-label="价差详情"></section>' : '')).join('')}</div>`).join('')
    : '<div class="wempty">没有符合筛选的价差</div>'}`;
  if (current() && $('#center')) { renderCenter(); renderRule(); }
};

/* ---------- 展开的详情：复用 A 的图表区，只在有展开行时渲染 ---------- */
const baseRenderCenter = renderCenter;
renderCenter = function renderInlineDetail() {
  if (!$('#center')) return;
  baseRenderCenter();
  injectDetailClose();
};
function toggleRow(id) {
  if (state.sel === id) { closeDetail(); return; }
  select(id, () => requestAnimationFrame(() => $(`.drow[data-id="${id}"]`)?.scrollIntoView({ block: 'nearest', behavior: 'smooth' })));
}
moveSel = function moveRow(dir) {
  const ids = $$('#watch-body .drow').map((r) => r.dataset.id);
  if (!ids.length) return;
  const i = ids.indexOf(state.sel);
  toggleRow(ids[i < 0 ? 0 : clamp(i + dir, 0, ids.length - 1)]);
};
Object.assign(ACTIONS, { drow: (b) => toggleRow(b.dataset.id) });
document.addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && e.target.matches?.('.drow') && !state.layer) { e.preventDefault(); toggleRow(e.target.dataset.id); }
});

/* 启动后默认全部收起，先看整张表。 */
document.addEventListener('DOMContentLoaded', () => {
  state.sel = null; state.draft = null;
  renderAll();
});
