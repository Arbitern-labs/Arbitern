import { useEffect, useMemo, useState } from "react";
import { ControlApiError, getMinuteCandles, getSpreadHistory } from "./api/control-api";
import type {
  OpportunityView,
  MinuteCandlesResponse,
  SpreadDirection,
  SpreadHistoryPeriod,
  SpreadHistoryResponse,
  SpreadHistorySource,
} from "./api/contracts";
import { Button } from "@/components/ui/button";
import { SpreadLineChart, spreadSeries } from "./charts/SpreadLineChart";
import { HISTORY_REFRESH_MS, historyWindow, historyRefreshWindow, mergeHistory, readHistoryCache, writeHistoryCache } from "./spreadHistoryCache";
import { t } from "./i18n";

interface TimestampedPoint {
  timestamp: number;
}

interface ChartDataPoint extends TimestampedPoint {
  value: number;
}

const VENUE_LABELS: Record<OpportunityView["a_leg"]["venue"], string> = {
  binance: "Binance",
  okx: "OKX",
  bybit: "Bybit",
  bitget: "Bitget",
  gate: "Gate",
  gate_cross_ex: "Gate CrossEx",
  hyperliquid: "Hyperliquid",
  aster: "Aster",
  kraken: "Kraken",
};

const MARKET_LABELS: Record<OpportunityView["a_leg"]["market_type"], string> = {
  spot: t("现货"),
  cross_margin: t("全仓杠杆"),
  swap: t("永续合约"),
  futures: t("期货"),
  usdm_futures: t("U 本位合约"),
  stock: t("股票合约"),
  cross_ex_futures: t("CrossEx 合约"),
  cross_ex_spot: t("CrossEx 现货"),
};

function opportunityLegLabel(marker: "A" | "B", leg: OpportunityView["a_leg"]): string {
  return `${marker} ${VENUE_LABELS[leg.venue]} ${MARKET_LABELS[leg.market_type]} ${leg.instrument}`;
}

function formatNumber(value: number): string {
  const fractionDigits = Math.abs(value) >= 100 ? 2 : Math.abs(value) >= 1 ? 4 : 8;
  return value.toLocaleString("zh-CN", { maximumFractionDigits: fractionDigits });
}

function formatPercent(value: number): string {
  return `${value >= 0 ? "+" : ""}${value.toLocaleString("zh-CN", { maximumFractionDigits: 4 })}%`;
}

function formatTime(timestamp: number): string {
  return new Date(timestamp).toLocaleTimeString("zh-CN", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  });
}

function ChartTimeRange({
  points,
  label,
}: {
  points: readonly TimestampedPoint[];
  label: string;
}) {
  if (points.length === 0) return null;
  return (
    <div className="opportunity-chart__time-range" aria-label={t("曲线时间范围")}>
      <time dateTime={new Date(points[0].timestamp).toISOString()}>{formatTime(points[0].timestamp)}</time>
      <span>{label}</span>
      <time dateTime={new Date(points.at(-1)!.timestamp).toISOString()}>{formatTime(points.at(-1)!.timestamp)}</time>
    </div>
  );
}

export function OpportunityCharts({
  watch,
}: {
  watch: OpportunityView;
}) {
  const firstLabel = opportunityLegLabel("A", watch.a_leg);
  const secondLabel = opportunityLegLabel("B", watch.b_leg);
  const initialDirection: SpreadDirection = watch.direction === "long_a_short_b"
    ? "buy_first_sell_second"
    : "sell_first_buy_second";

  return (
    <div className="opportunity-charts opportunity-charts--history-only">
      <SpreadHistoryChart
        source="opportunity"
        id={watch.id}
        configurationKey={`${watch.a_leg.venue}:${watch.a_leg.market_type}:${watch.a_leg.instrument}|${watch.b_leg.venue}:${watch.b_leg.market_type}:${watch.b_leg.instrument}`}
        firstLabel={firstLabel}
        secondLabel={secondLabel}
        initialDirection={initialDirection}
        allowDirectionSwitch
      />
    </div>
  );
}

const PERIODS: Array<{ value: SpreadHistoryPeriod; label: string }> = [
  { value: "1m", label: t("1分") },
  { value: "5m", label: t("5分") },
  { value: "15m", label: t("15分") },
  { value: "30m", label: t("30分") },
  { value: "1h", label: t("1小时") },
  { value: "4h", label: t("4小时") },
  { value: "12h", label: t("12小时") },
  { value: "1d", label: t("1天") },
];

