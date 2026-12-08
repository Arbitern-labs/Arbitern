/* 方案 A2：在方案 A 的結構與交互之上換一套更柔和的交易終端外觀。
   負責：繁體中文顯示、價差頭部（兩腿選擇與關鍵數值）、兩腿行情表、四種圖表（歷史價差 / 開平倉價差 / 資金費率差 / 兩腿價格）、
   右側規則面板（每腿槓桿、入場 / 出場線、規模上限滑杆、執行選項、主按鈕與每腿保證金摘要）。
   沿用方案 A 的數據與操作，補充浮層、抽屜與捲動閱讀行為。 */
'use strict';

/* ---------- 繁體顯示：方案 A 的文案是簡體，這裡在寫入頁面前統一轉換（只轉顯示，不改數據） ---------- */
const A2_S = '状态与层选价图两终栏规则编辑单键运暂处断没订阅执错误动复显对准离线于场卖买来盘后间触发标驾驶舱监资费续减时该结仓还话开确认满条关组进竖为记当给计势个钟点虚画区墙筛异币内产义额换汇约种独账数钱统们机会择侧码设过识别预现货适览阈余档细号轴签实边纵挡锁范围写询绝强净类销录级连迟权户维证风险页并万较亿顺详见变钮闭检这里笔启屉样随创参补齐据历从删张题损继称归响杠达项读调涨请输须递弃丢经将拟临让击弹缀着获阶视宽叠浅悬转应绘脚载纯挂稳扫节钥许迁务无验贴';
const A2_T = '狀態與層選價圖兩終欄規則編輯單鍵運暫處斷沒訂閱執錯誤動復顯對準離線於場賣買來盤後間觸發標駕駛艙監資費續減時該結倉還話開確認滿條關組進豎為記當給計勢個鐘點虛畫區牆篩異幣內產義額換匯約種獨帳數錢統們機會擇側碼設過識別預現貨適覽閾餘檔細號軸籤實邊縱擋鎖範圍寫詢絕強淨類銷錄級連遲權戶維證風險頁並萬較億順詳見變鈕閉檢這裡筆啟屜樣隨創參補齊據歷從刪張題損繼稱歸響槓達項讀調漲請輸須遞棄丟經將擬臨讓擊彈綴著獲階視寬疊淺懸轉應繪腳載純掛穩掃節鑰許遷務無驗貼';
const A2_PHRASES = [['周期', '週期'], ['分钟', '分鐘'], ['复制', '複製'], ['标注', '標註'], ['坐标', '座標'], ['松开', '鬆開'], ['日志', '日誌'], ['杠杆', '槓桿'], ['合并', '合併'], ['布局', '佈局'], ['搜索', '搜尋'], ['信息', '訊息']];
const A2_MAP = new Map([...A2_S].map((c, i) => [c, [...A2_T][i]]));
const A2_HAN = /[一-鿿]/;
function a2tw(v) {
  if (typeof v !== 'string' || !A2_HAN.test(v)) return v;
  for (const [a, b] of A2_PHRASES) if (v.includes(a)) v = v.split(a).join(b);
  return v.replace(/[一-鿿]/g, (c) => A2_MAP.get(c) || c);
}
(function patchText() {
  const wrap = (proto, prop) => {
    const d = Object.getOwnPropertyDescriptor(proto, prop);
    Object.defineProperty(proto, prop, { ...d, set(v) { d.set.call(this, a2tw(v)); } });
  };
  wrap(Element.prototype, 'innerHTML');
  wrap(Node.prototype, 'textContent');
  wrap(HTMLInputElement.prototype, 'placeholder');
  const iah = Element.prototype.insertAdjacentHTML;
  Element.prototype.insertAdjacentHTML = function (pos, html) { return iah.call(this, pos, a2tw(html)); };
  const ft = CanvasRenderingContext2D.prototype.fillText;
  CanvasRenderingContext2D.prototype.fillText = function (t, ...r) { return ft.call(this, a2tw(t), ...r); };
})();

/* ---------- A2 自己的狀態與小工具 ---------- */
Object.assign(state, { ctab: 'spread' });
const A2_CTABS = [
  ['spread', '歷史價差', '兩腿中間價的價差走勢；虛線是入場線與出場線，可以直接拖動'],
  ['inout', '開平倉價差', '按可成交價計算：建倉看「A 賣一 / B 買一」，平倉看「A 買一 / B 賣一」，規則就是按這兩條線觸發'],
  ['funding', '資金費率差', '兩腿的資金費率（折算為 8 小時）與兩者之差；做空 B、做多 A 時差值為正表示淨收取'],
  ['legs', '兩腿價格', '兩條腿各自的中間價，左軸 A、右軸 B'],
  ['vol', '成交量', '兩腿每個週期的成交額（計價幣），看流動性隨時間的變化'],
];
const A2_PROD = { spot: '現貨', perp: '永續', delivery: '交割' };
const a2Leg = (m) => `${VENUES[m.venue].name} ${A2_PROD[m.product]}`;
const a2Fund = (m) => (m.product === 'perp' ? FUNDING[m.venue] : null);
const a2Per8 = (f) => (f ? (f[0] / f[1]) * 8 : null);
/** 自選列表裡的簡寫閾值：去掉正號與多餘的零。 */
const a2Short = (s, v) => (s.basis === 'ratio' ? `${+v.toFixed(2)}%` : state.unit === 'bp' ? `${+(v * 100).toFixed(1)}bp` : `${+v.toFixed(3)}%`);
const A2_COINS = new Set(['BTC', 'ETH', 'SOL', 'PEPE', 'DOGE', 'USDT', 'USDC']);
const a2Vb = (venue, cls = '', alt = '') => {
  const ext = venue === 'kraken' ? 'svg' : 'webp';
  return `<img class="vb ${cls}" src="assets/exchanges/${venue}.${ext}" alt="${esc(alt)}">`;
};
const a2Cav = (base) => A2_COINS.has(base)
  ? `<img class="cav" src="assets/coins/${base.toLowerCase()}.svg" alt="">`
  : `<span class="cav fallback" aria-hidden="true">${esc(base.slice(0, 4))}</span>`;
function a2PairIcon(s, cls = '') {
  const paired = s.basis === 'ratio' && s.a.base !== s.b.base;
  return `<span class="coin-stack ${cls}" aria-hidden="true">${a2Cav(s.a.base)}${paired ? a2Cav(s.b.base) : ''}</span>`;
}

const a2RenderStatusA = renderStatus;
/* ---------- 狀態欄右下：部署這台機器的 CPU、內存、磁盤（原型用模擬值，正式版讀後端的主機指標） ---------- */
const A2_HOST = { cores: 4, mem: 8, disk: 160, db: 11.4, cpu: 18, memUsed: 3.2, diskUsed: 61.5, at: 0 };
function a2HostTick() {
  const h = A2_HOST, now = Date.now();
  if (now - h.at < 900) return;
  h.at = now;
  h.cpu = clamp(h.cpu + (Math.random() - 0.5) * 9 + (16 - h.cpu) * 0.12, 4, 97);
  h.memUsed = clamp(h.memUsed + (Math.random() - 0.5) * 0.06, 2.6, h.mem);
  h.diskUsed = Math.min(h.disk, h.diskUsed + 0.0004);
}
function a2HostItem(label, pct, text, tip) {
  const lv = pct >= 90 ? 'err' : pct >= 75 ? 'warn' : '';
  return `<span class="a2-host ${lv}"><span data-tip="${tip}">${label}</span><span class="a2-hbar" aria-hidden="true"><i style="width:${clamp(pct, 0, 100).toFixed(0)}%"></i></span><span class="num">${text}</span></span>`;
}
function a2HostHTML() {
  a2HostTick();
  const h = A2_HOST, mp = (h.memUsed / h.mem) * 100, dp = (h.diskUsed / h.disk) * 100;
  return `<span class="a2-hosts" aria-label="部署機器資源">${a2HostItem('CPU', h.cpu, `${h.cpu.toFixed(0)}%`, `部署這台機器的 CPU 使用率\n${h.cores} 核 · 最近 1 秒平均\n超過 75% 標黃，超過 90% 標紅`)}${a2HostItem('內存', mp, `${h.memUsed.toFixed(1)}/${h.mem} GB`, `部署這台機器的內存\n已用 ${h.memUsed.toFixed(2)} GB / 共 ${h.mem} GB（${mp.toFixed(0)}%）`)}${a2HostItem('磁盤', dp, `${dp.toFixed(0)}%`, `部署這台機器的磁盤\n已用 ${h.diskUsed.toFixed(1)} GB / 共 ${h.disk} GB\n其中數據庫 ${h.db} GB；滿了以後行情與成交記錄無法寫入`)}</span><span class="sb-sep"></span>`;
}
renderStatus = function () {
  a2RenderStatusA();
  $$('#statusbar .vs').forEach((item, i) => {
    item.firstElementChild.insertAdjacentHTML('afterend', a2Vb(VENUE_ORDER[i], 'xs'));
    // 交易所名稱包一層，窄屏只留圖示與延遲，給右下角的機器資源讓位
    const name = [...item.childNodes].find((n) => n.nodeType === 3 && n.textContent.trim());
    if (name) name.replaceWith(Object.assign(document.createElement('span'), { className: 'vn', textContent: name.textContent }));
  });
  $('#statusbar .sb-right')?.insertAdjacentHTML('afterbegin', a2HostHTML());
};

const a2RenderAddPartsA = renderAddParts;
renderAddParts = function () {
  a2RenderAddPartsA();
  for (const row of $$('#add-results [data-act="add-pick"]')) {
    const m = M(row.dataset.v);
    row.cells[0].insertAdjacentHTML('afterbegin', a2Vb(m.venue, 'xs'));
    row.cells[3].insertAdjacentHTML('afterbegin', a2Cav(m.base));
    if (A2_COINS.has(m.quote)) row.cells[4].insertAdjacentHTML('afterbegin', a2Cav(m.quote));
  }
  for (const slot of $$('#add-slots .slot')) {
    const m = state.add[slot.dataset.v];
    if (m) slot.querySelector('.ss').insertAdjacentHTML('afterbegin', a2Vb(m.venue, 'xs'));
  }
};
/** 示意的持倉量與 24h 成交額（計價幣）：按標的規模 × 交易所流動性生成，固定不跳動。 */
const A2_SCALE = { BTC: 9.2e9, ETH: 4.1e9, SOL: 1.1e9, XAU: 2.3e8, CL: 8.6e7, PEPE: 3.2e8, DOGE: 6.4e8, SKHYNIX: 2.6e7 };
function a2Mkt(m) {
  const r = rng(hash(`mkt:${m.id}`)), scale = A2_SCALE[m.base] ?? 6e7;
  const liq = (VENUE_LIQ[m.venue] ?? 0.08) * (m.product === 'spot' ? 0.45 : m.product === 'delivery' ? 0.06 : 1);
  return { oi: m.product === 'spot' ? null : scale * liq * (0.6 + r() * 0.6), vol: scale * liq * (1.4 + r() * 1.8) };
}
/** 可用保證金（示意）：該腿交易所的權益減已用保證金。 */
const a2Avail = (m) => (EQUITY[m.venue] ? EQUITY[m.venue][0] - EQUITY[m.venue][1] : null);
/** 規模上限滑杆的基數：兩腿中可用保證金較小者 × 該腿槓桿（現貨按 1 倍）。 */
function a2Base(s, d) {
  const leg = (m, lev) => { const a = a2Avail(m); return a == null ? null : a * (isContract(m) ? Math.max(1, lev || 1) : 1); };
  const xs = [leg(s.a, d.levA), leg(s.b, d.levB)];
  return xs.some((x) => x == null) ? null : Math.min(...xs);
}
/** 資金費差（8 小時）：週期相同才相減；只有一腿是永續時取該腿（空 B 收取、多 A 支付）。與方案 A 的規則一致。 */
function a2Carry(s) {
  const fa = a2Fund(s.a), fb = a2Fund(s.b);
  if (fa && fb && fa[1] !== fb[1]) return { mixed: true };
  if (!fa && !fb) return null;
  return { v: (a2Per8(fb) ?? 0) - (a2Per8(fa) ?? 0) };
}

/* ---------- 自選列表行：幣標 + 狀態點、兩腿交易所圖示、價差 ---------- */
function rowHTML(s) {
  const st = statusOf(s), r = s.rule;
  const hitIn = r && openOf(s) > r.entry, hitOut = r && s.pos && closeOf(s) < r.exit;
  const stTxt = st === 'error' ? '<span class="wst err">需處理</span>'
    : st === 'stale' ? '<span class="wst warn">行情中斷</span>'
    : st === 'watch' ? '<span class="wst">只看行情</span>'
    : st === 'pause' ? '<span class="wst">暫停</span>' : '';
  const imb = s.imb && !s.err ? '<span class="wst warn">不平衡</span>' : '';
  return `<div class="wrow st-${st} ${s.id === state.sel ? 'sel' : ''}" data-id="${s.id}" data-spread="${s.id}" role="option" aria-selected="${s.id === state.sel}">
    <span class="wav">${a2PairIcon(s)}<span class="dot ${st}" data-tip="${STATUS_TIP[st]}"></span></span>
    <div style="min-width:0"><div class="wname"><span>${esc(labelOf(s))}</span>${s.basis === 'ratio' ? '<span class="tagm">比值</span>' : ''}${stTxt}${imb}</div>
    <div class="wlegs">${a2Vb(s.a.venue, 'xs', VENUES[s.a.venue].name)}${PRODUCTS[s.a.product].short}<span class="x">⇄</span>${a2Vb(s.b.venue, 'xs', VENUES[s.b.venue].name)}${PRODUCTS[s.b.product].short}${s.pos ? '<span class="wpos">持倉</span>' : ''}</div></div>
    <div class="wr num"><div class="wv ${hitIn ? 'hit' : hitOut ? 'hitx' : ''} ${s.flash || ''}" data-tip="${esc(midTip(s))}">${fmtVal(s, s.live)}</div><div class="v2" data-tip="${r ? '入場線 / 出場線' : '沒有規則'}">${r ? `${a2Short(s, r.entry)} / ${a2Short(s, r.exit)}` : '—'}</div></div>
    <button class="wmore" data-act="ctx" data-id="${s.id}" aria-label="更多操作">⋯</button></div>`;
}

/* ---------- 自選頂部匯總：全部價差的合計與最接近觸發，每秒只改數字 ---------- */
function a2WatchSummary() {
  const el = $('#a2-wsum');
  if (!el) return;
  const ss = state.spreads, fs = ss.map(posFacts).filter(Boolean);
  if (!ss.length) { el.hidden = true; return; }
  el.hidden = false;
  const sum = (k) => fs.reduce((t, f) => t + f[k], 0);
  const fund = ss.reduce((t, x) => t + (x.pos?.funding ?? 0), 0);
  const near = ss.filter((x) => x.rule?.status === 'running' && !x.err && !isStale(x)).sort((x, y) => triggerDist(x) - triggerDist(y))[0];
  const net = sum('net'), up = sum('upnl'), has = fs.length > 0;
  const nd = near ? triggerDist(near) : null;
  el.innerHTML = `<div class="ws-top">
      <div class="ws-m" data-tip="全部有持倉價差的本回合淨收益之和（價差盈虧 + 資金費 + 手續費）"><small>本回合合計</small><b class="num big ${has ? sign(net) : ''}">${has ? fmtS(net, 2) : '—'}</b></div>
      <div class="ws-m r" data-tip="全部持倉兩腿名義價值之和"><small>名義合計</small><b class="num">${has ? fmt(sum('notional'), 0) : '—'}</b></div></div>
    <div class="ws-sub"><span>${fs.length} 組持倉</span><span>浮盈 <b class="num ${sign(up)}">${has ? fmtS(up, 2) : '—'}</b></span><span>資金費 <b class="num ${sign(fund)}">${has ? fmtS(fund, 2) : '—'}</b></span></div>
    <button class="ws-near" data-act="a2-near" data-id="${near?.id ?? ''}" ${near ? '' : 'disabled'} data-tip="運行中的規則裡，可成交價差離觸發線最近的一組；點擊打開">${near
      ? `<span>最接近觸發</span><b>${esc(labelOf(near))}</b><span class="num ${nd <= 0 ? 'hit' : ''}">${nd <= 0 ? '已滿足' : `還差 ${distText(near, nd)}`}</span><i aria-hidden="true">›</i>`
      : '<span>最接近觸發</span><span class="mute">沒有運行中的規則</span>'}</button>`;
}
const a2RenderWatchA = renderWatch;
renderWatch = function () { a2RenderWatchA(); a2WatchSummary(); };

