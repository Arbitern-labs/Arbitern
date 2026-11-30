/* 方案 F：生命周期看板。按套利所处阶段分列：需处理 → 等待入场 → 持仓中 → 平仓中 → 暂停 / 只看行情；
   卡片随状态在列间移动，换列时短暂高亮；列头给出该阶段的汇总。点卡片在右侧滑出完整详情。 */
'use strict';

useOverlayDetail();
const F_COLS = [
  ['attn', '需处理', (s) => !!(s.err || s.imb || isStale(s))],
  ['wait', '等待入场', (s) => s.rule?.status === 'running' && !s.pos && !s.closing],
  ['hold', '持仓中', (s) => !!s.pos && !s.closing],
  ['closing', '平仓中', (s) => !!s.closing],
  ['idle', '暂停 / 只看行情', () => true],
];
const fColOf = (s) => F_COLS.find(([, , f]) => f(s))[0];
const F_SORT = { wait: (s) => triggerDist(s) ?? Infinity, hold: (s) => triggerDist(s) ?? Infinity };
const fPrevCol = new Map();

function fColSummary(k, ss) {
  if (k === 'attn') return ss.length ? '需要人工核对' : '没有问题';
  if (k === 'wait') { const c = ss[0]; return c ? `最近：${esc(labelOf(c))} 还差 ${distText(c, triggerDist(c))}` : '—'; }
  if (k === 'hold') {
    const fs = ss.map(posFacts).filter(Boolean), n = fs.reduce((t, f) => t + f.notional, 0), net = fs.reduce((t, f) => t + f.net, 0);
    return ss.length ? `名义 <span class="num">${fmt(n, 0)}</span> · 本回合 <span class="num ${sign(net)}">${fmtS(net, 2)}</span>` : '—';
  }
  if (k === 'closing') return ss.length ? '等待账户确认' : '—';
  return `${ss.filter((s) => s.rule).length} 暂停 · ${ss.filter((s) => !s.rule).length} 只看行情`;
}
function fCardLive(s) {
  const r = s.rule, f = posFacts(s), [cls, txt] = stateLine(s);
  const hit = r && openOf(s) > r.entry ? 'acc' : r && s.pos && closeOf(s) < r.exit ? 'exi' : '';
  const msgs = [];
  if (s.err) msgs.push(['err', `${s.err.venue} code ${s.err.code}，已自动暂停`]);
  if (s.imb && s.pos) msgs.push(['warn', `两腿不平衡 A ${fmt(s.pos.a.qty, 2)} · B ${fmt(s.pos.b.qty, 2)}`]);
  const missing = [s.a, s.b].filter((m) => !wallet(m));
  if (!s.rule && missing.length) msgs.push(['warn', `缺少钱包：${missing.map(legShort).join('、')}`]);
  return `<div class="k2"><span class="kmid num ${hit} ${isStale(s) ? 'mute' : ''}" data-tip="${esc(midTip(s))}">${fmtVal(s, s.live)}</span><canvas class="cspark" data-spark="${s.id}" aria-hidden="true"></canvas></div>
    ${r ? gaugeHTML(s) : ''}
    ${!r || isStale(s) || s.closing ? `<div class="k3 ${cls}">${esc(txt)}</div>` : ''}
    ${s.pos ? `<div class="k4"><span>${fmt(s.pos.a.qty, qtyDec(s.pos.a.qty))} ${esc(s.a.base)}</span><span>名义 <b class="num">${fmt(f.notional, 0)}</b></span><span>本回合 <b class="num ${sign(f.net)}">${fmtS(f.net, 2)}</b></span></div>` : ''}
    ${msgs.map(([k, t]) => `<div class="k5 ${k}">${esc(t)}</div>`).join('')}`;
}
function fCardHTML(s, moved) {
  return `<article class="kcard ${s.id === state.sel ? 'sel' : ''} ${s.rule ? '' : 'watch'} ${moved ? 'moved' : ''}" data-act="kcard" data-id="${s.id}" data-spread="${s.id}" tabindex="0">
    <div class="k1">${s.rule ? miniToggle(s) : '<span class="cst">只看</span>'}<span class="kname"><b>${esc(labelOf(s))}</b><small>${legShort(s.a)} ⇄ ${legShort(s.b)}</small></span>${s.basis === 'ratio' ? '<span class="tagm">比值</span>' : ''}<button class="wmore" data-act="ctx" data-id="${s.id}" aria-label="更多操作">⋯</button></div>
    <div data-live="${s.id}">${fCardLive(s)}</div></article>`;
}

/* ---------- 看板：列成员变化时重建（换列的卡片高亮一次），平时原位刷新 ---------- */
let boardSig = '';
renderWatch = function renderKanban() {
  const body = $('#watch-body');
  if (!state.spreads.length) {
    boardSig = '';
    body.innerHTML = `<div class="cempty" style="grid-column:1/-1;padding:60px 20px"><div class="glyph" aria-hidden="true"></div><div class="big">还没有价差</div><div>选两个市场组成一个价差，或者从机会页挑一个加入自选。</div>
      <div style="display:flex;gap:8px;margin-top:8px"><button class="btn primary" data-act="add-open">+ 添加价差</button><button class="btn" data-act="page" data-v="opps">看看当前机会</button></div></div>`;
    return;
  }
  const q = norm(state.q);
  const list = state.spreads.filter((s) => !q || norm(labelOf(s) + symOf(s.a) + symOf(s.b) + legShort(s.a) + legShort(s.b)).includes(q));
  const cols = F_COLS.map(([k, l]) => {
    const ss = list.filter((s) => fColOf(s) === k);
    if (F_SORT[k]) ss.sort((x, y) => F_SORT[k](x) - F_SORT[k](y));
    return [k, l, ss];
  });
  const sig = [state.sel, ...cols.map(([k, , ss]) => `${k}:${ss.map((s) => s.id + statusOf(s)).join(',')}`)].join('|');
  for (const [k, , ss] of cols) { const el = body.querySelector(`[data-colsum="${k}"]`); if (el) el.innerHTML = fColSummary(k, ss); }
  if (sig === boardSig && body.querySelector('.kcol')) {
    for (const s of list) { const el = body.querySelector(`[data-live="${s.id}"]`); if (el) el.innerHTML = fCardLive(s); }
    drawSparks();
    return;
  }
  boardSig = sig;
  body.innerHTML = cols.map(([k, l, ss]) => `<section class="kcol c-${k}" aria-label="${l}">
      <header class="kh"><div class="kt">${l}<span class="n">${ss.length}</span></div><div class="ks" data-colsum="${k}">${fColSummary(k, ss)}</div></header>
      <div class="kbody">${ss.length ? ss.map((s) => { const moved = fPrevCol.has(s.id) && fPrevCol.get(s.id) !== k; fPrevCol.set(s.id, k); return fCardHTML(s, moved); }).join('') : '<div class="kempty">—</div>'}</div></section>`).join('');
  drawSparks();
};
moveSel = function moveCard(dir) {
  const ids = $$('#watch-body .kcard').map((c) => c.dataset.id);
  if (!ids.length) return;
  const i = ids.indexOf(state.sel);
  select(ids[i < 0 ? 0 : clamp(i + dir, 0, ids.length - 1)]);
};
Object.assign(ACTIONS, { kcard: (b) => (state.sel === b.dataset.id ? closeDetail() : select(b.dataset.id)) });
document.addEventListener('DOMContentLoaded', () => new ResizeObserver(drawSparks).observe($('#watch-body')));
