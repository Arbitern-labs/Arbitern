//! 策略设置窗口（方案 I）的草稿模型：把一条策略记录换成表单草稿，按原型规则校验，再换回控制 API 的更新请求。
//! 输入是当前 HedgingRecord 与两腿上下文（是否合约、是否有持仓、交易所杠杆范围），输出是草稿、字段错误与 UpdateHedgingRequest；保存沿用当前人工全平或暂停状态，旧草稿不能中断清仓或重新启用卡片。
//! 草稿里的数值保持用户输入的十进制字符串，提交时才换算单位（差价 % / bp → bps，比值偏离 % → 原始比值），不经过浮点。
//! 另按两腿最小数量单位给出阶梯档位不可执行的设置提示（只提示，不阻止保存）。
//! 不负责渲染、请求发送或运行开关（运行开关在窗口里即时生效，与卡片、详情一致）。
import type { CardOptions, CreateHedgingRequest, EpisodeLeg, HedgingLeg, HedgingRecord, HedgingStatus, LeverageLimits, PositionLadder, TradingMode, UpdateHedgingRequest } from "../api/contracts";
import { DEFAULT_CARD_OPTIONS } from "../ArbiternPanels";
import {
  FUTURES_RATIO_POSITION_STRATEGY_ID,
  SPOT_RATIO_POSITION_STRATEGY_ID,
  SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
  isFuturesRatioPosition,
  tradingMode,
} from "../hedgingModel";
import { ratioInputRaw, ratioInputText } from "../futuresRatio";
import { addDecimal, shiftDecimal, spreadValueToBps } from "../spreadUnits";
import { isManualClose } from "./cardModel";
import { t } from "../i18n";

export type Basis = "spread" | "ratio";
export type Trig = "line" | "ladder";
export type SpreadUnit = "percent" | "bps";
export type LadderSide = "open" | "close";
export interface LadderRow { th: string; amt: string }

export interface RuleDraft {
  reduceOnly: boolean;
  /** 单回合：一次建仓并全部平仓后自动停用。 */
  single: boolean;
  basis: Basis;
  /** 比值的回归比例（后端 regression_ratio，原型的“基准值 R”与“回归比例”是同一个值）；期汇可留空，按原始比值填写阈值。 */
  R: string;
  trig: Trig;
  /** 差价：当前单位（% 或 bp）；比值：相对 R 的偏离 %（R 留空时为原始比值）。 */
  entry: string;
  exit: string;
  ladder: Record<LadderSide, LadderRow[]>;
  disOpen: boolean;
  disClose: boolean;
  max: string;
  omin: string;
  omax: string;
  stop: string;
  vr: string;
  levA: string;
  levB: string;
  fullStop: boolean;
  mmrOpen: string;
  mmrReduce: string;
  liqOpen: string;
  liqReduce: string;
  speed: TradingMode;
  slip: string;
  ab: "auto" | "a" | "b";
  start: string;
  /** 已保存的开始时间（毫秒）；文本未改动时原样提交，避免按分钟取整改掉秒。 */
  startMs: number;
  transfer: "none" | "a2b" | "b2a";
  noRevClose: boolean;
  adjOn: boolean;
  adjAt: string;
  adjAtMs: number;
  adjEntry: string;
  adjExit: string;
  adjMin: string;
  adjMax: string;
  adjDone: boolean;
  alertPct: string;
  alertUp: boolean;
  alertHi: string;
  alertLo: string;
}

/** 两腿与持仓的上下文：决定比值是否可选、杠杆是否适用、移仓是否可用。 */
export interface RuleContext {
  aContract: boolean;
  bContract: boolean;
  hasPosition: boolean;
  /** 交易所杠杆范围；未读到时为 null，读到前不放行保存。 */
  levLimits: { A: LeverageLimits | null; B: LeverageLimits | null };
}

export const SPEEDS: Array<[TradingMode, string]> = [["standard", t("标准")], ["boost", t("快速")], ["slow", t("稳健")]];

/** 差价的开清间距按十进制 bps 比较，允许恰好相差 0.2%。 */
export function spreadGapTooSmall(entryBps: string, exitBps: string): boolean {
  const exit = shiftDecimal(exitBps, 0);
  const minimumEntry = addDecimal(exit, "20");
  const entry = shiftDecimal(entryBps, 0);
  const negativeEntry = entry.startsWith("-") ? entry.slice(1) : `-${entry}`;
  const remaining = addDecimal(minimumEntry, negativeEntry);
  return remaining !== "" && remaining !== "0" && !remaining.startsWith("-");
}

/** 差价类字段：随 % / bp 单位换算；比值下按 R 换算成偏离 %。 */
export const SPREAD_FIELDS = ["entry", "exit", "stop", "adjEntry", "adjExit", "alertHi", "alertLo"] as const;