const HISTORY_RANGES = [
  { hours: 6, label: t("最近 6 小时") },
  { hours: 24, label: t("最近 24 小时") },
  { hours: 168, label: t("最近 7 天") },
  { hours: 720, label: t("最近 30 天") },
];
const MAX_CHART_POINTS = 1500;

export function SpreadHistoryChart({
  source,
  id,
  configurationKey,
  firstLabel,
  secondLabel,
  initialDirection,
  allowDirectionSwitch = false,
  paused = false,
  minuteLegs,
}: {
  source: SpreadHistorySource;
  id: string;
  configurationKey: string;
  firstLabel: string;
  secondLabel: string;
  initialDirection: SpreadDirection;
  allowDirectionSwitch?: boolean;
  paused?: boolean;
  minuteLegs?: readonly [{ market: string; pair: string }, { market: string; pair: string }];
}) {
  const [period, setPeriod] = useState<SpreadHistoryPeriod>("5m");
  const [rangeHours, setRangeHours] = useState(6);
  const [direction, setDirection] = useState<SpreadDirection>(initialDirection);
  const historyKey = JSON.stringify([source, id, configurationKey, period, rangeHours, paused]);
  const [historyState, setHistoryState] = useState<{ key: string; value: SpreadHistoryResponse | null }>(() => ({
    key: historyKey, value: paused ? null : readHistoryCache(historyKey)?.history ?? null,
  }));
  const history = historyState.key === historyKey ? historyState.value : null;
  const [error, setError] = useState<string | null>(null);
  const minuteRequest = useMemo(() => {
    if (!paused || !minuteLegs) return null;
    const to = Math.floor(Date.now() / 60_000) * 60_000;
    return { key: `${id}|${configurationKey}`, legs: minuteLegs, from: to - 86_400_000, to };
  }, [paused, id, configurationKey, minuteLegs?.[0].market, minuteLegs?.[0].pair, minuteLegs?.[1].market, minuteLegs?.[1].pair]);
  const [minuteSnapshot, setMinuteSnapshot] = useState<{
    request: typeof minuteRequest; first: MinuteCandlesResponse | null; second: MinuteCandlesResponse | null; error: string;
  } | null>(null);
  const minutes = minuteSnapshot?.request === minuteRequest ? minuteSnapshot : null;
  const minuteCandles = useMemo(() => minuteRequest
    ? { first: minutes?.first?.candles ?? [], second: minutes?.second?.candles ?? [] }
    : undefined, [minuteRequest, minutes?.first?.candles, minutes?.second?.candles]);

  useEffect(() => {
    if (!minuteRequest) return;
    const controller = new AbortController();
    // StrictMode may discard the first mount; only the surviving view starts its two reads.
    const timer = window.setTimeout(() => {
      void Promise.allSettled(minuteRequest.legs.map((leg) => getMinuteCandles(
        leg.market, leg.pair, minuteRequest.from, minuteRequest.to, controller.signal,
      ))).then(([first, second]) => {
        if (controller.signal.aborted) return;
        setMinuteSnapshot({ request: minuteRequest,
          first: first.status === "fulfilled" ? first.value : null,
          second: second.status === "fulfilled" ? second.value : null,
          error: [first.status === "rejected" ? t("A 分钟历史读取失败") : "", second.status === "rejected" ? t("B 分钟历史读取失败") : ""].filter(Boolean).join("；"),
        });
      });
    }, 0);
    return () => { window.clearTimeout(timer); controller.abort(); };
  }, [minuteRequest]);

  useEffect(() => {
    // Keep the chosen history direction stable when live quotes change their preferred side.
    setDirection(initialDirection);
  }, [configurationKey, id]);

  useEffect(() => {
    let disposed = false;
    let activeController: AbortController | null = null;
    let timer: number | undefined;
    const cached = paused ? undefined : readHistoryCache(historyKey);
    setHistoryState({ key: historyKey, value: cached?.history ?? null });
    setError(null);

    const refresh = async () => {
      if (disposed) return;
      const previous = paused ? undefined : readHistoryCache(historyKey);
      const now = Date.now();
      const windowRange = minuteRequest ?? historyWindow(now, rangeHours * 3_600_000, PERIOD_MILLISECONDS[period]);
      const requestRange = historyRefreshWindow(windowRange, PERIOD_MILLISECONDS[period], previous);
      const controller = new AbortController();
      activeController = controller;
      try {
        for (let attempt = 0; attempt < 3; attempt += 1) {
          try {
            const response = await getSpreadHistory(source, id, period, controller.signal, requestRange);
            if (!disposed && !controller.signal.aborted) {
              const value = minuteRequest ? response : mergeHistory(previous?.history, response, windowRange);
              if (!paused) writeHistoryCache(historyKey, {
                history: value, loadedAt: previous?.loadedAt ?? now, updatedAt: Date.now(),
              });
              setHistoryState({ key: historyKey, value });
              setError(null);
            }
            return;
          } catch (reason: unknown) {
            if (disposed || isAbortError(reason)) return;
            const retryable = !(reason instanceof ControlApiError) || (reason.status ?? 0) >= 500;
            if (!retryable || attempt === 2) {
              if (!disposed) setError(spreadHistoryError(reason, Boolean(previous || history)));
              return;
            }
            try { await delay(250 * 2 ** attempt, controller.signal); }
            catch { return; } // Closing during retry backoff is cancellation, not a page error.
          }
        }
      } finally {
        if (activeController === controller) activeController = null;
        if (!disposed && !paused) timer = window.setTimeout(() => void refresh(), HISTORY_REFRESH_MS);
      }
    };

    // Reopening a fresh window is immediate; StrictMode's discarded mount starts no request.
    timer = window.setTimeout(() => void refresh(), cached
      ? Math.max(0, HISTORY_REFRESH_MS - (Date.now() - cached.updatedAt)) : 0);
    return () => {
      disposed = true;
      activeController?.abort();
      window.clearTimeout(timer);
    };
  }, [historyKey, minuteRequest]);

  const chart = useMemo(() => historyChart(history, direction), [direction, history]);
  const latestSpread = chart.spread.at(-1)?.value;
  const latestPricePoint = (history?.price_points ?? []).at(-1);
  const firstBuying = direction === "buy_first_sell_second";
  const latestFirst = minuteRequest ? (minutes?.first?.candles.length ? Number(minutes.first.candles.at(-1)!.close) : undefined) : latestPricePoint
    ? Number(firstBuying ? latestPricePoint.first.ask_price : latestPricePoint.first.bid_price)
    : undefined;
  const latestSecond = minuteRequest ? (minutes?.second?.candles.length ? Number(minutes.second.candles.at(-1)!.close) : undefined) : latestPricePoint
    ? Number(firstBuying ? latestPricePoint.second.bid_price : latestPricePoint.second.ask_price)
    : undefined;
  const firstAction = firstBuying ? t("买入") : t("卖出");
  const secondAction = firstBuying ? t("卖出") : t("买入");
  return (
    <section className="opportunity-chart opportunity-chart--history" aria-labelledby={`spread-history-${source}-${id}`}>
      <header className="opportunity-chart__header opportunity-chart__history-header">
        <div>
          <span>{minuteRequest ? t("交易所分钟历史 · 最近 24 小时") : t("历史周期末值 · 非实时报价")}</span>
          <h4 id={`spread-history-${source}-${id}`}>{t("价格与价差")}</h4>
        </div>
        <div className="opportunity-chart__legend" aria-label={t("图表图例")} role="list">
          <span data-series="a" role="listitem">
            <i aria-hidden="true" />
            <strong>{firstLabel}</strong>
            <output>{latestFirst === undefined ? t("暂无") : formatNumber(latestFirst)}</output>
          </span>
          <span data-series="b" role="listitem">
            <i aria-hidden="true" />
            <strong>{secondLabel}</strong>
            <output>{latestSecond === undefined ? t("暂无") : formatNumber(latestSecond)}</output>
          </span>
          <span data-series="spread" role="listitem">
            <i aria-hidden="true" />
            <strong>{minuteRequest ? t("历史 BBO 价差") : t("价差")}</strong>
            <output>{latestSpread === undefined ? t("暂无") : formatPercent(latestSpread)}</output>
          </span>
        </div>
      </header>
      <div className="opportunity-chart__toolbar">
      {!minuteRequest ? <div className="opportunity-chart__range-control">
        <label>{t("时间范围")} <select aria-label={t("历史时间范围")} value={rangeHours} onChange={(event) => {
          const hours = Number(event.target.value);
          setRangeHours(hours);
          if (hours * 3_600_000 / PERIOD_MILLISECONDS[period] > MAX_CHART_POINTS) {
            setPeriod(PERIODS.find((item) => hours * 3_600_000 / PERIOD_MILLISECONDS[item.value] <= MAX_CHART_POINTS)!.value);
          }
        }}>
          {HISTORY_RANGES.map((range) => <option key={range.hours} value={range.hours}>{range.label}</option>)}
        </select></label>
        <span>{t("完整历史保留 30 天 · 大范围自动调整粒度")}</span>
      </div> : null}
      <div className="opportunity-chart__history-controls">
        <div className="opportunity-chart__periods" aria-label={t("历史聚合周期")}>
          {PERIODS.map((item) => (
            <Button
              className="opportunity-chart__period-button"
              variant="ghost"
              size="sm"
              data-selected={item.value === period ? "true" : undefined}
              key={item.value}
              type="button"
              disabled={!minuteRequest && rangeHours * 3_600_000 / PERIOD_MILLISECONDS[item.value] > MAX_CHART_POINTS}
              title={!minuteRequest && rangeHours * 3_600_000 / PERIOD_MILLISECONDS[item.value] > MAX_CHART_POINTS ? t("请缩小时间范围后查看更细粒度") : undefined}
              onClick={() => setPeriod(item.value)}
            >
              {item.label}
            </Button>
          ))}
        </div>
        {allowDirectionSwitch ? (
          <div className="opportunity-chart__directions" aria-label={t("价差方向")}>
            <Button variant="ghost" size="sm" type="button" data-selected={direction === "sell_first_buy_second" ? "true" : undefined} onClick={() => setDirection("sell_first_buy_second")}>{t("卖 A / 买 B")}</Button>
            <Button variant="ghost" size="sm" type="button" data-selected={direction === "buy_first_sell_second" ? "true" : undefined} onClick={() => setDirection("buy_first_sell_second")}>{t("买 A / 卖 B")}</Button>
          </div>
        ) : <span className="opportunity-chart__locked-direction">{t("策略开仓方向：")}{firstAction} A / {secondAction} B</span>}
      </div>
      {error ? <div className="opportunity-chart__history-error" role="alert">{error}</div> : null}
      {minutes?.error ? <div className="opportunity-chart__history-error" role="alert">{minutes.error}</div> : null}
      </div>
      <SpreadLineChart
        history={history}
        direction={direction}
        firstLabel={firstLabel}
        secondLabel={secondLabel}
        minuteCandles={minuteCandles}
        periodMs={PERIOD_MILLISECONDS[period]}
        loadingMinutes={Boolean(minuteRequest && !minutes)}
      />
      <ChartTimeRange
        points={minuteRequest ? [...(minutes?.first?.candles ?? []), ...(minutes?.second?.candles ?? [])].sort((a, b) => a.timestamp - b.timestamp) : chart.points}
        label={minuteRequest ? t("A/B 为分钟收盘价；价差仅含已采集的 BBO 周期末值。") : t("{0} 聚合 · A/B 价格与价差折线，均取周期末值。", [period])}
      />
    </section>
  );
}

