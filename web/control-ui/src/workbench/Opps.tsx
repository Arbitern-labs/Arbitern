//! 机会页（方案 I 原型）：上游推送（机会服务器）的全部两腿组合，整页表格 + 右侧详情抽屉。
//! 工具栏按币搜索、组合类型、成交额、交易所与“只看未加入自选”筛选；列可排序，鼠标停在表格上时保持行顺序只刷新数值；
//! 只渲染可见行。选中一行看两腿盘口、加入前检查与下一步（加入自选 / 加入并设置规则 / 打开已在自选的价差）。
//! 数据由工作台按 1 秒轮询传入；后端没有接入机会源时显示“机会源未接入”。加入自选沿用添加价差的同一流程。
//! 盘口展示为单个标的的 USDT 比较价；原生币对身份和数量单位只用于加入前检查。
//! 价差榜与费率榜各有一条置顶队列（仅存于此浏览器）：置顶行不受筛选影响，按最近置顶在前排在当前榜单最上方。
//! 不负责订阅行情与下单：加入自选后由本程序自己订阅两条腿并按规则执行。
import { PushPin } from "@phosphor-icons/react";
import { useEffect, useMemo, useRef, useState } from "react";
import { createOpportunity, getOpportunityFeed } from "../api/control-api";
import type { HedgingRecord, OpportunityFeed, OpportunityView, Venue } from "../api/contracts";
import { VENUE_LABELS, VenueLogo } from "../VenueLogo";
import { isAbort, message } from "../hedgingModel";
import { PRODUCTS, baseOf, defaultBasis, fmtVol, marketId, pairNotes, productOf, useCoinNameMappings, useWalletRoutes, watchedPair, legLong, type AddCommit } from "./AddSpread";
import { legShort } from "./cardModel";
import { allPairs, feedVenues, type OppKind, type OppRow } from "./oppModel";
import { t } from "../i18n";
import { usePageVisible } from "../usePageVisible";

const VOL_STEPS: Array<[number, string]> = [[0, t("不限")], [1e6, t("≥ 100 万")], [1e7, t("≥ 1000 万")]];
const KINDS: Array<["all" | OppKind, string]> = [["all", t("全部")], ["sc", t("现货⇄合约")], ["cc", t("合约⇄合约")], ["ss", t("现货⇄现货")]];
type SortKey = "base" | "mid" | "carry" | "vol" | "age";
const COLS: Array<[string, string, string]> = [
  ["pin", "", "opincol"], ["base", t("币"), ""], ["legs", t("两腿 · 买 / 卖"), ""], ["fund", t("两腿资金费 · 周期 · 剩余"), ""], ["carry", t("资金费差（卖−买 · 8h）"), "r"], ["mid", t("中位价差"), "r"],
  ["vol", t("成交额 · 较小腿 24h"), "r"], ["age", t("推送"), "r"], ["act", "", "r"],
];
const SORT: Record<SortKey, (r: OppRow) => number | string> = {
  base: (r) => r.base, mid: (r) => r.mid, carry: (r) => r.carry ?? -1e9, vol: (r) => r.vol ?? -1, age: (r) => -r.coin.observed_at,
};
type Board = "spread" | "carry";
type Pins = Record<Board, string[]>;
const PINS_KEY = "arbitern.wb.opp-pins";
const loadPins = (): Pins => {
  try {
    const v = JSON.parse(localStorage.getItem(PINS_KEY) ?? "null") as Partial<Pins> | null;
    const ok = (a: unknown) => (Array.isArray(a) ? a.filter((x): x is string => typeof x === "string") : []);
    return { spread: ok(v?.spread), carry: ok(v?.carry) };
  } catch { return { spread: [], carry: [] }; }
};
const RH = 52;
/** 每页条数；上游每个榜单只取前 100 行，价差与费率两种排序共用。 */
const PAGE_SIZE = 25;
const fmt = (v: number, d: number) => v.toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
const fmtS = (v: number, d: number) => `${v > 0 ? "+" : v < 0 ? "−" : ""}${fmt(Math.abs(v), d)}`;
const ageText = (t: number) => { const a = (Date.now() - t) / 1000; return a < 1 ? "<1s" : `${Math.round(a)}s`; };
const legName = (l: OppRow["A"]) => legShort(marketId(l) ?? `${l.venue}-${l.market_type}`);

