/* 设置页（各方案共用）：面向交易所的设置，不含单个价差（卡片）的交易设置——那些仍在价差详情的规则里。
   三栏：左侧竖排标签为「全部交易所」与每个交易所（已添加 / 未添加）；中间是我们自己的可改设置（账户名称与类型、密钥、
   产品是否允许交易、币名映射、移除账户；全部交易所页为账户表与全部平仓并重置）；右侧是从交易所读到的账户状态（连接、资金、持仓、
   交易所侧模式与费率），只读。全部为示意数据，不连接控制 API；修改后点“保存”只提示原型不保存。 */
'use strict';

/** 交易所支持的账户类型（与现有控制台的钱包类型一致）；不在表里的交易所只有标准账户。 */
const SET_KINDS = {
  binance: [['classic', '经典账户'], ['portfolio', '统一账户']],
  bitget: [['classic', '经典账户'], ['unified', '统一交易账户']],
  gate: [['classic', '经典账户'], ['unified', '统一账户']],
};
const SET_KIND_NOW = { binance: 'classic', bitget: 'classic', gate: 'unified' };
Object.assign(state, { setTab: 'overview', setDirty: false });

/* ---------- 由共用模拟数据推出每个交易所的产品、账户、持仓与连接状态 ---------- */
const venueProducts = (v) => [...new Set(CATALOG.filter((m) => m.venue === v).map((m) => m.product))];
const venueWallet = (v) => venueProducts(v).map((p) => WALLETS[`${v}:${p}`]).find(Boolean) || null;
/** 这个交易所上有仓位的价差腿。 */
function venueLegList(v) {
  const out = [];
  for (const s of state.spreads) if (s.pos) for (const k of ['a', 'b']) if (s[k].venue === v) out.push({ s, k, leg: s.pos[k] });
  return out;
}
const venueLegs = (v) => venueLegList(v).length;
const kindLabel = (v) => SET_KINDS[v]?.find(([k]) => k === SET_KIND_NOW[v])?.[1] || '标准账户';
function venueState(v) {
  if (!venueWallet(v)) return ['', '未添加'];
  return VENUES[v].lat == null ? ['err', `断开 ${state.gateDown}s`] : ['ok', `${VENUES[v].latNow ?? VENUES[v].lat}ms`];
}
const setOrder = () => ['overview', ...VENUE_ORDER.filter(venueWallet), ...VENUE_ORDER.filter((x) => !venueWallet(x))];

/* ---------- 小部件：一行一项，标签与说明在左，控件在右侧固定宽度的列里左对齐 ---------- */
const sItem = (label, desc, ctrl) => `<div class="sitem"><div class="sl"><b>${label}</b>${desc ? `<small>${desc}</small>` : ''}</div><div class="sc">${ctrl}</div></div>`;
const sGrp = (title, body, cls = '', side = '') => `<section class="sgrp ${cls}">${title ? `<h3><span>${title}</span>${side}</h3>` : ''}${body}</section>`;
const sInp = (val, unit = '', ph = '', type = 'text') => `<div class="inp"><input type="${type}" value="${esc(val)}" autocomplete="off" spellcheck="false" placeholder="${esc(ph)}"><span class="u">${unit}</span></div>`;
const sSeg = (items, cur) => `<div class="seg">${items.map(([k, l]) => `<button class="${cur === k ? 'on' : ''}" data-act="s-seg" data-v="${k}">${l}</button>`).join('')}</div>`;
const sTgl = (on, on1 = '开启', off1 = '关闭') => `<button class="tgl ${on ? 'on' : ''}" data-act="s-tgl" data-on="${on1}" data-off="${off1}" aria-pressed="${on}"><i></i>${on ? on1 : off1}</button>`;
const sRo = (v) => `<span class="ro-v">${v}</span>`;
const kindDesc = (v, extra = '') => `需与交易所里的设置一致${v === 'binance' ? '（统一账户即 Portfolio Margin）' : ''}${extra}`;
const kindCtrl = (v, cur) => (SET_KINDS[v] ? sSeg(SET_KINDS[v], cur) : sRo('标准账户'));
const feeCell = (v, p) => (FEES[v]?.[p] ? `${fmt(FEES[v][p][0], 3)}% / ${fmt(FEES[v][p][1], 3)}%` : '—');
const isPerpLike = (p) => p === 'perp' || p === 'delivery';

