//! 套利工作台左栏（方案 A2）：自选列表。顶部汇总全部价差（本回合合计、名义合计、持仓组数、浮盈与资金费、最接近触发），
//! 下面是状态筛选、文字筛选与紧凑行（币种图标 + 状态点、两腿交易所与产品、中位价差、入场 / 出场线）。
//! 行不分类、顺序固定：沿用本浏览器保存的顺序，行情变化不重排；新价差排在最后。
//! 只负责展示与选择；选中、右键菜单等动作由工作台传入。
import { memo, useMemo, useState } from "react";
import type { HedgingRecord } from "../api/contracts";
import { nullableTotal } from "../profit-display";
import { bpsText, moneyText, signedText, triggerDistance, type CardView } from "./cardModel";
import { MarketBadge, PairIcon, productShort } from "./VenueBadge";
import { t } from "../i18n";

const ORDER_KEY = "arbitern.wb.order";

export interface WatchItem { id: string; view: CardView; record: HedgingRecord | null }

function loadOrder(): string[] {
  try { const v: unknown = JSON.parse(localStorage.getItem(ORDER_KEY) ?? "[]"); return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []; } catch { return []; }
}

/** 列表顺序：先按保存的顺序，其余按原顺序排在后面。工作台用它决定默认选中哪一行。 */
export function orderItems(items: WatchItem[]): WatchItem[] {
  const index = new Map(loadOrder().map((id, i) => [id, i]));
  return items.map((item, i) => ({ item, at: index.get(item.id) ?? 1e6 + i })).sort((x, y) => x.at - y.at).map(({ item }) => item);
}

type Status = "run" | "reduce" | "pause" | "watch" | "error" | "stale";
const statusOf = ({ view, record }: WatchItem): Status =>
  view.diagnostic ? "error" : view.stale ? "stale" : !record ? "watch" : view.status === "running" ? "run" : view.status === "reduce-only" ? "reduce" : "pause";
const STATUS_TIP: Record<Status, string> = {
  run: t("规则运行中"), reduce: t("只减仓：只平不开"), pause: t("规则已暂停"), watch: t("只看行情，还没有规则"),
  error: t("执行异常，需要处理"), stale: t("行情暂时没有更新"),
};

type Filter = "all" | "run" | "pos" | "watch" | "attn";
const FILTERS: Array<[Filter, string, (x: WatchItem) => boolean]> = [
  ["all", t("全部"), () => true],
  ["run", t("运行"), (x) => x.record != null && x.view.status === "running"],
  ["pos", t("持仓"), (x) => x.view.hasPosition],
  ["watch", t("只看行情"), (x) => x.record == null],
  ["attn", t("需处理"), (x) => x.view.diagnostic != null],
];

const legNotional = (v: CardView) => (v.legs[0].notional ?? 0) + (v.legs[1].notional ?? 0);

/** 有持仓价差的浮盈与已收资金费（与详情右栏同一口径）；缺任一腿时为 null。 */
function positionMoney(record: HedgingRecord): { upnl: number | null; funding: number | null } {
  const acc = record.latest_episode?.status === "open" ? record.latest_episode.accounting : undefined;
  return {
    upnl: nullableTotal([record.long.position, record.short.position].map((p) => (p?.quantity === 0 ? 0 : p?.unrealizedPnl ?? null))),
    funding: acc ? nullableTotal([acc.longFunding, acc.shortFunding]) : null,
  };
}
const sumOrNull = (values: Array<number | null>) => { const v = values.filter((x): x is number => x != null); return v.length ? v.reduce((a, b) => a + b, 0) : null; };
const tone = (v: number | null) => (v == null ? "" : v > 0 ? "up" : v < 0 ? "down" : "");

function Summary({ items, onSelect }: { items: WatchItem[]; onSelect: (id: string) => void }) {
  const withPos = items.filter((x) => x.view.hasPosition);
  const has = withPos.length > 0;
  const net = sumOrNull(withPos.map((x) => x.view.roundProfit));
  const money = withPos.flatMap((x) => (x.record ? [positionMoney(x.record)] : []));
  const upnl = sumOrNull(money.map((m) => m.upnl)), funding = sumOrNull(money.map((m) => m.funding));
  const near = items.filter((x) => x.record && x.view.status === "running" && !x.view.diagnostic && !x.view.stale && Number.isFinite(triggerDistance(x.view)))
    .sort((x, y) => triggerDistance(x.view) - triggerDistance(y.view))[0];
  const nd = near ? triggerDistance(near.view) : null;
  return (
    <div className="wsum">
      <div className="ws-top">
        <div className="ws-m"><small title={t("全部有持仓价差的本回合净收益之和（价差盈亏 + 资金费 + 手续费）")}>{t("本回合合计")}</small><b className={`num big ${has ? tone(net) : ""}`}>{has ? signedText(net) : "--"}</b></div>
        <div className="ws-m r"><small title={t("全部持仓两腿名义价值之和")}>{t("名义合计")}</small><b className="num">{has ? moneyText(withPos.reduce((s, x) => s + legNotional(x.view), 0), 0) : "--"}</b></div>
      </div>
      <div className="ws-sub">
        <span>{t("{0} 组持仓", [withPos.length])}</span>
        <span>{t("浮盈")} <b className={`num ${tone(upnl)}`}>{has ? signedText(upnl) : "--"}</b></span>
        <span>{t("资金费")} <b className={`num ${tone(funding)}`}>{has ? signedText(funding) : "--"}</b></span>
      </div>
      <button type="button" className="ws-near" disabled={!near} onClick={() => near && onSelect(near.id)}
        title={t("运行中的规则里，可成交价差离触发线最近的一组；点击打开")}>
        <span>{t("最接近触发")}</span>
        {near ? <><b>{near.view.name}</b><span className={`num ${nd != null && nd <= 0 ? "hit" : ""}`}>{nd != null && nd <= 0 ? t("已满足") : t("还差 {0}", [bpsText(nd).replace(/^[+−-]/, "")])}</span><i aria-hidden="true">›</i></>
          : <span className="mute">{t("没有运行中的规则")}</span>}
      </button>
    </div>
  );
}

