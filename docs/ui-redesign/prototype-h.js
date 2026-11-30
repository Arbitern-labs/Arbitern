/* 方案 H：卡片墙 2。在方案 B 的基础上做减法：卡片只保留三层（名字与中位价差 + 一句话状态、带入场 / 出场区与建平标记的走势、
   持仓 / 本回合 / 强平一行），一面平铺、不分类；卡片位置固定，只在用户点排序时重排一次。
   点卡片时详情作为一层浮在卡片墙上方的固定位置展开，下面的卡片不移动；不常驻终端。 */
'use strict';

useOverlayDetail();
const H_SORT = [['default', '默认'], ['trigger', '距触发'], ['pnl', '本回合']];
const H_SIZE = [['std', '标准'], ['lg', '大']];
Object.assign(state, { hsort: 'default', hsize: 'std', horder: [] });
const H_SORT_KEY = {
  trigger: (s) => { const d = triggerDist(s); return d == null ? Infinity : d; },
  pnl: (s) => -(posFacts(s)?.net ?? -Infinity),
};

function hTone(s) { return s.err ? 'tone-err' : isStale(s) || s.imb ? 'tone-warn' : ''; }
function hLive(s) {
  const r = s.rule, f = posFacts(s), [cls, txt] = stateLine(s);
  const hit = r && openOf(s) > r.entry ? 'acc' : r && s.pos && closeOf(s) < r.exit ? 'exi' : '';
  const foot = !r && !s.pos
    ? `<div class="hf one"><span class="mute">只看行情，还没有规则</span>${[s.a, s.b].every(wallet) ? `<button class="btn ghost sm" data-act="h-newrule" data-id="${s.id}">设置规则 →</button>` : '<span class="warn">缺少钱包</span>'}</div>`
    : `<div class="hf"><div><span class="k">持仓</span><span class="v ${s.imb ? 'warn' : ''}">${s.pos ? `${fmt(s.pos.a.qty, qtyDec(s.pos.a.qty))} ${esc(s.a.base)}` : '<span class="mute">空仓</span>'}</span></div>
        <div><span class="k">本回合</span><span class="v ${f ? sign(f.net) : ''}">${f ? fmtS(f.net, 2) : '<span class="mute">—</span>'}</span></div>
        <div><span class="k">强平</span><span class="v ${f?.liq != null && f.liq < 20 ? 'warn' : ''}">${f?.liq != null ? `${fmt(f.liq, 1)}%` : '<span class="mute">—</span>'}</span></div></div>`;
  return `<div class="hm"><span class="hmid num ${hit} ${isStale(s) ? 'mute' : ''}" data-tip="${esc(midTip(s))}">${fmtVal(s, s.live)}</span>
      <span class="hth num">${r ? `入 ${fmtVal(s, r.entry)}<br>出 ${fmtVal(s, r.exit)}` : ''}</span></div>
    <div class="hs ${cls}">${esc(txt)}</div>
    <canvas class="hspark" data-spark="${s.id}" data-rich="1" aria-hidden="true"></canvas>
    ${foot}`;
}
function hCardHTML(s) {
  return `<article class="hcard ${hTone(s)} ${s.rule ? '' : 'watch'} ${s.id === state.sel ? 'sel' : ''}" data-act="hcard" data-id="${s.id}" data-spread="${s.id}" tabindex="0" aria-label="${esc(labelOf(s))} ${legShort(s.a)} 对 ${legShort(s.b)}">
    <header class="hh"><span class="dot ${statusOf(s)}"></span><b class="hn">${esc(labelOf(s))}</b><span class="hl">${legShort(s.a)} ⇄ ${legShort(s.b)}</span>${s.basis === 'ratio' ? '<span class="tagm">比值</span>' : ''}
      <span class="hsp"></span>${s.rule ? miniToggle(s) : ''}<button class="wmore" data-act="ctx" data-id="${s.id}" aria-label="更多操作">⋯</button></header>
    <div class="hlive" data-live="${s.id}">${hLive(s)}</div></article>`;
}
/** 卡片位置固定：只在用户点排序时按当时的数值重排一次，之后不随行情变化移动；新加入的卡片排在最后。 */
function hOrdered(list, resort) {
  if (state.hsort === 'default') return list;
  if (resort || !state.horder.length) {
    const k = H_SORT_KEY[state.hsort];
    list.sort((x, y) => k(x) - k(y));
    state.horder = list.map((s) => s.id);
    return list;
  }
  const idx = new Map(state.horder.map((id, i) => [id, i]));
  return list.sort((x, y) => (idx.get(x.id) ?? 1e9) - (idx.get(y.id) ?? 1e9));
}

let hSig = '';
renderWatch = function renderCardWall(resort) {
  const seg = (id, items, cur, act) => { $(id).innerHTML = items.map(([k, l]) => `<button class="${cur === k ? 'on' : ''}" data-act="${act}" data-v="${k}">${l}</button>`).join(''); };
  seg('#hsort', H_SORT, state.hsort, 'hsort'); seg('#hsize', H_SIZE, state.hsize, 'hsize');
  const body = $('#watch-body');
  body.classList.toggle('lg', state.hsize === 'lg');
  if (!state.spreads.length) {
    hSig = '';
    body.innerHTML = `<div class="cempty" style="padding:60px 20px"><div class="glyph" aria-hidden="true"></div><div class="big">还没有价差</div><div>选两个市场组成一个价差，或者从机会页挑一个加入自选。</div>
      <div style="display:flex;gap:8px;margin-top:8px"><button class="btn primary" data-act="add-open">+ 添加价差</button><button class="btn" data-act="page" data-v="opps">看看当前机会</button></div></div>`;
    return;
  }
  const q = norm(state.q);
  const list = hOrdered(state.spreads.filter((s) => !q || norm(labelOf(s) + symOf(s.a) + symOf(s.b) + legShort(s.a) + legShort(s.b)).includes(q)), resort === true);
  const sig = [state.sel, state.hsize, ...list.map((s) => `${s.id}:${statusOf(s)}:${hTone(s)}:${!!s.rule}`)].join('|');
  if (sig === hSig && body.querySelector('.hcard')) {
    for (const s of list) { const el = body.querySelector(`[data-live="${s.id}"]`); if (el) el.innerHTML = hLive(s); }
    drawSparks();
    return;
  }
  hSig = sig;
  body.innerHTML = list.length ? `<div class="hgrid">${list.map(hCardHTML).join('')}</div>` : '<div class="wempty">没有符合筛选的价差</div>';
  drawSparks();
};

/* ---------- 详情浮层：固定在卡片墙上方展开，复用方案 A 的图表区；下面的卡片不移动 ---------- */
function hToggle(id) {
  if (state.sel === id) closeDetail();
  else select(id);
}
moveSel = function moveHCard(dir) {
  const ids = $$('#watch-body .hcard').map((c) => c.dataset.id);
  if (!ids.length) return;
  const i = ids.indexOf(state.sel);
  hToggle(ids[i < 0 ? 0 : clamp(i + dir, 0, ids.length - 1)]);
};
Object.assign(ACTIONS, {
  hcard: (b) => hToggle(b.dataset.id),
  'h-newrule': (b) => select(b.dataset.id, startNewRule),
  hsort: (b) => { state.hsort = b.dataset.v; renderWatch(true); },
  hsize: (b) => { state.hsize = b.dataset.v; renderWatch(true); },
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && e.target.matches?.('.hcard') && !state.layer) { e.preventDefault(); hToggle(e.target.dataset.id); }
});
document.addEventListener('DOMContentLoaded', () => new ResizeObserver(drawSparks).observe($('#watch-body')));
