/* 方案 A 原型的交互层：规则编辑、添加价差、命令面板、确认框、右键菜单、提示、快捷键、分隔条与启动。 */
'use strict';

/* ---------- 规则：图上方的规则条 + 更多设置抽屉；入场 / 出场线也可以在图上直接拖动 ---------- */
function draftOf(s) {
  /* 一键开仓 / 清仓期间，编辑看到的是进入一键状态前的设置；保存即退出一键状态 */
  const { status, oneClick, ocPrev, ...r } = s.rule;
  return { ...structuredClone(r), ...(oneClick ? structuredClone(ocPrev) : {}), basis: s.basis };
}
function isDirty() {
  const s = current();
  if (!s || !state.draft) return false;
  if (state.draftNew || s.rule?.oneClick) return true;
  return JSON.stringify(state.draft) !== JSON.stringify(draftOf(s));
}
const quoteLabel = (s) => (s.a.quote === s.b.quote ? s.a.quote : '名义');
const DRAWER_FIELDS = ['stop', 'vr', 'levA', 'levB', 'slip', 'regress', 'rateMul', 'mmrOpen', 'mmrReduce', 'liqOpen', 'liqReduce', 'start', 'adjAt', 'adjEntry', 'adjExit', 'adjMin', 'adjMax', 'alertPct', 'alertHi', 'alertLo', 'ladder'];
/** 文本字段原样保存；可选数字字段留空为 null；差价类字段随 % / bp 单位换算。 */
/** 差价类入场与出场的最小间距（百分点）。 */
const MIN_GAP = 0.2001;
const TEXT_FIELDS = new Set(['name', 'start', 'adjAt']);
const OPTIONAL_FIELDS = new Set(['stop', 'adjEntry', 'adjExit', 'adjMin', 'adjMax', 'alertPct', 'alertHi', 'alertLo', 'regress']);
const SPREAD_FIELDS = new Set(['entry', 'exit', 'stop', 'adjEntry', 'adjExit', 'alertHi', 'alertLo']);
const dispVal = (d, v) => (v == null || !isFinite(v) ? '' : d.basis === 'ratio' ? String(+v.toFixed(3)) : state.unit === 'bp' ? String(+(v * 100).toFixed(1)) : String(+v.toFixed(3)));
const unitBtnHTML = (d) => (d.basis === 'ratio' ? '<span class="u">%</span>' : `<button class="u" data-act="unit" data-tip="切换 % / bp">${state.unit === 'bp' ? 'bp' : '%'}</button>`);

