//! 高密度业务表格的 AG Grid 封装，统一注册 Community 模块、交易终端主题和空状态。
//! 它接收已经归一化的行数据，不请求 API，也不推导订单、仓位或成交事实。
import {
  CellStyleModule,
  ClientSideRowModelModule,
  ModuleRegistry,
  colorSchemeDark,
  themeQuartz,
  type ColDef,
  type GetRowIdParams,
  type RowClickedEvent,
} from "ag-grid-community";
import { AgGridReact } from "ag-grid-react";
import { useMemo } from "react";

ModuleRegistry.registerModules([ClientSideRowModelModule, CellStyleModule]);

const tradingGridTheme = themeQuartz.withPart(colorSchemeDark).withParams({
  accentColor: "#3b82f6",
  backgroundColor: "#191b1f",
  foregroundColor: "#e8eaed",
  borderColor: "#2c3038",
  chromeBackgroundColor: "#202329",
  headerBackgroundColor: "#202329",
  headerTextColor: "#9ca3af",
  oddRowBackgroundColor: "#202329",
  rowHoverColor: "rgba(59, 130, 246, 0.12)",
  selectedRowBackgroundColor: "rgba(59, 130, 246, 0.2)",
  fontFamily: "ui-sans-serif, -apple-system, BlinkMacSystemFont, 'Segoe UI', 'PingFang SC', sans-serif",
  fontSize: 11,
  headerFontSize: 11,
  headerFontWeight: 600,
  spacing: 4,
  rowVerticalPaddingScale: 0.4,
  columnBorder: false,
  wrapperBorderRadius: 0,
});

function GridEmptyState({ label }: { label: string }) {
  return <span className="trading-grid__empty" role="status">{label}</span>;
}

export interface TradingGridProps<T extends object> {
  rows: T[];
  columns: ColDef<T>[];
  emptyLabel: string;
  getRowId?: (params: GetRowIdParams<T>) => string;
  onRowClicked?: (event: RowClickedEvent<T>) => void;
  height?: number | string;
  autoHeight?: boolean;
  className?: string;
  rowHeight?: number;
  headerHeight?: number;
  suppressHorizontalScroll?: boolean;
}

export function TradingGrid<T extends object>({
  rows,
  columns,
  emptyLabel,
  getRowId,
  onRowClicked,
  height = 360,
  autoHeight = false,
  className,
  rowHeight = 28,
  headerHeight = 28,
  suppressHorizontalScroll = false,
}: TradingGridProps<T>) {
  const defaultColDef = useMemo<ColDef<T>>(() => ({
    sortable: true,
    resizable: true,
    suppressHeaderMenuButton: true,
    minWidth: 86,
  }), []);
  // HTML 模板只在首次显示时读取；React overlay 随加载/错误提示变化刷新。
  const emptyParams = useMemo(() => ({ label: emptyLabel }), [emptyLabel]);
  return (
    <div
      className={`trading-grid${className ? ` ${className}` : ""}`}
      style={autoHeight ? undefined : { height }}
    >
      <AgGridReact<T>
        theme={tradingGridTheme}
        rowData={rows}
        columnDefs={columns}
        defaultColDef={defaultColDef}
        getRowId={getRowId}
        onRowClicked={onRowClicked}
        domLayout={autoHeight ? "autoHeight" : "normal"}
        rowHeight={rowHeight}
        headerHeight={headerHeight}
        animateRows={false}
        suppressCellFocus={false}
        suppressHorizontalScroll={suppressHorizontalScroll}
        suppressMovableColumns
        ensureDomOrder
        noRowsOverlayComponent={GridEmptyState}
        noRowsOverlayComponentParams={emptyParams}
      />
    </div>
  );
}

export type { ColDef } from "ag-grid-community";
