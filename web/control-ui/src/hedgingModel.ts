//! 策略（Hedging）记录的纯派生：策略类型与模式、开平阈值、指标读取、资金费与状态标签、市场名称。
//! 输入是控制 API 返回的 HedgingRecord 及其指标数组，输出是展示与更新请求所需的值；不发请求、不渲染。
//! 新旧两套界面共用这里的同一份实现；表单、卡片布局与交互不属于本模块。
import type { AccountMarketType, HedgingRecord, HedgingStatus, TradingMode, Venue } from "./api/contracts";
import { hedgingSideDisplay } from "./risk-display";
import { ratioToRegressionPercent } from "./futuresRatio";
import { t } from "./i18n";

export const MARKETS: Record<AccountMarketType, string> = {
  spot: t("现货"),
  cross_margin: t("全仓杠杆"),
  swap: t("永续合约"),
  futures: t("期货"),
  usdm_futures: t("U 本位合约"),
  stock: t("股票合约"),
  cross_ex_futures: t("CrossEx 合约"),
  cross_ex_spot: t("CrossEx 现货"),
};

export const SPREAD_THRESHOLD_POSITION_STRATEGY_ID = "spread-threshold-position";

export const FUTURES_RATIO_POSITION_STRATEGY_ID = "futures-ratio-position";

export const SPOT_RATIO_POSITION_STRATEGY_ID = "spot-ratio-position";

export const STRATEGY_TYPES = [
  { value: "SF", label: t("现货 / 合约"), shortLabel: t("现期"), long: "spot", short: "contract" },
  { value: "SR", label: t("现货 / 合约比值"), shortLabel: t("现比"), long: "spot", short: "contract" },
  { value: "FF", label: t("合约 / 合约"), shortLabel: t("期期"), long: "contract", short: "contract" },
  { value: "FR", label: t("期汇"), shortLabel: t("期汇"), long: "contract", short: "contract" },
  { value: "FS", label: t("合约 / 现货"), shortLabel: t("期现"), long: "contract", short: "spot" },
  { value: "SS", label: t("现货 / 现货"), shortLabel: t("现现"), long: "spot", short: "spot" },
] as const;

export type StrategyType = typeof STRATEGY_TYPES[number]["value"];

export const TRADING_MODES: Record<TradingMode, { label: string; description: string }> = {
  standard: { label: t("标准"), description: t("首次信号等待 111ms，后续 Tick 可立即通过。") },
  boost: { label: t("抢单"), description: t("跳过首次 111ms 等待，行情时效更宽；后续 Tick 可立即通过。") },
  slow: { label: t("慢速"), description: t("首次信号等待更严格：SF/FF 288ms，FS/SS/FR 222ms；后续 Tick 可立即通过。") },
};

export const NOTIONAL_UNIT_LABEL = t("计价币");

export const MANUAL_LEVERAGE_MARKETS = new Set([
  "binance-futures",
  "okx-futures",
  "bybit-futures",
  "bitget-futures",
  "gate-futures",
  "gate-crossex-futures",
  "hyperliquid-futures",
  "aster-futures",
  "kraken-futures",
]);

export const HEDGING_CARD_METRICS = [
  "10000 * 2 * (short.bid_price - long.ask_price) / (long.ask_price + short.bid_price)",
  "long.ask_price",
  "short.bid_price",
  "10000 * 2 * (short.ask_price - long.bid_price) / (long.bid_price + short.ask_price)",
  "long.premium_index", "short.premium_index",
  "long.funding_rate_next", "short.funding_rate_next",
  // TickStore 保存纳秒；在服务端 Decimal 公式中转为浏览器使用的毫秒。
  "long.settle_interval / 1000000", "short.settle_interval / 1000000",
  "long.settle_time_next / 1000000", "short.settle_time_next / 1000000",
  "long.funding_rate_upper", "short.funding_rate_upper",
  "long.funding_rate_lower", "short.funding_rate_lower",
  // 16、17：另一侧盘口，详情两腿行情表显示买一 / 卖一。
  "long.bid_price", "short.ask_price",
];

export function tradingMode(value: unknown): TradingMode {
  return value === "boost" || value === "slow" ? value : "standard";
}

// Saved legs and watch prefills carry exact market identities, even before a catalog query.
export function strategyTypeFromMarkets(long?: string, short?: string, strategy?: string): StrategyType | null {
  if (strategy === SPOT_RATIO_POSITION_STRATEGY_ID) return "SR";
  if (strategy === FUTURES_RATIO_POSITION_STRATEGY_ID) return "FR";
  const kind = (market?: string) => market?.endsWith("-spot") ? "S"
    : market && supportsManualLeverageMarket(market) ? "F" : null;
  const a = kind(long);
  const b = kind(short);
  return a && b ? `${a}${b}` as StrategyType : null;
}

export function isSpreadThresholdPosition(record: HedgingRecord): boolean {
  return record.hedging.strategy === SPREAD_THRESHOLD_POSITION_STRATEGY_ID;
}