/* ---------- 中間：價差頭部 + 兩腿行情 + 圖表；右側：規則面板 ---------- */
function renderCenter() {
  const el = $('#center'), s = current();
  el.classList.toggle('a2-empty', !s);
  if (!state.spreads.length) {
    el.innerHTML = `<div class="cempty"><div class="glyph" aria-hidden="true"></div><div class="big">還沒有價差</div>
      
      <div style="display:flex;gap:8px;margin-top:8px"><button class="btn primary" data-act="add-open">+ 添加價差</button></div>
</div>`;
    return;
  }
  if (!s) {
    el.innerHTML = '<div class="cempty"><div class="big">選擇一個價差</div></div>';
    return;
  }
  const leg = (m, k) => `<div class="pleg ${k === 'a' ? 'long' : 'short'}" data-tip="${esc(legTip(m, k === 'a' ? 'A · 買入腿（建倉時買入）' : 'B · 賣出腿（建倉時賣出）'))}">
      ${a2Vb(m.venue, 'lg')}<div class="plt"><small><span class="side">${k === 'a' ? '買入 · 多' : '賣出 · 空'}</span></small><b>${esc(a2Leg(m))}</b><span class="psym num">${esc(m.symbol)}</span></div></div>`;
  el.innerHTML = `<div class="a2-main">
      <div class="card pcard">
        <div class="pairbar">
          <button class="pcoin" data-act="palette" data-tip="切換價差（⌘K）">${a2PairIcon(s, 'lg')}<span class="pname"><b>${esc(labelOf(s))}<span class="chev" aria-hidden="true">▾</span></b><span class="pbadges">${badges(s)}</span></span></button>
          <button class="btn ghost icon sm pcopy" data-act="copy" data-tip="複製品種代碼" aria-label="複製品種代碼"><svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="2"/><path d="M10.5 3.5v-.5a1.5 1.5 0 0 0-1.5-1.5H4A1.5 1.5 0 0 0 2.5 3v5A1.5 1.5 0 0 0 4 9.5h.5"/></svg></button>
          <div class="pquote" id="a2-quote"></div>
        </div>
        <div class="legs" id="legs"></div>
      </div>
      <div id="alerts" class="a2-alerts"></div>
      <div class="card ccard">
        <div class="chead2">
          <div class="ctabs" role="tablist" aria-label="圖表">${A2_CTABS.map(([k, l, tip]) => `<button class="ctab ${state.ctab === k ? 'on' : ''}" role="tab" aria-selected="${state.ctab === k}" data-act="ctab" data-v="${k}" data-tip="${esc(tip)}">${l}</button>`).join('')}</div>
          <div class="seg tfs" role="group" aria-label="週期">${TFS.map(([k]) => `<button class="${state.tf === k ? 'on' : ''}" data-act="tf" data-v="${k}">${k}</button>`).join('')}</div>
        </div>
        <div class="clegend" id="a2-legend"></div>
        <div class="chart-wrap" id="chart-wrap"><canvas id="chart" role="img" aria-label="價差圖表"></canvas><div class="xtip" id="xtip"></div></div>
      </div>
    </div>
    <aside class="a2-side" aria-label="策略規則">
      <div class="rpanel" id="rulebar"></div>
      <aside class="rdrawer" id="rdrawer" hidden role="dialog" aria-modal="true" aria-label="更多設置"></aside>
    </aside>`;
  bindChart();
  updateCenterLive();
  renderRule();
  drawChart();
}

/** 資金費差（每 8 小時，做多 A、做空 B）：原先單獨一個統計框，現併入持倉條。 */
function a2CarryHTML(s, inline = false) {
  const c = a2Carry(s);
  const v = !c ? '<b class="num mute">—</b>' : c.mixed ? '<b class="mute" data-tip="兩腿結算週期不同，不直接相減">週期不同</b>'
    : `<b class="num ${sign(c.v)}">${fmtS(c.v, 4)}%</b>`;
  const tip = '做多 A、做空 B 時每 8 小時的資金費差，正數表示淨收取';
  return inline ? `<span class="flat-carry" data-tip="${tip}">資金費差 · 8h ${v}</span>`
    : `<div class="position-metric position-carry" data-tip="${tip}"><small>資金費差 · 8h</small>${v}</div>`;
}

/** 頭部右側的實時報價：中位價差（大字）、可建倉 / 可平倉價差、距觸發。 */
function a2QuoteHTML(s) {
  const stale = isStale(s), r = s.rule, d = triggerDist(s);
  const tradable = s.pos ? closeOf(s) : openOf(s);
  const hit = r && (s.pos ? closeOf(s) < r.exit : openOf(s) > r.entry);
  const item = (label, val, tip, cls = '') => `<div class="pq ${cls}" data-tip="${esc(tip)}"><small>${label}</small><b class="num">${val}</b></div>`;
  return `${item(s.pos ? '可平倉價差' : '可建倉價差', `<span class="${stale ? 'mute' : hit ? (s.pos ? 'hitx' : 'hit') : ''}">${fmtVal(s, tradable)}</span>`,
      s.pos ? 'A 買一 / B 賣一：低於出場線時平倉' : 'A 賣一 / B 買一：高於入場線時建倉')}
    ${r ? item(s.pos ? '距出場' : '距入場', d <= 0 ? `<span class="${s.pos ? 'hitx' : 'hit'}">已滿足</span>` : distText(s, d), '按可成交價計算，與規則觸發一致') : ''}
    ${item('中位價差', `<span class="${stale ? 'mute' : ''}">${fmtVal(s, s.live)}</span>`, midTip(s), 'big')}`;
}
/** 盤口第一檔掛單額（示意，計價幣）：約為 24h 成交額的十萬分之一，每秒波動。 */
const a2Depth = (m) => a2Mkt(m).vol * 1e-5 * (0.4 + Math.random() * 1.2);
/** 兩腿行情表：買一 / 賣一（下方是第一檔掛單額）、資金費與倒數、24h 成交額（懸停看持倉量）。 */
function legsHTML(s) {
  const px = prices(s), q = quoteLabel(s), omax = s.rule?.omax;
  const row = (m, p, k) => {
    const legStale = VENUES[m.venue].lat == null, f = a2Fund(m), mk = a2Mkt(m);
    const src = `來源：${VENUES[m.venue].name} · ${legStale ? `最後收到 ${state.gateDown} 秒前` : `${hms(Date.now())} UTC`}`;
    const none = (t) => `<span class="mute" data-tip="${t}">—</span>`;
    const ftxt = m.product === 'spot' ? '現貨不收資金費' : '交割合約不收資金費';
    const side = (px1, label) => {
      const d = a2Depth(m), thin = omax != null && d < omax;
      return `<td class="r num" data-tip="${esc(`${src}\n${label}第一檔約 ${fmt(d, 0)} ${q}（${fmt(d / px1, qtyDec(d / px1))} ${m.base}）${thin ? `\n小於單筆上限 ${fmt(omax, 0)}，一批可能吃到第二檔` : ''}`)}"><span class="q2">${fmtPx(px1)}<small class="${thin ? 'warn' : 'mute'}">${fmtVol(d)}</small></span></td>`;
    };
    return `<tr class="${legStale ? 'stale' : ''}">
      <td><div class="qleg"><span class="side ${k === 'a' ? 'long' : 'short'}">${k === 'a' ? '多' : '空'}</span>${a2Vb(m.venue)}<span class="qn"><b>${esc(VENUES[m.venue].name)}</b><small>${A2_PROD[m.product]} · <span class="num">${esc(m.symbol)}</span>${m.mapped ? ' · 映射' : ''}${m.unit > 1 ? ` · ×${m.unit}` : ''}</small></span></div></td>
      ${side(p.bid, '買一')}${side(p.ask, '賣一')}
      <td class="r num">${f ? `<span class="q2" data-tip="每 ${f[1]} 小時結算一次&#10;折合 8h ${fmtS(a2Per8(f), 4)}% · 1h ${fmtS(f[0] / f[1], 4)}%"><span class="${sign(f[0])}">${fmtS(f[0], 4)}%</span><small class="mute">每 ${f[1]}h · ${countdown(nextSettle(f[1]))}</small></span>` : m.expiry ? `<span data-tip="交割合約到期日">到期 ${m.expiry.slice(5)}</span>` : none(ftxt)}</td>
      <td class="r num" data-tip="${mk.oi == null ? '現貨沒有持倉量' : `持倉量 ${fmtVol(mk.oi)}`}">${fmtVol(mk.vol)}</td></tr>`;
  };
  return `<table class="g qt"><thead><tr><th>腿 · 市場</th><th class="r" data-tip="下方小字：第一檔掛單額（${esc(q)}）">買一 · 掛單</th><th class="r" data-tip="下方小字：第一檔掛單額（${esc(q)}）">賣一 · 掛單</th><th class="r" data-tip="交易所每次結算收取的費率與距下次結算；懸停看折合 8h / 1h">資金費 · 倒數</th><th class="r" data-tip="懸停看持倉量">24h 成交額</th></tr></thead><tbody>${row(s.a, px.a, 'a')}${row(s.b, px.b, 'b')}</tbody></table>`;
}

function a2PositionHTML(s) {
  if (!s.rule && !s.pos) return `<span>只看行情</span>${a2CarryHTML(s, true)}`;
  if (!s.pos) {
    const distance = triggerDist(s);
    return `<span>未持倉</span><small>${distance > 0 ? `距入場 ${distText(s, distance)}` : '已達入場線'}</small>${a2CarryHTML(s, true)}`;
  }

  // 與底部持倉表的合計列使用相同的中間價、費用口徑與精度。
  const p = s.pos, px = prices(s);
  const unrealized = legPnl(p.a, px.a.mid) + legPnl(p.b, px.b.mid);
  const net = p.realized + unrealized + p.funding + p.fee;
  const notional = p.a.qty * px.a.mid + p.b.qty * px.b.mid;
  return `<div class="position-metric"><small>本回合淨收益</small><b class="num ${sign(net)}" data-position="net">${fmtS(net, 2)}</b></div>
    <div class="position-metric"><small>持倉名義</small><b class="num" data-position="notional">${fmt(notional, 2)} <span>USDT</span></b></div>
    <div class="position-metric position-breakdown"><small>未實現</small><b class="num ${sign(unrealized)}" data-position="unrealized">${fmtS(unrealized, 2)}</b></div>
    <div class="position-metric position-breakdown"><small>資金費</small><b class="num ${sign(p.funding)}" data-position="funding">${fmtS(p.funding, 2)}</b></div>
    ${a2CarryHTML(s)}`;
}

function updateCenterLive() {
  const s = current();
  if (!s || !$('#legs')) return;
  $('#legs').innerHTML = legsHTML(s);
  $('#a2-quote').innerHTML = a2QuoteHTML(s);
  a2Live(s);
}

/* ---------- 規則面板 ---------- */
function a2LevSelect(f, m, v) {
  if (!isContract(m)) return '<span data-tip="現貨不使用槓桿"><div class="inp ro sel2"><input value="現貨 · 1x" readonly tabindex="-1"></div></span>';
  const opts = [1, 2, 3, 5, 10, 15, 20];
  if (Number.isInteger(v) && !opts.includes(v)) opts.push(v), opts.sort((x, y) => x - y);
  return `<div class="inp sel2" id="box-${f}"><select data-f="${f}" aria-label="${m === current().a ? 'A' : 'B'} 腿槓桿">${opts.map((n) => `<option value="${n}" ${n === v ? 'selected' : ''}>${n}x 槓桿</option>`).join('')}</select></div>`;
}
function ruleBarHTML(s, d) {
  const ratio = d.basis === 'ratio', q = quoteLabel(s), ub = unitBtnHTML(d), base = a2Base(s, d);
  const legCol = (m, k) => `<div class="lc ${k === 'a' ? 'long' : 'short'}">
      <div class="lch"><span class="side">${k === 'a' ? '買入 · 多' : '賣出 · 空'}</span></div>
      <div class="lcn">${a2Vb(m.venue)}<b>${esc(VENUES[m.venue].name)}</b><span class="mute">${A2_PROD[m.product]}</span></div>
      ${a2LevSelect(k === 'a' ? 'levA' : 'levB', m, d[k === 'a' ? 'levA' : 'levB'])}</div>`;
  const pct = base ? clamp(Math.round((d.max / base) * 100), 0, 100) : 0;
  const r = s.rule;
  if (r && !state.draftNew && !state.a2Edit) return a2SummaryHTML(s, d);
  return `<div class="rp-head"><div class="rp-tt"><b>${r ? '編輯規則' : '策略規則'}</b><span class="rp-st" id="a2-stline"></span></div>${r ? toggleHTML(s) : '<span class="pill info" style="margin:0">新規則 · 未保存</span>'}</div>
    <div class="rp-body">
      <div class="rp-legs">${legCol(s.a, 'a')}${legCol(s.b, 'b')}</div>
      <div class="rp-grid">
        <div class="sf"><label>開平依據</label>${basisSegHTML(s, d)}</div>
        <div class="sf" data-tip="入場 / 出場線：價差越過一條線就開倉或平倉&#10;倉位梯度：按價差分檔開倉、分檔減倉（在「更多設置」裡編輯各檔）"><label>觸發方式</label>${dseg('trig', [['line', '兩條線'], ['ladder', '梯度']], d.trig)}</div>
      </div>
      ${ratio ? stripField({ label: '基準值 R', f: 'R', val: d.R, w: 0, tip: `當前比值 ${fmt(currentRatio(s), 4)}（A ÷ B）` }) : ''}
      ${d.trig === 'ladder' ? '<button class="btn sm" data-act="more" aria-haspopup="dialog">編輯梯度</button>' : `<div class="rp-grid">
        ${stripField({ label: ratio ? '入場偏離' : '入場線', f: 'entry', val: dispVal(d, d.entry), unitHTML: ub, w: 0, tip: `${ratio ? '偏離' : '可建倉價差（A 賣一 / B 買一）'}高於此值時建倉\n也可以在圖上直接拖動入場線` })}
        ${stripField({ label: ratio ? '出場偏離' : '出場線', f: 'exit', val: dispVal(d, d.exit), unitHTML: ub, w: 0, tip: `${ratio ? '偏離' : '可平倉價差（A 買一 / B 賣一）'}低於此值時平倉\n也可以在圖上直接拖動出場線` })}</div>`}
      <div class="sf"><label for="f-max" data-tip="每腿名義價值，只限制建倉">規模上限</label>
        <div class="inp" id="box-max"><input id="f-max" data-f="max" inputmode="decimal" autocomplete="off" value="${esc(d.max)}"><span class="u">${q}</span></div></div>
      ${base ? `<div class="pslider" data-tip="按兩腿中較小的可用保證金 × 槓桿計算，約 ${fmt(base, 0)} ${q}"><input type="range" id="a2-pct" min="0" max="100" step="1" value="${pct}" aria-label="規模上限佔可用保證金的比例" style="--p:${pct}%">
        <div class="pticks">${[0, 25, 50, 75, 100].map((p) => `<button data-act="a2-pct" data-v="${p}">${p}%</button>`).join('')}<span class="num" id="a2-pctv">${pct}%</span></div></div>` : '<div class="fhint">未讀到其中一腿的可用保證金，請直接填寫金額</div>'}
      <div class="sf" data-tip="每批按盤口深度與交易所最小額在此範圍內定量"><label>單筆金額</label><div class="pair2"><div class="inp" id="box-omin"><input data-f="omin" inputmode="decimal" autocomplete="off" value="${esc(d.omin)}"></div><span class="sep">–</span><div class="inp" id="box-omax"><input data-f="omax" inputmode="decimal" autocomplete="off" value="${esc(d.omax)}"><span class="u">${q}</span></div></div></div>
      <div class="rp-grid">
        <div class="sf" data-tip="標準：常規節奏&#10;快速：更積極地吃單&#10;穩健：更慢、更少滑點"><label>執行速度</label><div class="seg">${SPEEDS.map(([k, l]) => `<button class="${d.speed === k ? 'on' : ''}" data-act="speed" data-v="${k}">${l}</button>`).join('')}</div></div>
        ${stripField({ label: '滑點', f: 'slip', val: d.slip, unit: 'tick', w: 0, tip: 'IOC 限價相對盤口的偏移' })}
      </div>
      <div class="rp-checks">${dcheck('single', d.single, '單回合', '建倉並平倉一次後自動暫停')}${dcheck('reduceOnly', d.reduceOnly, '只減倉', '不再開新倉')}</div>
      <button class="rp-more" data-act="more" aria-expanded="${!!state.drawer}"><span>更多設置<span class="rb-n" id="r-more-n"></span></span><i aria-hidden="true">›</i></button>
      <div class="rp-margin" id="a2-margin"></div>
    </div>
    <div class="rp-foot">
      <button class="btn primary xl" data-act="save" id="r-save">${state.draftNew ? '創建規則' : '保存規則'}</button>
      <div class="rp-sub"><span class="rstate" id="r-state"></span><span class="rp-sub-r"><button class="btn ghost sm" data-act="revert" id="r-revert">${state.draftNew ? '取消' : '撤銷修改'}</button>${r ? '<button class="btn sm" data-act="a2-view" data-tip="回到策略摘要；未保存的修改會保留">完成</button>' : ''}</span></div>
    </div>`;
}

