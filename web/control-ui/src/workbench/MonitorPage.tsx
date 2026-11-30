//! 截面价差监控页：以 iframe 嵌入 `public/monitors/xsec.html`（由存储芯片 demo 改写，页面与样式沿用 demo），本模块只做它与工作台之间的桥。
//! 监控组（一组可能共振的品种，任意交易所 / 产品，2–8 个）保存在本浏览器，预设「存储芯片」组；编辑弹窗复用添加价差的品种搜索。
//! 经 postMessage 把监控组、选中组、已在自选的市场对、界面语言与明暗主题发给监控页；收到“加入自选”时按买偏便宜 / 卖偏贵创建监控组合，
//! 按比值显示的组合把监控页给出的窗口起点比值（买入腿 / 卖出腿）存为回归比例，使卡片显示的偏离与监控页一致，而不是从加入时刻的 0 开始；
//! 与机会页同一流程。行情读取与偏离计算都在监控页内（后端分钟线接口），本模块不计算、不下单。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createOpportunity } from "../api/control-api";
import type { HedgingRecord, OpportunityView, RegisteredMarketView } from "../api/contracts";
import { VENUE_LABELS } from "../VenueLogo";
import { isFuturesRatioPosition, message } from "../hedgingModel";
import { ratioRegressionBase } from "./cardModel";
import { currentLanguage, t } from "../i18n";
import { regressionFromRatio } from "./ruleDraft";
import { PRODUCTS, baseOf, defaultBasis, marketId, productOf, same, useCoinNameMappings, useMarketSearch, watchedPair, type AddCommit, type Product } from "./AddSpread";

type Member = Pick<RegisteredMarketView, "venue" | "market_type" | "kind" | "instrument" | "base_asset" | "quote_asset">;
interface Group { id: string; name: string; members: Member[] }

const MAX_MEMBERS = 8;
const STORE_KEY = "arbitern.wb.xsec-groups";
const SELECTED_KEY = "arbitern.wb.xsec-selected";
const perp = (instrument: string, base: string): Member => ({ venue: "binance", market_type: "usdm_futures", kind: "contract", instrument, base_asset: base, quote_asset: "USDT" });
/** 预设组：原 demo 的四只币安美股永续，只作演示，可以改成员或删除。 */
const PRESET: Group[] = [{ id: "preset-memory", name: t("存储芯片"), members: [perp("MUUSDT", "MU"), perp("SNDKUSDT", "SNDK"), perp("SKHYUSDT", "SKHY"), perp("WDCUSDT", "WDC")] }];
const memberKey = (m: Member) => `${m.venue}:${m.market_type}:${m.instrument}`;
const load = <T,>(key: string, fallback: T): T => { try { const v = localStorage.getItem(key); return v ? JSON.parse(v) as T : fallback; } catch { return fallback; } };
const save = (key: string, v: unknown) => { try { localStorage.setItem(key, JSON.stringify(v)); } catch { /* 浏览器禁用存储时只在本次页面内生效 */ } };
/** 初始语言与主题放进 URL 供首帧使用；之后的主题切换走 postMessage，不重载 iframe。 */
const srcFor = (theme: "dark" | "light") => `/monitors/xsec.html?lang=${currentLanguage() === "en" ? "en" : "zh-Hans"}&theme=${theme}`;

