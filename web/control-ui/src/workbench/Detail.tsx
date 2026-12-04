//! 选中策略后的详情：中栏（标题与周期、价差图、两腿行情）与右栏（回合盈亏、价差一览、策略摘要、最近记录、错误记录）。
//! 盈亏与价差一览放在右栏，中栏整块留给价差图；右栏在窄屏隐藏，这时同一组件回到中栏顶部（由 .wb-stats 的 CSS 决定显示哪一份）。
//! 数据来自工作台的策略轮询；价差图另读历史。图上拖动的入场 / 出场线是草稿，在右栏摘要里保存或撤销。
//! 编辑全部参数在策略窗口里进行，这里只提供入口；平仓沿用已有的人工全平命令。
//! 只看行情的价差（监控组合）用 WatchCenter / WatchSide：只有行情与“设置规则 / 从自选移除”。
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { listEpisodeFills, listEpisodeFundings, listHedgingFills } from "../api/control-api";
import type { HedgingRecord, OpportunityView, SpreadHistoryPeriod } from "../api/contracts";
import { FUTURES_RATIO_POSITION_STRATEGY_ID, TRADING_MODES, futuresRatioSetting, isAbort, tradingMode } from "../hedgingModel";
import { ratioToRegressionPercent } from "../futuresRatio";
import { bpsText, countdownText, executedHint, executedText, fundingDiff, moneyText, qtyText, signedText, stopLossText, symbolOf, type CardView, type LegView } from "./cardModel";
import { isOneClickOpen, oneClickSaved } from "./oneClick";
import { assumedDepthLabel, hasAssumedDepth } from "../bookDepth";
import { nullableTotal } from "../profit-display";
import { useCardErrors, type CardError } from "./errorLog";
import { ChartTools, SpreadChart, type ChartRange } from "./SpreadChart";
import { t } from "../i18n";
import { usePageVisible } from "../usePageVisible";
import { spreadGapTooSmall } from "./ruleDraft";

export interface Draft { id: string; entryBps: number; exitBps: number }

const pct = (bps: number | null | undefined) => (bps == null ? null : bps / 100);

/** 原型的品种标题：两腿“交易所:原生品种”，后面是复制按钮。 */
function SymbolTitle({ legs, onCopy }: { legs: [LegView, LegView]; onCopy: (text: string) => void }) {
  const [a, b] = legs.map((l) => symbolOf(l.market, l.pair));
  return (
    <div className="sym"><span className="num" title={t("A · 买入腿 · {0}", [legs[0].short])}>{a}</span><span>⇄</span><span className="num" title={t("B · 卖出腿 · {0}", [legs[1].short])}>{b}</span>
      <button type="button" className="wb-copy" title={t("复制品种代码")} aria-label={t("复制品种代码")} onClick={() => onCopy(`${a} ⇄ ${b}`)}>⧉</button></div>
  );
}

/** 原型的结构标记：异币、同所、计价币不同。 */
function pairBadges([a, b]: [LegView, LegView], quotes: [string | null | undefined, string | null | undefined]): ReactNode[] {
  const out: ReactNode[] = [];
  if (a.base !== b.base) out.push(<span key="x" className="pill" title={t("两腿标的不同：{0} / {1}", [a.base, b.base])}>{t("异币")}</span>);
  if (a.market.split("-")[0] === b.market.split("-")[0]) out.push(<span key="v" className="pill" title={t("同一交易所内跨产品")}>{t("同所")}</span>);
  if (quotes[0] && quotes[1] && quotes[0] !== quotes[1]) out.push(<span key="q" className="pill warn" title={t("两腿计价币不同，收益按名义金额合计，不换汇")}>{quotes[0]} / {quotes[1]}</span>);
  return out;
}

/** 原型的提示行：执行错误、两腿数量不一致（可补齐 / 减掉）、平仓等待确认、缺少钱包。 */
export interface AlertItem { tone: "err" | "warn" | "info"; body: ReactNode; acts?: ReactNode }
function Alerts({ items }: { items: AlertItem[] }) {
  if (!items.length) return null;
  return <div className="wbp" style={{ display: "contents" }}>{items.map((x, i) => (
    <div key={i} className={`alert ${x.tone}`}><i /><div className="msg">{x.body}</div>{x.acts ? <div className="acts">{x.acts}</div> : null}</div>
  ))}</div>;
}