export const FIELD_LABELS: Partial<Record<keyof RuleDraft, string>> = {
  reduceOnly: t("只减仓"), single: t("单回合"), basis: t("开平依据"), R: t("回归比例"), trig: t("触发方式"), entry: t("入场线"), exit: t("出场线"), ladder: t("仓位梯度"),
  disOpen: t("禁开"), disClose: t("禁清"), max: t("规模上限"), omin: t("单笔下限"), omax: t("单笔上限"), stop: t("止损"), vr: t("价值比例"),
  levA: t("A 杠杆"), levB: t("B 杠杆"), fullStop: t("满限额禁开"), mmrOpen: t("MMR 禁开"), mmrReduce: t("MMR 强减"), liqOpen: t("强平距禁开"),
  liqReduce: t("强平距强减"), speed: t("执行速度"), slip: t("滑点"), ab: t("首腿偏好"), start: t("开始时间"), transfer: t("移仓方向"),
  noRevClose: t("禁止反向平仓"), adjOn: t("定时调仓"), adjAt: t("调仓时间"), adjEntry: t("调仓开仓线"), adjExit: t("调仓出场线"),
  adjMin: t("调仓最小金额"), adjMax: t("调仓最大金额"), alertPct: t("涨跌幅提醒"), alertUp: t("只提醒上涨"), alertHi: t("价差高于提醒"), alertLo: t("价差低于提醒"),
};

/** 每个标签页包含的字段，用于在有错误的标签上标红点。 */
export const TAB_FIELDS: Record<string, Array<keyof RuleDraft>> = {
  常用: ["basis", "R", "trig", "entry", "exit", "ladder", "max", "omin", "omax", "reduceOnly", "single", "vr", "stop", "levA", "levB"],
  风控: ["fullStop", "mmrOpen", "mmrReduce", "liqOpen", "liqReduce"],
  执行: ["speed", "slip", "ab", "start", "transfer", "noRevClose"],
  调仓与提醒: ["adjOn", "adjAt", "adjEntry", "adjExit", "adjMin", "adjMax", "alertPct", "alertUp", "alertHi", "alertLo"],
  仓位: [],
};

const text = (v: unknown) => (v == null ? "" : String(v));
const pad = (n: number) => String(n).padStart(2, "0");
/** 本地时间，格式 2026-10-13 09:30；0 或缺失为空。 */
export function localTimeText(ms: number | null | undefined): string {
  if (!ms) return "";
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}
const TIME_PATTERN = /^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2})$/;
function localTimeMs(value: string): number | null {
  const m = TIME_PATTERN.exec(value.trim());
  if (!m) return null;
  const ms = new Date(+m[1], +m[2] - 1, +m[3], +m[4], +m[5]).getTime();
  return Number.isFinite(ms) ? ms : null;
}

/** 差价字段在 % 与 bp 之间换算；无法解析的输入原样保留，交给校验提示。 */
export function convertSpreadUnit(d: RuleDraft, from: SpreadUnit, to: SpreadUnit): RuleDraft {
  if (from === to || d.basis !== "spread") return d;
  const places = to === "bps" ? 2 : -2;
  const conv = (v: string) => (v.trim() ? shiftDecimal(v, places) : v);
  const next = { ...d, ladder: { open: d.ladder.open.map((r) => ({ ...r, th: conv(r.th) })), close: d.ladder.close.map((r) => ({ ...r, th: conv(r.th) })) } };
  for (const f of SPREAD_FIELDS) next[f] = conv(d[f]);
  return next;
}

/** 草稿里的差价字段换成 bps 字符串。 */
const toBps = (v: string, unit: SpreadUnit) => spreadValueToBps(v.trim(), unit);
/** bps 字符串换成草稿显示（当前单位）。 */
const fromBps = (bps: string, unit: SpreadUnit) => (bps === "" ? "" : unit === "bps" ? bps : shiftDecimal(bps, -2));
/** 比值字段：原始比值 → 草稿显示（有 R 时为偏离 %）。 */
const fromRatio = (raw: string, R: string) => (raw === "" ? "" : ratioInputText(raw, R));
/** 比值字段：草稿显示 → 原始比值；无法换算时为 null。 */
const toRatio = (value: string, R: string) => ratioInputRaw(value.trim(), R.trim());

/** 改回归比例：阈值的原始比值保持不变，只把显示的偏离 % 换算到新的 R（R 留空时显示原始比值）。
 *  fromR 是上一次有效的 R；无法换算的输入原样保留，交给校验提示。 */
