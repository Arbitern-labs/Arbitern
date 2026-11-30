//! 工作台卡片与详情的视图模型：把一条 HedgingRecord 换算成卡片、报价条、两腿对照与状态句需要的值。
//! 输入是控制 API 的策略记录与当前时间，输出是只读展示值；缺失、过期与不适用一律保留为 null，不补零。
//! 不负责请求、编辑或下单；阈值与指标的读取规则来自 hedgingModel，与旧控制台共用。
import type { HedgingRecord, HedgingStatus } from "../api/contracts";
import {
  FUTURES_RATIO_POSITION_STRATEGY_ID,
  executionDiagnosticMessage,
  finiteMetric,
  futuresRatioSetting,
  hasActualPosition,
  hasUnavailableMarketData,
  isFuturesRatioPosition,
  arbiternMarketName,
  strategySpreadBps,
  supportsManualLeverageMarket,
} from "../hedgingModel";
import { ratioToMidBps, ratioToRegressionPercent } from "../futuresRatio";
import { hedgingSideDisplay } from "../risk-display";
import { episodeNetProfit, nullableTotal } from "../profit-display";
import { hedgingCoinLabel } from "../strategyMarkets";
import { positionAmountQuoteUnit } from "../futuresRatio";
import { t } from "../i18n";

export type Tone = "" | "acc" | "exi" | "err" | "warn" | "info" | "mute";

export interface LegView {
  marker: "A" | "B";
  market: string;
  /** 简称，如“OKX 永续”。 */
  short: string;
  pair: string;
  base: string;
  quantity: number | null;
  notional: number | null;
  /** 溢价指数（小数，如 0.0001 = 0.01%），不是标的指数价格；现货与尚未收到时为 null。 */
  premiumIndex: number | null;
  fundingRate: number | null;
  fundingHours: number | null;
  nextSettle: number | null;
  /** 现货等不适用资金费的腿。 */
  fundingApplicable: boolean;
  liqDistance: number | null;
}

/** 人工全平（「平掉全部仓位」）：后端以只减仓 + 数量 0 驱动清仓，两腿全平后自动落为暂停。
 *  界面从点击起就按已暂停展示，并锁住启停开关，避免中途切换状态打断清仓、留下单腿。 */
export function isManualClose(record: HedgingRecord): boolean {
  return record.hedging.status === "reduce-only" && Number(record.hedging.quantity) === 0;
}

export interface CardView {
  id: string;
  name: string;
  /** 展示状态：人工全平期间为 disabled；真实状态仍读 record.hedging.status。 */
  status: HedgingStatus;
  /** 人工全平进行中，启停开关不可操作。 */
  closing: boolean;
  ratio: boolean;
  /** 价差（bps）；比值策略为 null，改用 ratioText（midBps 例外：由两向比值推回，供详情图实时更新）。 */
  openBps: number | null;
  closeBps: number | null;
  midBps: number | null;
  entryBps: number | null;
  /** 设置里的出场线（编辑草稿以它为基准）。 */
  exitBps: number | null;
  /** 后端实际比较的出场线：有平仓阶梯时取运行时生效档，否则同 exitBps。 */
  liveExitBps: number | null;
  ratioText: { open: string; close: string; entry: string; exit: string; liveExit: string } | null;
  /** 只看行情的比值组合保存的回归比例；新建规则默认用它。 */
  ratioBase?: string | null;
  /** 有平仓阶梯时说明“出”取自哪一档，以及哪些档因最小数量单位无法执行被跳过；否则为 null。 */
  exitNote: { text: string; skipped: string | null } | null;
  hasPosition: boolean;
  /** 腿所在账户同步异常：仓位停在旧快照、无法确认，允许用户在提示风险后移除卡片。 */
  positionUnconfirmed?: boolean;
  quote: string;
  legs: [LegView, LegView];
  roundProfit: number | null;
  liqDistance: number | null;
  maxNotional: number | null;
  minOrder: number | null;
  maxOrder: number | null;
  diagnostic: string | null;
  stale: boolean;
  state: { tone: Tone; text: string };
  entryHit: boolean;
  exitHit: boolean;
}