function mappingGrp(v) {
  const rows = CATALOG.filter((m) => m.venue === v && (m.mapped || m.unit > 1)).map((m) => `<tr><td>${PRODUCTS[m.product].name}</td><td class="num">${esc(m.symbol)}</td><td>${esc(m.base)}</td>
    <td class="num">${m.unit > 1 ? `1 单位 = ${fmt(m.unit, 0)} ${esc(m.base)}` : '1 : 1'}</td><td>${m.mapped ? '手动' : '自动识别'}</td><td class="r"><button class="btn ghost sm" data-act="s-proto">编辑</button></td></tr>`).join('');
  return sGrp('币名映射', rows
    ? `<table class="g"><thead><tr><th>产品</th><th>原生品种</th><th>映射为</th><th>数量换算</th><th>来源</th><th></th></tr></thead><tbody>${rows}</tbody></table>`
    : sItem('没有映射', '这个交易所的品种名与币名一致，数量按 1 : 1 计算', ''), '', '<button class="btn ghost sm" data-act="s-proto">+ 添加映射</button>');
}

/* ---------- 右栏：从交易所读到的账户状态，只读 ---------- */
const kv = (k, v, cls = '') => `<span class="k">${k}</span><span class="v ${cls}">${v}</span>`;
const sSec = (title, body, side = '') => `<section class="ssec"><div class="ssh"><span>${title}</span>${side}</div>${body}</section>`;
const sHead = (name, cls, txt) => `<div class="sshead"><b>${name}</b><span class="pill ${cls}" style="margin:0">${txt}</span></div>`;
function venueSide(v) {
  const name = VENUES[v].name, [cls, txt] = venueState(v), down = cls === 'err', lat = down ? '—' : txt.replace('ms', ' ms');
  const feed = kv('公共行情', down ? `断开 ${state.gateDown} 秒` : '正常', down ? 'down' : 'up');
  if (!venueWallet(v)) {
    return sHead(name, 'warn', '未添加账户')
      + sSec('连接', `<div class="skv">${feed}${kv('私有账户流', '未连接')}${kv('延迟', lat)}</div>`)
      + sSec('添加并验证后读取', '<div class="slist"><span>权益与保证金</span><span>持仓</span><span>持仓模式与保证金模式</span><span>挂单 / 吃单费率</span></div>');
  }
  const [e, u] = EQUITY[v] || [0, 0], legs = venueLegList(v);
  return sHead(name, cls, down ? '连接中断' : '已同步')
    + sSec('连接', `<div class="skv">${feed}${kv('私有账户流', down ? '断开' : '正常', down ? 'down' : 'up')}${kv('延迟', lat)}${kv('最后同步', down ? `${state.gateDown} 秒前` : `${hms(Date.now())} UTC`)}</div>`)
    + sSec('资金', `<div class="sbig">${fmt(e, 2)}<small> USDT</small></div><div class="skv">${kv('已用保证金', fmt(u, 0))}${kv('可用保证金', fmt(e - u, 0))}${kv('保证金使用率', `${fmt(u / e * 100, 1)}%`)}</div>`, '<small>账户快照</small>')
    + sSec('持仓', legs.length
      ? `<div class="slist">${legs.map(({ s, k, leg }) => `<span class="sl2"><span>${esc(labelOf(s))}</span><span class="legtag ${k}">${k.toUpperCase()}</span><span>${leg.side === 'long' ? '多' : '空'}</span><span class="num">${fmt(leg.qty, qtyDec(leg.qty))} ${esc(s[k].base)}</span></span>`).join('')}</div>`
      : '<div class="slist"><span>无持仓</span></div>', `<small>${legs.length} 条腿</small>`)
    + sSec('交易所侧设置', `<div class="skv">${kv('账户类型', kindLabel(v))}${kv('API 权限', '交易（不含提现）')}${kv('持仓模式', '单向持仓')}${kv('保证金模式', '全仓')}</div>`)
    + sSec('费率（挂单 / 吃单）', `<div class="skv">${venueProducts(v).map((p) => kv(PRODUCTS[p].name, feeCell(v, p))).join('')}</div>`, '<small>每小时刷新</small>');
}
function overviewSide() {
  const added = VENUE_ORDER.filter(venueWallet), down = added.filter((v) => VENUES[v].lat == null);
  const eq = added.reduce((n, v) => n + (EQUITY[v]?.[0] || 0), 0), used = added.reduce((n, v) => n + (EQUITY[v]?.[1] || 0), 0);
  const legs = added.reduce((n, v) => n + venueLegs(v), 0);
  return sHead('全部交易所', down.length ? 'err' : 'ok', down.length ? `${down.length} 个连接中断` : '全部已同步')
    + sSec('资金合计', `<div class="sbig">${fmt(eq, 2)}<small> USDT</small></div><div class="skv">${kv('已用保证金', fmt(used, 0))}${kv('可用保证金', fmt(eq - used, 0))}${kv('保证金使用率', `${fmt(used / eq * 100, 1)}%`)}</div>`)
    + sSec('账户', `<div class="skv">${kv('已添加', `${added.length} 个`)}${kv('未添加', `${VENUE_ORDER.length - added.length} 个`)}${kv('连接中断', down.length ? down.map((v) => VENUES[v].name).join('、') : '无', down.length ? 'down' : '')}</div>`)
    + sSec('持仓', `<div class="skv">${kv('持仓腿', `${legs} 条`)}${kv('有持仓的价差', `${state.spreads.filter((s) => s.pos).length} 组`)}</div>`);
}