export function changeRegression(d: RuleDraft, fromR: string): RuleDraft {
  if (d.basis !== "ratio" || fromR.trim() === d.R.trim()) return d;
  const conv = (v: string) => {
    if (!v.trim()) return v;
    const raw = toRatio(v, fromR);
    return raw == null ? v : fromRatio(String(raw), d.R.trim());
  };
  const next = { ...d, ladder: { open: d.ladder.open.map((r) => ({ ...r, th: conv(r.th) })), close: d.ladder.close.map((r) => ({ ...r, th: conv(r.th) })) } };
  for (const f of SPREAD_FIELDS) next[f] = conv(d[f]);
  return next;
}

export function ratioAllowed(ctx: Pick<RuleContext, "bContract">): boolean {
  return ctx.bContract;
}

export function draftFromRecord(record: HedgingRecord, unit: SpreadUnit): RuleDraft {
  const ratio = isFuturesRatioPosition(record);
  const spot = record.hedging.strategy === SPOT_RATIO_POSITION_STRATEGY_ID;
  const ex = record.execution, opts = ex.card_options;
  const p = record.hedging.params.map(text);
  const R = ratio ? (p[4] || (spot ? "1" : "")) : "";
  const sv = (bps: unknown) => fromBps(text(bps), unit);
  const thr = (v: unknown) => (ratio ? fromRatio(text(v), R) : sv(v));
  const lad = record.hedging.positionLadder;
  const rows = (side: LadderSide) => (lad?.[side] ?? []).map((s) => ({ th: thr(s.threshold), amt: text(s.target_notional) }));
  const transfer = opts?.transfer === "short-a-to-b" ? "a2b" : opts?.transfer === "long-b-to-a" ? "b2a" : "none";
  // 梯度卡片的入场 / 出场线以首档为准；保存的基础出场线可能为满足后端方向而微调过。
  return syncLadder({
    reduceOnly: record.hedging.status === "reduce-only",
    single: ex.stop_after_round ?? false,
    basis: ratio ? "ratio" : "spread",
    R,
    trig: lad && (lad.open.length || lad.close.length) ? "ladder" : "line",
    entry: thr(p[1]),
    exit: thr(p[2]),
    ladder: { open: rows("open"), close: rows("close") },
    disOpen: ex.disable_open ?? false,
    disClose: ex.disable_close ?? false,
    max: text(ex.max_position_notional),
    omin: text(ex.min_order_notional),
    omax: text(ex.max_order_notional),
    stop: ex.stop_loss == null ? "" : thr(ex.stop_loss),
    vr: ratio ? (spot ? "1" : p[3] || "1") : "1",
    levA: text(ex.long_leverage),
    levB: text(ex.short_leverage),
    fullStop: ex.full_to_disable_open ?? false,
    mmrOpen: text(ex.mmr_forbid_open ?? "0"),
    mmrReduce: text(ex.mmr_force_reduce ?? "0"),
    liqOpen: text(ex.liq_forbid_open ?? "0"),
    liqReduce: text(ex.liq_force_reduce ?? "0"),
    speed: tradingMode(ex.mode),
    slip: text(ex.slippage_ticks ?? 5),
    ab: ex.ab_first === "long" ? "a" : ex.ab_first === "short" ? "b" : "auto",
    start: localTimeText(opts?.start_time_ms),
    startMs: opts?.start_time_ms ?? 0,
    transfer,
    noRevClose: opts?.disable_hl_reverse_close ?? false,
    adjOn: Boolean(opts?.adjustment),
    adjAt: localTimeText(opts?.adjustment?.at_ms),
    adjAtMs: opts?.adjustment?.at_ms ?? 0,
    adjEntry: opts?.adjustment ? thr(opts.adjustment.entry) : "",
    adjExit: opts?.adjustment ? thr(opts.adjustment.exit) : "",
    adjMin: text(opts?.adjustment?.min_order_notional),
    adjMax: text(opts?.adjustment?.max_order_notional),
    adjDone: opts?.adjustment?.done ?? false,
    alertPct: text(opts?.price_alert),
    alertUp: opts?.price_alert_only_rise ?? false,
    alertHi: opts?.greater_price_alert == null ? "" : thr(opts.greater_price_alert),
    alertLo: opts?.less_price_alert == null ? "" : thr(opts.less_price_alert),
  });
}

/** 当前中位价差（bps，2(B−A)/(A+B)）换成 A/B 比值，保留 4 位有效数字，作为回归比例的起点；没有行情时为 null。 */
/** 中间价毛价差（bps）换算成两腿比值；只看行情的卡片与新规则的回归比例共用这一口径。 */
export function ratioFromMidBps(midBps: number | null | undefined): number | null {
  if (midBps == null || !Number.isFinite(midBps)) return null;
  const m = midBps / 10_000, r = (2 - m) / (2 + m);
  return Number.isFinite(r) && r > 0 ? r : null;
}

