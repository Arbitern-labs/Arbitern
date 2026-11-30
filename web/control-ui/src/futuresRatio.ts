import { t } from "./i18n/index.ts";
/** 比值与回归百分比的展示及输入换算；统一使用原始 A/B 单位，不改写已保存阈值或执行交易。 */

export function ratioToRegressionPercent(ratio: number | string | null | undefined, regression: number | string | null | undefined): number | null {
  const r = Number(ratio);
  const base = Number(regression);
  const denominator = base + r;
  return Number.isFinite(r) && Number.isFinite(base) && base > 0 && r > 0 && denominator > 0
    ? 200 * (base - r) / denominator
    : null;
}

export function regressionPercentToRatio(percent: number | string | null | undefined, regression: number | string | null | undefined): number | null {
  const d = Number(percent);
  const base = Number(regression);
  const denominator = 200 + d;
  return percent != null && String(percent).trim() !== "" && Number.isFinite(d) && d > -200 && d < 200 && Number.isFinite(base) && base > 0 && denominator > 0
    ? base * (200 - d) / denominator
    : null;
}

/** A/B 比值换成中位价差 bps（2(B−A)/(A+B)，ratioFromMidBps 的反函数），让比值卡片与价差卡片共用同一实时中位口径。 */
export function ratioToMidBps(ratio: number | null | undefined): number | null {
  if (ratio == null || !Number.isFinite(ratio) || ratio <= 0) return null;
  return (20_000 * (1 - ratio)) / (1 + ratio);
}

// USD stablecoins may be combined; signals convert by live FX, amounts stay native per leg.
// Mirrors arb_domain::STABLE_QUOTES / position_amount_quote_unit.
const STABLE_QUOTES = ["USDT", "USDC", "USD", "FDUSD", "USD1"];
export const isStableQuote = (quote: string | null | undefined) => !!quote && STABLE_QUOTES.includes(quote.toUpperCase());
export function positionAmountQuoteUnit(long: string | null | undefined, short: string | null | undefined): string | null {
  const a = long?.toUpperCase(), b = short?.toUpperCase();
  if (!a || !b) return null;
  if (a === b) return a;
  return STABLE_QUOTES.includes(a) && STABLE_QUOTES.includes(b) ? t("USD 稳定币（名义）") : null;
}
// Regression and thresholds use raw A/B units; changing display mode preserves the raw strings.
export function ratioInputText(raw: string, regression: string): string {
  if (!regression.trim()) return raw;
  const value = ratioToRegressionPercent(raw, regression);
  return value == null ? "" : value.toFixed(8).replace(/0+$/, "").replace(/\.$/, "");
}

export function ratioInputRaw(value: string, regression: string): string | null {
  if (!value.trim()) return null;
  if (regression.trim()) {
    const raw = regressionPercentToRatio(value, regression);
    return raw == null ? null : String(raw);
  }
  const raw = value.trim();
  return Number.isFinite(Number(raw)) && Number(raw) > 0 ? raw : null;
}