/* ---------- 策略摘要：點開價差時一眼看到這組策略的全部設置（含「更多設置」裡已啟用的項） ---------- */
const A2_SPEED = Object.fromEntries(SPEEDS);
const A2_DIFF_LABEL = { entry: '入場線', exit: '出場線', basis: '開平依據', trig: '觸發方式', R: '基準值', max: '規模上限', omin: '單筆金額', omax: '單筆金額',
  levA: 'A 腿槓桿', levB: 'B 腿槓桿', speed: '執行速度', slip: '滑點', single: '單回合', reduceOnly: '只減倉', stop: '止損', ladder: '倉位梯度' };
/** 已啟用的高級設置，逐項列出；默認值不顯示。 */
function a2Extras(s, d) {
  const v = (x) => fmtVal(s, x, d.basis), t = [];
  if (d.single) t.push(['單回合', '建倉並平倉一次後自動暫停']);
  if (d.reduceOnly) t.push(['只減倉', '不再開新倉']);
  if (d.disOpen) t.push(['禁開', '整組禁止開倉']);
  if (d.disClose) t.push(['禁清', '整組禁止清倉']);
  if (d.stop != null) t.push([`止損 ${v(d.stop)}`, '價差觸及此值時止損平倉']);
  if (d.vr != null && d.vr !== 1) t.push([`價值比例 ${d.vr}`, '兩腿名義價值之比']);
  if (d.regress != null) t.push([`迴歸比例 ${d.regress}`, '']);
  if (d.rateMul != null && d.rateMul !== 1) t.push([`顯示倍數 ×${d.rateMul}`, '']);
  if (d.mmrOpen > 0) t.push([`MMR ≥ ${d.mmrOpen}% 禁開`, '風控']);
  if (d.mmrReduce > 0) t.push([`MMR ≥ ${d.mmrReduce}% 強減`, '風控']);
  if (d.liqOpen > 0) t.push([`強平距 < ${d.liqOpen}% 禁開`, '風控']);
  if (d.liqReduce > 0) t.push([`強平距 < ${d.liqReduce}% 強減`, '風控']);
  if (d.ab && d.ab !== 'auto') t.push([`先下 ${d.ab.toUpperCase()} 腿`, '首腿偏好']);
  if (d.start) t.push([`${d.start} 開始`, '開始時間']);
  if (d.transfer && d.transfer !== 'none') t.push([`移倉 ${d.transfer === 'a2b' ? 'A → B' : 'B → A'}`, '']);
  if (d.noRevClose) t.push(['禁止反向平倉', '']);
  if (d.adjOn) t.push([`定時調倉${d.adjAt ? ` ${d.adjAt}` : ''}`, '']);
  if (d.alertPct != null || d.alertHi != null || d.alertLo != null) t.push(['價差提醒', [d.alertPct != null ? `漲跌 ${d.alertPct}%` : '', d.alertHi != null ? `高於 ${v(d.alertHi)}` : '', d.alertLo != null ? `低於 ${v(d.alertLo)}` : ''].filter(Boolean).join('　')]);
  if (d.name) t.push([`名稱：${d.name}`, '']);
  return t;
}
function a2SummaryHTML(s, d) {
  const saved = draftOf(s), q = quoteLabel(s), base = a2Base(s, d);
  const chg = (...ks) => ks.some((k) => JSON.stringify(d[k]) !== JSON.stringify(saved[k]));
  const was = (k, f) => (chg(k) ? `<s class="was">${f(saved[k])}</s>` : '');
  const v = (x) => fmtVal(s, x, d.basis), lad = d.trig === 'ladder';
  const lev = (m, k) => (isContract(m) ? `${d[k] ?? 1}x` : '現貨 1x');
  const row = (l, val, keys = [], tip = '') => `<div class="sm-r ${keys.length && chg(...keys) ? 'chg' : ''}" ${tip ? `data-tip="${esc(tip)}"` : ''}><span>${l}</span><span class="num">${val}</span></div>`;
  const ex = a2Extras(s, d);
  const diffs = [...new Set(Object.keys(A2_DIFF_LABEL).filter((k) => chg(k)).map((k) => A2_DIFF_LABEL[k]))];
  const other = Object.keys(d).some((k) => !(k in A2_DIFF_LABEL) && chg(k));
  return `<div class="rp-head"><div class="rp-tt"><b>策略規則</b><span class="rp-st" id="a2-stline"></span></div>${toggleHTML(s)}</div>
    <div class="rp-body sm-body">
      <div class="position-summary" id="a2-possum"><div class="pos-metrics" id="a2-position"></div><div class="pos-acts" id="a2-pos-acts"></div></div>
      <div class="sm-lines">
        <div class="sm-line en ${chg('entry') ? 'chg' : ''}" data-tip="${lad ? '首個開倉檔' : '可建倉價差（A 賣一 / B 買一）高於此值時建倉'}"><small>${lad ? '開倉首檔' : d.basis === 'ratio' ? '入場偏離' : '入場線'}</small><b class="num">${v(d.entry)}</b>${was('entry', v)}</div>
        <div class="sm-line ex ${chg('exit') ? 'chg' : ''}" data-tip="${lad ? '首個清倉檔' : '可平倉價差（A 買一 / B 賣一）低於此值時平倉'}"><small>${lad ? '清倉首檔' : d.basis === 'ratio' ? '出場偏離' : '出場線'}</small><b class="num">${v(d.exit)}</b>${was('exit', v)}</div>
      </div>
      <div class="sm-list">
        ${row('開平依據', `${d.basis === 'ratio' ? `比值 · R ${fmt(d.R, 4)}` : '差價'} · ${lad ? `梯度 ${d.ladder.open.length} 開 / ${d.ladder.close.length} 清` : '兩條線'}`, ['basis', 'trig', 'R', 'ladder'])}
        ${row('規模上限', `${fmt(d.max, 0)} ${q}${base ? `<span class="mute"> · 可用的 ${clamp(Math.round((d.max / base) * 100), 0, 999)}%</span>` : ''}`, ['max'], '每腿名義價值，只限制建倉')}
        ${row('單筆金額', `${fmt(d.omin, 0)} – ${fmt(d.omax, 0)} ${q}`, ['omin', 'omax'])}
        ${row('槓桿', `${a2Vb(s.a.venue, 'xs')}${lev(s.a, 'levA')}<span class="mute"> · </span>${a2Vb(s.b.venue, 'xs')}${lev(s.b, 'levB')}`, ['levA', 'levB'])}
        ${row('執行', `${A2_SPEED[d.speed] ?? d.speed} · 滑點 ${d.slip} tick`, ['speed', 'slip'])}
      </div>
      <div class="sm-tags">${ex.length ? ex.map(([l, tip]) => `<span class="sm-tag" ${tip ? `data-tip="${esc(tip)}"` : ''}>${esc(l)}</span>`).join('') : '<span class="mute">沒有啟用高級設置</span>'}</div>
      <div class="rp-margin" id="a2-margin"></div>
    </div>
    <div class="rp-foot sm-foot">
      <div class="sm-diff" ${diffs.length || other ? '' : 'hidden'}>未保存：${esc([...diffs, ...(other ? ['其他設置'] : [])].join('、'))}</div>
      <button class="btn primary xl" data-act="save" id="r-save">保存規則</button>
      <div class="rp-sub"><span class="rstate" id="r-state"></span><span class="rp-sub-r"><button class="btn ghost sm" data-act="revert" id="r-revert">撤銷修改</button><button class="btn sm" data-act="a2-edit">編輯規則</button></span></div>
      <span id="r-more-n" hidden></span>
    </div>`;
}
function watchBarHTML(s) {
  const missing = [s.a, s.b].filter((m) => !wallet(m));
  return `<div class="rp-head"><div class="rp-tt"><b>策略規則</b><span class="rp-st">只看行情，還沒有規則</span></div></div>
    <div class="rp-body rp-intro">
      <div class="position-summary" id="a2-possum"><div class="pos-metrics" id="a2-position"></div><div class="pos-acts" id="a2-pos-acts"></div></div>
      <div class="rp-steps">
        <div><i>1</i><span><b>設兩條線</b>價差升到入場線以上建倉，回落到出場線以下平倉。</span></div>
        <div><i>2</i><span><b>定規模</b>規模上限限制最多持有多少，單筆金額決定每批下多少。</span></div>
        <div><i>3</i><span><b>保存後啟用</b>新規則默認暫停，確認參數後再打開開關。</span></div>
      </div>
      ${missing.length ? `<div class="banner warn"><b>缺少錢包：</b>${missing.map(a2Leg).join('、')} 沒有可用錢包，添加後才能設置規則。<div class="acts"><button class="btn sm" data-act="goto-wallet">去添加錢包</button></div></div>` : ''}
      <div class="rp-margin" id="a2-margin"></div>
    </div>
    <div class="rp-foot">
      ${missing.length ? '' : '<button class="btn primary xl" data-act="new-rule">設置規則</button>'}
      <div class="rp-sub"><span data-tip="停止訂閱行情；歷史回合與成交保留"><button class="btn ghost sm" data-act="remove">從自選移除</button></span></div>
    </div>`;
}
/** 規則面板重繪時保留滾動位置，並補上每秒變化的部分。 */
const renderRuleA = renderRule;
renderRule = function () {
  const top = $('#rulebar .rp-body')?.scrollTop ?? 0;
  renderRuleA();
  const b = $('#rulebar .rp-body');
  if (b) b.scrollTop = top;
  const s = current();
  if (s) a2Live(s);
};
/** 沒有改動時底部只留一行「已保存」，有改動或錯誤時才出現大號保存按鈕。 */
const a2UpdateRuleStateA = updateRuleState;
updateRuleState = function () {
  a2UpdateRuleStateA();
  const foot = $('#rulebar .rp-foot'), save = $('#r-save');
  if (foot && save) foot.classList.toggle('clean', !state.draftNew && save.disabled && !$('#r-state')?.classList.contains('bad'));
};
/** 屏幕不高時圖表優先：用戶沒手動收起 / 展開過底部面板，就默認收起。 */
if (localStorage.getItem(`${LAYOUT_KEY}:term-min`) == null && innerHeight < 900) state.termMin = true;
/** 每秒刷新：一句話狀態、倉位操作與每腿保證金摘要。 */
function a2Live(s) {
  const st = $('#a2-stline');
  if (st && s.rule) { const [k, t] = stateLine(s); st.className = `rp-st ${k}`; st.textContent = t; }
  const pos = $('#a2-position');
  if (pos) { pos.innerHTML = a2PositionHTML(s); $('#a2-possum').classList.toggle('flat', !s.pos); }
  const acts = $('#a2-pos-acts');
  if (acts) {
    const html = a2ActsHTML(s);
    if (acts.dataset.h !== html) { acts.innerHTML = html; acts.dataset.h = html; }
  }
  const m = $('#a2-margin');
  if (m) m.innerHTML = a2MarginHTML(s);
}
/** 倉位操作放在持倉條右側，與規則表單分開，避免改參數時誤點。 */
function a2ActsHTML(s) {
  const r = s.rule;
  if (!r) return '';
  const oc = r.oneClick, ob = openBlock(s), canClose = s.pos && !s.closing;
  return `${oc ? '<button class="btn sm" data-act="a2-oc-restore" data-tip="恢復進入一鍵狀態前的入場 / 出場設置">恢復原設置</button>'
    : `<span data-tip="${esc(ob || '按單筆金額分批建倉，直到規模上限；每批都按正常流程確認')}"><button class="btn sm" data-act="a2-oc-open" ${ob ? 'disabled' : ''}>一鍵開倉</button></span>`}
    <span data-tip="${canClose ? '兩腿按已確認倉位分別只減倉' : s.closing ? '平倉已提交，等待確認' : '沒有已確認的持倉'}"><button class="btn danger sm" data-act="close-all" ${canClose ? '' : 'disabled'}>平倉</button></span>`;
}
function a2MarginHTML(s) {
  const px = prices(s);
  const row = (k) => {
    const m = s[k], P = s.pos?.[k], a = a2Avail(m), mid = px[k].mid, ld = P ? liqDist(P, mid) : null;
    const liqTip = P?.liq ? `強平價 ${fmtPx(P.liq)}` : m.product === 'spot' ? '現貨沒有強平價' : '沒有持倉';
    return `<div class="mrow"><span class="mch">${a2Vb(m.venue, 'xs')}<b>${esc(VENUES[m.venue].name)}</b>${wallet(m) ? `<span class="mute" data-tip="錢包">${esc(wallet(m))}</span>` : '<span class="warn">未添加錢包</span>'}</span>
      <span class="num" data-tip="可用保證金">${a == null ? '—' : fmt(a, 0)}</span>
      <span class="num" data-tip="${esc(liqTip)}">${ld == null ? '<span class="mute">—</span>' : `<span class="${ld < 20 ? 'warn' : ''}">${fmt(ld, 1)}%</span>`}</span></div>`;
  };
  return `<div class="mrow mh"><span>保證金 ${s.imb ? '<span class="pill warn">兩腿不平衡</span>' : s.pos ? '<span class="pill ok">兩腿平衡</span>' : ''}</span><span>可用</span><span>距強平</span></div>${row('a')}${row('b')}`;
}