export function regressionFromMidBps(midBps: number | null | undefined): string | null {
  return regressionFromRatio(ratioFromMidBps(midBps));
}

/** 把一个 A/B 比值写成回归比例的十进制文本（4 位有效数字）；比值无效时为 null。 */
export function regressionFromRatio(r: number | null | undefined): string | null {
  if (r == null || !Number.isFinite(r) || r <= 0) return null;
  const rounded = Number(r.toPrecision(4));
  const fixed = rounded.toFixed(Math.min(20, Math.max(0, 3 - Math.floor(Math.log10(rounded)))));
  return fixed.includes(".") ? fixed.replace(/\.?0+$/, "") : fixed;
}

/** 切换开平依据时换一组起点值（原型：差价 0.3 / 0.05，比值偏离 0.8 / 0.1，价值比例 1）。
 *  回归比例为空时用当前比值 suggestedR 起步，使偏离从 0% 附近开始；没有行情时退回 1。 */
export function switchBasis(d: RuleDraft, basis: Basis, unit: SpreadUnit, spotRatio: boolean, suggestedR: string | null = null): RuleDraft {
  if (d.basis === basis) return d;
  const spreadStart = (pct: string) => (unit === "bps" ? shiftDecimal(pct, 2) : pct);
  return basis === "ratio"
    ? { ...d, basis, R: d.R || suggestedR || "1", entry: "0.8", exit: "0.1", vr: spotRatio ? "1" : d.vr || "1", stop: "", adjEntry: "", adjExit: "", alertHi: "", alertLo: "", ladder: { open: [], close: [] }, trig: "line" }
    : { ...d, basis, R: "", entry: spreadStart("0.3"), exit: spreadStart("0.05"), stop: "", adjEntry: "", adjExit: "", alertHi: "", alertLo: "", ladder: { open: [], close: [] }, trig: "line" };
}

/** 梯度模式下以首个开仓档 / 清仓档作为入场 / 出场线。 */
export function syncLadder(d: RuleDraft): RuleDraft {
  if (d.trig !== "ladder") return d;
  return { ...d, entry: d.ladder.open[0]?.th ?? d.entry, exit: d.ladder.close[0]?.th ?? d.exit };
}

/** 已保存的单边梯度（另一边只有入场 / 出场线）按原型补齐：空着的一边换成等价的一档——
 *  开仓档为入场线与规模上限，清仓档为出场线与保留额 0，触发效果不变。 */
export function completeLadder(d: RuleDraft): RuleDraft {
  if (d.trig !== "ladder" || (d.ladder.open.length && d.ladder.close.length)) return d;
  return {
    ...d,
    ladder: {
      open: d.ladder.open.length ? d.ladder.open : [{ th: d.entry, amt: d.max }],
      close: d.ladder.close.length ? d.ladder.close : [{ th: d.exit, amt: "0" }],
    },
  };
}

/** 切到仓位梯度且还没有档位时，按原型给出首档：开仓档为入场线与规模上限的一半，清仓档为出场线与 0。 */
export function startLadder(d: RuleDraft): RuleDraft {
  if (d.ladder.open.length || d.ladder.close.length) return syncLadder({ ...d, trig: "ladder" });
  const half = Number(d.max) > 0 ? String(Math.round(Number(d.max) / 2)) : "";
  return syncLadder({ ...d, trig: "ladder", ladder: { open: [{ th: d.entry, amt: half }], close: [{ th: d.exit, amt: "0" }] } });
}

const num = (v: string) => (v.trim() === "" ? NaN : Number(v.trim().replace("−", "-")));
const fin = (v: string) => Number.isFinite(num(v));

/** 草稿的单位换算后数值（%），用于间距比较与图上画线；比值返回偏离 %。 */
export function percentOf(v: string, d: RuleDraft, unit: SpreadUnit): number | null {
  const n = num(v);
  if (!Number.isFinite(n)) return null;
  return d.basis === "spread" && unit === "bps" ? n / 100 : n;
}

