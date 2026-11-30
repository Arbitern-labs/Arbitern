// 两腿价格与真实 BBO 价差共用时间轴；停用时价格来自独立 REST 分钟收盘价。
// 每周期只显示末值，不从成交 K 线推算 BBO，不跨缺失采样连线，不参与交易决策。
import { memo, useId, useMemo } from "react";
import { Brush, CartesianGrid, Line, LineChart, ReferenceDot, ReferenceLine, XAxis, YAxis } from "recharts";
import { ChartContainer, ChartTooltip, ChartTooltipContent, type ChartConfig } from "../components/ui/chart";
import type { MinuteCandle, SpreadDirection, SpreadHistoryResponse } from "../api/contracts";
import { t } from "../i18n";

type Series = "first" | "second" | "spread";
type ChartRow = { timestamp: number; first: number | null; second: number | null; spread: number | null; crossing?: boolean; isolated?: Series[] };
type Marker = { timestamp: number; value: number; crossing: boolean };

export function spreadSeries(history: SpreadHistoryResponse, direction: SpreadDirection) {
  return history.buckets
    .filter((bucket) => bucket.direction === direction)
    .map((bucket) => ({ timestamp: bucket.timestamp, value: Number(bucket.close_bps) / 100 }))
    .filter((point) => Number.isFinite(point.value))
    .sort((a, b) => a.timestamp - b.timestamp);
}

function chartRows(
  history: SpreadHistoryResponse | null,
  direction: SpreadDirection,
  periodMs: number,
  minutes?: { first: readonly MinuteCandle[]; second: readonly MinuteCandle[] },
): ChartRow[] {
  const rows = new Map<number, ChartRow>();
  const rowAt = (timestamp: number) => {
    const time = Math.floor(timestamp / periodMs) * periodMs;
    let row = rows.get(time);
    if (!row) {
      row = { timestamp: time, first: null, second: null, spread: null };
      rows.set(time, row);
    }
    return row;
  };
  if (minutes) {
    for (const leg of ["first", "second"] as const) {
      for (const candle of [...minutes[leg]].sort((a, b) => a.timestamp - b.timestamp)) {
        const value = Number(candle.close);
        if (Number.isFinite(value)) rowAt(candle.timestamp)[leg] = value;
      }
    }
  } else {
    const firstBuying = direction === "buy_first_sell_second";
    for (const point of history?.price_points ?? []) {
      const first = Number(firstBuying ? point.first.ask_price : point.first.bid_price);
      const second = Number(firstBuying ? point.second.bid_price : point.second.ask_price);
      rowAt(point.timestamp).first = Number.isFinite(first) ? first : null;
      rowAt(point.timestamp).second = Number.isFinite(second) ? second : null;
    }
  }
  if (history) {
    for (const point of spreadSeries(history, direction)) rowAt(point.timestamp).spread = point.value;
    for (const point of history.key_points) {
      if (point.direction !== direction || point.reason !== "threshold_crossing") continue;
      const row = rows.get(Math.floor(point.timestamp / periodMs) * periodMs);
      if (row?.spread != null) row.crossing = true;
    }
  }
  const sorted = [...rows.values()].sort((a, b) => a.timestamp - b.timestamp);
  // One empty row is enough to break a missing interval, without expanding long outages.
  const expanded: ChartRow[] = sorted.flatMap((row, index) => {
    const next = sorted[index + 1];
    return next && next.timestamp - row.timestamp > periodMs
      ? [row, { timestamp: row.timestamp + periodMs, first: null, second: null, spread: null }]
      : [row];
  });
  return expanded.map((row, index) => ({ ...row,
    isolated: (["first", "second", "spread"] as const).filter((series) =>
      row[series] !== null && expanded[index - 1]?.[series] == null && expanded[index + 1]?.[series] == null),
  }));
}