/** 卡片、监控表行上的小号运行开关；只切换该价差，不打开详情。 */
function miniToggle(s) {
  const on = s.rule.status === 'running';
  return `<button class="tgl mini ${on ? 'on' : ''}" role="switch" aria-checked="${on}" data-act="card-toggle" data-id="${s.id}" data-tip="${on ? '暂停规则' : '启用规则'}"><i></i><span>${on ? (s.rule.reduceOnly ? '只减仓' : '运行') : '暂停'}</span></button>`;
}
function toggleHTML(s) {
  const on = s.rule.status === 'running';
  return `<button class="tgl ${on ? 'on' : ''}" role="switch" aria-checked="${on}" data-act="toggle-status" data-tip="${on ? '暂停后不再按信号建仓或平仓\n风险强减仍然生效' : '启用后按规则自动交易'}"><i></i><span>${on ? (s.rule.reduceOnly ? '只减仓' : '运行中') : '已暂停'}</span></button>`;
}
/** 规则条上方的单行告警：执行错误、两腿不平衡、行情中断、平仓待确认、缺钱包。 */
function alertsHTML(s) {
  const row = (k, html, acts = '') => `<div class="alert ${k}"><i></i><div class="msg">${html}</div>${acts ? `<div class="acts">${acts}</div>` : ''}</div>`;
  let h = '';
  if (s.hint === 'created') h += row('info', '<b>规则已创建，当前暂停。</b>确认参数后，打开规则条最左侧的开关开始交易。');
  if (s.err) h += row('err', `<b>执行错误，已自动暂停。</b><span class="num">${esc(s.err.venue)} ${esc(s.err.sym)}：${esc(s.err.msg)}（code ${esc(s.err.code)}）</span>，核对订单和持仓后再启用；暂停期间仍可平仓。`);
  if (s.imb && s.pos) {
    const u = s.imb.unit, d = fmt(s.imb.diff, 2);
    h += row('warn', `<b>两腿数量不一致：</b><span class="num">A ${fmt(s.pos.a.qty, 2)} · B ${fmt(s.pos.b.qty, 2)} ${u}</span>`,
      `<button class="btn sm" data-act="rebalance" data-v="fill">补齐 B 腿 ${d}</button><button class="btn sm" data-act="rebalance" data-v="reduce">减掉 A 腿 ${d}</button>`);
  }
  if (isStale(s)) h += row('warn', `<b>${VENUES[staleVenue(s)].name} 行情中断 <span class="num" id="stale-s">${state.gateDown}</span> 秒。</b>数值显示最后收到的值并置灰，恢复前不会下单。`);
  if (s.closing) h += row('info', '<b>平仓已提交，</b>两腿按已确认的仓位分别只减仓，等待账户确认。');
  const missing = [s.a, s.b].filter((m) => !wallet(m));
  if (!s.rule && missing.length) h += row('warn', `<b>缺少钱包：</b>${missing.map(legLong).join('、')} 没有可用钱包，添加后才能设置规则。`, '<button class="btn sm" data-act="goto-wallet">去添加钱包</button>');
  return h;
}
function stripField({ label, f, val, unit = '', unitHTML = '', w = 104, tip = '' }) {
  return `<div class="sf" ${tip ? `data-tip="${esc(tip)}"` : ''}><label for="f-${f}">${label}</label>
    <div class="inp" id="box-${f}" style="width:${w}px"><input id="f-${f}" data-f="${f}" inputmode="decimal" autocomplete="off" spellcheck="false" value="${esc(val ?? '')}">${unitHTML || (unit ? `<span class="u">${unit}</span>` : '')}</div></div>`;
}
/** 开平依据切换：有持仓或卖出腿为现货时禁用比值，提示原因。规则条与规则句共用。 */
function basisSegHTML(s, d) {
  const ratio = d.basis === 'ratio', ratioOK = ratioAllowed(s.a, s.b), lock = !!s.pos;
  const tip = lock ? '有持仓时不能切换开平依据' : !ratioOK ? '卖出腿是现货，只能按差价' : ratio ? '比较两腿价格比值相对基准 R 的偏离' : '比较两腿价格的百分比差';
  return `<div class="seg" data-tip="${tip}">${[['spread', '差价'], ['ratio', '比值']].map(([k, l]) => {
    const dis = k !== d.basis && (lock || (k === 'ratio' && !ratioOK));
    return `<button class="${d.basis === k ? 'on' : ''}" data-act="basis" data-v="${k}" ${dis ? 'disabled' : ''}>${l}</button>`;
  }).join('')}</div>`;
}
function ruleBarHTML(s, d) {
  const ratio = d.basis === 'ratio', q = quoteLabel(s), ub = unitBtnHTML(d);
  const canClose = s.pos && !s.closing;
  return `<div class="rb-lead">${s.rule ? toggleHTML(s) : '<span class="pill info" style="margin:0">新规则</span>'}</div>
    <div class="sf"><label>开平依据</label>${basisSegHTML(s, d)}</div>
    ${ratio ? stripField({ label: '基准值 R', f: 'R', val: d.R, w: 96, tip: `当前比值 ${fmt(currentRatio(s), 4)}（A ÷ B）` }) : ''}
    <div class="sf" data-tip="入场 / 出场线：价差越过一条线就开仓或平仓\n仓位梯度：按价差分档开仓、分档减仓，二者只能选一种"><label>触发方式</label>${dseg('trig', [['line', '入场 / 出场线'], ['ladder', '仓位梯度']], d.trig)}</div>
    ${d.trig === 'ladder' ? '' : `${stripField({ label: ratio ? '入场偏离' : '入场线', f: 'entry', val: dispVal(d, d.entry), unitHTML: ub, tip: `${ratio ? '偏离' : '入场价差（A 卖一 / B 买一）'}高于此值时建仓\n也可以在图上直接拖动入场线` })}
    ${stripField({ label: ratio ? '出场偏离' : '出场线', f: 'exit', val: dispVal(d, d.exit), unitHTML: ub, tip: `${ratio ? '偏离' : '出场价差（A 买一 / B 卖一）'}低于此值时平仓\n也可以在图上直接拖动出场线` })}`}
    ${stripField({ label: '规模上限', f: 'max', val: d.max, unit: q, w: 128, tip: ratio ? '按较大一腿的名义价值计；只限制建仓' : '逐腿限额：每条腿各自的名义价值上限；只限制建仓' })}
    <div class="sf" data-tip="每批按盘口深度与交易所最小额在此范围内定量"><label>单笔金额</label><div class="pair2" style="width:150px"><div class="inp" id="box-omin"><input data-f="omin" inputmode="decimal" autocomplete="off" value="${esc(d.omin)}"></div><span class="sep">–</span><div class="inp" id="box-omax"><input data-f="omax" inputmode="decimal" autocomplete="off" value="${esc(d.omax)}"></div></div></div>
    <div class="rb-act">
      <button class="btn ghost sm" data-act="more" aria-expanded="${!!state.drawer}">更多设置<span class="rb-n" id="r-more-n"></span></button>
      ${canClose ? '<button class="btn danger sm" data-act="close-all" data-tip="两腿按已确认仓位分别只减仓">平仓</button>' : ''}
      <span class="rstate" id="r-state"></span>
      <button class="btn ghost sm" data-act="revert" id="r-revert">${state.draftNew ? '取消' : '撤销'}</button>
      <button class="btn primary sm" data-act="save" id="r-save">${state.draftNew ? '创建规则' : '保存'}</button>
    </div>`;
}
function watchBarHTML(s) {
  const missing = [s.a, s.b].filter((m) => !wallet(m));
  return `<div class="rb-lead"><span class="mute">只看行情，还没有规则</span></div>
    ${missing.length ? '' : '<button class="btn primary sm" data-act="new-rule" data-tip="入场价差高于入场线时建仓，出场价差低于出场线时平仓">设置规则</button>'}
    <div class="rb-act"><span data-tip="停止订阅行情；历史回合与成交保留"><button class="btn ghost sm" data-act="remove">从自选移除</button></span></div>`;
}
function inputField({ label, f, val, unit, unitHTML, hint, ro, ph, pre }) {
  return `<div class="field"><label for="f-${f}">${label}</label>
    <div class="inp ${ro ? 'ro' : ''}" id="box-${f}">${pre ? `<span class="pre">${pre}</span>` : ''}<input id="f-${f}" data-f="${f}" inputmode="decimal" autocomplete="off" spellcheck="false" value="${esc(val ?? '')}" ${ro ? 'readonly' : ''} placeholder="${esc(ph || '')}">${unitHTML || (unit ? `<span class="u">${unit}</span>` : '')}</div>
    <div class="ferr" id="err-${f}"></div>${hint ? `<div class="fhint">${hint}</div>` : ''}</div>`;
}
function dangerHTML(s) {
  const canClose = s.pos && !s.closing;
  return `<div class="rsec"><h4>仓位</h4><div class="dz">
    <span data-tip="${canClose ? '两腿按已确认仓位分别只减仓' : s.closing ? '平仓已提交，等待确认' : '没有已确认的持仓'}"><button class="btn danger sm" data-act="close-all" ${canClose ? '' : 'disabled'}>平掉全部仓位</button></span>
    <span data-tip="${s.pos ? '有持仓时不能移除，先平仓' : '停止订阅行情；历史回合与成交保留'}"><button class="btn ghost sm" data-act="remove" ${s.pos ? 'disabled' : ''}>从自选移除</button></span></div></div>`;
}
/** 不常改的参数；与规则条共用同一份草稿，在规则条“保存”后一起生效。 */
/** 梯度模式下以首个开仓档 / 清仓档作为入场 / 出场线，图上的线与距触发都按它计算。 */
function syncLadder(d) {
  if (d.trig !== 'ladder') return;
  if (isFinite(d.ladder.open[0]?.th)) d.entry = d.ladder.open[0].th;
  if (isFinite(d.ladder.close[0]?.th)) d.exit = d.ladder.close[0].th;
}
/** 抽屉里的分段选择：直接写入草稿的某个字段。 */
const dseg = (f, items, cur) => `<div class="seg">${items.map(([k, l]) => `<button class="${cur === k ? 'on' : ''}" data-act="dseg" data-f="${f}" data-v="${k}">${l}</button>`).join('')}</div>`;
const dcheck = (f, on, label, hint) => `<label class="check"><input type="checkbox" data-f="${f}" ${on ? 'checked' : ''}><span>${label}${hint ? `<br><span class="mute">${hint}</span>` : ''}</span></label>`;
function ladderHTML(s, d) {
  const q = quoteLabel(s), ub = d.basis === 'ratio' ? '%' : state.unit === 'bp' ? 'bp' : '%';
  const rows = (side) => d.ladder[side].map((x, i) => `<div class="lrow"><div class="inp"><input data-f="ladder.${side}.${i}.th" inputmode="decimal" value="${esc(dispVal(d, x.th))}" placeholder="价差"><span class="u">${ub}</span></div>
      <div class="inp"><input data-f="ladder.${side}.${i}.amt" inputmode="decimal" value="${esc(x.amt ?? '')}" placeholder="${side === 'open' ? '累计持仓' : '保留额'}"><span class="u">${q}</span></div>
      <button class="btn ghost icon sm" data-act="lad-del" data-v="${side}.${i}" aria-label="删除这一档">✕</button></div>`).join('');
  /* 与现有控制台一致：禁开 / 禁清是整张卡片的开关，放在梯度开仓 / 清仓两侧的标题上 */
  const block = (side, title, hint) => `<div class="lblk"><div class="lhd"><span>${title}</span>
      <label class="check" style="margin:0 auto 0 12px" data-tip="${side === 'open' ? '暂停建仓，平仓照常' : '暂停按信号平仓；止损和风险强减仍然生效'}"><input type="checkbox" data-f="${side === 'open' ? 'disOpen' : 'disClose'}" ${d[side === 'open' ? 'disOpen' : 'disClose'] ? 'checked' : ''}><span>${side === 'open' ? '禁开' : '禁清'}</span></label>
      <button class="btn ghost sm" data-act="lad-add" data-v="${side}">＋ 添加一档</button></div>
      ${d.ladder[side].length ? rows(side) : '<div class="fhint" style="grid-column:auto">未设置</div>'}<div class="fhint" style="grid-column:auto">${hint}</div></div>`;
  return block('open', '开仓', '价差高于这一档时继续开仓，金额是累计持仓上限')
    + block('close', '清仓', '价差低于这一档时减仓，金额是减仓后保留额，0 表示清仓')
    + '<div class="ferr" id="err-ladder"></div>';
}
function drawerHTML(s, d) {
  const ratio = d.basis === 'ratio', q = quoteLabel(s), ub = unitBtnHTML(d);
  const lev = (f, m) => (isContract(m)
    ? `<div class="inp" id="box-${f}"><span class="pre">${m === s.a ? 'A' : 'B'}</span><input data-f="${f}" inputmode="numeric" autocomplete="off" value="${esc(d[f] ?? '')}"><span class="u">x</span></div>`
    : `<div class="inp ro" data-tip="现货不适用"><span class="pre">${m === s.a ? 'A' : 'B'}</span><input value="—" readonly tabindex="-1"></div>`);
  const sv = (f) => (d[f] == null ? '' : dispVal(d, d[f]));
  const exMin = Math.max(EX_MIN[s.a.venue] ?? 0, EX_MIN[s.b.venue] ?? 0);
  return `<div class="ph"><span class="pt">更多设置</span><span class="ph-r"><button class="btn ghost icon sm" data-act="more-close" aria-label="关闭">✕</button></span></div>
    <div class="rbody">
      <div class="rsec"><h4>基本</h4>
        <div class="field"><label for="f-name">名称</label><div class="inp" id="box-name"><input id="f-name" data-f="name" autocomplete="off" value="${esc(d.name)}" placeholder="${esc(labelOf(s))}"></div><div class="fhint">留空时用币名</div></div>
        ${dcheck('reduceOnly', d.reduceOnly, '只减仓', '不再开新仓，只按出场条件和风控平仓')}
        ${dcheck('single', d.single, '单回合', '完成一次建仓和平仓后自动暂停')}</div>
      <div class="rsec"><h4>触发</h4>
        ${ratio ? inputField({ label: '价值比例', f: 'vr', val: d.vr, pre: 'A : B =', ro: !isContract(s.a), hint: isContract(s.a) ? '两腿持仓价值之比，0.1–10' : '现货 ⇄ 合约 固定 1 : 1' }) : ''}
        ${ratio ? inputField({ label: '回归比例', f: 'regress', val: d.regress ?? '', ph: '不设置', hint: '比值回归的目标值；留空不启用' }) : ''}
        ${ratio ? inputField({ label: '显示倍数', f: 'rateMul', val: d.rateMul, unit: '倍', hint: '只影响比值的显示，不影响触发' }) : ''}
        ${inputField({ label: '止损', f: 'stop', val: sv('stop'), unitHTML: ub, ph: '不设置', hint: '可选；-10% 到 10%' })}</div>
      <div class="rsec"><h4>杠杆</h4><div class="field"><span class="lb">每腿</span><div class="pair2">${lev('levA', s.a)}<span></span>${lev('levB', s.b)}</div>
        <div class="ferr" id="err-levA"></div><div class="ferr" id="err-levB"></div><div class="fhint">每腿独立设置</div></div></div>
      <div class="rsec"><h4>风控</h4>
        ${dcheck('fullStop', d.fullStop, '达到规模上限后禁止开仓')}
        ${inputField({ label: 'MMR 禁开', f: 'mmrOpen', val: d.mmrOpen, unit: '%' })}
        ${inputField({ label: 'MMR 强减', f: 'mmrReduce', val: d.mmrReduce, unit: '%' })}
        ${inputField({ label: '强平距 禁开', f: 'liqOpen', val: d.liqOpen, unit: '%' })}
        ${inputField({ label: '强平距 强减', f: 'liqReduce', val: d.liqReduce, unit: '%', hint: '四项风险阈值，0 表示不启用' })}</div>
      <div class="rsec"><h4>执行</h4>
        <div class="field"><span class="lb">执行速度</span><div class="seg">${SPEEDS.map(([k, l]) => `<button class="${d.speed === k ? 'on' : ''}" data-act="speed" data-v="${k}">${l}</button>`).join('')}</div></div>
        ${inputField({ label: '滑点', f: 'slip', val: d.slip, unit: 'tick', hint: 'IOC 限价相对盘口的偏移' })}
        <div class="field"><span class="lb">首腿偏好</span>${dseg('ab', [['auto', '自动'], ['a', '先 A'], ['b', '先 B']], d.ab)}<div class="fhint">两腿不能同时下单时先下哪一腿</div></div>
        ${inputField({ label: '开始时间', f: 'start', val: d.start, ph: '留空立即生效', hint: '本地时间，例如 2026-10-13 09:30' })}
        <div class="field"><span class="lb">移仓方向</span>${dseg('transfer', [['none', '不移仓'], ['a2b', 'A → B'], ['b2a', 'B → A']], d.transfer)}</div>
        ${dcheck('noRevClose', d.noRevClose, '禁止反向平仓')}
        <div class="field"><span class="lb">交易所最低</span><span class="num">${fmt(exMin, 0)} ${q}</span><div class="fhint">两腿交易所最低开仓金额中较大的一个，只读</div></div></div>
      ${d.trig === 'ladder' ? `<div class="rsec"><h4>仓位梯度</h4>${ladderHTML(s, d)}</div>` : ''}
      <div class="rsec"><h4>定时调仓</h4>
        ${dcheck('adjOn', d.adjOn, '到时间后改用下面的参数')}
        ${d.adjOn ? inputField({ label: '调仓时间', f: 'adjAt', val: d.adjAt, ph: '2026-10-13 09:30' })
          + inputField({ label: '开仓线', f: 'adjEntry', val: sv('adjEntry'), unitHTML: ub })
          + inputField({ label: '出场线', f: 'adjExit', val: sv('adjExit'), unitHTML: ub })
          + inputField({ label: '最小金额', f: 'adjMin', val: d.adjMin ?? '', unit: q, ph: '不变' })
          + inputField({ label: '最大金额', f: 'adjMax', val: d.adjMax ?? '', unit: q, ph: '不变' }) : ''}</div>
      <div class="rsec"><h4>提醒</h4>
        ${inputField({ label: '涨跌幅', f: 'alertPct', val: d.alertPct ?? '', unit: '%', ph: '不提醒' })}
        ${dcheck('alertUp', d.alertUp, '只提醒上涨')}
        ${inputField({ label: '价差高于', f: 'alertHi', val: sv('alertHi'), unitHTML: ub, ph: '不提醒' })}
        ${inputField({ label: '价差低于', f: 'alertLo', val: sv('alertLo'), unitHTML: ub, ph: '不提醒' })}</div>
      ${dangerHTML(s)}
    </div>
    <div class="rfoot"><span class="rstate" style="margin:0">修改随规则条的「保存」一起生效</span><button class="btn sm" data-act="more-close" style="margin-left:auto">完成</button></div>`;
}
function renderRule() {
  const s = current(), bar = $('#rulebar');
  if (!s || !bar) return;
  const d = state.draft, drawer = $('#rdrawer');
  $('#alerts').innerHTML = alertsHTML(s);
  if (!d) {
    bar.innerHTML = watchBarHTML(s);
    state.drawer = false;
    drawer.hidden = true; drawer.innerHTML = '';
    return;
  }
  const top = drawer.querySelector('.rbody')?.scrollTop ?? 0;
  bar.innerHTML = ruleBarHTML(s, d);
  drawer.innerHTML = drawerHTML(s, d);
  drawer.querySelector('.rbody').scrollTop = top;
  drawer.hidden = !state.drawer;
  updateRuleState();
}
function setDrawer(open) {
  state.drawer = open;
  const dr = $('#rdrawer');
  if (dr) dr.hidden = !open || !state.draft;
  $('[data-act="more"]')?.setAttribute('aria-expanded', String(open));
}
function parseField(f, raw, d) {
  if (TEXT_FIELDS.has(f)) return raw;
  if (raw === '') return OPTIONAL_FIELDS.has(f) ? null : NaN;
  const n = Number(raw.replace('−', '-'));
  if (!isFinite(n)) return NaN;
  if (SPREAD_FIELDS.has(f) && d.basis === 'spread' && state.unit === 'bp') return n / 100;
  return n;
}
function validate(d, s) {
  const e = {}, fin = (v) => typeof v === 'number' && isFinite(v);
  if (d.trig !== 'ladder') {
    for (const f of ['entry', 'exit']) {
      if (!fin(d[f])) e[f] = '请输入数字';
      else if (Math.abs(d[f]) > 10) e[f] = '范围 -10% 到 10%';
    }
    if (!e.entry && !e.exit && d.exit >= d.entry) e.exit = d.basis === 'ratio' ? '出场偏离必须低于入场偏离' : '出场线必须低于入场线';
    else if (!e.entry && !e.exit && d.basis === 'spread' && d.entry - d.exit <= MIN_GAP) e.exit = '与入场线至少相差 0.2%';
  }
  if (d.basis === 'ratio') {
    if (!fin(d.R) || d.R <= 0) e.R = '基准值必须大于 0';
    if (!fin(d.vr) || d.vr < 0.1 || d.vr > 10) e.vr = '范围 0.1 到 10';
  }
  if (d.stop != null) {
    if (!fin(d.stop)) e.stop = '请输入数字，或留空不设置';
    else if (Math.abs(d.stop) > 10) e.stop = '范围 -10% 到 10%';
  }
  if (!fin(d.max) || d.max <= 0) e.max = '必须大于 0';
  if (!fin(d.omin) || d.omin <= 0) e.omin = '下限必须大于 0';
  if (!fin(d.omax) || d.omax <= 0) e.omax = '上限必须大于 0';
  else if (!e.omin && d.omax < d.omin) e.omax = '上限不能小于下限';
  else if (fin(d.max) && d.omax > d.max) e.omax = '不能超过规模上限';
  for (const [f, m] of [['levA', s.a], ['levB', s.b]]) {
    if (isContract(m) && (!Number.isInteger(d[f]) || d[f] < 1 || d[f] > 20)) e[f] = '整数 1–20';
  }
  if (!Number.isInteger(d.slip) || d.slip < 0 || d.slip > 100) e.slip = '整数 0–100';
  for (const f of ['mmrOpen', 'mmrReduce', 'liqOpen', 'liqReduce']) if (!fin(d[f]) || d[f] < 0 || d[f] > 100) e[f] = '范围 0–100，0 表示不启用';
  const ts = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/;
  if (d.start && !ts.test(d.start)) e.start = '格式 2026-10-13 09:30，留空立即生效';
  if (d.adjOn) {
    if (!ts.test(d.adjAt)) e.adjAt = '格式 2026-10-13 09:30';
    if (!fin(d.adjEntry)) e.adjEntry = '请输入数字';
    if (!fin(d.adjExit)) e.adjExit = '请输入数字';
    else if (fin(d.adjEntry) && d.adjExit >= d.adjEntry) e.adjExit = '必须低于调仓开仓线';
    if (d.adjMin != null && (!fin(d.adjMin) || d.adjMin <= 0)) e.adjMin = '必须大于 0';
    if (d.adjMax != null && (!fin(d.adjMax) || (fin(d.adjMin) && d.adjMax < d.adjMin))) e.adjMax = '不能小于最小金额';
  }
  for (const f of ['alertPct', 'alertHi', 'alertLo']) if (d[f] != null && !fin(d[f])) e[f] = '请输入数字，或留空';
  if (d.alertPct != null && fin(d.alertPct) && d.alertPct <= 0) e.alertPct = '必须大于 0';
  if (d.basis === 'ratio') {
    if (d.regress != null && (!fin(d.regress) || d.regress <= 0)) e.regress = '必须大于 0，或留空';
    if (!fin(d.rateMul) || d.rateMul <= 0) e.rateMul = '必须大于 0';
  }
  if (d.trig === 'ladder') {
    const { open: lo, close: lc } = d.ladder, inc = (xs, k) => xs.every((x, i) => i === 0 || x[k] > xs[i - 1][k]), dec = (xs, k) => xs.every((x, i) => i === 0 || x[k] < xs[i - 1][k]);
    if (!lo.length || !lc.length) e.ladder = '梯度模式至少需要一档开仓和一档清仓';
    else if ([...lo, ...lc].some((x) => !fin(x.th) || !fin(x.amt) || x.amt < 0)) e.ladder = '梯度每档都要填价差与金额，金额不小于 0';
    else if (!inc(lo, 'th') || !inc(lo, 'amt')) e.ladder = '开仓档的价差与累计持仓都要逐档递增';
    else if (!dec(lc, 'th') || !dec(lc, 'amt')) e.ladder = '清仓档的价差与保留额都要逐档递减';
    else if (lo.some((x) => x.amt > d.max)) e.ladder = '开仓档的累计持仓不能超过规模上限';
    else if (lc[0].th >= lo[0].th) e.ladder = '首个清仓档的价差必须低于首个开仓档';
    else if (d.basis === 'spread' && lo[0].th - lc[0].th <= MIN_GAP) e.ladder = '首个开仓档与首个清仓档至少相差 0.2%';
  }
  return e;
}
function updateRuleState() {
  const s = current(), d = state.draft;
  if (!s || !d || !$('#r-save')) return;
  const errs = validate(d, s);
  /* 规则字段可能被挪到别处显示（如方案 I 的策略窗口），按字段清理而不按容器清理 */
  $$('.inp.err, #rulebar .inp, #rdrawer .inp').forEach((b) => { b.classList.remove('err'); delete b.dataset.tip; });
  $$('.ferr').forEach((x) => { x.textContent = ''; });
  for (const [f, msg] of Object.entries(errs)) {
    const box = $(`#box-${f}`);
    box?.classList.add('err');
    const el = $(`#err-${f}`);
    if (el) el.textContent = msg; else if (box) box.dataset.tip = msg;
  }
  const dirty = isDirty(), n = Object.keys(errs).length, nd = DRAWER_FIELDS.filter((f) => errs[f]).length;
  $('#r-save').disabled = !dirty || n > 0;
  $('#r-revert').disabled = !dirty;
  $('#r-more-n').textContent = nd ? ` · ${nd}` : '';
  const st = $('#r-state');
  st.className = `rstate ${n ? 'bad' : dirty ? 'dirty' : ''}`;
  st.textContent = n ? `${n} 项需要修正` : dirty ? '有未保存的修改' : '已保存';
}