/** 一条腿一行：买/卖色块 + 交易所标识 + 产品标签 + 品种。两腿上下排布。 */
function LegLine({ l, side }: { l: OppRow["A"]; side: "a" | "b" }) {
  return (
    <div className="oleg">
      <i className={`oside ${side}`} title={side === "a" ? t("买入腿") : t("卖出腿")} />
      <VenueLogo venue={l.venue} />
      <span className="oven">{VENUE_LABELS[l.venue]}</span>
      <span className="oprod">{PRODUCTS[productOf(l) ?? "perp"]}</span>
      <span className="oins num">{l.instrument}</span>
    </div>
  );
}

const countdown = (at: number | null | undefined) => {
  if (at == null) return null;
  const s = Math.floor((at - Date.now()) / 1000);
  if (s <= 0) return t("结算中");
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
  return h > 0 ? `${h}h${String(m).padStart(2, "0")}m` : m > 0 ? `${m}m${String(s % 60).padStart(2, "0")}s` : `${s}s`;
};

/** 每条腿各自的 费率 / 周期 / 剩余时间，与左侧两腿逐行对齐；现货没有资金费。 */
function FundingLine({ l }: { l: OppRow["A"] }) {
  const rate = l.funding_rate == null ? null : Number(l.funding_rate) * 100;
  if (rate == null || !Number.isFinite(rate)) return <div className="ofund none">{l.kind === "spot" ? t("不适用（现货）") : t("上游暂无资金费")}</div>;
  const left = countdown(l.next_funding_at);
  return (
    <div className="ofund">
      <b className={`num ${rate > 0 ? "up" : rate < 0 ? "down" : ""}`}>{fmtS(rate, 4)}%</b>
      <span className="num">{l.funding_interval_hours ?? "—"}h</span>
      <span className="num">{left ?? "—"}</span>
    </div>
  );
}

/** 机会源轮询：机会页打开时每秒取一次推送，其他页面只为顶栏数量每分钟取一次；页签隐藏时暂停。
 *  后端没有接入机会源（null）时改为每分钟检查一次。count 为组合数（顶栏用）。 */
export function useOpportunityFeed(active: boolean) {
  const [feed, setFeed] = useState<OpportunityFeed | null | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    let timer = 0;
    const tick = () => void getOpportunityFeed(controller.signal)
      .then((f) => { setFeed(f); setError(null); timer = window.setTimeout(tick, f && active ? 1000 : 60_000); })
      .catch((r: unknown) => { if (isAbort(r)) return; setError(message(r, t("机会读取失败"))); timer = window.setTimeout(tick, 5000); });
    tick();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [active, visible]);
  const count = useMemo(() => (feed ? feed.coins.reduce((n, c) => n + (c.legs.length * (c.legs.length - 1)) / 2, 0) : 0), [feed]);
  return { feed, error, count };
}

function Carry({ r, big }: { r: OppRow; big?: boolean }) {
  if (r.mixed) return <span className="mute" title={t("两腿结算周期不同，不直接相减")}>{t("周期不同")}</span>;
  if (r.carry == null) return <span className="mute" title={t("至少一条腿没有资金费数据，不计算差值")}>—</span>;
  return <span title={t("卖出腿费率 − 买入腿费率，两腿各自按 8h 折算；正数表示持仓每 8h 的资金费净收入")}><span className={r.carry > 0 ? "up" : r.carry < 0 ? "down" : ""}>{fmtS(r.carry, 4)}%</span><span className="mute" style={{ fontSize: big ? 12 : 11 }}> / {r.period}h</span></span>;
}