export function validateDraft(d: RuleDraft, ctx: RuleContext, unit: SpreadUnit): Partial<Record<keyof RuleDraft, string>> {
  const e: Partial<Record<keyof RuleDraft, string>> = {};
  const ratio = d.basis === "ratio", rawRatio = ratio && !d.R.trim();
  const pc = (v: string) => percentOf(v, d, unit);
  const rangeErr = (v: string) => {
    if (!fin(v)) return t("请输入数字");
    if (ratio) return rawRatio ? (num(v) > 0 ? null : t("比值必须大于 0")) : toRatio(v, d.R) == null ? t("范围 -200% 到 200%") : null;
    return Math.abs(pc(v)!) > 10 ? t("范围 -10% 到 10%") : null;
  };
  if (ratio) {
    if (d.R.trim() && !(num(d.R) > 0)) e.R = t("回归比例必须大于 0");
    if (!ctx.aContract) { if (d.vr.trim() !== "1") e.vr = t("现货 ⇄ 合约 固定 1 : 1"); }
    else if (!fin(d.vr) || num(d.vr) < 0.1 || num(d.vr) > 10) e.vr = t("范围 0.1 到 10");
  }
  if (d.trig === "line") {
    for (const f of ["entry", "exit"] as const) { const m = rangeErr(d[f]); if (m) e[f] = m; }
    if (!e.entry && !e.exit) {
      // 原始比值：比值低于入场线开仓、高于出场线清仓，所以入场线必须低于出场线；其余情况入场线高于出场线。
      if (rawRatio ? num(d.entry) >= num(d.exit) : num(d.exit) >= num(d.entry)) e.exit = rawRatio ? t("出场比值必须高于入场比值") : ratio ? t("出场偏离必须低于入场偏离") : t("出场线必须低于入场线");
      else if (!ratio && spreadGapTooSmall(toBps(d.entry.replace("−", "-"), unit), toBps(d.exit.replace("−", "-"), unit))) e.exit = t("与入场线至少相差 0.2%");
    }
  }
  if (d.stop.trim()) { const m = rangeErr(d.stop); if (m) e.stop = m === t("请输入数字") ? t("请输入数字，或留空不设置") : m; }
  if (!fin(d.max) || num(d.max) <= 0) e.max = t("必须大于 0");
  if (!fin(d.omin) || num(d.omin) <= 0) e.omin = t("下限必须大于 0");
  if (!fin(d.omax) || num(d.omax) <= 0) e.omax = t("上限必须大于 0");
  else if (!e.omin && num(d.omax) < num(d.omin)) e.omax = t("上限不能小于下限");
  else if (fin(d.max) && num(d.omax) > num(d.max)) e.omax = t("不能超过规模上限");
  for (const [f, contract, limits] of [["levA", ctx.aContract, ctx.levLimits.A], ["levB", ctx.bContract, ctx.levLimits.B]] as const) {
    if (!contract || !d[f].trim()) continue;
    const v = num(d[f]);
    if (!Number.isInteger(v) || v < 1) e[f] = t("整数，至少 1");
    else if (limits && (v < Number(limits.min) || v > Number(limits.max))) e[f] = t("交易所允许 {0}–{1}", [limits.min, limits.max]);
  }
  if (!Number.isInteger(num(d.slip)) || num(d.slip) < 0 || num(d.slip) > 100) e.slip = t("整数 0–100");
  for (const f of ["mmrOpen", "mmrReduce", "liqOpen", "liqReduce"] as const) if (!fin(d[f]) || num(d[f]) < 0 || num(d[f]) > 100) e[f] = t("范围 0–100，0 表示不启用");
  if (d.start.trim() && localTimeMs(d.start) == null) e.start = t("格式 2026-10-13 09:30，留空立即生效");
  if (d.adjOn) {
    if (localTimeMs(d.adjAt) == null) e.adjAt = t("格式 2026-10-13 09:30");
    if (d.adjEntry.trim()) { const m = rangeErr(d.adjEntry); if (m) e.adjEntry = m; }
    if (d.adjExit.trim()) { const m = rangeErr(d.adjExit); if (m) e.adjExit = m; }
    if (!e.adjEntry && !e.adjExit && d.adjEntry.trim() && d.adjExit.trim() && (rawRatio ? num(d.adjEntry) >= num(d.adjExit) : num(d.adjExit) >= num(d.adjEntry))) e.adjExit = t("必须低于调仓开仓线");
    if (d.adjMin.trim() && !(num(d.adjMin) > 0)) e.adjMin = t("必须大于 0");
    if (d.adjMax.trim() && (!(num(d.adjMax) > 0) || (fin(d.adjMin) && num(d.adjMax) < num(d.adjMin)))) e.adjMax = t("不能小于最小金额");
  }
  if (d.alertPct.trim() && !(num(d.alertPct) > 0)) e.alertPct = t("必须大于 0，或留空");
  for (const f of ["alertHi", "alertLo"] as const) if (d[f].trim()) { const m = rangeErr(d[f]); if (m) e[f] = m === t("请输入数字") ? t("请输入数字，或留空") : m; }
  if (d.trig === "ladder") {
    const { open: lo, close: lc } = d.ladder;
    // 原始比值下比值越低越开仓：开仓档逐档递减、清仓档逐档递增；其余与原型一致。
    const up = (xs: LadderRow[], k: keyof LadderRow, dir: 1 | -1) => xs.every((x, i) => i === 0 || dir * (num(x[k]) - num(xs[i - 1][k])) > 0);
    const thDir = rawRatio ? -1 : 1;
    if (!lo.length || !lc.length) e.ladder = t("梯度模式至少需要一档开仓和一档清仓");
    else if ([...lo, ...lc].some((x) => !fin(x.th) || !fin(x.amt) || num(x.amt) < 0)) e.ladder = t("梯度每档都要填价差与金额，金额不小于 0");
    else if ([...lo, ...lc].some((x) => rangeErr(x.th))) e.ladder = rangeErr([...lo, ...lc].find((x) => rangeErr(x.th))!.th)!;
    else if (!up(lo, "th", thDir) || !up(lo, "amt", 1)) e.ladder = t("开仓档的价差与累计持仓都要逐档递增");
    else if (!up(lc, "th", -thDir as 1 | -1) || !up(lc, "amt", -1)) e.ladder = t("清仓档的价差与保留额都要逐档递减");
    else if (fin(d.max) && lo.some((x) => num(x.amt) > num(d.max))) e.ladder = t("开仓档的累计持仓不能超过规模上限");
    // 只校验每侧自身顺序，不比较首个开仓档与首个清仓档；清仓档还受保留额约束，重合不会来回开平。
  }
  return e;
}

