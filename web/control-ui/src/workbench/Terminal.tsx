//! 底部面板（方案 I 原型）：持仓 / 订单 / 成交 / 资金费 / 回合 / 日志六个标签，带数量；可勾“只看当前价差”，可最小化。
//! 持仓来自工作台的策略轮询；成交、资金费、订单按策略读取，回合读取最近回合，日志读取运维日志。
//! 面板打开时各类先读一次（标签数量），之后只周期刷新当前标签与订单；最小化或页签隐藏时不请求。
//! 点任意一行选中对应价差。只读，不发出任何交易请求。
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { listEpisodes, listHedgingFills, listHedgingFundings, listHedgingOrders, listLogs } from "../api/control-api";
import type { EpisodeFillView, EpisodeFundingView, EpisodeReadView, HedgingOrderView, HedgingRecord, OperatorLogRecord } from "../api/contracts";
import { episodeLegRealized, episodeNetProfit, nullableTotal } from "../profit-display";
import { hedgingSideDisplay } from "../risk-display";
import { isFuturesRatioPosition } from "../hedgingModel";
import { usePageVisible } from "../usePageVisible";
import { bpsText, executedText, moneyText, qtyText, ratioValueText, signedText, type CardView } from "./cardModel";
import { t } from "../i18n";
import { SkRows } from "../ui/Skeleton";

type Tab = "pos" | "orders" | "fills" | "funding" | "episodes" | "logs";
const TABS: Array<[Tab, string]> = [["pos", t("持仓")], ["orders", t("订单")], ["fills", t("成交")], ["funding", t("资金费")], ["episodes", t("回合")], ["logs", t("日志")]];
const pad = (n: number) => String(n).padStart(2, "0");
const hms = (t: number) => { const d = new Date(t); return `${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`; };
/** 今天只显示时分秒，其他日期加月日（UTC）。 */
const when = (t: number) => {
  const d = new Date(t);
  return d.toISOString().slice(0, 10) === new Date().toISOString().slice(0, 10) ? hms(t) : `${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}`;
};
const sign = (n: number | null | undefined) => (n == null ? "" : n > 0 ? "up" : n < 0 ? "down" : "");
const pxText = (p: number | null | undefined) => (p == null || !Number.isFinite(p) ? "—" : p.toLocaleString("en-US", { maximumFractionDigits: p >= 1000 ? 1 : p >= 100 ? 2 : p >= 1 ? 3 : p >= 0.01 ? 5 : 8 }));

type Tagged<T> = T & { hid: string };
type FactKind = "fills" | "fundings" | "orders";
const ALL_FACTS: FactKind[] = ["fills", "fundings", "orders"];
/** 按策略读取成交 / 资金费 / 订单。面板打开后先完整读一次（各标签数量），之后每 10 秒只刷新 kinds 里的类别，
 *  其余类别保留上一次结果；页签隐藏时暂停。 */
