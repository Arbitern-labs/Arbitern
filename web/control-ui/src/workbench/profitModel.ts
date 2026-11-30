//! 利润页的只读投影（纯函数）：把回合（Episode）读取结果整理成已结算回合、区间累计曲线、按北京时间的每日净收益、
//! 收益构成（价差盈亏 / 手续费 / 资金费）、按价差的贡献与统计指标。
//! 输入为 `/episodes` 的完整读取结果与价差名称查询；输出只用于显示，不是账本，也不参与下单。
//! 净收益沿用 `profit-display` 的同一口径（手续费与资金费各计一次）；缺少账目、计价币或结算时间的回合不补零，
//! 单独计数并在页面上标明未计入。不负责读取数据与绘图。
import type { EpisodeReadView } from "../api/contracts";
import { beijingDay, episodeLegRealized, episodeProfitCurrency, episodeNetProfit, nullableTotal } from "../profit-display";
import { t } from "../i18n";

export type ProfitRange = "7d" | "30d" | "month" | "all";
export const PROFIT_RANGES: Array<[ProfitRange, string]> = [["7d", t("7 天")], ["30d", t("30 天")], ["month", t("本月")], ["all", t("全部")]];

export interface ProfitRound {
  id: string;
  hedging: string;
  name: string;
  markets: [string, string];
  openTime: number;
  closeTime: number;
  day: string;
  net: number;
  trade: number | null;
  fee: number | null;
  funding: number | null;
  /** 两腿开仓名义金额的平均值，分享卡用来算本轮收益率。 */
  notional: number;
}

export interface ProfitLedger {
  /** 选中计价币下、账目完整的已结算回合，按结算时间升序。 */
  rounds: ProfitRound[];
  /** 已结算但账目、计价币或结算时间缺失、无法计入的回合数。 */
  unknown: number;
  /** 尚未结算（进行中 / 结算中）的回合数。 */
  live: number;
  currencies: string[];
}

/** 北京时间某天 00:00 的毫秒时间戳。 */
export const beijingDayStart = (day: string) => Date.parse(`${day}T00:00:00+08:00`);

export function nextDay(day: string): string {
  const d = new Date(`${day}T00:00:00Z`);
  d.setUTCDate(d.getUTCDate() + 1);
  return d.toISOString().slice(0, 10);
}

function addDays(day: string, n: number): string {
  const d = new Date(`${day}T00:00:00Z`);
  d.setUTCDate(d.getUTCDate() + n);
  return d.toISOString().slice(0, 10);
}

export function buildLedger(rows: EpisodeReadView[], currency: string, nameOf: (row: EpisodeReadView) => string): ProfitLedger {
  const unique = new Map<string, EpisodeReadView>();
  for (const row of rows) if (!unique.has(row.episode.id)) unique.set(row.episode.id, row);
  const currencies = new Set<string>();
  const rounds: ProfitRound[] = [];
  let unknown = 0, live = 0;
  for (const row of unique.values()) {
    const quote = episodeProfitCurrency(row);
    if (quote) currencies.add(quote);
    const ep = row.episode;
    if (ep.status !== "closed") { if (quote === currency || quote === null) live += 1; continue; }
    if (quote !== null && quote !== currency) continue;
    const net = quote === null ? null : episodeNetProfit(ep);
    if (net === null || !Number.isFinite(net) || typeof ep.closeTime !== "number" || !Number.isFinite(ep.closeTime)) { unknown += 1; continue; }
    rounds.push({
      id: ep.id, hedging: ep.hedging, name: nameOf(row), markets: [ep.long.market, ep.short.market],
      openTime: ep.openTime, closeTime: ep.closeTime, day: beijingDay(ep.closeTime), net,
      trade: nullableTotal([episodeLegRealized(ep, "long"), episodeLegRealized(ep, "short")]),
      fee: nullableTotal([ep.longFee, ep.shortFee]),
      funding: nullableTotal([ep.longFunding, ep.shortFunding]),
      notional: (ep.longOpenNotional + ep.shortOpenNotional) / 2,
    });
  }
  rounds.sort((a, b) => a.closeTime - b.closeTime);
  return { rounds, unknown, live, currencies: [...currencies].sort() };
}

/** 区间首日（北京时间）；“全部”从第一笔结算开始，没有结算时为今天。 */
export function rangeStartDay(range: ProfitRange, rounds: ProfitRound[], now: number): string {
  const today = beijingDay(now);
  if (range === "7d") return addDays(today, -6);
  if (range === "30d") return addDays(today, -29);
  if (range === "month") return `${today.slice(0, 7)}-01`;
  return rounds[0]?.day ?? today;
}