/** 草稿 → 控制 API 更新请求。开平依据决定策略类型：差价为价差阈值，比值按 A 腿是否合约分为期汇 / 现货比值。 */
export function updateRequestFromDraft(record: HedgingRecord, raw: RuleDraft, ctx: RuleContext, unit: SpreadUnit): UpdateHedgingRequest {
  const d = syncLadder(raw);
  const ratio = d.basis === "ratio";
  const R = d.R.trim();
  const thr = (v: string): string => (ratio ? String(toRatio(v, R) ?? "") : toBps(v, unit));
  const optThr = (v: string): string | null => (v.trim() ? thr(v) : null);
  const strategy = !ratio ? SPREAD_THRESHOLD_POSITION_STRATEGY_ID : ctx.aContract ? FUTURES_RATIO_POSITION_STRATEGY_ID : SPOT_RATIO_POSITION_STRATEGY_ID;
  const ladder: PositionLadder | null = d.trig === "ladder"
    ? { open: d.ladder.open.map((r) => ({ threshold: thr(r.th), target_notional: r.amt.trim() })), close: d.ladder.close.map((r) => ({ threshold: thr(r.th), target_notional: r.amt.trim() })) }
    : null;
  const entry = thr(d.entry), max = d.max.trim();
  // 两侧都有梯度时运行时只用档位阈值；首档可以重合或交叉，基础出场线只需满足后端方向（比值出场 > 入场，差价出场 < 入场）。
  const ordered = (x: string) => (ratio ? Number(x) > Number(entry) : Number(x) < Number(entry));
  const nudge = () => String(ratio ? Number((Number(entry) * 1.000001).toPrecision(12)) : Number(entry) - 1);
  const exit = ladder && ladder.open.length && ladder.close.length && !ordered(thr(d.exit)) ? nudge() : thr(d.exit);
  const vr = ctx.aContract ? d.vr.trim() : "1";
  const prev = record.execution.card_options;
  const keepMs = (textValue: string, ms: number) => (textValue === localTimeText(ms) ? ms : localTimeMs(textValue) ?? 0);
  const cardOptions: CardOptions = {
    start_time_ms: keepMs(d.start, d.startMs),
    adjustment: d.adjOn ? {
      at_ms: keepMs(d.adjAt, d.adjAtMs),
      done: d.adjDone,
      entry: optThr(d.adjEntry),
      exit: optThr(d.adjExit),
      min_order_notional: d.adjMin.trim() || null,
      max_order_notional: d.adjMax.trim() || null,
    } : null,
    transfer: ctx.aContract && ctx.bContract && !ratio ? (d.transfer === "a2b" ? "short-a-to-b" : d.transfer === "b2a" ? "long-b-to-a" : null) : null,
    disable_hl_reverse_close: d.noRevClose,
    price_alert: d.alertPct.trim() || null,
    price_alert_only_rise: d.alertUp,
    greater_price_alert: optThr(d.alertHi),
    less_price_alert: optThr(d.alertLo),
    rate_multiply: prev?.rate_multiply ?? "1",
  };
  // 草稿可能早于清仓命令；保存参数不能退出当前人工全平，也不能启用已暂停的卡片。
  const status: HedgingStatus = record.hedging.status === "disabled" || isManualClose(record) ? record.hedging.status : d.reduceOnly ? "reduce-only" : "running";
  const ab: EpisodeLeg | null = d.ab === "a" ? "long" : d.ab === "b" ? "short" : null;
  return {
    name: record.name,
    scale: ratio ? record.hedging.scale : "1",
    quantity: record.hedging.quantity,
    status,
    strategy,
    params: ratio ? [max, entry, exit, vr, R || null] : [max, entry, exit],
    position_ladder: ladder,
    max_position_notional: max,
    min_order_notional: d.omin.trim(),
    max_order_notional: d.omax.trim(),
    execution_mode: d.speed,
    slippage_ticks: Number(d.slip),
    disable_open: d.disOpen,
    disable_close: d.disClose,
    stop_loss: optThr(d.stop),
    full_to_disable_open: d.fullStop,
    stop_after_round: d.single,
    ab_first: ab,
    card_options: cardOptions,
    mmr_forbid_open: d.mmrOpen.trim() || "0",
    mmr_force_reduce: d.mmrReduce.trim() || "0",
    liq_forbid_open: d.liqOpen.trim() || "0",
    liq_force_reduce: d.liqReduce.trim() || "0",
    ...(ctx.aContract && d.levA.trim() ? { long_leverage: Number(d.levA) } : {}),
    ...(ctx.bContract && d.levB.trim() ? { short_leverage: Number(d.levB) } : {}),
  };
}

