/* 方案 C：驾驶舱。一次只专注一个套利对：左侧按状态分组的窄列表，右侧自上而下是
   大号中位价差与一句话状态 → 大图 → 用一句话写出的规则（数字可直接改）→ 仓位 / 本回合 / 风险三块小结 → 两腿行情。
   持仓、订单、成交等记录移到顶部「记录」页。数据、规则校验与保存、机会页、添加流程全部复用方案 A 的脚本。 */
'use strict';

/* ---------- 左侧窄列表：分组结构变化时重建，平时只刷新数值 ---------- */
let railSig = '';
renderWatch = function renderRail() {
  const body = $('#watch-body');
  if (!state.spreads.length) { railSig = ''; body.innerHTML = '<div class="wempty">还没有价差</div>'; return; }
  const q = norm(state.q);
  const list = state.spreads.filter((s) => !q || norm(labelOf(s) + symOf(s.a) + symOf(s.b) + legShort(s.a) + legShort(s.b)).includes(q));
  const groups = ATTN_GROUPS.map(([k, l]) => [k, l, list.filter((s) => groupOf(s) === k)]).filter((g) => g[2].length);
  const sig = [state.sel, ...groups.map(([k, , ss]) => `${k}:${ss.map((s) => s.id + statusOf(s)).join(',')}`)].join('|');
  if (sig === railSig && body.querySelector('.ri')) {
    for (const s of list) {
      const v = body.querySelector(`.ri[data-id="${s.id}"] .rv`);
      if (v) { v.textContent = fmtVal(s, s.live); v.classList.toggle('mute', isStale(s)); }
    }
    return;
  }
  railSig = sig;
  body.innerHTML = groups.length ? groups.map(([k, l, ss]) => `<div class="rg ${k === 'attn' ? 'attn' : ''}"><span>${l}</span><span class="num">${ss.length}</span></div>${ss.map((s) =>
    `<button class="ri ${s.id === state.sel ? 'sel' : ''}" data-act="rail" data-id="${s.id}" data-spread="${s.id}" role="option" aria-selected="${s.id === state.sel}">
      <span class="dot ${statusOf(s)}"></span><span style="min-width:0"><b>${esc(labelOf(s))}</b><small>${legShort(s.a)} ⇄ ${legShort(s.b)}</small></span>
      <span class="rv ${isStale(s) ? 'mute' : ''}">${fmtVal(s, s.live)}</span></button>`).join('')}`).join('')
    : '<div class="wempty">没有符合筛选的价差</div>';
};
moveSel = function moveRail(dir) {
  const ids = $$('#watch-body .ri').map((r) => r.dataset.id);
  if (!ids.length) return;
  const i = ids.indexOf(state.sel);
  select(ids[i < 0 ? 0 : clamp(i + dir, 0, ids.length - 1)]);
};