function isAbortError(reason: unknown): boolean {
  return (reason instanceof DOMException && reason.name === "AbortError")
    || (reason instanceof Error && reason.name === "AbortError");
}

function delay(milliseconds: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    const timer = window.setTimeout(resolve, milliseconds);
    signal.addEventListener("abort", () => {
      window.clearTimeout(timer);
      reject(new DOMException("The request was aborted.", "AbortError"));
    }, { once: true });
  });
}

function spreadHistoryError(reason: unknown, hasPreviousHistory: boolean): string {
  if (reason instanceof TypeError) {
    return hasPreviousHistory
      ? t("价差历史刷新暂时不可达，已保留最近一次成功数据。")
      : t("价差历史服务暂时不可达，请稍后重试。");
  }
  if (reason instanceof Error) return reason.message;
  return t("价差历史读取失败。");
}

function historyChart(history: SpreadHistoryResponse | null, direction: SpreadDirection): {
  points: TimestampedPoint[];
  spread: ChartDataPoint[];
} {
  if (!history) return { points: [], spread: [] };
  const spread = spreadSeries(history, direction);
  const timestamps = Array.from(new Set([
    ...spread.map((point) => point.timestamp),
    ...(history.price_points ?? []).map((point) => point.timestamp),
  ])).sort((left, right) => left - right);
  return {
    points: timestamps.map((timestamp) => ({ timestamp })),
    spread,
  };
}

const PERIOD_MILLISECONDS: Record<SpreadHistoryPeriod, number> = {
  "1m": 60_000,
  "5m": 5 * 60_000,
  "15m": 15 * 60_000,
  "30m": 30 * 60_000,
  "1h": 60 * 60_000,
  "4h": 4 * 60 * 60_000,
  "12h": 12 * 60 * 60_000,
  "1d": 24 * 60 * 60_000,
};