/** 同标的两腿已确认数量相差超过 0.5% 时视为不一致；异币两腿数量本来就不同，不提示。 */
function imbalanceOf([a, b]: [LegView, LegView]): { a: number; b: number; diff: number } | null {
  if (a.base !== b.base || a.quantity == null || b.quantity == null) return null;
  const qa = Math.abs(a.quantity), qb = Math.abs(b.quantity), diff = Math.abs(qa - qb);
  return diff > 0 && diff > Math.max(qa, qb) * 0.005 ? { a: qa, b: qb, diff } : null;
}

/** 报价与回合盈亏：盈亏在最上面，三个价差收成一块（中位大字，入场 / 出场 / 距触发 / 资金费率差小字）。
 *  数字口径与原中栏两条完全一致；空仓时账务行只留真正有值的，避免把右栏的最近记录挤到看不见的地方。
 *  `where` 只决定挂哪个修饰类，两处同时渲染，由 CSS 按宽度显示其中一份。 */
function DetailStats({ record, view, where }: { record: HedgingRecord; view: CardView; where: "center" | "side" }) {
  const [a, b] = view.legs;
  const oc = isOneClickOpen(record);
  const line = (bps: number | null, label: string) => (oc ? t("一键开仓") : view.ratio ? label : `${label} ${bpsText(bps)}`);
  const dist = view.hasPosition ? (view.closeBps != null && view.liveExitBps != null ? view.closeBps - view.liveExitBps : null)
    : (view.openBps != null && view.entryBps != null ? view.entryBps - view.openBps : null);
  const { diff: funding, hours: fundingHours } = fundingDiff(view.legs);
  const acc = record.latest_episode?.status === "open" ? record.latest_episode.accounting : undefined;
  const upnl = nullableTotal([record.long.position, record.short.position].map((p) => (p?.quantity === 0 ? 0 : p?.unrealizedPnl ?? null)));
  const fundingPaid = acc ? nullableTotal([acc.longFunding, acc.shortFunding]) : null;
  const fee = acc ? nullableTotal([acc.longFee, acc.shortFee]) : null;
  const tone = (v: number | null) => (v == null ? "" : v > 0 ? "up" : v < 0 ? "down" : "");
  // 空仓时名义价值 / 浮盈 / 资金费 / 手续费一定是 “--”，只渲染真有数的行；有持仓时按原样全列。
  const rows: Array<{ k: string; v: string | null; cls: string }> = [
    { k: t("名义价值"), v: view.hasPosition ? moneyText((a.notional ?? 0) + (b.notional ?? 0), 0) : null, cls: "" },
    { k: t("强平距离"), v: view.liqDistance == null ? null : `${(view.liqDistance * 100).toFixed(1)}%`, cls: view.liqDistance != null && view.liqDistance < 0.2 ? "warn" : "" },
    { k: t("浮盈"), v: view.hasPosition ? signedText(upnl) : null, cls: tone(upnl) },
    { k: t("资金费"), v: view.hasPosition ? signedText(fundingPaid) : null, cls: tone(fundingPaid) },
    { k: t("手续费"), v: view.hasPosition ? signedText(fee) : null, cls: tone(fee) },
  ];
  return (
    <div className={`wb-stats wb-stats--${where}`}>
      <div className="wb-round">
        <div className="pnl"><span className="k">{t("盈亏")}</span><span className={`v ${view.roundProfit == null ? "" : view.roundProfit >= 0 ? "up" : "down"}`}>{view.hasPosition ? signedText(view.roundProfit) : t("空仓")}</span></div>
        <div className="pkv">
          <div className="full"><span className="k">{t("持仓")}</span><span className="v">{view.hasPosition ? view.legs.map((l) => <span key={l.marker}><span className={`legtag ${l.marker.toLowerCase()}`}>{l.marker}</span> {qtyText(l.quantity)} {l.base} ≈ {moneyText(l.notional, 0)} {view.quote}</span>) : t("空仓，满足入场条件后开仓")}</span></div>
          {rows.filter((r) => view.hasPosition || r.v != null).map((r) => (
            <div key={r.k}><span className="k">{r.k}</span><span className={`v ${r.cls}`}>{r.v ?? "--"}</span></div>
          ))}
        </div>
      </div>
      <div className="wb-px">
        <div className="mid" title={t("中间价")}><span className="k">{t("价差")}</span><span className={`v ${view.stale ? "mute" : ""}`}>{view.ratio ? view.ratioText?.open : bpsText(view.midBps)}</span></div>
        <div className="sub">
          <div><span className="k">{t("入场价差")}</span><span className={`v ${view.stale ? "mute" : view.entryHit && !oc ? "acc" : ""}`}>{view.ratio ? view.ratioText?.open : bpsText(view.openBps)}</span><span className="s">{line(view.entryBps, t("入场线"))}</span></div>
          <div><span className="k">{t("出场价差")}</span><span className={`v ${view.stale ? "mute" : view.exitHit && !oc ? "exi" : ""}`}>{view.ratio ? view.ratioText?.close : bpsText(view.closeBps)}</span><span className={`s ${view.exitNote?.skipped ? "warn" : ""}`} title={view.exitNote?.text}>{line(view.liveExitBps, view.exitNote ? t("生效平仓档") : t("出场线"))}{view.ratio && view.exitNote ? ` ${view.ratioText?.liveExit}` : ""}{view.exitNote?.skipped ? " ⚠" : ""}</span></div>
          <div><span className="k">{t("距触发")}</span><span className={`v ${dist != null && dist < 0 && !oc ? (view.hasPosition ? "exi" : "acc") : ""}`}>{oc || dist == null ? "--" : dist < 0 ? t("已满足") : bpsText(dist).replace(/^[+−]/, "")}</span><span className="s">{oc ? t("一键开仓中") : view.hasPosition ? t("持仓中 · 看出场") : t("空仓 · 看入场")}</span></div>
          <div><span className="k">{t("资金费率差")}</span><span className={`v ${funding == null || funding === 0 ? "" : funding > 0 ? "up" : "down"}`}>{funding == null ? "--" : `${signedText(funding * 100, 4)}%`}</span><span className="s">{funding == null ? t("缺资金费数据或不适用") : t("每 {0}h{1}", [Number(fundingHours.toFixed(2)), a.fundingApplicable && b.fundingApplicable && a.fundingHours !== b.fundingHours ? t(" · 已统一周期") : ""])}</span></div>
        </div>
      </div>
    </div>
  );
}

