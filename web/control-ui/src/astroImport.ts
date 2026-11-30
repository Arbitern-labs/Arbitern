//! Astro QUICK-COPY parsing and exact catalog resolution.
//!
//! This module converts the six frozen Astro card shapes into the control UI's
//! create request units. It never persists configuration, selects an account,
//! or executes an order; account routing and catalog lookup remain in the
//! composer.

import type {
  AstroCardOptions,
  AstroScheduledAdjustment,
  PositionLadder,
  PositionLadderStep,
  RegisteredMarketView,
  TradingMode,
  Venue,
} from "./api/contracts";
import { maxDecimal, shiftDecimal } from "./spreadUnits";
import { exactCatalogMarkets } from "./strategyMarkets";
import { t } from "./i18n/index.ts";

export type AstroStrategyType = "SF" | "FF" | "FS" | "SS" | "SR" | "FR";
export type AstroPairKind = "spot" | "contract";
export type AstroExecutionDraft = {
  type: AstroStrategyType;
  name: string;
  long: { venue: Venue; symbol: string; kind: AstroPairKind };
  short: { venue: Venue; symbol: string; kind: AstroPairKind };
  entrySpreadBps: string | null;
  exitSpreadBps: string | null;
  entryRatio: string | null;
  exitRatio: string | null;
  positionValueRatio: string | null;
  regressionRatio: string | null;
  leverage: string;
  long_leverage?: string;
  short_leverage?: string;
  max_position_notional: string;
  min_order_notional: string;
  max_order_notional: string;
  enabled: boolean;
  disable_open: boolean;
  disable_close: boolean;
  stop_loss: string | null;
  full_to_disable_open: boolean;
  ab_first: "long" | "short" | null;
  execution_mode: TradingMode;
  card_options: AstroCardOptions;
  position_ladder?: PositionLadder;
};

export type AstroNormalDraft = AstroExecutionDraft & {
  type: "SF" | "FF" | "FS" | "SS";
  entrySpreadBps: string;
  exitSpreadBps: string;
  entryRatio: null;
  exitRatio: null;
  positionValueRatio: null;
  regressionRatio: null;
};

export type AstroFuturesRatioDraft = AstroExecutionDraft & {
  type: "SR" | "FR";
  entrySpreadBps: null;
  exitSpreadBps: null;
  entryRatio: string;
  exitRatio: string;
  positionValueRatio: string;
};

export type AstroStrategyDraft = AstroNormalDraft | AstroFuturesRatioDraft;

const VENUES: Record<string, Venue> = {
  binance: "binance", okx: "okx", bybit: "bybit", bitget: "bitget", gate: "gate",
  hl: "hyperliquid", hype: "hyperliquid", hyperliquid: "hyperliquid", aster: "aster", kraken: "kraken",
};
const LEGACY_ASTRO_MULTIPLIER_PLACES: Record<string, number> = {
  T: 12, B: 9, M: 6, K: 3, "1": 0, "1/K": -3, "1/M": -6, "1/B": -9, "1/T": -12,
};
const STRATEGY_TYPES = new Set<AstroStrategyType>(["SF", "FF", "FS", "SS", "SR", "FR"]);
const DECIMAL_RE = /^-?\d+(?:\.\d+)?$/;
const POSITIVE_DECIMAL_RE = /^\d+(?:\.\d+)?$/;

function inactive(raw: unknown): boolean {
  return raw == null || raw === false || raw === 0 || raw === "" || raw === "0"
    || (Array.isArray(raw) && raw.length === 0);
}

function decimal(raw: unknown, field: string, positive = false): string {
  const text = typeof raw === "string" || typeof raw === "number" ? shiftDecimal(String(raw), 0) : "";
  const valid = (positive ? POSITIVE_DECIMAL_RE : DECIMAL_RE).test(text)
    && Number.isFinite(Number(text));
  if (!valid || (positive && Number(text) <= 0)) {
    throw new Error(t("{0} 必须是{1}十进制数。", [field, positive ? t("大于 0 的") : t("有效的")]));
  }
  return text;
}