/* ---------- 圖表 ---------- */
const A2_SERIES = new Map();
/** 每腿資金費率序列（按 8 小時折算，%）：圍繞當前費率均值回歸；末點等於當前值。 */
function a2FundSeries(s, k) {
  const f = a2Fund(s[k]);
  if (!f) return null;
  const key = `f|${s.id}|${k}|${state.tf}`;
  if (A2_SERIES.has(key)) return A2_SERIES.get(key);
  const r = rng(hash(key)), base = a2Per8(f), sd = Math.max(Math.abs(base) * 0.45, 0.004);
  let x = base + gauss(r) * sd;
  const out = [];
  for (let i = 0; i < 160; i++) { x += 0.05 * (base - x) + sd * 0.14 * gauss(r); out.push(x); }
  /* 資金費率變化緩慢：平滑三遍，再把末點對齊當前費率 */
  for (let pass = 0; pass < 3; pass++) { const c = out.slice(); for (let i = 1; i < 159; i++) out[i] = (c[i - 1] + c[i] * 2 + c[i + 1]) / 4; }
  const shift = base - out[159];
  for (let i = 0; i < 160; i++) out[i] += shift * (i / 159);
  A2_SERIES.set(key, out);
  return out;
}
/** 兩腿中間價序列：A 為隨機遊走，B 由 A 與同一時刻的價差反推，與價差圖一致。 */
function a2LegSeries(s) {
  const key = `p|${s.id}|${state.tf}`;
  let fac = A2_SERIES.get(key);
  if (!fac) {
    const r = rng(hash(key)), step = TFS.find((t) => t[0] === state.tf)[1], sd = 0.0006 * Math.sqrt(step / 60);
    fac = new Array(160); fac[159] = 1;
    for (let i = 158; i >= 0; i--) fac[i] = fac[i + 1] * (1 + gauss(r) * sd);
    A2_SERIES.set(key, fac);
  }
  const pts = series(s, state.tf);
  return pts.map((p, i) => {
    const aBase = s.aMid * fac[i];
    const bBase = s.basis === 'ratio' ? aBase / (s.R * (1 + p.x / 100)) : aBase * (BASE_PX[s.b.base] / BASE_PX[s.a.base]) * (1 + p.x / 100);
    return { a: aBase * s.a.unit, b: bBase * s.b.unit };
  });
}
function a2css() {
  const cs = getComputedStyle(document.documentElement), g = (n) => cs.getPropertyValue(n).trim();
  return { series: g('--series'), series2: g('--series-2'), fillTop: g('--series-fill'), entry: g('--entry'), exit: g('--exit'), grid: g('--grid'), text: g('--text'), text2: g('--text-2'), text3: g('--text-3'), bg: g('--bg'), panel: g('--panel'), zIn: g('--zone-entry'), zOut: g('--zone-exit'), up: g('--up'), down: g('--down'), legA: g('--leg-a'), legB: g('--leg-b'), font: g('--font-num') };
}
function a2Legend(items) {
  const el = $('#a2-legend');
  if (el) el.innerHTML = items.map(([cls, label, val, tip]) => `<span class="li" ${tip ? `data-tip="${esc(tip)}"` : ''}><i class="${cls}"></i>${label}${val != null ? ` <b class="num">${val}</b>` : ''}</span>`).join('');
}
/** 右側座標軸標籤：圓角小牌，按縱向位置排開互不遮擋。 */
function a2Tags(g, tags, x, top, bottom, C) {
  tags.forEach((t) => { t.y = clamp(t.y, top + 10, bottom - 10); });
  tags.sort((p, q) => p.y - q.y);
  for (let i = 1; i < tags.length; i++) tags[i].y = Math.max(tags[i].y, tags[i - 1].y + 22);
  const over = tags.length ? tags[tags.length - 1].y - (bottom - 10) : 0;
  if (over > 0) tags.forEach((t) => { t.y -= over; });
  g.font = `500 11px ${C.font}`; g.textAlign = 'left'; g.textBaseline = 'middle';
  const maxX = g.canvas.width / (window.devicePixelRatio || 1) - 2;
  for (const t of tags) {
    const w = g.measureText(t.text).width + 14, tx = Math.min(x, maxX - w);
    g.beginPath(); g.roundRect(tx, t.y - 10, w, 20, 6);
    g.fillStyle = t.filled ? t.color : C.panel; g.fill();
    if (!t.filled) { g.strokeStyle = t.color; g.lineWidth = 1; g.stroke(); }
    g.fillStyle = t.filled ? C.bg : t.color; g.fillText(t.text, tx + 7, t.y + 0.5);
  }
}
function a2XLabels(g, pts, X, y, pw, padL, C) {
  const step = TFS.find((t) => t[0] === state.tf)[1], n = pts.length, every = Math.ceil(n / Math.max(2, Math.floor(pw / 96)));
  g.font = `11px ${C.font}`; g.textBaseline = 'top'; g.textAlign = 'center'; g.fillStyle = C.text3;
  for (let i = n - 1; i >= 0; i -= every) { const x = X(i); if (x < padL + 24) break; g.fillText(step >= 86400 ? md(pts[i].t) : hm(pts[i].t), x, y); }
}
function a2Grid(g, ticks, Y, padL, pw, C, fmtTick, side) {
  g.font = `11px ${C.font}`; g.textBaseline = 'middle'; g.lineWidth = 1;
  for (const t of ticks) {
    const y = Math.round(Y(t)) + 0.5;
    g.strokeStyle = C.grid; g.setLineDash(Math.abs(t) < 1e-12 ? [] : [2, 4]);
    g.beginPath(); g.moveTo(padL, y); g.lineTo(padL + pw, y); g.stroke();
    g.setLineDash([]);
    g.fillStyle = C.text3;
    if (side === 'left') { g.textAlign = 'right'; g.fillText(fmtTick(t), padL - 8, y); } else { g.textAlign = 'left'; g.fillText(fmtTick(t), padL + pw + 8, y); }
  }
}
function a2Line(g, vals, X, Y, color, w, dash = []) {
  g.strokeStyle = color; g.lineWidth = w; g.lineJoin = 'round'; g.lineCap = 'round'; g.setLineDash(dash); g.beginPath();
  let started = false;
  vals.forEach((v, i) => { if (v == null) return; const x = X(i), y = Y(v); started ? g.lineTo(x, y) : g.moveTo(x, y); started = true; });
  g.stroke(); g.setLineDash([]);
}
function a2Area(g, vals, X, Y, bottom, C) {
  const grad = g.createLinearGradient(0, Y(Math.max(...vals)), 0, bottom);
  grad.addColorStop(0, C.fillTop); grad.addColorStop(1, 'rgba(0,0,0,0)');
  g.fillStyle = grad; g.beginPath(); g.moveTo(X(0), bottom);
  vals.forEach((v, i) => g.lineTo(X(i), Y(v)));
  g.lineTo(X(vals.length - 1), bottom); g.closePath(); g.fill();
}
function drawChart() {
  const cv = $('#chart');
  if (!cv) return;
  const wrap = cv.parentElement, W = wrap.clientWidth, H = wrap.clientHeight;
  if (W < 60 || H < 60) return;
  const dpr = window.devicePixelRatio || 1;
  if (cv.width !== Math.round(W * dpr) || cv.height !== Math.round(H * dpr)) { cv.width = Math.round(W * dpr); cv.height = Math.round(H * dpr); }
  const g = cv.getContext('2d');
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  g.clearRect(0, 0, W, H);
  const s = current();
  if (!s) return;
  const C = a2css();
  if (state.ctab === 'funding') a2DrawFunding(g, W, H, s, C);
  else if (state.ctab === 'legs') a2DrawLegs(g, W, H, s, C);
  else if (state.ctab === 'vol') a2DrawVol(g, W, H, s, C);
  else a2DrawSpread(g, W, H, s, C, state.ctab === 'inout');
}
/** 歷史價差 / 開平倉價差：琥珀色主線；入場 / 出場虛線與區域；建 / 平標記；入場 / 出場線可拖動（寫入規則草稿）。 */
function a2DrawSpread(g, W, H, s, C, inout) {
  const pts = series(s, state.tf), n = pts.length, rule = chartRule(s), stale = isStale(s);
  const lines = inout ? [pts.map((p) => p.x - s.h), pts.map((p) => p.x + s.h)] : [pts.map((p) => p.x)];
  const padL = 14, padR = 112, padT = 16, padB = 28, pw = W - padL - padR, ph = H - padT - padB;
  let lo = Infinity, hi = -Infinity;
  for (const L of lines) for (const v of L) { lo = Math.min(lo, v); hi = Math.max(hi, v); }
  if (rule) { lo = Math.min(lo, rule.exit, ...(rule.steps?.close ?? [])); hi = Math.max(hi, rule.entry, ...(rule.steps?.open ?? [])); }
  const span = hi - lo || 0.1;
  lo -= span * 0.12; hi += span * 0.12;
  if (state.dragLine) ({ lo, hi } = state.dragLine.lock);
  const X = (i) => padL + (i / (n - 1)) * pw, Y = (v) => padT + ((hi - v) / (hi - lo)) * ph;
  geom = { padL, pw, padT, ph, lo, hi, n, X, Y, pts, s, rule };
  if (rule) {
    const ye = clamp(Y(rule.entry), padT, padT + ph), yx = clamp(Y(rule.exit), padT, padT + ph);
    g.fillStyle = C.zIn; g.fillRect(padL, padT, pw, ye - padT);
    g.fillStyle = C.zOut; g.fillRect(padL, yx, pw, padT + ph - yx);
  }
  const { ticks, dec } = niceTicks(lo, hi, Math.max(3, Math.floor(ph / 54)));
  a2Grid(g, ticks, Y, padL, pw, C, (t) => `${fmtS(t, dec)}%`, 'right');
  a2XLabels(g, pts, X, padT + ph + 9, pw, padL, C);
  const main = stale ? C.text3 : C.series;
  if (!inout) a2Area(g, lines[0], X, Y, padT + ph, C);
  if (inout) a2Line(g, lines[1], X, Y, stale ? C.text3 : C.series2, 1.6);
  a2Line(g, lines[0], X, Y, main, 2);
  if (rule) {
    g.lineWidth = 1.2;
    for (const [v, col] of [[rule.entry, C.entry], [rule.exit, C.exit]]) { const y = Math.round(Y(v)) + 0.5; g.strokeStyle = col; g.setLineDash(rule.preview ? [2, 4] : [6, 5]); g.beginPath(); g.moveTo(padL, y); g.lineTo(padL + pw, y); g.stroke(); }
    if (rule.steps) {
      g.setLineDash([1, 4]); g.font = `10px ${C.font}`; g.textAlign = 'left'; g.textBaseline = 'bottom';
      for (const [list, col, k] of [[rule.steps.open, C.entry, '開'], [rule.steps.close, C.exit, '清']]) {
        list.forEach((v, i) => { const y = Math.round(Y(v)) + 0.5; g.strokeStyle = col; g.fillStyle = col; g.beginPath(); g.moveTo(padL, y); g.lineTo(padL + pw, y); g.stroke(); g.fillText(`${k}${i + 2}`, padL + 4, y - 2); });
      }
    }
    g.setLineDash([]);
    for (const f of fillsOf(s, pts, rule)) {
      const x = X(f.i), up = f.type === 'in', v = inout ? f.v : pts[f.i].x, y = Y(v), col = up ? C.entry : C.exit;
      const cy = up ? y + 16 : y - 16;
      g.strokeStyle = col; g.lineWidth = 1; g.beginPath(); g.moveTo(x, y); g.lineTo(x, cy); g.stroke();
      g.fillStyle = col; g.beginPath(); g.arc(x, cy, 8, 0, Math.PI * 2); g.fill();
      g.fillStyle = C.bg; g.font = `600 10px ${C.font}`; g.textAlign = 'center'; g.textBaseline = 'middle';
      g.fillText(up ? '建' : '平', x, cy + 0.5);
    }
  }
  const last = lines[0][n - 1];
  const tags = [{ y: Y(last), color: main, filled: true, text: `${fmtS(last, dec + 1)}%` }];
  if (inout) tags.push({ y: Y(lines[1][n - 1]), color: stale ? C.text3 : C.series2, filled: true, text: `${fmtS(lines[1][n - 1], dec + 1)}%` });
  if (rule) {
    tags.push({ y: Y(rule.entry), color: C.entry, filled: false, text: `${rule.preview ? '預覽 ' : ''}入 ${fmtS(rule.entry, dec + 1)}%` });
    tags.push({ y: Y(rule.exit), color: C.exit, filled: false, text: `${rule.preview ? '預覽 ' : ''}出 ${fmtS(rule.exit, dec + 1)}%` });
  }
  a2Tags(g, tags, padL + pw + 6, padT, padT + ph, C);
  a2Hover(g, X, padT, ph, C, (i) => lines.map((L, k) => [Y(L[i]), k ? C.series2 : main]));
  const lv = (v) => fmtVal(s, v);
  a2Legend([
    ...(inout ? [['sw am', '可建倉價差', null, 'A 賣一 / B 買一：高於入場線時建倉'], ['sw gy', '可平倉價差', null, 'A 買一 / B 賣一：低於出場線時平倉']]
      : [['sw am', '中位價差', null, '兩腿中間價的價差，只用於顯示；規則按可成交價觸發']]),
    ...(rule ? [['dash en', '入場線'], ['dash ex', '出場線'], ['dotm en', '建倉'], ['dotm ex', '平倉']] : [['', '<span class="mute">沒有規則：保存規則後顯示入場 / 出場線與成交標記</span>']]),
  ]);
}
/** 資金費率差：左軸為兩腿費率（虛點線），右軸為差值（琥珀主線）；週期不同的兩腿不相減。 */
function a2DrawFunding(g, W, H, s, C) {
  const fa = a2FundSeries(s, 'a'), fb = a2FundSeries(s, 'b'), pts = series(s, state.tf), n = pts.length;
  const padL = 70, padR = 96, padT = 16, padB = 28, pw = W - padL - padR, ph = H - padT - padB;
  const X = (i) => padL + (i / (n - 1)) * pw;
  geom = null;
  if (!fa && !fb) {
    g.fillStyle = C.text3; g.font = `13px ${C.font}`; g.textAlign = 'center'; g.textBaseline = 'middle';
    g.fillText('兩條腿都不是永續合約，沒有資金費', W / 2, H / 2);
    a2Legend([]);
    return;
  }
  const c = a2Carry(s), diff = c && !c.mixed ? pts.map((_, i) => (fb ? fb[i] : 0) - (fa ? fa[i] : 0)) : null;
  const legVals = [...(fa || []), ...(fb || [])];
  let lo = Math.min(...legVals), hi = Math.max(...legVals); const sp = hi - lo || 0.01; lo -= sp * 0.15; hi += sp * 0.15;
  const YL = (v) => padT + ((hi - v) / (hi - lo)) * ph;
  const { ticks, dec } = niceTicks(lo, hi, Math.max(3, Math.floor(ph / 54)));
  a2Grid(g, ticks, YL, padL, pw, C, (t) => `${fmtS(t, Math.max(dec, 3))}%`, 'left');
  a2XLabels(g, pts, X, padT + ph + 9, pw, padL, C);
  if (fa) a2Line(g, fa, X, YL, C.legA, 1.4, [1, 3]);
  if (fb) a2Line(g, fb, X, YL, C.legB, 1.4, [1, 3]);
  let YR = null;
  if (diff) {
    let dlo = Math.min(...diff), dhi = Math.max(...diff); const ds = dhi - dlo || 0.01; dlo -= ds * 0.15; dhi += ds * 0.15;
    YR = (v) => padT + ((dhi - v) / (dhi - dlo)) * ph;
    const rt = niceTicks(dlo, dhi, Math.max(3, Math.floor(ph / 54)));
    g.font = `11px ${C.font}`; g.textAlign = 'left'; g.textBaseline = 'middle'; g.fillStyle = C.text3;
    for (const t of rt.ticks) g.fillText(`${fmtS(t, Math.max(rt.dec, 3))}%`, padL + pw + 8, YR(t));
    a2Area(g, diff, X, YR, padT + ph, C);
    a2Line(g, diff, X, YR, C.series, 2);
  }
  const tags = [];
  if (diff) tags.push({ y: YR(diff[n - 1]), color: C.series, filled: true, text: `${fmtS(diff[n - 1], 4)}%` });
  a2Tags(g, tags, padL + pw + 6, padT, padT + ph, C);
  a2Hover(g, X, padT, ph, C, (i) => [...(fa ? [[YL(fa[i]), C.legA]] : []), ...(fb ? [[YL(fb[i]), C.legB]] : []), ...(diff ? [[YR(diff[i]), C.series]] : [])], (i) => `
    ${fa ? `<div class="r"><span>A ${esc(VENUES[s.a.venue].name)}</span><span class="num">${fmtS(fa[i], 4)}%</span></div>` : ''}
    ${fb ? `<div class="r"><span>B ${esc(VENUES[s.b.venue].name)}</span><span class="num">${fmtS(fb[i], 4)}%</span></div>` : ''}
    ${diff ? `<div class="r"><span>差值（B − A）</span><span class="num">${fmtS(diff[i], 4)}%</span></div>` : ''}<div class="mute" style="margin-top:2px">均按 8 小時折算</div>`);
  a2Legend([
    ...(diff ? [['sw am', '資金費率差 · 8h', `${fmtS(diff[n - 1], 4)}%`, '做空 B 收取、做多 A 支付；右軸']] : [['', '<span class="mute">兩腿結算週期不同，不直接相減</span>']]),
    ...(fa ? [['dot a', `A ${esc(VENUES[s.a.venue].name)}`, `${fmtS(fa[n - 1], 4)}%`]] : []),
    ...(fb ? [['dot b', `B ${esc(VENUES[s.b.venue].name)}`, `${fmtS(fb[n - 1], 4)}%`]] : []),
    ['', '<span class="mute">左軸 · 折算 8 小時</span>'],
  ]);
}
/** 兩腿價格：左軸 A、右軸 B。 */
function a2DrawLegs(g, W, H, s, C) {
  const L = a2LegSeries(s), pts = series(s, state.tf), n = L.length, stale = isStale(s);
  const padL = 84, padR = 96, padT = 16, padB = 28, pw = W - padL - padR, ph = H - padT - padB;
  const X = (i) => padL + (i / (n - 1)) * pw;
  geom = null;
  const rng2 = (k) => { let lo = Math.min(...L.map((p) => p[k])), hi = Math.max(...L.map((p) => p[k])); const sp = hi - lo || hi * 0.001; return [lo - sp * 0.12, hi + sp * 0.12]; };
  const [alo, ahi] = rng2('a'), [blo, bhi] = rng2('b');
  const YA = (v) => padT + ((ahi - v) / (ahi - alo)) * ph, YB = (v) => padT + ((bhi - v) / (bhi - blo)) * ph;
  const ta = niceTicks(alo, ahi, Math.max(3, Math.floor(ph / 54)));
  a2Grid(g, ta.ticks, YA, padL, pw, C, (t) => fmtPx(t), 'left');
  const tb = niceTicks(blo, bhi, Math.max(3, Math.floor(ph / 54)));
  g.font = `11px ${C.font}`; g.textAlign = 'left'; g.textBaseline = 'middle'; g.fillStyle = C.text3;
  for (const t of tb.ticks) g.fillText(fmtPx(t), padL + pw + 8, YB(t));
  a2XLabels(g, pts, X, padT + ph + 9, pw, padL, C);
  a2Line(g, L.map((p) => p.a), X, YA, stale ? C.text3 : C.legA, 1.6);
  a2Line(g, L.map((p) => p.b), X, YB, stale ? C.text3 : C.series, 1.8);
  a2Tags(g, [{ y: YB(L[n - 1].b), color: C.series, filled: true, text: fmtPx(L[n - 1].b) }], padL + pw + 6, padT, padT + ph, C);
  a2Hover(g, X, padT, ph, C, (i) => [[YA(L[i].a), C.legA], [YB(L[i].b), C.series]], (i) => `
    <div class="r"><span>A ${esc(a2Leg(s.a))}</span><span class="num">${fmtPx(L[i].a)}</span></div>
    <div class="r"><span>B ${esc(a2Leg(s.b))}</span><span class="num">${fmtPx(L[i].b)}</span></div>
    <div class="r"><span>中位價差</span><span class="num">${fmtVal(s, pts[i].x)}</span></div>`);
  a2Legend([['sw am', `B ${esc(a2Leg(s.b))}`, fmtPx(L[n - 1].b), '右軸'], ['sw ga', `A ${esc(a2Leg(s.a))}`, fmtPx(L[n - 1].a), '左軸']]);
}
/** 每腿每個週期的成交額（示意）：按 24h 成交額均分到週期，帶日內起伏與隨機波動；末根隨行情增長。 */
function a2VolSeries(s, k) {
  const m = s[k], key = `v|${m.id}|${state.tf}`;
  if (A2_SERIES.has(key)) return A2_SERIES.get(key);
  const r = rng(hash(key)), step = TFS.find((t) => t[0] === state.tf)[1], per = a2Mkt(m).vol * Math.min(step, 86400) / 86400;
  const pts = series(s, state.tf);
  const out = pts.map((p) => {
    const hr = new Date(p.t).getUTCHours(), wave = 0.75 + 0.5 * Math.sin(((hr - 8) / 24) * Math.PI * 2) ** 2;
    return per * wave * Math.exp(gauss(r) * 0.28 - 0.04);
  });
  A2_SERIES.set(key, out);
  return out;
}
/** 成交量：A / B 兩腿並排柱，左軸成交額（計價幣）。 */
function a2DrawVol(g, W, H, s, C) {
  const pts = series(s, state.tf), A = a2VolSeries(s, 'a'), B = a2VolSeries(s, 'b'), n = pts.length, stale = isStale(s);
  const padL = 84, padR = 24, padT = 16, padB = 28, pw = W - padL - padR, ph = H - padT - padB;
  const X = (i) => padL + ((i + 0.5) / n) * pw, bw = Math.max(1, (pw / n) * 0.36);
  geom = null;
  const hi = Math.max(...A, ...B) * 1.12, Y = (v) => padT + ((hi - v) / hi) * ph;
  const t = niceTicks(0, hi, Math.max(3, Math.floor(ph / 54)));
  a2Grid(g, t.ticks.filter((v) => v <= hi), Y, padL, pw, C, (v) => fmtVol(v), 'left');
  a2XLabels(g, pts, X, padT + ph + 9, pw, padL, C);
  const bars = (vals, dx, color) => { g.fillStyle = color; vals.forEach((v, i) => { const y = Y(v); g.fillRect(X(i) + dx - bw / 2, y, bw, padT + ph - y); }); };
  g.globalAlpha = stale ? 0.4 : 0.85;
  bars(A, -bw / 2, C.legA); bars(B, bw / 2, C.series);
  g.globalAlpha = 1;
  a2Hover(g, X, padT, ph, C, (i) => [[Y(A[i]), C.legA], [Y(B[i]), C.series]], (i) => `
    <div class="r"><span>A ${esc(a2Leg(s.a))}</span><span class="num">${fmtVol(A[i])}</span></div>
    <div class="r"><span>B ${esc(a2Leg(s.b))}</span><span class="num">${fmtVol(B[i])}</span></div>`);
  a2Legend([['sw ga', `A ${esc(a2Leg(s.a))} · 24h`, fmtVol(a2Mkt(s.a).vol)], ['sw am', `B ${esc(a2Leg(s.b))} · 24h`, fmtVol(a2Mkt(s.b).vol)],
    ['', `<span class="mute">每根 = ${state.tf} 成交額（${esc(quoteLabel(s))}）</span>`]]);
  /* 圖例第一項默認是琥珀色大字（當前價差），成交量圖裡兩腿同級 */
  const b0 = $('#a2-legend .li b');
  if (b0) b0.style.cssText = 'color:var(--text);font-size:inherit';
}
/** 懸停：豎線 + 各序列上的圓點；提示內容由各圖提供。 */
let a2HoverTip = null;
function a2Hover(g, X, padT, ph, C, dots, tip) {
  a2HoverTip = tip || null;
  if (state.hover == null) return;
  const i = state.hover, x = Math.round(X(i)) + 0.5;
  g.strokeStyle = C.text3; g.setLineDash([3, 3]); g.lineWidth = 1; g.beginPath(); g.moveTo(x, padT); g.lineTo(x, padT + ph); g.stroke(); g.setLineDash([]);
  for (const [y, col] of dots(i)) { g.fillStyle = col; g.strokeStyle = C.panel; g.lineWidth = 2; g.beginPath(); g.arc(x, y, 3.5, 0, Math.PI * 2); g.fill(); g.stroke(); }
}
/** 與方案 A 相同的拖線與懸停行為；資金費與兩腿價格圖只有懸停。 */
function bindChart() {
  const cv = $('#chart'), wrap = $('#chart-wrap');
  chartRO?.disconnect();
  chartRO = new ResizeObserver(() => drawChart());
  chartRO.observe(wrap);
  const lineAt = (y) => {
    if (!geom?.rule || !state.draft) return null;
    for (const f of ['entry', 'exit']) if (Math.abs(geom.Y(geom.rule[f]) - y) <= 6) return f;
    return null;
  };
  const tipEl = () => $('#xtip');
  const place = (e) => {
    const t = tipEl();
    const content = document.createElement('div');
    content.className = 'a2-tip-body';
    content.append(...t.childNodes);
    t.append(content);
    a2ShowTip(t, a2Point(e.clientX, e.clientY));
  };
  cv.addEventListener('pointerdown', (e) => {
    const rect = cv.getBoundingClientRect(), f = lineAt(e.clientY - rect.top);
    if (!f) return;
    e.preventDefault();
    cv.setPointerCapture(e.pointerId);
    state.dragLine = { f, lock: { lo: geom.lo, hi: geom.hi } };
  });
  const endDrag = () => { if (!state.dragLine) return; state.dragLine = null; cv.style.cursor = ''; hideXtip(); };
  cv.addEventListener('pointerup', endDrag);
  cv.addEventListener('pointercancel', endDrag);
  const showChartPoint = (e) => {
    const rect = cv.getBoundingClientRect(), x = e.clientX - rect.left, y = e.clientY - rect.top, s = current();
    if (!s) return;
    if (state.dragLine && geom) {
      const { f, lock } = state.dragLine, d = state.draft;
      d[f] = Math.round((lock.hi - ((y - geom.padT) / geom.ph) * (lock.hi - lock.lo)) / 0.005) * 0.005;
      if (d.trig === 'ladder') { const st = d.ladder[f === 'entry' ? 'open' : 'close'][0]; if (st) st.th = d[f]; }
      const inp = $(`#f-${f}`);
      if (inp) inp.value = dispVal(d, d[f]);
      if (inp) updateRuleState(); else renderRule(); /* 摘要模式下直接重繪摘要，改動立即可見 */
      drawChart(); a2Live(s);
      const t = tipEl();
      t.innerHTML = `<div class="r"><span class="${f === 'entry' ? 'acc2' : 'exi2'}">${f === 'entry' ? '入場線' : '出場線'}</span><span class="num">${fmtVal(s, d[f])}</span></div><div class="mute" style="margin-top:2px">鬆開後點「保存規則」生效</div>`;
      t.style.display = 'block'; place(e);
      return;
    }
    cv.style.cursor = lineAt(y) ? 'ns-resize' : '';
    const padL = geom?.padL ?? (state.ctab === 'legs' ? 84 : 70), padR = geom ? 112 : 96, pw = rect.width - padL - padR, n = 160;
    const i = Math.round(((x - padL) / pw) * (n - 1));
    if (i < 0 || i >= n || x > padL + pw) { hideXtip(); return; }
    state.hover = i;
    drawChart();
    const p = series(s, state.tf)[i], t = tipEl();
    let body = a2HoverTip ? a2HoverTip(i) : '';
    if (!body) {
      const rule = chartRule(s), f = rule && fillsOf(s, series(s, state.tf), rule).find((z) => z.i === i);
      body = state.ctab === 'inout'
        ? `<div class="r"><span>可建倉</span><span class="num">${fmtVal(s, p.x - s.h)}</span></div><div class="r"><span>可平倉</span><span class="num">${fmtVal(s, p.x + s.h)}</span></div>`
        : `<div class="r"><span>中位價差</span><span class="num">${fmtVal(s, p.x)}</span></div>`;
      if (f) body += `<div class="r" style="margin-top:3px"><span class="${f.type === 'in' ? 'acc2' : 'exi2'}">${f.type === 'in' ? '建倉' : '平倉'}</span><span class="num">${f.type === 'in' ? '入場' : '出場'} ${fmtVal(s, f.v)}</span></div>`;
    }
    t.innerHTML = `<div class="mute num" style="margin-bottom:4px">${md(p.t)} ${hm(p.t)} UTC</div>${body}`;
    t.style.display = 'block'; place(e);
  };
  cv.addEventListener('pointermove', showChartPoint);
  cv.addEventListener('pointerup', (e) => {
    if (e.pointerType === 'touch') showChartPoint(e);
  });
  cv.addEventListener('pointerleave', (e) => {
    if (!state.dragLine && e.pointerType !== 'touch') hideXtip();
  });
}

