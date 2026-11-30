// Adapted from shadcn/ui Chart (MIT): https://ui.shadcn.com/docs/components/chart
// Keep the container/config/tooltip composition; use the existing console theme.
import { createContext, useContext, type ComponentProps, type CSSProperties } from "react";
import { ResponsiveContainer, Tooltip, type TooltipContentProps } from "recharts";
import { clsx } from "clsx";

export type ChartConfig = Record<string, { label: string; color: string }>;
const ChartContext = createContext<ChartConfig>({});

export function ChartContainer({ config, children, className, style, ...props }: ComponentProps<"div"> & {
  config: ChartConfig;
  children: ComponentProps<typeof ResponsiveContainer>["children"];
}) {
  return (
    <ChartContext.Provider value={config}>
      <div
        data-slot="chart"
        className={clsx("chart-container", className)}
        style={{ ...Object.fromEntries(Object.entries(config).map(([key, item]) => [`--color-${key}`, item.color])), ...style } as CSSProperties}
        {...props}
      >
        <ResponsiveContainer initialDimension={{ width: 320, height: 100 }}>
          {children}
        </ResponsiveContainer>
      </div>
    </ChartContext.Provider>
  );
}

export const ChartTooltip = Tooltip;

export function ChartTooltipContent({ active, payload, label, valueFormatter }: Partial<TooltipContentProps<number, string>> & {
  valueFormatter: (value: number) => string;
}) {
  const config = useContext(ChartContext);
  if (!active || !payload?.length) return null;
  return (
    <div className="chart-tooltip">
      <time>{new Date(Number(label)).toLocaleString("zh-CN", { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hour12: false })}</time>
      {payload.map((item) => {
        const series = config[String(item.dataKey)];
        if (typeof item.value !== "number" || !Number.isFinite(item.value)) return null;
        return (
          <div className="chart-tooltip__item" key={String(item.dataKey)}>
            <i style={{ background: series?.color ?? item.color }} aria-hidden="true" />
            <span>{series?.label ?? item.name}</span>
            <strong>{valueFormatter(item.value)}</strong>
          </div>
        );
      })}
    </div>
  );
}