/* ---------- 选择与通用 ---------- */
function doSelect(id) {
  const prev = current();
  if (prev) delete prev.hint;
  state.sel = id;
  const s = current();
  state.draft = s?.rule ? draftOf(s) : null;
  state.draftNew = false;
  state.hover = null;
  state.drawer = false;
  renderWatch(); renderCenter(); renderRule(); renderTerminal();
  $(`#watch-body .wrow[data-id="${id}"]`)?.scrollIntoView({ block: 'nearest' });
  if (isMobile() && state.mview === 'watch') setMview('chart');
}
function select(id, after) {
  if (id === state.sel) { after?.(); return; }
  if (isDirty()) {
    confirmDlg({ title: '放弃未保存的修改？', body: '当前规则有未保存的修改，切换价差会丢弃这些修改。', ok: '放弃修改', danger: true, onOk: () => { doSelect(id); after?.(); } });
    return;
  }
  doSelect(id);
  after?.();
}
function moveSel(dir) {
  if (state.page === 'opps') { moveOpp(dir); return; }
  const ids = $$('#watch-body .wrow').map((r) => r.dataset.id);
  if (!ids.length) return;
  const i = ids.indexOf(state.sel);
  select(ids[i < 0 ? 0 : clamp(i + dir, 0, ids.length - 1)]);
}
const isMobile = () => matchMedia('(max-width:860px)').matches;
function setMview(v) {
  state.mview = v;
  renderMnav();
  if (v === 'chart') requestAnimationFrame(drawChart);
}
function setTermMin(v) {
  state.termMin = v;
  localStorage.setItem(`${LAYOUT_KEY}:term-min`, v ? '1' : '0');
  renderTerminal();
  requestAnimationFrame(drawChart);
}
function setTab(k) {
  state.tab = k;
  if (state.termMin) setTermMin(false);
  renderTerminal();
  if (isMobile()) setMview('term');
}
function log(lv, msg) { state.logs.push({ t: Date.now(), lv, msg }); }
function toast(msg, kind = 'info') {
  const el = document.createElement('div');
  el.className = `toast ${kind}`;
  el.innerHTML = `<i></i><span>${esc(msg)}</span>`;
  $('#toasts').appendChild(el);
  setTimeout(() => el.remove(), 3600);
}
function toggleTheme() {
  const t = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
  document.documentElement.dataset.theme = t;
  localStorage.setItem('ta-theme', t);
  drawChart();
}
function toggleUnit() {
  state.unit = state.unit === '%' ? 'bp' : '%';
  renderWatch(); renderRule(); updateCenterLive(); renderTerminal();
}
function toggleDemo() {
  if (state.stash) { Object.assign(state, state.stash); state.stash = null; state.sel = state.spreads[0]?.id ?? null; }
  else {
    const { spreads, orders, fills, fundings, episodes, logs } = state;
    state.stash = { spreads, orders, fills, fundings, episodes, logs };
    Object.assign(state, { spreads: [], orders: [], fills: [], fundings: [], episodes: [], logs: [] });
    state.sel = null;
  }
  const s = current();
  state.draft = s?.rule ? draftOf(s) : null;
  state.draftNew = false;
  $('#demo-toggle').textContent = state.stash ? '恢复演示数据' : '空工作区';
  renderAll();
}
function copyText(text) {
  (navigator.clipboard?.writeText(text) ?? Promise.reject()).then(() => toast(`已复制 ${text}`, 'ok'), () => toast(text));
}