/* ---------- 交互：圖表標籤、週期、規模滑杆、一鍵開倉；兩處同名輸入框保持同步 ---------- */
Object.assign(ACTIONS, {
  ctab: (b) => { state.ctab = b.dataset.v; state.hover = null; $$('.ctab').forEach((x) => { const on = x.dataset.v === state.ctab; x.classList.toggle('on', on); x.setAttribute('aria-selected', String(on)); }); drawChart(); },
  tf: (b) => { state.tf = b.dataset.v; state.hover = null; $$('.tfs button').forEach((x) => x.classList.toggle('on', x.dataset.v === state.tf)); drawChart(); },
  more: (b) => setDrawer(!state.drawer, b),
  'a2-pct': (b) => { a2SetPct(+b.dataset.v); a2DismissTip(b); },
  'a2-oc-open': () => {
    const s = current();
    if (!s?.rule) return;
    confirmDlg({
      title: '一鍵開倉？', ok: '開始分批開倉',
      body: `${labelOf(s)} 將按單筆金額 ${fmt(s.rule.omin, 0)} ${quoteLabel(s)} 一批、A 買 B 賣，分批開到規模上限 ${fmt(s.rule.max, 0)}。每批都按正常流程等待兩腿成交確認，可隨時「恢復原設置」。`,
      onOk: () => oneClick(s, 'open'),
    });
  },
  'a2-oc-restore': () => ocRestore(current()),
  'a2-edit': () => { state.a2Edit = true; renderRule(); $('#f-entry')?.focus(); },
  'a2-view': () => { state.a2Edit = false; setDrawer(false); renderRule(); },
  'a2-near': (b) => { if (b.dataset.id) select(b.dataset.id); },
  'ctx-rule': (b) => select(b.dataset.id, () => {
    const s = current();
    if (!s.rule && !state.draft) { startNewRule(); return; }
    state.a2Edit = true; renderRule();
    if (isMobile()) setMview('chart');
    $('#f-entry')?.focus();
  }),
});
const a2DoSelectA = doSelect;
doSelect = function (id) { state.a2Edit = false; a2DoSelectA(id); };
const a2SaveRuleA = saveRule;
saveRule = function () {
  a2SaveRuleA();
  if (!state.draftNew && !isDirty() && state.a2Edit) { state.a2Edit = false; setDrawer(false); renderRule(); }
};
ACTIONS.save = saveRule;
function a2SetPct(p) {
  const s = current(), d = state.draft, base = s && d ? a2Base(s, d) : null;
  if (!base) return;
  d.max = Math.max(0, Math.round((base * p) / 100 / 100) * 100);
  const inp = $('#f-max');
  if (inp) inp.value = String(d.max);
  a2SyncSlider();
  updateRuleState();
}
function a2SyncSlider() {
  const s = current(), d = state.draft, sl = $('#a2-pct');
  if (!s || !d || !sl) return;
  const base = a2Base(s, d), p = base && isFinite(d.max) ? clamp(Math.round((d.max / base) * 100), 0, 100) : 0;
  sl.value = String(p); sl.style.setProperty('--p', `${p}%`);
  const v = $('#a2-pctv');
  if (v) v.textContent = `${p}%`;
}
document.addEventListener('input', (e) => {
  const t = e.target;
  if (t.id === 'a2-pct') { a2SetPct(+t.value); return; }
  const f = t.dataset?.f;
  if (!f || !state.draft || !t.closest('#rulebar, #rdrawer')) return;
  /* 規則面板與「更多設置」裡同名的字段（槓桿、滑點、單回合、只減倉）保持一致 */
  for (const o of $$(`#rulebar [data-f="${f}"], #rdrawer [data-f="${f}"]`)) {
    if (o === t) continue;
    if (o.type === 'checkbox') o.checked = t.checked; else o.value = t.value;
  }
  if (f === 'max' || f === 'levA' || f === 'levB') a2SyncSlider();
  if (f === 'entry' || f === 'exit') a2Live(current());
});

