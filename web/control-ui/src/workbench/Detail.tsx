//! 套利工作台的详情（方案 A2）：中栏是头部卡（品种、结构标记、实时报价、两腿行情）与图表卡（价差图），
//! 右栏是「策略规则」（启停、持仓条与仓位操作、入场 / 出场线、规则摘要、高级设置、每腿保证金、错误记录）。
//! 数据来自工作台的策略轮询；价差图另读历史。图上拖动的入场 / 出场线是草稿，在右栏底部保存或撤销。
//! 编辑全部参数在策略窗口里进行，这里只提供入口；平仓沿用已有的人工全平命令。
//! 只看行情的价差（监控组合）用 WatchCenter / WatchSide：只有行情与“设置规则 / 从自选移除”。
import { TickNum } from "../ui/motion";
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { listHedgingFills } from "../api/control-api";
import type { HedgingRecord, OpportunityView, SpreadHistoryPeriod } from "../api/contracts";
import { FUTURES_RATIO_POSITION_STRATEGY_ID, TRADING_MODES, futuresRatioSetting, tradingMode } from "../hedgingModel";
import { ratioToRegressionPercent } from "../futuresRatio";
import { bpsText, closeDisplayLeg, countdownText, positionQuantityText, executedHint, executedText, fundingDiff, moneyText, qtyText, signedText, stopLossText, symbolOf, type CardView, type LegView } from "./cardModel";
import { isOneClickOpen, oneClickSaved } from "./oneClick";
import { assumedDepthLabel, hasAssumedDepth } from "../bookDepth";
import { nullableTotal } from "../profit-display";
import { useCardErrors, type CardError } from "./errorLog";
import { ChartTools, SpreadChart, type ChartRange } from "./SpreadChart";
import { MarketBadge, PairIcon, productShort, venueOfMarket } from "./VenueBadge";
import { VENUE_LABELS } from "../VenueLogo";
import { t } from "../i18n";
import { usePageVisible } from "../usePageVisible";
import { spreadGapTooSmall } from "./ruleDraft";
import { Sk, SkGroup, SkRows } from "../ui/Skeleton";

export interface Draft { id: string; entryBps: number; exitBps: number }

const pct = (bps: number | null | undefined) => (bps == null ? null : bps / 100);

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

const COPY_ICON = <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="2" /><path d="M10.5 3.5v-.5a1.5 1.5 0 0 0-1.5-1.5H4A1.5 1.5 0 0 0 2.5 3v5A1.5 1.5 0 0 0 4 9.5h.5" /></svg>;

/** 头部左侧：币种图标、名称（点开切换价差）与结构标记；右侧是复制品种代码。 */
function PairHead({ view, badges, onPalette, onCopy }: { view: CardView; badges: ReactNode; onPalette: () => void; onCopy: (text: string) => void }) {
  const [a, b] = view.legs;
  const code = `${symbolOf(a.market, a.pair)} ⇄ ${symbolOf(b.market, b.pair)}`;
  return <>
    <button type="button" className="pcoin" onClick={onPalette} title={t("切换价差（⌘K）")}>
      <PairIcon a={a.base} b={b.base} size="lg" />
      <span className="pname"><b>{view.name}<span className="chev" aria-hidden="true">▾</span></b><span className="pbadges">{badges}</span></span>
    </button>
    <button type="button" className="btn ghost icon sm pcopy" title={t("复制品种代码")} aria-label={t("复制品种代码")} onClick={() => onCopy(code)}>{COPY_ICON}</button>
  </>;
}

/** 结构标记：异币、同所、计价币不同。 */
function structureBadges([a, b]: [LegView, LegView], quotes: [string | null | undefined, string | null | undefined]): ReactNode[] {
  const out: ReactNode[] = [];
  if (a.base !== b.base) out.push(<span key="x" className="badge" title={t("两腿标的不同：{0} / {1}", [a.base, b.base])}>{t("异币")}</span>);
  if (a.market.split("-")[0] === b.market.split("-")[0]) out.push(<span key="v" className="badge" title={t("同一交易所内跨产品")}>{t("同所")}</span>);
  if (quotes[0] && quotes[1] && quotes[0] !== quotes[1]) out.push(<span key="q" className="badge warn" title={t("两腿计价币不同，收益按名义金额合计，不换汇")}>{quotes[0]} / {quotes[1]}</span>);
  return out;
}

