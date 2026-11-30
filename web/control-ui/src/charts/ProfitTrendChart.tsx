// Renders the complete, currency-scoped settled-profit projection supplied by the page.
// Missing daily totals remain gaps; this component neither reads nor writes trading data.
import { useMemo } from "react";
import { EChart } from "./EChart";
import { t } from "../i18n";

export function ProfitTrendChart({ points, currency, mode }: {
  points: Array<{ day: string; value: number | null }>;
  currency: string;
  mode: "month" | "all";
}) {
  const option = useMemo(() => ({
    animation: false,
    grid: { left: 8, right: 12, top: 14, bottom: 4, containLabel: true },
    tooltip: {
      trigger: "axis" as const, renderMode: "richText" as const,
      backgroundColor: "#111b2d", borderColor: "#31405b", textStyle: { color: "#e8eaed", fontSize: 11 },
      axisPointer: { type: "line" as const, lineStyle: { color: "#3b82f6", type: "dashed" as const } },
      formatter: (items: Array<{ name: string; value: number | null }>) => {
        const item = items[0];
        return item ? t("{0}（北京时间）\n{1} {2}", [item.name, item.value == null ? "--" : item.value.toLocaleString("en-US", { maximumFractionDigits: 8 }), currency]) : "";
      },
    },
    xAxis: {
      type: "category" as const, boundaryGap: false, data: points.map((point) => point.day),
      axisTick: { show: false }, axisLine: { show: false },
      axisLabel: { color: "#94a3b8", fontSize: 10, hideOverlap: true, formatter: (day: string) => day.slice(5).replace("-", "/") },
    },
    yAxis: {
      type: "value" as const, splitNumber: 3,
      axisLabel: { color: "#94a3b8", fontSize: 10 },
      splitLine: { lineStyle: { color: "#233149" } },
    },
    series: [{
      type: "line" as const, data: points.map((point) => point.value), connectNulls: false,
      showSymbol: points.length === 1, symbolSize: 5, smooth: false,
      lineStyle: { color: "#a3e635", width: 1.6 }, itemStyle: { color: "#a3e635" },
      areaStyle: { color: { type: "linear" as const, x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: "rgba(163,230,53,.25)" }, { offset: 1, color: "rgba(163,230,53,.015)" }] } },
      markLine: { silent: true, symbol: "none", label: { show: false }, lineStyle: { color: "#65704d", type: "dashed" as const, width: 1 }, data: [{ yAxis: 0 }] },
    }],
  }), [points, currency]);

  return <><EChart option={option} height={174} ariaLabel={t("{0}利润，{1}，北京时间每日累计已结算净收益", [mode === "month" ? t("当月") : t("累计"), currency])} />
    {points.some((point) => point.value === null) ? <small className="profit-chart-unknown">{t("部分历史记录缺金额、计价币或结算时间，对应累计值暂不可用。")}</small> : null}</>;
}