/* ---------- 浮層共用可用區域與定位 ---------- */
const A2_BARS = '.topbar, .statusbar, .mnav';
const a2Mobile = matchMedia('(max-width: 860px)');
const a2Point = (x, y) => ({ left: x, right: x, top: y, bottom: y, width: 0, height: 0 });
function a2Bounds() {
  const view = window.visualViewport;
  const left = view?.offsetLeft ?? 0, top = view?.offsetTop ?? 0;
  const width = view?.width ?? innerWidth, height = view?.height ?? innerHeight;
  const bars = [...$$(A2_BARS)].filter((bar) => bar.getClientRects().length).map((bar) => bar.getBoundingClientRect());
  return {
    left: left + 8, right: left + width - 8,
    top: Math.max(top, ...bars.filter((r) => r.top < top + height / 2).map((r) => r.bottom)) + 8,
    bottom: Math.min(top + height, ...bars.filter((r) => r.top >= top + height / 2).map((r) => r.top)) - 8,
  };
}

const A2_ACTIONS_AND_BARS = `${A2_BARS}, .btn.primary, [data-act="a2-oc-open"], [data-act="close-all"],
  .rp-foot, .rfoot, .mhead, .mfoot, .pfoot, .sfoot, .rdrawer .ph, .odrawer > .ph, .odrawer > .rsec,
  .tbar, .otool, .a2-progress, th`;
const A2_AVOID = `${A2_ACTIONS_AND_BARS}, button, input, select, textarea, a[href], [role="tab"]`;
const a2Intersects = (a, b) => a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
const a2RectArea = (r) => (r.right - r.left) * (r.bottom - r.top);

function a2AvoidRects(el, avoid, area) {
  return [...$$(avoid)].flatMap((node) => {
    if (node.contains(el) || el.contains(node) || !node.getClientRects().length) return [];
    if (node.closest('[inert]') && !node.matches(A2_ACTIONS_AND_BARS)) return [];
    let { left, right, top, bottom } = node.getBoundingClientRect();
    for (let parent = node.parentElement; parent && parent !== document.body; parent = parent.parentElement) {
      const { overflowX, overflowY } = getComputedStyle(parent);
      if (overflowX === 'visible' && overflowY === 'visible') continue;
      const r = parent.getBoundingClientRect();
      if (overflowX !== 'visible') { left = Math.max(left, r.left); right = Math.min(right, r.right); }
      if (overflowY !== 'visible') { top = Math.max(top, r.top); bottom = Math.min(bottom, r.bottom); }
    }
    if (left >= right || top >= bottom) return [];
    const r = { left: left - 6, right: right + 6, top: top - 6, bottom: bottom + 6 };
    return a2Intersects(r, area) ? [r] : [];
  });
}

function a2FreeRects(area, obstacles) {
  let rooms = [area];
  for (const r of obstacles) {
    rooms = rooms.flatMap((box) => a2Intersects(box, r) ? [
      { ...box, right: r.left }, { ...box, left: r.right },
      { ...box, bottom: r.top }, { ...box, top: r.bottom },
    ].filter((part) => part.right - part.left >= 24 && part.bottom - part.top >= 24) : [box]);
    rooms = rooms.filter((box, i) => !rooms.some((other, j) => i !== j
      && other.left <= box.left && other.right >= box.right && other.top <= box.top && other.bottom >= box.bottom
      && (j < i || a2RectArea(other) > a2RectArea(box))));
  }
  return rooms;
}

function a2Place(el, { anchor, arrow = false, dock = 'center', area = a2Bounds(), avoid } = {}) {
  el.classList.add('a2-float');
  el.style.visibility = '';
  const measure = (box) => {
    const width = Math.max(0, box.right - box.left), height = Math.max(0, box.bottom - box.top);
    el.style.maxWidth = `${width}px`;
    el.style.setProperty('--a2-float-width', `${width}px`);
    el.style.maxHeight = `${height}px`;
    if (arrow) {
      const style = getComputedStyle(el);
      const edge = (side) => parseFloat(style[`padding${side}`]) + parseFloat(style[`border${side}Width`]);
      el.style.setProperty('--tip-height', `${Math.max(0, height - edge('Top') - edge('Bottom'))}px`);
      el.style.setProperty('--tip-width', `${Math.max(0, Math.min(width, 320) - edge('Left') - edge('Right'))}px`);
    }
    return el.getBoundingClientRect();
  };
  const obstacles = avoid ? a2AvoidRects(el, avoid, area) : [];
  const cx = anchor && (anchor.left + anchor.right) / 2, cy = anchor && (anchor.top + anchor.bottom) / 2;
  const gap = arrow ? 10 : 6;
  const directions = anchor ? {
    s: { ...area, top: Math.max(area.top, anchor.bottom + gap) },
    n: { ...area, bottom: Math.min(area.bottom, anchor.top - gap) },
    e: { ...area, left: Math.max(area.left, anchor.right + gap) },
    w: { ...area, right: Math.min(area.right, anchor.left - gap) },
  } : { '': area };
  const candidates = (box, side, w, h) => {
    const { left, right, top, bottom } = box;
    const x = dock === 'right' || dock === 'toast' ? right - w : (left + right - w) / 2;
    const y = dock === 'bottom' || dock === 'toast' ? bottom - h : (top + bottom - h) / 2;
    if (!side) return [['', x, y]];
    if (side === 'e' || side === 'w') return [[side, side === 'e' ? left : right - w, cy - h / 2]];
    const py = side === 's' ? top : bottom - h;
    return arrow ? [[side, cx - w / 2, py], [side + 'e', cx - 12, py], [side + 'w', cx - w + 12, py]]
      : [[side, anchor.left, py]];
  };
  const anchorGap = ({ side, x, y, w, h }) => ({
    s: () => y - anchor.bottom, n: () => anchor.top - y - h,
    e: () => x - anchor.right, w: () => anchor.left - x - w,
  })[side[0]]();
  const fit = (box, [side, px, py], w, h) => {
    if (box.right - box.left < w || box.bottom - box.top < h) return null;
    const x = clamp(px, box.left, box.right - w), y = clamp(py, box.top, box.bottom - h);
    if (obstacles.some((r) => a2Intersects(r, { left: x, right: x + w, top: y, bottom: y + h }))) return null;
    return { side, x, y, w, h, shift: Math.abs(x - px) + Math.abs(y - py) };
  };
  const { width: w, height: h } = measure(area);
  let placement = Object.entries(directions).flatMap(([side, box]) =>
    candidates(box, side, w, h).map((candidate) => fit(box, candidate, w, h)).filter(Boolean)
  ).sort((a, b) => a.shift - b.shift)[0];
  if (!placement) {
    // 從各方向扣除操作控件，再用最大的可用區域容納可捲動的內容。
    const rooms = Object.entries(directions).flatMap(([side, box]) =>
      a2FreeRects(box, obstacles).map((room) => ({ side, room }))
    ).filter(({ room }) => room.right - room.left >= 24 && room.bottom - room.top >= 24)
      .sort((a, b) => a2RectArea(b.room) - a2RectArea(a.room));
    if (anchor) {
      placement = rooms.flatMap(({ side, room }) =>
        candidates(room, side, w, h).map((candidate) => fit(room, candidate, w, h)).filter(Boolean)
      ).sort((a, b) => anchorGap(a) + a.shift - anchorGap(b) - b.shift)[0];
    }
    for (const { side, room } of rooms) {
      if (placement) break;
      const size = measure(room);
      placement = fit(room, candidates(room, side, size.width, size.height)[0], size.width, size.height);
    }
  }
  if (!placement) { el.style.visibility = 'hidden'; return false; }
  const { side, x, y } = placement;
  el.style.left = `${x}px`;
  el.style.top = `${y}px`;
  if (arrow) {
    el.dataset.side = side;
    el.toggleAttribute('data-arrow', anchorGap(placement) <= 24);
    el.style.setProperty('--arrow-x', `${clamp(cx - x, 9, placement.w - 9)}px`);
    el.style.setProperty('--arrow-y', `${clamp(cy - y, 9, placement.h - 9)}px`);
  }
  return true;
}

const a2Focusable = (el) => [...el.querySelectorAll('button, input, select, textarea, [tabindex="0"]')]
  .filter((node) => !node.disabled && node.tabIndex >= 0 && node.getClientRects().length);
function a2Return(el) {
  if (!el) return;
  const { act, id, v } = el.dataset;
  const selector = [act && `[data-act="${CSS.escape(act)}"]`, id && `[data-id="${CSS.escape(id)}"]`,
    v && `[data-v="${CSS.escape(v)}"]`].filter(Boolean).join('');
  (el.isConnected ? el : selector ? $(selector) : null)?.focus({ preventScroll: true });
}

let a2Menu;
function a2CloseMenu({ fade = false, restore = true } = {}) {
  if (!a2Menu) return;
  const { el, trigger } = a2Menu;
  a2Menu = null;
  trigger?.setAttribute('aria-expanded', 'false');
  if (fade) {
    el.inert = true;
    el.removeAttribute('id');
    el.classList.add('a2-fade');
    setTimeout(() => el.remove(), 120);
  } else el.remove();
  if (restore) a2Return(trigger);
}
function a2OpenMenu(el, anchor, trigger) {
  hideTip();
  hideXtip();
  a2Menu = { el, anchor, trigger };
  trigger?.setAttribute('aria-expanded', 'true');
  if (!a2Place(el, { anchor, avoid: A2_AVOID })) { a2CloseMenu(); return; }
  a2Focusable(el).forEach((item) => {
    item.tabIndex = -1;
    if (el.getAttribute('role') === 'menu') item.setAttribute('role', 'menuitem');
  });
  const selected = el.querySelector('[aria-selected="true"]') || el.querySelector('button:enabled');
  if (selected) {
    selected.focus({ preventScroll: true });
    const item = selected.getBoundingClientRect(), menu = el.getBoundingClientRect();
    if (item.bottom > menu.bottom) el.scrollTop += item.bottom - menu.bottom;
  }
}
const a2OpenCtxA = openCtx;
closeCtx = () => { if (a2Menu?.el.id === 'ctx') a2CloseMenu(); else $('#ctx')?.remove(); };
openCtx = (s, x, y, trigger = document.activeElement, anchor = a2Point(x, y)) => {
  if (a2Dialog()) return;
  a2CloseMenu({ restore: false });
  a2OpenCtxA(s, x, y);
  if ($('#ctx')) a2OpenMenu($('#ctx'), anchor, trigger);
};
document.addEventListener('contextmenu', (e) => {
  const row = e.target.closest('[data-spread]');
  if (!row) return;
  e.preventDefault();
  e.stopImmediatePropagation();
  const trigger = row.querySelector('[data-act="ctx"]');
  if (e.clientX || e.clientY) openCtx(spreadById(row.dataset.spread), e.clientX, e.clientY, trigger);
  else if (trigger) ACTIONS.ctx(trigger);
}, true);
ACTIONS.ctx = (b) => {
  const r = b.getBoundingClientRect();
  openCtx(spreadById(b.dataset.id), r.left, r.bottom, b, r);
};

const a2RenderRuleWithScroll = renderRule;
renderRule = function () {
  const focused = document.activeElement;
  const field = focused.closest('#rdrawer') ? focused.dataset.f : null;
  const wasOpen = state.drawer;
  a2RenderRuleWithScroll();
  for (const select of $$('#rulebar select')) {
    select.hidden = true;
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'a2-select';
    button.setAttribute('aria-haspopup', 'listbox');
    button.setAttribute('aria-expanded', 'false');
    select.after(button);
    a2SelectLabel(select);
  }
  if (wasOpen && !state.drawer) setDrawer(false);
  a2ModalState();
  if (state.drawer && !state.layer && !$('#rdrawer').contains(document.activeElement)) {
    const target = field ? $('#rdrawer')?.querySelector(`[data-f="${CSS.escape(field)}"]`) : null;
    (target || $('#rdrawer .ph button'))?.focus({ preventScroll: true });
  }
};
function a2SelectLabel(select) {
  const label = select.selectedOptions[0]?.textContent || '選擇槓桿';
  select.nextElementSibling.textContent = label;
  select.nextElementSibling.setAttribute('aria-label', `${select.getAttribute('aria-label')}，${label}`);
}
function a2Select(button) {
  const alreadyOpen = a2Menu?.trigger === button;
  a2CloseMenu();
  if (alreadyOpen) return;
  const select = button.previousElementSibling;
  const list = document.createElement('div');
  list.className = 'ctx';
  list.setAttribute('role', 'listbox');
  list.setAttribute('aria-label', select.getAttribute('aria-label'));
  for (const option of select.options) {
    const item = document.createElement('button');
    item.type = 'button';
    item.setAttribute('role', 'option');
    item.setAttribute('aria-selected', String(option.selected));
    item.disabled = option.disabled;
    item.textContent = option.textContent;
    item.onclick = () => {
      a2CloseMenu();
      select.value = option.value;
      select.dispatchEvent(new Event('input', { bubbles: true }));
      select.dispatchEvent(new Event('change', { bubbles: true }));
    };
    list.append(item);
  }
  document.body.append(list);
  a2OpenMenu(list, button.getBoundingClientRect(), button);
}
document.addEventListener('input', (e) => {
  if (e.target.matches('#rulebar [data-f], #rdrawer [data-f]')) $$('#rulebar select').forEach(a2SelectLabel);
});

function a2ShowTip(el, anchor) {
  el.style.display = 'block';
  a2Place(el, { anchor, arrow: true, avoid: A2_AVOID });
}
showTip = (trigger) => {
  const dialog = a2Dialog();
  if (!trigger.isConnected || !trigger.getClientRects().length || (dialog && !dialog.contains(trigger))) { hideTip(); return; }
  const tip = $('#tip');
  if (a2TipTrigger !== trigger) {
    a2TipTrigger?.removeAttribute('aria-describedby');
    a2TipTrigger = trigger;
    trigger.setAttribute('aria-describedby', 'tip');
  }
  if (!tip.firstElementChild) tip.innerHTML = '<div class="a2-tip-body"></div>';
  const body = tip.firstElementChild;
  if (body.textContent !== a2tw(trigger.dataset.tip)) {
    body.textContent = trigger.dataset.tip;
    body.scrollTop = 0;
  }
  a2ShowTip(tip, trigger.getBoundingClientRect());
  tip.toggleAttribute('data-scrollable', body.scrollHeight > body.clientHeight);
};
function a2DismissTip(target) {
  if (a2TipTrigger?.contains(target)) { tipEl = null; hideTip(); }
}
document.addEventListener('change', (e) => a2DismissTip(e.target));
let a2TipTrigger;
const a2HideTipA = hideTip;
hideTip = () => {
  a2HideTipA();
  $('#tip').removeAttribute('data-scrollable');
  a2TipTrigger?.removeAttribute('aria-describedby');
  a2TipTrigger = null;
};

/* 長內容抽屜與確認框保留標題、操作列，僅捲動中間。 */
let a2LayerTrigger, a2DrawerTrigger, a2OppTrigger;
const a2Dialog = () => $('#layer [aria-modal="true"]') || $('#rdrawer:not([hidden])')
  || $('#odrawer[aria-modal="true"]:not([hidden])');
const a2RenderLayerA = renderLayer;
renderLayer = function () {
  if (state.layer && !$('#layer').firstElementChild) a2LayerTrigger = document.activeElement;
  a2RenderLayerA();
  hideTip();
  hideXtip();
  const el = $('#layer [aria-modal="true"]');
  a2ModalState();
  if (!el) {
    a2Return(a2LayerTrigger);
    a2LayerTrigger = null;
  } else {
    if (state.layer === 'add') {
      el.classList.add('a2-add-drawer');
      el.querySelector('.mbody').tabIndex = 0;
    }
    if (state.layer === 'confirm') {
      el.querySelector('.mbody').tabIndex = 0;
      el.querySelector('.mfoot [data-act="layer-close"]').focus({ preventScroll: true });
    }
  }
  a2LayoutOverlays();
};
confirmDlg = (options) => {
  closeCtx();
  state.confirm = options;
  state.layer = 'confirm';
  renderLayer();
};
const a2SetDrawerA = setDrawer;
setDrawer = (open, trigger) => {
  if (open) a2DrawerTrigger = trigger || document.activeElement;
  for (const button of $$('[data-act="more"]')) button.setAttribute('aria-expanded', String(open));
  a2SetDrawerA(open);
  hideTip();
  a2LayoutOverlays();
  if (open) $('#rdrawer .ph button')?.focus({ preventScroll: true });
  else { a2Return(a2DrawerTrigger); a2DrawerTrigger = null; }
};