/** 头部右侧的实时报价：可建仓 / 可平仓价差、距触发、中位价差（大字）。 */
function Pq({ label, tip, value, cls = "", big = false }: { label: string; tip: string; value: ReactNode; cls?: string; big?: boolean }) {
  return <div className={`pq ${big ? "big" : ""}`}><small title={tip}>{label}</small><b className={`num ${cls}`}><TickNum value={value} /></b></div>;
}

/** 两腿的「腿 · 市场」单元格：多 / 空、交易所图标、交易所名与产品 · 原生品种。 */
function LegCell({ leg, long }: { leg: LegView; long: boolean }) {
  const venue = venueOfMarket(leg.market);
  return (
    <div className="qleg"><span className={`side ${long ? "long" : "short"}`}>{long ? t("多") : t("空")}</span><MarketBadge market={leg.market} size="" />
      <span className="qn"><b>{venue ? VENUE_LABELS[venue] : leg.short}</b><small>{productShort(leg.market)} · <span className="num">{leg.pair}</span></small></span></div>
  );
}

/** 资金费单元格：本期费率与「每 Nh · 倒数」；现货等不适用时给原因。 */
function FundingCell({ leg, now }: { leg: LegView; now: number }) {
  if (!leg.fundingApplicable) return <span className="mute" title={t("现货不收资金费")}>—</span>;
  if (leg.fundingRate == null) return <span className="mute">--</span>;
  return <span className="q2"><span className={leg.fundingRate > 0 ? "up" : leg.fundingRate < 0 ? "down" : ""}>{signedText(leg.fundingRate * 100, 4)}%</span>
    <small className="mute">{leg.fundingHours == null ? "" : t("每 {0}h", [Number(leg.fundingHours.toFixed(2))])} · {countdownText(leg.nextSettle, now)}</small></span>;
}