export function isFuturesRatioPosition(record: HedgingRecord): boolean {
  return record.hedging.strategy === FUTURES_RATIO_POSITION_STRATEGY_ID
    || record.hedging.strategy === SPOT_RATIO_POSITION_STRATEGY_ID;
}

export function isPositionCycleStrategy(record: HedgingRecord): boolean {
  return isSpreadThresholdPosition(record) || isFuturesRatioPosition(record);
}

export function strategyParam(record: HedgingRecord, index: number, fallback: number | null = null): number | null {
  const value = record.hedging.params[index];
  if (value == null) return fallback;
  const numeric = Number(value);
  return Number.isFinite(numeric) ? numeric : fallback;
}

export function futuresRatioSetting(record: HedgingRecord, index: number, fallback: number | null = null): number | null {
  return strategyParam(record, index, fallback);
}

export function hasPositionSettings(record: HedgingRecord): boolean {
  return record.execution.max_position_notional != null;
}

export function hasActualPosition(record: HedgingRecord): boolean {
  return [hedgingSideDisplay(record.long, "buy"), hedgingSideDisplay(record.short, "sell")]
    .some((side) => Math.abs(side.position?.quantity ?? 0) > 0);
}

export function executionUpdate(record: HedgingRecord) {
  const { max_position_notional } = record.execution;
  if (max_position_notional == null) return null;
  return {
    max_position_notional,
    ...(record.execution.card_options ? { card_options: record.execution.card_options } : {}),
    execution_mode: tradingMode(record.execution.mode),
    disable_open: record.execution.disable_open ?? false,
    disable_close: record.execution.disable_close ?? false,
    stop_loss: record.execution.stop_loss ?? null,
    full_to_disable_open: record.execution.full_to_disable_open ?? false,
    ab_first: record.execution.ab_first ?? null,
    mmr_forbid_open: record.execution.mmr_forbid_open ?? "0",
    mmr_force_reduce: record.execution.mmr_force_reduce ?? "0",
    liq_forbid_open: record.execution.liq_forbid_open ?? "0",
    liq_force_reduce: record.execution.liq_force_reduce ?? "0",
  };
}

export function strategySpreadBps(record: HedgingRecord, index: 1 | 2): number {
  return Number(record.hedging.params[index] ?? 0);
}

export function finiteMetric(record: Pick<HedgingRecord, "metrics">, index: number): number | null {
  const raw = record.metrics[index];
  if (raw == null || raw === "") return null;
  const value = Number(raw);
  return Number.isFinite(value) ? value : null;
}

export function hasUnavailableMarketData(record: HedgingRecord): boolean {
  return record.hedging.status !== "disabled" && [
    "missing-market", "missing-bbo-field", "mixed-frame-version",
    "invalid-bbo", "timestamp-overflow", "stale-bbo", "astro-book-freshness",
  ].includes(record.execution_diagnostic?.code ?? "");
}

export function executionDiagnosticMessage(record: HedgingRecord): string | null {
  const diagnostic = record.execution_diagnostic;
  // 合约停止交易是暂停与缺行情的根因，任何状态下都要提示。
  if (diagnostic?.code === "instrument-halted") return diagnostic.message?.trim() || null;
  if ((record.hedging.status === "disabled" && diagnostic?.code !== "single-leg-position") || hasUnavailableMarketData(record)) return null;
  if (diagnostic?.code === "pair-lock-busy") return null;
  const message = diagnostic?.message?.trim();
  return message || null;
}

export function marketLabel(venue: Venue, marketType: AccountMarketType): string {
  return venue === "hyperliquid" && marketType === "futures"
    ? t("永续合约")
    : MARKETS[marketType];
}

export function supportsManualLeverage(marketType: AccountMarketType): boolean {
  return marketType === "futures"
    || marketType === "swap"
    || marketType === "usdm_futures"
    || marketType === "cross_ex_futures";
}

// Detail responses expose arbitern market IDs rather than the catalog enum.
export function supportsManualLeverageMarket(market: string): boolean {
  return MANUAL_LEVERAGE_MARKETS.has(market);
}

export function leverageMarketType(market: string): AccountMarketType | null {
  if (!supportsManualLeverageMarket(market)) return null;
  if (market === "binance-futures") return "usdm_futures";
  if (market === "okx-futures") return "swap";
  if (market === "gate-crossex-futures") return "cross_ex_futures";
  return "futures";
}

export function isAbort(reason: unknown): boolean {
  return reason instanceof DOMException && reason.name === "AbortError";
}

export function message(reason: unknown, fallback: string): string {
  return reason instanceof Error ? reason.message : fallback;
}

export function number(value: string | number | null | undefined, fraction = 8): string {
  if (value == null) return t("暂无");
  const numeric = Number(value);
  return Number.isFinite(numeric)
    ? numeric.toLocaleString("zh-CN", { maximumFractionDigits: fraction })
    : String(value);
}

