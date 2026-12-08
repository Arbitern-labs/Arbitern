//! 利润页（工作台顶栏「利润」）：展示有记录的已结算回合形成的利润曲线与拆解。
//! 布局：左栏为区间净收益大字与累计曲线（基线面积 + 每日柱，光标移动时大字回放到该时刻）及其下的回合流水（悬停在曲线上定位、点击价差名打开详情、点击其余位置弹出该回合的分享卡）；
//! 右栏为收益构成瀑布与统计、按北京时间的每日收益日历（点一天筛选流水）与价差贡献榜（点击只看该价差，全页联动）。
//! 数据：挂载时读取全部回合分页（`/episodes`，去重），之后每 30 秒或手动刷新；卸载时取消。读取失败时保留上次结果并标明。
//! 汇总口径见 profitModel：只计已结算回合，按结算时间与北京时间分日，计价币分开；缺数回合单独计数、不补零。
//! 不负责记账、调整利润与下单。
import { useEffect, useMemo, useState } from "react";
import { listEpisodes } from "../api/control-api";
import type { EpisodeCursor, EpisodeReadView, HedgingRecord } from "../api/contracts";
import { beijingDay } from "../profit-display";
import { message, isAbort } from "../hedgingModel";
import { legShort, signedText, type CardView } from "./cardModel";
import { ProfitCurve } from "./ProfitCurve";
import { ShareCardDialog } from "./ShareCard";
import { PROFIT_RANGES, analyze, dailyTotals, beijingDayStart, buildLedger, byStrategy, calendarWeeks, rangeStartDay, type ProfitRange, type ProfitRound } from "./profitModel";
import { t } from "../i18n";
import { usePageVisible } from "../usePageVisible";
import { strategyCoinLabel } from "../strategyMarkets";
import { Sk, SkGroup, SkRows } from "../ui/Skeleton";

const BJ_TIME = new Intl.DateTimeFormat("zh-CN", { timeZone: "Asia/Shanghai", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hour12: false });
const bjTime = (ms: number) => BJ_TIME.format(new Date(ms));
const WEEK_LABELS = [t("一"), "", t("三"), "", t("五"), "", t("日")];

function duration(ms: number): string {
  const m = Math.max(0, Math.round(ms / 60_000));
  if (m < 60) return t("{0} 分", [m]);
  const h = Math.floor(m / 60);
  return h < 48 ? t("{0} 时 {1} 分", [h, m % 60]) : t("{0} 天 {1} 时", [Math.floor(h / 24), h % 24]);
}

const tone = (v: number | null | undefined) => (v == null || v === 0 ? "" : v > 0 ? "up" : "down");

/** 读取全部回合分页；每 30 秒刷新一次（页签隐藏时暂停），手动刷新立即重读。 */
function useEpisodes(refreshKey: number) {
  const [rows, setRows] = useState<EpisodeReadView[] | null>(null);
  const [updatedAt, setUpdatedAt] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    let timer = 0;
    const load = async () => {
      setLoading(true);
      try {
        const all = new Map<string, EpisodeReadView>();
        let cursor: EpisodeCursor | undefined;
        do {
          const page = await listEpisodes({ limit: 200, cursor }, controller.signal);
          for (const item of page.items) all.set(item.episode.id, item);
          cursor = page.cursor ?? undefined;
        } while (cursor);
        setRows([...all.values()]); setUpdatedAt(Date.now()); setError(null);
      } catch (cause) {
        if (isAbort(cause)) return;
        setError(message(cause, t("利润读取失败")));
      }
      if (controller.signal.aborted) return;
      setLoading(false);
      timer = window.setTimeout(() => void load(), 30_000);
    };
    void load();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [refreshKey, visible]);
  return { rows, updatedAt, error, loading };
}