/* ---------- 规则与仓位操作 ---------- */
function startNewRule() {
  const s = current();
  if (!s) return;
  const missing = [s.a, s.b].filter((m) => !wallet(m));
  if (missing.length) { toast(`${missing.map(legLong).join('、')} 没有可用钱包，添加后才能设置规则`, 'warn'); return; }
  const { status, ...r } = defaultRule(s);
  state.draft = { ...r, basis: s.basis };
  state.draftNew = true;
  renderRule(); drawChart();
  if (isMobile()) setMview('chart');
  $('#f-entry')?.focus();
}
function saveRule() {
  const s = current(), d = state.draft;
  if (!s || !d || Object.keys(validate(d, s)).length) return;
  const { basis, ...r } = d;
  const wasNew = state.draftNew;
  if (basis !== s.basis) {
    s.basis = basis;
    s.R = basis === 'ratio' ? r.R : null;
    s.center = basis === 'ratio' ? 0.3 : 0.1;
    s.vol = basis === 'ratio' ? 0.1 : 0.04;
    s.cache = {}; s.live = null;
    const p = series(s, '15m'); s.live = p[p.length - 1].x;
  } else if (basis === 'ratio') s.R = r.R;
  s.rule = { ...r, status: s.rule?.status ?? 'paused' };
  state.draft = draftOf(s);
  state.draftNew = false;
  if (wasNew) s.hint = 'created';
  log('info', `${labelOf(s)}：规则${wasNew ? '已创建（暂停）' : '已更新'}`);
  toast(wasNew ? '规则已创建，当前暂停' : '规则已保存', 'ok');
  renderAll();
}
function revertRule() {
  const s = current();
  if (!s) return;
  state.draft = state.draftNew || !s.rule ? null : draftOf(s);
  state.draftNew = false;
  renderRule(); drawChart();
}
function setBasis(v) {
  const s = current(), d = state.draft;
  if (!d || d.basis === v) return;
  d.basis = v;
  if (v === 'ratio') Object.assign(d, { entry: 0.8, exit: 0.1, R: s.R ?? marketRatio(s), vr: 1 });
  else Object.assign(d, { entry: 0.3, exit: 0.05, R: null });
  renderRule(); drawChart();
}
function toggleStatus(s = current()) {
  if (!s?.rule) return;
  const on = s.rule.status === 'running';
  if (!on && s.err) {
    confirmDlg({
      title: '启用前确认', ok: '已核对，启用',
      body: `${s.err.venue} ${s.err.sym} 上次返回资金不足（code ${s.err.code}）。确认已经核对订单和持仓、补足保证金后再启用。`,
      onOk: () => { s.err = null; s.rule.status = 'running'; log('info', `${labelOf(s)}：人工确认后启用`); toast('规则已启用', 'ok'); renderAll(); },
    });
    return;
  }
  s.rule.status = on ? 'paused' : 'running';
  delete s.hint;
  log('info', `${labelOf(s)}：规则${on ? '暂停' : '启用'}`);
  toast(on ? '规则已暂停' : isStale(s) ? '规则已启用；行情恢复前不会下单' : '规则已启用', on ? 'info' : isStale(s) ? 'warn' : 'ok');
  renderAll();
}
function rebalance(mode) {
  const s = current();
  if (!s?.imb || !s.pos) return;
  const fill = mode === 'fill', d = s.imb.diff, u = s.imb.unit;
  confirmDlg({
    title: fill ? `补齐 B 腿 ${fmt(d, 2)} ${u}？` : `减掉 A 腿 ${fmt(d, 2)} ${u}？`, ok: '提交配平',
    body: fill ? `在 ${legLong(s.b)} 卖出 ${fmt(d, 2)} ${u}，使两腿数量一致。只执行这一次，提交后等待账户确认。` : `在 ${legLong(s.a)} 只减仓卖出 ${fmt(d, 2)} ${u}，使两腿数量一致。只执行这一次，提交后等待账户确认。`,
    onOk: () => {
      const leg = fill ? 'b' : 'a', px = prices(s)[leg].mid, cid = `tl-${Math.random().toString(16).slice(2, 8)}`;
      state.orders.push({ t: Date.now(), sid: s.id, leg, side: 'sell', qty: d, px, status: 'unknown', cid });
      log('info', `${labelOf(s)}：提交配平，${leg.toUpperCase()} 腿卖出 ${fmt(d, 2)} ${u}`);
      toast('配平已提交，等待账户确认');
      renderTerminal();
      setTimeout(() => {
        if (!state.spreads.includes(s) || !s.pos) return;
        if (fill) s.pos.b.qty = s.pos.a.qty; else s.pos.a.qty = s.pos.b.qty;
        s.imb = null;
        const o = state.orders.find((x) => x.cid === cid);
        if (o) o.status = 'filled';
        state.fills.push({ t: Date.now(), sid: s.id, leg, side: 'sell', qty: d, px, fee: -d * px * 0.0005, role: '吃单' });
        log('info', `${labelOf(s)}：配平完成，两腿数量一致`);
        toast('配平完成，两腿数量一致', 'ok');
        renderAll();
      }, 2500);
    },
  });
}
function closeAll(s = current()) {
  if (!s?.pos || s.closing) return;
  confirmDlg({
    title: '平掉全部仓位？', ok: '平掉全部仓位', danger: true,
    body: `${labelOf(s)}（${legShort(s.a)} ⇄ ${legShort(s.b)}）两腿将按已确认的仓位分别只减仓。提交后等待账户确认，不代表已经成交。`,
    onOk: () => submitClose(s),
  });
}
/** 提交全部平仓（模拟）：详情的确认框与卡片的行内确认共用。 */
function submitClose(s) {
  if (!s?.pos || s.closing) return;
  s.closing = true;
  const px = prices(s), now = Date.now(), cids = [];
  for (const k of ['a', 'b']) {
    const l = s.pos[k], cid = `tl-${Math.random().toString(16).slice(2, 8)}`;
    cids.push(cid);
    state.orders.push({ t: now, sid: s.id, leg: k, side: l.side === 'long' ? 'sell' : 'buy', qty: l.qty, px: px[k].mid, status: 'unknown', cid });
  }
  log('info', `${labelOf(s)}：提交全部平仓，等待账户确认`);
  toast('平仓已提交，等待账户确认');
  renderAll();
  setTimeout(() => {
    if (!state.spreads.includes(s) || !s.pos) return;
    const p2 = prices(s), upnl = legPnl(s.pos.a, p2.a.mid) + legPnl(s.pos.b, p2.b.mid);
    for (const k of ['a', 'b']) {
      const l = s.pos[k];
      state.fills.push({ t: Date.now(), sid: s.id, leg: k, side: l.side === 'long' ? 'sell' : 'buy', qty: l.qty, px: p2[k].mid, fee: -l.qty * p2[k].mid * 0.0005, role: '吃单' });
    }
    state.orders.forEach((o) => { if (cids.includes(o.cid)) o.status = 'filled'; });
    const ep = state.episodes.find((e) => e.sid === s.id && e.status === 'open');
    if (ep) Object.assign(ep, { status: 'settling', end: Date.now(), fout: closeOf(s), realized: +upnl.toFixed(2) });
    s.pos = null; s.closing = false; s.imb = null;
    if (s.rule?.single) s.rule.status = 'paused';
    log('info', `${labelOf(s)}：两腿已平仓${ep ? `，回合 #${ep.id} 结算中` : ''}`);
    toast(`两腿已平仓${ep ? `，回合 #${ep.id} 结算中` : ''}`, 'ok');
    renderAll();
    setTimeout(() => { if (ep) { ep.status = 'closed'; renderTerminal(); } }, 5000);
  }, 3000);
}
/** 一键开仓的一批：按规则的单笔金额下限（最小单笔），A 买 B 卖，按两腿中间价折算数量（模拟）。 */
function openPlan(s) {
  const px = prices(s), usd = s.rule?.omin ?? 0;
  return { usd, a: usd / px.a.mid, b: usd / px.b.mid };
}
/** 卡片一键开仓不可用的原因；返回空字符串表示可以开仓。 */
function openBlock(s, auto = false) {
  if (!s.rule) return '先设置规则：单笔金额与规模上限来自规则';
  if (![s.a, s.b].every(wallet)) return '缺少钱包，不能下单';
  if (s.err) return '执行错误，先处理后再开仓';
  if (isStale(s)) return '行情中断，暂不下单';
  if (s.closing) return '平仓进行中';
  if (s.opening) return '开仓进行中';
  if (!auto && s.rule.oneClick === 'open') return '一键开仓进行中';
  if (s.rule.reduceOnly) return '规则为只减仓，不开新仓';
  if (s.rule.disOpen) return '规则设为禁开';
  const f = posFacts(s);
  if (Math.max(f?.na ?? 0, f?.nb ?? 0) + s.rule.omin > s.rule.max) return '再开一批会超过规模上限';
  return '';
}
/** 提交一键开仓（模拟）：按当前盘口两腿各下一单，确认后并入持仓。 */
function submitOpen(s, onDone) {
  if (openBlock(s, !!onDone)) { renderAll(); return; }
  const plan = openPlan(s), px = prices(s), now = Date.now(), cids = [];
  s.opening = true;
  for (const k of ['a', 'b']) {
    const cid = `tl-${Math.random().toString(16).slice(2, 8)}`;
    cids.push(cid);
    state.orders.push({ t: now, sid: s.id, leg: k, side: k === 'a' ? 'buy' : 'sell', qty: plan[k], px: px[k].mid, status: 'unknown', cid });
  }
  log('info', `${labelOf(s)}：一键开仓已提交，约 ${fmt(plan.usd, 0)} ${quoteLabel(s)}`);
  if (!onDone) toast('开仓已提交，等待两腿成交确认');
  renderAll();
  setTimeout(() => {
    if (!state.spreads.includes(s)) return;
    const p2 = prices(s), fillIn = openOf(s);
    for (const k of ['a', 'b']) state.fills.push({ t: Date.now(), sid: s.id, leg: k, side: k === 'a' ? 'buy' : 'sell', qty: plan[k], px: p2[k].mid, fee: -plan[k] * p2[k].mid * 0.0005, role: '吃单' });
    state.orders.forEach((o) => { if (cids.includes(o.cid)) o.status = 'filled'; });
    const fee = -(plan.a * p2.a.mid + plan.b * p2.b.mid) * 0.0005;
    if (s.pos) {
      for (const k of ['a', 'b']) { const l = s.pos[k]; l.entry = (l.entry * l.qty + p2[k].mid * plan[k]) / (l.qty + plan[k]); l.qty += plan[k]; }
      s.pos.fee += fee;
    } else {
      s.pos = { a: { side: 'long', qty: plan.a, entry: p2.a.mid, liq: null }, b: { side: 'short', qty: plan.b, entry: p2.b.mid, liq: s.b.product === 'spot' ? null : p2.b.mid * 1.3 }, funding: 0, fee, realized: 0, fillIn };
      state.episodes.push({ id: Math.max(0, ...state.episodes.map((e) => e.id)) + 1, sid: s.id, status: 'open', start: Date.now(), end: null, fin: fillIn, fout: null, realized: 0, fee, funding: 0 });
    }
    s.opening = false;
    log('info', `${labelOf(s)}：开仓一批两腿已成交`);
    renderAll();
    onDone?.();
  }, 1800);
}
/* ---------- 一键开仓 / 清仓：临时改写开平阈值，让常规流程自动开到规模上限或全部平掉；界面只显示状态与“恢复” ---------- */
function oneClick(s, kind) {
  const r = s.rule;
  if (!r) return;
  if (!r.oneClick) r.ocPrev = { entry: r.entry, exit: r.exit, trig: r.trig, ladder: structuredClone(r.ladder), start: r.start };
  let e = kind === 'open' ? r.entry - 10 : r.entry + 10, x = kind === 'open' ? r.exit - 10 : r.exit + 10;
  if (kind === 'open' && (e < -9.9999 || x < -10)) { e = -9.9999; x = -10; }
  if (kind === 'close' && (e > 10 || x > 9.9999)) { e = 10; x = 9.9999; }
  Object.assign(r, { oneClick: kind, entry: e, exit: x, trig: 'line', ladder: { open: [], close: [] }, start: '' });
  log('info', `${labelOf(s)}：一键${kind === 'open' ? '开仓' : '清仓'}`);
  toast(kind === 'open' ? '已一键开仓，将分批开到规模上限' : '已一键清仓', 'ok');
  if (kind === 'open') ocRun(s); else if (s.pos) submitClose(s); else renderAll();
}
/** 模拟常规流程：一键开仓状态下每批成交后继续，直到不能再开（如到达规模上限）。 */
function ocRun(s) {
  if (s.rule?.oneClick !== 'open' || openBlock(s, true)) { renderAll(); return; }
  submitOpen(s, () => setTimeout(() => ocRun(s), 600));
}
function ocRestore(s) {
  const r = s?.rule;
  if (!r?.oneClick) return;
  Object.assign(r, r.ocPrev, { oneClick: null, ocPrev: null });
  if (state.sel === s.id) state.draft = draftOf(s);
  toast('已恢复原来的设置', 'ok');
  renderAll();
}
function removeSpread(s = current()) {
  if (!s || s.pos) return;
  confirmDlg({
    title: '从自选移除？', ok: '移除', danger: true,
    body: `${labelOf(s)}（${legShort(s.a)} ⇄ ${legShort(s.b)}）会停止订阅行情${s.rule ? '，规则一起删除' : ''}。历史回合与成交保留。`,
    onOk: () => {
      const i = state.spreads.indexOf(s);
      state.spreads.splice(i, 1);
      log('info', `${labelOf(s)}：已从自选移除`);
      toast('已从自选移除');
      state.sel = null;
      const next = state.spreads[Math.min(i, state.spreads.length - 1)];
      if (next) doSelect(next.id);
      renderAll();
    },
  });
}

/* ---------- 添加价差 ---------- */
function openAdd() {
  closeCtx();
  state.add = { active: 'A', A: null, B: null, q: { A: '', B: '' }, prod: 'all', basis: 'spread', basisTouched: false };
  state.layer = 'add';
  renderLayer();
  $('#add-q').focus();
}
const P_ORDER = { spot: 0, perp: 1, delivery: 2 };
const qOrder = (m) => ({ USDT: 0, USDC: 1 }[m.quote] ?? 2);
function addResults() {
  const a = state.add, q = norm(a.q[a.active]);
  return CATALOG.filter((m) => (a.prod === 'all' || m.product === a.prod) && (!q || norm(m.base).includes(q) || norm(m.symbol).includes(q)))
    .sort((x, y) => (norm(y.base) === q) - (norm(x.base) === q) || x.base.localeCompare(y.base)
      || VENUE_ORDER.indexOf(x.venue) - VENUE_ORDER.indexOf(y.venue) || P_ORDER[x.product] - P_ORDER[y.product] || qOrder(x) - qOrder(y));
}
function slotHTML(k) {
  const a = state.add, m = a[k];
  return `<div class="slot ${a.active === k ? 'active' : ''}" data-act="add-slot" data-v="${k}" role="button" tabindex="0" aria-label="${k === 'A' ? 'A 买入腿' : 'B 卖出腿'}">
    ${m ? `<button class="clr" data-act="add-clear" data-v="${k}" aria-label="清除">×</button>` : ''}
    <div class="sh"><span>${k === 'A' ? 'A · 买入腿' : 'B · 卖出腿'}</span><span>${m ? esc(m.base) + (m.unit > 1 ? ` ×${m.unit}` : '') : ''}</span></div>
    ${m ? `<div class="ss">${esc(symOf(m))}</div><div class="sm"><span class="pill">${PRODUCTS[m.product].name}</span><span class="pill">${m.quote}</span>${wallet(m) ? `<span class="pill ok">钱包 ${esc(wallet(m))}</span>` : '<span class="pill warn">缺少钱包</span>'}${m.expiry ? `<span class="pill">到期 ${m.expiry}</span>` : ''}${m.mapped ? '<span class="pill info">映射</span>' : ''}</div>`
      : `<div class="ph2">${a.active === k ? '在下方搜索并选择' : '点击后搜索'}</div>`}</div>`;
}
function renderAddParts() {
  const a = state.add;
  if (!a || !$('#add-slots')) return;
  $('#add-slots').innerHTML = `${slotHTML('A')}<button class="btn icon swapb" data-act="add-swap" aria-label="交换两腿" data-tip="交换两腿">⇄</button>${slotHTML('B')}`;
  const inp = $('#add-q');
  if (inp.value !== a.q[a.active]) inp.value = a.q[a.active];
  inp.placeholder = `搜索 ${a.active === 'A' ? 'A 买入腿' : 'B 卖出腿'}：币名、统一名或完整原生品种，如 BTC、SKHYNIX、1000PEPEUSDT`;
  $('#add-prod').innerHTML = [['all', '全部'], ['spot', '现货'], ['perp', '永续'], ['delivery', '交割']]
    .map(([k, l]) => `<button class="${a.prod === k ? 'on' : ''}" data-act="add-prod" data-v="${k}">${l}</button>`).join('');
  const other = a[a.active === 'A' ? 'B' : 'A'], mine = a[a.active], list = addResults();
  $('#add-results').innerHTML = list.length
    ? `<table class="g"><thead><tr><th>交易所</th><th>产品</th><th>原生品种</th><th>标的</th><th>计价</th><th>钱包</th></tr></thead><tbody>${list.map((m) => {
      const dis = other && other.id === m.id;
      return `<tr class="clk ${dis ? 'dis' : ''} ${mine?.id === m.id ? 'selrow' : ''}" data-act="add-pick" data-v="${m.id}" ${dis ? 'data-tip="已用作另一条腿"' : ''}>
        <td>${VENUES[m.venue].name}${VENUES[m.venue].lat == null ? ' <span class="pill err">断开</span>' : ''}</td><td>${PRODUCTS[m.product].name}</td>
        <td class="num">${esc(m.symbol)}${m.mapped ? '<span class="pill info">映射</span>' : ''}${m.expiry ? `<span class="pill">到期 ${m.expiry.slice(5)}</span>` : ''}</td>
        <td>${esc(m.base)}${m.unit > 1 ? ` <span class="mute">×${m.unit}</span>` : ''}</td><td>${m.quote}</td>
        <td>${wallet(m) ? `<span class="up">${esc(wallet(m))}</span>` : '<span class="warn">未添加</span>'}</td></tr>`;
    }).join('')}</tbody></table>`
    : `<div class="tempty">没有找到「${esc(a.q[a.active])}」。可以输入完整原生品种，或在「交易所 → 币名映射」里添加统一名。</div>`;
  renderAddDecide();
}
function renderAddDecide() {
  const a = state.add, A = a.A, B = a.B, decide = $('#add-decide'), foot = $('#add-foot');
  if (!A || !B) {
    decide.innerHTML = `<div class="notes"><div class="note">两条腿分别选择：可以是不同交易所、不同产品，也可以是不同的币。</div>
      <div class="note">选好一条腿后，另一条会按它的标的预填搜索；改成其他币即可组成异币价差。</div></div>`;
    foot.innerHTML = `<span class="why" style="color:var(--text-3)">还需要选择${!A && !B ? '两条腿' : !A ? ' A 腿' : ' B 腿'}</span><button class="btn" data-act="layer-close">取消</button><button class="btn" disabled>加入自选</button><button class="btn primary" disabled>加入并设置规则</button>`;
    return;
  }
  const ratioOK = ratioAllowed(A, B);
  if (!a.basisTouched) a.basis = A.base !== B.base && ratioOK ? 'ratio' : 'spread';
  if (a.basis === 'ratio' && !ratioOK) a.basis = 'spread';
  const notes = pairNotes(A, B);
  const dup = state.spreads.find((s) => s.a.id === A.id && s.b.id === B.id);
  if (dup) notes.push(['warn', '这一对已在自选中']);
  decide.innerHTML = `<div class="notes">${notes.map(([c, t]) => `<div class="note ${c}">${esc(t)}</div>`).join('')}</div>
    <div class="basis-box"><span>开平依据</span><div class="seg">${[['spread', '差价'], ['ratio', '比值']].map(([k, l]) =>
      `<button class="${a.basis === k ? 'on' : ''}" data-act="add-basis" data-v="${k}" ${k === 'ratio' && !ratioOK ? 'disabled' : ''}>${l}</button>`).join('')}</div></div>`;
  if (dup) {
    foot.innerHTML = `<span class="why">这一对已在自选中</span><button class="btn" data-act="layer-close">取消</button><button class="btn primary" data-act="add-open-dup" data-v="${dup.id}">打开已有价差</button>`;
    return;
  }
  const miss = [A, B].filter((m) => !wallet(m));
  foot.innerHTML = `${miss.length ? `<span class="why">缺少钱包：${miss.map(legLong).join('、')}</span>` : ''}<button class="btn" data-act="layer-close">取消</button>
    <button class="btn" data-act="add-commit" data-v="watch">加入自选，只看行情</button>
    <button class="btn primary" data-act="add-commit" data-v="rule" ${miss.length ? 'disabled' : ''}>加入并设置规则</button>`;
}
/** 加入自选前的检查项；添加弹窗与机会面板共用。 */
function pairNotes(A, B) {
  const ratioOK = ratioAllowed(A, B), notes = [];
  notes.push(A.base === B.base ? ['ok', `两腿同一标的（${A.base}）`] : ['info', `两腿标的不同（${A.base} / ${B.base}）${ratioOK ? '，默认按比值' : ''}`]);
  if (A.venue === B.venue) notes.push(['', `同一交易所内跨产品（${VENUES[A.venue].name} ${PRODUCTS[A.product].name} ⇄ ${PRODUCTS[B.product].name}）`]);
  if (A.quote !== B.quote) notes.push(['warn', `计价币不同（${A.quote} / ${B.quote}）：收益按名义金额合计，不换汇`]);
  for (const [k, m] of [['A', A], ['B', B]]) {
    if (m.expiry) notes.push(['', `${k} 腿是交割合约，${m.expiry} 到期；仓位按完整品种单独记账，不与永续合并`]);
    if (m.unit > 1) notes.push(['', `${k} 腿 1 单位 = ${m.unit} ${m.base}；数量按币名映射和交易所规则换算，不按名字前缀猜`]);
    if (m.mapped) notes.push(['', `${k} 腿原生品种 ${m.symbol} 通过币名映射识别为 ${m.base}`]);
    if (!wallet(m)) notes.push(['warn', `${legLong(m)} 没有可用钱包：可以加入自选，不能设置规则`]);
    if (VENUES[m.venue].lat == null) notes.push(['warn', `${VENUES[m.venue].name} 当前行情中断，加入后数值置灰`]);
  }
  if (!ratioOK) notes.push(['', '卖出腿是现货，只能按差价开平']);
  return notes;
}
function addPick(id) {
  const a = state.add, m = M(id), otherKey = a.active === 'A' ? 'B' : 'A';
  if (!m || a[otherKey]?.id === m.id) return;
  a[a.active] = m;
  if (!a[otherKey]) { a.active = otherKey; if (!a.q[otherKey]) a.q[otherKey] = m.base; }
  a.basisTouched = false;
  renderAddParts();
  $('#add-q').focus();
}
/** 两腿加入自选的唯一入口：添加弹窗与机会页共用。stay 为真时留在机会页。 */
function commitPair(A, B, basis, mode, { stay = false, center = null, h = 0.02 } = {}) {
  const ratio = basis === 'ratio';
  const s = mkSpread(`n${++state.seq}`, A.id, B.id, {
    basis, center: center ?? (ratio ? 0.25 : A.base === B.base ? 0.08 : 0.15), vol: ratio ? 0.08 : 0.035, h,
  });
  state.spreads.push(s);
  log('info', `${labelOf(s)}：加入自选，开始订阅 ${symOf(A)} 与 ${symOf(B)}`);
  if (stay) { renderPages(); toast(`已加入自选：${labelOf(s)} ${legShort(A)} ⇄ ${legShort(B)}`, 'ok'); return; }
  state.page = 'watch';
  doSelect(s.id);
  renderAll();
  if (mode === 'rule') startNewRule();
  if (state.draftNew) toast('已加入自选，请完成规则设置', 'ok');
  else toast('已加入自选，开始订阅两条腿的行情', 'ok');
}
function addCommit(mode) {
  const a = state.add;
  if (!a.A || !a.B) return;
  closeLayer();
  commitPair(a.A, a.B, a.basis, mode);
}
/* ---------- 可收起的详情：方案 B / D 打开 state.closableDetail 后使用 ---------- */
function closeDetail() {
  const go = () => {
    state.sel = null; state.draft = null; state.draftNew = false; state.drawer = false;
    renderAll();
    if (isMobile()) setMview('watch');
  };
  if (isDirty()) confirmDlg({ title: '放弃未保存的修改？', body: '当前规则有未保存的修改，收起详情会丢弃这些修改。', ok: '放弃修改', danger: true, onOk: go });
  else go();
}
function injectDetailClose() {
  if (current()) $('#center .chead')?.insertAdjacentHTML('beforeend', '<button class="btn ghost icon sm dclose" data-act="detail-close" aria-label="收起详情" data-tip="收起详情（Esc）">✕</button>');
}
/* Esc：其他弹层都关着时收起详情。用捕获阶段在通用处理之前判断，避免一次 Esc 同时关抽屉和详情。 */
document.addEventListener('keydown', (e) => {
  if (!state.closableDetail || e.key !== 'Escape' || state.layer || $('#ctx') || state.drawer || !state.sel || e.target.matches?.('input, textarea')) return;
  closeDetail();
}, true);

/** 右侧滑出的详情：主视图保持全宽，点任意一组时把方案 A 的详情叠在右侧。方案 E / F / G 使用。 */
function useOverlayDetail() {
  state.closableDetail = true;
  const base = renderCenter;
  renderCenter = function renderOverlayDetail() {
    base();
    injectDetailClose();
    $('.workspace')?.classList.toggle('has-detail', !!current());
  };
  document.addEventListener('DOMContentLoaded', () => { state.sel = null; state.draft = null; renderAll(); });
}

/* ---------- 机会页交互 ---------- */
function setPage(v) {
  if (state.page === v) return;
  state.page = v;
  closeCtx();
  hideXtip();
  renderAll();
}
function selectOppRow(key) {
  state.opp.sel = state.opp.sel === key ? null : key;
  renderOppTable(true);
  renderOppDrawer();
}
function moveOpp(dir) {
  const rows = state.opp.rows;
  if (!rows.length) return;
  const i = rows.findIndex((r) => r.key === state.opp.sel), j = i < 0 ? 0 : clamp(i + dir, 0, rows.length - 1);
  state.opp.sel = rows[j].key;
  const box = $('#ovirt'), top = j * RH, head = 24;
  if (top < box.scrollTop) box.scrollTop = top;
  else if (top + RH > box.scrollTop + box.clientHeight - head) box.scrollTop = top + RH - box.clientHeight + head;
  renderOppTable(true);
  renderOppDrawer();
}
function refilterOpps() {
  computeOpps(true);
  renderPages(); renderOppFilters(); renderOppTable(true); renderOppSource();
}
/** 从机会加入自选：中位价差作为起点，可成交价差宽度取两腿半个买卖价差之和。 */
function commitOpp(key, mode, stay) {
  const r = state.opp.coins.flatMap(oppPairs).find((x) => x.key === key);
  if (!r || watchedKey(key)) return;
  commitPair(r.A.m, r.B.m, 'spread', mode, { stay, center: r.mid, h: Math.max(0.005, (r.A.half + r.B.half) * 100) });
  if (stay) { renderOppTable(true); renderOppDrawer(); }
}

/* ---------- 命令面板 ---------- */
function openPalette() {
  closeCtx();
  state.pal = { q: '', i: 0 };
  state.layer = 'pal';
  renderLayer();
  $('#pal-q').focus();
}
function paletteItems() {
  const q = norm(state.pal.q);
  const spreads = state.spreads.map((s) => ({ g: '价差', l: labelOf(s), s2: `${legShort(s.a)} ⇄ ${legShort(s.b)} · ${symOf(s.a)} ⇄ ${symOf(s.b)}`, k: esc(fmtVal(s, openOf(s))), run: () => select(s.id) }));
  const acts = [
    { g: '操作', l: '添加价差', k: '<kbd>N</kbd>', run: openAdd },
    { g: '页面', l: '打开自选', run: () => setPage('watch') },
    { g: '页面', l: '打开机会', run: () => setPage('opps') },
    { g: '操作', l: '切换深浅主题', run: toggleTheme },
    { g: '操作', l: `价差显示单位改为 ${state.unit === '%' ? 'bp' : '%'}`, run: toggleUnit },
    { g: '操作', l: state.stash ? '恢复演示数据' : '演示：空工作区', run: toggleDemo },
    ...TABS.map(([k, l], i) => ({ g: '终端', l: `打开${l}`, k: `<kbd>${i + 1}</kbd>`, run: () => setTab(k) })),
  ];
  return [...spreads, ...acts].filter((it) => !q || norm(it.l + (it.s2 || '')).includes(q));
}
function renderPalList() {
  const items = paletteItems();
  state.palItems = items;
  state.pal.i = clamp(state.pal.i, 0, Math.max(0, items.length - 1));
  let g = null, html = '';
  items.forEach((it, i) => {
    if (it.g !== g) { g = it.g; html += `<div class="pgroup">${g}</div>`; }
    html += `<div class="pitem ${i === state.pal.i ? 'on' : ''}" data-act="pal-run" data-v="${i}"><div style="min-width:0"><div>${esc(it.l)}</div>${it.s2 ? `<div class="s2 num">${esc(it.s2)}</div>` : ''}</div><span class="k num">${it.k || ''}</span></div>`;
  });
  $('#pal-list').innerHTML = html || '<div class="tempty">没有匹配的价差或操作</div>';
  $('#pal-list .pitem.on')?.scrollIntoView({ block: 'nearest' });
}
function runPal(i) {
  const it = state.palItems[i];
  if (!it) return;
  closeLayer();
  it.run();
}

/* ---------- 弹层、确认框、右键菜单 ---------- */
function confirmDlg(o) {
  closeCtx();
  state.confirm = o;
  state.layer = 'confirm';
  renderLayer();
  setTimeout(() => $('#cf-ok')?.focus());
}
function renderLayer() {
  const el = $('#layer');
  if (!state.layer) { el.innerHTML = ''; return; }
  if (state.layer === 'add') {
    el.innerHTML = `<div class="scrim" data-act="scrim"><div class="modal" role="dialog" aria-modal="true" aria-label="添加价差">
      <div class="mhead"><h3>添加价差</h3><button class="btn ghost icon" data-act="layer-close" aria-label="关闭">✕</button></div>
      <div class="mbody"><div class="slots" id="add-slots"></div>
        <div class="srow"><input id="add-q" autocomplete="off" spellcheck="false" aria-label="搜索品种"><div class="seg" id="add-prod"></div></div>
        <div class="results" id="add-results"></div><div class="decide" id="add-decide"></div></div>
      <div class="mfoot" id="add-foot"></div></div></div>`;
    renderAddParts();
  } else if (state.layer === 'pal') {
    el.innerHTML = `<div class="scrim" data-act="scrim"><div class="palette" role="dialog" aria-modal="true" aria-label="命令面板">
      <input id="pal-q" placeholder="搜索价差、操作…" autocomplete="off" spellcheck="false" aria-label="搜索价差或操作"><div class="plist" id="pal-list"></div>
      <div class="pfoot"><span><kbd>↑</kbd> <kbd>↓</kbd> 选择</span><span><kbd>Enter</kbd> 执行</span><span><kbd>Esc</kbd> 关闭</span></div></div></div>`;
    renderPalList();
  } else if (state.layer === 'confirm') {
    const o = state.confirm;
    el.innerHTML = `<div class="scrim" data-act="scrim"><div class="modal sm" role="alertdialog" aria-modal="true" aria-labelledby="cf-t">
      <div class="mhead"><h3 id="cf-t">${esc(o.title)}</h3></div><div class="mbody"><p>${esc(o.body)}</p></div>
      <div class="mfoot"><button class="btn" data-act="layer-close">取消</button><button class="btn ${o.danger ? 'danger' : 'primary'}" id="cf-ok" data-act="confirm-ok">${esc(o.ok)}</button></div></div></div>`;
  }
}
function closeLayer() {
  state.layer = null;
  renderLayer();
}
function closeCtx() { $('#ctx')?.remove(); }
function openCtx(s, x, y) {
  closeCtx();
  if (!s) return;
  const on = s.rule?.status === 'running';
  const el = document.createElement('div');
  el.className = 'ctx'; el.id = 'ctx'; el.setAttribute('role', 'menu');
  el.innerHTML = `<button data-act="ctx-rule" data-id="${s.id}">${s.rule ? '编辑规则' : '设置规则'}</button>
    ${s.rule ? `<button data-act="ctx-toggle" data-id="${s.id}">${on ? '暂停规则' : '启用规则'}</button>` : ''}
    <button data-act="ctx-copy" data-id="${s.id}">复制品种代码</button><hr>
    <button class="danger" data-act="ctx-close" data-id="${s.id}" ${s.pos && !s.closing ? '' : 'disabled'}>平掉全部仓位</button>
    <button class="danger" data-act="ctx-remove" data-id="${s.id}" ${s.pos ? 'disabled' : ''}>从自选移除</button>`;
  document.body.appendChild(el);
  const r = el.getBoundingClientRect();
  el.style.left = `${Math.min(x, innerWidth - r.width - 8)}px`;
  el.style.top = `${Math.min(y, innerHeight - r.height - 8)}px`;
}

/* ---------- 悬停提示 ---------- */
let tipEl = null, tipX = 0, tipY = 0;
function showTip(t) {
  const tip = $('#tip');
  tip.textContent = t.dataset.tip;
  tip.style.display = 'block';
  const r = t.getBoundingClientRect(), w = tip.offsetWidth, h = tip.offsetHeight;
  const x = clamp(r.left + r.width / 2 - w / 2, 6, innerWidth - w - 6);
  let y = r.bottom + 6;
  if (y + h > innerHeight - 6) y = r.top - h - 6;
  tip.style.left = `${x}px`; tip.style.top = `${y}px`;
}
function hideTip() { $('#tip').style.display = 'none'; }
function refreshTip() {
  if (!tipEl || tipEl.isConnected) { if (tipEl) showTip(tipEl); return; }
  const t = document.elementFromPoint(tipX, tipY)?.closest?.('[data-tip]') || null;
  tipEl = t;
  t ? showTip(t) : hideTip();
}
document.addEventListener('pointermove', (e) => {
  tipX = e.clientX; tipY = e.clientY;
  const t = e.target.closest?.('[data-tip]') || null;
  if (t !== tipEl) { tipEl = t; t ? showTip(t) : hideTip(); }
}, { passive: true });
document.addEventListener('focusin', (e) => { const t = e.target.closest?.('[data-tip]'); if (t) { tipEl = t; showTip(t); } });
document.addEventListener('focusout', () => { tipEl = null; hideTip(); });

/* ---------- 事件分发 ---------- */
const ACTIONS = {
  'add-open': openAdd,
  page: (b) => setPage(b.dataset.v),
  'opp-kind': (b) => { state.opp.kind = b.dataset.v; refilterOpps(); },
  'opp-vol': (b) => { state.opp.minVol = +b.dataset.v; refilterOpps(); },
  'opp-venue': (b) => { const v = state.opp.venues; v.has(b.dataset.v) ? v.delete(b.dataset.v) : v.add(b.dataset.v); refilterOpps(); },
  'opp-onlynew': () => { state.opp.onlyNew = !state.opp.onlyNew; refilterOpps(); },
  'opp-sort': (b) => { const o = state.opp.sort, k = b.dataset.v; o.dir = o.k === k ? -o.dir : k === 'base' ? 1 : -1; o.k = k; refilterOpps(); },
  'opp-row': (b) => selectOppRow(b.dataset.v),
  'opp-close': () => { state.opp.sel = null; renderOppTable(true); renderOppDrawer(); },
  'opp-quick': (b) => commitOpp(b.dataset.v, 'watch', true),
  'opp-commit': (b) => commitOpp(state.opp.sel, b.dataset.v, false),
  'opp-open': (b) => { state.page = 'watch'; doSelect(b.dataset.v); renderAll(); },
  palette: openPalette,
  theme: toggleTheme,
  demo: toggleDemo,
  unit: toggleUnit,
  filter: (b) => { state.filter = b.dataset.v; renderWatch(); },
  sort: () => { state.sort = state.sort === null ? 'desc' : state.sort === 'desc' ? 'asc' : null; renderWatch(); },
  ctx: (b) => { const r = b.getBoundingClientRect(); openCtx(spreadById(b.dataset.id), r.left, r.bottom + 2); },
  copy: () => { const s = current(); if (s) copyText(`${symOf(s.a)} ⇄ ${symOf(s.b)}`); },
  tf: (b) => { state.tf = b.dataset.v; state.hover = null; renderCenter(); },
  tab: (b) => setTab(b.dataset.v),
  'only-sel': () => { state.onlySel = !state.onlySel; renderTerminal(); },
  expand: (b, e) => { e.stopPropagation(); const id = b.dataset.id; state.expanded.has(id) ? state.expanded.delete(id) : state.expanded.add(id); renderTerminal(); },
  'pos-select': (b) => select(b.dataset.id),
  mv: (b) => setMview(b.dataset.v),
  'term-min': () => setTermMin(!state.termMin),
  'new-rule': startNewRule,
  'detail-close': () => closeDetail(),
  more: () => setDrawer(!state.drawer),
  'more-close': () => setDrawer(false),
  save: saveRule,
  revert: revertRule,
  basis: (b) => setBasis(b.dataset.v),
  speed: (b) => { state.draft.speed = b.dataset.v; renderRule(); },
  dseg: (b) => {
    const d = state.draft;
    d[b.dataset.f] = b.dataset.v;
    if (b.dataset.f === 'trig' && b.dataset.v === 'ladder' && !d.ladder.open.length && !d.ladder.close.length) {
      d.ladder.open.push({ th: d.entry, amt: Math.round(d.max / 2) }); /* 首档默认规模上限的一半，留出后续档位 */
      d.ladder.close.push({ th: d.exit, amt: 0 });
    }
    syncLadder(d);
    renderRule(); drawChart();
  },
  'lad-add': (b) => { state.draft.ladder[b.dataset.v].push({ th: null, amt: null }); renderRule(); },
  'lad-del': (b) => { const [side, i] = b.dataset.v.split('.'); state.draft.ladder[side].splice(+i, 1); syncLadder(state.draft); renderRule(); drawChart(); },
  'toggle-status': toggleStatus,
  rebalance: (b) => rebalance(b.dataset.v),
  'close-all': () => closeAll(),
  remove: () => removeSpread(),
  'goto-wallet': () => toast('原型：这里会跳转到「交易所 → 钱包」添加对应账户'),
  'layer-close': closeLayer,
  scrim: (b, e) => { if (e.target === b) closeLayer(); },
  'confirm-ok': () => { const fn = state.confirm?.onOk; closeLayer(); fn?.(); },
  'pal-run': (b) => runPal(+b.dataset.v),
  'add-slot': (b) => { state.add.active = b.dataset.v; renderAddParts(); $('#add-q').focus(); },
  'add-clear': (b, e) => { e.stopPropagation(); const k = b.dataset.v; state.add[k] = null; state.add.active = k; state.add.basisTouched = false; renderAddParts(); $('#add-q').focus(); },
  'add-swap': () => { const a = state.add; [a.A, a.B] = [a.B, a.A]; [a.q.A, a.q.B] = [a.q.B, a.q.A]; a.basisTouched = false; renderAddParts(); },
  'add-prod': (b) => { state.add.prod = b.dataset.v; renderAddParts(); },
  'add-pick': (b) => addPick(b.dataset.v),
  'add-basis': (b) => { state.add.basis = b.dataset.v; state.add.basisTouched = true; renderAddDecide(); },
  'add-commit': (b) => addCommit(b.dataset.v),
  'add-open-dup': (b) => { closeLayer(); select(b.dataset.v); },
  'ctx-rule': (b) => select(b.dataset.id, () => { const s = current(); if (!s.rule && !state.draft) startNewRule(); else { if (isMobile()) setMview('chart'); $('#f-entry')?.focus(); } }),
  'ctx-toggle': (b) => select(b.dataset.id, toggleStatus),
  'ctx-copy': (b) => { const s = spreadById(b.dataset.id); copyText(`${symOf(s.a)} ⇄ ${symOf(s.b)}`); },
  'ctx-close': (b) => select(b.dataset.id, () => closeAll()),
  'ctx-remove': (b) => select(b.dataset.id, () => removeSpread()),
};
function activate(e) {
  if (!e.target.closest('#ctx') && !e.target.closest('[data-act="ctx"]')) closeCtx();
  const b = e.target.closest('[data-act]');
  if (b && !b.disabled && !b.classList.contains('dis')) {
    const fn = ACTIONS[b.dataset.act];
    if (fn) {
      if (b.closest('#ctx')) closeCtx();
      fn(b, e);
      return;
    }
  }
  const row = e.target.closest('.wrow');
  if (row) select(row.dataset.id);
}
/* 每秒重绘的区域在按下时就响应，避免按下与抬起之间行被替换而丢失点击；键盘触发的 click（detail=0）照常处理。 */
const LIVE = '#watch-body, #otbody';
let downHandled = false;
document.addEventListener('pointerdown', (e) => {
  downHandled = state.pressActivate !== false && e.pointerType === 'mouse' && e.button === 0 && !!e.target.closest(LIVE) && !e.target.closest('#center');
  if (downHandled) activate(e);
});
document.addEventListener('click', (e) => {
  if (downHandled && e.detail !== 0) { downHandled = false; return; }
  activate(e);
});
document.addEventListener('contextmenu', (e) => {
  const row = e.target.closest('[data-spread]');
  if (!row) return;
  e.preventDefault();
  openCtx(spreadById(row.dataset.spread), e.clientX, e.clientY);
});
document.addEventListener('input', (e) => {
  const t = e.target;
  if (t.id === 'watch-q') { state.q = t.value; renderWatch(); return; }
  if (t.id === 'opp-q') { state.opp.q = t.value; refilterOpps(); return; }
  if (t.id === 'pal-q') { state.pal.q = t.value; state.pal.i = 0; renderPalList(); return; }
  if (t.id === 'add-q') { state.add.q[state.add.active] = t.value; renderAddParts(); return; }
  const f = t.dataset.f;
  if (f && state.draft && t.closest('#rulebar, #rdrawer')) {
    if (f.startsWith('ladder.')) { const [, side, i, k] = f.split('.'); state.draft.ladder[side][+i][k] = parseField(k === 'th' ? 'entry' : 'max', t.value.trim(), state.draft); syncLadder(state.draft); }
    else state.draft[f] = t.type === 'checkbox' ? t.checked : parseField(f, t.value.trim(), state.draft);
    if (f === 'adjOn') { renderRule(); return; }
    updateRuleState();
    drawChart();
  }
});
document.addEventListener('keydown', (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') { e.preventDefault(); state.layer === 'pal' ? closeLayer() : openPalette(); return; }
  if (e.key === 'Escape') { if ($('#ctx')) closeCtx(); else if (state.layer) closeLayer(); else if (state.drawer) setDrawer(false); return; }
  if (state.layer === 'pal') {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); state.pal.i += e.key === 'ArrowDown' ? 1 : -1; renderPalList(); }
    else if (e.key === 'Enter') { e.preventDefault(); runPal(state.pal.i); }
    return;
  }
  if (state.layer === 'add') {
    if (e.key === 'Enter' && e.target.id === 'add-q') { e.preventDefault(); const r = $('#add-results tr[data-act="add-pick"]:not(.dis)'); if (r) addPick(r.dataset.v); }
    else if (e.key === 'Enter' && e.target.matches('.slot')) { e.preventDefault(); e.target.click(); }
    return;
  }
  if (state.layer) return;
  if (e.target.matches('input, textarea')) { if (e.key === 'Enter' && e.target.closest('#rulebar, #rdrawer') && !$('#r-save')?.disabled) saveRule(); return; }
  if (e.metaKey || e.ctrlKey || e.altKey) return;
  if (e.key === '/') { e.preventDefault(); openPalette(); }
  else if (e.key === 'n' || e.key === 'N') { e.preventDefault(); openAdd(); }
  else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); moveSel(e.key === 'ArrowDown' ? 1 : -1); }
  else if (/^[1-6]$/.test(e.key)) setTab(TABS[+e.key - 1][0]);
});
window.addEventListener('resize', () => { closeCtx(); drawChart(); });