/* ---------- 中栏：我们自己的可改设置 ---------- */
const SET_VIEWS = {
  overview: () => ({
    title: '交易所', desc: '管理交易所账户与账户级设置。每个价差的入场、出场、规模和杠杆在价差详情的规则里设置，不在这里。', noSave: true,
    action: `<button class="btn primary sm" data-act="s-tab" data-v="${VENUE_ORDER.find((v) => !venueWallet(v)) || 'overview'}">+ 添加账户</button>`,
    body: sGrp('', `<table class="g"><thead><tr><th>交易所</th><th>账户</th><th>账户类型</th><th>允许交易的产品</th><th class="r">权益 USDT</th><th class="r">持仓腿</th><th>状态</th></tr></thead><tbody>${VENUE_ORDER.map((v) => {
        const w = venueWallet(v), [cls, txt] = venueState(v);
        if (!w) return `<tr class="clk" data-act="s-tab" data-v="${v}"><td>${VENUES[v].name}</td><td colspan="5"><span class="warn">未添加账户，只能看行情，不能下单</span></td><td><button class="btn sm" data-act="s-tab" data-v="${v}">添加</button></td></tr>`;
        return `<tr class="clk" data-act="s-tab" data-v="${v}"><td>${VENUES[v].name}</td><td>${esc(w)}</td><td>${kindLabel(v)}</td><td>${venueProducts(v).filter((p) => WALLETS[`${v}:${p}`]).map((p) => PRODUCTS[p].name).join(' / ')}</td>
          <td class="r num">${fmt(EQUITY[v]?.[0], 2)}</td><td class="r num">${venueLegs(v) || '—'}</td><td class="${cls === 'err' ? 'down' : 'up'}">${cls === 'err' ? `连接中断 ${txt.replace('断开 ', '')}` : `已同步 ${txt}`}</td></tr>`;
      }).join('')}</tbody></table>`)
      + sGrp('危险操作', sItem('全部平仓并重置', '先停止所有自动下单，再按各交易所当前挂单、仓位与余额逐个只减仓清理；全部成功后清空交易状态并重启。账户与配置保留，规则全部停用。',
        '<button class="btn danger sm" data-act="s-reset">全部平仓并重置…</button>'), 'danger'),
  }),
  venue: (v) => {
    const w = venueWallet(v), name = VENUES[v].name, prods = venueProducts(v);
    const count = (p) => CATALOG.filter((m) => m.venue === v && m.product === p).length;
    if (!w) {
      return {
        title: `添加 ${name} 账户`, desc: '还没有添加账户：可以看这个交易所的行情，但不能在这里下单。', saveLabel: '验证并保存',
        body: sGrp('账户',
          sItem('账户名称', '在价差的两腿上显示，用来区分同一交易所的多个账户', sInp('', '', '例如 主账户'))
          + sItem('账户类型', kindDesc(v), kindCtrl(v, SET_KINDS[v]?.[0][0]))
          + sItem('API Key', '', sInp('', '', '粘贴 API Key'))
          + sItem('API Secret', '只在添加时输入一次，由服务端加密保存，之后页面不再显示', sInp('', '', '粘贴 API Secret', 'password'))
          + sItem('权限要求', '只开交易权限，不开提现权限；保存前先用只读接口验证', sRo('交易（不含提现）')))
          + sGrp('产品', prods.map((p) => sItem(PRODUCTS[p].name, `${count(p)} 个品种`, sTgl(true, '允许交易', '只看行情'))).join('')),
      };
    }
    const n = venueLegs(v);
    return {
      title: name, desc: `${esc(w)} · ${kindLabel(v)}`,
      body: sGrp('账户',
        sItem('账户名称', '在价差的两腿上显示', sInp(w))
        + sItem('账户类型', kindDesc(v, '；切换前先在交易所完成迁移'), kindCtrl(v, SET_KIND_NOW[v]))
        + sItem('API 密钥', '只在添加时输入一次，由服务端加密保存，页面不再显示', '<span class="pill ok" style="margin:0">已保存</span><button class="btn sm" data-act="s-proto">更换</button>'))
        + sGrp('产品', prods.map((p) => sItem(PRODUCTS[p].name, `${count(p)} 个品种${WALLETS[`${v}:${p}`] ? '' : ' · 账户未开通这个产品'}`,
          WALLETS[`${v}:${p}`] ? sTgl(true, '允许交易', '只看行情') : sRo('只看行情'))).join(''), '', '<small>只看行情的产品不会出现在添加价差的可交易腿里</small>')
        + mappingGrp(v)
        + sGrp('危险操作', sItem('移除账户', n ? `这个交易所上还有 ${n} 条持仓腿，先平仓后才能移除` : '移除后这个交易所只能看行情；历史订单与成交保留',
          `<button class="btn danger sm" data-act="s-proto" ${n ? 'disabled' : ''}>移除账户</button>`), 'danger'),
    };
  },
};