const SHORT_VENUE: Record<string, string> = {
  binance: "BN", okx: "OKX", bybit: "BYB", bitget: "BG", gate: "GT", "gate-crossex": "GTX", hyperliquid: "HL", aster: "AST", kraken: "KR",
};

/** 原型的品种写法“交易所:原生品种”，如 BINANCE:BTCUSDT。 */
export function symbolOf(market: string, pair: string): string {
  const venue = market.startsWith("gate-crossex") ? "GATE" : market.split("-")[0].toUpperCase();
  return `${venue}:${pair}`;
}

/** “OKX 永续”“BN 现货”这样的两腿简称。 */
export function legShort(market: string): string {
  const name = arbiternMarketName(market);
  const venue = market.replace(/-(spot|futures|stock)$/, "");
  const kind = market.endsWith("-spot") ? t("现货") : market.endsWith("-stock") ? t("股票") : t("合约");
  return `${SHORT_VENUE[venue] ?? name.split(" · ")[0]} ${kind}`;
}

const num = (value: unknown): number | null => {
  const n = Number(value);
  return value == null || value === "" || !Number.isFinite(n) ? null : n;
};

export function bpsText(bps: number | null | undefined, digits = 2): string {
  if (bps == null || !Number.isFinite(bps)) return "--";
  const value = bps / 100;
  return `${value > 0 ? "+" : value < 0 ? "−" : ""}${Math.abs(value).toFixed(digits)}%`;
}

export function moneyText(value: number | null | undefined, digits = 2): string {
  if (value == null || !Number.isFinite(value)) return "--";
  return value.toLocaleString("en-US", { minimumFractionDigits: digits, maximumFractionDigits: digits });
}

export function signedText(value: number | null | undefined, digits = 2): string {
  if (value == null || !Number.isFinite(value)) return "--";
  return `${value > 0 ? "+" : value < 0 ? "−" : ""}${Math.abs(value).toLocaleString("en-US", { minimumFractionDigits: digits, maximumFractionDigits: digits })}`;
}

export function qtyText(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value)) return "--";
  const abs = Math.abs(value);
  const digits = abs >= 1000 ? 0 : abs >= 1 ? 4 : 6;
  return value.toLocaleString("en-US", { maximumFractionDigits: digits });
}

export function positionQuantityText(leg: Pick<LegView, "quantity" | "base">): string {
  const quantity = qtyText(leg.quantity);
  return quantity === "--" ? "--" : `${quantity} ${leg.base}`;
}

/** The close action is card-scoped; show the first leg with a real non-zero position in its label. */
export function closeDisplayLeg(legs: [LegView, LegView]): LegView {
  return legs.find((leg) => leg.quantity != null && Math.abs(leg.quantity) > 0) ?? legs[0];
}

/** 资金费率差 = B 费率 − A 费率（多 A 空 B 的净收入），两腿先按较长的收取周期统一再相减；
 *  现货等不适用资金费的腿按 0 计，缺数据时 diff 为 null。hours 是统一后的周期（小时）。 */
export function fundingDiff([a, b]: [LegView, LegView]): { diff: number | null; hours: number } {
  const hours = Math.max(a.fundingHours ?? 0, b.fundingHours ?? 0);
  const perPeriod = (leg: LegView) => !leg.fundingApplicable ? 0 : leg.fundingRate == null || !leg.fundingHours ? null : leg.fundingRate * hours / leg.fundingHours;
  const fa = perPeriod(a), fb = perPeriod(b);
  return { diff: hours > 0 && fa != null && fb != null ? fb - fa : null, hours };
}

export function countdownText(timestamp: number | null, now: number): string {
  if (timestamp == null || timestamp <= now) return "--";
  const seconds = Math.floor((timestamp - now) / 1000);
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60].map((p) => String(p).padStart(2, "0")).join(":");
}