const SPEED_LABEL = Object.fromEntries(SPEEDS) as Record<TradingMode, string>;
function fieldText(d: RuleDraft, k: keyof RuleDraft, unit: SpreadUnit): string {
  const v = d[k];
  if (k === "ladder") return t("开 {0} 档 · 清 {1} 档", [d.ladder.open.length, d.ladder.close.length]);
  if (typeof v === "boolean") return v ? t("开") : t("关");
  if (k === "speed") return SPEED_LABEL[v as TradingMode] ?? String(v);
  if (k === "basis") return v === "ratio" ? t("比值") : t("差价");
  if (k === "trig") return v === "ladder" ? t("仓位梯度") : t("入场 / 出场线");
  if (k === "ab") return v === "a" ? t("先 A") : v === "b" ? t("先 B") : t("自动");
  if (k === "transfer") return v === "a2b" ? "A → B" : v === "b2a" ? "B → A" : t("不移仓");
  if (v === "") return "—";
  if ((SPREAD_FIELDS as readonly string[]).includes(k)) return d.basis === "ratio" ? (d.R.trim() ? `${v}%` : String(v)) : `${v}${unit === "bps" ? "bp" : "%"}`;
  return String(v);
}

/** 草稿相对已保存设置的改动，按字段列出“旧 → 新”。 */
export function draftDiff(old: RuleDraft, d: RuleDraft, unit: SpreadUnit): Array<[string, string, string]> {
  const out: Array<[string, string, string]> = [];
  for (const k of Object.keys(FIELD_LABELS) as Array<keyof RuleDraft>) {
    if (JSON.stringify(old[k]) === JSON.stringify(d[k])) continue;
    out.push([FIELD_LABELS[k]!, fieldText(old, k, unit), fieldText(d, k, unit)]);
  }
  return out;
}

/** 新建规则的起点：原型的默认规则（差价 0.3% / 0.05%，规模上限 10000，单笔 12–30，合约腿杠杆 1，标准速度，滑点 5）。
 *  只用来生成草稿，与已保存的策略无关。 */
export function blankRecord(long: HedgingLeg, short: HedgingLeg, name: string, ctx: Pick<RuleContext, "aContract" | "bContract">): HedgingRecord {
  return {
    name,
    hedging: { id: "", long, short, scale: 1, quantity: 0, status: "disabled", strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID, params: [10000, 30, 5], positionLadder: null, createdAt: 0 },
    execution: {
      card_options: DEFAULT_CARD_OPTIONS, disable_open: false, disable_close: false, stop_loss: null, full_to_disable_open: false, ab_first: null,
      max_position_notional: 10000, min_order_notional: 12, max_order_notional: 30, slippage_ticks: 5, mode: "standard",
      long_leverage: ctx.aContract ? 1 : null, short_leverage: ctx.bContract ? 1 : null,
      mmr_forbid_open: "0", mmr_force_reduce: "0", liq_forbid_open: "0", liq_force_reduce: "0",
    },
  } as HedgingRecord;
}