/* ---------- 渲染：切换标签时整页重建；右栏状态每秒原位刷新，中栏输入不会丢 ---------- */
function renderSettings() {
  const el = $('#spage');
  if (!el) return;
  const k = state.setTab, v = k === 'overview' ? SET_VIEWS.overview() : SET_VIEWS.venue(k);
  const tab = (id, label, n) => `<button class="stab ${k === id ? 'on' : ''}" role="tab" aria-selected="${k === id}" data-act="s-tab" data-v="${id}">${label}${n ? '<span class="n"></span>' : ''}</button>`;
  el.dataset.tab = k;
  state.setDirty = false;
  el.innerHTML = `<nav class="snav" role="tablist" aria-label="交易所" id="s-nav">${tab('overview', '全部交易所', true)}
      <h5>已添加</h5>${VENUE_ORDER.filter(venueWallet).map((x) => tab(x, VENUES[x].name, true)).join('')}
      <h5>未添加</h5>${VENUE_ORDER.filter((x) => !venueWallet(x)).map((x) => tab(x, VENUES[x].name, false)).join('')}</nav>
    <div class="sbody" role="tabpanel"><div class="scontent"><div class="shead"><div><h2>${v.title}</h2><p>${v.desc}</p></div>${v.action || ''}</div>${v.body}
      ${v.noSave ? '' : `<div class="sfoot"><span class="rstate" id="s-state">没有未保存的修改</span><button class="btn ghost sm" id="s-revert" data-act="s-revert" disabled>撤销</button><button class="btn primary sm" id="s-save" data-act="s-save" disabled>${v.saveLabel || '保存'}</button></div>`}</div></div>
    <aside class="sside" id="s-side" aria-label="账户状态"></aside>`;
  updateSettingsLive();
}
/** 每秒只改左侧标签上的延迟文字与右栏状态（右栏只读、没有按钮），不重建标签与中栏表单。 */
function updateSettingsLive() {
  if (state.page !== 'settings' || !$('#s-nav')) return;
  for (const n of $$('#s-nav .stab .n')) {
    const id = n.parentElement.dataset.v;
    if (id === 'overview') { n.textContent = VENUE_ORDER.filter(venueWallet).length; continue; }
    const [cls, txt] = venueState(id);
    n.className = `n ${cls}`;
    n.textContent = txt;
  }
  $('#s-side').innerHTML = state.setTab === 'overview' ? overviewSide() : venueSide(state.setTab);
}
function setDirty() {
  if (state.setDirty || !$('#s-save')) return;
  state.setDirty = true;
  $('#s-state').textContent = '有未保存的修改';
  $('#s-state').classList.add('dirty');
  $('#s-save').disabled = false;
  $('#s-revert').disabled = false;
}
function setSettingsTab(k) {
  if (k === state.setTab) return;
  const go = () => { state.setTab = k; renderSettings(); };
  if (state.setDirty) confirmDlg({ title: '放弃未保存的修改？', body: '这个交易所有未保存的修改，切换会丢弃这些修改。', ok: '放弃修改', danger: true, onOk: go });
  else go();
}
const sBaseStatus = renderStatus;
renderStatus = function renderStatusWithSettings() { sBaseStatus(); updateSettingsLive(); };
const sBaseAll = renderAll;
renderAll = function renderAllWithSettings() {
  sBaseAll();
  if (state.page === 'settings' && $('#spage')?.dataset.tab !== state.setTab) renderSettings();
};