// Live quote updates do not change minute history; avoid redrawing it on every tick.
export const SpreadLineChart = memo(function SpreadLineChart({
  history, direction, firstLabel, secondLabel, minuteCandles, periodMs = 60_000, loadingMinutes = false,
}: {
  history: SpreadHistoryResponse | null;
  direction: SpreadDirection;
  firstLabel: string;
  secondLabel: string;
  minuteCandles?: { first: readonly MinuteCandle[]; second: readonly MinuteCandle[] };
  periodMs?: number;
  loadingMinutes?: boolean;
}) {
  const syncId = useId();
  const { data, markers } = useMemo(() => {
    const data = chartRows(history, direction, periodMs, minuteCandles);
    const markers: Record<Series, Marker[]> = { first: [], second: [], spread: [] };
    for (const row of data) {
      for (const series of ["first", "second", "spread"] as const) {
        const value = row[series];
        if (value !== null && ((series === "spread" && row.crossing) || row.isolated?.includes(series))) {
          markers[series].push({ timestamp: row.timestamp, value, crossing: Boolean(row.crossing) });
        }
      }
    }
    return { data, markers };
  },
    [history, direction, periodMs, minuteCandles?.first, minuteCandles?.second]);
  const config: ChartConfig = {
    first: { label: firstLabel, color: "#3b82f6" },
    second: { label: secondLabel, color: "#f59e0b" },
    spread: { label: t("价差 · 周期末值"), color: "#2dd4bf" },
  };
  if (!data.some((row) => row.first !== null || row.second !== null || row.spread !== null)) {
    return (
      <div className="spread-line-chart__empty" role="status">
        <strong>{minuteCandles ? (loadingMinutes ? t("正在读取分钟行情") : t("所选时段没有分钟行情")) : history ? t("还没有历史样本") : t("正在读取历史")}</strong>
        <span>{minuteCandles ? t("停用不订阅实时 BBO。") : history ? t("两腿 BBO 同时通过 2 秒有效期后开始写入。") : t("正在加载价格与价差聚合。")}</span>
      </div>
    );
  }
  const domain = data.length === 1
    ? [data[0].timestamp - periodMs / 2, data[0].timestamp + periodMs / 2]
    : ["dataMin", "dataMax"];
  const timeLabel = (timestamp: number) => periodMs >= 86_400_000
    ? new Date(timestamp).toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" })
    : formatTime(timestamp);
  return (
    <div className="spread-line-chart" aria-label={t("{0}、{1}与价差折线", [firstLabel, secondLabel])}>
      {(["first", "second", "spread"] as const).map((series: Series) => {
        const isSpread = series === "spread";
        const formatValue = isSpread ? (value: number) => `${value.toFixed(4)}%` : formatPrice;
        const hasValues = data.some((row) => row[series] !== null);
        return (
          <div className="spread-line-chart__pane" data-chart-series={series} key={series}>
            <span className="spread-line-chart__label">{isSpread ? t("价差 (%)") : series === "first" ? t("A 价格") : t("B 价格")}</span>
            {!hasValues ? <span className="spread-line-chart__missing" role="status">{isSpread ? t("暂无已采集的 BBO 价差") : t("暂无价格样本")}</span> : null}
            <ChartContainer config={config}>
              <LineChart data={data} syncId={syncId} accessibilityLayer margin={{ top: 22, right: 4, left: 6, bottom: 0 }}>
                <CartesianGrid vertical={false} stroke="var(--line)" strokeDasharray="3 3" />
                <XAxis dataKey="timestamp" type="number" scale="time" domain={domain} hide={!isSpread}
                  tickFormatter={timeLabel} tickLine={false} axisLine={false} minTickGap={48} height={24} />
                <YAxis orientation="right" domain={["auto", "auto"]} tickFormatter={formatValue}
                  tickLine={false} axisLine={false} width={76} tickCount={3} />
                <ChartTooltip isAnimationActive={false} cursor={{ stroke: "var(--muted)", strokeDasharray: "3 3" }}
                  content={<ChartTooltipContent valueFormatter={formatValue} />} />
                {isSpread ? <ReferenceLine y={0} stroke="var(--muted)" strokeDasharray="4 4" /> : null}
                <Line type="linear" dataKey={series} stroke={`var(--color-${series})`} strokeWidth={1.8}
                  isAnimationActive={false} connectNulls={false} activeDot={{ r: 3, strokeWidth: 0 }} dot={false} />
                {markers[series].map((marker) => (
                  <ReferenceDot key={`${series}-${marker.timestamp}`} x={marker.timestamp} y={marker.value}
                    r={3} fill={`var(--color-${series})`} stroke="none" ifOverflow="discard"
                    shape={<circle r={3}><title>{marker.crossing ? t("记录阈值越线") : formatValue(marker.value)}</title></circle>} />
                ))}
                {isSpread && data.length > 2 ? <Brush dataKey="timestamp" height={16} travellerWidth={8}
                  stroke="var(--muted)" fill="var(--surface)" tickFormatter={timeLabel} /> : null}
              </LineChart>
            </ChartContainer>
          </div>
        );
      })}
    </div>
  );
});

function formatTime(timestamp: number): string {
  return new Date(timestamp).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
}

function formatPrice(value: number): string {
  const fractionDigits = Math.abs(value) >= 100 ? 2 : Math.abs(value) >= 1 ? 4 : 8;
  return value.toLocaleString("zh-CN", { maximumFractionDigits: fractionDigits });
}