export interface ProfitAnalysis {
  total: number;
  /** 累计曲线：从区间起点到现在的等距时间格（图表按点序等距排布，等距格才能让横轴与真实时间成比例），
   *  每格的值为该格结束时的累计净收益，rounds 为该格内结算的回合。 */
  curve: Array<{ t: number; v: number; rounds: ProfitRound[] }>;
  /** 时间格宽度（毫秒），能整除一天，所以北京时间每天 00:00 都落在格上。 */
  step: number;
  /** 区间内每天的净收益与回合数（无结算的日子不在表内）。 */
  daily: Map<string, { net: number; count: number }>;
  parts: { trade: number | null; fee: number | null; funding: number | null };
  wins: number;
  losses: number;
  best: ProfitRound | null;
  worst: ProfitRound | null;
  bestDay: { day: string; net: number } | null;
  /** 累计曲线从高点回落的最大幅度（非负）。 */
  drawdown: number;
}

/** 可选的时间格宽度：5 分钟到 1 天，取让点数不超过 800 的最细一档。 */
const STEPS = [300_000, 900_000, 3_600_000, 14_400_000, 86_400_000];

export function analyze(rounds: ProfitRound[], startMs: number, now: number): ProfitAnalysis {
  const step = STEPS.find((s) => (now - startMs) / s <= 800) ?? STEPS[STEPS.length - 1];
  const curve: ProfitAnalysis["curve"] = [];
  for (let t = startMs; t <= now; t += step) curve.push({ t, v: 0, rounds: [] });
  const daily = dailyTotals(rounds);
  let total = 0, peak = 0, drawdown = 0, wins = 0, losses = 0;
  let best: ProfitRound | null = null, worst: ProfitRound | null = null;
  const parts = { trade: 0 as number | null, fee: 0 as number | null, funding: 0 as number | null };
  for (const r of rounds) {
    total += r.net;
    peak = Math.max(peak, total);
    drawdown = Math.max(drawdown, peak - total);
    if (r.net > 0) wins += 1; else if (r.net < 0) losses += 1;
    if (!best || r.net > best.net) best = r;
    if (!worst || r.net < worst.net) worst = r;
    for (const k of ["trade", "fee", "funding"] as const) parts[k] = parts[k] === null || r[k] === null ? null : parts[k]! + r[k]!;
    const cell = curve[Math.min(curve.length - 1, Math.max(0, Math.floor((r.closeTime - startMs) / step)))];
    cell?.rounds.push(r);
  }
  let acc = 0;
  for (const cell of curve) { for (const r of cell.rounds) acc += r.net; cell.v = acc; }
  let bestDay: ProfitAnalysis["bestDay"] = null;
  for (const [day, d] of daily) if (!bestDay || d.net > bestDay.net) bestDay = { day, net: d.net };
  return { total, curve, step, daily, parts, wins, losses, best, worst, bestDay, drawdown };
}

/** 按北京时间的结算日汇总净收益与回合数。 */
export function dailyTotals(rounds: ProfitRound[]): Map<string, { net: number; count: number }> {
  const daily = new Map<string, { net: number; count: number }>();
  for (const r of rounds) {
    const d = daily.get(r.day) ?? { net: 0, count: 0 };
    daily.set(r.day, { net: d.net + r.net, count: d.count + 1 });
  }
  return daily;
}

/** 按价差汇总：净收益从高到低。 */
export function byStrategy(rounds: ProfitRound[]): Array<{ hedging: string; name: string; net: number; count: number }> {
  const out = new Map<string, { hedging: string; name: string; net: number; count: number }>();
  for (const r of rounds) {
    const cur = out.get(r.hedging) ?? { hedging: r.hedging, name: r.name, net: 0, count: 0 };
    cur.net += r.net; cur.count += 1;
    out.set(r.hedging, cur);
  }
  return [...out.values()].sort((a, b) => b.net - a.net);
}

/** 日历热力图的格子：最近 weeks 周（含今天所在周），按列为周、行为周一到周日。 */
export function calendarWeeks(today: string, weeks = 16): string[][] {
  const weekday = (new Date(`${today}T00:00:00Z`).getUTCDay() + 6) % 7;
  let day = addDays(today, -weekday - (weeks - 1) * 7);
  const out: string[][] = [];
  for (let w = 0; w < weeks; w += 1) {
    const week: string[] = [];
    for (let i = 0; i < 7; i += 1, day = nextDay(day)) week.push(day);
    out.push(week);
  }
  return out;
}
