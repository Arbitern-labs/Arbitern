/* 方案 E：泳道时间轴。每个套利对一条泳道，全部泳道共用一根时间轴：中位价差走势、入场 / 出场区、建 / 平标记与执行错误，
   不点开就能看到每一组在做什么；鼠标在任一泳道上移动时，所有泳道同步显示同一时刻的数值。点泳道在右侧滑出完整详情。 */
'use strict';

useOverlayDetail();
const E_RANGES = [['6h', '6 小时', '5m', 72], ['24h', '24 小时', '15m', 96], ['6d', '6 天', '1h', 144]];
Object.assign(state, { erange: '24h', eonlyPos: false, ehover: null });
const eRange = () => E_RANGES.find((r) => r[0] === state.erange);
const ePts = (s) => { const [, , tf, n] = eRange(); return series(s, tf).slice(-n); };

function eLaneMeta(s) {
  const f = posFacts(s), [cls, txt] = stateLine(s);
  const pos = s.pos ? `${fmt(s.pos.a.qty, qtyDec(s.pos.a.qty))} ${esc(s.a.base)} · 本回合 <span class="${sign(f.net)}">${fmtS(f.net, 2)}</span>` : s.rule ? `空仓 · 上限 ${fmt(s.rule.max, 0)}` : '只看行情';
  return `<div class="l2 ${cls}">${esc(txt)}</div><div class="l3">${pos}</div>`;
}
function eVal(s) {
  const pts = ePts(s), i = state.ehover == null ? pts.length - 1 : Math.min(state.ehover, pts.length - 1);
  return fmtVal(s, pts[i].x);
}
function drawLane(cv, s) {
  const w = cv.clientWidth, h = cv.clientHeight;
  if (!w || !h) return;
  const dpr = window.devicePixelRatio || 1;
  cv.width = Math.round(w * dpr); cv.height = Math.round(h * dpr);
  const g = cv.getContext('2d'), C = cssv(), pts = ePts(s), n = pts.length, r = s.rule;
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  let lo = Math.min(...pts.map((p) => p.x)), hi = Math.max(...pts.map((p) => p.x));
  if (r) { lo = Math.min(lo, r.exit); hi = Math.max(hi, r.entry); }
  const pad = (hi - lo) * 0.14 || 0.05;
  lo -= pad; hi += pad;
  const X = (i) => (i / (n - 1)) * (w - 1), Y = (v) => 4 + ((hi - v) / (hi - lo)) * (h - 8);
  if (r) {
    g.fillStyle = C.zIn; g.fillRect(0, 0, w, Y(r.entry));
    g.fillStyle = C.zOut; g.fillRect(0, Y(r.exit), w, h - Y(r.exit));
    g.setLineDash([3, 3]); g.lineWidth = 1;
    for (const [v, c] of [[r.entry, C.accent], [r.exit, C.exit]]) { const y = Math.round(Y(v)) + 0.5; g.strokeStyle = c; g.globalAlpha = 0.7; g.beginPath(); g.moveTo(0, y); g.lineTo(w, y); g.stroke(); }
    g.globalAlpha = 1; g.setLineDash([]);
  }
  const dim = isStale(s) || !r || r.status !== 'running';
  g.strokeStyle = dim ? C.text3 : C.text; g.lineWidth = 1.4; g.lineJoin = 'round'; g.beginPath();
  pts.forEach((p, i) => (i ? g.lineTo(X(i), Y(p.x)) : g.moveTo(X(i), Y(p.x))));
  g.stroke();
  if (r) {
    for (const f of fillsOf(s, pts, r)) {
      const x = X(f.i), y = Y(pts[f.i].x), up = f.type === 'in';
      g.fillStyle = up ? C.accent : C.exit; g.beginPath();
      if (up) { g.moveTo(x, y + 3); g.lineTo(x - 5, y + 11); g.lineTo(x + 5, y + 11); } else { g.moveTo(x, y - 3); g.lineTo(x - 5, y - 11); g.lineTo(x + 5, y - 11); }
      g.closePath(); g.fill();
    }
  }
  if (s.err || isStale(s)) { g.fillStyle = s.err ? C.down : C.warn; g.fillRect(w - 3, 0, 3, h); }
  if (state.ehover != null) {
    const i = Math.min(state.ehover, n - 1), x = Math.round(X(i)) + 0.5;
    g.strokeStyle = C.text3; g.setLineDash([2, 3]); g.beginPath(); g.moveTo(x, 0); g.lineTo(x, h); g.stroke(); g.setLineDash([]);
    g.fillStyle = C.text; g.beginPath(); g.arc(x, Y(pts[i].x), 3, 0, Math.PI * 2); g.fill();
  }
}
function drawAxis() {
  const cv = $('#eaxis-cv');
  if (!cv) return;
  const w = cv.clientWidth, h = cv.clientHeight, dpr = window.devicePixelRatio || 1;
  if (!w) return;
  cv.width = Math.round(w * dpr); cv.height = Math.round(h * dpr);
  const g = cv.getContext('2d'), C = cssv(), [, , tf, n] = eRange(), step = TFS.find((t) => t[0] === tf)[1];
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  const end = Math.floor(Date.now() / 1000 / step) * step * 1000, T = (i) => end - (n - 1 - i) * step * 1000;
  g.font = `11px ${C.font}`; g.fillStyle = C.text3; g.textBaseline = 'middle'; g.textAlign = 'center';
  const every = Math.ceil(n / Math.max(2, Math.floor(w / 110)));
  for (let i = n - 1; i >= 0; i -= every) { const x = (i / (n - 1)) * (w - 1); if (x < 30) break; g.fillText(step >= 3600 ? `${md(T(i))} ${hm(T(i))}` : hm(T(i)), x, h / 2); }
  if (state.ehover != null) {
    const i = Math.min(state.ehover, n - 1), x = (i / (n - 1)) * (w - 1), text = `${md(T(i))} ${hm(T(i))} UTC`;
    const tw = g.measureText(text).width + 12, bx = clamp(x - tw / 2, 0, w - tw);
    g.fillStyle = C.raise; g.fillRect(bx, 2, tw, h - 4); g.strokeStyle = C.line2; g.strokeRect(bx + 0.5, 2.5, tw - 1, h - 5);
    g.fillStyle = C.text; g.fillText(text, bx + tw / 2, h / 2);
  }
}
function drawLanes() {
  for (const cv of $$('#watch-body canvas[data-lane]')) { const s = spreadById(cv.dataset.lane); if (s) drawLane(cv, s); }
  for (const el of $$('#watch-body [data-lval]')) { const s = spreadById(el.dataset.lval); if (s) el.textContent = eVal(s); }
  drawAxis();
}