export function ProfitPage({ theme, records, views, onOpen }: {
  theme: "dark" | "light";
  records: HedgingRecord[];
  views: Map<string, CardView>;
  onOpen: (hedgingId: string) => void;
}) {
  const [refreshKey, setRefreshKey] = useState(0);
  const { rows, updatedAt, error, loading } = useEpisodes(refreshKey);
  const [range, setRange] = useState<ProfitRange>("all");
  const [currency, setCurrency] = useState("USDT");
  const [focus, setFocus] = useState<string | null>(null);
  const [day, setDay] = useState<string | null>(null);
  const [hoverT, setHoverT] = useState<number | null>(null);
  const [rowT, setRowT] = useState<number | null>(null);
  const [share, setShare] = useState<ProfitRound | null>(null);
  const now = updatedAt ?? Date.now();
  const today = beijingDay(now);
  const known = useMemo(() => new Set(records.map((r) => r.hedging.id)), [records]);

  // 卡片已删除时按回合自身两腿回退命名，与卡片默认名同一口径
  const nameOf = (row: EpisodeReadView) => views.get(row.episode.hedging)?.name
    ?? strategyCoinLabel(row.longPair?.base || row.episode.long.pair, row.shortPair?.base || row.episode.short.pair);
  const ledger = useMemo(() => buildLedger(rows ?? [], currency, nameOf), [rows, currency, views]); // eslint-disable-line react-hooks/exhaustive-deps
  const currencies = ledger.currencies.length ? ledger.currencies : ["USDT"];
  useEffect(() => { if (rows && !ledger.currencies.includes(currency) && ledger.currencies.length) setCurrency(ledger.currencies[0]); }, [rows, ledger.currencies, currency]);

  const scoped = useMemo(() => (focus ? ledger.rounds.filter((r) => r.hedging === focus) : ledger.rounds), [ledger.rounds, focus]);
  const startDay = rangeStartDay(range, scoped, now);
  const startMs = beijingDayStart(startDay);
  const inRange = useMemo(() => scoped.filter((r) => r.day >= startDay && r.day <= today), [scoped, startDay, today]);
  const a = useMemo(() => analyze(inRange, startMs, now), [inRange, startMs, now]);
  const dailyList = useMemo(() => [...a.daily.entries()].map(([d, v]) => ({ day: d, net: v.net })).sort((x, y) => (x.day < y.day ? -1 : 1)), [a.daily]);
  const allDaily = useMemo(() => dailyTotals(scoped), [scoped]);
  const ranking = useMemo(() => byStrategy(ledger.rounds.filter((r) => r.day >= startDay && r.day <= today)), [ledger.rounds, startDay, today]);
  const digits = Math.max(...[a.total, ...dailyList.map((d) => d.net)].map((v) => Math.abs(v)), 0) >= 10 ? 2 : 4;
  const amt = (v: number | null | undefined) => signedText(v, digits);

  // 光标回放：取不晚于光标时刻的最后一个曲线点
  // 回合流水悬停时同样回放到该回合的结算时刻
  const scrubT = hoverT ?? rowT;
  const scrub = scrubT == null ? null : [...a.curve].reverse().find((p) => p.t <= scrubT) ?? null;
  const shown = scrub ? scrub.v : a.total;
  const todayNet = allDaily.get(today)?.net ?? 0;

  const list = useMemo(() => (day ? inRange.filter((r) => r.day === day) : inRange).slice().reverse(), [inRange, day]);
  const weeks = useMemo(() => calendarWeeks(today), [today]);
  const maxAbs = Math.max(...[...allDaily.values()].map((d) => Math.abs(d.net)), 1e-12);
  const rankMax = Math.max(...ranking.map((s) => Math.abs(s.net)), 1e-12);
  const focusName = focus ? ranking.find((s) => s.hedging === focus)?.name ?? ledger.rounds.find((r) => r.hedging === focus)?.name ?? t("该价差") : null;

  // 收益构成瀑布：价差盈亏 → 手续费 → 资金费 → 净收益，每段从上一段终点起画
  const steps = [[t("价差盈亏"), a.parts.trade], [t("手续费"), a.parts.fee], [t("资金费"), a.parts.funding]] as const;
  let run = 0;
  const fall = steps.map(([k, v]) => { const from = run; run += v ?? 0; return { k, v, from, to: run }; });
  const lo = Math.min(0, ...fall.flatMap((f) => [f.from, f.to]), a.total), hi = Math.max(0, ...fall.flatMap((f) => [f.from, f.to]), a.total);
  const span = hi - lo || 1;
  const pos = (v: number) => `${((v - lo) / span) * 100}%`;
  const bar = (from: number, to: number) => ({ left: pos(Math.min(from, to)), width: `max(2px, ${(Math.abs(to - from) / span) * 100}%)` });

  const winRate = a.wins + a.losses ? Math.round((a.wins / (a.wins + a.losses)) * 100) : null;

  return (
    <div className="wbp" data-theme={theme} style={{ display: "contents" }}>
      <main className="pf" aria-label={t("利润")}>
        <header className="pf-bar">
          <h2>{t("利润")}</h2>
          <div className="seg" role="group" aria-label={t("区间")}>{PROFIT_RANGES.map(([k, l]) => <button key={k} type="button" className={range === k ? "on" : ""} aria-pressed={range === k} onClick={() => { setRange(k); setDay(null); }}>{l}</button>)}</div>
          {currencies.length > 1 ? <div className="seg" role="group" aria-label={t("计价币")}>{currencies.map((c) => <button key={c} type="button" className={currency === c ? "on" : ""} aria-pressed={currency === c} onClick={() => { setCurrency(c); setFocus(null); setDay(null); }}>{c}</button>)}</div> : null}
          {focusName ? <button type="button" className="pf-tag" onClick={() => setFocus(null)} title={t("取消只看该价差")}>{t("只看")} {focusName} <span aria-hidden="true">×</span></button> : null}
          {day ? <button type="button" className="pf-tag" onClick={() => setDay(null)} title={t("取消按日筛选")}>{day.slice(5).replace("-", "/")}  {t("的回合")} <span aria-hidden="true">×</span></button> : null}
          <span className="pf-bar-right">
            {error ? <span className="down" title={error}>{t("读取失败，显示上次结果")}</span> : null}
            {updatedAt ? <span className="pf-dim">{t("更新于 {0}", [bjTime(updatedAt)])}</span> : <Sk w={110} h={10} />}
            <button type="button" className="btn ghost" disabled={loading} aria-busy={loading} onClick={() => setRefreshKey((n) => n + 1)}>{t("刷新")}</button>
          </span>
        </header>

        {!rows ? error ? <div className="pf-empty"><b>{t("利润读取失败")}</b><span>{error}</span></div> : <>
          <SkGroup label={t("正在读取回合记录")} className="pf-col">
            <section className="pf-card pf-hero"><Sk w={90} h={10} /><Sk w={180} h={30} style={{ margin: "10px 0 8px" }} /><Sk w={220} h={10} /><div className="pf-chart"><Sk w="100%" h="100%" r={6} style={{ position: "absolute", inset: 0 }} /></div></section>
            <section className="pf-card pf-rounds"><Sk w={80} h={10} /><SkRows rows={6} cols={[16, 14, 26, 8, 10, 10]} /></section>
          </SkGroup>
          <SkGroup className="pf-col pf-aside"><section className="pf-card pf-side"><Sk w={80} h={10} /><SkRows rows={5} cols={[40, 30]} rowH={30} /><Sk w="100%" h={160} r={6} /></section></SkGroup>
        </> : <>
          <div className="pf-col">
          <section className="pf-card pf-hero" aria-label={t("累计利润")}>
            <div className="pf-hero-head">
              <div>
                <div className="pf-label">{rowT != null && hoverT == null ? t("结算于 {0}", [bjTime(rowT)]) : scrub ? t("截至 {0}", [bjTime(Math.min(scrub.t + a.step, now))]) : t("{0}净收益", [PROFIT_RANGES.find(([k]) => k === range)?.[1]])}{focusName ? ` · ${focusName}` : ""}</div>
                <div className={`pf-big num ${tone(shown)}`}>{amt(shown)}<small>{currency}</small></div>
                <div className="pf-sub">
                  {scrub?.rounds.length ? scrub.rounds.map((r) => <span key={r.id}>{t("结算")} {r.name} <b className={`num ${tone(r.net)}`}>{amt(r.net)}</b></span>)
                    : <><span>{t("今日")} <b className={`num ${tone(todayNet)}`}>{amt(todayNet)}</b></span><span>{inRange.length}  {t("个回合")}</span>{ledger.live ? <span>{ledger.live}  {t("个进行中未计入")}</span> : null}</>}
                </div>
              </div>
              {ledger.unknown ? <span className="pf-warn" title={t("这些回合缺少账目、计价币或结算时间，未计入曲线与合计")}>{ledger.unknown}  {t("个回合缺数未计入")}</span> : null}
            </div>
            {inRange.length ? <ProfitCurve curve={a.curve} daily={dailyList} digits={digits} focusT={rowT} onHover={setHoverT} />
              : <div className="pf-chart pf-chart-empty">{t("这个区间没有结算回合")}{range !== "all" && scoped.length ? <button type="button" className="btn ghost" onClick={() => setRange("all")}>{t("看全部")}</button> : null}</div>}
          </section>

          <section className="pf-card pf-rounds" aria-label={t("回合流水")}>
            <div className="pf-label">{t("回合流水")} <span className="pf-dim">{list.length}  {t("条 · 悬停在曲线上定位，点一行生成分享图")}</span></div>
            {list.length ? <div className="pf-table-wrap"><table className="pf-table">
              <thead><tr><th>{t("结算时间")}</th><th>{t("价差")}</th><th>{t("两腿")}</th><th className="r">{t("持有")}</th><th className="r">{t("价差盈亏")}</th><th className="r">{t("手续费")}</th><th className="r">{t("资金费")}</th><th className="r">{t("净收益")}</th></tr></thead>
              <tbody>{list.map((r: ProfitRound) => <tr key={r.id} className="pf-row" title={t("生成分享图")} onClick={() => setShare(r)} onMouseEnter={() => setRowT(r.closeTime)} onMouseLeave={() => setRowT(null)}>
                <td className="num">{bjTime(r.closeTime)}</td>
                <td>{known.has(r.hedging) ? <button type="button" className="pf-link" onClick={(e) => { e.stopPropagation(); onOpen(r.hedging); }} title={t("打开该价差详情")}>{r.name}</button> : <span title={t("该价差已删除")}>{r.name}</span>}</td>
                <td className="pf-legs">{legShort(r.markets[0])} <span aria-hidden="true">⇄</span> {legShort(r.markets[1])}</td>
                <td className="r num">{duration(r.closeTime - r.openTime)}</td>
                <td className={`r num ${tone(r.trade)}`}>{r.trade == null ? t("缺数") : amt(r.trade)}</td>
                <td className={`r num ${tone(r.fee)}`}>{r.fee == null ? t("缺数") : amt(r.fee)}</td>
                <td className={`r num ${tone(r.funding)}`}>{r.funding == null ? t("缺数") : amt(r.funding)}</td>
                <td className={`r num pf-net ${tone(r.net)}`}>{amt(r.net)}</td>
              </tr>)}</tbody>
            </table></div> : <div className="pf-dim pf-pad">{t("没有符合条件的回合")}</div>}
            <small className="pf-foot">{t("净收益 = 价差盈亏 + 手续费 + 资金费（支出为负）。只计已结算回合，按结算时间归入北京时间的日期；进行中的回合在卡片与详情里看暂计。")}</small>
          </section>
          </div>
          <div className="pf-col pf-aside">
          <section className="pf-card pf-side" aria-label={t("收益构成")}>
            <div className="pf-label">{t("收益构成")}</div>
            <div className="pf-fall">
              {fall.map((f) => <div key={f.k} className="pf-fall-row"><span>{f.k}</span>
                <div className="pf-fall-track"><i className="pf-zero" style={{ left: pos(0) }} />{f.v == null ? null : <b className={tone(f.v)} style={bar(f.from, f.to)} />}</div>
                <span className={`num ${tone(f.v)}`}>{f.v == null ? t("缺数") : amt(f.v)}</span></div>)}
              <div className="pf-fall-row total"><span>{t("净收益")}</span>
                <div className="pf-fall-track"><i className="pf-zero" style={{ left: pos(0) }} /><b className={tone(a.total)} style={bar(0, a.total)} /></div>
                <span className={`num ${tone(a.total)}`}>{amt(a.total)}</span></div>
            </div>
            <dl className="pf-stats">
              <div><dt>{t("胜率")}</dt><dd className="num">{winRate == null ? "--" : `${winRate}%`}<small>{a.wins}  {t("盈 /")} {a.losses}  {t("亏")}</small></dd></div>
              <div><dt>{t("单回合均值")}</dt><dd className={`num ${tone(inRange.length ? a.total / inRange.length : null)}`}>{inRange.length ? amt(a.total / inRange.length) : "--"}</dd></div>
              <div><dt>{t("最佳单日")}</dt><dd className={`num ${tone(a.bestDay?.net)}`}>{a.bestDay ? amt(a.bestDay.net) : "--"}<small>{a.bestDay?.day.slice(5).replace("-", "/") ?? ""}</small></dd></div>
              <div><dt>{t("最大回撤")}</dt><dd className={`num ${a.drawdown > 0 ? "down" : ""}`}>{inRange.length ? (a.drawdown > 0 ? `−${a.drawdown.toFixed(digits)}` : "0") : "--"}</dd></div>
              <div><dt>{t("最好回合")}</dt><dd className={`num ${tone(a.best?.net)}`}>{a.best ? amt(a.best.net) : "--"}<small>{a.best?.name ?? ""}</small></dd></div>
              <div><dt>{t("最差回合")}</dt><dd className={`num ${tone(a.worst?.net)}`}>{a.worst ? amt(a.worst.net) : "--"}<small>{a.worst?.name ?? ""}</small></dd></div>
            </dl>
          </section>

          <section className="pf-card pf-cal" aria-label={t("每日收益日历")}>
            <div className="pf-label">{t("每日收益")} <span className="pf-dim">{t("北京时间 · 点一天只看当天回合")}</span></div>
            <div className="pf-cal-body">
              <div className="pf-cal-week">{WEEK_LABELS.map((w, i) => <span key={i}>{w}</span>)}</div>
              <div className="pf-cal-grid" style={{ gridTemplateColumns: `repeat(${weeks.length}, var(--cell))` }}>
                {weeks.map((week, wi) => week.map((d, di) => {
                  const v = allDaily.get(d);
                  const future = d > today, outside = d < startDay;
                  const level = v ? 0.22 + 0.78 * Math.sqrt(Math.abs(v.net) / maxAbs) : 0;
                  return <button key={d} type="button" disabled={future || !v}
                    className={`pf-cell ${v ? (v.net >= 0 ? "g" : "l") : ""} ${outside ? "out" : ""} ${day === d ? "on" : ""} ${d === today ? "today" : ""}`}
                    style={{ gridColumn: wi + 1, gridRow: di + 1, ["--lv" as string]: `${Math.round(level * 100)}%` }}
                    title={future ? "" : `${d}${v ? t("\n{0} {1} · {2} 个回合", [amt(v.net), currency, v.count]) : t("\n没有结算")}`}
                    onClick={() => { if (outside) setRange("all"); setDay(day === d ? null : d); }} />;
                }))}
              </div>
            </div>
            <div className="pf-cal-legend"><span>{t("亏")}</span><i className="l" style={{ ["--lv" as string]: "100%" }} /><i className="l" style={{ ["--lv" as string]: "45%" }} /><i /><i className="g" style={{ ["--lv" as string]: "45%" }} /><i className="g" style={{ ["--lv" as string]: "100%" }} /><span>{t("盈")}</span></div>
          </section>

          <section className="pf-card pf-rank" aria-label={t("价差贡献")}>
            <div className="pf-label">{t("价差贡献")} <span className="pf-dim">{t("点一行只看该价差")}</span></div>
            {ranking.length ? <div className="pf-rank-list">{ranking.map((s) => {
              const w = (Math.abs(s.net) / rankMax) * 50;
              return <button key={s.hedging} type="button" className={`pf-rank-row ${focus === s.hedging ? "on" : ""} ${focus && focus !== s.hedging ? "dim" : ""}`} onClick={() => { setFocus(focus === s.hedging ? null : s.hedging); setDay(null); }}>
                <span className="pf-rank-name" title={s.name}>{s.name}<small>{s.count}  {t("回合")}</small></span>
                <span className="pf-rank-track"><i className="pf-zero" style={{ left: "50%" }} /><b className={tone(s.net)} style={s.net >= 0 ? { left: "50%", width: `${w}%` } : { left: `${50 - w}%`, width: `${w}%` }} /></span>
                <span className={`num ${tone(s.net)}`}>{amt(s.net)}</span>
              </button>;
            })}</div> : <div className="pf-dim pf-pad">{t("这个区间没有结算回合")}</div>}
          </section>

          </div>
        </>}
      </main>
      {share ? <ShareCardDialog theme={theme} round={share} currency={currency} onClose={() => setShare(null)} /> : null}
    </div>
  );
}