export function DetailCenter({ record, view, draft, period, onPeriod, range, onRange, onDrag, walletOf, closing, onCopy, onRebalance }: {
  record: HedgingRecord;
  /** 已提交全平、还在等账户确认。 */
  closing: boolean;
  onCopy: (text: string) => void;
  onRebalance: (mode: "fill" | "reduce") => void;
  /** 腿的执行账户名称（钱包）；未知时为 null。 */
  walletOf: (account: string) => string | null;
  view: CardView;
  draft: Draft | null;
  period: SpreadHistoryPeriod;
  onPeriod: (p: SpreadHistoryPeriod) => void;
  range: ChartRange | null;
  onRange: (r: ChartRange | null) => void;
  onDrag: (field: "entry" | "exit", percent: number) => void;
}) {
  const [a, b] = view.legs;
  const now = Date.now();
  const oc = isOneClickOpen(record);
  const ladder = record.hedging.positionLadder;
  const entry = draft ? draft.entryBps : view.entryBps, exit = draft ? draft.exitBps : view.exitBps;
  const fillMarks = useFillMarks(record.hedging.id);
  const stopAt = record.runtime_state?.stop_loss_at_ms ?? null;
  const marks = useMemo(() => (stopAt == null ? fillMarks : [...fillMarks, { t: stopAt, open: false, stop: true }]), [fillMarks, stopAt]);
  const imbalance = imbalanceOf(view.legs);
  // 比值策略：入场 / 出场线是原始比值；设了回归比例（现货比值默认 1）时换成相对它的偏离 %，与卡片显示一致。
  const ratioChart = view.ratio ? (() => {
    const regression = futuresRatioSetting(record, 4) ?? (record.hedging.strategy === FUTURES_RATIO_POSITION_STRATEGY_ID ? null : 1);
    const unit = (raw: unknown) => {
      const r = Number(raw);
      if (raw == null || !Number.isFinite(r) || r <= 0) return null;
      return regression == null ? r : ratioToRegressionPercent(r, regression);
    };
    return { base: regression, unit };
  })() : null;
  return (
    <section className="wb-pane" aria-label={t("价差详情")}>
      <div className="wb-chead">
        <SymbolTitle legs={view.legs} onCopy={onCopy} />
        <div className="wb-badges">
          {view.ratio ? <span className="pill">{t("比值")}</span> : <span className="pill">{t("差价")}</span>}
          {record.execution.stop_after_round ? <span className="pill">{t("单回合")}</span> : null}
          <span className={`pill ${view.status === "running" ? "ok" : view.status === "reduce-only" ? "info" : ""}`}>{view.status === "running" ? t("运行中") : view.status === "reduce-only" ? t("只减仓") : t("已暂停")}</span>
          {tradingMode(record.execution.mode) !== "standard" ? <span className="pill">{TRADING_MODES[tradingMode(record.execution.mode)].label}</span> : null}
          {pairBadges(view.legs, [record.long.pair?.quote, record.short.pair?.quote])}
        </div>
        <ChartTools period={period} range={range} onPeriod={onPeriod} onRange={onRange} />
      </div>
      <Alerts items={[
        ...(view.diagnostic ? [{ tone: "err" as const, body: <><b>{t("执行异常：")}</b>{view.diagnostic}{t("。核对订单和持仓后再启用；暂停期间仍可平仓。")}</> }] : []),
        ...(imbalance ? [{ tone: "warn" as const, body: <><b>{t("两腿数量不一致：")}</b><span className="num">A {qtyText(imbalance.a)} · B {qtyText(imbalance.b)} {a.base}</span></>,
          acts: <><button type="button" className="btn sm" onClick={() => onRebalance("fill")}>{t("补齐欠腿")} {qtyText(imbalance.diff)}</button><button type="button" className="btn sm" onClick={() => onRebalance("reduce")}>{t("减掉多出")} {qtyText(imbalance.diff)}</button></> }] : []),
        ...(closing && view.hasPosition ? [{ tone: "info" as const, body: <><b>{t("平仓已提交，")}</b>{t("两腿按已确认的仓位分别只减仓，等待账户确认。")}</> }] : []),
      ]} />
      <DetailStats record={record} view={view} where="center" />
      <div className="wb-cbody">
        <div className="wb-sec chart">
          <SpreadChart id={view.id} period={period} range={range} legs={[record.hedging.long, record.hedging.short]} liveMid={pct(view.midBps)}
            ratio={ratioChart ? { base: ratioChart.base } : undefined}
            lines={oc ? { entry: null, exit: null } : ratioChart ? {
              entry: ratioChart.unit(record.hedging.params[1]), exit: ratioChart.unit(record.hedging.params[2]), stop: ratioChart.unit(record.execution.stop_loss),
              steps: ladder ? { open: ladder.open.slice(1).map((s) => ratioChart.unit(s.threshold)).filter((x): x is number => x != null), close: ladder.close.slice(1).map((s) => ratioChart.unit(s.threshold)).filter((x): x is number => x != null) } : undefined,
            } : {
              entry: pct(entry), exit: pct(exit), stop: record.execution.stop_loss == null ? null : pct(Number(record.execution.stop_loss)), preview: draft != null,
              steps: ladder ? { open: ladder.open.slice(1).map((s) => Number(s.threshold) / 100), close: ladder.close.slice(1).map((s) => Number(s.threshold) / 100) } : undefined,
            }}
            onDrag={view.ratio || oc ? undefined : onDrag} marks={marks} indicators={view.legs} />
        </div>
        <div className="wb-sec">
          <div className="wb-sh">{t("两腿行情")}</div>
          <table className="wb-table legs">
            <thead><tr><th>{t("腿")}</th><th>{t("交易所 · 产品")}</th><th>{t("原生品种")}</th><th className="r">{t("买一")}</th><th className="r">{t("卖一")}</th><th>{t("计价")}</th><th className="r">{t("资金费率")}</th><th className="r">{t("周期")}</th><th className="r">{t("下次结算")}</th><th>{t("钱包")}</th></tr></thead>
            <tbody>{([[a, t("A 买"), record.long, 16, 1], [b, t("B 卖"), record.short, 2, 17]] as const).map(([l, label, side, bid, ask]) => {
              const px = (i: number) => { const v = Number(record.metrics[i]); return record.metrics[i] == null || !Number.isFinite(v) ? "--" : v.toLocaleString("en-US", { maximumFractionDigits: 8 }); };
              return (
              <tr key={l.marker}>
                <td><span className={`legtag ${l.marker.toLowerCase()}`}>{label}</span></td><td>{l.short}</td><td className="num">{l.pair}</td>
                <td className="r num">{px(bid)}</td><td className="r num">{px(ask)}</td><td>{side.pair?.quote ?? "--"}</td>
                <td className="r num">{l.fundingRate == null ? "--" : `${signedText(l.fundingRate * 100, 4)}%`}</td>
                <td className="r num">{l.fundingHours == null ? "--" : `${Number(l.fundingHours.toFixed(2))}h`}</td>
                <td className="r num">{countdownText(l.nextSettle, now)}</td><td>{walletOf(side.leg.account) ?? "--"}</td>
              </tr>); })}</tbody>
          </table>
        </div>
      </div>
    </section>
  );
}