/* ---------- 分隔条：拖动调整并记住布局 ---------- */
function setVar(k, v) {
  document.documentElement.style.setProperty(k, `${v}px`);
  state.layout[k] = v;
}
$$('.splitter').forEach((sp) => sp.addEventListener('pointerdown', (e) => {
  e.preventDefault();
  sp.setPointerCapture(e.pointerId);
  sp.classList.add('drag');
  const kind = sp.dataset.split, ws = $('.workspace').getBoundingClientRect();
  const move = (ev) => {
    if (kind === 'watch') setVar('--watch-w', clamp(Math.round(ev.clientX - ws.left), 220, 460));
    else if (kind === 'detail') setVar('--detail-w', clamp(Math.round(ws.right - ev.clientX), 460, Math.round(ws.width - 320)));
    else if (kind === 'term') setVar('--term-h', clamp(Math.round($('#statusbar').getBoundingClientRect().top - ev.clientY), 110, Math.round(innerHeight * 0.6)));
  };
  const up = () => {
    sp.classList.remove('drag');
    sp.removeEventListener('pointermove', move);
    sp.removeEventListener('pointerup', up);
    localStorage.setItem(LAYOUT_KEY, JSON.stringify(state.layout));
  };
  sp.addEventListener('pointermove', move);
  sp.addEventListener('pointerup', up);
}));

/* ---------- 启动：等全部脚本加载完再渲染，方案 B 可在此之前替换渲染函数 ---------- */
document.addEventListener('DOMContentLoaded', function init() {
  document.documentElement.dataset.theme = document.body.dataset.fixedTheme || localStorage.getItem('ta-theme') || 'dark';
  for (const [k, v] of Object.entries(state.layout)) document.documentElement.style.setProperty(k, `${v}px`);
  Object.assign(state, demoData());
  state.opp.coins = genOpps();
  computeOpps(true);
  state.sel = 's1';
  state.draft = draftOf(current());
  renderAll();
  setInterval(tick, 1000);
});
