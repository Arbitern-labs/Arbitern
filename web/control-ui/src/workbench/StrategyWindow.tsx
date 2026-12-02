//! 策略设置窗口（方案 I）：左侧价差图（草稿的入场 / 出场线与梯度实时画在图上，可拖线）与按当前盘口的预览，
//! 右侧按「常用（含每腿杠杆）/ 风控 / 执行 / 调仓与提醒 / 仓位」标签页分组的表单，底部撤销 / 保存，有未保存修改时关闭先询问。
//! 生命周期：打开时从策略记录生成草稿（一键状态下取进入前的设置），读取两腿杠杆范围与交易所最低开仓金额；
//! 保存时发出一次完整的更新请求，成功后关闭。运行开关即时生效（与卡片、详情一致），不进入草稿。
//! 不负责新建价差与选择两腿（在「添加价差」里），也不改变后端的校验与执行合同。
import { Fragment, useEffect, useMemo, useState, type ReactNode } from "react";
import { createHedging, getLeverageLimits, getMinimumPairOrderAmount, updateHedging } from "../api/control-api";
import type { HedgingRecord, LeverageLimits, SpreadHistoryPeriod, SpreadHistorySource } from "../api/contracts";
import { ratioToRegressionPercent } from "../futuresRatio";
import { isAbort, message, supportsManualLeverageMarket } from "../hedgingModel";
import { canRemove, isManualClose, moneyText, rawRatioText, removeHint, type CardView } from "./cardModel";
import { forgetOneClick, isOneClickOpen, recordBeforeOneClick } from "./oneClick";
import {
  SPEEDS, TAB_FIELDS, changeRegression, completeLadder, convertSpreadUnit, createRequestFromDraft, draftDiff, draftFromRecord, percentOf, ratioAllowed, regressionFromMidBps, startLadder,
  switchBasis, syncLadder, updateRequestFromDraft, validateDraft, ladderUnitWarnings, legUnits,
  type LadderSide, type RuleContext, type RuleDraft, type SpreadUnit,
} from "./ruleDraft";
import { ChartTools, SpreadChart, type ChartRange } from "./SpreadChart";
import { t } from "../i18n";

type Tab = keyof typeof TAB_FIELDS;
const TABS = Object.keys(TAB_FIELDS) as Tab[];
type Errors = Partial<Record<keyof RuleDraft, string>>;

const UNIT_KEY = "arbitern.wb.spread-unit";

/** 规模上限的单腿 ⇄ 合计换算：后端只存单腿值，合计固定为单腿的 2 倍。乘除 2 在二进制下精确，空值或非数字原样返回。 */
const scaleAmount = (text: string, factor: 2 | 0.5) => {
  const n = Number(text);
  return text.trim() && Number.isFinite(n) ? String(n * factor) : text;
};

/** 新规则的默认回归比例：自选里保存的回归比例优先（加入自选时的比值），否则用当前比值。 */
const suggestedRegression = (view: CardView) => view.ratioBase || regressionFromMidBps(view.midBps);

