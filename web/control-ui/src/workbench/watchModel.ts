//! 自选里“只看行情、还没有规则”的价差：后端以监控组合（opportunity）保存两条腿并推送实时价差。
//! 输入是控制流里的 OpportunityView、按 HEDGING_CARD_METRICS 求出的两腿指标（资金费）、是否按比值显示与策略列表，输出是卡片 / 详情用的 CardView 与“是否已有规则”的判断。
//! 已经有规则（策略的两腿与监控组合相同）的组合只显示策略卡片，不重复显示；不负责请求与渲染。
import type { HedgingRecord, OpportunityView } from "../api/contracts";
import { arbiternMarketId } from "../ArbiternPanels";
import { fundingFields, legShort, rawRatioText, type CardView, type LegView } from "./cardModel";
import { ratioToRegressionPercent } from "../futuresRatio";
import { ratioFromMidBps } from "./ruleDraft";
import { t } from "../i18n";

export const WATCH_PREFIX = "w:";
export const watchId = (o: OpportunityView) => `${WATCH_PREFIX}${o.id}`;
export const isWatchId = (id: string | null | undefined) => Boolean(id?.startsWith(WATCH_PREFIX));

const marketOf = (leg: OpportunityView["a_leg"]) => arbiternMarketId(leg.venue, leg.market_type) ?? `${leg.venue}-${leg.market_type}`;

/** 策略两腿与监控组合相同（同市场、同品种）时，这个组合已经有规则。 */
export function coveredBy(o: OpportunityView, records: HedgingRecord[]): HedgingRecord | null {
  return records.find((r) => r.hedging.long.market === marketOf(o.a_leg) && r.hedging.long.pair === o.a_leg.instrument
    && r.hedging.short.market === marketOf(o.b_leg) && r.hedging.short.pair === o.b_leg.instrument) ?? null;
}

function legOf(leg: OpportunityView["a_leg"], marker: "A" | "B", metrics: HedgingRecord["metrics"]): LegView {
  const market = marketOf(leg);
  return {
    marker, market, short: legShort(market), pair: leg.instrument, base: baseGuess(leg.instrument),
    quantity: null, notional: null, ...fundingFields({ metrics }, marker === "A" ? 0 : 1, !market.endsWith("-spot")), liqDistance: null,
  };
}

/** 从原生品种猜币名（去掉计价币与合约后缀），只用于显示名称；规则名称以目录里的标的为准。 */
export function baseGuess(instrument: string): string {
  return instrument.replace(/[-_]?(USDT|USDC|FDUSD|USD1|BUSD|USD|U)([-_]?(SWAP|PERP))?$/i, "") || instrument;
}

/** 已停止交易品种的查找键与交易所原始状态。 */
export type HaltedMarkets = Map<string, string>;
export const haltedKey = (venue: string, marketType: string, instrument: string) => `${venue}|${marketType}|${instrument}`;

/** 有回归比例时显示相对它的偏离 %（与比值策略卡片同一口径），还没写入时退回原始比值。 */
function ratioTexts(spread: number | null, regression: string | null | undefined): CardView["ratioText"] {
  const r = ratioFromMidBps(spread);
  const pct = r != null && regression ? ratioToRegressionPercent(r, regression) : null;
  const text = r == null ? "--" : pct != null ? `${pct.toFixed(2)}%` : rawRatioText(r);
  return { open: text, close: text, entry: "--", exit: "--", liveExit: "--" };
}

/** 监控组合的卡片视图。ratio 为 true（不同标的、默认按比值开平，与设置规则一致）时显示两腿比值而不是毛价差。价差为 A 买 / B 卖方向的毛价差（推送方向相反时取负），只用于显示。
 *  任一腿已停止交易时置灰并提示从自选移除。 */
export function watchView(o: OpportunityView, halted?: HaltedMarkets, metrics: HedgingRecord["metrics"] = [], ratio = false): CardView {
  const haltedLeg = ([["A", o.a_leg], ["B", o.b_leg]] as const)
    .map(([marker, leg]) => [marker, halted?.get(haltedKey(leg.venue, leg.market_type, leg.instrument))] as const)
    .find(([, status]) => status != null);
  // 等待行情的临时组合价差为空字符串，不能当成 0。
  const gross = o.gross_spread_bps.trim() ? Number(o.gross_spread_bps) : NaN;
  const spread = Number.isFinite(gross) ? (o.direction === "long_a_short_b" ? gross : -gross) : null;
  const stale = o.status !== "live" || haltedLeg != null;
  return {
    id: watchId(o), name: baseGuess(o.a_leg.instrument) === baseGuess(o.b_leg.instrument) ? baseGuess(o.a_leg.instrument) : `${baseGuess(o.a_leg.instrument)} / ${baseGuess(o.b_leg.instrument)}`,
    status: "disabled",
    closing: false, ratio,
    // midBps 始终保留：新规则按它推算回归比例。比值依据时卡片显示同一口径的原始比值。
    openBps: spread, closeBps: spread, midBps: spread, entryBps: null, exitBps: null, liveExitBps: null, exitNote: null,
    ratioText: ratio ? ratioTexts(spread, o.regression_ratio) : null,
    ratioBase: ratio ? o.regression_ratio ?? null : null,
    hasPosition: false, quote: "", legs: [legOf(o.a_leg, "A", metrics), legOf(o.b_leg, "B", metrics)],
    roundProfit: null, liqDistance: null, maxNotional: null, minOrder: null, maxOrder: null, stale,
    // 一腿暂时没有新盘口很常见：只把价差置灰（stale），不写成文字状态；停止交易则明确提示。
    state: haltedLeg ? { tone: "err", text: t("{0} 腿已停止交易（{1}）", [haltedLeg[0], haltedLeg[1]]) } : { tone: "", text: t("只看行情") },
    diagnostic: haltedLeg ? t("{0} 腿合约已停止交易（交易所状态 {1}），行情不再更新；请从自选移除。", [haltedLeg[0], haltedLeg[1]]) : null,
    entryHit: false, exitHit: false,
  };
}