export function percent(value: string | number | null | undefined): string {
  if (value == null) return t("暂无");
  const numeric = Number(value) * 100;
  return Number.isFinite(numeric)
    ? `${numeric >= 0 ? "+" : ""}${numeric.toLocaleString("zh-CN", { maximumFractionDigits: 4 })}%`
    : String(value);
}

export function cardNumber(value: string | number | null | undefined, fraction = 4): string {
  return value == null || !Number.isFinite(Number(value)) ? "--" : number(value, fraction);
}

export function fundingCountdown(timestamp: number | null, now: number): string {
  if (timestamp == null || timestamp <= now) return "--";
  const seconds = Math.floor((timestamp - now) / 1_000);
  return [Math.floor(seconds / 3_600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map((part) => String(part).padStart(2, "0")).join(":");
}

export function statusLabel(status: HedgingStatus): string {
  return { running: t("运行"), "reduce-only": t("只减仓"), disabled: t("停用") }[status];
}

export function arbiternMarketName(market: string): string {
  return ({
    "binance-futures": t("Binance · U 本位合约"),
    "binance-spot": t("Binance · 现货"),
    "binance-stock": t("Binance · 股票合约"),
    "bybit-futures": t("Bybit · 期货"),
    "bybit-spot": t("Bybit · 现货"),
    "bitget-futures": t("Bitget · 期货"),
    "bitget-spot": t("Bitget · 现货"),
    "gate-futures": t("Gate · 期货"),
    "gate-spot": t("Gate · 现货"),
    "gate-stock": t("Gate · 股票合约"),
    "gate-crossex-futures": t("Gate CrossEx · CrossEx 合约"),
    "gate-crossex-spot": t("Gate CrossEx · CrossEx 现货"),
    "okx-futures": t("OKX · 永续合约"),
    "okx-spot": t("OKX · 现货"),
    "hyperliquid-futures": t("Hyperliquid · 永续合约"),
    "hyperliquid-spot": t("Hyperliquid · 现货"),
    "aster-futures": t("Aster · 期货"),
    "aster-spot": t("Aster · 现货"),
    "kraken-futures": t("Kraken · 期货"),
    "kraken-spot": t("Kraken · 现货"),
  } as Record<string, string>)[market] ?? market;
}
export function hasFuturesRatioSettings(record: HedgingRecord): boolean {
  const entry = futuresRatioSetting(record, 1);
  const exit = futuresRatioSetting(record, 2);
  const value = futuresRatioSetting(record, 3, 1);
  const regression = futuresRatioSetting(record, 4);
  const valueValid = record.hedging.strategy === SPOT_RATIO_POSITION_STRATEGY_ID
    ? value === 1
    : value != null;
  return entry != null && entry > 0 && exit != null && exit > entry && valueValid
    && (regression == null || regression > 0);
}

export function ratioNumber(value: number | null | undefined): string {
  return value == null || !Number.isFinite(value) ? "--" : number(value, 8);
}

export function ratioWithRegression(
  record: HedgingRecord,
  ratio: number | null | undefined,
  spreadBps?: number | null,
  fraction?: number,
): string {
  if (ratio == null || !Number.isFinite(ratio) || ratio <= 0) return "--";
  const regression = futuresRatioSetting(record, 4);
  if (record.hedging.strategy === FUTURES_RATIO_POSITION_STRATEGY_ID && regression == null) {
    return number(ratio, fraction ?? 12);
  }
  const percentValue = ratioToRegressionPercent(ratio, regression ?? 1)
    ?? (spreadBps == null || !Number.isFinite(spreadBps) ? null : spreadBps / 100);
  return percentValue == null ? "--" : `${fraction == null ? percentValue.toFixed(2) : number(percentValue, fraction)}%`;
}

export function currentOpenCloseValue(record: HedgingRecord, side: "open" | "close"): string {
  if (isFuturesRatioPosition(record)) {
    return ratioWithRegression(record, record.futures_ratio?.[`${side}_ratio`], record.futures_ratio?.[`${side}_spread_bps`], 6);
  }
  const value = finiteMetric(record, side === "open" ? 0 : 3);
  return value == null ? "--" : `${number(value / 100, 6)}%`;
}

export function regressionForDisplay(record: HedgingRecord): string {
  const regression = futuresRatioSetting(record, 4);
  return record.hedging.strategy === FUTURES_RATIO_POSITION_STRATEGY_ID
    ? regression == null ? "--" : number(regression, 12)
    : ratioNumber(regression ?? 1);
}

export function episodeRatio(record: HedgingRecord, side: "open" | "close"): number | null {
  const configured = record.latest_episode?.[side === "open" ? "open_ratio" : "close_ratio"];
  if (configured != null && Number.isFinite(configured)) return configured;
  const long = record.long.position?.entryPrice;
  const short = record.short.position?.entryPrice;
  return long != null && short != null && Number.isFinite(long) && Number.isFinite(short) && short > 0
    ? long / short
    : null;
}