function optionalDecimal(raw: unknown, field: string, positive = false): string | null {
  if (inactive(raw)) return null;
  return decimal(raw, field, positive);
}

function booleanValue(raw: unknown, field: string, fallback: boolean): boolean {
  if (raw == null) return fallback;
  if (raw === true || raw === "1" || raw === "true") return true;
  if (raw === false || raw === 0 || raw === "0" || raw === "" || raw === "false") return false;
  throw new Error(t("{0} 必须是布尔值。", [field]));
}

function ratioComparison(left: string, right: string, relation: "lt" | "gt", field: string): void {
  const a = Number(left), b = Number(right);
  if (!Number.isFinite(a) || !Number.isFinite(b) || (relation === "lt" ? a >= b : a <= b)) {
    throw new Error(t("{0} 不满足 Astro 的开平顺序。", [field]));
  }
}

function parseSteps(
  value: Record<string, unknown>,
  field: "stepOpen" | "stepClose",
  regression: boolean,
  ratioMode: boolean,
): PositionLadderStep[] {
  const raw = value[field];
  if (inactive(raw)) return [];
  if (!Array.isArray(raw) || raw.length > 500 || raw.length === 0) {
    throw new Error(t("{0} 必须是 1 到 500 档的数组。", [field]));
  }
  const steps = raw.map((row, index) => {
    if (!row || typeof row !== "object" || Array.isArray(row)) {
      throw new Error(t("{0} 第 {1} 档只支持 position 和 limit。", [field, index + 1]));
    }
    const item = row as Record<string, unknown>;
    if (Object.keys(item).some((key) => !["position", "limit"].includes(key))) {
      throw new Error(t("{0} 第 {1} 档只支持 position 和 limit。", [field, index + 1]));
    }
    const threshold = decimal(item.position, t("{0} 第 {1} 档 position", [field, index + 1]), true);
    const amount = decimal(item.limit, t("{0} 第 {1} 档 limit", [field, index + 1]));
    if (Number(amount) < 0) throw new Error(t("{0} 第 {1} 档 limit 不能为负数。", [field, index + 1]));
    if ((field === "stepOpen" && index === 0 && Number(amount) <= 0)
      || (field === "stepClose" && index === 0 && Number(amount) < 0)) {
      throw new Error(t("{0} 第 1 档 limit 不满足 Astro 的边界。", [field]));
    }
    return { threshold: ratioMode ? threshold : shiftDecimal(threshold, 2), target_notional: amount };
  });
  for (let index = 1; index < steps.length; index += 1) {
    const previous = steps[index - 1];
    const current = steps[index];
    const limitOk = field === "stepOpen"
      ? Number(current.target_notional) > Number(previous.target_notional)
      : Number(current.target_notional) < Number(previous.target_notional);
    const positionOk = field === "stepOpen"
      ? regression
        ? Number(current.threshold) > Number(previous.threshold)
        : Number(current.threshold) < Number(previous.threshold)
      : regression
        ? Number(current.threshold) < Number(previous.threshold)
        : Number(current.threshold) > Number(previous.threshold);
    if (!limitOk || !positionOk) throw new Error(t("{0} 第 {1} 档顺序不满足 Astro 规则。", [field, index + 1]));
  }
  return steps;
}