/** 价差图上的建 / 平标记：A 腿成交里买入为建仓、卖出为平仓（每 30 秒刷新）。 */
function useFillMarks(hedgingId: string) {
  const [marks, setMarks] = useState<Array<{ t: number; open: boolean }>>([]);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => listHedgingFills(hedgingId, controller.signal)
      .then((page) => setMarks(page.items.filter((f) => f.side === "long").map((f) => ({ t: f.item.timestamp, open: f.item.quantity > 0 }))))
      .catch(() => undefined);
    void load();
    const timer = window.setInterval(() => void load(), 30_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [hedgingId, visible]);
  return marks;
}

function RecentRecords({ record }: { record: HedgingRecord }) {
  const episodeId = record.latest_episode?.id ?? null;
  const [rows, setRows] = useState<Array<{ t: number; kind: string; leg: "A" | "B"; text: string }> | null>(null);
  const visible = usePageVisible();
  useEffect(() => {
    if (!episodeId) { setRows([]); return; }
    if (!visible) return;
    const controller = new AbortController();
    const load = () => Promise.allSettled([listEpisodeFills(episodeId, undefined, controller.signal), listEpisodeFundings(episodeId, undefined, controller.signal)])
      .then(([fills, fundings]) => {
        if (controller.signal.aborted) return;
        const out = [
          ...(fills.status === "fulfilled" ? fills.value.items.map((f) => ({ t: f.item.timestamp, kind: t("成交"), leg: (f.side === "long" ? "A" : "B") as "A" | "B", text: `${qtyText(f.item.quantity)} @ ${f.item.price.toLocaleString("en-US", { maximumFractionDigits: 8 })}` })) : []),
          ...(fundings.status === "fulfilled" ? fundings.value.items.map((f) => ({ t: f.item.timestamp, kind: t("资金费"), leg: (f.side === "long" ? "A" : "B") as "A" | "B", text: `${signedText(f.item.amount, 4)} ${f.item.asset}` })) : []),
        ].sort((x, y) => y.t - x.t).slice(0, 12);
        setRows(out);
      })
      .catch((reason: unknown) => { if (!isAbort(reason)) setRows([]); });
    void load();
    const timer = window.setInterval(() => void load(), 10_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [episodeId, visible]);
  if (rows == null) return <div className="pnote">{t("正在读取…")}</div>;
  if (!rows.length) return <div className="pnote">{t("本回合还没有成交或资金费记录")}</div>;
  return <>{rows.map((r, i) => (
    <div key={i} className="rec-row"><span className="num">{new Date(r.t).toLocaleTimeString("zh-CN", { hour12: false })}</span>
      <span>{r.kind} <span className={`legtag ${r.leg.toLowerCase()}`}>{r.leg}</span></span><span className="num">{r.text}</span></div>
  ))}</>;
}

/** 后端记录的执行错误（最新在前，保留 30 天）；仍在显示的标“进行中”。 */
function ErrorRecords({ errors }: { errors: CardError[] | null }) {
  if (errors == null) return <div className="pnote">{t("正在读取…")}</div>;
  if (!errors.length) return <div className="pnote">{t("近 30 天没有执行错误")}</div>;
  const time = (t: number) => new Date(t).toLocaleString("zh-CN", { hour12: false, month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" });
  const span = (e: CardError) => { const s = Math.round(((e.ended ?? Date.now()) - e.at) / 1000); return s < 60 ? t("{0} 秒", [s]) : t("{0} 分钟", [Math.round(s / 60)]); };
  return <>{errors.map((e, i) => (
    <div key={i} className={`err-row ${e.ended == null ? "live" : ""}`}>
      <div className="meta"><span className="num">{time(e.at)}</span><span>{e.ended == null ? t("进行中") : t("持续 {0}", [span(e)])}</span></div>
      <div className="txt">{e.text}</div>
    </div>
  ))}</>;
}

export function DetailSide({ record, view, draft, busy, onClose, onEdit, onToggle, onSaveDraft, onRevertDraft, onCloseAll, onRestore, onRecordsTab }: {
  record: HedgingRecord;
  view: CardView;
  draft: Draft | null;
  busy: boolean;
  onClose: () => void;
  onEdit: () => void;
  onToggle: () => void;
  onSaveDraft: () => void;
  onRevertDraft: () => void;
  onCloseAll: () => void;
  onRestore: () => void;
  onRecordsTab: () => void;
}) {
  const [a, b] = view.legs;
  const errors = useCardErrors(record.hedging.id);
  const ladder = record.hedging.positionLadder;
  const oc = isOneClickOpen(record);
  const ex = record.execution;
  const tags = [
    ex.stop_after_round && t("单回合"),
    record.runtime_state?.stop_loss_closing && t("止损平仓中"), ex.disable_open && t("禁开"), ex.disable_close && t("禁清"), ex.full_to_disable_open && t("满限额禁开"),
    ex.stop_loss != null && t("止损 {0}", [stopLossText(record)]),
    [ex.mmr_forbid_open, ex.mmr_force_reduce, ex.liq_forbid_open, ex.liq_force_reduce].filter((v) => Number(v) > 0).length && t("风险阈值 {0} 项", [[ex.mmr_forbid_open, ex.mmr_force_reduce, ex.liq_forbid_open, ex.liq_force_reduce].filter((v) => Number(v) > 0).length]),
    ex.ab_first && t("先下 {0} 腿", [ex.ab_first === "long" ? "A" : "B"]),
    ex.card_options?.adjustment && t("定时调仓"),
    (ex.card_options?.price_alert || ex.card_options?.greater_price_alert || ex.card_options?.less_price_alert) && t("价格提醒"),
    ex.card_options?.start_time_ms ? t("开始 {0}", [new Date(ex.card_options.start_time_ms).toLocaleString("zh-CN", { hour12: false })]) : null,
    ex.card_options?.transfer && t("移仓"),
    ex.card_options?.disable_hl_reverse_close && t("禁止反向平仓"),
  ].filter(Boolean) as string[];
  const on = view.status !== "disabled";
  const draftText = draft ? [draft.entryBps !== view.entryBps && t("入场线 → {0}", [bpsText(draft.entryBps)]), draft.exitBps !== view.exitBps && t("出场线 → {0}", [bpsText(draft.exitBps)])].filter(Boolean).join("，") : "";
  const gapBad = draft != null && spreadGapTooSmall(String(draft.entryBps), String(draft.exitBps));
  return (
    <aside className="wb-pane wb-side" aria-label={t("策略摘要与最近记录")}>
      <div className="head"><span><b>{view.name}</b> {a.short} ⇄ {b.short}</span><button type="button" className="btn sm" onClick={onClose} title={t("收起详情（Esc）")}>{t("收起 ✕")}</button></div>
      <div className="scroll">
        <DetailStats record={record} view={view} where="side" />
        <section className="wb-sec">
          <div className="st-head"><b>{t("策略")}</b>
            <button type="button" className={`tgl ${on ? "on" : ""}`} role="switch" aria-checked={on} disabled={busy || view.closing} title={view.closing ? t("正在平掉全部仓位，完成后保持暂停") : undefined} onClick={onToggle}><i /><span>{view.status === "running" ? t("运行中") : view.status === "reduce-only" ? t("只减仓") : t("已暂停")}</span></button>
            <button type="button" className="btn sm edit" onClick={onEdit}><span aria-hidden="true">✎</span>{t("编辑策略")}</button>
          </div>
          {oc ? <div className="st-oc"><span>{t("一键开仓中")}</span>{oneClickSaved(record.hedging.id) ? <button type="button" className="btn sm" disabled={busy} onClick={onRestore}>{t("恢复原设置")}</button> : null}</div> : (
            <div className="st-lines">
              <div><span>{ladder ? t("首档开仓") : t("入场线")}{!view.ratio && (view.entryBps ?? 0) < 0 ? <i className="negtag">{t("负开")}</i> : null}</span><b className="acc">{view.ratio ? view.ratioText?.entry : bpsText(view.entryBps)}</b>{view.hasPosition ? <small title={executedHint(record)}>{t("实开")} {executedText(record, "open")}</small> : null}</div>
              <div><span>{ladder ? t("首档清仓") : t("出场线")}</span><b className="exi">{view.ratio ? view.ratioText?.exit : bpsText(view.exitBps)}</b>{view.hasPosition ? <small title={executedHint(record)}>{t("实清")} {executedText(record, "close")}</small> : null}</div>
            </div>)}
          <div className="st-rows">
            {ladder ? <div><span>{t("仓位梯度")}</span><b>{t("开")} {ladder.open.length}  {t("/ 清")} {ladder.close.length}  {t("档")}</b></div> : null}
            <div><span>{t("开平依据")}</span><b>{view.ratio ? t("比值") : t("差价")}</b></div>
            <div><span>{t("规模上限")}</span><b>{view.ratio ? t("较大腿") : t("单腿")} {moneyText(view.maxNotional, 0)} · {t("合计")} {view.maxNotional == null ? "--" : moneyText(view.maxNotional * 2, 0)} {view.quote}</b></div>
            <div><span>{t("单笔金额")}</span><b>{moneyText(view.minOrder, 0)}–{moneyText(view.maxOrder, 0)} {view.quote}</b></div>
            <div><span>{t("执行")}</span><b>{TRADING_MODES[tradingMode(ex.mode)].label}  {t("· 滑点")} {ex.slippage_ticks} tick</b></div>
            <div><span>{t("杠杆")}</span><b>A {ex.long_leverage ? `${ex.long_leverage}x` : "--"} · B {ex.short_leverage ? `${ex.short_leverage}x` : "--"}</b></div>
          </div>
          {tags.length ? <div className="st-tags">{tags.map((t) => <span key={t}>{t}</span>)}</div> : null}
          {draft ? <div className="sdirty"><span>{draftText || t("有未保存的修改")}{gapBad ? <span className="warn">{t("（入场线与出场线至少相差 0.2%）")}</span> : null}</span><span className="sp" />
            <button type="button" className="btn ghost sm" onClick={onRevertDraft}>{t("撤销")}</button><button type="button" className="btn primary sm" disabled={busy || gapBad} onClick={onSaveDraft}>{t("保存")}</button></div> : null}
          {view.hasPosition ? <button type="button" className="btn danger st-close" disabled={busy} onClick={onCloseAll}>{t("平掉全部仓位")}</button> : null}
        </section>
        <section className="wb-sec recs">
          <div className="wb-sh">{t("最近记录")}<button type="button" className="btn ghost sm" onClick={onRecordsTab}>{t("底部看全部 →")}</button></div>
          <RecentRecords record={record} />
        </section>
        <section className="wb-sec errs">
          <div className="wb-sh">{t("错误记录")}{errors?.length ? <span className={`errcount ${errors[0].ended == null ? "live" : ""}`}>{errors.length}</span> : null}</div>
          <ErrorRecords errors={errors} />
        </section>
      </div>
    </aside>
  );
}

function watchDepthLabel(leg: OpportunityView["a_leg"], showColumnLabel = false): string {
  if (hasAssumedDepth(leg.venue, leg.market_type)) return assumedDepthLabel();
  return showColumnLabel ? t("一档量 {0}", [leg.size]) : leg.size;
}

/** 只看行情的报价：毛价差（或比值）与两腿盘口价；与 DetailStats 一样两处渲染、由 CSS 选一份显示。 */
function WatchStats({ watch, view, where }: { watch: OpportunityView; view: CardView; where: "center" | "side" }) {
  return (
    <div className={`wb-stats wb-stats--${where}`}>
      <div className="wb-quote">
        {view.ratio
          ? <div className="q"><span className="k">{t("比值")}</span><span className={`v ${view.stale ? "mute" : ""}`}>{view.ratioText?.open}</span><span className="s">{view.ratioBase ? t("相对回归比例 {0}", [view.ratioBase]) : t("不同标的按比值开平")}</span></div>
          : <div className="q"><span className="k">{t("价差")}</span><span className={`v ${view.stale ? "mute" : ""}`}>{bpsText(view.midBps)}</span><span className="s">{t("A 买 / B 卖 · 毛价差")}</span></div>}
        <div className="q"><span className="k">{t("A 盘口价")}</span><span className={`v num ${view.stale ? "mute" : ""}`}>{watch.a_leg.price}</span><span className="s">{watchDepthLabel(watch.a_leg, true)}</span></div>
        <div className="q"><span className="k">{t("B 盘口价")}</span><span className={`v num ${view.stale ? "mute" : ""}`}>{watch.b_leg.price}</span><span className="s">{watchDepthLabel(watch.b_leg, true)}</span></div>
      </div>
    </div>
  );
}

/** 只看行情的价差详情中栏：报价条（毛价差、两腿盘口价）、价差图（监控组合的历史）与两腿行情；没有规则线可拖。 */
export function WatchCenter({ watch, view, period, onPeriod, range, onRange, missing, onCopy, onWallets }: {
  watch: OpportunityView;
  /** 缺少执行钱包的腿（显示名）；有缺失时不能设置规则。 */
  missing: string[];
  onCopy: (text: string) => void;
  onWallets: () => void;
  view: CardView;
  period: SpreadHistoryPeriod;
  onPeriod: (p: SpreadHistoryPeriod) => void;
  range: ChartRange | null;
  onRange: (r: ChartRange | null) => void;
}) {
  const [a, b] = view.legs;
  const legs = [[a, watch.a_leg, t("A 买")], [b, watch.b_leg, t("B 卖")]] as const;
  return (
    <section className="wb-pane" aria-label={t("价差详情")}>
      <div className="wb-chead">
        <SymbolTitle legs={view.legs} onCopy={onCopy} />
        <div className="wb-badges"><span className="pill">{t("只看行情")}</span>{pairBadges(view.legs, [null, null])}</div>
        <ChartTools period={period} range={range} onPeriod={onPeriod} onRange={onRange} />
      </div>
      <Alerts items={missing.length ? [{ tone: "warn", body: <><b>{t("缺少钱包：")}</b>{missing.join("、")}  {t("没有可用钱包，添加后才能设置规则。")}</>,
        acts: <button type="button" className="btn sm" onClick={onWallets}>{t("去添加钱包")}</button> }] : []} />
      <WatchStats watch={watch} view={view} where="center" />
      <div className="wb-cbody">
        <div className="wb-sec chart">
          <SpreadChart source="opportunity" id={watch.id} period={period} range={range} legs={[{ market: a.market, pair: a.pair }, { market: b.market, pair: b.pair }]} liveMid={view.midBps == null ? null : view.midBps / 100} ratio={view.ratio ? { base: Number(view.ratioBase) > 0 ? Number(view.ratioBase) : null } : undefined} lines={{ entry: null, exit: null }} />
        </div>
        <div className="wb-sec">
          <div className="wb-sh">{t("两腿行情")}</div>
          <table className="wb-table">
            <thead><tr><th>{t("腿")}</th><th>{t("交易所 · 产品")}</th><th>{t("原生品种")}</th><th className="r">{t("盘口价")}</th><th className="r">{t("一档量")}</th></tr></thead>
            <tbody>{legs.map(([l, leg, label]) => (
              <tr key={l.marker}><td><span className={`legtag ${l.marker.toLowerCase()}`}>{label}</span></td><td>{l.short}</td><td className="num">{leg.instrument}</td>
                <td className="r num">{leg.price}</td><td className="r num">{watchDepthLabel(leg)}</td></tr>))}</tbody>
          </table>
        </div>
      </div>
    </section>
  );
}

/** 只看行情的价差右栏：没有规则时只给“设置规则”（缺钱包时说明原因）与“从自选移除”。 */
export function WatchSide({ watch, view, missing, busy, onClose, onSetRule, onRemove }: {
  watch: OpportunityView;
  view: CardView;
  /** 没有可用钱包的腿，例如 “Binance 现货”。 */
  missing: string[];
  busy: boolean;
  onClose: () => void;
  onSetRule: () => void;
  onRemove: () => void;
}) {
  const [a, b] = view.legs;
  return (
    <aside className="wb-pane wb-side" aria-label={t("策略摘要")}>
      <div className="head"><span><b>{view.name}</b> {a.short} ⇄ {b.short}</span><button type="button" className="btn sm" onClick={onClose} title={t("收起详情（Esc）")}>{t("收起 ✕")}</button></div>
      <div className="scroll">
        <WatchStats watch={watch} view={view} where="side" />
        <section className="wb-sec">
          <div className="st-head"><b>{t("策略")}</b></div>
          <div className="pnote">{t("只看行情，还没有规则。")}</div>
          <div className="st-acts">
            {missing.length ? <span className="warn">{t("缺少钱包（")}{missing.join("、")}{t("），不能设置规则")}</span>
              : <button type="button" className="btn primary sm" disabled={busy} onClick={onSetRule}>{t("设置规则")}</button>}
            <button type="button" className="btn ghost sm" disabled={busy} onClick={onRemove} title={t("停止订阅行情；历史回合与成交保留")}>{t("从自选移除")}</button>
          </div>
        </section>
      </div>
    </aside>
  );
}