/* ---------- 右侧驾驶舱 ---------- */
const baseRenderCenter = renderCenter;
renderCenter = function renderCockpit() {
  const el = $('#center'), s = current();
  if (!s) { baseRenderCenter(); return; }
  el.innerHTML = `<div class="cscroll"><div class="cwrap">
    <section class="hero">
      <div style="min-width:0"><div class="h-name">${esc(labelOf(s))}${s.basis === 'ratio' ? '<span class="tagm">比值</span>' : ''}</div>
        <div class="h-legs">${legLong(s.a)} <span class="num mute">${esc(s.a.symbol)}</span>　⇄　${legLong(s.b)} <span class="num mute">${esc(s.b.symbol)}</span>
          <button class="btn ghost icon sm" data-act="copy" data-tip="复制品种代码" aria-label="复制品种代码">⧉</button></div>
        <div class="h-badges">${badges(s)}</div></div>
      <div class="h-num"><div class="k">中位价差</div><div class="v" id="h-mid"></div><div class="h-state" id="h-state"></div></div>
      <div class="h-act">${s.rule ? toggleHTML(s) : ''}${s.pos && !s.closing ? '<button class="btn danger" data-act="close-all" data-tip="两腿按已确认仓位分别只减仓">平仓</button>' : ''}</div>
    </section>
    <div id="alerts"></div>
    <section class="block c-chart"><div class="block-h"><span class="pt">价差走势</span>
        <span class="lg" id="lg-wrap"><i style="background:var(--text)"></i>中位 <b class="num" id="lg-mid"></b></span>
        <span class="lg"><i style="background:var(--accent)"></i>入场线</span><span class="lg"><i style="background:var(--exit)"></i>出场线</span>
        <div class="right"><span class="mute" style="font-size:11px">阈值线可直接拖动</span>
          <div class="seg" role="group" aria-label="周期">${TFS.map(([k]) => `<button class="${state.tf === k ? 'on' : ''}" data-act="tf" data-v="${k}">${k}</button>`).join('')}</div></div></div>
      <div class="chart-wrap" id="chart-wrap"><canvas id="chart" role="img" aria-label="价差走势图：中位价差、入场线、出场线与成交标记"></canvas><div class="xtip" id="xtip"></div></div></section>
    <section class="block" id="rulebar" aria-label="规则"></section>
    <section class="tiles" id="c-tiles"></section>
    <section class="block"><div class="block-h"><span class="pt">两腿行情</span></div><div id="legs"></div></section>
  </div></div>
  <aside class="rdrawer" id="rdrawer" hidden aria-label="更多设置"></aside>`;
  bindChart();
  updateCenterLive();
  drawChart();
};
function tilesHTML(s) {
  const f = posFacts(s), P = s.pos, q = quoteLabel(s);
  const leg = (k) => `${k.toUpperCase()} ${fmt(P[k].qty, qtyDec(P[k].qty))} ${esc(s[k].base)}`;
  return `<div class="tile"><div class="tk">仓位 · 名义价值</div>
      <div class="tv">${P ? `${fmt(f.notional, 0)} <span class="mute" style="font-size:12px">${q}</span>` : '<span class="mute">空仓</span>'}</div>
      <div class="ts">${P ? `<span class="num">${leg('a')} · ${leg('b')}</span>　${s.imb ? '<span class="warn">不平衡</span>' : '<span class="up">平衡</span>'}` : s.rule ? `规模上限 <span class="num">${fmt(s.rule.max, 0)} ${q}</span>` : '没有规则'}</div></div>
    <div class="tile"><div class="tk">本回合净收益</div>
      <div class="tv ${f ? sign(f.net) : ''}">${f ? fmtS(f.net, 2) : '<span class="mute">—</span>'}</div>
      <div class="ts">${P ? `成交价差 <span class="num">${fmtVal(s, P.fillIn)}</span> · 浮盈 <span class="num">${fmtS(f.upnl, 2)}</span> · 资金费 <span class="num">${fmtS(P.funding, 2)}</span> · 手续费 <span class="num">${fmtS(P.fee, 2)}</span>` : '没有进行中的回合'}</div></div>
    <div class="tile"><div class="tk">风险 · 最近强平距离</div>
      <div class="tv ${f?.liq != null && f.liq < 20 ? 'warn' : ''}">${f?.liq != null ? `${fmt(f.liq, 1)}%` : '<span class="mute">—</span>'}</div>
      <div class="ts">资金费差 <span class="num">${carryHTML2(s)}</span></div></div>`;
}
const baseUpdateCenterLive = updateCenterLive;
updateCenterLive = function updateCockpit() {
  baseUpdateCenterLive();
  const s = current(), m = $('#h-mid');
  if (!s || !m) return;
  m.textContent = fmtVal(s, s.live);
  m.dataset.tip = midTip(s);
  m.classList.toggle('mute', isStale(s));
  const [cls, txt] = stateLine(s), st = $('#h-state');
  st.className = `h-state ${cls}`;
  st.textContent = txt;
  $('#c-tiles').innerHTML = tilesHTML(s);
};