function parseAdjustment(value: Record<string, unknown>, ratioMode: boolean): AstroScheduledAdjustment | null {
  const raw = value.adjustParams;
  if (inactive(raw)) return null;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new Error(t("adjustParams 必须是对象。"));
  const params = raw as Record<string, unknown>;
  const at = optionalDecimal(params.ts, "adjustParams.ts", true);
  const atMs = at == null ? 0 : Number(at);
  if (at == null || !Number.isSafeInteger(atMs) || atMs <= 0) throw new Error(t("adjustParams.ts 必须是有效的毫秒时间戳。"));
  const entry = optionalDecimal(params.openPosition, "adjustParams.openPosition");
  const exit = optionalDecimal(params.closePosition, "adjustParams.closePosition");
  const min = optionalDecimal(params.minNotional, "adjustParams.minNotional");
  const max = optionalDecimal(params.maxNotional, "adjustParams.maxNotional");
  if (!entry && !exit && !min && !max) throw new Error(t("adjustParams 必须至少包含一项调仓参数。"));
  if (!ratioMode && [entry, exit].some((item) => item != null && Math.abs(Number(item)) > 10)) {
    throw new Error(t("普通 adjustParams 阈值必须在 -10% 到 10% 之间。"));
  }
  if ([min, max].some((item) => item != null && Number(item) < 6)) throw new Error(t("adjustParams 金额必须至少为 6。"));
  if (min && max && maxDecimal(min, max) !== max) throw new Error(t("adjustParams.minNotional 必须不超过 maxNotional。"));
  return {
    at_ms: atMs,
    done: booleanValue(params.done, "adjustParams.done", false),
    entry: entry == null ? null : ratioMode ? entry : shiftDecimal(entry, 2),
    exit: exit == null ? null : ratioMode ? exit : shiftDecimal(exit, 2),
    min_order_notional: min,
    max_order_notional: max,
  };
}

function parseMarketLeg(
  value: Record<string, unknown>,
  type: AstroStrategyType,
  side: "A" | "B",
  nameParts: string[],
): { venue: Venue; symbol: string; kind: AstroPairKind } {
  const kind: AstroPairKind = side === "A"
    ? (type === "SF" || type === "SR" || type === "SS" ? "spot" : "contract")
    : (type === "FS" || type === "SS" ? "spot" : "contract");
  const exchangeField = side === "A" ? "buyEx" : "sellEx";
  const symbolField = side === "A" ? "aMarketSymbol" : "bMarketSymbol";
  const exchange = typeof value[exchangeField] === "string" ? value[exchangeField].trim().toLowerCase() : "";
  const venue = Object.hasOwn(VENUES, exchange) ? VENUES[exchange] : undefined;
  if (!venue) throw new Error(t("{0} 交易所暂不支持导入。", [exchangeField]));
  const explicit = value[symbolField];
  if (!inactive(explicit) && kind === "spot") throw new Error(t("{0} 只能用于合约腿。", [symbolField]));
  const fallback = nameParts[side === "A" ? 0 : 1].replace(/USDT$/i, "");
  const symbol = inactive(explicit) ? fallback : String(explicit).trim().toUpperCase();
  if (!symbol) throw new Error(t("{0} 必须是有效标的。", [symbolField]));
  return { venue, symbol, kind };
}

function parseCardOptions(
  value: Record<string, unknown>,
  type: AstroStrategyType,
): AstroCardOptions {
  const ratioMode = type === "SR" || type === "FR";
  const price = optionalDecimal(value.priceAlert, "priceAlert", true);
  const greater = optionalDecimal(value.greaterPriceAlert, "greaterPriceAlert", ratioMode);
  const less = optionalDecimal(value.lessPriceAlert, "lessPriceAlert", ratioMode);
  const start = optionalDecimal(value.startTime, "startTime");
  const startMs = start == null ? 0 : Number(start);
  if (!Number.isSafeInteger(startMs) || startMs < 0) throw new Error(t("startTime 必须是有效的毫秒时间戳。"));
  return {
    start_time_ms: startMs,
    adjustment: parseAdjustment(value, ratioMode),
    transfer: null,
    disable_hl_reverse_close: false,
    price_alert: price == null ? null : shiftDecimal(price, 2),
    price_alert_only_rise: booleanValue(value.priceAlertOnlyRise, "priceAlertOnlyRise", false),
    greater_price_alert: greater == null ? null : ratioMode ? greater : shiftDecimal(greater, 2),
    less_price_alert: less == null ? null : ratioMode ? less : shiftDecimal(less, 2),
    rate_multiply: "1",
  };
}