/** 草稿 → 新建请求：与更新共用同一套换算，新规则默认暂停。 */
export function createRequestFromDraft(blank: HedgingRecord, d: RuleDraft, ctx: RuleContext, unit: SpreadUnit): CreateHedgingRequest {
  const u = updateRequestFromDraft(blank, d, ctx, unit);
  const ratio = d.basis === "ratio";
  const p = u.params.map((v) => (v == null ? null : String(v)));
  return {
    name: u.name, long: blank.hedging.long, short: blank.hedging.short,
    max_position_notional: u.max_position_notional, min_order_notional: u.min_order_notional ?? "", max_order_notional: u.max_order_notional ?? "",
    entry_spread_bps: ratio ? "0" : p[1]!, exit_spread_bps: ratio ? "0" : p[2]!,
    ...(ratio ? { futures_ratio: { entry_ratio: p[1]!, exit_ratio: p[2]!, position_value_ratio: p[3]!, regression_ratio: p[4] } } : {}),
    position_ladder: u.position_ladder ?? null,
    enabled: false,
    disable_open: u.disable_open ?? false, disable_close: u.disable_close ?? false, stop_loss: u.stop_loss ?? null,
    full_to_disable_open: u.full_to_disable_open ?? false, stop_after_round: u.stop_after_round ?? false, ab_first: u.ab_first ?? null, card_options: u.card_options!,
    execution_mode: u.execution_mode, slippage_ticks: u.slippage_ticks,
    ...(u.long_leverage !== undefined ? { long_leverage: u.long_leverage } : {}),
    ...(u.short_leverage !== undefined ? { short_leverage: u.short_leverage } : {}),
    mmr_forbid_open: u.mmr_forbid_open ?? "0", mmr_force_reduce: u.mmr_force_reduce ?? "0", liq_forbid_open: u.liq_forbid_open ?? "0", liq_force_reduce: u.liq_force_reduce ?? "0",
  };
}

/** 一条腿一个最小数量单位：数量步长（或更大的交易所最小数量）与按当前盘口折合的金额。 */
export interface LegUnit { marker: "A" | "B"; base: string; lot: number; value: number }

/** 从记录取两腿的最小数量单位；缺步长或价格的腿不参与判断。价格取买一、卖一的中间价，缺一侧时用另一侧。 */
export function legUnits(record: HedgingRecord): LegUnit[] {
  const price = (bid: unknown, ask: unknown) => {
    const values = [bid, ask].map(Number).filter((v) => Number.isFinite(v) && v > 0);
    return values.length ? values.reduce((a, b) => a + b, 0) / values.length : null;
  };
  // 新建规则的 blankRecord 还没有后端推送的两腿与行情，此时不给提示。
  const m = record.metrics ?? [];
  const legs = [
    ["A", record.long?.pair, price(m[16], m[1])],
    ["B", record.short?.pair, price(m[2], m[17])],
  ] as const;
  return legs.flatMap(([marker, pair, px]) => {
    const lot = Math.max(Number(pair?.lotSize) || 0, Number(pair?.minSize) || 0);
    return pair && lot > 0 && px != null ? [{ marker, base: pair.base, lot, value: lot * px }] : [];
  });
}

/** 设置时的阶梯提示：后端按两腿原生数量定量，档位金额或相邻档差小于较粗一腿的一个最小数量单位时，这一档实际做不到。
 *  清仓档会被跳过、直接落到下一档；开仓档的首批会超出该档。只提示，不阻止保存。 */
export function ladderUnitWarnings(ladder: RuleDraft["ladder"], units: LegUnit[], quote: string): Record<LadderSide, Array<string | null>> {
  const coarse = units.reduce<LegUnit | null>((max, u) => (max == null || u.value > max.value ? u : max), null);
  const none = { open: ladder.open.map(() => null), close: ladder.close.map(() => null) };
  if (!coarse) return none;
  const unit = t("{0} 腿一个最小数量单位（{1} {2} ≈ {3} {4}）", [coarse.marker, coarse.lot, coarse.base, coarse.value.toFixed(2), quote]);
  const check = (side: LadderSide) => ladder[side].map((row, i) => {
    const amt = Number(row.amt);
    if (!row.amt.trim() || !Number.isFinite(amt) || amt <= 0) return null;
    if (amt < coarse.value) {
      return side === "close" ? t("保留额低于 {0}，减不到这一档，会被跳过", [unit]) : t("累计上限低于 {0}，首批开仓就会超过这一档", [unit]);
    }
    const prev = i > 0 ? Number(ladder[side][i - 1].amt) : NaN;
    if (i > 0 && ladder[side][i - 1].amt.trim() && Number.isFinite(prev) && prev !== amt && Math.abs(prev - amt) < coarse.value) {
      return t("与上一档金额相差不足 {0}，这一档{1}", [unit, side === "close" ? t("可能被跳过") : t("可能和上一档合并成交")]);
    }
    return null;
  });
  return { open: check("open"), close: check("close") };
}