Object.assign(ACTIONS, {
  's-tab': (b) => setSettingsTab(b.dataset.v),
  's-seg': (b) => { b.parentElement.querySelectorAll('button').forEach((x) => x.classList.toggle('on', x === b)); setDirty(); },
  's-tgl': (b) => { const on = !b.classList.contains('on'); b.classList.toggle('on', on); b.setAttribute('aria-pressed', on); b.lastChild.textContent = on ? b.dataset.on : b.dataset.off; setDirty(); },
  's-save': () => { toast('原型不连接控制 API，设置没有真正保存', 'ok'); renderSettings(); },
  's-revert': () => renderSettings(),
  's-proto': () => toast('原型不连接控制 API，这里只演示布局'),
  's-reset': () => confirmDlg({
    title: '全部平仓并重置？', danger: true, ok: '全部平仓并重置',
    body: '会先停止所有自动下单，再按各交易所当前的挂单、仓位与余额逐个只减仓清理。全部成功后清空交易状态并重启；账户与配置保留，所有规则停用。此操作不可撤销。',
    onOk: () => toast('原型不连接控制 API，没有执行任何操作'),
  }),
});
document.addEventListener('input', (e) => { if (e.target.closest?.('#spage .sc')) setDirty(); });
/* 设置页上 ↑ ↓ 切换交易所（光标不在输入框里时）；捕获阶段处理，避免同时切换自选里的价差 */
document.addEventListener('keydown', (e) => {
  if (state.page !== 'settings' || state.layer || (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') || e.target.matches?.('input, textarea')) return;
  e.preventDefault(); e.stopImmediatePropagation();
  const order = setOrder(), i = order.indexOf(state.setTab);
  setSettingsTab(order[clamp(i + (e.key === 'ArrowDown' ? 1 : -1), 0, order.length - 1)]);
}, true);
