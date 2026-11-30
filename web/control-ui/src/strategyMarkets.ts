/** 策略币种解析、实际两腿标签与目录精确匹配；共用连字符格式与已保存映射，不修改交易身份或创建账户。 */
import type { CoinNameMapping, HedgingRecord, RegisteredMarketView, Venue } from "./api/contracts";
import { t } from "./i18n/index.ts";

export const STRATEGY_COIN_FORMAT_ERROR = t("请输入单个币种或 XAU - CL 格式，不支持 / 分隔。");

export function strategyCoinSymbols(input: string): [string, string] | null {
  const text = input.trim().toUpperCase();
  if (text.includes("/")) return null;
  // 完整原生品种的内部连字符保留，两腿之间使用带空格的连字符。
  const symbols = text.split(/\s+-\s+/.test(text) ? /\s+-\s+/ : /\s*-\s*/);
  if (symbols.length > 2 || symbols.some((symbol) => !symbol || /\s/.test(symbol))) return null;
  return [symbols[0], symbols[1] ?? symbols[0]];
}

export function strategyCoinLabel(long: string, short: string): string {
  return long && short && long !== short ? `${long} - ${short}` : long || short;
}

export function hedgingCoinLabel(record: HedgingRecord): string {
  return strategyCoinLabel(
    record.long.pair?.base || record.hedging.long.pair,
    record.short.pair?.base || record.hedging.short.pair,
  );
}

export function exactCatalogMarkets(symbol: string, venue: Venue, kind: "spot" | "contract", items: RegisteredMarketView[]): RegisteredMarketView[] {
  const key = symbol.trim().toUpperCase();
  const candidates = items.filter((item) => item.venue === venue && item.kind === kind);
  const native = candidates.filter((item) => item.instrument.toUpperCase() === key);
  return native.length ? native : candidates.filter((item) => item.base_asset?.toUpperCase() === key);
}

export function resolveStrategyMarket(symbol: string, venue: Venue, kind: "spot" | "contract", items: RegisteredMarketView[]): RegisteredMarketView {
  let matches = exactCatalogMarkets(symbol, venue, kind, items);
  // 同基础币默认选 USDT，其次 USDC；同计价币有多个产品时不猜合约身份。
  for (const quote of ["USDT", "USDC"]) {
    const preferred = matches.filter((item) => item.quote_asset?.toUpperCase() === quote);
    if (preferred.length) { matches = preferred; break; }
  }
  if (matches.length !== 1) throw new Error(matches.length
    ? t("{0} 对应多个产品，请在币种中填写完整品种（两腿用空格加 - 分隔）。", [symbol])
    : t("未找到 {0} 对应的{1}。", [symbol, kind === "spot" ? t("现货") : t("期货")]));
  return matches[0];
}

export function mappedStrategySymbol(symbol: string, venue: Venue, kind: "spot" | "contract", mappings: CoinNameMapping[]): string {
  return mappings.find((mapping) => mapping.venue === venue && mapping.kind === kind
    && mapping.unified_name.toUpperCase() === symbol.trim().toUpperCase())?.original_name ?? symbol;
}

/** 用户为该品种配置的统一币名；没有映射时为 null。 */
export function mappedCoinName(pair: RegisteredMarketView, mappings: CoinNameMapping[]): string | null {
  return mappings.find((mapping) => mapping.venue === pair.venue && mapping.kind === pair.kind
    && mapping.original_name.toUpperCase() === pair.instrument.toUpperCase())?.unified_name || null;
}

export function strategyCoinName(pair: RegisteredMarketView, mappings: CoinNameMapping[]): string {
  return mappedCoinName(pair, mappings) || pair.base_asset || pair.instrument;
}