const Row = memo(function Row({ item, selected, onSelect, onMenu }: {
  item: WatchItem; selected: boolean; onSelect: (id: string) => void; onMenu: (id: string, x: number, y: number) => void;
}) {
  const { view, record } = item;
  const st = statusOf(item);
  const [a, b] = view.legs;
  const stText = st === "error" ? <span className="wst err">{t("需处理")}</span>
    : st === "stale" ? <span className="wst warn">{t("行情中断")}</span>
    : st === "watch" ? <span className="wst">{t("只看行情")}</span>
    : st === "pause" ? <span className="wst">{t("暂停")}</span>
    : st === "reduce" ? <span className="wst">{t("只减仓")}</span> : null;
  const mid = view.ratio ? view.ratioText?.open ?? "--" : bpsText(view.midBps);
  const lines = !record ? "—" : view.ratio ? `${view.ratioText?.entry ?? "--"} / ${view.ratioText?.exit ?? "--"}` : `${bpsText(view.entryBps)} / ${bpsText(view.exitBps)}`;
  return (
    <div className={`wrow st-${st === "reduce" ? "run" : st} ${selected ? "sel" : ""}`} data-card={item.id} role="option" aria-selected={selected} tabIndex={-1}
      aria-label={t("{0} {1} 对 {2}", [view.name, a.short, b.short])}
      onClick={() => onSelect(item.id)} onContextMenu={(e) => { e.preventDefault(); onMenu(item.id, e.clientX, e.clientY); }}>
      <span className="wav"><PairIcon a={a.base} b={b.base} /><span className={`dot ${st === "reduce" ? "run" : st}`} title={STATUS_TIP[st]} /></span>
      <div className="wr">
        <div className="wl">
          <div className="wname" title={view.name}><span>{view.name}</span>{view.ratio ? <span className="tagm">{t("比值")}</span> : null}{stText}{view.hasPosition ? <span className="wpos">{t("持仓")}</span> : null}</div>
          <div className={`num wv ${view.entryHit ? "hit" : view.exitHit ? "hitx" : ""} ${view.stale ? "mute" : ""}`}>{mid}</div>
        </div>
        <div className="wl">
          <div className="wlegs"><MarketBadge market={a.market} /><span className="wp">{productShort(a.market, true)}</span><span className="x">⇄</span><MarketBadge market={b.market} /><span className="wp">{productShort(b.market, true)}</span></div>
          <div className="num v2" title={record ? t("入场线 / 出场线") : t("没有规则")}>{lines}</div>
        </div>
      </div>
      <button type="button" className="wmore" aria-label={t("更多操作")} title={t("更多操作")}
        onClick={(e) => { e.stopPropagation(); const r = e.currentTarget.getBoundingClientRect(); onMenu(item.id, r.left, r.bottom + 2); }}>⋯</button>
    </div>
  );
});

export function WatchList({ items, selectedId, onSelect, onMenu, onAdd }: {
  items: WatchItem[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  onMenu: (id: string, x: number, y: number) => void;
  onAdd: () => void;
}) {
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const ordered = useMemo(() => orderItems(items), [items]);
  const pass = FILTERS.find(([k]) => k === filter)![2];
  const q = query.trim().toUpperCase();
  const shown = ordered.filter((x) => pass(x) && (!q || `${x.view.name} ${x.view.legs[0].pair} ${x.view.legs[1].pair} ${x.view.legs[0].short} ${x.view.legs[1].short}`.toUpperCase().includes(q)));
  return (
    <aside className="pane watch" aria-label={t("自选价差")}>
      <div className="ph"><span className="pt">{t("自选")}</span><span className="pc num">{items.length}</span>
        <input className="search" placeholder={t("筛选")} aria-label={t("筛选自选")} value={query} onChange={(e) => setQuery(e.target.value)} /></div>
      {items.length ? <Summary items={items} onSelect={onSelect} /> : null}
      <div className="chips" id="watch-chips">
        {FILTERS.map(([k, label, f]) => {
          const n = items.filter(f).length;
          return <button key={k} type="button" className={`chip ${filter === k ? "on" : ""}`} data-v={k} onClick={() => setFilter(k)}>{label}<span className={`n ${k === "attn" && n ? "attn" : ""}`}>{n}</span></button>;
        })}
      </div>
      <div className="whead"><span>{t("价差")}</span><span>{t("中位价差")}</span></div>
      <div className="wbody" role="listbox" aria-label={t("自选价差列表")}>
        {shown.map((item) => <Row key={item.id} item={item} selected={item.id === selectedId} onSelect={onSelect} onMenu={onMenu} />)}
        {!items.length ? <div className="wempty"><b>{t("还没有价差")}</b><button type="button" className="btn primary sm" onClick={onAdd}>{t("+ 添加价差")}</button></div>
          : !shown.length ? <div className="wempty">{t("没有符合筛选的价差")}</div> : null}
      </div>
    </aside>
  );
}