/* ---------- 泳道列表：分组或筛选变化时重建，平时只刷新文字与重画画布 ---------- */
let laneSig = '';
renderWatch = function renderLanes() {
  $('#erange').innerHTML = E_RANGES.map(([k, l]) => `<button class="${state.erange === k ? 'on' : ''}" data-act="erange" data-v="${k}">${l}</button>`).join('');
  const body = $('#watch-body');
  if (!state.spreads.length) {
    laneSig = '';
    body.innerHTML = `<div class="cempty" style="padding:60px 20px"><div class="glyph" aria-hidden="true"></div><div class="big">还没有价差</div><div>选两个市场组成一个价差，或者从机会页挑一个加入自选。</div>
      <div style="display:flex;gap:8px;margin-top:8px"><button class="btn primary" data-act="add-open">+ 添加价差</button><button class="btn" data-act="page" data-v="opps">看看当前机会</button></div></div>`;
    return;
  }
  const q = norm(state.q);
  const list = state.spreads.filter((s) => (!q || norm(labelOf(s) + symOf(s.a) + symOf(s.b) + legShort(s.a) + legShort(s.b)).includes(q)) && (!state.eonlyPos || s.pos));
  const groups = ATTN_GROUPS.map(([k, l]) => [k, l, list.filter((s) => groupOf(s) === k)]).filter((g) => g[2].length);
  const sig = [state.sel, state.erange, ...groups.map(([k, , ss]) => `${k}:${ss.map((s) => s.id + statusOf(s)).join(',')}`)].join('|');
  if (sig === laneSig && body.querySelector('.lane')) {
    for (const s of list) { const el = body.querySelector(`[data-lmeta="${s.id}"]`); if (el) el.innerHTML = eLaneMeta(s); }
    drawLanes();
    return;
  }
  laneSig = sig;
  body.innerHTML = groups.length ? groups.map(([k, l, ss]) => `<div class="egh ${k === 'attn' ? 'attn' : ''}">${l}<span class="n">${ss.length}</span></div>${ss.map((s) =>
    `<div class="lane ${s.id === state.sel ? 'sel' : ''} ${s.err ? 'err' : ''}" data-act="lane" data-id="${s.id}" data-spread="${s.id}" tabindex="0">
      <div class="lmeta"><div class="l1"><span class="dot ${statusOf(s)}"></span><b>${esc(labelOf(s))}</b><small>${legShort(s.a)} ⇄ ${legShort(s.b)}</small>${s.basis === 'ratio' ? '<span class="tagm">比值</span>' : ''}</div><div data-lmeta="${s.id}">${eLaneMeta(s)}</div></div>
      <canvas class="lcv" data-lane="${s.id}" aria-label="${esc(labelOf(s))} 价差泳道"></canvas>
      <div class="lval num" data-lval="${s.id}"></div></div>`).join('')}`).join('')
    : '<div class="wempty">没有符合条件的价差</div>';
  drawLanes();
};
moveSel = function moveLane(dir) {
  const ids = $$('#watch-body .lane').map((r) => r.dataset.id);
  if (!ids.length) return;
  const i = ids.indexOf(state.sel);
  select(ids[i < 0 ? 0 : clamp(i + dir, 0, ids.length - 1)]);
};
Object.assign(ACTIONS, {
  lane: (b) => (state.sel === b.dataset.id ? closeDetail() : select(b.dataset.id)),
  erange: (b) => { state.erange = b.dataset.v; state.ehover = null; renderWatch(); },
  'e-onlypos': () => { state.eonlyPos = !state.eonlyPos; renderWatch(); },
});
/* 同步十字线：在任一泳道上移动，所有泳道与时间轴一起指向同一时刻。 */
document.addEventListener('pointermove', (e) => {
  const cv = e.target.closest?.('canvas[data-lane]');
  if (!cv) { if (state.ehover != null && !e.target.closest?.('#watch-body')) { state.ehover = null; drawLanes(); } return; }
  const r = cv.getBoundingClientRect(), n = eRange()[3];
  const i = clamp(Math.round(((e.clientX - r.left) / r.width) * (n - 1)), 0, n - 1);
  if (i !== state.ehover) { state.ehover = i; drawLanes(); }
});
document.addEventListener('DOMContentLoaded', () => {
  $('#watch-body').addEventListener('pointerleave', () => { state.ehover = null; drawLanes(); });
  new ResizeObserver(drawLanes).observe($('#watch-body'));
});
