//! AG Grid 的懒加载边界，让普通监控和策略页面无需在首屏下载数据表运行时。
//! 它只延迟渲染时机，列定义、行身份和点击语义仍由业务组件提供。
import { Skeleton } from "antd";
import { lazy, Suspense, type ComponentType } from "react";
import type { TradingGridProps } from "./TradingGrid";

const TradingGridView = lazy(async () => {
  const module = await import("./TradingGrid");
  return { default: module.TradingGrid };
});

export function TradingGrid<T extends object>(props: TradingGridProps<T>) {
  const Grid = TradingGridView as ComponentType<TradingGridProps<T>>;
  return (
    <Suspense fallback={(
      <div
        className={`trading-grid trading-grid--loading${props.className ? ` ${props.className}` : ""}`}
        style={props.autoHeight ? undefined : { height: props.height ?? 360 }}
      >
        <Skeleton active paragraph={{ rows: props.height === 62 ? 1 : 4 }} />
      </div>
    )}>
      <Grid {...props} />
    </Suspense>
  );
}

export type { ColDef } from "ag-grid-community";