export function parseAstroQuickCopy(input: string): AstroStrategyDraft {
  const text = input.trim().replace(/^ASTRO-QUICK-COPY:\s*/i, "")
    .replace(/&#x20;|&#32;|&nbsp;/gi, " ");
  let parsed: unknown;
  try {
    parsed = JSON.parse(text, (_key, item: unknown, context?: { source: string }) => {
      if (typeof item !== "number") return item;
      if (!context) throw new Error("decimal source unavailable");
      return context.source;
    });
  } catch {
    throw new Error(t("无法读取 Astro 配置。请粘贴完整 QUICK-COPY 或 JSON；旧版浏览器请将数字用双引号包裹后导入。"));
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error(t("Astro 配置必须是 JSON 对象。"));
  const value = parsed as Record<string, unknown>;
  const type = typeof value.type === "string" ? value.type.toUpperCase() as AstroStrategyType : undefined;
  if (!type || !STRATEGY_TYPES.has(type)) throw new Error(t("Astro type 必须是 SF、FF、FS、SS、SR 或 FR。"));

  const supportedFields = [
    "type", "name", "buyEx", "sellEx", "openPosition", "closePosition", "positionValueRatio", "regressionValue",
    "maxTradeUSDT", "minNotional", "maxNotional", "leverage", "rateMultiply", "aMarketSymbol", "bMarketSymbol", "id", "status",
    "boostMode", "slowMode", "stepOpen", "stepClose", "startTime", "priceAlert", "priceAlertOnlyRise", "adjustParams",
    "greaterPriceAlert", "lessPriceAlert", "transferShortAtoB", "transferLongBtoA", "disableOpen", "disableClose", "stopLoss",
    "fullToDisableOpen", "abFirst", "preventAutoDelete", "aMaxPos", "bMaxPos", "usdcNoTrade", "spotMarginType", "aSpotMarginType",
    "bSpotMarginType", "aHlDex", "bHlDex", "independentLeverageSide", "independentLeverage",
  ];
  const unsupported = Object.keys(value).filter((field) => !supportedFields.includes(field));
  if (unsupported.length) throw new Error(t("当前无法导入这些 Astro 字段：{0}。", [unsupported.join("、")]));

  const name = typeof value.name === "string" ? value.name.trim().toUpperCase() : "";
  const sourceNameParts = name.split("-").map((part) => part.trim());
  const ratioMode = type === "SR" || type === "FR";
  if (!name || name.length > 128 || sourceNameParts.some((part) => !part)
    || (ratioMode ? sourceNameParts.length !== 2 : sourceNameParts.length !== 1)) {
    throw new Error(t("{0} 名称必须是{1}。", [ratioMode ? "SR/FR" : type, ratioMode ? t("A-B 两个标的") : t("单个标的")]));
  }
  const nameParts = ratioMode ? sourceNameParts : [sourceNameParts[0], sourceNameParts[0]];

  const modeBoost = booleanValue(value.boostMode, "boostMode", false);
  const modeSlow = booleanValue(value.slowMode, "slowMode", false);
  const executionMode: TradingMode = modeBoost && !modeSlow ? "boost" : modeSlow && !modeBoost ? "slow" : "standard";
  const multiplier = value.rateMultiply == null ? "1" : String(value.rateMultiply);
  if (!Object.hasOwn(LEGACY_ASTRO_MULTIPLIER_PLACES, multiplier)) throw new Error(t("未知的 rateMultiply 比值显示倍率。"));

  const status = booleanValue(value.status, "status", true);
  const disableOpen = booleanValue(value.disableOpen, "disableOpen", false);
  const disableClose = booleanValue(value.disableClose, "disableClose", false);
  const fullToDisableOpen = booleanValue(value.fullToDisableOpen, "fullToDisableOpen", false);
  const abFirstRaw = value.abFirst;
  const abFirst: AstroExecutionDraft["ab_first"] = inactive(abFirstRaw) ? null
    : abFirstRaw === "a" ? "long" : abFirstRaw === "b" ? "short" : (() => { throw new Error(t("abFirst 必须是 a、b 或空值。")); })();
  if (fullToDisableOpen && ratioMode) throw new Error(t("SR/FR 不支持 fullToDisableOpen。"));
  if (abFirst && !(type === "SF" || type === "SS")) throw new Error(t("abFirst 仅支持 SF/SS。"));
  if (booleanValue(value.preventAutoDelete, "preventAutoDelete", false)
    || !inactive(value.aMaxPos) || !inactive(value.bMaxPos)) {
    throw new Error(t("preventAutoDelete/aMaxPos/bMaxPos 没有对应的 Hedging 控制字段，不能导入。"));
  }
  if (booleanValue(value.usdcNoTrade, "usdcNoTrade", false)) throw new Error(t("usdcNoTrade 属于 Astro 无交易例外，当前无借币执行路由，不能导入。"));
  for (const field of ["aHlDex", "bHlDex", "independentLeverageSide", "independentLeverage"] as const) {
    if (!inactive(value[field])) throw new Error(t("{0} 当前没有可复用的 Hedging 路由，不能导入。", [field]));
  }
  for (const field of ["spotMarginType", "aSpotMarginType", "bSpotMarginType"] as const) {
    const margin = value[field];
    if (!inactive(margin) && String(margin).toLowerCase() !== "spot") throw new Error(t("{0} 启用了借币/杠杆现货，当前明确不支持借币。", [field]));
  }
  const transferShort = booleanValue(value.transferShortAtoB, "transferShortAtoB", false);
  const transferLong = booleanValue(value.transferLongBtoA, "transferLongBtoA", false);
  if (transferShort || transferLong) {
    if (type !== "FF") throw new Error(t("移仓参数仅支持 FF。"));
    if (transferShort && transferLong) throw new Error(t("transferShortAtoB 与 transferLongBtoA 不能同时启用。"));
  }

  const long = parseMarketLeg(value, type, "A", nameParts);
  const short = parseMarketLeg(value, type, "B", nameParts);
  const maxPosition = decimal(value.maxTradeUSDT, "maxTradeUSDT", true);
  if (Number(maxPosition) < 10) throw new Error(t("maxTradeUSDT 必须至少为 10。"));
  const minOrder = value.minNotional == null ? "12" : decimal(value.minNotional, "minNotional", true);
  const maxOrder = value.maxNotional == null ? "100" : decimal(value.maxNotional, "maxNotional", true);
  if (Number(minOrder) < 6 || Number(maxOrder) < Number(minOrder)) throw new Error(t("minNotional/maxNotional 不满足 Astro 的金额范围。"));
  const leverage = decimal(value.leverage ?? "1", "leverage", true);
  if (!Number.isSafeInteger(Number(leverage))) throw new Error(t("杠杆必须为正整数。"));
  if (long.kind !== "contract" && short.kind !== "contract" && leverage !== "1") throw new Error(t("SS 不支持杠杆配置。"));

  const stopRaw = optionalDecimal(value.stopLoss, "stopLoss");
  const stopLoss = stopRaw == null ? null : ratioMode
    ? (Number(stopRaw) > 0 ? stopRaw : (() => { throw new Error(t("SR/FR stopLoss 必须大于 0。")); })())
    : (Math.abs(Number(stopRaw)) <= 10 ? shiftDecimal(stopRaw, 2) : (() => { throw new Error(t("普通 stopLoss 必须在 -10% 到 10% 之间。")); })());
  const cardOptions = parseCardOptions(value, type);
  const regressionSource = optionalDecimal(value.regressionValue, "regressionValue", true);
  if (!ratioMode && regressionSource != null) throw new Error(t("普通策略的 regressionValue 没有对应的 Hedging 字段，不能导入。"));
  // Decode the source format once; our display and input always use raw A/B units.
  const regression = regressionSource == null ? null : shiftDecimal(regressionSource, -LEGACY_ASTRO_MULTIPLIER_PLACES[multiplier]);
  const open = decimal(value.openPosition, "openPosition");
  const close = decimal(value.closePosition, "closePosition");
  const positionLadderOpen = parseSteps(value, "stepOpen", regressionSource != null, ratioMode);
  const positionLadderClose = parseSteps(value, "stepClose", regressionSource != null, ratioMode);
  if (ratioMode && (positionLadderOpen.length || positionLadderClose.length)) throw new Error(t("SR/FR 不支持 stepOpen/stepClose 梯度。"));
  const positionLadder = positionLadderOpen.length || positionLadderClose.length
    ? { open: positionLadderOpen, close: positionLadderClose } : undefined;
  const common = {
    name,
    long,
    short,
    leverage,
    long_leverage: long.kind === "contract" ? leverage : undefined,
    short_leverage: short.kind === "contract" ? leverage : undefined,
    max_position_notional: maxPosition,
    min_order_notional: minOrder,
    max_order_notional: maxOrder,
    enabled: status,
    disable_open: disableOpen,
    disable_close: disableClose,
    stop_loss: stopLoss,
    full_to_disable_open: fullToDisableOpen,
    ab_first: abFirst,
    execution_mode: executionMode,
    card_options: {
      ...cardOptions,
      transfer: (transferShort ? "short-a-to-b" : transferLong ? "long-b-to-a" : null) as AstroCardOptions["transfer"],
    },
    position_ladder: positionLadder,
  };
  if (ratioMode) {
    ratioComparison(open, close, "lt", `${type} openPosition/closePosition`);
    const positionValue = type === "SR" ? (() => {
      if (value.positionValueRatio != null && !inactive(value.positionValueRatio)
        && decimal(value.positionValueRatio, "positionValueRatio", true) !== "1") {
        throw new Error(t("SR 不支持 positionValueRatio；其价值比例固定为 1。"));
      }
      return "1";
    })() : (() => {
      const imported = value.positionValueRatio == null ? "1" : decimal(value.positionValueRatio, "positionValueRatio", true);
      return Number(imported) >= 0.1 && Number(imported) <= 10 ? imported : "1";
    })();
    const multiplierForBudget = Math.max(1, Number(positionValue), 1 / Number(positionValue));
    if (type === "FR" && Number(maxOrder) + Number.EPSILON < Number(minOrder) * multiplierForBudget) {
      throw new Error(t("FR maxNotional 不足以覆盖 positionValueRatio 的最小金额。"));
    }
    return {
      ...common,
      type,
      entrySpreadBps: null,
      exitSpreadBps: null,
      entryRatio: open,
      exitRatio: close,
      positionValueRatio: positionValue,
      regressionRatio: regression,
    };
  }
  if (value.positionValueRatio != null && !inactive(value.positionValueRatio)) throw new Error(t("普通策略不支持 positionValueRatio。"));
  ratioComparison(open, close, "gt", `${type} openPosition/closePosition`);
  return {
    ...common,
    type,
    entrySpreadBps: shiftDecimal(open, 2),
    exitSpreadBps: shiftDecimal(close, 2),
    entryRatio: null,
    exitRatio: null,
    positionValueRatio: null,
    regressionRatio: null,
  };
}

export function exactAstroMarket(
  leg: Pick<AstroStrategyDraft["long"], "venue" | "symbol"> & { kind?: AstroPairKind },
  items: RegisteredMarketView[],
): RegisteredMarketView {
  const kind = leg.kind ?? "contract";
  const matches = exactCatalogMarkets(leg.symbol, leg.venue, kind, items);
  if (matches.length !== 1) throw new Error(`${leg.symbol} ${matches.length ? t("匹配到多个{0}，请用完整交易品种", [kind === "spot" ? t("现货") : t("合约")]) : t("未找到精确匹配的{0}", [kind === "spot" ? t("现货") : t("合约")])}。`);
  return matches[0];
}
