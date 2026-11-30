// Read-only Episode profit projection; missing facts remain unknown and never become zero.
import type { EpisodeAccounting, EpisodeReadView } from "./api/contracts";
import { isStableQuote, positionAmountQuoteUnit } from "./futuresRatio";
import { t } from "./i18n/index.ts";

export function nullableTotal(values: Array<number | null>): number | null {
  return values.every((value): value is number => value !== null)
    ? values.reduce((total, value) => total + value, 0)
    : null;
}

export function formatEpisodeAmount(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value)) return t("缺数");
  return `${value > 0 ? "+" : ""}${value.toLocaleString("en-US", { maximumFractionDigits: 8 })}`;
}

export function episodeLegRealized(episode: EpisodeAccounting, side: "long" | "short"): number | null {
  return nullableTotal([
    episode[`${side}CashFlow`],
    episode[`${side}BasisNotional`],
  ]);
}

// Open-position cards include current unrealized PnL; settled views keep the same accounting sum.
export function episodeNetProfit(episode: EpisodeAccounting, unrealizedPnl: number | null = 0): number | null {
  return nullableTotal([
    episodeLegRealized(episode, "long"),
    episodeLegRealized(episode, "short"),
    episode.longFee,
    episode.shortFee,
    episode.longFunding,
    episode.shortFunding,
    unrealizedPnl,
  ]);
}

const BEIJING_DAY = new Intl.DateTimeFormat("en-CA", {
  timeZone: "Asia/Shanghai",
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
});

export function beijingDay(timestamp: number): string {
  return BEIJING_DAY.format(new Date(timestamp));
}

export function episodeCurrency(row: EpisodeReadView): string | null {
  if (row.quoteAsset !== undefined) return row.quoteAsset;
  return positionAmountQuoteUnit(row.longPair?.quote, row.shortPair?.quote);
}

/** 利润汇总口径：两腿是不同 USD 稳定币（如 USDT/USDC）时按 1:1 名义计入 USDT 合计。 */
export function episodeProfitCurrency(row: EpisodeReadView): string | null {
  const long = row.longPair?.quote?.toUpperCase(), short = row.shortPair?.quote?.toUpperCase();
  if (long && short && long !== short && isStableQuote(long) && isStableQuote(short)) return "USDT";
  return episodeCurrency(row);
}

export function summarizeProfit(
  rows: EpisodeReadView[],
  currency: string,
  mode: "month" | "all",
  now: number,
): { today: number | null; total: number | null; points: Array<{ day: string; value: number | null }> } {
  const unique = new Map<string, EpisodeReadView>();
  for (const row of rows) {
    if (!unique.has(row.episode.id)) unique.set(row.episode.id, row);
  }

  const closed = [...unique.values()].filter((row) => row.episode.status === "closed");
  const today = beijingDay(now);
  const monthStart = `${today.slice(0, 7)}-01`;
  const candidates = closed.filter((row) => {
    const quote = episodeProfitCurrency(row);
    return quote === currency || quote === null;
  });
  const dayValues = new Map<string, number | null>();
  let unplacedUnknown = false;

  for (const row of candidates) {
    const closeTime = row.episode.closeTime;
    if (typeof closeTime !== "number" || !Number.isFinite(closeTime)) {
      unplacedUnknown = true;
      continue;
    }
    const day = beijingDay(closeTime);
    if (day > today || (mode === "month" && day < monthStart)) continue;
    const value = episodeProfitCurrency(row) === currency ? episodeNetProfit(row.episode) : null;
    const next = dayValues.has(day)
      ? dayValues.get(day) === null || value === null
        ? null
        : (dayValues.get(day) ?? 0) + value
      : value;
    dayValues.set(day, next !== null && Number.isFinite(next) ? next : null);
  }

  const firstDay = mode === "month"
    ? monthStart
    : [...dayValues.keys()].sort()[0];
  const points: Array<{ day: string; value: number | null }> = [];
  if (firstDay !== undefined) {
    let cumulative: number | null = 0;
    for (let day = firstDay; day <= today; day = nextDay(day)) {
      const daily = unplacedUnknown ? null : dayValues.get(day);
      cumulative = cumulative === null || daily === null
        ? null
        : cumulative + (daily ?? 0);
      points.push({ day, value: cumulative });
    }
  } else if (mode === "all") {
    points.push({ day: today, value: unplacedUnknown ? null : 0 });
  }

  let total: number | null = unplacedUnknown ? null : 0;
  for (const value of dayValues.values()) {
    total = total === null || value === null ? null : total + value;
  }

  const todayValue = dayValues.get(today);
  return {
    today: unplacedUnknown ? null : todayValue === undefined ? 0 : todayValue,
    total,
    points,
  };
}

function nextDay(day: string): string {
  const date = new Date(`${day}T00:00:00Z`);
  date.setUTCDate(date.getUTCDate() + 1);
  return date.toISOString().slice(0, 10);
}