const a2DrawerHTMLA = drawerHTML;
drawerHTML = (s, d) => a2DrawerHTMLA(s, d)
  .replace('<div class="fhint">留空时用币名</div>', '')
  .replace('修改随规则条的「保存」一起生效', '完成後，請保存規則')
  .replace('>完成</button>', '>返回規則</button>');
const a2RenderAddDecideA = renderAddDecide;
renderAddDecide = function () {
  a2RenderAddDecideA();
  $('#add-q').placeholder = state.add.active === 'A' ? '搜尋 A 腿品種' : '搜尋 B 腿品種';
  if (!state.add.A || !state.add.B) {
    $('#add-decide').replaceChildren();
    $('#add-foot .why')?.remove();
  }
  a2PlaceToasts();
};
const a2SlotHTMLA = slotHTML;
slotHTML = (k) => a2SlotHTMLA(k).replace(/<div class="ph2">[^<]+<\/div>/, '');

const a2RenderOppDrawerA = renderOppDrawer;
renderOppDrawer = function () {
  const el = $('#odrawer');
  if (!el) return;
  const wasOpen = !el.hidden;
  a2RenderOppDrawerA();
  if (!el.hidden) {
    const body = document.createElement('div');
    body.className = 'a2-opp-body';
    const foot = el.lastElementChild;
    foot.querySelector('h4')?.remove();
    foot.querySelector('p')?.remove();
    foot.querySelector('.fhint')?.remove();
    el.firstElementChild.querySelector('.dim')?.remove();
    body.append(...[...el.children].slice(1, -1));
    el.insertBefore(body, foot);
    a2LayoutOverlays();
    if (!wasOpen && a2Mobile.matches) el.querySelector('[data-act="opp-close"]')?.focus({ preventScroll: true });
  }
  a2ModalState();
  if (el.hidden && wasOpen) {
    a2LayoutOverlays();
    if (a2Mobile.matches) a2Return(a2OppTrigger?.isConnected ? a2OppTrigger : $('#opp-q'));
  }
};
const a2OppRowA = ACTIONS['opp-row'];
ACTIONS['opp-row'] = (b) => {
  a2OppTrigger = b.querySelector('button') || $('#opp-q');
  a2OppRowA(b);
};

function a2ModalState() {
  const dialog = a2Dialog();
  const inLayer = dialog?.closest('#layer');
  $('#app').inert = !!inLayer;
  const workspace = $('.workspace');
  workspace.inert = !!dialog && dialog.id === 'odrawer';
  for (const node of $$('.topbar, .mnav, .statusbar, .pane.watch, .a2-main, #rulebar, #terminal, .otool, #ovirt')) {
    node.inert = !!dialog && !inLayer && !node.contains(dialog);
  }
}
function a2LayoutOverlays() {
  const area = a2Bounds();
  const layer = $('#layer [aria-modal="true"]');
  const rule = $('#rdrawer:not([hidden])');
  const opp = $('#odrawer:not([hidden])');
  const sheet = { ...area, left: area.left - 8, right: area.right + 8 };
  $('#app').style.setProperty('--a2-scrim-top', `${area.top - 8}px`);
  $('#app').style.setProperty('--a2-scrim-bottom', `${innerHeight - area.bottom - 8}px`);
  if (layer) {
    const scrim = layer.parentElement;
    scrim.style.top = `${area.top - 8}px`;
    scrim.style.bottom = `${innerHeight - area.bottom - 8}px`;
    a2Place(layer, state.layer === 'add'
      ? { dock: a2Mobile.matches ? 'bottom' : 'right', area: a2Mobile.matches ? sheet : area }
      : { area });
  }
  if (rule) a2Place(rule, { dock: a2Mobile.matches ? 'bottom' : 'right', area: a2Mobile.matches ? sheet : area });
  if (opp) {
    opp.setAttribute('role', a2Mobile.matches ? 'dialog' : 'region');
    opp.toggleAttribute('data-sheet', a2Mobile.matches);
    if (a2Mobile.matches) {
      opp.setAttribute('aria-modal', 'true');
      a2Place(opp, { dock: 'bottom', area: sheet });
    } else {
      opp.removeAttribute('aria-modal');
      opp.classList.remove('a2-float');
      opp.removeAttribute('style');
    }
  }
  a2ModalState();
  if (a2Menu?.place) a2Menu.place();
  else if (a2Menu) a2Place(a2Menu.el, { anchor: a2Menu.trigger?.isConnected && a2Menu.el.id !== 'ctx' ? a2Menu.trigger.getBoundingClientRect() : a2Menu.anchor, avoid: A2_AVOID });
  a2PlaceToasts(area);
}
function a2PlaceToasts(area) {
  const el = $('#toasts');
  if (el.childElementCount) a2Place(el, { dock: 'toast', area, avoid: A2_AVOID });
}
const a2ToastA = toast;
toast = (...args) => { a2ToastA(...args); a2LayoutOverlays(); };
function a2ViewportChanged() {
  a2LayoutOverlays();
  refreshTip();
  hideXtip();
}
window.addEventListener('resize', a2ViewportChanged);
window.visualViewport?.addEventListener('resize', a2ViewportChanged);
window.visualViewport?.addEventListener('scroll', a2ViewportChanged);