/** 监控组编辑：组名与成员（从品种目录搜索，可跨交易所 / 产品）。 */
function GroupEditor({ initial, onSave, onDelete, onClose }: { initial: Group; onSave: (g: Group) => void; onDelete?: () => void; onClose: () => void }) {
  const [g, setG] = useState(initial);
  const [q, setQ] = useState("");
  const [prod, setProd] = useState<"all" | Product>("all");
  const { sorted, searching, searchError } = useMarketSearch(q, prod);
  const has = (m: Member) => g.members.some((x) => same(x, m));
  const toggle = (m: Member) => setG((cur) => has(m)
    ? { ...cur, members: cur.members.filter((x) => memberKey(x) !== memberKey(m)) }
    : cur.members.length >= MAX_MEMBERS ? cur
      : { ...cur, members: [...cur.members, { venue: m.venue, market_type: m.market_type, kind: m.kind, instrument: m.instrument, base_asset: m.base_asset, quote_asset: m.quote_asset }] });
  const canSave = g.name.trim() && g.members.length >= 2;
  return (
    <div className="scrim" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <div className="modal" role="dialog" aria-modal="true" aria-label={t("编辑监控组")}>
        <div className="mhead"><h3>{initial.members.length ? t("编辑监控组") : t("新建监控组")}</h3><button type="button" className="btn ghost icon" aria-label={t("关闭")} onClick={onClose}>✕</button></div>
        <div className="mbody">
          <div className="srow"><input aria-label={t("组名")} placeholder={t("组名，如 存储芯片、L2 币")} value={g.name} onChange={(e) => setG({ ...g, name: e.target.value })} /></div>
          <div className="xpicked">
            {g.members.length ? g.members.map((m) => (
              <span key={memberKey(m)} className="pill xpill"><b>{baseOf(m)}</b><span className="mute">{VENUE_LABELS[m.venue]} {PRODUCTS[productOf(m) ?? "perp"]} · {m.instrument}</span>
                <button type="button" className="clr" aria-label={t("移除")} onClick={() => toggle(m)}>×</button></span>))
              : <span className="mute">{t("还没有成员：在下方搜索并点选，至少 2 个，最多 {0} 个。", [MAX_MEMBERS])}</span>}
          </div>
          <div className="srow">
            <input autoComplete="off" spellCheck={false} aria-label={t("搜索品种")} value={q} placeholder={t("搜索成员：币名或完整原生品种，如 MU、BTC、SOLUSDT")} onChange={(e) => setQ(e.target.value)} />
            <div className="seg">{([["all", t("全部")], ["spot", t("现货")], ["perp", t("永续")], ["delivery", t("交割")]] as const).map(([k, l]) => (
              <button key={k} type="button" className={prod === k ? "on" : ""} onClick={() => setProd(k)}>{l}</button>))}</div>
          </div>
          <div className="results">
            {sorted.length ? <table className="g"><thead><tr><th>{t("交易所")}</th><th>{t("产品")}</th><th>{t("原生品种")}</th><th>{t("标的")}</th><th>{t("计价")}</th><th className="r" /></tr></thead><tbody>
              {sorted.slice(0, 80).map((m) => {
                const on = has(m), full = !on && g.members.length >= MAX_MEMBERS;
                return <tr key={memberKey(m)} className={`clk ${on ? "selrow" : ""} ${full ? "dis" : ""}`} onClick={() => !full && toggle(m)}>
                  <td>{VENUE_LABELS[m.venue]}</td><td>{PRODUCTS[productOf(m)!]}</td><td className="num">{m.instrument}</td><td>{baseOf(m)}</td><td>{m.quote_asset ?? "—"}</td>
                  <td className="r">{on ? t("已加入 ✓") : full ? t("已满") : t("＋ 加入")}</td></tr>;
              })}</tbody></table>
              : <div className="tempty">{searching ? t("正在搜索…") : searchError ?? t("没有找到「{0}」。", [q])}</div>}
          </div>
        </div>
        <div className="mfoot">
          {onDelete ? <button type="button" className="btn ghost" style={{ marginRight: "auto", color: "var(--down)" }} onClick={onDelete}>{t("删除这个组")}</button> : null}
          {!canSave ? <span className="why" style={{ color: "var(--text-3)" }}>{g.name.trim() ? t("至少需要 2 个成员") : t("请填写组名")}</span> : null}
          <button type="button" className="btn" onClick={onClose}>{t("取消")}</button>
          <button type="button" className="btn primary" disabled={!canSave} onClick={() => onSave({ ...g, name: g.name.trim() })}>{t("保存")}</button>
        </div>
      </div>
    </div>
  );
}