function useHedgingFacts(ids: string[], kinds: FactKind[], active: boolean) {
  const [fills, setFills] = useState<Array<Tagged<EpisodeFillView>>>([]);
  const [fundings, setFundings] = useState<Array<Tagged<EpisodeFundingView>>>([]);
  const [orders, setOrders] = useState<Array<Tagged<HedgingOrderView>>>([]);
  const visible = usePageVisible();
  const primed = useRef(false);
  const key = ids.join("|");
  const kindKey = kinds.join("|");
  useEffect(() => {
    if (!active || !visible) return;
    const controller = new AbortController();
    const load = async (want: Set<FactKind>) => {
      // 三类记录各自读取：任一接口失败只让那一类为空，不影响其他两类。
      const none = { items: [] as never[] };
      const pick = <T,>(kind: FactKind, read: () => Promise<{ items: T[] }>) => (want.has(kind) ? read().catch(() => none) : Promise.resolve(null));
      const results = await Promise.allSettled(ids.map((id) => Promise.all([
        pick("fills", () => listHedgingFills(id, controller.signal)),
        pick("fundings", () => listHedgingFundings(id, controller.signal)),
        pick("orders", () => listHedgingOrders(id, controller.signal)),
      ]).then(([f, u, o]) => ({ id, f: f?.items ?? [], u: u?.items ?? [], o: o?.items ?? [] }))));
      if (controller.signal.aborted) return;
      const ok = results.flatMap((r) => (r.status === "fulfilled" ? [r.value] : []));
      if (want.has("fills")) setFills(ok.flatMap((r) => r.f.map((x) => ({ ...x, hid: r.id }))));
      if (want.has("fundings")) setFundings(ok.flatMap((r) => r.u.map((x) => ({ ...x, hid: r.id }))));
      if (want.has("orders")) setOrders(ok.flatMap((r) => r.o.map((x) => ({ ...x, hid: r.id }))));
    };
    const focused = new Set(kinds);
    void load(primed.current ? focused : new Set(ALL_FACTS)).catch(() => undefined);
    // 策略列表还没读到时不算完成首次完整读取，否则成交 / 资金费数量要等打开对应标签才出现。
    if (ids.length) primed.current = true;
    let inFlight = false;
    const timer = window.setInterval(() => {
      if (inFlight) return;
      inFlight = true;
      void load(focused).catch(() => undefined).finally(() => { inFlight = false; });
    }, 10_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [key, kindKey, active, visible]);
  return { fills, fundings, orders };
}

/** 面板打开（且页签可见）时读一次；只有 focused（当前标签）时才按 ms 周期刷新。 */
function usePanelRows<T>(read: (signal: AbortSignal) => Promise<T[]>, ms: number, open: boolean, focused: boolean) {
  const [rows, setRows] = useState<T[]>([]);
  const visible = usePageVisible();
  const readRef = useRef(read);
  readRef.current = read;
  useEffect(() => {
    if (!open || !visible) return;
    const controller = new AbortController();
    const load = () => readRef.current(controller.signal).then(setRows).catch(() => undefined);
    void load();
    const timer = focused ? window.setInterval(() => void load(), ms) : 0;
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [ms, open, focused, visible]);
  return rows;
}

const readEpisodes = (signal: AbortSignal) => listEpisodes({ limit: 100 }, signal).then((p) => p.items);
const readLogs = (signal: AbortSignal) => listLogs({ levels: ["error", "warn", "info"], limit: 100 }, signal).then((p) => p.items);

export function Terminal({ theme, records, views, selectedId, min, onMin, onSelect, loading = false }: {
  theme: "dark" | "light";
  records: HedgingRecord[];
  views: Map<string, CardView>;
  selectedId: string | null;
  min: boolean;
  onMin: (v: boolean) => void;
  onSelect: (id: string) => void;
  /** 策略还在首次读取：各页签显示骨架行而不是“没有持仓”这类空状态。 */
  loading?: boolean;
}) {
  const [tab, setTab] = useState<Tab>(() => (localStorage.getItem("arbitern.wb.term-tab") as Tab | null) ?? "pos");
  const [onlySel, setOnlySel] = useState(false);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const scope = (hid: string) => !onlySel || hid === selectedId;
  const ids = useMemo(() => records.map((r) => r.hedging.id), [records]);
  // 只看当前价差时只请求选中的策略；订单始终刷新（“需处理”提示），成交与资金费只在各自标签打开时刷新。
  const factIds = useMemo(() => (onlySel && selectedId ? ids.filter((id) => id === selectedId) : ids), [ids, onlySel, selectedId]);
  const factKinds = useMemo<FactKind[]>(() => ["orders", ...(tab === "fills" ? ["fills" as const] : []), ...(tab === "funding" ? ["fundings" as const] : [])], [tab]);
  const facts = useHedgingFacts(factIds, factKinds, !min);
  const episodes = usePanelRows<EpisodeReadView>(readEpisodes, 10_000, !min, tab === "episodes");
  const logs = usePanelRows<OperatorLogRecord>(readLogs, 5_000, !min, tab === "logs");
  const pick = (t: Tab) => { setTab(t); onMin(false); try { localStorage.setItem("arbitern.wb.term-tab", t); } catch { /* 只影响下次默认标签 */ } };

  // 与原型一致：焦点不在输入框、没有弹层时，数字键 1–6 切换底部标签
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey || !/^[1-6]$/.test(e.key)) return;
      const t = e.target as HTMLElement | null;
      if (t?.closest("input, textarea, select, [contenteditable=true]") || document.querySelector(".wbp .scrim, [role=dialog]")) return;
      const next = TABS[Number(e.key) - 1]?.[0];
      if (next) pick(next);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  const known = new Set(ids);
  const spreadCell = (hid: string) => { const v = views.get(hid); return v ? <>{v.name} <span className="mute">{v.legs[0].short} ⇄ {v.legs[1].short}</span></> : "—"; };
  const legCell = (hid: string, side: "long" | "short") => {
    const v = views.get(hid), leg = side === "long" ? v?.legs[0] : v?.legs[1];
    return <><span className={`legtag ${side === "long" ? "a" : "b"}`}>{side === "long" ? "A" : "B"}</span> <span className="num">{leg?.pair ?? ""}</span></>;
  };
  const posList = records.filter((r) => views.get(r.hedging.id)?.hasPosition && scope(r.hedging.id));
  const orders = facts.orders.filter((o) => known.has(o.hid) && scope(o.hid)).sort((x, y) => y.created_at - x.created_at);
  const fills = facts.fills.filter((f) => known.has(f.hid) && scope(f.hid)).sort((x, y) => y.item.timestamp - x.item.timestamp);
  const fundings = facts.fundings.filter((f) => known.has(f.hid) && scope(f.hid)).sort((x, y) => y.item.timestamp - x.item.timestamp);
  const eps = episodes.filter((e) => known.has(e.episode.hedging) && scope(e.episode.hedging));
  const counts: Record<Tab, number> = { pos: posList.length, orders: orders.length, fills: fills.length, funding: fundings.length, episodes: eps.length, logs: logs.length };
  const attn: Partial<Record<Tab, boolean>> = { orders: orders.some((o) => o.status === "unknown" || o.status === "rejected") };
  const row = (hid: string, cells: ReactNode, key: string, cls = "") => <tr key={key} className={`clk ${cls}`} onClick={() => onSelect(hid)}>{cells}</tr>;
  const empty = (text: string) => (loading ? <SkRows rows={4} cols={[18, 10, 12, 14, 14, 12]} rowH={32} label={t("正在读取")} /> : <div className="tempty">{text}</div>);

  const body = (() => {
    if (tab === "pos") {
      if (!posList.length) return empty(t("没有持仓"));
      return <table className="g"><thead><tr><th>{t("价差 / 腿")}</th><th>{t("方向")}</th><th className="r">{t("数量")}</th><th className="r">{t("开仓均价")}</th><th className="r">{t("现价")}</th><th className="r">{t("名义价值")}</th><th className="r">{t("浮盈")}</th><th className="r">{t("资金费")}</th><th className="r">{t("强平距离")}</th><th className="r">{t("实开")}</th><th className="r">{t("本回合净收益")}</th></tr></thead>
        <tbody>{posList.flatMap((r) => {
          const v = views.get(r.hedging.id)!, open = expanded.has(v.id);
          const sides = [hedgingSideDisplay(r.long, "buy"), hedgingSideDisplay(r.short, "sell")];
          const upnl = nullableTotal(sides.map((s) => (s.position?.quantity === 0 ? 0 : s.position?.unrealizedPnl ?? null)));
          const funding = r.latest_episode?.accounting ? nullableTotal([r.latest_episode.accounting.longFunding, r.latest_episode.accounting.shortFunding]) : null;
          const notional = nullableTotal(v.legs.map((l) => l.notional));
          const out = [row(v.id, <>
            <td><span className="caret" aria-label={t("展开两腿")} onClick={(e) => { e.stopPropagation(); setExpanded((s) => { const n = new Set(s); if (n.has(v.id)) n.delete(v.id); else n.add(v.id); return n; }); }}>{open ? "▾" : "▸"}</span>{spreadCell(v.id)}</td>
            <td /><td /><td /><td />
            <td className="r num">{moneyText(notional, 2)}</td><td className={`r num ${sign(upnl)}`}>{signedText(upnl)}</td><td className={`r num ${sign(funding)}`}>{signedText(funding)}</td><td />
            <td className="r num">{executedText(r, "open")}</td>
            <td className={`r num ${sign(v.roundProfit)}`}><span className="u-tip" title={t("已实现 + 浮盈 + 资金费 + 手续费；不预估未发生的平仓费用")}>{signedText(v.roundProfit)}</span></td></>, v.id, v.id === selectedId ? "grp selrow" : "grp")];
          if (open) sides.forEach((s, i) => {
            const l = v.legs[i], qty = s.position?.quantity ?? null;
            const long = s.position?.direction ? s.position.direction === "buy" : i === 0;
            out.push(<tr key={`${v.id}-${i}`}><td style={{ paddingLeft: 30 }}>{legCell(v.id, i === 0 ? "long" : "short")}</td>
              <td className={long ? "up" : "down"}>{l.market.endsWith("-spot") ? t("现货") : long ? t("多") : t("空")}</td>
              <td className="r num">{qtyText(qty == null ? null : Math.abs(qty))}</td><td className="r num">{pxText(s.position?.entryPrice)}</td><td className="r num">{pxText(s.position?.valuationPrice ?? null)}</td>
              <td className="r num">{moneyText(l.notional, 2)}</td><td className={`r num ${sign(s.position?.unrealizedPnl)}`}>{signedText(s.position?.unrealizedPnl ?? null)}</td><td className="r mute">—</td>
              <td className="r num">{l.liqDistance == null ? <span className="mute" title={l.market.endsWith("-spot") ? t("现货没有强平价") : t("交易所未提供")}>—</span> : <span className={l.liqDistance < 0.2 ? "warn" : ""}>{(l.liqDistance * 100).toFixed(1)}%</span>}</td><td /><td /></tr>);
          });
          return out;
        })}</tbody></table>;
    }
    if (tab === "orders") {
      if (!orders.length) return empty(t("没有订单"));
      const ST: Record<string, [string, string]> = { filled: [t("已成交"), "up"], partially_filled: [t("部分成交"), "warn"], unknown: [t("未确认 · 查询中"), "warn"], rejected: [t("已拒绝"), "down"], cancelled: [t("IOC 未成交"), "mute"], pending: [t("已提交"), ""] };
      return <table className="g"><thead><tr><th>{t("时间 UTC")}</th><th>{t("价差")}</th><th>{t("腿")}</th><th>{t("方向")}</th><th className="r">{t("数量")}</th><th className="r">{t("限价")}</th><th>{t("类型")}</th><th>{t("状态")}</th><th>{t("订单号")}</th></tr></thead>
        <tbody>{orders.map((o) => {
          const [label, cls] = ST[o.status] ?? [o.status, ""];
          const tip = o.status === "unknown" ? t("下单结果未确认。发出至少 4.8 秒后按原订单号查询，不换号重发。") : o.status === "rejected" ? t("交易所拒绝{0}", [o.message ? `：${o.message}` : ""]) : o.status === "cancelled" ? t("IOC 限价未能成交，已自动撤销") : "";
          return row(o.hid, <><td className="num">{when(o.created_at)}</td><td>{spreadCell(o.hid)}</td><td>{legCell(o.hid, o.side)}</td>
            <td className={o.direction === "buy" ? "up" : "down"}>{o.direction === "buy" ? t("买入") : t("卖出")}</td><td className="r num">{qtyText(o.quantity)}</td><td className="r num">{pxText(o.price)}</td>
            <td className="dim">{o.reduce_only ? t("IOC 限价 · 只减仓") : t("IOC 限价")}</td><td className={cls}><span className="u-tip" title={tip}>{label}{o.code ? ` · ${o.code}` : ""}</span></td><td className="num mute">{o.client_order_id}</td></>, `${o.hid}-${o.client_order_id}`);
        })}</tbody></table>;
    }
    if (tab === "fills") {
      if (!fills.length) return empty(t("没有成交"));
      return <table className="g"><thead><tr><th>{t("时间 UTC")}</th><th>{t("价差")}</th><th>{t("腿")}</th><th>{t("方向")}</th><th className="r">{t("数量")}</th><th className="r">{t("成交价")}</th><th className="r">{t("手续费")}</th><th>{t("角色")}</th></tr></thead>
        <tbody>{fills.map((f) => row(f.hid, <><td className="num">{when(f.item.timestamp)}</td><td>{spreadCell(f.hid)}</td><td>{legCell(f.hid, f.side)}</td>
          <td className={f.item.quantity >= 0 ? "up" : "down"}>{f.item.quantity >= 0 ? t("买入") : t("卖出")}</td><td className="r num">{qtyText(Math.abs(f.item.quantity))}</td><td className="r num">{pxText(f.item.price)}</td>
          <td className={`r num ${sign(f.item.fee)}`}>{signedText(f.item.fee, 4)}</td><td className="dim">{f.item.reason === "user" ? "—" : f.item.reason === "liquidation" ? t("强平") : f.item.reason === "adl" ? "ADL" : t("其他")}</td></>, `${f.hid}-${f.item.id}`))}</tbody></table>;
    }
    if (tab === "funding") {
      if (!fundings.length) return empty(t("没有资金费记录"));
      return <table className="g"><thead><tr><th>{t("时间 UTC")}</th><th>{t("价差")}</th><th>{t("腿")}</th><th className="r">{t("费率")}</th><th className="r">{t("金额")}</th></tr></thead>
        <tbody>{fundings.map((f) => row(f.hid, <><td className="num">{when(f.item.timestamp)}</td><td>{spreadCell(f.hid)}</td><td>{legCell(f.hid, f.side)}</td>
          <td className="r num mute">—</td><td className={`r num ${sign(f.item.amount)}`}>{signedText(f.item.amount)} <span className="mute">{f.item.asset}</span></td></>, `${f.hid}-${f.item.id}`))}</tbody></table>;
    }
    if (tab === "episodes") {
      if (!eps.length) return empty(t("没有回合"));
      const ST: Record<string, [string, string]> = { open: [t("进行中"), "acc"], settling: [t("结算中"), "warn"], closed: [t("已结束"), "mute"] };
      const avg = (n: number, q: number) => (q > 0 ? n / q : null);
      const fillSpread = (e: EpisodeReadView["episode"], side: "Open" | "Close") => {
        const a = avg(e[`long${side}Notional`], e[`long${side}Quantity`]), b = avg(e[`short${side}Notional`], e[`short${side}Quantity`]);
        if (!a || !b) return "—";
        // 比值策略按成交均价比值显示，与入场 / 出场线同一口径；差价策略才是价差 %。
        const record = records.find((r) => r.hedging.id === e.hedging);
        return record && isFuturesRatioPosition(record) ? ratioValueText(record, a / b) : bpsText(((b - a) / a) * 10000);
      };
      return <table className="g"><thead><tr><th>{t("回合")}</th><th>{t("价差")}</th><th>{t("状态")}</th><th>{t("开始 UTC")}</th><th>{t("结束 UTC")}</th><th className="r">{t("成交价差 入 / 出")}</th><th className="r">{t("已实现")}</th><th className="r">{t("手续费")}</th><th className="r">{t("资金费")}</th><th className="r">{t("净收益")}</th></tr></thead>
        <tbody>{eps.map(({ episode: e }) => {
          const [label, cls] = ST[e.status] ?? [e.status, ""];
          const realized = nullableTotal([episodeLegRealized(e, "long"), episodeLegRealized(e, "short")]);
          const fee = nullableTotal([e.longFee, e.shortFee]), funding = nullableTotal([e.longFunding, e.shortFunding]);
          const live = e.status === "open" ? views.get(e.hedging)?.roundProfit ?? null : null;
          const net = e.status === "open" ? live : episodeNetProfit(e);
          return row(e.hedging, <><td className="num">#{e.id.slice(0, 6)}</td><td>{spreadCell(e.hedging)}</td><td className={cls}>{label}</td><td className="num">{when(e.openTime)}</td><td className="num">{e.closeTime ? when(e.closeTime) : "—"}</td>
            <td className="r num">{fillSpread(e, "Open")} / {e.longCloseQuantity > 0 ? fillSpread(e, "Close") : "—"}</td><td className={`r num ${sign(realized)}`}>{signedText(realized)}</td>
            <td className={`r num ${sign(fee)}`}>{signedText(fee)}</td><td className={`r num ${sign(funding)}`}>{signedText(funding)}</td>
            <td className={`r num ${sign(net)}`}>{e.status === "open" ? <><span className="u-tip" title={t("进行中：含当前浮盈，暂计")}>{signedText(net)}</span> <span className="mute">{t("暂计")}</span></> : signedText(net)}</td></>, e.id);
        })}</tbody></table>;
    }
    if (!logs.length) return empty(t("没有日志"));
    const LV: Record<string, [string, string]> = { fatal: [t("严重"), "err"], error: [t("错误"), "err"], warn: [t("警告"), "warn"], info: [t("信息"), ""], debug: [t("调试"), ""], trace: [t("跟踪"), ""] };
    return <table className="g"><thead><tr><th style={{ width: 96 }}>{t("时间 UTC")}</th><th style={{ width: 64 }}>{t("级别")}</th><th>{t("内容")}</th></tr></thead>
      <tbody>{logs.map((l) => <tr key={l.id}><td className="num">{when(l.timestamp)}</td><td><span className={`pill ${LV[l.level]?.[1] ?? ""}`} style={{ margin: 0 }}>{LV[l.level]?.[0] ?? l.level}</span></td><td>{l.message}</td></tr>)}</tbody></table>;
  })();

  return (
    <div className="wbp" data-theme={theme} style={{ display: "contents" }}><section className="terminal" aria-label={t("终端")}>
      <div className="tbar" role="tablist">
        {TABS.map(([k, l], i) => <button key={k} type="button" className={`tab ${tab === k ? "on" : ""}`} role="tab" aria-selected={tab === k} title={t("快捷键 {0}", [i + 1])} onClick={() => pick(k)}>{l}<span className={`n ${attn[k] ? "attn" : ""}`}>{counts[k]}</span></button>)}
        <div className="right">
          <label className="check" style={{ margin: 0 }}><input type="checkbox" checked={onlySel} onChange={(e) => setOnlySel(e.target.checked)} />{t("只看当前价差")}</label>
          <button type="button" className="btn ghost sm" aria-label={min ? t("展开底部面板") : t("最小化底部面板")} onClick={() => onMin(!min)}>{min ? t("▴ 展开") : t("▾ 收起")}</button>
        </div>
      </div>
      {min ? null : <div className="tbody">{body}</div>}
    </section></div>
  );
}
