/* 方案 G：态势图。横轴是“距触发还差多少”（0 即触发线，越靠左越接近建仓 / 平仓），纵轴可切换名义价值或本回合收益；
   每个有规则的套利对是一个点：点越大持仓越大，实心有持仓、空心空仓，红色出错、黄色行情中断或不平衡、灰色暂停。
   右侧列出最接近触发、需处理和不在图上（只看行情）的三组。点任意一组在右侧滑出完整详情。 */
'use strict';

useOverlayDetail();
const G_Y = [['notional', '名义价值'], ['pnl', '本回合收益']];
Object.assign(state, { gy: 'notional', ghover: null });
const gShown = new Map();
let gGeom = null, gAnim = 0;

const gMatch = (s) => { const q = norm(state.q); return !q || norm(labelOf(s) + symOf(s.a) + symOf(s.b) + legShort(s.a) + legShort(s.b)).includes(q); };
function gColor(s, C) {
  if (s.err) return C.down;
  if (isStale(s) || s.imb) return C.warn;
  if (s.rule.status !== 'running') return C.text3;
  return C.text;
}
function gTargets(W, H) {
  const pts = state.spreads.filter((s) => s.rule).map((s) => {
    const f = posFacts(s);
    return { s, x: triggerDist(s), y: state.gy === 'pnl' ? f?.net ?? 0 : f?.notional ?? 0, n: f?.notional ?? 0 };
  });
  const xs = pts.map((p) => p.x), ys = pts.map((p) => p.y);
  let x0 = Math.min(-0.15, ...xs), x1 = Math.max(0.8, ...xs);
  const xp = (x1 - x0) * 0.08; x0 -= xp; x1 += xp;
  let y0, y1;
  if (state.gy === 'pnl') { const m = Math.max(20, ...ys.map(Math.abs)) * 1.25; y0 = -m; y1 = m; }
  else { y1 = Math.max(1000, ...ys) * 1.2; y0 = -y1 * 0.08; }
  const L = 84, R = 24, T = 26, B = 44;
  const X = (v) => L + ((v - x0) / (x1 - x0)) * (W - L - R), Y = (v) => T + ((y1 - v) / (y1 - y0)) * (H - T - B);
  return { pts, x0, x1, y0, y1, L, R, T, B, X, Y };
}
function drawMap() {
  const cv = $('#gmap');
  if (!cv) return;
  const W = cv.clientWidth, H = cv.clientHeight;
  if (!W || !H) return;
  const dpr = window.devicePixelRatio || 1;
  cv.width = Math.round(W * dpr); cv.height = Math.round(H * dpr);
  const g = cv.getContext('2d'), C = cssv(), G = gTargets(W, H);
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  const { X, Y, L, R, T, B } = G, zx = X(0);
  g.fillStyle = C.zIn; g.fillRect(L, T, zx - L, H - T - B);
  g.font = `11px ${C.font}`; g.lineWidth = 1;
  const xt = niceTicks(G.x0, G.x1, Math.max(3, Math.floor((W - L - R) / 110)));
  g.textAlign = 'center'; g.textBaseline = 'top';
  for (const t of xt.ticks) { const x = Math.round(X(t)) + 0.5; g.strokeStyle = C.line; g.beginPath(); g.moveTo(x, T); g.lineTo(x, H - B); g.stroke(); g.fillStyle = C.text3; g.fillText(`${fmt(t, xt.dec)}%`, x, H - B + 6); }
  const yt = niceTicks(G.y0, G.y1, Math.max(3, Math.floor((H - T - B) / 70)));
  g.textAlign = 'right'; g.textBaseline = 'middle';
  for (const t of yt.ticks) { if (state.gy !== 'pnl' && t < 0) continue; const y = Math.round(Y(t)) + 0.5; g.strokeStyle = Math.abs(t) < 1e-9 ? C.line2 : C.line; g.beginPath(); g.moveTo(L, y); g.lineTo(W - R, y); g.stroke(); g.fillStyle = C.text3; g.fillText(state.gy === 'pnl' ? fmtS(t, 0) : fmt(t, 0), L - 8, y); }
  g.strokeStyle = C.accent; g.setLineDash([5, 4]); g.beginPath(); g.moveTo(Math.round(zx) + 0.5, T); g.lineTo(Math.round(zx) + 0.5, H - B); g.stroke(); g.setLineDash([]);
  g.fillStyle = C.accent; g.textAlign = 'center'; g.textBaseline = 'bottom'; g.fillText('触发线', zx, T - 6);
  g.fillStyle = C.text3;
  g.save(); g.translate(14, (T + H - B) / 2); g.rotate(-Math.PI / 2); g.textAlign = 'center'; g.textBaseline = 'middle'; g.fillText(state.gy === 'pnl' ? '本回合收益' : '名义价值', 0, 0); g.restore();
  g.textBaseline = 'bottom';
  g.textAlign = 'left'; g.fillText('← 越接近触发', L, H - 4);
  g.textAlign = 'center'; g.fillText('距触发（按可成交价）', (L + W - R) / 2, H - 4);
  g.textAlign = 'right'; g.fillText('离触发越远 →', W - R, H - 4);

  let moving = false;
  const nodes = [];
  for (const p of G.pts) {
    const tx = X(p.x), ty = Y(p.y), cur = gShown.get(p.s.id) ?? { x: tx, y: ty };
    const nx = cur.x + (tx - cur.x) * 0.25, ny = cur.y + (ty - cur.y) * 0.25;
    if (Math.abs(nx - tx) > 0.5 || Math.abs(ny - ty) > 0.5) moving = true;
    gShown.set(p.s.id, { x: nx, y: ny });
    nodes.push({ s: p.s, x: nx, y: ny, r: p.s.pos ? 7 + Math.min(14, Math.sqrt(p.n) / 14) : 6 });
  }
  nodes.sort((a, b) => b.r - a.r);
  for (const nd of nodes) {
    const s = nd.s, col = gColor(s, C), dim = !gMatch(s);
    g.globalAlpha = dim ? 0.2 : 1;
    if (s.id === state.sel || s.id === state.ghover) { g.strokeStyle = C.accent; g.lineWidth = 3; g.beginPath(); g.arc(nd.x, nd.y, nd.r + 4, 0, Math.PI * 2); g.stroke(); }
    g.beginPath(); g.arc(nd.x, nd.y, nd.r, 0, Math.PI * 2);
    if (s.pos) { g.fillStyle = col; g.fill(); } else { g.fillStyle = C.panel; g.fill(); g.strokeStyle = col; g.lineWidth = 2; g.stroke(); }
    g.globalAlpha = 1;
  }
  /* 标签避让：依次尝试原位、上移、下移，仍重叠时只写名字。 */
  const boxes = [];
  const hit = (b) => boxes.some((o) => b.x < o.x + o.w && b.x + b.w > o.x && b.y < o.y + o.h && b.y + b.h > o.y);
  for (const nd of [...nodes].sort((p, q) => p.x - q.x)) {
    const s = nd.s, name = labelOf(s), legs = `${legShort(s.a)} ⇄ ${legShort(s.b)}`;
    g.font = `12px ${C.font}`;
    const w = Math.max(g.measureText(name).width, g.measureText(legs).width * 0.92) + 4, x = nd.x + nd.r + 6;
    let placed = null;
    for (const dy of [0, -26, 26, -52, 52]) { const b = { x, y: nd.y - 13 + dy, w, h: 28 }; if (!hit(b)) { placed = b; break; } }
    const short = !placed;
    if (short) placed = { x, y: nd.y - 7, w: g.measureText(name).width + 4, h: 14 };
    boxes.push(placed);
    g.globalAlpha = gMatch(s) ? 1 : 0.2;
    g.fillStyle = C.text; g.textAlign = 'left'; g.textBaseline = 'middle';
    g.fillText(name, x, short ? nd.y : placed.y + 7);
    if (!short) { g.fillStyle = C.text3; g.font = `11px ${C.font}`; g.fillText(legs, x, placed.y + 21); }
    g.globalAlpha = 1;
  }
  gGeom = { nodes };
  if (moving && !gAnim) gAnim = requestAnimationFrame(() => { gAnim = 0; drawMap(); });
}
function gSideRow(s, extra) {
  const [cls, txt] = stateLine(s);
  return `<button class="gr ${s.id === state.sel ? 'sel' : ''}" data-act="gpick" data-id="${s.id}" data-spread="${s.id}"><span class="dot ${statusOf(s)}"></span>
    <span class="gn"><b>${esc(labelOf(s))}</b><small>${legShort(s.a)} ⇄ ${legShort(s.b)}</small></span><span class="gv ${cls}" data-gval="${s.id}">${extra ? extra(s) : esc(txt)}</span></button>`;
}
const gNear = (s) => { const d = triggerDist(s); return d <= 0 ? '已满足' : distText(s, d); };
let gSideSig = '';
function renderSide() {
  const side = $('#gside'), list = state.spreads.filter(gMatch);
  const near = list.filter((s) => s.rule && !s.err && !isStale(s) && s.rule.status === 'running').sort((x, y) => triggerDist(x) - triggerDist(y)).slice(0, 5);
  const attn = list.filter((s) => groupOf(s) === 'attn'), off = list.filter((s) => !s.rule);
  const sig = [state.sel, near.map((s) => s.id), attn.map((s) => s.id), off.map((s) => s.id)].join('|');
  if (sig === gSideSig && side.querySelector('.gsec')) {
    for (const s of near) { const el = side.querySelector(`.gsec.near [data-gval="${s.id}"]`); if (el) el.textContent = gNear(s); }
    return;
  }
  gSideSig = sig;
  const sec = (k, t, ss, ex) => `<div class="gsec ${k}"><div class="gst">${t}<span class="n">${ss.length}</span></div>${ss.length ? ss.map((s) => gSideRow(s, ex)).join('') : '<div class="gempty">—</div>'}</div>`;
  side.innerHTML = sec('near', '最接近触发', near, gNear) + sec('attn', '需处理', attn) + sec('off', '不在图上 · 只看行情', off);
}
renderWatch = function renderSituation() {
  $('#gy').innerHTML = G_Y.map(([k, l]) => `<button class="${state.gy === k ? 'on' : ''}" data-act="gy" data-v="${k}">${l}</button>`).join('');
  const empty = !state.spreads.length;
  $('#gempty').hidden = !empty;
  $('#watch-body').hidden = empty;
  if (empty) return;
  renderSide();
  drawMap();
};
moveSel = function moveDot(dir) {
  const ids = $$('#gside .gsec.near .gr, #gside .gsec.attn .gr').map((r) => r.dataset.id);
  if (!ids.length) return;
  const i = ids.indexOf(state.sel);
  select(ids[i < 0 ? 0 : clamp(i + dir, 0, ids.length - 1)]);
};
const gPick = (id) => (state.sel === id ? closeDetail() : select(id));
Object.assign(ACTIONS, {
  gpick: (b) => gPick(b.dataset.id),
  gy: (b) => { state.gy = b.dataset.v; renderWatch(); },
});
function gHit(e) {
  const cv = $('#gmap'), r = cv.getBoundingClientRect(), x = e.clientX - r.left, y = e.clientY - r.top;
  let best = null, bd = Infinity;
  for (const nd of gGeom?.nodes ?? []) { const d = Math.hypot(nd.x - x, nd.y - y); if (d < nd.r + 8 && d < bd) { bd = d; best = nd; } }
  return { best, x, y, r };
}
document.addEventListener('DOMContentLoaded', () => {
  const cv = $('#gmap'), tip = $('#gtip');
  cv.addEventListener('pointermove', (e) => {
    const { best, x, y, r } = gHit(e);
    const id = best?.s.id ?? null;
    cv.style.cursor = id ? 'pointer' : '';
    if (id !== state.ghover) { state.ghover = id; drawMap(); }
    if (!best) { tip.style.display = 'none'; return; }
    const s = best.s, f = posFacts(s), [cls, txt] = stateLine(s);
    tip.innerHTML = `<div style="font-weight:600">${esc(labelOf(s))} <span class="mute" style="font-weight:400">${legShort(s.a)} ⇄ ${legShort(s.b)}</span></div>
      <div class="${cls}" style="margin:3px 0">${esc(txt)}</div>
      <div class="r"><span class="mute">中位价差</span><span class="num">${fmtVal(s, s.live)}</span></div>
      <div class="r"><span class="mute">名义价值</span><span class="num">${f ? fmt(f.notional, 0) : '—'}</span></div>
      <div class="r"><span class="mute">本回合</span><span class="num ${f ? sign(f.net) : ''}">${f ? fmtS(f.net, 2) : '—'}</span></div>
      <div class="mute" style="margin-top:4px">点击打开详情</div>`;
    tip.style.display = 'block';
    tip.style.left = `${clamp(x + 16, 4, r.width - tip.offsetWidth - 4)}px`;
    tip.style.top = `${clamp(y + 12, 4, r.height - tip.offsetHeight - 4)}px`;
  });
  cv.addEventListener('pointerleave', () => { tip.style.display = 'none'; if (state.ghover) { state.ghover = null; drawMap(); } });
  cv.addEventListener('click', (e) => { const { best } = gHit(e); if (best) gPick(best.s.id); });
  new ResizeObserver(drawMap).observe($('#gwrap'));
});