export function MonitorPage({ theme, watches, records, onCommitted, onOpenExisting }: {
  theme: "dark" | "light";
  watches: OpportunityView[];
  records: HedgingRecord[];
  onCommitted: (c: AddCommit) => void | Promise<void>;
  onOpenExisting: (id: string) => void;
}) {
  const [groups, setGroups] = useState<Group[]>(() => load(STORE_KEY, PRESET));
  const [selected, setSelected] = useState<string | null>(() => load(SELECTED_KEY, null));
  const [editing, setEditing] = useState<Group | null>(null);
  const frame = useRef<HTMLIFrameElement>(null);
  const [src] = useState(() => srcFor(theme));
  const mappings = useCoinNameMappings();
  useEffect(() => save(STORE_KEY, groups), [groups]);
  useEffect(() => save(SELECTED_KEY, selected), [selected]);
  const current = groups.find((g) => g.id === selected) ?? groups[0] ?? null;

  /** 发给监控页的状态：成员带后端市场 id 与显示名；watched 为“买腿|卖腿 → 卡片 id”；
   *  bases 为同一键 → 卡片的比值回归比例（只含按比值显示且已设回归比例的卡片），监控页据此显示与卡片同口径的偏离。 */
  const state = useMemo(() => {
    const watched: Record<string, string> = {}, bases: Record<string, number> = {};
    for (const g of groups) for (const a of g.members) for (const b of g.members) {
      if (a === b) continue;
      const id = watchedPair(a, b, watches, records);
      if (!id) continue;
      const key = `${memberKey(a)}|${memberKey(b)}`;
      watched[key] = id;
      const record = id.startsWith("w:") ? null : records.find((r) => r.hedging.id === id);
      const base = record ? (isFuturesRatioPosition(record) ? ratioRegressionBase(record) : null) : Number(watches.find((w) => `w:${w.id}` === id)?.regression_ratio);
      if (base != null && base > 0) bases[key] = base;
    }
    return {
      type: "xsec:state", selected: current?.id ?? null, watched, bases, theme, lang: currentLanguage() === "en" ? "en" : "zh-Hans",
      groups: groups.map((g) => ({ id: g.id, name: g.name, members: g.members.map((m) => ({
        id: memberKey(m), market: marketId(m), marketType: m.market_type, instrument: m.instrument, venue: m.venue, base: baseOf(m),
        venueLabel: VENUE_LABELS[m.venue], product: PRODUCTS[productOf(m) ?? "perp"],
      })) })),
    };
  }, [groups, current?.id, watches, records, theme]);
  /* 行情与策略轮询会不断换新 watches / records 引用，但发给监控页的内容很少变化；
     只在内容变化时发送，避免监控页每次都整页重绘。监控页就绪时总是补发一次。 */
  const stateText = useMemo(() => JSON.stringify(state), [state]);
  const sent = useRef<string | null>(null);
  const post = useCallback(() => {
    sent.current = stateText;
    frame.current?.contentWindow?.postMessage(state, window.location.origin);
  }, [state, stateText]);
  useEffect(() => { if (sent.current !== stateText) post(); }, [post, stateText]);

  const reply = (msg: Record<string, unknown>) => frame.current?.contentWindow?.postMessage(msg, window.location.origin);
  const addWatch = async (cheapId: string, richId: string, anchorRatio: unknown) => {
    const cheap = current?.members.find((m) => memberKey(m) === cheapId), rich = current?.members.find((m) => memberKey(m) === richId);
    if (!cheap || !rich) return;
    try {
      const basis = defaultBasis(cheap, rich, mappings);
      const regression = basis === "ratio" && typeof anchorRatio === "number" ? regressionFromRatio(anchorRatio) : null;
      const created = await createOpportunity({ first: cheap, second: rich, ...(regression ? { regression_ratio: regression } : {}) });
      await onCommitted({ mode: "watch", opportunityId: created.opportunity_id, a: cheap, b: rich, basis, stay: true });
      reply({ type: "xsec:watch-result", ok: true, message: regression
        ? t("已加入自选（买 {0}、卖 {1}）；卡片以窗口起点的比值 {2} 为回归比例。", [baseOf(cheap), baseOf(rich), regression])
        : t("已加入自选（买 {0}、卖 {1}）。", [baseOf(cheap), baseOf(rich)]) });
    } catch (e: unknown) { reply({ type: "xsec:watch-result", ok: false, message: message(e, t("加入自选失败")) }); }
  };
  const newGroup = (): Group => ({ id: `g-${Date.now().toString(36)}`, name: "", members: [] });

  // 监控页发来的请求：就绪、切换组、编辑 / 新建组、加入自选、打开已在自选的价差。
  const handler = useRef<(e: MessageEvent) => void>(() => undefined);
  handler.current = (e: MessageEvent) => {
    if (e.origin !== window.location.origin || e.source !== frame.current?.contentWindow) return;
    const d = e.data as { type?: string; id?: string; cheap?: string; rich?: string; anchorRatio?: unknown };
    if (d.type === "xsec:ready") post();
    else if (d.type === "xsec:select" && d.id) setSelected(d.id);
    else if (d.type === "xsec:edit") setEditing(groups.find((g) => g.id === d.id) ?? null);
    else if (d.type === "xsec:new") setEditing(newGroup());
    else if (d.type === "xsec:add-watch" && d.cheap && d.rich) void addWatch(d.cheap, d.rich, d.anchorRatio);
    else if (d.type === "xsec:open" && d.id) onOpenExisting(d.id);
  };
  useEffect(() => {
    const on = (e: MessageEvent) => handler.current(e);
    window.addEventListener("message", on);
    return () => window.removeEventListener("message", on);
  }, []);

  return (
    <main className="wb-monitor">
      <iframe ref={frame} title={t("截面价差监控")} src={src} onLoad={post} />
      {editing ? <div className="wbp" data-theme={theme} style={{ display: "contents" }}><GroupEditor initial={editing} onClose={() => setEditing(null)}
        onSave={(g) => { setGroups((cur) => (cur.some((x) => x.id === g.id) ? cur.map((x) => (x.id === g.id ? g : x)) : [...cur, g])); setSelected(g.id); setEditing(null); }}
        onDelete={groups.some((x) => x.id === editing.id) ? () => { setGroups((cur) => cur.filter((x) => x.id !== editing.id)); setSelected(null); setEditing(null); } : undefined} /></div> : null}
    </main>
  );
}