export function OppsPage({ theme, feed, error, watches, records, onCommitted, onOpenExisting }: {
  theme: "dark" | "light";
  /** undefined：正在读取；null：后端没有接入机会源。 */
  feed: OpportunityFeed | null | undefined;
  error: string | null;
  watches: OpportunityView[];
  records: HedgingRecord[];
  onCommitted: (c: AddCommit) => void | Promise<void>;
  onOpenExisting: (id: string) => void;
}) {
  const [q, setQ] = useState("");
  const [kind, setKind] = useState<"all" | OppKind>("all");
  const [minVol, setMinVol] = useState(0);
  const { wallet, accounts } = useWalletRoutes();
  const venuesAll = useMemo(() => feedVenues(feed ?? null, accounts.map((a) => a.venue)), [feed, accounts]);
  const [off, setOff] = useState<Set<Venue>>(new Set());
  const [onlyNew, setOnlyNew] = useState(false);
  const [sort, setSort] = useState<{ k: SortKey; dir: 1 | -1 }>({ k: "mid", dir: -1 });
  const [sel, setSel] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [page, setPage] = useState(0);
  const [pins, setPins] = useState<Pins>(loadPins);
  useEffect(() => {
    try { localStorage.setItem(PINS_KEY, JSON.stringify(pins)); }
    catch { /* 浏览器禁用存储时，置顶仍在本次页面内生效。 */ }
  }, [pins]);
  const board: Board = sort.k === "carry" ? "carry" : "spread";
  const pinned = pins[board];
  const togglePin = (key: string) => setPins((p) => ({ ...p, [board]: p[board].includes(key) ? p[board].filter((k) => k !== key) : [key, ...p[board]] }));
  const hover = useRef(false);
  const order = useRef<string[]>([]);
  const lastCtl = useRef("");
  const boxRef = useRef<HTMLDivElement>(null);
  const mappings = useCoinNameMappings();

  const all = useMemo(() => allPairs(feed ?? null), [feed]);
  const rows = useMemo(() => {
    const k = q.trim().toUpperCase();
    // 当前榜单的置顶行按队列顺序固定在最前，不受筛选影响；上游暂时没有推送的置顶对不显示，但保留在队列里。
    const pinSet = new Set(pinned);
    const byKey = new Map(all.map((r) => [r.key, r]));
    const top = pinned.flatMap((key) => byKey.get(key) ?? []);
    const list = all.filter((r) => !pinSet.has(r.key) && (!k || r.base.toUpperCase().includes(k)) && (kind === "all" || r.kind === kind) && (r.vol ?? 0) >= minVol
      && !off.has(r.A.venue) && !off.has(r.B.venue) && (!onlyNew || !watchedPair(r.A, r.B, watches, records)));
    // 鼠标停在表格上且只是推送更新时：保持上一次的顺序，只刷新数值，避免点选时行跳走；
    // 用户改了排序或筛选则立即按新条件重排（与原型 computeOpps(force) 一致）。
    const ctl = JSON.stringify([q, kind, minVol, [...off], onlyNew, sort, pinned]);
    const userChanged = ctl !== lastCtl.current;
    lastCtl.current = ctl;
    if (hover.current && !userChanged && order.current.length) {
      const idx = new Map(order.current.map((key, i) => [key, i]));
      return [...top, ...list.sort((x, y) => (idx.get(x.key) ?? 1e9) - (idx.get(y.key) ?? 1e9))];
    }
    const f = SORT[sort.k];
    list.sort((x, y) => { const a = f(x), b = f(y); return (a < b ? -1 : a > b ? 1 : 0) * sort.dir; });
    order.current = list.map((r) => r.key);
    return [...top, ...list];
  }, [all, q, kind, minVol, off, onlyNew, sort, pinned, watches, records]);
  const row = sel ? all.find((r) => r.key === sel) ?? null : null;

  // 筛选或排序改变时回到第一页；轮询推送只刷新数值，不翻页。
  const view = JSON.stringify([q, kind, minVol, [...off], onlyNew, sort]);
  useEffect(() => setPage(0), [view]);
  const pages = Math.max(1, Math.ceil(rows.length / PAGE_SIZE));
  const pageIdx = Math.min(page, pages - 1);
  /* 与原型一致：↑ ↓ 在表格里移动选中行，Esc 关闭详情 */
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.target as HTMLElement | null)?.closest("input, textarea, select") || document.querySelector(".wbp .scrim")) return;
      if (e.key === "Escape" && sel) { setSel(null); return; }
      if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
      if (!rows.length) return;
      e.preventDefault();
      const i = rows.findIndex((r) => r.key === sel), j = i < 0 ? 0 : Math.max(0, Math.min(rows.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)));
      setSel(rows[j].key);
      setPage(Math.floor(j / PAGE_SIZE));
      const box = boxRef.current, top = (j % PAGE_SIZE) * RH, head = 24;
      if (box) { if (top < box.scrollTop) box.scrollTop = top; else if (top + RH > box.scrollTop + box.clientHeight - head) box.scrollTop = top + RH - box.clientHeight + head; }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [rows, sel]);

  /** 加入自选：与添加价差同一流程；开平依据默认值也一致（两腿标的不同且卖出腿不是现货时按比值）。 */
  const commit = async (r: OppRow, mode: "watch" | "rule", stay: boolean) => {
    setBusy(true); setNote(null);
    try {
      const created = await createOpportunity({ first: r.A, second: r.B });
      const basis = defaultBasis(r.A, r.B, mappings);
      await onCommitted({ mode, opportunityId: created.opportunity_id, a: r.A, b: r.B, basis, stay });
    } catch (e: unknown) { setNote(message(e, t("加入自选失败"))); } finally { setBusy(false); }
  };

  if (feed === null) return (
    <section className="wbp opage" data-theme={theme} aria-label={t("机会")}>
      <div className="oempty" style={{ margin: "auto" }}><b style={{ display: "block", fontSize: 14, marginBottom: 6, color: "var(--text)" }}>{t("机会源未接入")}</b>
        
        {t("机会由上游的机会服务器推送全市场的两腿组合，接入后在这里挑选并加入自选。")}<br />{t("现在可以用右上角“添加价差”手动选择两条腿。")}</div>
    </section>
  );

  const visible = rows.slice(pageIdx * PAGE_SIZE, (pageIdx + 1) * PAGE_SIZE);
  const last = feed?.coins.length ? Math.max(...feed.coins.map((c) => c.observed_at)) : null;
  const sortBy = (k: SortKey) => setSort((o) => ({ k, dir: o.k === k ? (o.dir === 1 ? -1 : 1) : k === "base" ? 1 : -1 }));
  const w = row ? watchedPair(row.A, row.B, watches, records) : null;
  const miss = row ? [row.A, row.B].filter((m) => !wallet(m)) : [];

  return (
    <section className="wbp opage" data-theme={theme} aria-label={t("机会")}>
      <div className="otool">
        <input className="search" style={{ margin: 0, width: 150 }} placeholder={t("搜索币")} aria-label={t("搜索币")} value={q} onChange={(e) => setQ(e.target.value)} />
        <div className="grp"><span>{t("组合")}</span><div className="seg">{KINDS.map(([k, l]) => <button key={k} type="button" className={kind === k ? "on" : ""} onClick={() => setKind(k)}>{l}</button>)}</div></div>
        <div className="grp"><span>{t("榜单")}</span><div className="seg">
          <button type="button" className={sort.k === "carry" ? "" : "on"} onClick={() => setSort({ k: "mid", dir: -1 })}>{t("价差")}</button>
          <button type="button" className={sort.k === "carry" ? "on" : ""} onClick={() => setSort({ k: "carry", dir: -1 })}>{t("费率")}</button></div></div>
        <div className="grp"><span>{t("成交额")}</span><div className="seg">{VOL_STEPS.map(([v, l]) => <button key={v} type="button" className={minVol === v ? "on" : ""} onClick={() => setMinVol(v)}>{l}</button>)}</div></div>
        <div className="grp"><span>{t("交易所")}</span><div style={{ display: "flex", gap: 3, flexWrap: "wrap" }}>{venuesAll.map((v) => (
          <button key={v} type="button" className={`chip ${off.has(v) ? "" : "on"}`} title={t("两条腿都在所选交易所内才显示")}
            onClick={() => setOff((s) => { const n = new Set(s); if (n.has(v)) n.delete(v); else n.add(v); return n; })}><VenueLogo venue={v} />{VENUE_LABELS[v]}</button>))}</div></div>
        <label className="check" style={{ margin: 0 }}><input type="checkbox" checked={onlyNew} onChange={(e) => setOnlyNew(e.target.checked)} />{t("只看未加入自选")}</label>
        <div className="src">{error ? <span className="down">{error}</span> : <><i />{t("上游推送 ·")} {fmt(rows.length, 0)}  {t("组")}{pinned.length ? t(" · 置顶 {0}", [pinned.length]) : ""}  {t("· 最近")} {last == null ? "—" : ageText(last)}</>}</div>
      </div>
      <div className={`omain ${row ? "has-sel" : ""}`}>
        <div className="ovirt" ref={boxRef}
          onMouseEnter={() => { hover.current = true; }} onMouseLeave={() => { hover.current = false; }}>
          <table className="g">
            <thead><tr>{COLS.map(([k, l, c]) => {
              const sortable = k in SORT, on = sort.k === k;
              return <th key={k} className={`${c} ${sortable ? "sortable" : ""} ${on ? "sorted" : ""}`} onClick={sortable ? () => sortBy(k as SortKey) : undefined}>{l}{on ? (sort.dir < 0 ? " ↓" : " ↑") : ""}</th>;
            })}</tr></thead>
            <tbody>
              {feed === undefined ? <tr><td colSpan={9}><div className="oempty">{t("正在读取机会…")}</div></td></tr>
                : !rows.length ? <tr><td colSpan={9}><div className="oempty">{t("没有符合条件的组合")}</div></td></tr> : <>
                  {visible.map((r) => {
                    const wid = watchedPair(r.A, r.B, watches, records);
                    const isPin = pinned.includes(r.key);
                    return (
                      <tr key={r.key} className={`clk ${isPin ? "pinrow" : ""} ${sel === r.key ? "selrow" : ""}`} onClick={() => setSel(sel === r.key ? null : r.key)}>
                        <td className="opincol" onClick={(e) => e.stopPropagation()}>
                          <button type="button" className={`btn ghost icon opin ${isPin ? "on" : ""}`} aria-pressed={isPin}
                            aria-label={isPin ? t("取消置顶") : t("置顶")} title={isPin ? t("取消置顶（{0}榜）", [board === "carry" ? t("费率") : t("价差")]) : t("置顶到{0}榜（仅此浏览器）", [board === "carry" ? t("费率") : t("价差")])}
                            onClick={() => togglePin(r.key)}><PushPin size={18} weight={isPin ? "fill" : "regular"} /></button></td>
                        <td><b style={{ fontWeight: 500 }}>{r.base}</b></td>
                        <td><LegLine l={r.A} side="a" /><LegLine l={r.B} side="b" /></td>
                        <td><FundingLine l={r.A} /><FundingLine l={r.B} /></td>
                        <td className="r num"><Carry r={r} /></td>
                        <td className={`r num omid ${r.mid >= 0.3 ? "acc" : ""}`}>{fmtS(r.mid, 3)}%</td>
                        <td className="r num">{fmtVol(r.vol)}</td>
                        <td className="r num mute">{ageText(r.coin.observed_at)}</td>
                        <td className="r" onClick={(e) => e.stopPropagation()}>{wid
                          ? <button type="button" className="btn ghost sm" onClick={() => onOpenExisting(wid)}>{t("已在自选 →")}</button>
                          : <button type="button" className="btn sm" disabled={busy} onClick={() => void commit(r, "watch", true)}>{t("＋ 自选")}</button>}</td>
                      </tr>);
                  })}
                </>}
            </tbody>
          </table>
          {rows.length > PAGE_SIZE ? (
            <div className="opager" style={{ display: "flex", gap: 8, alignItems: "center", justifyContent: "center", padding: "10px 0" }}>
              <button type="button" className="btn ghost sm" disabled={pageIdx === 0} onClick={() => setPage(pageIdx - 1)}>{t("上一页")}</button>
              <span className="mute num">{pageIdx + 1} / {pages}</span>
              <button type="button" className="btn ghost sm" disabled={pageIdx >= pages - 1} onClick={() => setPage(pageIdx + 1)}>{t("下一页")}</button>
            </div>
          ) : null}
        </div>
        {row ? (
          <aside className="odrawer" aria-label={t("机会详情")}>
            <div className="ph"><span className="pt">{row.base}</span><span className="dim" style={{ fontSize: 12 }}>{legName(row.A)} ⇄ {legName(row.B)}</span>
              <span className="ph-r"><button type="button" className="btn ghost icon sm" aria-label={t("关闭详情")} onClick={() => setSel(null)}>✕</button></span></div>
            <div className="osnap" style={{ gridTemplateColumns: "repeat(2,minmax(0,1fr))" }}>
              <div style={{ borderBottom: "1px solid var(--line)" }}><div className="k">{t("中位价差")}</div><div className="v">{fmtS(row.mid, 3)}%</div></div>
              <div style={{ borderBottom: "1px solid var(--line)", borderRight: 0 }}><div className="k">{t("资金费差")}</div><div className="v"><Carry r={row} big /></div></div>
              <div><div className="k">{t("成交额 · 较小腿 24h")}</div><div className="v">{fmtVol(row.vol)}</div></div>
              <div style={{ borderRight: 0 }}><div className="k">{t("上游推送")}</div><div className="v">{ageText(row.coin.observed_at)}</div></div>
            </div>
            <div className="rsec"><h4>{t("两腿")}</h4><table className="g"><thead><tr><th>{t("腿")}</th><th>{t("交易所 · 品种")}</th><th className="r">{t("买一 · USDT")}</th><th className="r">{t("卖一 · USDT")}</th></tr></thead>
              <tbody>{([[row.A, "a", t("A 买")], [row.B, "b", t("B 卖")]] as const).map(([l, k, t]) => (
                <tr key={k}><td><span className={`legtag ${k}`}>{t}</span></td><td>{legName(l)} <span className="mute num" style={{ fontSize: 11 }}>{l.instrument}</span></td>
                  <td className="r num">{l.bid}</td><td className="r num">{l.ask}</td></tr>))}</tbody></table></div>
            <div className="rsec"><h4>{t("加入前检查")}</h4><div className="notes">{pairNotes(row.A, row.B, wallet, mappings).map(([c, t], i) => <div key={i} className={`note ${c}`}>{t}</div>)}</div></div>
            <div className="rsec"><h4>{t("下一步")}</h4>
              {w ? <><p className="dim" style={{ margin: "0 0 10px", fontSize: 12 }}>{t("这一对已在自选中。")}</p>
                <button type="button" className="btn primary" onClick={() => onOpenExisting(w)}>{t("打开自选中的价差")}</button></>
                : <div className="dz"><button type="button" className="btn" disabled={busy} onClick={() => void commit(row, "watch", false)}>{t("加入自选")}</button>
                  <span title={miss.length ? t("{0} 没有可用钱包", [miss.map(legLong).join("、")]) : t("加入后直接编辑规则")}>
                    <button type="button" className="btn primary" disabled={busy || miss.length > 0} onClick={() => void commit(row, "rule", false)}>{t("加入并设置规则")}</button></span></div>}
              {note ? <div className="fhint" style={{ marginTop: 10, color: "var(--down)" }}>{note}</div> : null}
              <div className="fhint" style={{ marginTop: 10 }}>{t("机会由上游推送，这里只用于挑选。加入自选后，由本程序订阅两条腿的逐笔盘口并按规则执行。")}</div></div>
          </aside>) : null}
      </div>
    </section>
  );
}