function legView(record: HedgingRecord, which: "long" | "short"): LegView {
  const index = which === "long" ? 0 : 1;
  const side = hedgingSideDisplay(record[which], which === "long" ? "buy" : "sell");
  const market = side.leg.market;
  const fundingApplicable = supportsManualLeverageMarket(market) && (side.pair?.capabilities.settlesFunding ?? true);
  const distance = num(side.risk?.liquidationDistance?.status === "fresh" ? side.risk.liquidationDistance.value : null);
  return {
    marker: index === 0 ? "A" : "B",
    market,
    short: legShort(market),
    pair: side.leg.pair,
    base: side.pair?.base || side.leg.pair,
    quantity: side.position ? side.position.quantity : null,
    notional: side.position && (side.position.valuationSource != null || side.position.quantity === 0) ? side.position.notional : null,
    ...fundingFields(record, index, fundingApplicable),
    liqDistance: distance,
  };
}

/** 按 HEDGING_CARD_METRICS 的顺序取一条腿（0 = A / long，1 = B / short）的溢价与资金费；策略卡片与只看卡片共用。 */
export function fundingFields(source: Pick<HedgingRecord, "metrics">, index: 0 | 1, fundingApplicable: boolean): Pick<LegView, "premiumIndex" | "fundingRate" | "fundingHours" | "nextSettle" | "fundingApplicable"> {
  const interval = finiteMetric(source, 8 + index);
  return {
    premiumIndex: fundingApplicable ? finiteMetric(source, 4 + index) : null,
    fundingRate: fundingApplicable ? finiteMetric(source, 6 + index) : null,
    fundingHours: fundingApplicable && interval != null && interval > 0 ? interval / 3_600_000 : null,
    nextSettle: fundingApplicable ? finiteMetric(source, 10 + index) : null,
    fundingApplicable,
  };
}

/** 原始比值：≥1 时 2 位小数；<1 时保留 4 位有效数字，避免 0.0448 这样的阈值被截成 0.04。 */
export function rawRatioText(value: number): string {
  return Math.abs(value) >= 1 ? value.toFixed(2) : String(Number(value.toPrecision(4)));
}

/** 比值的显示值：设了回归比例时为相对它的偏离 %（2 位小数），期汇没设时为原始比值；与入场 / 出场线同一口径。 */
export function ratioValueText(record: HedgingRecord, ratio: number | null | undefined): string {
  if (ratio == null || !Number.isFinite(ratio) || ratio <= 0) return "--";
  const regression = ratioRegressionBase(record);
  if (regression == null) return rawRatioText(ratio);
  const pct = ratioToRegressionPercent(ratio, regression);
  return pct == null ? "--" : `${pct.toFixed(2)}%`;
}

/** 比值卡片显示偏离 % 时所用的回归比例：期汇未设时为 null（显示原始比值），其余未设时按 1。 */
export function ratioRegressionBase(record: HedgingRecord): number | null {
  const regression = futuresRatioSetting(record, 4);
  return record.hedging.strategy === FUTURES_RATIO_POSITION_STRATEGY_ID ? regression : regression ?? 1;
}

/** 当前持仓这一轮的实开 / 实清：比值策略用成交均价比值（与入场 / 出场线同一口径），差价策略用成交价差 bps；空仓时不显示上一轮。 */
export function executedText(record: HedgingRecord, side: "open" | "close"): string {
  if (!hasActualPosition(record)) return "--";
  const episode = record.latest_episode;
  if (isFuturesRatioPosition(record)) return ratioValueText(record, side === "open" ? episode?.open_ratio : episode?.close_ratio);
  return bpsText(side === "open" ? episode?.open_spread_bps : episode?.close_spread_bps);
}

/** 实开 / 实清的口径提示：回合结算前是暂计值。 */
export function executedHint(record: HedgingRecord): string {
  const episode = record.latest_episode;
  return episode && episode.status !== "closed" ? t("最近一轮两腿成交均价；结算前暂计，最终以成交结算为准") : t("最近一轮两腿成交均价");
}