/** 有规则的价差中栏（方案 A2）：上方头部卡（品种、结构标记、实时报价、两腿行情），下方图表卡（价差图，可拖入场 / 出场线）。 */
export function DetailCenter({ record, view, draft, period, onPeriod, range, onRange, onDrag, walletOf, closing, onCopy, onRebalance, onPalette }: {
  record: HedgingRecord;
  /** 已提交全平、还在等账户确认。 */
  closing: boolean;
  onCopy: (text: string) => void;
  onRebalance: (mode: "fill" | "reduce") => void;
  /** 点品种名打开命令面板切换价差。 */
  onPalette: () => void;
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
  // 比值策略：入场 / 出场线是原始比值；设了回归比例（现货比值默认 1）时换成相对它的偏离 %，与列表显示一致。
  const ratioChart = view.ratio ? (() => {
    const regression = futuresRatioSetting(record, 4) ?? (record.hedging.strategy === FUTURES_RATIO_POSITION_STRATEGY_ID ? null : 1);
    const unit = (raw: unknown) => {
      const r = Number(raw);
      if (raw == null || !Number.isFinite(r) || r <= 0) return null;
      return regression == null ? r : ratioToRegressionPercent(r, regression);
    };
    return { base: regression, unit };
  })() : null;
  // 持仓时看可平仓价差与出场线，空仓时看可建仓价差与入场线；距触发为负表示已满足。
  const tradable = view.hasPosition ? view.closeBps : view.openBps;
  const dist = view.hasPosition ? (view.closeBps != null && view.liveExitBps != null ? view.closeBps - view.liveExitBps : null)
    : (view.openBps != null && view.entryBps != null ? view.entryBps - view.openBps : null);
  const hitCls = view.hasPosition ? "hitx" : "hit";
  const statusBadge = view.diagnostic ? <span className="badge err" title={view.diagnostic}>{t("需处理")}</span>
    : view.stale ? <span className="badge warn" title={t("行情暂时没有更新")}>{t("行情中断")}</span>
    : <span className={`badge ${view.status === "running" ? "run" : ""}`}>{view.status === "running" ? t("运行中") : view.status === "reduce-only" ? t("只减仓") : t("已暂停")}</span>;
  const badges = <>
    {view.ratio ? <span className="badge ratio" title={t("按两腿价格比值开平")}>{t("比值")}</span> : <span className="badge" title={t("按两腿价格的百分比差开平")}>{t("差价")}</span>}
    {statusBadge}
    {record.execution.stop_after_round ? <span className="badge" title={t("完成一次建仓和平仓后自动暂停")}>{t("单回合")}</span> : null}
    {tradingMode(record.execution.mode) !== "standard" ? <span className="badge">{TRADING_MODES[tradingMode(record.execution.mode)].label}</span> : null}
    {structureBadges(view.legs, [record.long.pair?.quote, record.short.pair?.quote])}
  </>;
  // 价格按量级保留小数：千以上 2 位、1 以上 4 位，更小的币保留 8 位有效数字。
  const px = (i: number) => {
    const v = Number(record.metrics[i]);
    if (record.metrics[i] == null || !Number.isFinite(v)) return "--";
    const abs = Math.abs(v);
    return abs >= 1000 ? v.toLocaleString("en-US", { maximumFractionDigits: 2 }) : abs >= 1 ? v.toLocaleString("en-US", { maximumFractionDigits: 4 }) : v.toLocaleString("en-US", { maximumSignificantDigits: 8 });
  };
  return (
    <section className="a2c" aria-label={t("价差详情")}>
      <div className="a2-main">
        <div className="card pcard">
          <div className="pairbar">
            <PairHead view={view} badges={badges} onPalette={onPalette} onCopy={onCopy} />
            <div className="pquote">
              <Pq label={view.hasPosition ? t("可平仓价差") : t("可建仓价差")} tip={view.hasPosition ? t("A 买一 / B 卖一：低于出场线时平仓") : t("A 卖一 / B 买一：高于入场线时建仓")}
                value={view.ratio ? (view.hasPosition ? view.ratioText?.close : view.ratioText?.open) ?? "--" : bpsText(tradable)}
                cls={view.stale ? "mute" : (view.hasPosition ? view.exitHit : view.entryHit) && !oc ? hitCls : ""} />
              {!oc && dist != null ? <Pq label={view.hasPosition ? t("距出场") : t("距入场")} tip={t("按可成交价计算，与规则触发一致")}
                value={dist < 0 ? t("已满足") : bpsText(dist).replace(/^[+−-]/, "")} cls={dist < 0 ? hitCls : ""} /> : null}
              <Pq big label={t("中位价差")} tip={t("中间价之差：B 中间价 ÷ A 中间价 − 1；只改显示，规则仍按可成交价触发")}
                value={view.ratio ? view.ratioText?.open ?? "--" : bpsText(view.midBps)} cls={view.stale ? "mute" : ""} />
            </div>
          </div>
          <div className="legs">
            <table className="g qt">
              <thead><tr><th>{t("腿 · 市场")}</th><th className="r">{t("买一")}</th><th className="r">{t("卖一")}</th><th className="r" title={t("本期资金费率与距下次结算")}>{t("资金费 · 倒数")}</th><th className="r">{t("钱包")}</th></tr></thead>
              <tbody>{([[a, record.long, 16, 1, true], [b, record.short, 2, 17, false]] as const).map(([l, side, bid, ask, long]) => (
                <tr key={l.marker} className={view.stale ? "stale" : ""}>
                  <td><LegCell leg={l} long={long} /></td>
                  <td className="r num">{px(bid)}</td><td className="r num">{px(ask)}</td>
                  <td className="r num"><FundingCell leg={l} now={now} /></td>
                  <td className="r">{walletOf(side.leg.account) ?? <span className="mute">--</span>}</td>
                </tr>))}</tbody>
            </table>
          </div>
        </div>
        <div className="a2-alerts">
          <Alerts items={[
            ...(view.diagnostic ? [{ tone: "err" as const, body: <><b>{t("执行异常：")}</b>{view.diagnostic}{t("。核对订单和持仓后再启用；暂停期间仍可平仓。")}</> }] : []),
            ...(imbalance ? [{ tone: "warn" as const, body: <><b>{t("两腿数量不一致：")}</b><span className="num">A {qtyText(imbalance.a)} · B {qtyText(imbalance.b)} {a.base}</span></>,
              acts: <><button type="button" className="btn sm" onClick={() => onRebalance("fill")}>{t("补齐欠腿")} {qtyText(imbalance.diff)}</button><button type="button" className="btn sm" onClick={() => onRebalance("reduce")}>{t("减掉多出")} {qtyText(imbalance.diff)}</button></> }] : []),
            ...(closing && view.hasPosition ? [{ tone: "info" as const, body: <><b>{t("平仓已提交，")}</b>{t("两腿按已确认的仓位分别只减仓，等待账户确认。")}</> }] : []),
          ]} />
        </div>
        <div className="card ccard">
          <div className="chead2">
            <div className="ctabs" role="tablist" aria-label={t("图表")}><button type="button" className="ctab on" role="tab" aria-selected="true">{t("历史价差")}</button></div>
            <ChartTools period={period} range={range} onPeriod={onPeriod} onRange={onRange} />
          </div>
          <div className="chart-wrap">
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

/** 后端记录的执行错误（最新在前，保留 30 天）；仍在显示的标“进行中”。 */
function ErrorRecords({ errors }: { errors: CardError[] | null }) {
  if (errors == null) return <SkRows rows={3} cols={[22, 55]} rowH={26} label={t("正在读取执行错误")} />;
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

/** 资金费差（做多 A、做空 B 每个周期的净费率）：持仓条里的一项，空仓时缩成一行小字。 */
function CarryMetric({ view, inline = false }: { view: CardView; inline?: boolean }) {
  const { diff, hours } = fundingDiff(view.legs);
  const tip = t("做多 A、做空 B 时每个结算周期的资金费差，正数表示净收取");
  const label = t("资金费差 · {0}h", [Number(hours.toFixed(2))]);
  const v = diff == null ? <b className="num mute">—</b> : <b className={`num ${diff > 0 ? "up" : diff < 0 ? "down" : ""}`}>{signedText(diff * 100, 4)}%</b>;
  return inline ? <span className="flat-carry"><span title={tip}>{label}</span> {v}</span>
    : <div className="position-metric position-carry"><small title={tip}>{label}</small>{v}</div>;
}

/** 持仓条：有持仓时是本回合净收益、持仓名义、未实现、资金费与资金费差；空仓时一行状态。 */
function PositionMetrics({ record, view }: { record: HedgingRecord | null; view: CardView }) {
  if (!record) return <><span>{t("只看行情")}</span><CarryMetric view={view} inline /></>;
  if (!view.hasPosition) {
    const dist = view.openBps != null && view.entryBps != null ? view.entryBps - view.openBps : null;
    return <><span>{t("未持仓")}</span>{dist == null || isOneClickOpen(record) ? null : <small>{dist <= 0 ? t("已达入场线") : t("距入场 {0}", [bpsText(dist).replace(/^[+−-]/, "")])}</small>}<CarryMetric view={view} inline /></>;
  }
  const [a, b] = view.legs;
  const acc = record.latest_episode?.status === "open" ? record.latest_episode.accounting : undefined;
  const upnl = nullableTotal([record.long.position, record.short.position].map((p) => (p?.quantity === 0 ? 0 : p?.unrealizedPnl ?? null)));
  const funding = acc ? nullableTotal([acc.longFunding, acc.shortFunding]) : null;
  const tone = (v: number | null) => (v == null ? "" : v > 0 ? "up" : v < 0 ? "down" : "");
  return <>
    <div className="position-metric"><small title={t("价差盈亏 + 资金费 + 手续费")}>{t("本回合净收益")}</small><b className={`num ${tone(view.roundProfit)}`}><TickNum value={signedText(view.roundProfit)} /></b></div>
    <div className="position-metric"><small>{t("持仓名义")}</small><b className="num">{moneyText((a.notional ?? 0) + (b.notional ?? 0), 2)} <span>{view.quote}</span></b></div>
    <div className="position-metric position-breakdown"><small>{t("未实现")}</small><b className={`num ${tone(upnl)}`}><TickNum value={signedText(upnl)} /></b></div>
    <div className="position-metric position-breakdown"><small>{t("资金费")}</small><b className={`num ${tone(funding)}`}>{signedText(funding)}</b></div>
    <CarryMetric view={view} />
  </>;
}

/** 每腿保证金：交易所、钱包与距强平（低于 20% 标黄）。 */
function Margin({ view, wallets, balanced }: { view: CardView; wallets: [string | null, string | null]; balanced: boolean | null }) {
  return (
    <div className="rp-margin">
      <div className="mrow mh"><span>{t("保证金")} {balanced == null ? null : balanced ? <span className="pill ok">{t("两腿平衡")}</span> : <span className="pill warn">{t("两腿不平衡")}</span>}</span><span>{t("钱包")}</span><span>{t("距强平")}</span></div>
      {view.legs.map((l, i) => {
        const venue = venueOfMarket(l.market);
        return (
          <div key={l.marker} className="mrow">
            <span className="mch"><MarketBadge market={l.market} /><b>{venue ? VENUE_LABELS[venue] : l.short}</b><span className="mute">{productShort(l.market)}</span></span>
            <span>{wallets[i] ?? <span className="warn">{t("未添加钱包")}</span>}</span>
            <span className="num">{l.liqDistance == null ? <span className="mute">—</span> : <span className={l.liqDistance < 0.2 ? "warn" : ""}>{(l.liqDistance * 100).toFixed(1)}%</span>}</span>
          </div>
        );
      })}
    </div>
  );
}

/** 有规则的价差右栏（方案 A2「策略规则」）：标题与启停、持仓条和仓位操作、入场 / 出场线、规则摘要、高级设置标签、
 *  每腿保证金与错误记录；底部在图上拖过线时出现保存 / 撤销，平时只留「已保存 · 编辑规则」。 */
export function DetailSide({ record, view, draft, busy, walletOf, onEdit, onToggle, onSaveDraft, onRevertDraft, onCloseAll, onOneClickOpen, onRestore }: {
  record: HedgingRecord;
  view: CardView;
  draft: Draft | null;
  busy: boolean;
  walletOf: (account: string) => string | null;
  onEdit: () => void;
  onToggle: () => void;
  onSaveDraft: () => void;
  onRevertDraft: () => void;
  onCloseAll: () => void;
  onOneClickOpen: () => void;
  onRestore: () => void;
}) {
  const [a, b] = view.legs;
  const errors = useCardErrors(record.hedging.id);
  const ladder = record.hedging.positionLadder;
  const oc = isOneClickOpen(record);
  const ex = record.execution;
  const tags = [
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
  const entryChg = draft != null && draft.entryBps !== view.entryBps, exitChg = draft != null && draft.exitBps !== view.exitBps;
  const gapBad = draft != null && spreadGapTooSmall(String(draft.entryBps), String(draft.exitBps));
  const canClose = view.hasPosition && !view.closing;
  const imbalance = imbalanceOf(view.legs);
  const stateTone = view.state.tone === "err" ? "err" : view.state.tone === "warn" ? "warn" : view.state.tone === "mute" ? "mute" : "";
  const lev = (v: string | number | null | undefined, market: string) => (market.endsWith("-spot") ? t("现货 1x") : v ? `${v}x` : "--");
  return (
    <aside className="a2-side" aria-label={t("策略规则")}>
      <div className="rpanel">
        <div className="rp-head">
          <div className="rp-tt"><b>{t("策略规则")}</b><span className={`rp-st ${stateTone}`}>{view.state.text}</span></div>
          <button type="button" className={`tgl ${on ? "on" : ""}`} role="switch" aria-checked={on} disabled={busy || view.closing}
            title={view.closing ? t("正在平掉全部仓位，完成后保持暂停") : on ? t("暂停后不再按信号建仓或平仓\n风险强减仍然生效") : t("启用后按规则自动交易")} onClick={onToggle}>
            <i /><span>{view.status === "running" ? t("运行中") : view.status === "reduce-only" ? t("只减仓") : t("已暂停")}</span></button>
        </div>
        <div className="rp-body sm-body">
          <div className={`position-summary ${view.hasPosition ? "" : "flat"}`}>
            <div className="pos-metrics"><PositionMetrics record={record} view={view} /></div>
            <div className="pos-acts">
              {oc ? (oneClickSaved(record.hedging.id) ? <button type="button" className="btn sm" disabled={busy} onClick={onRestore} title={t("恢复进入一键状态前的入场 / 出场设置")}>{t("恢复原设置")}</button> : null)
                : <button type="button" className="btn sm" disabled={busy || view.status === "disabled"} onClick={onOneClickOpen}
                    title={view.status === "disabled" ? t("规则已暂停，启用后才能一键开仓") : t("按单笔金额分批建仓，直到规模上限；每批都按正常流程确认")}>{t("一键开仓")}</button>}
              <button type="button" className="btn danger sm" disabled={busy || !canClose} onClick={onCloseAll}
                title={canClose ? t("两腿按已确认仓位分别只减仓") : view.closing ? t("平仓已提交，等待确认") : t("没有已确认的持仓")}>{t("平仓")}{view.hasPosition ? <small>{positionQuantityText(closeDisplayLeg(view.legs))}</small> : null}</button>
            </div>
          </div>
          {oc ? <div className="st-oc"><span>{t("一键开仓中")}</span></div> : (
            <div className="sm-lines">
              <div className={`sm-line en ${entryChg ? "chg" : ""}`}><small title={ladder ? t("首个开仓档") : t("可建仓价差（A 卖一 / B 买一）高于此值时建仓")}>{ladder ? t("开仓首档") : t("入场线")}{!view.ratio && (view.entryBps ?? 0) < 0 ? <i className="negtag">{t("负开")}</i> : null}</small>
                <b className="num">{view.ratio ? view.ratioText?.entry : bpsText(entryChg ? draft!.entryBps : view.entryBps)}</b>
                {entryChg ? <s className="was">{bpsText(view.entryBps)}</s> : view.hasPosition ? <small className="was" title={executedHint(record)}>{t("实开")} {executedText(record, "open")}</small> : null}</div>
              <div className={`sm-line ex ${exitChg ? "chg" : ""}`}><small title={ladder ? t("首个清仓档") : t("可平仓价差（A 买一 / B 卖一）低于此值时平仓")}>{ladder ? t("清仓首档") : t("出场线")}</small>
                <b className="num">{view.ratio ? view.ratioText?.exit : bpsText(exitChg ? draft!.exitBps : view.exitBps)}</b>
                {exitChg ? <s className="was">{bpsText(view.exitBps)}</s> : view.hasPosition ? <small className="was" title={executedHint(record)}>{t("实清")} {executedText(record, "close")}</small> : null}</div>
            </div>)}
          <div className="sm-list">
            <div className="sm-r"><span>{t("开平依据")}</span><span className="num">{view.ratio ? t("比值") : t("差价")} · {ladder ? t("梯度 {0} 开 / {1} 清", [ladder.open.length, ladder.close.length]) : t("两条线")}</span></div>
            <div className="sm-r"><span title={t("每腿名义价值，只限制建仓")}>{t("规模上限")}</span><span className="num">{view.ratio ? t("较大腿") : t("单腿")} {moneyText(view.maxNotional, 0)} {view.quote}</span></div>
            <div className="sm-r"><span>{t("单笔金额")}</span><span className="num">{moneyText(view.minOrder, 0)} – {moneyText(view.maxOrder, 0)} {view.quote}</span></div>
            <div className="sm-r"><span>{t("杠杆")}</span><span className="num"><MarketBadge market={a.market} />{lev(ex.long_leverage, a.market)}<span className="mute"> · </span><MarketBadge market={b.market} />{lev(ex.short_leverage, b.market)}</span></div>
            <div className="sm-r"><span>{t("执行")}</span><span className="num">{TRADING_MODES[tradingMode(ex.mode)].label} · {t("滑点 {0} tick", [ex.slippage_ticks])}</span></div>
          </div>
          <div className="sm-tags">{tags.length ? tags.map((x) => <span key={x} className="sm-tag">{x}</span>) : <span className="mute">{t("没有启用高级设置")}</span>}</div>
          <Margin view={view} wallets={[walletOf(record.long.leg.account), walletOf(record.short.leg.account)]} balanced={view.hasPosition ? imbalance == null : null} />
          {errors?.length ? <div className="rp-errs">
            <div className="mrow mh"><span>{t("错误记录")} <span className={`errcount ${errors[0].ended == null ? "live" : ""}`}>{errors.length}</span></span></div>
            <ErrorRecords errors={errors} />
          </div> : null}
        </div>
        <div className={`rp-foot sm-foot ${draft ? "" : "clean"}`}>
          {draft ? <>
            <div className="sm-diff">{t("未保存：{0}", [[entryChg && t("入场线"), exitChg && t("出场线")].filter(Boolean).join("、") || t("阈值")])}{gapBad ? <span className="warn">{t("（入场线与出场线至少相差 0.2%）")}</span> : null}</div>
            <button type="button" className="btn primary xl" disabled={busy || gapBad} onClick={onSaveDraft}>{t("保存规则")}</button>
          </> : null}
          <div className="rp-sub"><span className="rstate">{draft ? "" : t("已保存")}</span>
            <span className="rp-sub-r">{draft ? <button type="button" className="btn ghost sm" onClick={onRevertDraft}>{t("撤销修改")}</button> : null}
              <button type="button" className="btn sm" onClick={onEdit}>{t("编辑规则")}</button></span></div>
        </div>
      </div>
    </aside>
  );
}

function watchDepthLabel(leg: OpportunityView["a_leg"], showColumnLabel = false): string {
  if (hasAssumedDepth(leg.venue, leg.market_type)) return assumedDepthLabel();
  return showColumnLabel ? t("一档量 {0}", [leg.size]) : leg.size;
}

/** 只看行情的价差中栏：与有规则的价差同一头部卡与图表卡；报价换成毛价差与两腿盘口价，没有规则线可拖。 */
export function WatchCenter({ watch, view, period, onPeriod, range, onRange, missing, onCopy, onWallets, onPalette }: {
  watch: OpportunityView;
  /** 缺少执行钱包的腿（显示名）；有缺失时不能设置规则。 */
  missing: string[];
  onCopy: (text: string) => void;
  onWallets: () => void;
  onPalette: () => void;
  view: CardView;
  period: SpreadHistoryPeriod;
  onPeriod: (p: SpreadHistoryPeriod) => void;
  range: ChartRange | null;
  onRange: (r: ChartRange | null) => void;
}) {
  const [a, b] = view.legs;
  const legs = [[a, watch.a_leg, true], [b, watch.b_leg, false]] as const;
  const badges = <>
    <span className="badge" title={t("还没有规则，只订阅行情")}>{t("只看行情")}</span>
    {view.ratio ? <span className="badge ratio">{t("比值")}</span> : null}
    {structureBadges(view.legs, [null, null])}
  </>;
  return (
    <section className="a2c" aria-label={t("价差详情")}>
      <div className="a2-main">
        <div className="card pcard">
          <div className="pairbar">
            <PairHead view={view} badges={badges} onPalette={onPalette} onCopy={onCopy} />
            <div className="pquote">
              {view.ratio
                ? <Pq big label={t("比值")} tip={view.ratioBase ? t("相对回归比例 {0}", [view.ratioBase]) : t("不同标的按比值开平")} value={view.ratioText?.open ?? "--"} cls={view.stale ? "mute" : ""} />
                : <Pq big label={t("中位价差")} tip={t("A 买 / B 卖 · 毛价差")} value={bpsText(view.midBps)} cls={view.stale ? "mute" : ""} />}
            </div>
          </div>
          <div className="legs">
            <table className="g qt">
              <thead><tr><th>{t("腿 · 市场")}</th><th className="r">{t("盘口价")}</th><th className="r">{t("一档量")}</th><th className="r">{t("资金费 · 倒数")}</th></tr></thead>
              <tbody>{legs.map(([l, leg, long]) => (
                <tr key={l.marker} className={view.stale ? "stale" : ""}>
                  <td><LegCell leg={{ ...l, pair: leg.instrument }} long={long} /></td>
                  <td className="r num">{leg.price}</td><td className="r num">{watchDepthLabel(leg)}</td>
                  <td className="r num"><FundingCell leg={l} now={Date.now()} /></td>
                </tr>))}</tbody>
            </table>
          </div>
        </div>
        <div className="a2-alerts">
          <Alerts items={missing.length ? [{ tone: "warn", body: <><b>{t("缺少钱包：")}</b>{missing.join("、")}  {t("没有可用钱包，添加后才能设置规则。")}</>,
            acts: <button type="button" className="btn sm" onClick={onWallets}>{t("去添加钱包")}</button> }] : []} />
        </div>
        <div className="card ccard">
          <div className="chead2">
            <div className="ctabs" role="tablist" aria-label={t("图表")}><button type="button" className="ctab on" role="tab" aria-selected="true">{t("历史价差")}</button></div>
            <ChartTools period={period} range={range} onPeriod={onPeriod} onRange={onRange} />
          </div>
          <div className="chart-wrap">
            <SpreadChart source="opportunity" id={watch.id} period={period} range={range} legs={[{ market: a.market, pair: a.pair }, { market: b.market, pair: b.pair }]} liveMid={view.midBps == null ? null : view.midBps / 100} ratio={view.ratio ? { base: Number(view.ratioBase) > 0 ? Number(view.ratioBase) : null } : undefined} lines={{ entry: null, exit: null }} />
          </div>
        </div>
      </div>
    </section>
  );
}

/** 只看行情的价差右栏：三步说明怎么设规则；缺钱包时说明原因并给去添加的入口；底部「设置规则」与「从自选移除」。 */
export function WatchSide({ view, missing, busy, onSetRule, onRemove, onWallets }: {
  view: CardView;
  /** 没有可用钱包的腿，例如 “Binance 现货”。 */
  missing: string[];
  busy: boolean;
  onSetRule: () => void;
  onRemove: () => void;
  onWallets: () => void;
}) {
  return (
    <aside className="a2-side" aria-label={t("策略规则")}>
      <div className="rpanel">
        <div className="rp-head"><div className="rp-tt"><b>{t("策略规则")}</b><span className="rp-st mute">{t("只看行情，还没有规则")}</span></div></div>
        <div className="rp-body rp-intro">
          <div className="position-summary flat"><div className="pos-metrics"><PositionMetrics record={null} view={view} /></div></div>
          <div className="rp-steps">
            <div><i>1</i><span><b>{t("设两条线")}</b>{t("价差升到入场线以上建仓，回落到出场线以下平仓。")}</span></div>
            <div><i>2</i><span><b>{t("定规模")}</b>{t("规模上限限制最多持有多少，单笔金额决定每批下多少。")}</span></div>
            <div><i>3</i><span><b>{t("保存后启用")}</b>{t("新规则默认暂停，确认参数后再打开开关。")}</span></div>
          </div>
          {missing.length ? <div className="banner warn"><b>{t("缺少钱包：")}</b>{t("{0} 没有可用钱包，添加后才能设置规则。", [missing.join("、")])}
            <div className="acts"><button type="button" className="btn sm" onClick={onWallets}>{t("去添加钱包")}</button></div></div> : null}
        </div>
        <div className="rp-foot">
          {missing.length ? null : <button type="button" className="btn primary xl" disabled={busy} onClick={onSetRule}>{t("设置规则")}</button>}
          <div className="rp-sub"><span title={t("停止订阅行情；历史回合与成交保留")}><button type="button" className="btn ghost sm" disabled={busy} onClick={onRemove}>{t("从自选移除")}</button></span></div>
        </div>
      </div>
    </aside>
  );
}