/* ---------- 规则写成一句话；数字是可直接编辑的输入框，与方案 A 共用草稿、校验与保存 ---------- */
renderRule = function renderRuleSentence() {
  const s = current(), bar = $('#rulebar');
  if (!s || !bar) return;
  $('#alerts').innerHTML = alertsHTML(s);
  const d = state.draft, drawer = $('#rdrawer');
  if (!d) {
    const missing = [s.a, s.b].filter((m) => !wallet(m));
    bar.innerHTML = `<div class="block-h"><span class="pt">规则</span></div><div class="rs">这个价差现在只看行情，还没有规则。${missing.length ? '' : '　<button class="btn primary sm" data-act="new-rule">设置规则</button>'}</div>`;
    state.drawer = false; drawer.hidden = true; drawer.innerHTML = '';
    return;
  }
  const q = `<span class="u">${quoteLabel(s)}</span>`, ub = unitBtnHTML(d);
  const tok = (f, v, unit = '') => `<span class="tok inp" id="box-${f}"><input id="f-${f}" data-f="${f}" inputmode="decimal" autocomplete="off" spellcheck="false" value="${esc(v ?? '')}" size="${Math.max(3, String(v ?? '').length + 1)}" aria-label="${f}">${unit}</span>`;
  const sentence = d.basis === 'ratio'
    ? `按两腿中间价的比值开平：基准值 R ${tok('R', d.R)}；<em class="em-in">偏离</em>高于 ${tok('entry', dispVal(d, d.entry), ub)} 时建仓，低于 ${tok('exit', dispVal(d, d.exit), ub)} 时平仓；较大一腿名义价值不超过 ${tok('max', d.max, q)}，每笔 ${tok('omin', d.omin)} – ${tok('omax', d.omax, q)}。`
    : `当<em class="em-in">入场价差</em>（A 卖一 / B 买一）高于 ${tok('entry', dispVal(d, d.entry), ub)} 时建仓，<em class="em-out">出场价差</em>（A 买一 / B 卖一）低于 ${tok('exit', dispVal(d, d.exit), ub)} 时平仓；两腿名义价值合计不超过 ${tok('max', d.max, q)}，每笔 ${tok('omin', d.omin)} – ${tok('omax', d.omax, q)}。`;
  const speed = SPEEDS.find((x) => x[0] === d.speed)?.[1] ?? '标准';
  const lev = (v) => (v == null ? '—' : `${v}x`);
  bar.innerHTML = `<div class="block-h"><span class="pt">规则</span>${s.rule ? '' : '<span class="pill info" style="margin:0">新规则</span>'}
      <div class="right"><span class="mute" style="font-size:11px">开平依据</span>${basisSegHTML(s, d)}</div></div>
    <div class="rs">${sentence}</div>
    <div class="rs-more"><span>止损 <b>${d.stop == null ? '未设置' : fmtVal(s, d.stop, d.basis)}</b></span><span>杠杆 <b>A ${lev(d.levA)} · B ${lev(d.levB)}</b></span>
      <span>执行 <b>${speed}</b></span><span>滑点 <b>${d.slip} tick</b></span><span><b>${d.single ? '单回合' : '连续运行'}</b></span>
      <button class="btn ghost sm" data-act="more">更多设置<span class="rb-n" id="r-more-n"></span></button><span class="grow"></span>
      <div class="rs-foot"><span class="rstate" id="r-state"></span><button class="btn ghost sm" data-act="revert" id="r-revert">${state.draftNew ? '取消' : '撤销'}</button>
        <button class="btn primary sm" data-act="save" id="r-save">${state.draftNew ? '创建规则' : '保存'}</button></div></div>`;
  drawer.innerHTML = drawerHTML(s, d);
  drawer.hidden = !state.drawer;
  updateRuleState();
};
/* 句中输入框随内容伸缩。 */
document.addEventListener('input', (e) => { if (e.target.matches?.('.tok input')) e.target.size = Math.max(3, e.target.value.length + 1); });
ACTIONS.rail = (b) => select(b.dataset.id);