/** 止损阈值：比值策略保存的是原始比值，按入场 / 出场线同一口径显示；差价策略保存 bps。 */
export function stopLossText(record: HedgingRecord): string | null {
  const stop = record.execution.stop_loss;
  if (stop == null) return null;
  return isFuturesRatioPosition(record) ? ratioValueText(record, Number(stop)) : bpsText(Number(stop));
}

/** 平仓阶梯下后端实际比较的平仓线：比值策略为原始比值，差价策略为 bps；没有运行时结果时为 null。 */
function ladderExit(record: HedgingRecord): { threshold: number; note: { text: string; skipped: string | null } } | null {
  const ladder = record.hedging.positionLadder?.close;
  const tier = record.runtime_state?.close_ladder;
  const threshold = num(tier?.threshold);
  if (!ladder?.length || !tier || tier.index == null || threshold == null) return null;
  const ratio = isFuturesRatioPosition(record);
  const show = (value: unknown) => ratio ? ratioValueText(record, num(value)) : bpsText(num(value));
  const label = (index: number) => {
    const step = ladder[index];
    return step ? t("第 {0} 档（{1} · 留 {2}）", [index + 1, show(step.threshold), moneyText(num(step.target_notional), 0)]) : t("第 {0} 档", [index + 1]);
  };
  const current = t("出场线取平仓阶梯{0}", [label(tier.index)]);
  const skipped = tier.unexecutable.map(label);
  const short = tier.unexecutable.map((index) => t("留 {0}U", [moneyText(num(ladder[index]?.target_notional), 0)])).join("、");
  return {
    threshold,
    note: skipped.length
      ? { text: t("{0}；{1}按交易所最小数量单位无法下单，已跳过", [current, skipped.join("、")]), skipped: t("{0} 档低于最小下单单位，已跳过", [short]) }
      : { text: current, skipped: null },
  };
}

function ratioMid(record: HedgingRecord): number | null {
  const open = record.futures_ratio?.open_ratio, close = record.futures_ratio?.close_ratio;
  return open != null && close != null ? ratioToMidBps((open + close) / 2) : null;
}

export function cardView(record: HedgingRecord): CardView {
  const ratio = isFuturesRatioPosition(record);
  const legs: [LegView, LegView] = [legView(record, "long"), legView(record, "short")];
  const openBps = ratio ? null : finiteMetric(record, 0);
  const closeBps = ratio ? null : finiteMetric(record, 3);
  const entryBps = ratio ? null : strategySpreadBps(record, 1);
  const exitBps = ratio ? null : strategySpreadBps(record, 2);
  const effectiveExit = ladderExit(record);
  const liveExitBps = ratio ? null : effectiveExit?.threshold ?? exitBps;
  const hasPosition = hasActualPosition(record);
  const positions = [record.long.position, record.short.position];
  const combinedPnl = nullableTotal(positions.map((p) => (p?.quantity === 0 ? 0 : p?.unrealizedPnl ?? null)));
  const episode = record.latest_episode;
  const roundProfit = episode?.status === "open" && episode.accounting && positionAmountQuoteUnit(record.long.pair?.quote, record.short.pair?.quote)
    ? episodeNetProfit(episode.accounting, combinedPnl) : null;
  const distances = legs.map((l) => l.liqDistance).filter((v): v is number => v != null);
  const stale = hasUnavailableMarketData(record);
  const diagnostic = executionDiagnosticMessage(record);
  const entryHit = !ratio && openBps != null && entryBps != null && openBps > entryBps;
  const exitHit = !ratio && hasPosition && closeBps != null && liveExitBps != null && closeBps < liveExitBps;
  return {
    id: record.hedging.id,
    name: record.name || hedgingCoinLabel(record),
    status: isManualClose(record) ? "disabled" : record.hedging.status,
    closing: isManualClose(record),
    ratio,
    openBps,
    closeBps,
    // 比值策略没有 bps 指标，用开 / 平两个方向比值的平均推回中位价差，详情图据此实时更新
    midBps: ratio ? ratioMid(record) : openBps != null && closeBps != null ? (openBps + closeBps) / 2 : null,
    entryBps,
    exitBps,
    liveExitBps,
    ratioText: ratio ? {
      open: ratioValueText(record, record.futures_ratio?.open_ratio),
      close: ratioValueText(record, record.futures_ratio?.close_ratio),
      entry: ratioValueText(record, futuresRatioSetting(record, 1)),
      exit: ratioValueText(record, futuresRatioSetting(record, 2)),
      liveExit: ratioValueText(record, effectiveExit?.threshold ?? futuresRatioSetting(record, 2)),
    } : null,
    exitNote: effectiveExit?.note ?? null,
    hasPosition,
    positionUnconfirmed: hasPosition && record.execution_diagnostic?.code === "account-sync-degraded",
    quote: positionAmountQuoteUnit(record.long.pair?.quote, record.short.pair?.quote) ?? t("计价币"),
    legs,
    roundProfit,
    liqDistance: distances.length ? Math.min(...distances) : null,
    maxNotional: num(record.execution.max_position_notional),
    minOrder: num(record.execution.min_order_notional),
    maxOrder: num(record.execution.max_order_notional),
    diagnostic,
    stale,
    state: isManualClose(record) ? { tone: "mute", text: hasPosition ? t("已暂停 · 平仓中") : t("已暂停") } : stateOf(record.hedging.status, { ratio, stale, diagnostic, hasPosition, openBps, closeBps, entryBps, exitBps: liveExitBps }),
    entryHit,
    exitHit,
  };
}