document.addEventListener('click', (e) => {
  if (!e.target.closest('#chart')) hideXtip();
  const select = e.target.closest('.a2-select');
  if (select) {
    e.stopPropagation();
    a2Select(select);
    return;
  }
  if (a2Menu && !a2Menu.el.contains(e.target) && !e.target.closest('[data-act="ctx"]')
    && !(a2Menu.el.id === 'a2-bal' && e.target.closest('[data-act="a2-bal"]'))) {
    a2CloseMenu({ restore: !e.target.closest('button, input, [tabindex]') });
  }
  const dialog = a2Dialog();
  if (dialog && !dialog.contains(e.target)) {
    e.stopPropagation();
    if (dialog.closest('#layer')) closeLayer();
    else if (dialog.id === 'rdrawer') setDrawer(false);
    else ACTIONS['opp-close']();
  }
}, true);
document.addEventListener('pointermove', (e) => {
  const tip = $('#tip[data-scrollable]');
  if (!tip) return;
  const r = tip.getBoundingClientRect();
  if (e.clientX >= r.left - 10 && e.clientX <= r.right + 10
    && e.clientY >= r.top - 10 && e.clientY <= r.bottom + 10) e.stopImmediatePropagation();
}, true);
document.addEventListener('wheel', (e) => {
  if (a2Menu && !a2Menu.el.contains(e.target)) a2CloseMenu({ fade: true });
  if (!e.target.closest('#tip[data-scrollable]')) hideTip();
  hideXtip();
}, { capture: true, passive: true });
document.addEventListener('keydown', (e) => {
  const dialog = a2Dialog();
  const finish = () => { e.preventDefault(); e.stopImmediatePropagation(); };
  const tipBody = $('#tip[data-scrollable] .a2-tip-body');
  if (tipBody && ['PageDown', 'PageUp'].includes(e.key)) {
    finish();
    tipBody.scrollTop += e.key === 'PageDown' ? tipBody.clientHeight : -tipBody.clientHeight;
    return;
  }
  if (a2Menu) {
    if (e.key === 'Escape' || e.key === 'Tab') {
      a2CloseMenu();
      if (e.key === 'Escape') finish();
    } else if (['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) {
      finish();
      const items = [...a2Menu.el.querySelectorAll('button:enabled')];
      const i = items.indexOf(document.activeElement);
      const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1
        : (i + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
      items[next]?.focus();
    } else {
      e.stopImmediatePropagation();
    }
    return;
  }
  if (e.key === 'Escape') {
    hideTip();
    hideXtip();
    tipEl = null;
    if (dialog?.id === 'odrawer') { finish(); ACTIONS['opp-close'](); }
    return;
  }
  if (!dialog) return;
  if (e.key === 'Tab') {
    const items = a2Focusable(dialog), first = items[0], last = items.at(-1);
    if (!dialog.contains(document.activeElement) || document.activeElement === (e.shiftKey ? first : last)) {
      finish();
      (e.shiftKey ? last : first)?.focus();
    }
  } else if (dialog.id === 'rdrawer' || dialog.id === 'odrawer') {
    if (!e.target.matches('input, textarea')) e.stopImmediatePropagation();
  }
}, true);

/* 記錄及機會清單捲動時保留可操作的進度按鈕。 */
function a2Progress(scroller, bar, total, index, label) {
  const button = bar.parentElement.querySelector(':scope > .a2-progress') || document.createElement('button');
  if (!button.isConnected) {
    button.type = 'button';
    button.className = 'a2-progress num';
    bar.after(button);
    button.onclick = () => {
      scroller.dataset.keepTools = 'true';
      bar.hidden = false;
      button.hidden = true;
      bar.querySelector('[aria-selected="true"], input, button')?.focus({ preventScroll: true });
    };
  }
  if (scroller.scrollTop === 0) delete scroller.dataset.keepTools;
  const focused = bar.contains(document.activeElement);
  const editing = focused && document.activeElement.matches('input:not([type=checkbox])');
  const compact = total > 0 && scroller.scrollTop > 2 && !scroller.dataset.keepTools && !editing;
  bar.hidden = compact;
  button.hidden = !compact;
  button.textContent = `${clamp(index, 1, Math.max(1, total))}/${total}`;
  button.setAttribute('aria-label', `${label} ${button.textContent}，展開工具列`);
  if (compact && focused) button.focus({ preventScroll: true });
}

function a2RecordProgress(body) {
  const rows = [...body.querySelectorAll(state.tab === 'pos' ? 'tbody tr.grp' : 'tbody tr')];
  const boxes = rows.map((row) => row.getBoundingClientRect());
  const box = body.getBoundingClientRect();
  const head = body.querySelector('thead')?.getBoundingClientRect().bottom || box.top;
  const index = boxes.findIndex((r) => r.bottom > Math.max(box.top, head)) + 1;
  const atEnd = body.scrollTop > 0 && body.scrollTop + body.clientHeight >= body.scrollHeight - 1;
  a2Progress(body, $('.tbar'), rows.length, atEnd ? rows.length : index, '記錄');
}

const a2RenderTerminalA = renderTerminal;
let a2RecordTab;
renderTerminal = function () {
  const prev = $('#tbody');
  const toolbar = $('.tbar');
  const before = document.activeElement;
  const focus = toolbar?.contains(before) || before === $('#terminal > .a2-progress');
  a2RenderTerminalA();
  const body = $('#tbody');
  if (a2RecordTab === state.tab && prev?.dataset.keepTools) body.dataset.keepTools = 'true';
  if (a2RecordTab !== state.tab) body.scrollTop = 0;
  a2RecordTab = state.tab;
  body.tabIndex = 0;
  a2RecordProgress(body);
  if (focus) {
    if (before.classList.contains('a2-progress')) $('#terminal > .a2-progress:not([hidden])')?.focus({ preventScroll: true });
    else if ($('.tbar').hidden) $('#terminal > .a2-progress')?.focus({ preventScroll: true });
    else a2Return(before);
  }
};
document.addEventListener('scroll', (e) => {
  if (e.target instanceof Element && e.target.closest('#tip')) return;
  if (e.target.id === 'tbody') a2RecordProgress(e.target);
  if (e.target.id === 'ovirt') {
    const body = e.target;
    const total = state.opp.rows.length;
    const atEnd = body.scrollTop + body.clientHeight >= body.scrollHeight - 1;
    a2Progress(body, $('.otool'), total, atEnd ? total : 1 + Math.floor(body.scrollTop / RH), '機會');
  }
  if (e.target instanceof Element) {
    a2PlaceToasts();
    hideTip();
    tipEl = null;
    hideXtip();
  }
}, true);

/* ---------- 只做深色：不提供淺色主題，也不讀取方案 A 記住的主題 ---------- */
delete ACTIONS.theme;
const a2PaletteItemsA = paletteItems;
paletteItems = () => {
  const q = norm(state.pal.q);
  const extra = [{ g: '页面', l: '打开设置', run: () => a2OpenSettings() }].filter((it) => !q || norm(it.l).includes(q));
  return [...a2PaletteItemsA().filter((it) => it.run !== toggleTheme && it.l !== '打开机会').map((it) => (it.l === '打开自选' ? { ...it, l: '打开套利工作台' } : it)), ...extra];
};

/* ---------- 頂欄：總餘額與交易所賬戶 ---------- */
/** 接入方式：中心化交易所用 API 密鑰；鏈上永續用 API 錢包（代理私鑰，只能交易、不能提幣）。 */
const A2_AUTH = { hyperliquid: 'API 錢包' };
const a2Usd = (n) => `$${fmt(n, 2)}`;
const a2Connected = () => VENUE_ORDER.filter((v) => EQUITY[v]);
function a2RenderBalance() {
  const btn = $('#a2-balbtn');
  if (!btn) return;
  const on = a2Connected();
  const total = on.reduce((n, v) => n + EQUITY[v][0], 0);
  const shown = on.slice(0, 3);
  btn.innerHTML = `<span class="a2-vstack" aria-hidden="true">${shown.map((v) => a2Vb(v)).join('')}${on.length > shown.length ? `<i class="num">+${on.length - shown.length}</i>` : ''}</span>
    <svg class="a2-wal" viewBox="0 0 20 20" aria-hidden="true"><rect x="2.5" y="5" width="15" height="11" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.5"/><path d="M5 5 13 2.8c.8-.2 1.5.4 1.5 1.2V5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round"/><circle cx="13.8" cy="10.5" r="1.2" fill="currentColor"/></svg>
    <span class="a2-balv"><small>總餘額</small><b class="num">${a2Usd(total)}</b></span>
    <svg class="a2-chev" viewBox="0 0 12 12" aria-hidden="true"><path d="M3 4.5 6 7.5 9 4.5" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>`;
  btn.setAttribute('aria-label', `總餘額 ${a2Usd(total)}，已連接 ${on.length} 個交易所，查看賬戶`);
}
function a2BalPanel() {
  const on = a2Connected(), off = VENUE_ORDER.filter((v) => !EQUITY[v]);
  const accounts = (v) => [...new Set(Object.entries(WALLETS).filter(([k]) => k.startsWith(`${v}:`)).map(([, w]) => w))];
  const row = (v, connected) => {
    const [eq, used] = EQUITY[v] || [];
    const side = connected
      ? `<span class="a2-bal-amt"><b class="num">${a2Usd(eq)}</b><small class="num">可用 ${a2Usd(eq - used)}</small></span>
         <button class="btn sm" data-act="a2-bal-manage" data-v="${v}">管理</button>`
      : `<span class="a2-bal-auth">${A2_AUTH[v] || 'API 密鑰'}</span>
         <button class="btn sm" data-act="a2-bal-connect" data-v="${v}">連接</button>`;
    return `<div class="a2-bal-row">${a2Vb(v, 'md')}<span class="a2-bal-name"><b>${esc(VENUES[v].name)}</b>${connected ? `<small>${accounts(v).map(esc).join(' · ') || '主賬戶'}</small>` : ''}</span>${side}</div>`;
  };
  const el = document.createElement('div');
  el.id = 'a2-bal';
  el.className = 'a2-bal';
  el.setAttribute('role', 'dialog');
  el.setAttribute('aria-label', '交易所賬戶');
  el.innerHTML = `<div class="a2-bal-scroll">
      <div class="a2-bal-total"><small>總餘額</small><b class="num">${a2Usd(on.reduce((n, v) => n + EQUITY[v][0], 0))}</b></div>
      <div class="a2-bal-h"><span>已連接 <span class="num">${on.length}</span></span><span>權益 · 可用</span></div>
      ${on.map((v) => row(v, true)).join('')}
      ${off.length ? `<div class="a2-bal-h"><span>未連接</span></div>${off.map((v) => row(v, false)).join('')}` : ''}
    </div>
    <div class="a2-bal-safe">
      <svg viewBox="0 0 20 20" aria-hidden="true"><path d="M10 2 3.5 4.6v4.7c0 4 2.8 7.4 6.5 8.7 3.7-1.3 6.5-4.7 6.5-8.7V4.6L10 2Z" fill="currentColor" opacity=".22"/><path d="m7 10 2.1 2.1L13.2 8" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>
      <span><b>密鑰加密保存在你自己的服務器上</b><button class="a2-link" data-act="a2-bal-why">為什麼安全</button></span>
    </div>`;
  return el;
}
function a2PlaceBal() {
  const el = $('#a2-bal'), btn = $('#a2-balbtn');
  if (!el || !btn) return;
  const r = btn.getBoundingClientRect(), area = a2Bounds();
  const w = Math.min(400, area.right - area.left);
  el.style.width = `${w}px`;
  el.style.left = `${clamp(r.right - w, area.left, area.right - w)}px`;
  el.style.top = `${r.bottom + 6}px`;
  el.style.maxHeight = `${area.bottom - r.bottom - 6}px`;
}
ACTIONS['a2-bal'] = (b) => {
  if (a2Menu?.el.id === 'a2-bal') { a2CloseMenu(); return; }
  a2CloseMenu({ restore: false });
  hideTip();
  const el = a2BalPanel();
  document.body.append(el);
  a2Menu = { el, trigger: b, place: a2PlaceBal };
  b.setAttribute('aria-expanded', 'true');
  a2PlaceBal();
  el.querySelector('button')?.focus({ preventScroll: true });
};
ACTIONS['a2-bal-manage'] = (b) => { a2CloseMenu({ restore: false }); a2OpenSettings(b.dataset.v); };
ACTIONS['a2-bal-connect'] = ACTIONS['a2-bal-manage'];
ACTIONS['a2-bal-why'] = () => { a2CloseMenu(); toast('原型：密鑰只保存在本機並加密落盤，只需交易權限、不需提現權限；控制台默認只監聽 127.0.0.1'); };
a2RenderBalance();

/* ---------- 設置頁：沿用共用的 prototype-settings.js（內容與交互），這裡只換 A2 的外觀並接上入口 ---------- */
/** 打開設置頁並切到某個交易所；有未保存的修改時沿用共用的確認框。 */
function a2OpenSettings(v = 'overview') {
  setPage('settings');
  setSettingsTab(v);
  $(`#s-nav [data-v="${v}"]`)?.focus({ preventScroll: true });
}
ACTIONS['goto-wallet'] = () => {
  const s = current();
  a2OpenSettings([s?.a, s?.b].find((m) => m && !wallet(m))?.venue || 'overview');
};
/* A2 自己排版設置頁：總覽是指標卡 + 交易所卡片；單個交易所是頭部 + 設置表單 / 狀態卡兩欄。
   表單內容、驗證與保存沿用共用模組（SET_VIEWS、setDirty、s-* 操作），這裡只決定佈局與外觀。 */
const A2_GRID_ICON = '<span class="a2-sico" aria-hidden="true"><svg viewBox="0 0 16 16"><rect x="2" y="2" width="5" height="5" rx="1.5"/><rect x="9" y="2" width="5" height="5" rx="1.5"/><rect x="2" y="9" width="5" height="5" rx="1.5"/><rect x="9" y="9" width="5" height="5" rx="1.5"/></svg></span>';
/** 連接狀態小標：綠點 + 延遲，或紅點 + 斷開秒數；未添加為灰點。 */
function a2St(v) {
  const [cls, txt] = venueState(v);
  return `<span class="a2s-st ${cls || 'off'}"><i></i>${cls ? txt : '未連接'}</span>`;
}
const a2Use = (e, u) => (e ? u / e * 100 : 0);
const a2Bar = (pct) => `<span class="a2s-bar ${pct >= 60 ? 'hi' : ''}"><i style="width:${clamp(pct, 0, 100).toFixed(1)}%"></i></span>`;
const a2Tradable = (v) => venueProducts(v).filter((p) => WALLETS[`${v}:${p}`]);

function a2SetNav(k) {
  const tab = (id, inner, live = true) => `<button class="stab ${k === id ? 'on' : ''}" role="tab" aria-selected="${k === id}" data-act="s-tab" data-v="${id}">${inner}${live ? `<span class="n" data-live="nav:${id}"></span>` : ''}</button>`;
  const on = VENUE_ORDER.filter(venueWallet), off = VENUE_ORDER.filter((x) => !venueWallet(x));
  return `<nav class="snav" role="tablist" aria-label="交易所" id="s-nav">
    ${tab('overview', `${A2_GRID_ICON}<span class="t">全部交易所</span>`, false)}
    <h5>已連接</h5>${on.map((x) => tab(x, `${a2Vb(x, 'sm')}<span class="t">${VENUES[x].name}</span>`)).join('')}
    <h5>未連接</h5>${off.map((x) => tab(x, `${a2Vb(x, 'sm')}<span class="t">${VENUES[x].name}</span><span class="n add">連接</span>`, false)).join('')}
  </nav>`;
}

function a2SetOverview() {
  const on = VENUE_ORDER.filter(venueWallet), off = VENUE_ORDER.filter((x) => !venueWallet(x));
  const eq = on.reduce((n, v) => n + (EQUITY[v]?.[0] || 0), 0), used = on.reduce((n, v) => n + (EQUITY[v]?.[1] || 0), 0);
  const legs = on.reduce((n, v) => n + venueLegs(v), 0);
  const card = (v) => {
    const [e, u] = EQUITY[v] || [0, 0], n = venueLegs(v), down = venueState(v)[0] === 'err';
    return `<button class="a2s-card ${down ? 'down' : ''}" data-act="s-tab" data-v="${v}">
      <span class="a2s-ctop">${a2Vb(v, 'lg')}<span class="a2s-cname"><b>${VENUES[v].name}</b><small>${esc(venueWallet(v))} · ${kindLabel(v)}</small></span><span data-live="st:${v}">${a2St(v)}</span></span>
      <span class="a2s-ceq"><small>權益</small><b class="num">${a2Usd(e)}</b></span>
      ${a2Bar(a2Use(e, u))}
      <span class="a2s-cmeta num"><span>已用 ${fmt(a2Use(e, u), 1)}%</span><span>可用 ${fmt(e - u, 0)}</span></span>
      <span class="a2s-cfoot"><span class="a2s-tags">${a2Tradable(v).map((p) => `<span>${PRODUCTS[p].name}</span>`).join('')}</span><span class="${n ? '' : 'mute'}">${n ? `${n} 條持倉腿` : '無持倉'}</span></span>
    </button>`;
  };
  const addCard = (v) => `<button class="a2s-card add" data-act="s-tab" data-v="${v}">
      <span class="a2s-ctop">${a2Vb(v, 'lg')}<span class="a2s-cname"><b>${VENUES[v].name}</b><small>${A2_AUTH[v] || 'API 密鑰'} · ${venueProducts(v).map((p) => PRODUCTS[p].name).join(' / ')}</small></span></span>
      <span class="a2s-addtxt">現在只能看行情。連接帳戶後才能在這個交易所下單。</span>
      <span class="btn sm a2s-cta">連接 ${VENUES[v].name}</span>
    </button>`;
  return `<div class="a2s-wrap">
    <header class="a2s-head"><div><h2>交易所</h2><p>管理交易所帳戶。價差的入場、出場、規模和槓桿在價差的規則裡設置。</p></div>
      ${off.length ? `<button class="btn primary" data-act="s-tab" data-v="${off[0]}">+ 連接交易所</button>` : ''}</header>
    <section class="a2s-stats">
      <div class="a2s-stat"><small>總權益</small><b class="num">${a2Usd(eq)}</b><span>${on.length} 個帳戶 · USDT 計</span></div>
      <div class="a2s-stat"><small>可用保證金</small><b class="num">${fmt(eq - used, 2)}</b><span class="num">已用 ${fmt(used, 2)}</span></div>
      <div class="a2s-stat"><small>保證金使用率</small><b class="num">${fmt(a2Use(eq, used), 1)}%</b>${a2Bar(a2Use(eq, used))}</div>
      <div class="a2s-stat" data-live="conn">${a2SetConn()}</div>
    </section>
    <h3 class="a2s-sec">已連接 <span class="num">${on.length}</span><small>${legs} 條持倉腿 · ${state.spreads.filter((s) => s.pos).length} 組價差有持倉</small></h3>
    <div class="a2s-grid">${on.map(card).join('')}</div>
    ${off.length ? `<h3 class="a2s-sec">未連接 <span class="num">${off.length}</span></h3><div class="a2s-grid">${off.map(addCard).join('')}</div>` : ''}
    <section class="a2s-danger"><div><b>全部平倉並重置</b><small>先停止所有自動下單，再逐個交易所只減倉清理掛單與倉位；完成後清空交易狀態並重啟。帳戶與配置保留，規則全部停用。</small></div>
      <button class="btn danger sm" data-act="s-reset">全部平倉並重置…</button></section>
  </div>`;
}
function a2SetConn() {
  const on = VENUE_ORDER.filter(venueWallet), down = on.filter((v) => venueState(v)[0] === 'err');
  return `<small>連接</small><b class="num">${on.length - down.length}<span> / ${on.length} 正常</span></b>
    ${down.length ? `<span class="a2s-warn">${down.map((v) => `${VENUES[v].name} ${venueState(v)[1]}`).join('、')}</span>` : '<span>全部已同步</span>'}`;
}

/** 單個交易所右欄：從交易所讀到的狀態，只讀，每秒重建。 */
function a2SetSide(v) {
  const row = (k, val, cls = '') => `<div class="a2s-kv"><span>${k}</span><b class="${cls}">${val}</b></div>`;
  const card = (title, body, side = '') => `<section class="a2s-box"><h4><span>${title}</span>${side}</h4>${body}</section>`;
  const [cls, txt] = venueState(v), down = cls === 'err', lat = down ? '—' : txt.replace('ms', ' ms');
  const feed = row('公共行情', down ? `斷開 ${state.gateDown} 秒` : '正常', down ? 'down' : 'up');
  if (!venueWallet(v)) {
    return card('連接', feed + row('私有帳戶流', '未連接') + row('延遲', lat))
      + card('連接後會讀取', `<ul class="a2s-list">${['權益與保證金', '持倉', '持倉模式與保證金模式', '掛單 / 吃單費率'].map((t) => `<li>${t}</li>`).join('')}</ul>`);
  }
  const [e, u] = EQUITY[v] || [0, 0], legs = venueLegList(v);
  return card('連接', feed + row('私有帳戶流', down ? '斷開' : '正常', down ? 'down' : 'up') + row('延遲', lat) + row('最後同步', down ? `${state.gateDown} 秒前` : `${hms(Date.now())} UTC`))
    + card('資金', `<div class="a2s-big num">${fmt(e, 2)}<small> USDT</small></div>${a2Bar(a2Use(e, u))}`
      + row('已用保證金', fmt(u, 0)) + row('可用保證金', fmt(e - u, 0)) + row('使用率', `${fmt(a2Use(e, u), 1)}%`), '<small>帳戶快照</small>')
    + card('持倉', legs.length ? legs.map(({ s, k, leg }) => `<div class="a2s-leg"><span>${esc(labelOf(s))}</span><span class="legtag ${k}">${k.toUpperCase()}</span><span class="side ${leg.side}">${leg.side === 'long' ? '多' : '空'}</span><b class="num">${fmt(leg.qty, qtyDec(leg.qty))} ${esc(s[k].base)}</b></div>`).join('')
      : '<p class="a2s-empty">沒有持倉</p>', `<small>${legs.length} 條腿</small>`)
    + card('交易所側設置', row('帳戶類型', kindLabel(v)) + row('API 權限', '交易（不含提現）') + row('持倉模式', '單向持倉') + row('保證金模式', '全倉'))
    + card('費率', venueProducts(v).map((p) => row(PRODUCTS[p].name, feeCell(v, p))).join(''), '<small>掛單 / 吃單</small>');
}

function a2SetVenue(v) {
  const view = SET_VIEWS.venue(v), w = venueWallet(v), name = VENUES[v].name;
  const [e, u] = EQUITY[v] || [];
  const hero = w
    ? `<header class="a2s-hero">${a2Vb(v, 'xl')}<div class="a2s-htxt"><h2>${name}</h2><p>${esc(w)} · ${kindLabel(v)}</p></div><span data-live="st:${v}">${a2St(v)}</span>
        <div class="a2s-heq"><small>權益</small><b class="num">${a2Usd(e)}</b><span class="num">可用 ${fmt(e - u, 0)} · 已用 ${fmt(a2Use(e, u), 1)}%</span></div></header>`
    : `<header class="a2s-hero">${a2Vb(v, 'xl')}<div class="a2s-htxt"><h2>連接 ${name}</h2><p>現在只能看 ${name} 的行情，連接帳戶後才能在這裡下單。</p></div></header>
       <ol class="a2s-steps"><li><b>${SET_UNIFIED[v] ? `在 ${name} 開通${SET_UNIFIED[v]}並創建 API 密鑰` : `在 ${name} 創建 API 密鑰`}</b><span>只開交易權限，不開提現權限</span></li><li><b>設置 IP 白名單</b><span>填這台服務器的出口 IP</span></li><li><b>粘貼到下面並驗證</b><span>先用只讀接口驗證，通過後才保存</span></li></ol>`;
  return `<div class="a2s-wrap venue">${hero}
    <div class="a2s-cols">
      <div class="a2s-form">${view.body}
        <div class="sfoot ${w ? '' : 'always'}"><span class="rstate" id="s-state">沒有未保存的修改</span><button class="btn ghost sm" id="s-revert" data-act="s-revert" disabled>撤銷</button><button class="btn primary sm" id="s-save" data-act="s-save" ${w ? 'disabled' : ''}>${view.saveLabel || '保存'}</button></div>
      </div>
      <aside class="a2s-side" id="s-side" aria-label="帳戶狀態">${a2SetSide(v)}</aside>
    </div>
  </div>`;
}

renderSettings = function () {
  const el = $('#spage');
  if (!el) return;
  const k = state.setTab;
  el.dataset.tab = k;
  state.setDirty = false;
  el.innerHTML = `${a2SetNav(k)}<div class="sbody a2s-body" role="tabpanel">${k === 'overview' ? a2SetOverview() : a2SetVenue(k)}</div>`;
  updateSettingsLive();
};
/** 每秒只改延遲、連接狀態與右欄，不動表單。 */
updateSettingsLive = function () {
  if (state.page !== 'settings' || !$('#s-nav')) return;
  for (const n of $$('#spage [data-live]')) {
    const [kind, v] = n.dataset.live.split(':');
    if (kind === 'nav') { const [cls, txt] = venueState(v); n.className = `n ${cls}`; n.textContent = txt; }
    else if (kind === 'st') n.innerHTML = a2St(v);
    else if (kind === 'conn') n.innerHTML = a2SetConn();
  }
  const side = $('#s-side');
  if (side) side.innerHTML = a2SetSide(state.setTab);
};
/* ---------- 機會頁暫時移出 A2：以後由插件提供，頂部只留套利工作台與設置 ---------- */
renderPages = function () {
  const pages = [['watch', '套利工作台', state.spreads.length], ['settings', '設置', null]];
  $('#pages').innerHTML = pages.map(([k, l, n]) =>
    `<button class="page ${state.page === k ? 'on' : ''}" role="tab" aria-selected="${state.page === k}" data-act="page" data-v="${k}">${l}${n == null ? '' : `<span class="n">${fmt(n, 0)}</span>`}</button>`).join('');
  $('#app').dataset.page = state.page;
};
const a2SetPageA = setPage;
setPage = function (v) {
  if (v === 'opps') return;
  const was = state.page;
  a2SetPageA(v);
  if (v === 'settings' && was !== 'settings') renderSettings();
};