export function StrategyWindow({ theme, record: live, isNew = false, basis: newBasis = "spread", history, view, period, range = null, onPeriod, onRange, onClose, onSaved, cardBusy = false, beginSave, onToggle, onCloseAll, onRemove }: {
  theme: "dark" | "light";
  /** 编辑时为策略记录；新建时为 blankRecord 生成的起点（两腿与默认参数）。 */
  record: HedgingRecord;
  /** 新建规则：标题为“设置规则”，保存为“创建规则”，创建后默认暂停。 */
  isNew?: boolean;
  basis?: "spread" | "ratio";
  /** 价差图的历史来源；新建时用只看行情的监控组合。 */
  history?: { source: SpreadHistorySource; id: string };
  view: CardView;
  period: SpreadHistoryPeriod;
  /** 与详情相同的回看范围。 */
  range?: ChartRange | null;
  /** 窗口里改聚合周期或回看范围，与详情共用同一设置。 */
  onPeriod: (p: SpreadHistoryPeriod) => void;
  onRange: (r: ChartRange | null) => void;
  onClose: () => void;
  onSaved: (text: string) => void | Promise<void>;
  cardBusy?: boolean;
  beginSave?: () => (() => void) | undefined;
  onToggle: () => void;
  onCloseAll: () => void;
  /** 从自选移除：由工作台确认后执行（编辑时删除策略，新建时删除只看行情的组合）。 */
  onRemove: () => void;
}) {
  const oneClick = isOneClickOpen(live);
  // 草稿只在打开时生成一次；后台刷新不覆盖正在编辑的内容。
  const [base] = useState(() => recordBeforeOneClick(live));
  const [unit, setUnit] = useState<SpreadUnit>(() => (localStorage.getItem(UNIT_KEY) === "bps" ? "bps" : "percent"));
  const [initial, setInitial] = useState(() => {
    const d = draftFromRecord(base, unit);
    return isNew && newBasis === "ratio" ? switchBasis(d, "ratio", unit, !supportsManualLeverageMarket(base.hedging.long.market), suggestedRegression(view)) : d;
  });
  /* 新建比值规则打开时还没有行情：回归比例先按 1，第一份行情到达后换成当前比值（用户改过 R 则不动）。 */
  const [autoR, setAutoR] = useState(() => isNew && newBasis === "ratio" && suggestedRegression(view) == null);
  /** 正在编辑“合计”时保留用户原文，避免输入中途被单腿 × 2 的格式化打断；失焦后回到由单腿推导的值。 */
  const [totalText, setTotalText] = useState<string | null>(null);
  // 单边梯度打开即补齐另一边，改动显示在“本次改动”里，由用户确认保存。
  const [draft, setDraft] = useState(() => completeLadder(initial));
  const [tab, setTab] = useState<Tab>("常用");
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [levLimits, setLevLimits] = useState<RuleContext["levLimits"]>({ A: null, B: null });
  const [exMin, setExMin] = useState<string | null>(null);

  const aContract = supportsManualLeverageMarket(live.hedging.long.market);
  const bContract = supportsManualLeverageMarket(live.hedging.short.market);
  const ctx: RuleContext = { aContract, bContract, hasPosition: view.hasPosition, levLimits };
  const errors: Errors = useMemo(() => validateDraft(draft, ctx, unit), [draft, unit, levLimits, aContract, bContract]);
  const diff = useMemo(() => draftDiff(initial, draft, unit), [initial, draft, unit]);
  const dirty = diff.length > 0 || oneClick || isNew;
  const nErr = Object.keys(errors).length;
  const ratio = draft.basis === "ratio", rawRatio = ratio && !draft.R.trim();
  const q = view.quote;

  useEffect(() => {
    const controller = new AbortController();
    for (const [key, leg, contract] of [["A", live.hedging.long, aContract], ["B", live.hedging.short, bContract]] as const) {
      if (!contract) continue;
      void getLeverageLimits(leg, controller.signal).then((limits: LeverageLimits) => setLevLimits((cur) => ({ ...cur, [key]: limits }))).catch(() => undefined);
    }
    void getMinimumPairOrderAmount(live.hedging.long, live.hedging.short, controller.signal).then(setExMin).catch((r: unknown) => { if (!isAbort(r)) setExMin(null); });
    return () => controller.abort();
  }, [live.hedging.id]);

  /* 回归比例：上一次有效的 R。改 R 时阈值的原始比值不变，只换算显示的偏离 %；
     输入到一半的无效值（如“0.”）先不换算，等变成有效值再从上一次有效的 R 换算。 */
  const validR = (v: string) => !v.trim() || Number(v) > 0;
  const [rBase, setRBase] = useState(draft.R);
  useEffect(() => { if (validR(draft.R)) setRBase(draft.R); }, [draft.R]);
  const set = <K extends keyof RuleDraft>(k: K, v: RuleDraft[K]) => {
    if (k === "R") setAutoR(false);
    if (k === "R" && validR(v as string)) { setDraft(syncLadder(changeRegression({ ...draft, R: v as string }, rBase))); setRBase(v as string); return; }
    setDraft((d) => syncLadder({ ...d, [k]: v }));
  };
  const setUnitTo = (next: SpreadUnit) => {
    setDraft((d) => convertSpreadUnit(d, unit, next));
    setInitial((d) => convertSpreadUnit(d, unit, next));
    setUnit(next);
    try { localStorage.setItem(UNIT_KEY, next); } catch { /* 浏览器存储不可用时只影响本次显示 */ }
  };
  const close = () => { if (dirty && !busy) setAsking(true); else onClose(); };
  const revert = () => { setDraft(completeLadder(initial)); setError(null); };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault(); e.stopImmediatePropagation();
      // 确认框打开时 Esc 等于“继续编辑”，不会直接丢弃修改。
      if (asking) setAsking(false); else close();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  });

  const closing = isManualClose(live);
  const mutationBlocked = busy || cardBusy || closing;
  const save = async () => {
    if (mutationBlocked || nErr || !dirty) return;
    const finish = beginSave?.();
    if (beginSave && !finish) return;
    setBusy(true); setError(null);
    try {
      if (isNew) await createHedging(createRequestFromDraft(live, draft, ctx, unit));
      else await updateHedging(live.hedging.id, updateRequestFromDraft(live, draft, ctx, unit));
      if (oneClick) forgetOneClick(live.hedging.id);
      await onSaved(isNew ? t("规则已创建，当前暂停") : t("策略已保存"));
      onClose();
    } catch (reason: unknown) {
      setError(message(reason, t("策略保存失败")));
    } finally { finish?.(); setBusy(false); }
  };

  /* ---------- 控件：与原型同一套类名（.sf / .field / .inp / .seg / .check） ---------- */
  const spreadUnit = ratio ? (rawRatio ? "A/B" : "%") : unit === "bps" ? "bp" : "%";
  const unitBtn = ratio ? <span className="u">{spreadUnit}</span>
    : <button type="button" className="u" title={t("切换 % / bp")} onClick={() => setUnitTo(unit === "bps" ? "percent" : "bps")}>{spreadUnit}</button>;
  const box = (f: keyof RuleDraft, input: ReactNode, tail?: ReactNode, pre?: string, ro = false) => (
    <div className={`inp ${errors[f] ? "err" : ""} ${ro ? "ro" : ""}`} title={errors[f]}>
      {pre ? <span className="pre">{pre}</span> : null}{input}{tail}
    </div>
  );
  const textInput = (f: keyof RuleDraft, ph = "", ro = false) => (
    <input id={`f-${f}`} inputMode="decimal" autoComplete="off" spellCheck={false} value={String(draft[f])} placeholder={ph} readOnly={ro}
      onChange={(e) => set(f, e.target.value as never)} onKeyDown={(e) => { if (e.key === "Enter") void save(); }} />
  );
  const field = (f: keyof RuleDraft, label: string, opts: { unit?: ReactNode; hint?: string; ph?: string; pre?: string; ro?: boolean } = {}) => (
    <div className="field">
      <label htmlFor={`f-${f}`}>{label}</label>
      {box(f, textInput(f, opts.ph, opts.ro), typeof opts.unit === "string" ? <span className="u">{opts.unit}</span> : opts.unit, opts.pre, opts.ro)}
      <div className="ferr">{errors[f] ?? ""}</div>
      {opts.hint ? <div className="fhint">{opts.hint}</div> : null}
    </div>
  );
  const strip = (f: keyof RuleDraft, label: string, unitNode: ReactNode, tip: string, cls = "") => (
    <div className={`sf ${cls}`} title={tip}>
      <label htmlFor={`f-${f}`}>{label}</label>
      {box(f, textInput(f), typeof unitNode === "string" ? <span className="u">{unitNode}</span> : unitNode)}
      <div className="ferr">{errors[f] ?? ""}</div>
    </div>
  );
  const seg = <K extends keyof RuleDraft>(k: K, items: Array<[RuleDraft[K], string, boolean?, string?]>, onPick?: (v: RuleDraft[K]) => void) => (
    <div className="seg">{items.map(([v, l, dis, tip]) => (
      <button key={String(v)} type="button" className={draft[k] === v ? "on" : ""} disabled={dis} title={tip}
        onClick={() => (onPick ? onPick(v) : set(k, v))}>{l}</button>))}</div>
  );
  const check = (k: keyof RuleDraft, label: string, dis = false, tip?: string) => (
    <label className="check" title={tip}><input type="checkbox" checked={Boolean(draft[k])} disabled={dis} onChange={(e) => set(k, e.target.checked as never)} /><span>{label}</span></label>
  );

  const basisLock = view.hasPosition, ratioOK = ratioAllowed(ctx);
  const basisTip = basisLock ? t("有持仓时不能切换开平依据") : !ratioOK ? t("卖出腿是现货，只能按差价") : ratio ? t("比较两腿价格比值相对回归比例的偏离") : t("比较两腿价格的百分比差");
  const pickBasis = (b: RuleDraft["basis"]) => {
    const suggested = suggestedRegression(view);
    setAutoR(isNew && b === "ratio" && suggested == null && !draft.R.trim());
    setDraft((d) => switchBasis(d, b, unit, !aContract, suggested));
  };
  useEffect(() => {
    const suggested = suggestedRegression(view);
    if (!autoR || draft.basis !== "ratio" || suggested == null) return;
    setAutoR(false);
    setDraft((d) => ({ ...d, R: suggested }));
  }, [autoR, view.midBps, draft.basis]);

  /* 仓位梯度：开仓档“价差 + 累计持仓上限”，清仓档“价差 + 减仓后保留额”；禁开 / 禁清是整张卡片的开关 */
  const unitWarnings = useMemo(() => ladderUnitWarnings(draft.ladder, legUnits(live), q), [draft.ladder, live, q]);
  const ladderRows = (side: LadderSide) => draft.ladder[side].map((row, i) => (
    <Fragment key={i}>
    <div className="lrow">
      <div className="inp"><input inputMode="decimal" value={row.th} placeholder={ratio && !rawRatio ? t("偏离") : t("价差")} aria-label={t("{0}第 {1} 档价差", [side === "open" ? t("开仓") : t("清仓"), i + 1])}
        onChange={(e) => setDraft((d) => syncLadder({ ...d, ladder: { ...d.ladder, [side]: d.ladder[side].map((r, j) => (j === i ? { ...r, th: e.target.value } : r)) } }))} /><span className="u">{spreadUnit}</span></div>
      <div className="inp"><input inputMode="decimal" value={row.amt} placeholder={side === "open" ? t("累计持仓") : t("保留额")} aria-label={t("{0}第 {1} 档金额", [side === "open" ? t("开仓") : t("清仓"), i + 1])}
        onChange={(e) => setDraft((d) => ({ ...d, ladder: { ...d.ladder, [side]: d.ladder[side].map((r, j) => (j === i ? { ...r, amt: e.target.value } : r)) } }))} /><span className="u">{q}</span></div>
      <button type="button" className="btn ghost icon sm" aria-label={t("删除这一档")}
        onClick={() => setDraft((d) => syncLadder({ ...d, ladder: { ...d.ladder, [side]: d.ladder[side].filter((_, j) => j !== i) } }))}>✕</button>
    </div>
    {unitWarnings[side][i] ? <div className="fhint warn" style={{ gridColumn: "auto" }}>⚠ {unitWarnings[side][i]}</div> : null}
    </Fragment>
  ));
  const ladderBlock = (side: LadderSide, title: string, hint: string) => (
    <div className="lblk">
      <div className="lhd"><span>{title}</span>
        <label className="check" style={{ margin: "0 auto 0 12px" }} title={side === "open" ? t("暂停建仓，平仓照常") : t("暂停按信号平仓；止损和风险强减仍然生效")}>
          <input type="checkbox" checked={side === "open" ? draft.disOpen : draft.disClose} onChange={(e) => set(side === "open" ? "disOpen" : "disClose", e.target.checked)} /><span>{side === "open" ? t("禁开") : t("禁清")}</span></label>
        <button type="button" className="btn ghost sm" onClick={() => setDraft((d) => ({ ...d, ladder: { ...d.ladder, [side]: [...d.ladder[side], { th: "", amt: "" }] } }))}>{t("＋ 添加一档")}</button></div>
      {draft.ladder[side].length ? ladderRows(side) : <div className="fhint" style={{ gridColumn: "auto" }}>{t("未设置")}</div>}
      <div className="fhint" style={{ gridColumn: "auto" }}>{hint}</div>
    </div>
  );

  const lev = (f: "levA" | "levB", marker: "A" | "B", contract: boolean) => (contract
    ? box(f, <input inputMode="numeric" autoComplete="off" value={draft[f]} placeholder={t("沿用交易所")} onChange={(e) => set(f, e.target.value)} />, <span className="u">x</span>, marker)
    : <div className="inp ro" title={t("现货不适用")}><span className="pre">{marker}</span><input value="—" readOnly tabIndex={-1} /></div>);
  const limText = (l: LeverageLimits | null, contract: boolean) => (!contract ? t("现货不适用") : l ? `${l.min}–${l.max}x` : t("读取中"));

  const maxTip = ratio ? t("单腿上限按较大一腿的名义价值计，合计为单腿的 2 倍；只限制建仓") : t("单腿限额：每条腿各自的名义价值上限，两腿合计为单腿的 2 倍；填合计时单腿取一半；只限制建仓");
  /* ---------- 左侧：按当前盘口的实时预览 ---------- */
  const R = draft.R.trim();
  const curOpen = ratio ? (rawRatio ? live.futures_ratio?.open_ratio ?? null : ratioToRegressionPercent(live.futures_ratio?.open_ratio, R)) : view.openBps == null ? null : unit === "bps" ? view.openBps : view.openBps / 100;
  const curClose = ratio ? (rawRatio ? live.futures_ratio?.close_ratio ?? null : ratioToRegressionPercent(live.futures_ratio?.close_ratio, R)) : view.closeBps == null ? null : unit === "bps" ? view.closeBps : view.closeBps / 100;
  // 比值与价差默认 2 位小数；原始比值小于 1 时保留 4 位有效数字（与卡片一致）。
  const fmtV = (v: number | null | undefined) => (v == null || !Number.isFinite(v) ? "—" : rawRatio ? rawRatioText(v) : `${v > 0 ? "+" : ""}${v.toFixed(unit === "bps" && !ratio ? 1 : 2)}${ratio ? "%" : unit === "bps" ? "bp" : "%"}`);
  const entryN = Number(draft.entry), exitN = Number(draft.exit);
  const dist = (now: number | null, line: number, openSide: boolean) => {
    if (now == null || !Number.isFinite(line) || !draft.entry.trim()) return "—";
    const hit = rawRatio ? (openSide ? now <= line : now >= line) : (openSide ? now >= line : now <= line);
    return hit ? <span className="acc">{t("已满足")}</span> : t("还差 {0}", [fmtV(Math.abs(line - now)).replace(/^[+-]/, "")]);
  };
  const legMax = Math.max(view.legs[0].notional ?? 0, view.legs[1].notional ?? 0);
  const maxN = Number(draft.max), ominN = Number(draft.omin), rem = maxN - legMax;
  const exMinN = exMin == null ? null : Number(exMin);
  const sameBasis = (draft.basis === "ratio") === (initial.basis === "ratio");

  const chartLines = useMemo(() => {
    if (oneClick && !dirty) return { entry: null, exit: null };
    // 差价为 %；比值为偏离 %（有回归比例）或原始比值，与图表的比值口径一致。
    const pc = (v: string) => percentOf(v, draft, unit);
    return {
      entry: pc(draft.entry), exit: pc(draft.exit), preview: diff.length > 0,
      steps: draft.trig === "ladder" ? { open: draft.ladder.open.slice(1).map((r) => pc(r.th)).filter((x): x is number => x != null), close: draft.ladder.close.slice(1).map((r) => pc(r.th)).filter((x): x is number => x != null) } : undefined,
    };
  }, [draft, unit, ratio, diff.length, oneClick, dirty]);
  const onDrag = (f: "entry" | "exit", pct: number) => {
    const v = ratio ? String(Number(pct.toPrecision(6))) : unit === "bps" ? String(+(pct * 100).toFixed(1)) : String(+pct.toFixed(3));
    setDraft((d) => {
      if (d.trig !== "ladder") return { ...d, [f]: v };
      const side = f === "entry" ? "open" : "close";
      if (!d.ladder[side].length) return d;
      return syncLadder({ ...d, ladder: { ...d.ladder, [side]: d.ladder[side].map((r, i) => (i === 0 ? { ...r, th: v } : r)) } });
    });
  };

  const tabBad = (t: Tab) => TAB_FIELDS[t].some((f) => errors[f]);
  const hidden = (t: Tab) => tab !== t;
  const lad = draft.trig === "ladder";
  const transferOK = aContract && bContract && !ratio;
  const status = closing ? "disabled" : live.hedging.status;
  const on = status !== "disabled";

  return (
    // .wbp 只包住这个窗口，原型样式不影响工作台其余部分；display: contents 不占工作台的网格行。
    <div className="wbp" data-theme={theme} style={{ display: "contents" }}>
    <div className="scrim" onMouseDown={(e) => { if (e.target === e.currentTarget) close(); }}>
      <div className="modal smodal" role="dialog" aria-modal="true" aria-label={t("策略设置")}>
        <div className="mhead">
          <h3>{isNew ? t("设置规则") : t("编辑策略")} · {view.name} <span style={{ fontWeight: 400 }}>{view.legs[0].short} ⇄ {view.legs[1].short}</span></h3>
          <button type="button" className="btn ghost icon" aria-label={t("关闭")} title={t("关闭（Esc）")} onClick={close}>✕</button>
        </div>
        <div className="sm-body">
          <div className="sm-left">
            <div className="sm-charthead"><ChartTools period={period} range={range} onPeriod={onPeriod} onRange={onRange} /></div>
            <div className="sm-chart" id="sm-chart">
              <SpreadChart source={history?.source ?? "hedging"} id={history?.id ?? live.hedging.id} period={period} range={range} legs={[live.hedging.long, live.hedging.short]} liveMid={view.midBps == null ? null : view.midBps / 100} ratio={ratio ? { base: Number(draft.R) > 0 ? Number(draft.R) : null } : undefined}
                lines={chartLines} onDrag={onDrag} />
            </div>
            <div className="sm-prev" id="sm-prev" aria-label={t("实时预览")}>
              <div className="ssh"><span>{t("按当前盘口预览")}</span></div>
              {sameBasis ? <div className="skv">
                <span className="k">{t("入场价差")}</span><span className="v">{fmtV(curOpen)}</span>
                <span className="k">{lad ? t("首档开仓") : t("入场线")}</span><span className="v">{draft.entry.trim() ? fmtV(entryN) : "—"}</span>
                <span className="k">{t("距入场")}</span><span className="v">{dist(curOpen, entryN, true)}</span>
                <span className="k">{t("出场价差")}</span><span className="v">{fmtV(curClose)}</span>
                <span className="k">{lad ? t("首档清仓") : t("出场线")}</span><span className="v">{draft.exit.trim() ? fmtV(exitN) : "—"}</span>
                <span className="k">{t("距出场")}</span><span className="v">{view.hasPosition ? dist(curClose, exitN, false) : t("空仓")}</span>
              </div> : <div className="pnote">{t("切换了开平依据，保存后按新依据重新计算价差与图表。")}</div>}
              <div className="ssh" style={{ marginTop: 16 }}><span>{t("仓位")}</span></div>
              <div className="skv">
                <span className="k">{t("较大一腿名义")}</span><span className="v">{moneyText(legMax, 0)} {q}</span>
                <span className="k">{t("规模上限")}</span><span className="v">{Number.isFinite(maxN) && draft.max.trim() ? t("单腿 {0} · 合计 {1} {2}", [moneyText(maxN, 0), moneyText(maxN * 2, 0), q]) : "—"}</span>
                <span className="k">{t("还能开")}</span><span className="v">{Number.isFinite(rem) && ominN > 0 ? (rem > 0 ? t("{0} {1} · 约 {2} 批", [moneyText(rem, 0), q, Math.floor(rem / ominN)]) : <span className="warn">{t("已到上限")}</span>) : "—"}</span>
                <span className="k">{t("交易所最低")}</span><span className={`v ${exMinN != null && ominN < exMinN ? "warn" : ""}`}>{exMinN == null ? "—" : `${moneyText(exMinN, 2)} ${q}`}</span>
              </div>
              <div className="ssh" style={{ marginTop: 16 }}><span>{t("本次改动")}</span><small>{diff.length}  {t("项")}</small></div>
              {diff.length ? <div className="pdiff">{diff.slice(0, 8).map(([l, a, b]) => <div key={l}><span>{l}</span><span className="num">{a} → <b>{b}</b></span></div>)}
                {diff.length > 8 ? <div><span>{t("其他")} {diff.length - 8}  {t("项")}</span></div> : null}</div> : <div className="pnote">{t("还没有修改")}</div>}
            </div>
          </div>
          <div className="sm-right">
            <nav className="sm-tabs" id="sm-nav" aria-label={t("设置分组")}>
              {TABS.map((k) => <button key={k} type="button" className={`${tab === k ? "on" : ""} ${tabBad(k) ? "bad" : ""}`} onClick={() => setTab(k)}>{t(k)}</button>)}
            </nav>
            <div className="sm-form" id="sm-form">
              <section className="smsec" hidden={hidden("常用")}><div id="sm-common">
                {oneClick ? <div className="smoc">{t("当前为一键开仓状态，保存后按下面的设置运行。")}</div> : null}
                <div className="rbar">
                  <div className="rb-lead">
                    {isNew ? <span className="pill info" style={{ margin: 0 }}>{t("新规则")}</span>
                      : <button type="button" className={`tgl ${on ? "on" : ""}`} role="switch" aria-checked={on} disabled={mutationBlocked} title={closing ? t("正在平掉全部仓位，完成后保持暂停") : on ? t("暂停后不再按信号建仓或平仓\n风险强减仍然生效") : t("启用后按规则自动交易")} onClick={onToggle}>
                      <i /><span>{on ? (status === "reduce-only" ? t("只减仓") : t("运行中")) : t("已暂停")}</span></button>}
                  </div>
                  <div className="sf" title={basisTip}><label>{t("开平依据")}</label>
                    {seg("basis", [["spread", t("差价"), basisLock && draft.basis !== "spread"], ["ratio", t("比值"), draft.basis !== "ratio" && (basisLock || !ratioOK)]], pickBasis)}</div>
                  {ratio ? strip("R", t("回归比例"), "", aContract ? t("比值回归的目标值，开平线按相对它的偏离填写；留空则按原始比值填写开平线") : t("比值回归的目标值，开平线按相对它的偏离填写")) : null}
                  <div className="sf" title={t("入场 / 出场线：价差越过一条线就开仓或平仓\n仓位梯度：按价差分档开仓、分档减仓，二者只能选一种")}><label>{t("触发方式")}</label>
                    {seg("trig", [["line", t("入场 / 出场线")], ["ladder", t("仓位梯度")]], (v) => setDraft((d) => (v === "ladder" ? startLadder(d) : { ...d, trig: "line" })))}</div>
                  {lad ? <div className="rsec sm-inline"><h4>{t("仓位梯度")}</h4>
                    {ladderBlock("open", t("开仓"), t("价差高于这一档时继续开仓，金额是累计持仓上限"))}
                    {ladderBlock("close", t("清仓"), t("价差低于这一档时减仓，金额是减仓后保留额，0 表示清仓"))}
                    <div className="ferr">{errors.ladder ?? ""}</div></div> : <>
                    {strip("entry", ratio ? t("入场偏离") : t("入场线"), unitBtn, t("{0}高于此值时建仓\n也可以在图上直接拖动入场线", [ratio ? t("偏离") : t("入场价差（A 卖一 / B 买一）")]), !ratio && Number(draft.entry) < 0 ? "neg" : "")}
                    {strip("exit", ratio ? t("出场偏离") : t("出场线"), unitBtn, t("{0}低于此值时平仓\n也可以在图上直接拖动出场线", [ratio ? t("偏离") : t("出场价差（A 买一 / B 卖一）")]))}
                    {check("disOpen", t("禁开（暂停建仓，平仓照常）"))}
                    {check("disClose", t("禁清（暂停按信号平仓；止损和风险强减仍然生效）"))}
                  </>}
                  {strip("max", t("单腿上限"), q, maxTip)}
                  <div className="sf" title={maxTip}><label htmlFor="f-max-total">{t("两腿合计")}</label>
                    {box("max", <input id="f-max-total" inputMode="decimal" autoComplete="off" spellCheck={false} value={totalText ?? scaleAmount(draft.max, 2)}
                      onFocus={() => setTotalText(scaleAmount(draft.max, 2))} onBlur={() => setTotalText(null)}
                      onChange={(e) => { setTotalText(e.target.value); set("max", scaleAmount(e.target.value, 0.5)); }}
                      onKeyDown={(e) => { if (e.key === "Enter") void save(); }} />, <span className="u">{q}</span>)}
                    <div className="ferr" /></div>
                  <div className="sf" title={t("每批按盘口深度与交易所最小额在此范围内定量")}><label>{t("单笔金额")}</label>
                    <div className="pair2">{box("omin", textInput("omin"))}<span className="sep">–</span>{box("omax", textInput("omax"))}</div>
                    <div className="ferr">{errors.omin ?? errors.omax ?? ""}</div></div>
                  <div className="sf" title={t("每腿独立设置；交易所允许 A {0} · B {1}；留空沿用交易所", [limText(levLimits.A, aContract), limText(levLimits.B, bContract)])}><label>{t("杠杆")}</label>
                    <div className="pair2">{lev("levA", "A", aContract)}<span />{lev("levB", "B", bContract)}</div>
                    <div className="ferr">{errors.levA ?? errors.levB ?? ""}</div></div>
                </div>
              </div></section>
              <div id="sm-adv"><div className="rdrawer"><div className="rbody">
                <div className="rsec" hidden={hidden("常用")}><h4>{t("基本")}</h4>
                  {check("reduceOnly", t("只减仓"), status === "disabled", status === "disabled" ? t("策略暂停时不适用") : t("不再开新仓，只按出场条件和风控平仓"))}
                  {check("single", t("单回合"), false, t("完成一次建仓和平仓后自动暂停"))}</div>
                <div className="rsec" hidden={hidden("常用")}><h4>{t("触发")}</h4>
                  {ratio ? field("vr", t("价值比例"), { pre: "A : B =", ro: !aContract, hint: aContract ? t("两腿持仓价值之比，0.1–10") : t("现货 ⇄ 合约 固定 1 : 1") }) : null}
                  {field("stop", t("止损"), { unit: unitBtn, ph: t("不设置"), hint: ratio ? t("可选；按开平依据的同一单位") : t("可选；-10% 到 10%") })}</div>
                <div className="rsec" hidden={hidden("风控")}><h4>{t("风控")}</h4>
                  {check("fullStop", t("达到规模上限后禁止开仓"))}
                  {field("mmrOpen", t("MMR 禁开"), { unit: "%" })}
                  {field("mmrReduce", t("MMR 强减"), { unit: "%" })}
                  {field("liqOpen", t("强平距 禁开"), { unit: "%" })}
                  {field("liqReduce", t("强平距 强减"), { unit: "%", hint: t("四项风险阈值，0 表示不启用") })}</div>
                <div className="rsec" hidden={hidden("执行")}><h4>{t("执行")}</h4>
                  <div className="field"><span className="lb">{t("执行速度")}</span>{seg("speed", SPEEDS.map(([k, l]) => [k, l] as [RuleDraft["speed"], string]))}</div>
                  {field("slip", t("滑点"), { unit: "tick", hint: t("IOC 限价相对盘口的偏移") })}
                  <div className="field"><span className="lb">{t("首腿偏好")}</span>{seg("ab", [["auto", t("自动")], ["a", t("先 A")], ["b", t("先 B")]])}<div className="fhint">{t("两腿不能同时下单时先下哪一腿")}</div></div>
                  {field("start", t("开始时间"), { ph: t("留空立即生效"), hint: t("本地时间，例如 2026-10-13 09:30") })}
                  <div className="field"><span className="lb">{t("移仓方向")}</span>{seg("transfer", [["none", t("不移仓")], ["a2b", "A → B", !transferOK, t("只有两腿都是合约的差价策略可以移仓")], ["b2a", "B → A", !transferOK, t("只有两腿都是合约的差价策略可以移仓")]])}</div>
                  {check("noRevClose", t("禁止反向平仓"), false, t("Hyperliquid 腿不做反向平仓"))}
                  <div className="field"><span className="lb">{t("交易所最低")}</span><span className="num">{exMinN == null ? "—" : `${moneyText(exMinN, 2)} ${q}`}</span><div className="fhint">{t("两腿交易所最低开仓金额中较大的一个，只读")}</div></div></div>
                <div className="rsec" hidden={hidden("调仓与提醒")}><h4>{t("定时调仓")}</h4>
                  {check("adjOn", t("到时间后改用下面的参数"))}
                  {draft.adjOn ? <>
                    {field("adjAt", t("调仓时间"), { ph: "2026-10-13 09:30" })}
                    {field("adjEntry", t("开仓线"), { unit: unitBtn, ph: t("不变") })}
                    {field("adjExit", t("出场线"), { unit: unitBtn, ph: t("不变") })}
                    {field("adjMin", t("最小金额"), { unit: q, ph: t("不变") })}
                    {field("adjMax", t("最大金额"), { unit: q, ph: t("不变") })}</> : null}</div>
                <div className="rsec" hidden={hidden("调仓与提醒")}><h4>{t("提醒")}</h4>
                  {field("alertPct", t("涨跌幅"), { unit: "%", ph: t("不提醒") })}
                  {check("alertUp", t("只提醒上涨"))}
                  {field("alertHi", t("价差高于"), { unit: unitBtn, ph: t("不提醒") })}
                  {field("alertLo", t("价差低于"), { unit: unitBtn, ph: t("不提醒") })}</div>
                <div className="rsec" hidden={hidden("仓位")}><h4>{t("仓位")}</h4><div className="dz">
                  <span title={view.hasPosition ? t("两腿按已确认仓位分别只减仓") : t("没有已确认的持仓")}><button type="button" className="btn danger sm" disabled={!view.hasPosition} onClick={onCloseAll}>{t("平掉全部仓位")}</button></span>
                  <span title={view.hasPosition ? removeHint(view) : t("删除这条策略；历史回合与成交保留")}><button type="button" className="btn ghost sm" disabled={!canRemove(view) || busy}
                    onClick={() => void onRemove()}>{t("从自选移除")}</button></span></div></div>
              </div></div></div>
            </div>
          </div>
        </div>
        <div className="mfoot" id="sm-foot">
          <div className="rb-act">
            <span className={`rstate ${error || nErr ? "bad" : dirty ? "dirty" : ""}`}>{error ?? (nErr ? t("{0} 项需要修正", [nErr]) : isNew ? t("新规则，创建后默认暂停") : dirty ? t("有未保存的修改") : t("已保存"))}</span>
            {isNew ? <button type="button" className="btn ghost sm" disabled={busy} onClick={onClose}>{t("取消")}</button>
              : <button type="button" className="btn ghost sm" disabled={!diff.length || busy} onClick={revert}>{t("撤销")}</button>}
            <button type="button" className="btn primary sm" disabled={!dirty || nErr > 0 || mutationBlocked} onClick={() => void save()}>{busy ? t("正在保存…") : isNew ? t("创建规则") : t("保存")}</button>
          </div>
        </div>
      </div>
    </div>
    {/* 关闭时有未保存的修改：居中弹窗二次确认，列出将丢弃的改动；默认焦点在“继续编辑”。 */}
    {asking ? (
      <div className="scrim" style={{ zIndex: 60, paddingTop: "22vh" }} onMouseDown={(e) => { if (e.target === e.currentTarget) setAsking(false); }}>
        <div className="modal sm" role="alertdialog" aria-modal="true" aria-labelledby="sm-ask-title">
          <div className="mhead"><h3 id="sm-ask-title">{isNew ? t("放弃这条新规则？") : t("放弃未保存的修改？")}</h3></div>
          <div className="mbody">
            <p>{isNew ? t("规则还没有创建，关闭后这次填写的设置会丢失。") : t("有 {0} 项修改还没有保存，关闭后这些修改会丢失。", [diff.length])}</p>
            {!isNew && diff.length ? <div className="pdiff">{diff.slice(0, 6).map(([l, a, b]) => <div key={l}><span>{l}</span><span className="num">{a} → <b>{b}</b></span></div>)}
              {diff.length > 6 ? <div><span>{t("其他")} {diff.length - 6}  {t("项")}</span></div> : null}</div> : null}
          </div>
          <div className="mfoot">
            <button type="button" className="btn" autoFocus onClick={() => setAsking(false)}>{t("继续编辑")}</button>
            <button type="button" className="btn danger" onClick={() => { setAsking(false); revert(); onClose(); }}>{t("放弃修改并关闭")}</button>
          </div>
        </div>
      </div>
    ) : null}
    </div>
  );
}