function stateOf(status: HedgingStatus, v: {
  ratio: boolean; stale: boolean; diagnostic: string | null; hasPosition: boolean;
  openBps: number | null; closeBps: number | null; entryBps: number | null; exitBps: number | null;
}): { tone: Tone; text: string } {
  if (v.diagnostic) return { tone: "err", text: v.diagnostic };
  if (status === "disabled") return { tone: "mute", text: v.hasPosition ? t("已暂停 · 仍有持仓") : t("已暂停") };
  if (status === "reduce-only") return { tone: "info", text: v.hasPosition ? t("只减仓 · 等出场") : t("只减仓") };
  if (v.ratio) return { tone: "", text: v.hasPosition ? t("持仓中") : t("空仓 · 等入场") };
  if (v.hasPosition) {
    if (v.closeBps == null || v.exitBps == null) return { tone: "", text: t("持仓中") };
    const d = v.closeBps - v.exitBps;
    return d < 0 ? { tone: "exi", text: t("已满足出场条件") } : { tone: "", text: t("持仓中 · 距出场还差 {0}", [bpsText(d).replace(/^[+−]/, "")]) };
  }
  if (v.openBps == null || v.entryBps == null) return { tone: "", text: t("空仓") };
  const d = v.entryBps - v.openBps;
  return d < 0 ? { tone: "acc", text: t("已满足入场条件") } : { tone: "", text: t("空仓 · 距入场还差 {0}", [bpsText(d).replace(/^[+−]/, "")]) };
}

/** 能否从自选移除：没有持仓，或持仓因账户同步异常无法确认。 */
export function canRemove(view: CardView): boolean {
  return !view.hasPosition || view.positionUnconfirmed === true;
}

/** 移除按钮的说明文字。 */
export function removeHint(view: CardView): string {
  if (!view.hasPosition) return t("停止订阅行情；历史回合与成交保留");
  return view.positionUnconfirmed ? t("账户同步异常，持仓无法确认；移除前请到交易所核对仓位") : t("有持仓时不能移除，先平仓");
}

/** 距触发（bps，越小越近；已满足为负）。没有可比数据时为 Infinity，用于排序。 */
export function triggerDistance(view: CardView): number {
  if (view.ratio) return Infinity;
  if (view.hasPosition) return view.closeBps != null && view.liveExitBps != null ? view.closeBps - view.liveExitBps : Infinity;
  return view.openBps != null && view.entryBps != null ? view.entryBps - view.openBps : Infinity;
}
