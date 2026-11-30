//! 最近事实类型的 ECharts 统计视图，只展示控制快照已经提供的计数。
//! 它不推导收益、费用或成交金额，也不会把浏览器统计写回控制面。
import { useMemo } from "react";
import { EChart } from "./EChart";
import { t } from "../i18n";

export function FactStatisticsChart({
  counts,
}: {
  counts: { orders: number; fills: number; fees: number; fundings: number };
}) {
  const option = useMemo(() => {
    // 沿用事实网格的蓝/绿/黄/紫类别色；柱下直标提供文字编码，不只靠颜色区分。
    const CATEGORY = [
      { name: t("订单"), color: "#3b82f6", value: counts.orders },
      { name: t("成交"), color: "#4ade80", value: counts.fills },
      { name: t("手续费"), color: "#fbbf24", value: counts.fees },
      { name: t("资金费"), color: "#a78bfa", value: counts.fundings },
    ];
    const token = (name: string, fallback: string) => {
      if (typeof window === "undefined") return fallback;
      const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
      return value || fallback;
    };
    const line = token("--line", "#2c3038");
    const muted = token("--muted", "#9ca3af");
    const surface = token("--surface-raised", "#202329");
    const text = token("--ink", "#e8eaed");

    return {
      animation: false,
      grid: { left: 8, right: 12, top: 18, bottom: 8, containLabel: true },
      tooltip: {
        trigger: "axis" as const,
        axisPointer: { type: "shadow" as const },
        backgroundColor: surface,
        borderColor: line,
        textStyle: { color: text },
        formatter: (items: Array<{ name: string; value: number; color: string }>) => {
          const item = items[0];
          if (!item) return "";
          return t("<span style=\"display:inline-block;width:8px;height:8px;border-radius:2px;background:{0};margin-right:6px\"></span>{1}<br/><strong>{2}</strong> 条", [item.color, item.name, item.value]);
        },
      },
      xAxis: {
        type: "category" as const,
        data: CATEGORY.map((item) => item.name),
        axisTick: { show: false },
        axisLine: { lineStyle: { color: line } },
        axisLabel: { color: muted, fontSize: 11 },
      },
      yAxis: {
        type: "value" as const,
        minInterval: 1,
        axisLabel: { color: muted, fontSize: 11 },
        splitLine: { lineStyle: { color: line } },
      },
      series: [{
        type: "bar" as const,
        data: CATEGORY.map((item) => ({ value: item.value, itemStyle: { color: item.color } })),
        barMaxWidth: 34,
        itemStyle: { borderRadius: [4, 4, 0, 0] },
      }],
    };
  }, [counts]);

  return <EChart option={option} ariaLabel={t("最近订单、成交、手续费和资金费事实统计")} height={230} />;
}
