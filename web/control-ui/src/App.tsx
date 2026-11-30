import { TradingReset } from "./TradingReset";
import { ArrowLeft } from "@phosphor-icons/react/dist/csr/ArrowLeft";
import { BellSimple } from "@phosphor-icons/react/dist/csr/BellSimple";
import { Bug } from "@phosphor-icons/react/dist/csr/Bug";
import { ChartBar } from "@phosphor-icons/react/dist/csr/ChartBar";
import { ChartLineUp } from "@phosphor-icons/react/dist/csr/ChartLineUp";
import { CaretDown } from "@phosphor-icons/react/dist/csr/CaretDown";
import { CaretRight } from "@phosphor-icons/react/dist/csr/CaretRight";
import { Check } from "@phosphor-icons/react/dist/csr/Check";
import { CheckCircle } from "@phosphor-icons/react/dist/csr/CheckCircle";
import { CirclesFour } from "@phosphor-icons/react/dist/csr/CirclesFour";
import { DownloadSimple } from "@phosphor-icons/react/dist/csr/DownloadSimple";
import { Gauge } from "@phosphor-icons/react/dist/csr/Gauge";
import { GearSix } from "@phosphor-icons/react/dist/csr/GearSix";
import { Key } from "@phosphor-icons/react/dist/csr/Key";
import { Plus } from "@phosphor-icons/react/dist/csr/Plus";
import { Robot } from "@phosphor-icons/react/dist/csr/Robot";
import { ShieldCheck } from "@phosphor-icons/react/dist/csr/ShieldCheck";
import { TerminalWindow } from "@phosphor-icons/react/dist/csr/TerminalWindow";
import { UploadSimple } from "@phosphor-icons/react/dist/csr/UploadSimple";
import { UserCirclePlus } from "@phosphor-icons/react/dist/csr/UserCirclePlus";
import { XCircle } from "@phosphor-icons/react/dist/csr/XCircle";
import {
  useEffect,
  useId,
  lazy,
  useLayoutEffect,
  useRef,
  useState,
  Suspense,
  type ComponentType,
  type FormEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import { Layout, Pagination, Popover, Segmented } from "antd";
import { version as packageVersion } from "../package.json";
import type {
  AccountMarketType,
  AccountPositionView,
  AccountRuntimeView,
  AccountEquityView,
  AccountStateView,
  AccountRouteView,
  AccountView,
  AstroGlobalRiskResponse,
  AstroGlobalRiskSettings,
  ConnectionState,
  ControlBootstrap,
  EpisodeCursor,
  EpisodeEventCursor,
  EpisodeFillView,
  EpisodeFundingView,
  EpisodeReadView,
  EpisodeStatus,
  EpisodeView,
  ExecutionApiLatencyResponse,
  ExecutionApiLatencyView,
  OpportunityView,
  RecordView,
  RegisteredMarketView,
  SettingsSummary,
  Venue,
} from "./api/contracts";
import {
  ControlApiError,
  clearSpreadHistory,
  createAccount,
  deleteAccount,
  getAccountState,
  getAccountEquity,
  getEgressIp,
  cachedEgressIp,
  getEpisode,
  createOpportunity,
  getAstroGlobalSettings,
  loadExecutionApiLatency,
  listAccountRoutes,
  listAccounts,
  listEpisodeFills,
  listEpisodeFundings,
  listEpisodes,
  refreshAccount,
  searchMarkets,
  updateAccount,
  updateOpportunity,
  updateAstroGlobalSettings,
} from "./api/control-api";
import { useControlPlane } from "./useControlPlane";
import { nullableTotal, episodeLegRealized, episodeNetProfit, formatEpisodeAmount, beijingDay, episodeCurrency, episodeProfitCurrency, summarizeProfit } from "./profit-display";
import { arbiternMarketName } from "./hedgingModel";
import {
  WatchedOpportunityList,
  WatchedOpportunityDetail,
  EpisodeAdjustments,
  AstroImportComposer,
  HedgingComposer,
  HedgingList as ArbiternHedgingList,
  type HedgingComposerPrefill,
} from "./ArbiternPanels";
import { FormulaResourcePanel } from "./FormulaResources";
import { AccessTokensPanel, NotificationsPanel } from "./OperatorResources";
import { SecuritySettings } from "./SecuritySettings";
import { LogPanel } from "./LogPanel";
import { DebugStorePanel } from "./DebugStorePanel";
import { CoinNameMappings } from "./CoinNameMappings";
import { VenueLogo, VENUE_LABELS } from "./VenueLogo";
import { useBuyFillNotifications } from "./buyFillNotifications";
import { TradingGrid, type ColDef } from "./ui/LazyTradingGrid";
import { WorkspaceModal, WorkspaceModalHeader } from "./ui/WorkspaceModal";
import { UnitField } from "./ui/FormField";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import {
  spreadValueForDisplay,
  spreadValueToBps,
  type SpreadInputUnit,
} from "./spreadUnits";
import { t } from "./i18n";
import { usePageVisible } from "./usePageVisible";

const version = packageVersion.replace("+", ".");

type SectionId = "trading" | "monitoring" | "profits" | "exchanges" | "events" | "settings" | "logs";
export type SettingId =
  | "indicators"
  | "thresholds"
  | "global-risk"
  | "strategies"
  | "statistics"
  | "accounts"
  | "notifications"
  | "security"
  | "tokens"
  | "diagnostics"
  | "spread-history"
  | "export";

type IconComponent = ComponentType<{ size?: number; weight?: "regular" | "bold" }>;

interface SettingItem {
  id: SettingId;
  label: string;
  icon: IconComponent;
  countKey?: keyof SettingsSummary;
  hint?: string;
}

const PRIMARY_SETTINGS: SettingItem[] = [
  { id: "indicators", label: t("指标"), icon: ChartLineUp },
  {
    id: "thresholds",
    label: t("阈值"),
    icon: Gauge,
  },
  { id: "strategies", label: t("策略"), icon: Robot },
  { id: "statistics", label: t("统计"), icon: ChartBar, countKey: "statistics" },
];

const ProfitTrendChart = lazy(async () => {
  const module = await import("./charts/ProfitTrendChart");
  return { default: module.ProfitTrendChart };
});

const FactStatisticsChart = lazy(async () => {
  const module = await import("./charts/FactStatisticsChart");
  return { default: module.FactStatisticsChart };
});

const SECONDARY_SETTINGS: Array<{ title: string; items: SettingItem[] }> = [
  {
    title: t("安全"),
    items: [
      { id: "global-risk", label: t("全局风控"), icon: Gauge, hint: t("统一持仓与风险门槛") },
      { id: "security", label: t("TOTP 验证器"), icon: ShieldCheck, hint: t("可选的第二道验证") },
    ],
  },
  { title: t("通知"), items: [{ id: "notifications", label: t("添加通知"), icon: BellSimple, countKey: "notifications" }] },
  {
    title: t("自动化"),
    items: [{ id: "tokens", label: t("AI Agent 访问令牌"), icon: Key, hint: t("保留的自动化凭据资源"), countKey: "tokens" }],
  },
  {
    title: t("数据"),
    items: [
      { id: "spread-history", label: t("价差历史"), icon: ChartLineUp, hint: t("保留 30 天") },
      { id: "export", label: t("导出运行快照"), icon: DownloadSimple },
    ],
  },
];

function settingById(id: SettingId | null): SettingItem | null {
  if (!id) return null;
  return [
    ...PRIMARY_SETTINGS,
    ...SECONDARY_SETTINGS.flatMap((group) => group.items),
  ].find((item) => item.id === id) ?? null;
}

const RECORD_KIND_LABELS: Record<RecordView["kind"], string> = {
  opportunity: t("监控"),
  order: t("订单"),
  fill: t("成交"),
  fee: t("手续费"),
  funding: t("资金费"),
  system: t("系统"),
};

const RECORD_FILTERS: Array<{ id: "all" | RecordView["kind"]; label: string }> = [
  { id: "all", label: t("全部") },
  { id: "order", label: t("订单") },
  { id: "fill", label: t("成交") },
  { id: "fee", label: t("手续费") },
  { id: "funding", label: t("资金费") },
  { id: "system", label: t("系统") },
];

const RECORD_STATUS_LABELS: Record<string, string> = {
  Pending: t("待确认"),
  Open: t("挂单中"),
  PartiallyFilled: t("部分成交"),
  Filled: t("已成交"),
  Cancelled: t("已取消"),
  Rejected: t("已拒绝"),
  Expired: t("已过期"),
};

interface RecordSummaryParts {
  venue: string | null;
  account: string | null;
  instrument: string | null;
  details: string[];
}

function formatRecordDetail(value: string): string {
  const status = RECORD_STATUS_LABELS[value];
  if (status) return status;
  return value
    .replace(/^Buy\s+/, t("买入 "))
    .replace(/^Sell\s+/, t("卖出 "))
    .replace(/^Borrow\s+/, t("借入 "))
    .replace(/^Repay\s+/, t("归还 "))
    .replace(/^成交\s+(\S+)\/(\S+)$/, t("成交 $1 / $2"));
}

function parseRecordSummary(record: RecordView): RecordSummaryParts {
  const [venue, account, ...tail] = record.summary.split(" · ").map((part) => part.trim());
  if (!venue || !account || tail.length === 0) {
    return { venue: null, account: null, instrument: null, details: [record.summary] };
  }

  const includesInstrument = record.kind === "order"
    || record.kind === "fill"
    || record.kind === "fee"
    || record.kind === "funding"
    || (record.kind === "system" && tail[1]?.startsWith("仓位 "));
  const instrument = includesInstrument ? tail.shift() ?? null : null;
  return {
    venue,
    account,
    instrument,
    details: tail.map(formatRecordDetail),
  };
}

function RecordKindCell({ record }: { record: RecordView }) {
  return (
    <span className="record-kind" data-kind={record.kind}>
      {RECORD_KIND_LABELS[record.kind]}
    </span>
  );
}

function RecordDetailCell({ record }: { record: RecordView }) {
  const summary = parseRecordSummary(record);
  return (
    <span className="record-detail" title={record.summary} aria-label={record.summary}>
      {summary.details.map((detail, index) => (
        <span key={`${detail}-${index}`}>{detail}</span>
      ))}
    </span>
  );
}

/// 摘要按交易所、账户、交易对和事实详情拆成真实列。
///
/// 旧实现把这四段塞进一个 flex 单元格，每行的分段位置都不一样，纵向完全对不齐，
/// 而且 1440px 下三分之一的单元格被省略号截断。拆成列之后 AG Grid 能各自定宽，
/// 同类信息才会落在同一条竖直基线上；完整摘要仍然保留在 title 和 aria-label 上。
const RECORD_COLUMNS: ColDef<RecordView>[] = [
  {
    field: "kind",
    headerName: t("类型"),
    width: 76,
    cellRenderer: ({ data }: { data?: RecordView }) => data ? <RecordKindCell record={data} /> : null,
  },
  {
    colId: "venue",
    headerName: t("交易所"),
    width: 80,
    cellClass: "record-cell-venue",
    valueGetter: ({ data }) => {
      const venue = data ? parseRecordSummary(data).venue : null;
      return venue ? VENUE_LABELS[venue as Venue] ?? venue : "";
    },
  },
  {
    colId: "account",
    headerName: t("账户"),
    width: 96,
    cellClass: "record-cell-account",
    valueGetter: ({ data }) => (data ? parseRecordSummary(data).account ?? "" : ""),
  },
  {
    colId: "instrument",
    headerName: t("交易对"),
    width: 112,
    cellClass: "record-cell-instrument",
    valueGetter: ({ data }) => (data ? parseRecordSummary(data).instrument ?? "" : ""),
  },
  {
    field: "summary",
    headerName: t("事实详情"),
    flex: 1,
    minWidth: 160,
    cellRenderer: ({ data }: { data?: RecordView }) => data ? <RecordDetailCell record={data} /> : null,
  },
  {
    field: "occurred_at",
    headerName: t("发生时间"),
    width: 152,
    cellClass: "record-cell-time",
    valueFormatter: ({ value }) => formatTimestamp(String(value)),
  },
];

const SECTION_LABELS: Record<SectionId, string> = {
  trading: t("交易"),
  monitoring: t("监控"),
  profits: t("利润"),
  exchanges: t("交易所"),
  events: t("事件"),
  settings: t("设置"),
  logs: t("日志"),
};

function sectionFromHash(): SectionId {
  const value = window.location.hash.slice(1);
  return Object.hasOwn(SECTION_LABELS, value) ? value as SectionId : "trading";
}



const MARKET_LABELS: Record<AccountMarketType, string> = {
  spot: t("现货"),
  cross_margin: t("全仓杠杆"),
  swap: t("永续合约"),
  futures: t("期货"),
  usdm_futures: t("U 本位合约"),
  stock: t("股票合约"),
  cross_ex_futures: t("CrossEx 合约"),
  cross_ex_spot: t("CrossEx 现货"),
};

export const ACCOUNT_PROFILE_LABELS: Record<AccountView["wallet_profile"], string> = {
  standard: t("标准账户"),
  binance_classic: t("经典账户"),
  binance_portfolio: t("统一账户（Portfolio Margin）"),
  bitget_classic: t("经典账户"),
  bitget_unified: t("统一交易账户"),
  gate_classic: t("经典账户"),
  gate_unified: t("统一账户"),
};

function marketLabel(venue: Venue, marketType: AccountMarketType): string {
  return venue === "hyperliquid" && marketType === "futures"
    ? t("永续合约")
    : MARKET_LABELS[marketType];
}

const ACCOUNT_AUTO_DISCOVERY_VENUES: Venue[] = [
  "binance",
  "okx",
  "bybit",
  "bitget",
  "gate",
  "gate_cross_ex",
  "hyperliquid",
  "aster",
  "kraken",
];

export function usesAccountProductDiscovery(venue: Venue): boolean {
  return ACCOUNT_AUTO_DISCOVERY_VENUES.includes(venue);
}

function VenueSelect({
  value,
  options,
  onChange,
}: {
  value: Venue;
  options: Venue[];
  onChange: (venue: Venue) => void;
}) {
  const labelId = useId();
  const valueId = useId();
  const listboxId = useId();
  const rootRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [activeIndex, setActiveIndex] = useState(() => Math.max(0, options.indexOf(value)));
  const activeVenue = options[activeIndex] ?? value;

  useEffect(() => {
    if (!open) return;
    const closeOnPointerDown = (event: PointerEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", closeOnPointerDown);
    return () => document.removeEventListener("pointerdown", closeOnPointerDown);
  }, [open]);

  useEffect(() => {
    setActiveIndex(Math.max(0, options.indexOf(value)));
  }, [value]);

  const moveActive = (nextIndex: number) => {
    if (options.length === 0) return;
    setActiveIndex((nextIndex + options.length) % options.length);
  };

  const commitActive = () => {
    if (activeVenue) onChange(activeVenue);
    setOpen(false);
  };

  return (
    <div className="account-form__field">
      <span id={labelId}>{t("交易所")}</span>
      <input type="hidden" name="venue" value={value} />
      <div
        className="venue-select"
        ref={rootRef}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) setOpen(false);
        }}
      >
        <button
          className="venue-select__trigger"
          type="button"
          role="combobox"
          aria-labelledby={`${labelId} ${valueId}`}
          aria-controls={listboxId}
          aria-expanded={open}
          aria-haspopup="listbox"
          aria-activedescendant={open ? `${listboxId}-${activeVenue}` : undefined}
          onClick={() => setOpen((current) => !current)}
          onKeyDown={(event) => {
            if (event.key === "ArrowDown" || event.key === "ArrowUp") {
              event.preventDefault();
              if (!open) {
                setOpen(true);
                setActiveIndex(Math.max(0, options.indexOf(value)));
              } else {
                moveActive(activeIndex + (event.key === "ArrowDown" ? 1 : -1));
              }
            } else if (open && event.key === "Home") {
              event.preventDefault();
              moveActive(0);
            } else if (open && event.key === "End") {
              event.preventDefault();
              moveActive(options.length - 1);
            } else if (open && (event.key === "Enter" || event.key === " ")) {
              event.preventDefault();
              commitActive();
            } else if (open && event.key === "Escape") {
              event.preventDefault();
              setOpen(false);
            }
          }}
        >
          <span className="venue-select__value">
            <VenueLogo venue={value} />
            <span id={valueId}>{VENUE_LABELS[value]}</span>
          </span>
          <CaretDown className="venue-select__caret" size={15} aria-hidden="true" />
        </button>
        {open ? (
          <div className="venue-select__list" id={listboxId} role="listbox" aria-labelledby={labelId}>
            {options.map((item, index) => (
              <button
                className="venue-select__option"
                data-active={index === activeIndex ? "true" : undefined}
                id={`${listboxId}-${item}`}
                key={item}
                type="button"
                role="option"
                aria-selected={item === value}
                tabIndex={-1}
                onPointerMove={() => setActiveIndex(index)}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => {
                  onChange(item);
                  setOpen(false);
                }}
              >
                <span className="venue-select__option-copy">
                  <VenueLogo venue={item} />
                  <span>{VENUE_LABELS[item]}</span>
                </span>
                {item === value ? <Check size={15} weight="bold" aria-hidden="true" /> : null}
              </button>
            ))}
          </div>
        ) : null}
      </div>
    </div>
  );
}

function Logo() {
  return (
    <span className="logo-mark" aria-hidden="true" />
  );
}

function ConnectionBadge({
  state,
  accountCount,
  expanded,
  onClick,
}: {
  state: ConnectionState;
  accountCount: number;
  expanded: boolean;
  onClick: () => void;
}) {
  const labels: Record<ConnectionState, string> = {
    connecting: t("正在连接控制服务"),
    online: t("控制服务已连接 · {0} 个账户", [accountCount]),
    offline: t("控制服务不可用"),
  };
  const Icon = state === "online" ? CheckCircle : state === "offline" ? XCircle : CirclesFour;
  const title = state === "online"
    ? t("控制服务及增量流已连接；当前保存了 {0} 个交易所账户，点击查看各账户同步状态。", [accountCount])
    : t("{0}；点击查看账户列表。", [labels[state]]);

  return (
    <Button
      type="button"
      variant="outline"
      size="sm"
      className={`connection-badge connection-badge--${state}`}
      aria-label={t("{0}，打开账户列表", [labels[state]])}
      aria-controls="page-exchanges"
      aria-expanded={expanded}
      title={title}
      onClick={onClick}
    >
      <Icon size={16} weight="regular" />
      <span>{labels[state]}</span>
    </Button>
  );
}

function ExecutionApiLatencyItems({
  snapshot,
  unavailable,
  legacySource,
}: {
  snapshot: ExecutionApiLatencyResponse | null;
  unavailable: boolean;
  legacySource: boolean;
}) {
  const items = snapshot?.items.filter((item) => item.status !== "no_sample" && item.rtt_ms !== null) ?? [];
  return (
    <div className="execution-api-latency__items" role="list">
      {unavailable ? (
        <span className="execution-api-latency__empty">{t("暂不可用")}</span>
      ) : legacySource ? (
        <span className="execution-api-latency__empty">{t("等待后端更新")}</span>
      ) : snapshot === null ? (
        <span className="execution-api-latency__empty">{t("读取中")}</span>
      ) : items.map((item) => (
        <span
          className="execution-api-latency__item"
          key={item.venue}
          role="listitem"
          title={executionApiLatencyTooltip(item)}
        >
          <span>{item.label}</span>
          <output
            data-status={item.status}
            data-latency={item.status !== "acknowledged" || item.rtt_ms === null || item.rtt_ms > 100
              ? "danger"
              : item.rtt_ms > 20
                ? "warning"
                : "good"}
          >
            {item.rtt_ms} ms
          </output>
        </span>
      ))}
    </div>
  );
}

const EXECUTION_API_LATENCY_STATUS_LABELS: Record<ExecutionApiLatencyView["status"], string> = {
  no_sample: t("暂无样本"),
  acknowledged: t("已受理"),
  rejected: t("已拒绝"),
  indeterminate: t("结果未知"),
  failed: t("失败"),
};

function executionApiLatencyTooltip(item: ExecutionApiLatencyView): string {
  const product = item.market_type === null
    ? t("未标识")
    : marketLabel(item.venue, item.market_type);
  const measuredAt = item.measured_at === null ? t("暂无") : formatTimestamp(item.measured_at);
  return t("{0} · 样本时间 {1} · 产品 {2} · 状态 {3}", [item.label, measuredAt, product, EXECUTION_API_LATENCY_STATUS_LABELS[item.status]]);
}

interface ExecutionApiLatencyState {
  snapshot: ExecutionApiLatencyResponse | null;
  unavailable: boolean;
  legacySource: boolean;
  state: "ready" | "idle" | "unavailable";
}

export function useExecutionApiLatency(): ExecutionApiLatencyState {
  const [snapshot, setSnapshot] = useState<ExecutionApiLatencyResponse | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const [legacySource, setLegacySource] = useState(false);
  const visible = usePageVisible();

  useEffect(() => {
    if (!visible) return;
    let disposed = false;
    let request: AbortController | null = null;
    const refresh = () => {
      request?.abort();
      request = new AbortController();
      void loadExecutionApiLatency(request.signal)
        .then((next) => {
          if (disposed) return;
          if (next.source !== "order_request") {
            setSnapshot(null);
            setLegacySource(true);
            setUnavailable(false);
            return;
          }
          setSnapshot(next);
          setLegacySource(false);
          setUnavailable(false);
        })
        .catch((reason: unknown) => {
          if (disposed || (reason instanceof DOMException && reason.name === "AbortError")) return;
          setUnavailable(true);
          setLegacySource(false);
        });
    };
    refresh();
    const timer = window.setInterval(refresh, 5_000);
    return () => {
      disposed = true;
      request?.abort();
      window.clearInterval(timer);
    };
  }, [visible]);

  const state = unavailable
    ? "unavailable"
    : snapshot?.items.some((item) => item.status !== "no_sample")
      ? "ready"
      : "idle";

  return { snapshot, unavailable, legacySource, state };
}

function ExecutionApiLatencyFooter({ latency }: { latency: ExecutionApiLatencyState }) {
  return (
    <footer
      className="execution-api-latency"
      data-state={latency.state}
      aria-label={t("延迟")}
    >
      <span className="execution-api-latency__title">
        <span aria-hidden="true" />
        
        {t("延迟")}
      </span>
      <ExecutionApiLatencyItems
        snapshot={latency.snapshot}
        unavailable={latency.unavailable}
        legacySource={latency.legacySource}
      />
    </footer>
  );
}

function ExecutionApiLatencyMobileTrigger({ latency }: { latency: ExecutionApiLatencyState }) {
  const [open, setOpen] = useState(false);

  return (
    <div className="mobile-execution-api-latency" data-state={latency.state}>
      <Popover
        placement="bottomRight"
        trigger="click"
        open={open}
        onOpenChange={setOpen}
        content={(
          <div className="mobile-execution-api-latency__panel">
            <div className="mobile-execution-api-latency__heading">
              <strong>{t("延迟")}</strong>
            </div>
            <ExecutionApiLatencyItems
              snapshot={latency.snapshot}
              unavailable={latency.unavailable}
              legacySource={latency.legacySource}
            />
          </div>
        )}
      >
        <Button
          className="mobile-execution-api-latency__trigger"
          variant="ghost"
          size="sm"
          type="button"
          aria-label={t("查看各交易所延迟")}
          aria-expanded={open}
        >
          <span aria-hidden="true" />
          
          {t("延迟")}
        </Button>
      </Popover>
    </div>
  );
}

function PanelHeader({
  title,
  count,
  action,
  secondaryAction,
}: {
  title: string;
  count?: number;
  action?: { label: string; onClick: () => void; icon?: ReactNode };
  secondaryAction?: { label: string; onClick: () => void; icon?: ReactNode };
}) {
  return (
    <header className="panel-header">
      <div className="panel-title">
        <h2>{title}</h2>
        {count !== undefined && count > 0 ? <span>{count}</span> : null}
      </div>
      {action || secondaryAction ? (
        <div className="panel-header__actions">
          {[secondaryAction, action].map((item) => item ? (
            <Button
              key={item.label}
              className="icon-button"
              size="sm"
              type="button"
              aria-label={item.label}
              title={item.label}
              onClick={item.onClick}
            >
              {item.icon === undefined ? <Plus size={16} weight="bold" /> : item.icon}
              {item.label}
            </Button>
          ) : null)}
        </div>
      ) : null}
    </header>
  );
}

function EmptyState({ query, label = t("无数据") }: { query: string; label?: string }) {
  return (
    <div className="empty-state">
      <p>{query ? t("没有匹配结果") : label}</p>
    </div>
  );
}

function ListToolbar({ children }: { children: ReactNode }) {
  return <div className="list-toolbar">{children}</div>;
}

function BackToList({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <Button className="back-button" variant="ghost" size="sm" type="button" onClick={onClick}>
      <ArrowLeft size={17} />
      {label}
    </Button>
  );
}

function OpportunityList({ items, query }: { items: OpportunityView[]; query: string }) {
  const [direction, setDirection] = useState<"all" | OpportunityView["direction"]>("all");
  const [sort, setSort] = useState<"spread" | "freshness">("spread");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const normalized = query.trim().toLocaleLowerCase();
  const selected = items.find((item) => item.id === selectedId);
  if (selected) {
    return (
      <div className="item-detail">
        <BackToList label={t("返回监控")} onClick={() => setSelectedId(null)} />
        <div className="item-detail__heading">
          <span>{selected.direction === "long_a_short_b" ? "+A−B" : "−A+B"}</span>
          <h3>{selected.symbol}</h3>
          <p>{t("当前展示的是两腿可执行 BBO 形成的扣费前毛价差，不代表已经达到策略开仓阈值。")}</p>
        </div>
        <dl className="detail-list">
          <div><dt>{t("毛价差")}</dt><dd>{formatSpreadPercent(selected.gross_spread_bps)}</dd></div>
          <div><dt>{t("行情年龄")}</dt><dd>{selected.age_ms.toLocaleString("zh-CN")} ms</dd></div>
          <div><dt>{t("观察时间")}</dt><dd>{formatTimestamp(selected.observed_at)}</dd></div>
        </dl>
        <div className="detail-legs">
          <OpportunityLeg marker="A" leg={selected.a_leg} />
          <OpportunityLeg marker="B" leg={selected.b_leg} />
        </div>
      </div>
    );
  }

  const filtered = items
    .filter((item) => direction === "all" || item.direction === direction)
    .filter((item) =>
      [
        item.symbol,
        item.a_leg.instrument,
        item.b_leg.instrument,
        VENUE_LABELS[item.a_leg.venue],
        VENUE_LABELS[item.b_leg.venue],
      ].some((value) => value.toLocaleLowerCase().includes(normalized)),
    )
    .sort((left, right) => sort === "spread"
      ? Number(right.gross_spread_bps) - Number(left.gross_spread_bps)
      : left.age_ms - right.age_ms);

  return (
    <div className="panel-content">
      <ListToolbar>
        <label>
          <span>{t("方向")}</span>
          <NativeSelect value={direction} onChange={(event) => setDirection(event.target.value as typeof direction)}>
            <option value="all">{t("全部方向")}</option>
            <option value="long_a_short_b">+A−B</option>
            <option value="short_a_long_b">−A+B</option>
          </NativeSelect>
        </label>
        <label>
          <span>{t("排序")}</span>
          <NativeSelect value={sort} onChange={(event) => setSort(event.target.value as typeof sort)}>
            <option value="spread">{t("价差优先")}</option>
            <option value="freshness">{t("最新行情")}</option>
          </NativeSelect>
        </label>
      </ListToolbar>
      {filtered.length === 0 ? <EmptyState query={query} /> : (
        <ul className="data-list">
          {filtered.map((item) => (
            <li className="opportunity-row" key={item.id}>
              <button className="data-row-button" type="button" onClick={() => setSelectedId(item.id)}>
                <div className="opportunity-legs">
                  <OpportunityLeg marker="A" leg={item.a_leg} />
                  <div className="opportunity-spread">
                    <span>{item.direction === "long_a_short_b" ? "+A−B" : "−A+B"}</span>
                    <strong>
                      <small>{t("价差")}</small>
                      {formatSpreadPercent(item.gross_spread_bps)}
                    </strong>
                    <span>{item.age_ms.toLocaleString("zh-CN")} ms</span>
                  </div>
                  <OpportunityLeg marker="B" leg={item.b_leg} />
                </div>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function OpportunityLeg({ marker, leg }: { marker: "A" | "B"; leg: OpportunityView["a_leg"] }) {
  const marketLabel = opportunityMarketLabel(leg.venue, leg.market_type, leg.instrument);
  return (
    <div className="opportunity-leg">
      <div className="opportunity-leg__identity">
        <strong title={`${leg.instrument} · ${marketLabel}`}>
          <span className="opportunity-leg__marker">{marker}</span>
          <span className="opportunity-leg__instrument">{leg.instrument}</span>
          <span className="opportunity-leg__market">· {marketLabel}</span>
        </strong>
        <small>{VENUE_LABELS[leg.venue]}</small>
      </div>
      <div className="opportunity-leg__quote">
        <output aria-label={t("{0} 价格 {1}", [marker, leg.price])} title={t("价格：{0}", [leg.price])}>{formatPrice(leg.price)}</output>
        <small aria-label={t("{0} 可用数量 {1}", [marker, leg.size])} title={t("可用数量：{0}", [leg.size])}>{formatQuantity(leg.size)}</small>
      </div>
    </div>
  );
}

function opportunityMarketLabel(
  venue: Venue,
  marketType: AccountMarketType,
  instrument: string,
): string {
  if (venue === "hyperliquid" && marketType === "futures") return t("永续合约");
  if (marketType === "usdm_futures") return t("U 本位永续");
  if (marketType === "swap") return t("U 本位永续");
  if (marketType === "futures" && /(?:USDT|USDC)/i.test(instrument)) return t("U 本位合约");
  return MARKET_LABELS[marketType];
}

function formatSpreadPercent(value: string | number): string {
  const numeric = Number(value);
  if (!Number.isFinite(numeric)) return String(value);
  const percentage = numeric / 100;
  return `${percentage > 0 ? "+" : ""}${percentage.toLocaleString("zh-CN", { maximumFractionDigits: 4 })}%`;
}

function spreadEquivalent(valueBps: string): string {
  const numeric = Number(valueBps);
  if (valueBps === "" || !Number.isFinite(numeric)) return "";
  return `${(numeric / 100).toLocaleString("zh-CN", { maximumFractionDigits: 4 })}% · ${numeric.toLocaleString("zh-CN", { maximumFractionDigits: 4 })} bps`;
}

function formatPrice(value: string): string {
  const numeric = Number(value);
  if (!Number.isFinite(numeric)) return value;
  return numeric.toLocaleString("zh-CN", { maximumFractionDigits: 8 });
}

function formatQuantity(value: string): string {
  const numeric = Number(value);
  if (!Number.isFinite(numeric)) return value;
  return numeric.toLocaleString("zh-CN", { maximumFractionDigits: 8 });
}

type AccountLoadState<T> =
  | { status: "loading" }
  | { status: "ready"; value: T }
  | { status: "error"; message: string };

type AccountStateById = Record<string, AccountLoadState<AccountStateView>>;
type AccountEquityById = Record<string, AccountLoadState<AccountEquityView>>;

function accountLoadError(reason: unknown, fallback: string): string {
  return reason instanceof Error ? reason.message : fallback;
}

function accountHasExchangeIdentity(account: AccountView): boolean {
  return account.exchange_account_id.trim().length > 0;
}

async function loadAccountStates(
  accounts: AccountView[],
  signal: AbortSignal,
): Promise<AccountStateById> {
  const entries = await Promise.all(accounts
    .filter(accountHasExchangeIdentity)
    .map(async (account) => {
      try {
        return [account.id, { status: "ready", value: await getAccountState(account.id, signal) }] as const;
      } catch (reason: unknown) {
        if (reason instanceof DOMException && reason.name === "AbortError") throw reason;
        return [account.id, { status: "error", message: accountLoadError(reason, t("账户状态读取失败")) }] as const;
      }
    }));
  return Object.fromEntries(entries);
}

async function loadAccountEquities(
  accounts: AccountView[],
  signal: AbortSignal,
): Promise<AccountEquityById> {
  const entries = await Promise.all(accounts
    .filter(accountHasExchangeIdentity)
    .map(async (account) => {
      try {
        return [account.id, { status: "ready", value: await getAccountEquity(account, signal) }] as const;
      } catch (reason: unknown) {
        if (reason instanceof DOMException && reason.name === "AbortError") throw reason;
        return [account.id, { status: "error", message: accountLoadError(reason, t("统一账户权益读取失败")) }] as const;
      }
    }));
  return Object.fromEntries(entries);
}

function accountBalanceLabel(
  account: AccountView,
  state: AccountLoadState<AccountStateView> | undefined,
): string {
  if (!accountHasExchangeIdentity(account)) return t("验证账户后读取余额");
  if (!state) return t("余额等待账户快照");
  if (state.status === "loading") return t("余额读取中");
  if (state.status === "error") return t("余额暂不可用：{0}", [state.message]);
  if (state.value.revision === 0) return t("余额等待账户快照");
  if (state.value.balances.length === 0) return t("余额暂无非零资产");
  const balances = state.value.balances.map((balance) =>
    t("{0} {1} {2}（可用 {3}）", [marketLabel(account.venue, balance.key.market_type), balance.key.asset, formatQuantity(balance.total), formatQuantity(balance.available)]),
  );
  return t("余额 {0}", [balances.join(" · ")]);
}

function accountEquityLabel(
  account: AccountView,
  equity: AccountLoadState<AccountEquityView> | undefined,
): string {
  if (!accountHasExchangeIdentity(account)) return t("验证账户后读取权益");
  if (!equity || equity.status === "loading") return t("统一账户权益读取中");
  if (equity.status === "error") return t("统一账户权益暂不可用：{0}", [equity.message]);
  const preferred = account.wallet_profile === "binance_portfolio" ? "统一账户" : undefined;
  const wallet = (preferred && equity.value.items.find((item) => item.name === preferred)) ?? equity.value.items[0];
  return wallet?.equity === null || wallet?.equity === undefined
    ? t("钱包权益暂不可用")
    : t("{0}权益 {1}", [wallet.name, formatQuantity(String(wallet.equity))]);
}

/// 列表行用的权益数值。完整描述仍由 accountEquityLabel 提供给 title。
function accountEquityValue(
  account: AccountView,
  equity: AccountLoadState<AccountEquityView> | undefined,
): { name: string; value: string } | null {
  if (!accountHasExchangeIdentity(account)) return null;
  if (!equity || equity.status !== "ready") return null;
  const preferred = account.wallet_profile === "binance_portfolio" ? "统一账户" : undefined;
  const wallet = (preferred && equity.value.items.find((item) => item.name === preferred)) ?? equity.value.items[0];
  if (wallet?.equity === null || wallet?.equity === undefined) return null;
  return { name: wallet.name, value: formatQuantity(String(wallet.equity)) };
}

function accountEquityFallback(
  account: AccountView,
  equity: AccountLoadState<AccountEquityView> | undefined,
): string {
  if (!accountHasExchangeIdentity(account)) return t("验证账户后读取权益");
  if (!equity || equity.status === "loading") return t("权益读取中");
  if (equity.status === "error") return t("权益读取失败");
  return t("权益暂不可用");
}

/// 列表行用的余额摘要：可见文本保留加载和失败状态，完整资产明细留在 title 里。
function accountBalanceSummary(
  account: AccountView,
  state: AccountLoadState<AccountStateView> | undefined,
): string {
  if (!accountHasExchangeIdentity(account)) return t("验证账户后读取余额");
  if (!state || state.status === "loading") return t("余额读取中");
  if (state.status === "error") return t("余额读取失败");
  if (state.value.revision === 0) return t("等待账户快照");
  if (state.value.balances.length === 0) return t("暂无非零余额");
  return state.value.balances
    .map((balance) => `${balance.key.asset} ${formatQuantity(balance.total)}`)
    .join(" · ");
}

function OpportunityComposer({
  onClose,
  opportunity,
}: {
  onClose: () => void;
  opportunity?: OpportunityView;
}) {
  const [first, setFirst] = useState<RegisteredMarketView | null>(() => opportunity ? {
    venue: opportunity.a_leg.venue,
    market_type: opportunity.a_leg.market_type,
    instrument: opportunity.a_leg.instrument,
  } : null);
  const [second, setSecond] = useState<RegisteredMarketView | null>(() => opportunity ? {
    venue: opportunity.b_leg.venue,
    market_type: opportunity.b_leg.market_type,
    instrument: opportunity.b_leg.instrument,
  } : null);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [thresholdUnit, setThresholdUnit] = useState<SpreadInputUnit>("percent");
  const [thresholdValue, setThresholdValue] = useState(() => (
    spreadValueForDisplay(String(opportunity?.key_spread_threshold_bps ?? ""), "percent")
  ));
  const thresholdBps = spreadValueToBps(thresholdValue, thresholdUnit);
  const changeThresholdUnit = (nextUnit: SpreadInputUnit) => {
    setThresholdValue(spreadValueForDisplay(thresholdBps, nextUnit));
    setThresholdUnit(nextUnit);
  };

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!first || !second || marketIdentity(first) === marketIdentity(second)) {
      setError(t("请选择两个不同的行情市场。"));
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      const data = new FormData(event.currentTarget);
      const threshold = String(data.get("key_spread_threshold_bps") ?? "").trim();
      const firstLeg = {
        venue: first.venue,
        market_type: first.market_type,
        instrument: first.instrument,
      };
      const secondLeg = {
        venue: second.venue,
        market_type: second.market_type,
        instrument: second.instrument,
      };
      const request = {
        first: firstLeg,
        second: secondLeg,
        key_spread_threshold_bps: threshold || null,
      };
      if (opportunity) {
        // 两腿不变时保留比值回归基准；换了腿则清空，由工作台按新两腿的首份行情重新写入。
        const sameLegs = [[opportunity.a_leg, firstLeg], [opportunity.b_leg, secondLeg]].every(([o, n]) => o.venue === n.venue && o.market_type === n.market_type && o.instrument === n.instrument);
        await updateOpportunity(opportunity.id, { ...request, regression_ratio: sameLegs ? opportunity.regression_ratio ?? null : null });
      } else {
        await createOpportunity(request);
      }
      onClose();
    } catch (reason: unknown) {
      setError(reason instanceof Error ? reason.message : t("监控{0}失败，请重试。", [opportunity ? t("更新") : t("创建")]));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="config-form config-form--watch">
      <WorkspaceModalHeader
        title={opportunity ? t("修改监控") : t("添加监控")}
        subtitle={t("使用公开行情，不要求绑定交易账户，也不预设买卖方向或滑点")}
        onClose={onClose}
      />
      <div className="config-form__body">
        <form className="account-form watch-composer__form" onSubmit={submit} autoComplete="off">
          <fieldset disabled={submitting}>
            <section className="hedging-form-section">
              <div className="hedging-form-section__heading">
                <strong>{t("交易组合")}</strong>
                <span>{t("币对、交易所与市场类型始终成组展示")}</span>
              </div>
              <div className="watch-composer__legs">
                <MarketPicker leg="A" value={first} onChange={setFirst} />
                <MarketPicker leg="B" value={second} onChange={setSecond} />
              </div>
            </section>

            <section className="hedging-form-section">
              <div className="hedging-form-section__heading">
                <strong>{t("关键点阈值")}</strong>
                <span>{t("可选")}</span>
              </div>
              <div className="spread-threshold-inputs watch-spread-threshold-inputs">
                <div className="spread-unit-control">
                  <span>{t("输入单位")}</span>
                  <Segmented
                    aria-label={t("监控价差输入单位")}
                    size="small"
                    value={thresholdUnit}
                    options={[
                      { label: t("百分比 (%)"), value: "percent" },
                      { label: "bps", value: "bps" },
                    ]}
                    onChange={(value) => changeThresholdUnit(value as SpreadInputUnit)}
                  />
                </div>
                <label>
                  <span>{t("越线记录阈值")}</span>
                  <UnitField unit={thresholdUnit === "percent" ? "%" : "bps"}>
                    <Input
                      aria-label={t("越线记录阈值（{0}）", [thresholdUnit === "percent" ? "%" : "bps"])}
                      type="number"
                      min="0"
                      step="any"
                      placeholder={thresholdUnit === "percent" ? t("例如 0.2") : t("例如 20")}
                      value={thresholdValue}
                      onChange={(event) => setThresholdValue(event.target.value)}
                    />
                  </UnitField>
                  {thresholdBps ? <small className="spread-value-equivalent">{spreadEquivalent(thresholdBps)}</small> : null}
                  <small>{t("任一方向从阈值下方越过时保存完整双腿 BBO；每个 1 分钟桶的最高/最低瞬间也会保留。")}</small>
                </label>
                <input type="hidden" name="key_spread_threshold_bps" value={thresholdBps} />
              </div>
            </section>

            {error ? <div className="form-error" role="alert"><span>{error}</span></div> : null}

            <div className="hedging-composer__actions">
              <span>{opportunity ? t("保存后保留监控 ID 与已有价差历史。") : t("添加后立即开始接收两腿公开行情。")}</span>
              <Button variant="ghost" size="sm" type="button" onClick={onClose}>{t("取消")}</Button>
              <Button className="submit-button" size="sm" type="submit">
                {submitting ? t("正在{0}…", [opportunity ? t("保存") : t("添加")]) : opportunity ? t("保存修改") : t("添加监控")}
              </Button>
            </div>
          </fieldset>
        </form>
      </div>
    </div>
  );
}

function MarketPicker({
  leg,
  value,
  onChange,
}: {
  leg: "A" | "B";
  value: RegisteredMarketView | null;
  onChange: (value: RegisteredMarketView | null) => void;
}) {
  const selected = value ?? undefined;
  const [query, setQuery] = useState(selected?.instrument ?? "");

  useEffect(() => {
    if (selected) {
      setQuery(selected.instrument);
    }
  }, [selected]);

  return (
    <div className="market-picker" data-leg={leg}>
      <InstrumentCombobox
        leg={leg}
        selected={selected}
        query={query}
        onQueryChange={setQuery}
        onChange={onChange}
      />
    </div>
  );
}

function InstrumentCombobox({
  leg,
  selected,
  query,
  onQueryChange,
  onChange,
}: {
  leg: "A" | "B";
  selected: RegisteredMarketView | undefined;
  query: string;
  onQueryChange: (value: string) => void;
  onChange: (value: RegisteredMarketView | null) => void;
}) {
  const listboxId = useId();
  const comboboxRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [activeIndex, setActiveIndex] = useState(0);
  const [remoteMatches, setRemoteMatches] = useState<RegisteredMarketView[]>([]);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState(false);
  const [menuLayout, setMenuLayout] = useState<InstrumentMenuLayout>({
    placement: "bottom",
    maxHeight: INSTRUMENT_OPTIONS_MAX_HEIGHT,
    left: 0,
    top: 0,
    bottom: undefined,
    width: 0,
  });
  const normalizedQuery = query.trim().toLocaleLowerCase();
  const matches = remoteMatches;
  const activeOption = matches[activeIndex];

  useEffect(() => {
    const controller = new AbortController();
    const timer = window.setTimeout(() => {
      setSearching(true);
      setSearchError(false);
      void searchMarkets(query, controller.signal)
        .then((page) => {
          setRemoteMatches(page.items);
          setActiveIndex(0);
        })
        .catch((reason: unknown) => {
          if (reason instanceof DOMException && reason.name === "AbortError") return;
          setRemoteMatches([]);
          setSearchError(true);
        })
        .finally(() => {
          if (!controller.signal.aborted) setSearching(false);
        });
    }, 150);
    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [query]);

  useLayoutEffect(() => {
    if (!open) return;

    const updateMenuLayout = () => {
      const combobox = comboboxRef.current;
      if (!combobox) return;
      const next = resolveInstrumentMenuLayout(
        combobox.getBoundingClientRect(),
        window.visualViewport,
      );
      setMenuLayout((current) => (
        current.placement === next.placement
          && current.maxHeight === next.maxHeight
          && current.left === next.left
          && current.top === next.top
          && current.bottom === next.bottom
          && current.width === next.width
          ? current
          : next
      ));
    };

    updateMenuLayout();
    window.addEventListener("resize", updateMenuLayout);
    window.addEventListener("scroll", updateMenuLayout, true);
    window.visualViewport?.addEventListener("resize", updateMenuLayout);
    window.visualViewport?.addEventListener("scroll", updateMenuLayout);
    return () => {
      window.removeEventListener("resize", updateMenuLayout);
      window.removeEventListener("scroll", updateMenuLayout, true);
      window.visualViewport?.removeEventListener("resize", updateMenuLayout);
      window.visualViewport?.removeEventListener("scroll", updateMenuLayout);
    };
  }, [open]);

  const select = (market: RegisteredMarketView) => {
    onQueryChange(market.instrument);
    onChange(market);
    setOpen(false);
  };

  return (
    <label>
      <span>{leg}  {t("腿币对")}</span>
      <div className="instrument-combobox" ref={comboboxRef}>
        <Input
          type="search"
          role="combobox"
          aria-autocomplete="list"
          aria-expanded={open}
          aria-controls={listboxId}
          aria-activedescendant={open && activeOption ? `${listboxId}-${activeIndex}` : undefined}
          value={query}
          placeholder="BTC / BTCUSDT"
          required
          onFocus={() => setOpen(true)}
          onBlur={() => setOpen(false)}
          onChange={(event) => {
            onQueryChange(event.target.value);
            onChange(null);
            setActiveIndex(0);
            setOpen(true);
          }}
          onKeyDown={(event) => {
            if (event.key === "ArrowDown") {
              event.preventDefault();
              setOpen(true);
              setActiveIndex((current) => Math.min(current + 1, Math.max(matches.length - 1, 0)));
            } else if (event.key === "ArrowUp") {
              event.preventDefault();
              setActiveIndex((current) => Math.max(current - 1, 0));
            } else if (event.key === "Enter" && open && activeOption) {
              event.preventDefault();
              select(activeOption);
            } else if (event.key === "Escape") {
              setOpen(false);
            }
          }}
        />
        {selected ? (
          <small
            className="market-picker__selected-meta"
            aria-label={t("{0} 腿已选择 {1}，{2}，{3}", [leg, selected.instrument, VENUE_LABELS[selected.venue], marketLabel(selected.venue, selected.market_type)])}
          >
            <strong>{VENUE_LABELS[selected.venue]}</strong>
            <span>·</span>
            <span>{marketLabel(selected.venue, selected.market_type)}</span>
          </small>
        ) : null}
        {open ? createPortal((
          <ul
            className="instrument-options instrument-options--portal"
            id={listboxId}
            role="listbox"
            data-placement={menuLayout.placement}
            style={{
              maxHeight: menuLayout.maxHeight,
              left: menuLayout.left,
              top: menuLayout.top,
              bottom: menuLayout.bottom,
              width: menuLayout.width,
            }}
          >
            {matches.length > 0 ? matches.map((market, index) => (
              <li
                id={`${listboxId}-${index}`}
                key={`${marketRouteKey(market)}:${market.instrument}`}
                role="option"
                aria-selected={index === activeIndex}
                onMouseDown={(event) => event.preventDefault()}
                onMouseEnter={() => setActiveIndex(index)}
                onClick={() => select(market)}
              >
                <span className="instrument-option__copy">
                  <strong>{market.instrument}</strong>
                  <small>
                    {VENUE_LABELS[market.venue]} · {marketLabel(market.venue, market.market_type)}
                  </small>
                </span>
                <small className="instrument-option__hint">{index === activeIndex ? "Enter" : ""}</small>
              </li>
            )) : (
              <li className="instrument-options__empty">
                {searching
                  ? t("正在查询交易所币对目录…")
                  : searchError
                    ? t("币对搜索失败，请稍后重试")
                    : normalizedQuery
                      ? t("没有找到“{0}”", [query.trim()])
                      : t("目录中没有已注册币对")}
              </li>
            )}
          </ul>
        ), document.body) : null}
      </div>
    </label>
  );
}

const INSTRUMENT_OPTIONS_MAX_HEIGHT = 360;
const INSTRUMENT_OPTIONS_GAP = 4;
const INSTRUMENT_OPTIONS_VIEWPORT_GUTTER = 8;

interface InstrumentMenuLayout {
  placement: "top" | "bottom";
  maxHeight: number;
  left: number;
  top: number | undefined;
  bottom: number | undefined;
  width: number;
}

function resolveInstrumentMenuLayout(
  combobox: DOMRect,
  visualViewport: VisualViewport | null,
): InstrumentMenuLayout {
  // 菜单通过 Portal 脱离弹窗滚动区；这里只按真实可见视口选择上下方向，
  // 否则短监控表单会把结果压到约 170px，即使 CSS 的 max-height 更大也无效。
  const viewportLeft = visualViewport?.offsetLeft ?? 0;
  const viewportRight = viewportLeft + (visualViewport?.width ?? window.innerWidth);
  const viewportTop = visualViewport?.offsetTop ?? 0;
  const viewportBottom = viewportTop + (visualViewport?.height ?? window.innerHeight);
  const reservedSpace = INSTRUMENT_OPTIONS_GAP + INSTRUMENT_OPTIONS_VIEWPORT_GUTTER;
  const spaceAbove = Math.max(0, combobox.top - viewportTop - reservedSpace);
  const spaceBelow = Math.max(0, viewportBottom - combobox.bottom - reservedSpace);
  const placement = spaceBelow >= INSTRUMENT_OPTIONS_MAX_HEIGHT || spaceBelow >= spaceAbove
    ? "bottom"
    : "top";
  const availableHeight = placement === "bottom" ? spaceBelow : spaceAbove;
  const maxHeight = Math.floor(Math.min(INSTRUMENT_OPTIONS_MAX_HEIGHT, availableHeight));
  const width = Math.min(combobox.width, viewportRight - viewportLeft - 2 * INSTRUMENT_OPTIONS_VIEWPORT_GUTTER);
  const left = Math.min(
    Math.max(combobox.left, viewportLeft + INSTRUMENT_OPTIONS_VIEWPORT_GUTTER),
    viewportRight - width - INSTRUMENT_OPTIONS_VIEWPORT_GUTTER,
  );
  return {
    placement,
    maxHeight,
    left,
    top: placement === "bottom" ? combobox.bottom + INSTRUMENT_OPTIONS_GAP : undefined,
    bottom: placement === "top" ? window.innerHeight - combobox.top + INSTRUMENT_OPTIONS_GAP : undefined,
    width,
  };
}

function marketRouteKey(market: Pick<RegisteredMarketView, "venue" | "market_type">): string {
  return `${market.venue}:${market.market_type}`;
}

function marketIdentity(market: RegisteredMarketView): string {
  return `${marketRouteKey(market)}:${market.instrument}`;
}

function suggestedHedgingMarkets(opportunity: OpportunityView): HedgingComposerPrefill {
  const long = opportunity.direction === "long_a_short_b" ? opportunity.a_leg : opportunity.b_leg;
  const short = opportunity.direction === "long_a_short_b" ? opportunity.b_leg : opportunity.a_leg;
  return {
    long: {
      venue: long.venue,
      market_type: long.market_type,
      instrument: long.instrument,
    },
    short: {
      venue: short.venue,
      market_type: short.market_type,
      instrument: short.instrument,
    },
  };
}

export function RecordList({ items }: { items: RecordView[] }) {
  const [kind, setKind] = useState<"all" | RecordView["kind"]>("all");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selected = items.find((item) => item.id === selectedId);
  if (selected) {
    return (
      <div className="item-detail">
        <BackToList label={t("返回记录")} onClick={() => setSelectedId(null)} />
        <div className="item-detail__heading">
          <span>{RECORD_KIND_LABELS[selected.kind]}</span>
          <h3>{selected.summary}</h3>
          <p>{formatTimestamp(selected.occurred_at)}</p>
        </div>
        <dl className="detail-list">
          <div><dt>{t("事实 ID")}</dt><dd title={selected.id}>{selected.id}</dd></div>
          <div><dt>{t("事实类型")}</dt><dd>{RECORD_KIND_LABELS[selected.kind]}</dd></div>
          <div><dt>{t("发生时间")}</dt><dd>{formatTimestamp(selected.occurred_at)}</dd></div>
        </dl>
        <p className="detail-notice">{t("记录来自 SQLite 不可变事实账本；当前接口只暴露摘要，逐笔金额和关联订单将在游标详情接口接入后显示。")}</p>
      </div>
    );
  }

  const filtered = items.filter((item) => kind === "all" || item.kind === kind);

  return (
    <div className="panel-content">
      <div className="record-toolbar">
          <div className="record-filters" role="group" aria-label={t("记录类型")}>
            {RECORD_FILTERS.map((filter) => (
              <button
                key={filter.id}
                type="button"
                aria-pressed={kind === filter.id}
                onClick={() => setKind(filter.id)}
              >
                {filter.label}
              </button>
            ))}
          </div>
      </div>
        <TradingGrid
          className="record-grid"
          height="100%"
          rows={filtered}
          columns={RECORD_COLUMNS}
          emptyLabel={t("暂无交易记录")}
          getRowId={({ data }) => data.id}
          onRowClicked={({ data }) => data && setSelectedId(data.id)}
        />
    </div>
  );
}

interface PositionGridRow {
  account: AccountView;
  position: AccountPositionView;
}

const POSITION_SIDE_LABELS: Record<AccountPositionView["key"]["side"], string> = {
  one_way: t("净持仓"),
  long: t("多仓"),
  short: t("空仓"),
};

const POSITION_SIDE_HELP: Record<AccountPositionView["key"]["side"], string> = {
  one_way: t("交易所合并记录，不拆分多仓和空仓"),
  long: t("交易所独立记录的多头仓位"),
  short: t("交易所独立记录的空头仓位"),
};

function positionPrice(value: string | null, marketType: AccountMarketType): string {
  if (value !== null) {
    return value;
  }
  return marketType === "spot" || marketType === "cross_ex_spot" || marketType === "stock"
    ? t("不适用")
    : t("未提供");
}

const POSITION_COLUMNS: ColDef<PositionGridRow>[] = [
  {
    colId: "market",
    headerName: t("市场"),
    flex: 1.15,
    minWidth: 110,
    valueGetter: ({ data }) => data?.position.key.instrument ?? "",
    cellRenderer: ({ data }: { data?: PositionGridRow }) => data ? (
      <div
        className="position-grid__cell position-grid__market"
        title={`${VENUE_LABELS[data.account.venue]} / ${marketLabel(data.account.venue, data.position.key.market_type)} / ${data.account.alias}`}
      >
        <strong>{data.position.key.instrument}</strong>
        <span>{VENUE_LABELS[data.account.venue]} / {marketLabel(data.account.venue, data.position.key.market_type)} / {data.account.alias}</span>
      </div>
    ) : null,
  },
  {
    colId: "position",
    headerName: t("持仓"),
    flex: 1,
    minWidth: 94,
    valueGetter: ({ data }) => data?.position.quantity ?? "",
    cellRenderer: ({ data }: { data?: PositionGridRow }) => {
      if (!data) {
        return null;
      }
      const sideLabel = POSITION_SIDE_LABELS[data.position.key.side];
      const leverage = data.position.leverage ? t("，杠杆 {0}x", [data.position.leverage]) : "";
      return (
        <div
          className="position-grid__cell position-grid__position"
          title={t("数量：{0}；类型：{1}（{2}）{3}", [data.position.quantity, sideLabel, POSITION_SIDE_HELP[data.position.key.side], leverage])}
        >
          <span><small>{t("数量")}</small><strong>{data.position.quantity}</strong></span>
          <span><small>{t("类型")}</small><strong>{sideLabel}{data.position.leverage ? ` ${data.position.leverage}x` : ""}</strong></span>
        </div>
      );
    },
  },
  {
    colId: "prices",
    headerName: t("成本 / 风险"),
    flex: 1.1,
    minWidth: 108,
    valueGetter: ({ data }) => data?.position.entry_price ?? "",
    cellRenderer: ({ data }: { data?: PositionGridRow }) => {
      if (!data) {
        return null;
      }
      const entryPrice = positionPrice(data.position.entry_price, data.position.key.market_type);
      const liquidationPrice = positionPrice(data.position.liquidation_price, data.position.key.market_type);
      return (
        <div
          className="position-grid__cell position-grid__prices"
          title={t("开仓均价：{0}；强平价格：{1}", [entryPrice, liquidationPrice])}
        >
          <span><small>{t("开仓均价")}</small><strong>{entryPrice}</strong></span>
          <span><small>{t("强平价格")}</small><strong>{liquidationPrice}</strong></span>
        </div>
      );
    },
  },
];

function PositionList({ rows, accountCount, loading, errors }: {
  rows: PositionGridRow[];
  accountCount: number;
  loading: boolean;
  errors: string[];
}) {
  return (
    <div className="position-surface">
      <div className="position-surface__heading">
        <span className="position-surface__status" data-ready={accountCount > 0} />
        <span>
          <h3>{t("当前持仓")}</h3>
          <p>{accountCount > 0 ? t("{0} 个非零仓位", [rows.length]) : t("尚未绑定交易账户")}</p>
        </span>
      </div>
      {errors.map((error) => <p key={error} className="form-message form-message--error" role="alert">{error}</p>)}
      <TradingGrid
        className="position-grid"
        rows={rows}
        columns={POSITION_COLUMNS}
        emptyLabel={loading ? t("正在读取持仓…") : errors.length > 0 ? t("部分账户持仓读取失败") : accountCount > 0 ? t("AccountMirror 当前没有非零仓位") : t("添加并验证账户后显示只读仓位")}
        getRowId={({ data }) => `${data.account.id}:${data.position.key.market_type}:${data.position.key.instrument}:${data.position.key.side}`}
        rowHeight={50}
        suppressHorizontalScroll
      />
    </div>
  );
}

const EPISODE_STATUS_LABELS: Record<EpisodeStatus, string> = {
  open: t("进行中"),
  settling: t("终局对账中"),
  closed: t("已结算"),
};

function profitTime(timestamp: number | null): string {
  return timestamp === null ? "--" : new Date(timestamp).toLocaleString("zh-CN", { timeZone: "Asia/Shanghai", hour12: false });
}

const EPISODE_COLUMNS: ColDef<EpisodeReadView>[] = [
  {
    headerName: t("币种"), minWidth: 160, flex: 1,
    valueGetter: ({ data }) => data ? `${data.longPair?.base ?? data.episode.long.pair} / ${data.shortPair?.base ?? data.episode.short.pair}` : "",
    cellRenderer: ({ data, value }: { data?: EpisodeReadView; value: string }) => data
      ? <div className="profit-pair" title={`${data.episode.long.pair} / ${data.episode.short.pair}`}><strong>{value}</strong><small>{EPISODE_STATUS_LABELS[data.episode.status]}</small></div> : null,
  },
  {
    headerName: t("利润"), width: 160,
    valueGetter: ({ data }) => data ? episodeNetProfit(data.episode) : null,
    cellRenderer: ({ data, value }: { data?: EpisodeReadView; value: number | null }) => data
      ? <div className="profit-amount"><strong data-profit={value === null ? undefined : value < 0 ? "loss" : "gain"}>{formatEpisodeAmount(value)}</strong><small>{episodeCurrency(data) ?? t("币种待确认")}{data.episode.status !== "closed" ? t(" · 暂计") : ""}</small></div> : null,
  },
  {
    headerName: t("交易所"), minWidth: 180, flex: 1,
    valueGetter: ({ data }) => data ? `${arbiternMarketName(data.episode.long.market)} / ${arbiternMarketName(data.episode.short.market)}` : "",
    cellRenderer: ({ data }: { data?: EpisodeReadView }) => data
      ? <div className="profit-venues">{[data.episode.long, data.episode.short].map((leg, index) => <span key={index} title={`${index === 0 ? "A" : "B"} · ${leg.pair}`}>{arbiternMarketName(leg.market)}</span>)}</div> : null,
  },
  {
    headerName: t("时间（北京时间）"), width: 202,
    valueGetter: ({ data }) => data?.episode.closeTime ?? data?.episode.openTime,
    cellRenderer: ({ data }: { data?: EpisodeReadView }) => data
      ? <div className="profit-times"><span>{t("开始：")}{profitTime(data.episode.openTime)}</span><span>{t("结算：")}{profitTime(data.episode.closeTime)}</span></div> : null,
  },
  {
    headerName: t("备注（点击查看详情）"), minWidth: 250, flex: 2, sortable: false,
    cellRenderer: ({ data }: { data?: EpisodeReadView }) => data
      ? <div className="profit-notes"><span>{t("交易盈亏")} {formatEpisodeAmount(nullableTotal([episodeLegRealized(data.episode, "long"), episodeLegRealized(data.episode, "short")]))}</span><span>{t("手续费")} {formatEpisodeAmount(nullableTotal([data.episode.longFee, data.episode.shortFee]))}  {t("· 资金费")} {formatEpisodeAmount(nullableTotal([data.episode.longFunding, data.episode.shortFunding]))}</span></div> : null,
  },
];

export function EpisodeList({ hedgingId }: { hedgingId?: string }) {
  const [items, setItems] = useState<EpisodeReadView[]>([]);
  const [status, setStatus] = useState<"all" | EpisodeStatus>("all");
  const [date, setDate] = useState("");
  const [currency, setCurrency] = useState("USDT");
  const [mode, setMode] = useState<"month" | "all">("month");
  const [pageNumber, setPageNumber] = useState(1);
  const [profitSort, setProfitSort] = useState<"asc" | "desc" | null>(null);
  const [pageSize, setPageSize] = useState(20);
  const [refreshKey, setRefreshKey] = useState(0);
  const [refreshing, setRefreshing] = useState(true);
  const [updatedAt, setUpdatedAt] = useState<number | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [selected, setSelected] = useState<EpisodeReadView | null>(null);
  const [fills, setFills] = useState<EpisodeFillView[]>([]);
  const [fundings, setFundings] = useState<EpisodeFundingView[]>([]);
  const [fillCursor, setFillCursor] = useState<EpisodeEventCursor | null>(null);
  const [fundingCursor, setFundingCursor] = useState<EpisodeEventCursor | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    let timer: number | undefined;
    // Read a complete projection before publishing totals; one request chain owns
    // its refresh timer and is cancelled when the page or strategy scope changes.
    // ponytail: full history in memory; move aggregation server-side if history size makes this slow.
    const refresh = async () => {
      setRefreshing(true);
      try {
        const rows = new Map<string, EpisodeReadView>();
        let cursor: EpisodeCursor | undefined;
        do {
          const result = await listEpisodes({ hedging: hedgingId, limit: 200, cursor }, controller.signal);
          if (controller.signal.aborted) return;
          for (const item of result.items) rows.set(item.episode.id, item);
          cursor = result.cursor ?? undefined;
        } while (cursor);
        const next = [...rows.values()];
        setItems(next);
        setUpdatedAt(Date.now());
        setListError(null);
        setSelected((current) => current ? rows.get(current.episode.id) ?? current : null);
      } catch (cause) {
        if (!controller.signal.aborted) setListError(cause instanceof Error ? cause.message : t("利润读取失败"));
      } finally {
        if (!controller.signal.aborted) {
          setRefreshing(false);
          timer = window.setTimeout(() => void refresh(), 30_000);
        }
      }
    };
    void refresh();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [hedgingId, refreshKey]);

  const currencies = [...new Set(items.map(episodeProfitCurrency).filter((value): value is string => value !== null))].sort();
  const selectedCurrency = currencies.includes(currency) ? currency : currencies[0] ?? "USDT";
  const totals = updatedAt === null || listError ? null : summarizeProfit(items, selectedCurrency, mode, updatedAt);
  const filtered = items.filter((row) => (status === "all" || row.episode.status === status)
    && (episodeProfitCurrency(row) === selectedCurrency || episodeProfitCurrency(row) === null)
    && (!date || (row.episode.status === "closed"
      ? row.episode.closeTime !== null && beijingDay(row.episode.closeTime) === date
      : beijingDay(row.episode.openTime) === date)))
    .sort((a, b) => {
      if (!profitSort) return (b.episode.closeTime ?? b.episode.openTime) - (a.episode.closeTime ?? a.episode.openTime);
      const left = episodeNetProfit(a.episode), right = episodeNetProfit(b.episode);
      return left === null ? (right === null ? 0 : 1) : right === null ? -1 : (left - right) * (profitSort === "asc" ? 1 : -1);
    });
  const currentPage = Math.min(pageNumber, Math.max(1, Math.ceil(filtered.length / pageSize)));
  const visibleRows = filtered.slice((currentPage - 1) * pageSize, currentPage * pageSize);
  const summaryAmount = (value: number | null | undefined) => value == null ? "--" : value.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 });

  useEffect(() => {
    if (!selected) {
      setFills([]);
      setFundings([]);
      setFillCursor(null);
      setFundingCursor(null);
      return;
    }
    const controller = new AbortController();
    void Promise.all([
      getEpisode(selected.episode.id, controller.signal),
      listEpisodeFills(selected.episode.id, undefined, controller.signal),
      listEpisodeFundings(selected.episode.id, undefined, controller.signal),
    ])
      .then(([episode, fillPage, fundingPage]) => {
        if (controller.signal.aborted) return;
        setSelected(episode);
        setFills(fillPage.items);
        setFundings(fundingPage.items);
        setFillCursor(fillPage.cursor);
        setFundingCursor(fundingPage.cursor);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (!(cause instanceof DOMException && cause.name === "AbortError")) {
          setError(cause instanceof Error ? cause.message : t("Episode 详情读取失败"));
        }
      });
    return () => controller.abort();
  }, [selected?.episode.id, selected?.episode.status]);

  const loadMoreFills = async () => {
    if (!selected || !fillCursor) return;
    setLoadingMore(true);
    try {
      const page = await listEpisodeFills(selected.episode.id, fillCursor);
      setFills((current) => appendUnique(current, page.items, (fill) => fill.item.id));
      setFillCursor(page.cursor);
      setError(null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : t("成交事实读取失败"));
    } finally {
      setLoadingMore(false);
    }
  };

  const loadMoreFundings = async () => {
    if (!selected || !fundingCursor) return;
    setLoadingMore(true);
    try {
      const page = await listEpisodeFundings(selected.episode.id, fundingCursor);
      setFundings((current) => appendUnique(current, page.items, (funding) => funding.item.id));
      setFundingCursor(page.cursor);
      setError(null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : t("资金费事实读取失败"));
    } finally {
      setLoadingMore(false);
    }
  };

  if (selected) {
    const episode = selected.episode;
    const net = episodeNetProfit(episode);
    const currency = episodeCurrency(selected) ?? t("计价币");
    return (
      <div className="item-detail episode-detail">
        <div className="episode-detail-toolbar">
          <BackToList label={t("返回轮次")} onClick={() => setSelected(null)} />
          <h3>{episode.long.pair} / {episode.short.pair}</h3>
          <span>{EPISODE_STATUS_LABELS[episode.status]}</span>
        </div>
        {error ? <p className="form-message form-message--error">{error}</p> : null}
        <section className="episode-profit-summary" aria-label={t("本轮收益")}>
          <span>{episode.status === "closed" ? t("本轮净收益") : t("暂计净收益")} · {currency}</span>
          <strong data-profit={net === null ? undefined : net < 0 ? "loss" : net > 0 ? "gain" : undefined}>{formatEpisodeAmount(net)}</strong>
          <dl>
            <div><dt>{t("交易盈亏")}</dt><dd>{formatEpisodeAmount(nullableTotal([episodeLegRealized(episode, "long"), episodeLegRealized(episode, "short")]))}</dd></div>
            <div><dt>{t("手续费")}</dt><dd>{formatEpisodeAmount(nullableTotal([episode.longFee, episode.shortFee]))}</dd></div>
            <div><dt>{t("资金费")}</dt><dd>{formatEpisodeAmount(nullableTotal([episode.longFunding, episode.shortFunding]))}</dd></div>
          </dl>
          {episode.status !== "closed" ? <small>{t("本轮尚未结算，数值会随成交和对账更新。")}</small> : null}
        </section>
        <div className="episode-meta">
          <span>{t("开始")} <time>{profitTime(episode.openTime)}</time></span>
          <span>{t("结束")} <time>{profitTime(episode.closeTime)}</time></span>
          <span>{t("已加载成交 / 资金费")} <b>{fills.length} / {fundings.length}</b></span>
          <details><summary>{t("轮次标识")}</summary><div>{t("轮次 ID：")}{episode.id}<br />{t("策略 ID：")}{episode.hedging}</div></details>
        </div>
        <EpisodeLegAccounting episode={episode} />
        <EpisodeEventList episode={episode} fills={fills} fundings={fundings} />
        {fillCursor ? (
          <button className="submit-button setting-action" type="button" disabled={loadingMore} onClick={() => void loadMoreFills()}>
            {loadingMore ? t("正在读取…") : t("加载更早成交")}
          </button>
        ) : null}
        {fundingCursor ? (
          <button className="submit-button setting-action" type="button" disabled={loadingMore} onClick={() => void loadMoreFundings()}>
            {loadingMore ? t("正在读取…") : t("加载更早资金费")}
          </button>
        ) : null}
        <details className="episode-adjustments"><summary>{t("调仓记录")}</summary><EpisodeAdjustments episode={episode.id} /></details>
      </div>
    );
  }

  return (
    <div className="episode-surface profit-dashboard">
      <div className="profit-overview">
        <section className="profit-today" aria-label={t("今日利润")}>
          <div className="profit-summary-label">{t("今日利润")} <Popover content={t("北京时间 00:00–24:00 内结算轮次的净收益，包含手续费和资金费；未结算轮次不计入。")} trigger={["hover", "focus", "click"]}><button className="profit-info" type="button" aria-label={t("今日利润统计口径")}>ⓘ</button></Popover></div>
          <strong title={formatEpisodeAmount(totals?.today)} data-profit={totals?.today == null ? undefined : totals.today < 0 ? "loss" : "gain"}>{summaryAmount(totals?.today)} <small>{selectedCurrency}</small></strong>
          <div className="profit-today-footer"><span>ARBITERN</span><small>{t("已结算净收益 · 北京时间")}</small></div>
        </section>
        <section className="profit-trend" aria-label={t("利润趋势")}>
          <div className="profit-trend-toolbar">
            <Segmented size="small" aria-label={t("利润趋势切换")} value={mode} options={[{ label: t("当月利润"), value: "month" }, { label: t("累计利润"), value: "all" }]} onChange={(value) => setMode(value as "month" | "all")} />
            {currencies.length > 1 ? <label>{t("计价币")} <select aria-label={t("利润计价币")} value={selectedCurrency} onChange={(event) => { setCurrency(event.target.value); setPageNumber(1); }}>{currencies.map((value) => <option key={value}>{value}</option>)}</select></label> : null}
          </div>
          <strong className="profit-trend-total" title={formatEpisodeAmount(totals?.total)} data-profit={totals?.total == null ? undefined : totals.total < 0 ? "loss" : "gain"}>{summaryAmount(totals?.total)} <small>{selectedCurrency}</small></strong>
          {totals ? <Suspense fallback={<div className="profit-chart-message">{t("正在绘制趋势…")}</div>}><ProfitTrendChart points={totals.points} currency={selectedCurrency} mode={mode} /></Suspense>
            : <div className="profit-chart-message">{listError ? t("利润读取失败，请刷新重试") : t("正在读取完整利润记录…")}</div>}
        </section>
      </div>
      <section className="profit-records" aria-label={t("利润记录")}>
        <div className="profit-records-toolbar">
          <div className="profit-records-title"><h3>{t("利润记录")}</h3><small>{updatedAt === null ? t("尚未更新") : profitTime(updatedAt)}</small><button type="button" disabled={refreshing} onClick={() => setRefreshKey((value) => value + 1)}>{refreshing ? t("读取中…") : t("刷新")}</button></div>
          <div className="profit-records-filters">
            <label>{t("状态")} <select aria-label={t("轮次状态")} value={status} onChange={(event) => { setStatus(event.target.value as typeof status); setPageNumber(1); }}><option value="all">{t("全部")}</option>{Object.entries(EPISODE_STATUS_LABELS).map(([value, label]) => <option key={value} value={value}>{label}</option>)}</select></label>
            <label>{t("选择日期")} <input type="date" aria-label={t("利润记录日期")} value={date} onChange={(event) => { setDate(event.target.value); setPageNumber(1); }} /></label>
            {date ? <button type="button" onClick={() => { setDate(""); setPageNumber(1); }}>{t("清除日期")}</button> : null}
          </div>
        </div>
        {listError || error ? <p className="form-message form-message--error" role="alert">{listError ?? error}{listError && updatedAt !== null ? t("（下方保留上次读取的记录）") : ""}</p> : null}
        <TradingGrid className="episode-grid" rows={visibleRows} columns={[...EPISODE_COLUMNS.map((column) => ({ ...column, sortable: false,
          ...(column.headerName === t("利润") ? { headerComponent: () => <button className="profit-sort" type="button" aria-label={t("利润排序：{0}", [profitSort === "asc" ? t("从低到高") : profitSort === "desc" ? t("从高到低") : t("按时间")])} onClick={() => { setProfitSort(profitSort === null ? "desc" : profitSort === "desc" ? "asc" : null); setPageNumber(1); }}>{t("利润")} {profitSort === "asc" ? "↑" : profitSort === "desc" ? "↓" : "↕"}</button> } : {}),
        })), {
          headerName: t("明细"), width: 90, pinned: "right", sortable: false,
          cellRenderer: ({ data }: { data?: EpisodeReadView }) => data ? <button type="button" onClick={() => setSelected(data)}>{t("查看明细")}</button> : null,
        }]} emptyLabel={refreshing && updatedAt === null ? t("正在读取利润记录…") : listError && updatedAt === null ? t("利润记录读取失败") : t("暂无套利轮次")}
          height={Math.max(180, Math.min(20, visibleRows.length) * 58 + 34)} rowHeight={58} headerHeight={32}
          getRowId={({ data }) => data.episode.id} onRowClicked={({ data }) => data && setSelected(data)} />
        <div className="profit-records-footer"><small>{t("净收益含手续费与资金费；进行中轮次标记暂计。日期按结算时间筛选，未结算按开始时间。")}</small>
          <Pagination size="small" current={currentPage} total={filtered.length} pageSize={pageSize} showSizeChanger pageSizeOptions={[20, 50, 100]} showTotal={(total, range) => t("第 {0}–{1} 条，共 {2} 条", [range[0], range[1], total])} onChange={(page, size) => { setPageNumber(size === pageSize ? page : 1); setPageSize(size); }} />
        </div>
      </section>
    </div>
  );
}

function appendUnique<T>(current: T[], incoming: T[], keyOf: (item: T) => string): T[] {
  const keys = new Set(current.map(keyOf));
  return [...current, ...incoming.filter((item) => !keys.has(keyOf(item)))];
}

function EpisodeLegAccounting({ episode }: { episode: EpisodeView }) {
  const value = (side: "long" | "short", suffix: string) => episode[`${side}${suffix}` as keyof EpisodeView] as number | null;
  const pairValue = (side: "long" | "short", first: string, second: string) => `${value(side, first) ?? t("缺数")} / ${value(side, second) ?? t("缺数")}`;
  return (
    <div className="episode-accounting-scroll">
      <table className="episode-accounting" aria-label={t("两腿会计明细")}>
        <thead><tr>{[t("交易腿"), t("开 / 平均价"), t("开 / 平数量"), t("开 / 平名义"), t("峰值数量 / 名义"), t("现金流"), t("已实现盈亏"), t("手续费 / 资金费"), t("剩余成本基础")].map((label) => <th key={label} scope="col">{label}</th>)}</tr></thead>
        <tbody>{(["long", "short"] as const).map((side) => <tr key={side} data-side={side}>
          <th scope="row"><strong>{side === "long" ? t("多腿") : t("空腿")}</strong><span>{episode[side].pair}</span><small>{arbiternMarketName(episode[side].market)}</small></th>
          <td>{["Open", "Close"].map((phase) => {
            const quantity = value(side, `${phase}Quantity`);
            const notional = value(side, `${phase}Notional`);
            return quantity && notional != null ? formatPrice(String(notional / quantity)) : "—";
          }).join(" / ")}</td>
          <td>{pairValue(side, "OpenQuantity", "CloseQuantity")}</td>
          <td>{pairValue(side, "OpenNotional", "CloseNotional")}</td>
          <td>{pairValue(side, "PeakQuantity", "PeakNotional")}</td>
          <td>{value(side, "CashFlow") ?? t("缺数")}</td>
          <td>{episodeLegRealized(episode, side) ?? t("缺数")}</td>
          <td>{pairValue(side, "Fee", "Funding")}</td>
          <td>{value(side, "BasisNotional") ?? t("缺数")}</td>
        </tr>)}</tbody>
      </table>
    </div>
  );
}

interface EpisodeEventGridRow {
  id: string;
  type: string;
  exchangeSide?: string;
  side: string;
  pair: string;
  quantity: string;
  price: string;
  amount: string;
  fee: string;
  timestamp: number;
}

const EPISODE_EVENT_COLUMNS: ColDef<EpisodeEventGridRow>[] = [
  { field: "type", headerName: t("操作"), width: 126,
    cellRenderer: ({ data, value }: { data?: EpisodeEventGridRow; value: string }) => <span title={data?.exchangeSide ? t("交易所实际方向：{0}", [data.exchangeSide]) : undefined}>{value}</span>,
  },
  { field: "side", headerName: t("腿"), width: 70 },
  { field: "pair", headerName: t("交易对"), flex: 1, minWidth: 110 },
  { field: "quantity", headerName: t("数量"), width: 100, cellClass: "numeric-cell" },
  { field: "price", headerName: t("价格"), width: 108, cellClass: "numeric-cell" },
  { field: "amount", headerName: t("资金费"), width: 108, cellClass: "numeric-cell" },
  { field: "fee", headerName: t("手续费"), width: 118, cellClass: "numeric-cell" },
  { headerName: t("发生时间"), width: 168, valueGetter: ({ data }) => data ? formatMillisecondTimestamp(data.timestamp) : "" },
];

function EpisodeEventList({
  episode,
  fills,
  fundings,
}: {
  episode: EpisodeView;
  fills: EpisodeFillView[];
  fundings: EpisodeFundingView[];
}) {
  if (fills.length === 0 && fundings.length === 0) {
    return <p className="detail-notice">{t("本轮次尚无成交或资金费事实。")}</p>;
  }
  const rows: EpisodeEventGridRow[] = [
    ...fills.map((entry) => ({
      id: entry.item.id,
      type: (entry.item.quantity > 0) === (entry.side === "long") ? t("买入（开仓）") : t("卖出（平仓）"),
      exchangeSide: entry.item.quantity > 0 ? t("买入") : t("卖出"),
      side: entry.side === "long" ? t("多腿") : t("空腿"),
      pair: `${entry.item.pair} · ${arbiternMarketName(entry.side === "long" ? episode.long.market : episode.short.market)}`,
      quantity: String(Math.abs(entry.item.quantity)),
      price: String(entry.item.price),
      amount: "",
      fee: `${String(entry.item.fee)} ${entry.item.feeAsset}`,
      timestamp: entry.item.timestamp,
    })),
    ...fundings.map((entry) => ({
      id: entry.item.id,
      type: t("资金费"),
      side: entry.side === "long" ? t("多腿") : t("空腿"),
      pair: `${entry.item.pair} · ${arbiternMarketName(entry.side === "long" ? episode.long.market : episode.short.market)}`,
      quantity: "",
      price: "",
      amount: `${String(entry.item.amount)} ${entry.item.asset}`,
      fee: "",
      timestamp: entry.item.timestamp,
    })),
  ].sort((left, right) => right.timestamp - left.timestamp);
  return (
    <div className="episode-events">
      <h4>{t("事实明细")}</h4>
      <TradingGrid
        rows={rows}
        columns={EPISODE_EVENT_COLUMNS}
        emptyLabel={t("本轮次尚无成交或资金费事实")}
        getRowId={({ data }) => data.id}
        height={250}
      />
    </div>
  );
}

function formatNanosecondTimestamp(value: number): string {
  const date = new Date(value / 1_000_000);
  return Number.isNaN(date.getTime()) ? String(value) : date.toLocaleString("zh-CN", { hour12: false });
}

function formatMillisecondTimestamp(value: number): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? String(value) : date.toLocaleString("zh-CN", { hour12: false });
}

function formatTimestamp(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString("zh-CN", { hour12: false });
}

function SettingRow({ item, value, onSelect }: { item: SettingItem; value?: number; onSelect: () => void }) {
  const Icon = item.icon;
  return (
    <Button className="setting-row" variant="ghost" type="button" onClick={onSelect}>
      <span className="setting-row__icon" aria-hidden="true">
        <Icon size={16} weight="regular" />
      </span>
      <span className="setting-row__copy">
        <strong>{item.label}</strong>
        {item.hint ? <small>{item.hint}</small> : null}
      </span>
      <span className="setting-row__meta">
        {value !== undefined ? <output>{value}</output> : null}
        <CaretRight size={13} weight="bold" aria-hidden="true" />
      </span>
    </Button>
  );
}

export function AccountsPanel({ onBack, overview = false }: { onBack?: () => void; overview?: boolean }) {
  const [accounts, setAccounts] = useState<AccountView[]>([]);
  const [accountStates, setAccountStates] = useState<AccountStateById>({});
  const [accountEquities, setAccountEquities] = useState<AccountEquityById>({});
  const [routes, setRoutes] = useState<AccountRouteView[]>([]);
  const [venue, setVenue] = useState<Venue>("binance");
  const [enabledMarkets, setEnabledMarkets] = useState<AccountMarketType[]>([]);
  const [loading, setLoading] = useState(true);
  const [submitting, setSubmitting] = useState(false);
  const [selectedAccountId, setSelectedAccountId] = useState<string | null>(null);
  const [loadVersion, setLoadVersion] = useState(0);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [egressIp, setEgressIp] = useState<string | null | undefined>(() => cachedEgressIp() ?? undefined);
  const refreshInFlightRef = useRef<Promise<void> | null>(null);
  const refreshGenerationRef = useRef(0);

  useEffect(() => {
    const controller = new AbortController();
    getEgressIp(controller.signal).then(setEgressIp, () => {
      if (!controller.signal.aborted) setEgressIp(null);
    });
    return () => controller.abort();
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    const generation = ++refreshGenerationRef.current;
    const isCurrent = () => !controller.signal.aborted && generation === refreshGenerationRef.current;

    const startRefresh = (
      options: { includeRoutes?: boolean; includeStates?: boolean; includeEquities?: boolean },
      initial = false,
    ): boolean => {
      if (!isCurrent() || refreshInFlightRef.current) return false;
      if (initial) {
        setLoading(true);
        setLoadError(null);
      }

      const operation = (async () => {
        let loadedAccounts: AccountView[];
        let loadedRoutes: AccountRouteView[] | undefined;
        if (options.includeRoutes) {
          [loadedAccounts, loadedRoutes] = await Promise.all([
            listAccounts(controller.signal),
            listAccountRoutes(controller.signal),
          ]);
        } else {
          loadedAccounts = await listAccounts(controller.signal);
        }
        if (!isCurrent()) return;

        setAccounts(loadedAccounts);
        setLoadError(null);
        if (loadedRoutes) {
          setRoutes(loadedRoutes);
          const first = loadedRoutes[0];
          if (first) {
            setVenue(first.venue);
            setEnabledMarkets(
              usesAccountProductDiscovery(first.venue)
                ? []
                : loadedRoutes.filter((route) => route.venue === first.venue).map((route) => route.market_type),
            );
          }
        }

        const statePromise = options.includeStates
          ? loadAccountStates(loadedAccounts, controller.signal)
          : Promise.resolve(undefined);
        const equityPromise = options.includeEquities
          ? loadAccountEquities(loadedAccounts, controller.signal)
          : Promise.resolve(undefined);
        if (options.includeStates) {
          setAccountStates((current) => Object.fromEntries(
            loadedAccounts.filter(accountHasExchangeIdentity).map((account) => [
              account.id,
              current[account.id] ?? { status: "loading" as const },
            ]),
          ));
        }
        if (options.includeEquities) {
          setAccountEquities((current) => Object.fromEntries(
            loadedAccounts.filter(accountHasExchangeIdentity).map((account) => [
              account.id,
              current[account.id] ?? { status: "loading" as const },
            ]),
          ));
        }
        const [states, equities] = await Promise.all([statePromise, equityPromise]);
        if (!isCurrent()) return;
        if (states) setAccountStates(states);
        if (equities) setAccountEquities(equities);
      })();
      refreshInFlightRef.current = operation;
      void operation
        .catch((reason: unknown) => {
          if (!isCurrent() || (reason instanceof DOMException && reason.name === "AbortError")) return;
          setLoadError(reason instanceof Error ? reason.message : t("账户状态刷新失败，请重试。"));
        })
        .finally(() => {
          if (refreshInFlightRef.current === operation) refreshInFlightRef.current = null;
          if (initial && isCurrent()) setLoading(false);
        });
      return true;
    };

    startRefresh({ includeRoutes: true, includeStates: true, includeEquities: true }, true);
    let nextEquityRefreshAt = Date.now() + 10_000;
    const stateTimer = window.setInterval(() => {
      const includeEquities = Date.now() >= nextEquityRefreshAt;
      if (startRefresh({ includeStates: true, includeEquities }) && includeEquities) {
        nextEquityRefreshAt = Date.now() + 10_000;
      }
    }, 2_000);
    return () => {
      refreshGenerationRef.current += 1;
      controller.abort();
      refreshInFlightRef.current = null;
      window.clearInterval(stateTimer);
    };
  }, [loadVersion]);

  const venueRoutes = routes.filter((route) => route.venue === venue);
  const selectedRoute = venueRoutes[0];
  const selectedAccount = accounts.find((account) => account.id === selectedAccountId);
  const venues = routes.reduce<Venue[]>((items, route) => {
    if (!items.includes(route.venue)) items.push(route.venue);
    return items;
  }, []);

  const changeVenue = (nextVenue: Venue) => {
    setVenue(nextVenue);
    setEnabledMarkets(
      usesAccountProductDiscovery(nextVenue)
        ? []
        : routes.filter((route) => route.venue === nextVenue).map((route) => route.market_type),
    );
  };

  const toggleMarket = (market: AccountMarketType) => {
    setEnabledMarkets((current) => current.includes(market)
      ? current.filter((item) => item !== market)
      : [...current, market]);
  };

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = event.currentTarget;
    const data = new FormData(form);
    setSubmitting(true);
    setSubmitError(null);
    try {
      const account = await createAccount({
        venue,
        enabled_markets: enabledMarkets,
        disabled: false,
        alias: String(data.get("alias") ?? ""),
        api_key: selectedRoute?.credential_profile === "aster"
          ? ""
          : String(data.get("api_key") ?? ""),
        api_secret: String(data.get("api_secret") ?? ""),
        passphrase:
          selectedRoute?.credential_profile === "api_key_secret_passphrase"
            ? String(data.get("passphrase") ?? "")
            : undefined,
        futures_api_key:
          selectedRoute?.credential_profile === "kraken"
            ? String(data.get("futures_api_key") ?? "")
            : undefined,
        futures_api_secret:
          selectedRoute?.credential_profile === "kraken"
            ? String(data.get("futures_api_secret") ?? "")
            : undefined,
      });
      setAccounts((current) => [account, ...current]);
      if (accountHasExchangeIdentity(account)) {
        setAccountStates((current) => ({ ...current, [account.id]: { status: "loading" } }));
        setAccountEquities((current) => ({ ...current, [account.id]: { status: "loading" } }));
      }
      form.reset();
    } catch (reason: unknown) {
      setSubmitError(
        reason instanceof ControlApiError || reason instanceof Error
          ? reason.message
          : t("账户保存失败，请重试。"),
      );
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className={`account-settings${overview ? " exchange-page" : ""}`}>
      {overview && !selectedAccount ? <TradingReset /> : null}
      {overview && !selectedAccount ? <CoinNameMappings /> : null}
      {selectedAccount || onBack ? (
      <Button
        className="back-button"
        variant="ghost"
        size="sm"
        type="button"
        onClick={selectedAccount ? () => setSelectedAccountId(null) : onBack}
      >
        <ArrowLeft size={17} />
        {selectedAccount ? t("返回账户列表") : t("返回设置")}
      </Button>
      ) : null}
      {overview && !selectedAccount ? (
        <PositionList
          accountCount={accounts.length}
          loading={loading || Object.values(accountStates).some((state) => state.status === "loading")}
          errors={[
            ...(loadError ? [loadError] : []),
            ...accounts.flatMap((account) => {
              const state = accountStates[account.id];
              return state?.status === "error" ? [`${account.alias}：${state.message}`] : [];
            }),
          ]}
          rows={accounts.flatMap((account) => {
            const state = accountStates[account.id];
            return state?.status === "ready"
              ? state.value.positions.filter((position) => position.quantity !== "0")
                .map((position) => ({ account, position }))
              : [];
          })}
        />
      ) : null}
      <div className="setting-detail__heading">
        <UserCirclePlus size={23} />
        <h3>{overview ? t("API 账户") : t("账户")}</h3>
      </div>
      <p className="account-settings__intro" hidden={Boolean(selectedAccount)}>
        
        {t("账户凭据仅保存在本机。保存时会尝试验证身份和可用市场；验证失败也会保存账户记录，可在详情中查看原因并重试验证。")}
      </p>

      <section className="account-list-section" aria-labelledby="account-list-title">
        {selectedAccount ? (
          <AccountDetail
            account={selectedAccount}
            routes={routes.filter((route) => route.venue === selectedAccount.venue)}
            onChanged={(changed) => {
              setAccounts((current) => current.map((item) => item.id === selectedAccount.id ? changed : item));
              setSelectedAccountId(changed.id);
            }}
            onDeleted={() => {
              setAccounts((current) => current.filter((item) => item.id !== selectedAccount.id));
              setSelectedAccountId(null);
            }}
          />
        ) : (
          <>
            <div className="section-heading-row">
              <h4 id="account-list-title">{t("已保存账户")}</h4>
              <span>{accounts.length}</span>
            </div>
            {loading ? <p className="inline-state">{t("正在读取账户…")}</p> : null}
            {!loading && !loadError && accounts.length === 0 ? (
              <p className="inline-state">{t("尚未添加账户")}</p>
            ) : null}
            {loadError ? (
              <div className="form-error" role="alert">
                <span>{loadError}</span>
                <button type="button" onClick={() => setLoadVersion((current) => current + 1)}>
                  
                  {t("重新读取")}
                </button>
              </div>
            ) : null}
            {accounts.length > 0 ? (
              <ul className="account-list">
                {accounts.map((account) => {
                  const indicator = accountConnectionIndicator(account);
                  const runtimeLabel = accountRuntimeLabel(account);
                  const discoveryLabel = account.verification_status === "unverified"
                    ? account.discovery_error
                      ? t("已保存 · 验证失败：{0}", [account.discovery_error])
                      : t("已保存 · 待验证")
                    : account.discovery_error
                      ? t("账户运行时失败：{0}", [account.discovery_error])
                      : account.verification_status === "verified"
                        ? t("正在使用 {0} 持久化的账户权限", [formatTimestamp(account.verified_at)])
                        : t("旧账户身份待重新发现；不会启动重复账户运行时");
                  return (
                    <li key={account.id}>
                      <button
                        type="button"
                        className="account-row"
                        onClick={() => setSelectedAccountId(account.id)}
                      >
                        <span className="account-row__head">
                          <span className="account-row__id">
                            <i
                              aria-hidden="true"
                              className="account-list__status"
                              data-phase={indicator}
                            />
                            <strong>{account.alias}</strong>
                            <em>{VENUE_LABELS[account.venue]}</em>
                          </span>
                          <span
                            className="account-row__equity"
                            title={accountEquityLabel(account, accountEquities[account.id])}
                            aria-label={accountEquityLabel(account, accountEquities[account.id])}
                          >
                            {(() => {
                              const equity = accountEquityValue(account, accountEquities[account.id]);
                              return equity
                                ? <><small>{equity.name}</small><output>{equity.value}</output></>
                                : <small>{accountEquityFallback(account, accountEquities[account.id])}</small>;
                            })()}
                          </span>
                        </span>
                        <span className="account-row__runtime" aria-label={`${discoveryLabel}；${runtimeLabel}`}>
                          {account.enabled_markets.length}  {t("个市场 ·")} {runtimeLabel}
                          {account.funds_permission_enabled ? t(" · 资金权限已开启") : ""}
                        </span>
                        <span
                          className="account-row__balance"
                          title={accountBalanceLabel(account, accountStates[account.id])}
                          aria-label={accountBalanceLabel(account, accountStates[account.id])}
                        >
                          {accountBalanceSummary(account, accountStates[account.id])}
                        </span>
                      </button>
                    </li>
                  );
                })}
              </ul>
            ) : null}
          </>
        )}
      </section>

      <form className="account-form" onSubmit={submit} autoComplete="off" hidden={Boolean(selectedAccount)}>
        <div className="section-heading-row">
          <h4>{t("添加账户")}</h4>
          <span>{t("保存并验证")}</span>
        </div>
        <p className="form-hint" role="note">
          {egressIp === undefined
            ? t("正在获取本服务的出口 IP…")
            : egressIp
              ? <>{t("请在交易所 API Key 的 IP 白名单中添加本服务出口 IP：")}<strong>{egressIp}</strong>{t("。未添加会导致账户初始化被拒绝（如 Gate FORBIDDEN）。")}</>
              : t("服务仍在探测出口 IP（启动后自动重试），请稍后刷新页面再查看要添加的白名单地址。")}
        </p>
        <fieldset disabled={submitting || routes.length === 0}>
          <VenueSelect value={venue} options={venues} onChange={changeVenue} />
          {usesAccountProductDiscovery(venue) ? (
            <div className="account-discovery-note">
              <strong>{t("市场权限由交易所自动识别")}</strong>
              <span>
                {venue === "hyperliquid"
                  ? t("保存时只读取 API Wallet 身份和可交易产品，不自动启动账户同步；保存后可在账户设置中明确启用需要同步的市场。")
                  : t("保存时读取账户身份、模式和产品能力，再按交易所返回结果启用产品；具体市场是否可用由保存后的同步状态判断。")}
              </span>
            </div>
          ) : (
            <div className="account-market-field">
              <span>{t("启用市场")}</span>
              <div className="account-market-options">
                {venueRoutes.map((route) => (
                  <label key={route.market_type}>
                    <input
                      type="checkbox"
                      checked={enabledMarkets.includes(route.market_type)}
                      onChange={() => toggleMarket(route.market_type)}
                    />
                    <span>{marketLabel(route.venue, route.market_type)}</span>
                  </label>
                ))}
              </div>
            </div>
          )}
          <label>
            <span>{t("账户名称")}</span>
            <Input name="alias" maxLength={64} placeholder={t("例如 main")} required />
          </label>
          {selectedRoute?.credential_profile !== "aster" ? (
            <label>
              <span>{selectedRoute?.credential_profile === "hyperliquid" ? t("子账户地址（可选）") : selectedRoute?.credential_profile === "kraken" ? "Spot API Key" : "API Key"}</span>
              <Input
                name="api_key"
                maxLength={512}
                placeholder={selectedRoute?.credential_profile === "hyperliquid" ? t("主账户请留空；子账户填写 0x…") : undefined}
                spellCheck={false}
                required={selectedRoute?.credential_profile !== "hyperliquid"}
              />
            </label>
          ) : null}
          <label>
            <span>{selectedRoute?.credential_profile === "hyperliquid" ? t("API Wallet 私钥") : selectedRoute?.credential_profile === "aster" ? t("API 钱包私钥") : selectedRoute?.credential_profile === "kraken" ? "Spot API Secret" : "API Secret"}</span>
            <Input
              name="api_secret"
              type="password"
              maxLength={4096}
              autoComplete="new-password"
              required
            />
          </label>
          {selectedRoute?.credential_profile === "api_key_secret_passphrase" ? (
            <label>
              <span>Passphrase</span>
              <Input
                name="passphrase"
                type="password"
                maxLength={512}
                autoComplete="new-password"
                required
              />
            </label>
          ) : null}
          {selectedRoute?.credential_profile === "kraken" ? (
            <>
              <label>
                <span>Futures API Key</span>
                <Input name="futures_api_key" maxLength={512} spellCheck={false} required />
              </label>
              <label>
                <span>Futures API Secret</span>
                <Input
                  name="futures_api_secret"
                  type="password"
                  maxLength={4096}
                  autoComplete="new-password"
                  required
                />
              </label>
            </>
          ) : null}
          {selectedRoute?.credential_profile === "hyperliquid" ? (
            <p className="form-hint">
              
              {t("主账户地址会从 API Wallet 自动解析；只有同步子账户时才填写子账户地址。不要填写 API Wallet 地址。")}
            </p>
          ) : null}
          {selectedRoute?.credential_profile === "aster" ? (
            <p className="account-form__note">
              
              {t("填写 Aster API Wallet 的 0x 私钥；账户 ID 会由该私钥派生，不需要另填 API Key。")}
            </p>
          ) : null}
          <p className="form-hint">
            
            {t("凭据仅发送到本机控制服务，并以 AES-256-GCM 加密保存。系统不会调用提现或资金划转接口；若开启相关权限，账户仍可交易，但页面会持续提示。建议按需关闭并设置 IP 白名单。")}
          </p>
          {submitError ? (
            <div className="form-error" role="alert">
              <span>{submitError}</span>
            </div>
          ) : null}
          <Button
            className="submit-button"
            size="sm"
            type="submit"
            disabled={!usesAccountProductDiscovery(venue) && enabledMarkets.length === 0}
          >
            {submitting ? t("正在保存…") : t("保存账户")}
          </Button>
        </fieldset>
      </form>
    </div>
  );
}

type AccountDetailDirtyFields = {
  enabledMarkets: boolean;
  disabled: boolean;
  alias: boolean;
};

function sameMarketTypes(left: AccountMarketType[], right: AccountMarketType[]): boolean {
  return left.length === right.length && left.every((market, index) => market === right[index]);
}

export function AccountDetail({
  account,
  routes,
  onChanged,
  onDeleted,
}: {
  account: AccountView;
  routes: AccountRouteView[];
  onChanged: (account: AccountView) => void;
  onDeleted: () => void;
}) {
  const [enabledMarkets, setEnabledMarkets] = useState(account.enabled_markets);
  const [disabled, setDisabled] = useState(account.disabled);
  const [alias, setAlias] = useState(account.alias);
  const [dirtyFields, setDirtyFields] = useState<AccountDetailDirtyFields>({
    enabledMarkets: false,
    disabled: false,
    alias: false,
  });
  const accountIdRef = useRef(account.id);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const migrationPending = account.verification_status === "pending_rediscovery";
  const unverified = account.verification_status === "unverified";

  useEffect(() => {
    if (accountIdRef.current !== account.id) {
      accountIdRef.current = account.id;
      setEnabledMarkets([...account.enabled_markets]);
      setDisabled(account.disabled);
      setAlias(account.alias);
      setDirtyFields({ enabledMarkets: false, disabled: false, alias: false });
      return;
    }
    if (!dirtyFields.enabledMarkets) {
      setEnabledMarkets((current) => sameMarketTypes(current, account.enabled_markets) ? current : [...account.enabled_markets]);
    }
    if (!dirtyFields.disabled) {
      setDisabled(account.disabled);
    }
    if (!dirtyFields.alias) {
      setAlias(account.alias);
    }
  }, [account, dirtyFields]);

  const toggleMarket = (market: AccountMarketType) => {
    setEnabledMarkets((current) => current.includes(market)
      ? current.filter((item) => item !== market)
      : [...current, market]);
    setDirtyFields((current) => ({ ...current, enabledMarkets: true }));
  };
  const resetFormFromAccount = (next: AccountView) => {
    setEnabledMarkets([...next.enabled_markets]);
    setDisabled(next.disabled);
    setAlias(next.alias);
    setDirtyFields({ enabledMarkets: false, disabled: false, alias: false });
  };
  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      const changed = await updateAccount(account, { alias, enabled_markets: enabledMarkets, disabled });
      resetFormFromAccount(changed);
      onChanged(changed);
    } catch (reason: unknown) {
      setError(reason instanceof Error ? reason.message : t("账户更新失败，请重试。"));
    } finally {
      setBusy(false);
    }
  };
  const refresh = async () => {
    setBusy(true);
    setError(null);
    try {
      const changed = await refreshAccount(account);
      resetFormFromAccount(changed);
      onChanged(changed);
    } catch (reason: unknown) {
      setError(reason instanceof Error ? reason.message : t("账户信息重新拉取失败，请重试。"));
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    if (!window.confirm(t("删除账户“{0}”？本地保存的凭据也会删除。", [account.alias]))) return;
    setBusy(true);
    setError(null);
    try {
      await deleteAccount(account);
      onDeleted();
    } catch (reason: unknown) {
      setError(reason instanceof Error ? reason.message : t("账户删除失败，请重试。"));
      setBusy(false);
    }
  };
  if (migrationPending || unverified) {
    const retryVerification = unverified || Boolean(account.discovery_error);
    return (
      <div className="account-detail">
        <div className="section-heading-row account-detail__title">
          <h4 id="account-list-title">{account.alias}</h4>
          <span>{unverified ? t("已保存") : t("需处理")}</span>
        </div>
        <div className="account-migration-notice" role="status">
          <strong>
            {unverified
              ? account.discovery_error ? t("已保存 · 验证失败") : t("已保存 · 待验证")
              : account.discovery_error ? t("未连接：旧账户重新验证失败") : t("未连接：发现重复账户")}
          </strong>
          <p>
            {unverified
              ? account.discovery_error
                ? t("凭据已经保存，但交易所身份验证失败。可查看原因并重试验证，或删除账户记录。")
                : t("凭据已经保存，账户身份尚待验证。可重试验证或删除账户记录。")
              : account.discovery_error
                ? t("这条旧记录未能重新确认账户身份，因此没有启动同步。可先重新拉取；凭据失效或发现重复时再删除。")
                : t("这条旧记录与另一个已保存的 {0} 账户身份相同，因此没有启动同步。确认另一条账户可用后，删除这条重复记录即可。", [VENUE_LABELS[account.venue]])}
          </p>
        </div>
        <dl className="detail-list account-detail__identity">
          <div><dt>{t("交易所")}</dt><dd>{VENUE_LABELS[account.venue]}</dd></div>
          <div><dt>{t("交易所账户 ID")}</dt><dd>{account.exchange_account_id || t("尚未验证")}</dd></div>
          <div><dt>{t("密钥提示")}</dt><dd>{account.key_hint}</dd></div>
        </dl>
        {account.discovery_error ? (
          <div className="form-error" role="alert">
            <strong>{unverified ? t("验证失败") : t("重新验证失败")}</strong>
            <span>{account.discovery_error}</span>
          </div>
        ) : null}
        {error ? <div className="form-error" role="alert">{error}</div> : null}
        <div className="account-detail__actions">
          {retryVerification ? (
            <button className="account-refresh-button" type="button" disabled={busy} onClick={() => void refresh()}>
              {busy ? t("正在验证…") : unverified ? t("重试验证") : t("重新拉取账户信息")}
            </button>
          ) : null}
          <button className="danger-button" type="button" disabled={busy} onClick={() => void remove()}>
            {busy ? t("正在删除…") : unverified ? t("删除账户记录") : account.discovery_error ? t("删除旧账户记录") : t("删除重复记录")}
          </button>
        </div>
      </div>
    );
  }
  return (
    <div className="account-detail">
      <div className="section-heading-row account-detail__title">
        <h4 id="account-list-title">{account.alias}</h4>
        <span>{account.disabled ? t("已停用") : accountRuntimeLabel(account)}</span>
      </div>
      <dl className="detail-list account-detail__identity">
        <div><dt>{t("交易所")}</dt><dd>{VENUE_LABELS[account.venue]}</dd></div>
        <div><dt>{t("交易所账户 ID")}</dt><dd>{account.exchange_account_id}</dd></div>
        <div><dt>{t("账户模式")}</dt><dd>{ACCOUNT_PROFILE_LABELS[account.wallet_profile]}</dd></div>
        <div><dt>{t("密钥提示")}</dt><dd>{account.key_hint}</dd></div>
      </dl>
      {account.discovery_error ? (
        <div className="form-error" role="alert">
          <strong>{t("账户未进入 Ready")}</strong>
          <span>{account.discovery_error}</span>
        </div>
      ) : null}
      {account.funds_permission_enabled ? (
        <div className="account-security-warning" role="status">
          <strong>{t("API Key 已开启提现或资金划转权限")}</strong>
          <p>{t("这不会阻止保存、同步或交易，系统也不会调用提现或划转接口；如不需要，建议在交易所关闭并保留 IP 白名单。")}</p>
        </div>
      ) : null}
      <section className="account-runtime-markets" aria-labelledby="account-runtime-markets-title">
        <div className="section-heading-row">
        <h4 id="account-runtime-markets-title">{t("账户同步状态")}</h4>
          <span>{accountRuntimeLabel(account)}</span>
        </div>
        <ul>
          {account.enabled_markets.map((marketType) => {
            const runtime = account.runtime?.markets.find((item) => item.market_type === marketType);
            const phase = runtime?.phase ?? "waiting_for_market_metadata";
            return (
              <li key={marketType}>
                <span className="account-runtime-markets__status" data-phase={phase} />
                <span>
                  <strong>{marketLabel(account.venue, marketType)}</strong>
                  <small>{runtime?.status_message ?? t("尚未创建该市场的账户运行时。")}</small>
                </span>
                <output>{accountMarketRuntimeLabel(phase)}</output>
              </li>
            );
          })}
        </ul>
      </section>
      <section className="account-configuration" aria-labelledby="account-configuration-title">
        <div className="section-heading-row">
          <h4 id="account-configuration-title">{t("账户设置")}</h4>
        </div>
        <label className="account-detail__alias">
          <span>{t("账户名称")}</span>
          <input
            value={alias}
            maxLength={64}
            disabled={busy}
            onChange={(event) => {
              setAlias(event.target.value);
              setDirtyFields((current) => ({ ...current, alias: true }));
            }}
          />
        </label>
        <div className="account-market-field">
          <span>{t("启用市场")}</span>
          <div className="account-market-options">
            {routes.filter((route) => account.available_markets.includes(route.market_type) || account.enabled_markets.includes(route.market_type)).map((route) => (
              <label key={route.market_type}>
                <input
                  type="checkbox"
                  checked={enabledMarkets.includes(route.market_type)}
                  disabled={busy}
                  onChange={() => toggleMarket(route.market_type)}
                />
                <span>{marketLabel(route.venue, route.market_type)}</span>
              </label>
            ))}
          </div>
        </div>
        <label className="account-disabled-toggle">
          <input
            type="checkbox"
            checked={disabled}
            disabled={busy}
            onChange={(event) => {
              setDisabled(event.target.checked);
              setDirtyFields((current) => ({ ...current, disabled: true }));
            }}
          />
          <span>{t("停用账户（停止所有账户市场同步）")}</span>
        </label>
        {error ? <div className="form-error" role="alert">{error}</div> : null}
        <div className="account-detail__actions">
          <button className="submit-button" type="button" disabled={busy} onClick={() => void save()}>
            {busy ? t("正在保存…") : t("保存账户设置")}
          </button>
          <button className="account-refresh-button" type="button" disabled={busy} onClick={() => void refresh()}>
            {busy ? t("正在重新拉取…") : t("重新拉取账户信息")}
          </button>
          <button className="danger-button" type="button" disabled={busy} onClick={() => void remove()}>{t("删除账户")}</button>
        </div>
      </section>
      {account.runtime && accountHasExchangeIdentity(account) ? <AccountStatePanel account={account} /> : null}
      <details className="account-diagnostics">
        <summary>{t("连接诊断")}</summary>
        <dl className="detail-list">
          <div><dt>{t("身份验证")}</dt><dd>{account.discovery_error ? t("失败") : t("已完成")}</dd></div>
          <div><dt>{t("权限更新时间")}</dt><dd>{formatTimestamp(account.verified_at)}</dd></div>
          <div><dt>{t("权限来源")}</dt><dd>{t("账户持久库")}</dd></div>
          <div><dt>{t("资金操作权限")}</dt><dd>{account.funds_permission_enabled ? t("已开启（仅提示）") : t("未检测到")}</dd></div>
          <div><dt>{t("快照版本")}</dt><dd>{account.runtime?.snapshot_revision ?? 0}</dd></div>
          <div><dt>{t("私有流事件")}</dt><dd>{account.runtime?.stream_events ?? 0}</dd></div>
          <div><dt>{t("最近快照")}</dt><dd>{account.runtime?.last_snapshot_at ? formatTimestamp(account.runtime.last_snapshot_at) : t("尚无")}</dd></div>
          <div><dt>{t("最近私有事件")}</dt><dd>{account.runtime?.last_event_received_at ? formatTimestamp(account.runtime.last_event_received_at) : t("尚无")}</dd></div>
        </dl>
      </details>
    </div>
  );
}

export function AccountStatePanel({ account }: { account: AccountView }) {
  const [state, setState] = useState<AccountStateView | null>(null);
  const [equity, setEquity] = useState<AccountEquityView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [equityError, setEquityError] = useState<string | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    const loadState = async () => {
      try {
        setState(await getAccountState(account.id, controller.signal));
        setError(null);
      } catch (reason: unknown) {
        if (!(reason instanceof DOMException && reason.name === "AbortError")) {
          setError(reason instanceof Error ? reason.message : t("账户状态读取失败。"));
        }
      }
    };
    const loadEquity = async () => {
      try {
        setEquity(await getAccountEquity(account, controller.signal));
        setEquityError(null);
      } catch (reason: unknown) {
        if (!(reason instanceof DOMException && reason.name === "AbortError")) {
          setEquityError(reason instanceof Error ? reason.message : t("统一账户权益读取失败。"));
        }
      }
    };
    void loadState();
    void loadEquity();
    const stateTimer = window.setInterval(() => void loadState(), 2_000);
    // Unified-account equity is an authenticated REST query. Keep it visible and fresh without
    // coupling its slower wallet query to the high-frequency account-fact refresh.
    const equityTimer = window.setInterval(() => void loadEquity(), 10_000);
    return () => {
      controller.abort();
      window.clearInterval(stateTimer);
      window.clearInterval(equityTimer);
    };
  }, [account.id, account.exchange_account_id, account.venue]);
  if (error) return <div className="form-error" role="alert">{error}</div>;
  if (!state) return <p className="inline-state">{t("正在读取账户仓位与余额…")}</p>;
  const positions = state.positions.filter((position) => Number(position.quantity) !== 0);
  return (
    <div className="account-state">
      <div className="section-heading-row"><h4>{t("钱包权益")}</h4><span>{t("按账户模式查询")}</span></div>
      {equityError ? <p className="inline-state">{t("统一账户权益暂时无法读取：")}{equityError}</p> : equity === null ? <p className="inline-state">{t("正在读取钱包权益…")}</p> : (
        <ul className="resource-list account-state-list">
          {equity.items.map((wallet) => (
            <li key={wallet.name}>
              <span><strong>{wallet.name}</strong><small>{wallet.markets.length > 0 ? wallet.markets.join(" · ") : t("账户级权益")}</small></span>
              <output>{wallet.equity === null ? t("不可用") : formatQuantity(String(wallet.equity))}</output>
            </li>
          ))}
        </ul>
      )}
      <div className="section-heading-row"><h4>{t("非零余额")}</h4><span>{t("版本")} {state.revision}</span></div>
      {state.revision === 0 ? <p className="inline-state">{t("尚无成功的账户快照")}</p> : state.balances.length === 0 ? <p className="inline-state">{t("当前没有非零余额")}</p> : (
        <ul className="resource-list account-state-list">
          {state.balances.map((balance) => (
            <li key={`${balance.key.asset}:${balance.key.market_type}`}>
              <span><strong>{balance.key.asset}</strong><small>{marketLabel(account.venue, balance.key.market_type)}  {t("· 总额")} {formatQuantity(balance.total)}</small></span>
              <output>{t("可用")} {formatQuantity(balance.available)}</output>
            </li>
          ))}
        </ul>
      )}
      <div className="section-heading-row"><h4>{t("非零仓位")}</h4><span>{positions.length}</span></div>
      {positions.length === 0 ? <p className="inline-state">{t("当前没有非零仓位")}</p> : (
        <ul className="resource-list account-state-list">
          {positions.map((position) => (
            <li key={`${position.key.instrument}:${position.key.side}`}>
              <span>
                <strong>{position.key.instrument}</strong>
                <small>{VENUE_LABELS[account.venue]} · {marketLabel(account.venue, position.key.market_type)} · {position.key.side}  {t("· 入场")} {formatQuantity(position.entry_price ?? "0")}</small>
              </span>
              <output>{formatQuantity(position.quantity)}</output>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function accountRuntimeLabel(account: AccountView): string {
  if (account.verification_status === "unverified") {
    return account.discovery_error
      ? t("已保存 · 验证失败：{0}", [account.discovery_error])
      : t("已保存 · 待验证");
  }
  if (account.discovery_error) {
    return t("启动验证失败：{0}", [account.discovery_error]);
  }
  if (account.verification_status === "pending_rediscovery") {
    return t("账户身份待重新发现");
  }
  if (account.enabled_markets.length === 0) {
    return t("账户已就绪 · 未启用市场");
  }
  const degraded = accountSyncDegradedMessage(account);
  if (degraded) return t("同步异常：{0}", [degraded]);
  const phase = account.runtime?.phase ?? "waiting_for_market_metadata";
  const markets = account.runtime?.markets ?? [];
  const runningMarkets = markets.filter((market) => market.phase === "running").length;
  if (markets.length > 0) {
    const waitingMarkets = markets.filter((market) => market.phase === "waiting_for_market_metadata").length;
    const startingMarkets = markets.filter((market) => market.phase === "starting").length;
    const stoppedMarkets = markets.filter((market) => market.phase === "stopped").length;
    if (runningMarkets === markets.length) return t("{0}/{1} 个市场正常同步", [runningMarkets, markets.length]);
    const details = [
      runningMarkets > 0 ? t("{0} 个正常", [runningMarkets]) : "",
      startingMarkets > 0 ? t("{0} 个正在启动", [startingMarkets]) : "",
      waitingMarkets > 0 ? t("{0} 个等待行情元数据", [waitingMarkets]) : "",
      stoppedMarkets > 0 ? t("{0} 个同步失败", [stoppedMarkets]) : "",
    ].filter(Boolean).join(" · ");
    return t("{0}/{1} 已同步 · {2}", [runningMarkets, markets.length, details]);
  }
  return {
    waiting_for_market_metadata: t("等待行情元数据"),
    starting: t("正在同步"),
    running: t("账户同步中"),
    stopped: t("账户同步失败"),
  }[phase];
}

/** 管线还在重试但 REST 快照持续失败时的状态说明；此时不能显示为已同步。 */
export function accountSyncDegradedMessage(account: AccountView): string | null {
  if (account.disabled) return null;
  return account.runtime?.markets.find((market) => market.degraded)?.status_message ?? null;
}

export function accountConnectionIndicator(account: AccountView): AccountRuntimeView["phase"] {
  if (account.verification_status === "unverified") return "stopped";
  if (account.discovery_error) return "stopped";
  if (account.verification_status === "pending_rediscovery") return "stopped";
  if (accountSyncDegradedMessage(account)) return "stopped";
  if (account.enabled_markets.length === 0) return "running";
  const markets = account.runtime?.markets ?? [];
  if (markets.some((market) => market.phase === "running")) return "running";
  if (markets.some((market) => market.phase === "stopped")) return "stopped";
  if (markets.some((market) => market.phase === "starting")) return "starting";
  return "waiting_for_market_metadata";
}

function accountMarketRuntimeLabel(phase: AccountRuntimeView["phase"]): string {
  return {
    waiting_for_market_metadata: t("等待元数据"),
    starting: t("正在启动"),
    running: t("正常同步"),
    stopped: t("同步失败"),
  }[phase];
}

function SettingDetailShell({
  item,
  onBack,
  children,
}: {
  item: SettingItem;
  onBack: () => void;
  children: ReactNode;
}) {
  const Icon = item.icon;
  return (
    <div className="setting-detail">
      <BackToList label={t("返回设置")} onClick={onBack} />
      <div className="setting-detail__heading">
        <Icon size={23} />
        <h3>{item.label}</h3>
      </div>
      {children}
    </div>
  );
}

function CapabilityList({
  items,
}: {
  items: Array<{ label: string; detail: string; status: "available" | "partial" | "planned" }>;
}) {
  const labels = { available: t("可用"), partial: t("部分接入"), planned: t("等待 API") };
  return (
    <ul className="capability-list">
      {items.map((item) => (
        <li key={item.label}>
          <span>
            <strong>{item.label}</strong>
            <small>{item.detail}</small>
          </span>
          <output data-status={item.status}>{labels[item.status]}</output>
        </li>
      ))}
    </ul>
  );
}

function SpreadHistorySettingsPanel({
  item,
  onBack,
}: {
  item: SettingItem;
  onBack: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const clear = async () => {
    if (!window.confirm(t("清除全部价差历史？监控和 Hedging 不会删除，但已保存的聚合与关键点无法恢复。"))) return;
    setBusy(true);
    setNotice(null);
    try {
      const removed = await clearSpreadHistory();
      setNotice(t("已清除 {0} 条价差聚合/关键点记录。", [removed.toLocaleString("zh-CN")]));
    } catch (reason: unknown) {
      setNotice(reason instanceof Error ? reason.message : t("价差历史清除失败。"));
    } finally {
      setBusy(false);
    }
  };
  return (
    <SettingDetailShell item={item} onBack={onBack}>
      <p>{t("只保存明确创建的监控组合和运行/只减仓中的 Hedging。基础聚合为 5 分钟，最多保留 30 天；删除资源不会自动删除历史。清理后仍在运行的组合会立即重新开始积累。")}</p>
      <button className="danger-button setting-action" type="button" disabled={busy} onClick={() => void clear()}>
        {busy ? t("正在清除…") : t("清除全部价差历史")}
      </button>
      {notice ? <p className="detail-notice" role="status">{notice}</p> : null}
    </SettingDetailShell>
  );
}

export const DEFAULT_ASTRO_GLOBAL_SETTINGS: AstroGlobalRiskSettings = {
  max_hold: "0",
  mmr_forbid_open: "0",
  mmr_force_reduce: "0",
  liq_forbid_open: "0",
  liq_force_reduce: "0",
  adl_liq_clean: true,
};

export const ASTRO_GLOBAL_RISK_FIELDS: Array<{
  key: Exclude<keyof AstroGlobalRiskSettings, "adl_liq_clean">;
  label: string;
  hint: string;
}> = [
  { key: "max_hold", label: t("最大持仓成本上限"), hint: t("计价币金额；0 表示禁用") },
  { key: "mmr_forbid_open", label: t("MMR 禁止开仓"), hint: t("百分比；0 表示禁用") },
  { key: "mmr_force_reduce", label: t("MMR 强制减仓"), hint: t("百分比；0 表示禁用") },
  { key: "liq_forbid_open", label: t("强平距离禁止开仓"), hint: t("百分比；0 表示禁用") },
  { key: "liq_force_reduce", label: t("强平距离强制减仓"), hint: t("百分比；0 表示禁用") },
];

export function normalizeAstroGlobalSettings(settings: AstroGlobalRiskSettings): AstroGlobalRiskSettings {
  return {
    max_hold: String(settings.max_hold),
    mmr_forbid_open: String(settings.mmr_forbid_open),
    mmr_force_reduce: String(settings.mmr_force_reduce),
    liq_forbid_open: String(settings.liq_forbid_open),
    liq_force_reduce: String(settings.liq_force_reduce),
    adl_liq_clean: Boolean(settings.adl_liq_clean),
  };
}

export function validDecimalInput(value: string): boolean {
  return /^(?:\d+(?:\.\d+)?|\.\d+)$/.test(value);
}

function AstroGlobalRiskPanel({ item, onBack }: { item: SettingItem; onBack: () => void }) {
  const [settings, setSettings] = useState<AstroGlobalRiskSettings>(DEFAULT_ASTRO_GLOBAL_SETTINGS);
  const [configured, setConfigured] = useState(false);
  const [heldCost, setHeldCost] = useState("0");
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    void getAstroGlobalSettings()
      .then((response: AstroGlobalRiskResponse) => {
        if (!active) return;
        setSettings(normalizeAstroGlobalSettings(response.settings));
        setConfigured(response.configured);
        setHeldCost(String(response.held_cost));
      })
      .catch((reason: unknown) => {
        if (active) setError(reason instanceof Error ? reason.message : t("全局风控设置读取失败。"));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, []);

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const percentageFields = ASTRO_GLOBAL_RISK_FIELDS.slice(1).map(({ key }) => settings[key]);
    if (!validDecimalInput(settings.max_hold) || percentageFields.some((value) => !validDecimalInput(value))) {
      setError(t("金额和风险阈值必须是非负十进制数。"));
      setNotice(null);
      return;
    }
    if (percentageFields.some((value) => Number(value) > 100)) {
      setError(t("风险阈值必须在 0 到 100 之间，0 表示禁用。"));
      setNotice(null);
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const response = await updateAstroGlobalSettings({ ...settings });
      setSettings(normalizeAstroGlobalSettings(response.settings));
      setConfigured(response.configured);
      setHeldCost(String(response.held_cost));
      setNotice(t("全局风控设置已保存。"));
    } catch (reason: unknown) {
      setError(reason instanceof Error ? reason.message : t("全局风控设置保存失败。"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <SettingDetailShell item={item} onBack={onBack}>
      <p>{t("全局门槛会覆盖所有现有及未来的 Astro 策略卡。未保存全局设置时，继续使用每张卡自己的阈值。")}</p>
      <dl>
        <div><dt>{t("当前持仓成本")}</dt><dd>{heldCost}</dd></div>
        <div><dt>{t("全局门槛状态")}</dt><dd>{configured ? t("已启用") : t("未配置，沿用卡片设置")}</dd></div>
      </dl>
      {loading ? <p className="inline-state">{t("正在读取全局风控设置…")}</p> : null}
      <form className="global-risk-settings" onSubmit={(event) => void submit(event)}>
        <fieldset disabled={loading || busy}>
          <div className="global-risk-settings__grid">
            {ASTRO_GLOBAL_RISK_FIELDS.map(({ key, label, hint }) => (
              <label key={key}>
                <span>{label}</span>
                <Input
                  aria-label={label}
                  inputMode="decimal"
                  value={settings[key]}
                  onChange={(event) => setSettings((current) => ({ ...current, [key]: event.target.value }))}
                />
                <small>{hint}</small>
              </label>
            ))}
          </div>
          <label className="global-risk-settings__checkbox">
            <input
              type="checkbox"
              checked={settings.adl_liq_clean}
              onChange={(event) => setSettings((current) => ({ ...current, adl_liq_clean: event.target.checked }))}
            />
            <span>
              <strong>{t("ADL / 强平后清理")}</strong>
              <small>{t("检测到 ADL 或强平后，允许清理对应残余仓位。")}</small>
            </span>
          </label>
          {error ? <div className="form-error" role="alert">{error}</div> : null}
          {notice ? <p className="detail-notice" role="status">{notice}</p> : null}
          <Button className="submit-button setting-action" type="submit" disabled={loading || busy}>
            {busy ? t("正在保存…") : t("保存全局风控")}
          </Button>
        </fieldset>
      </form>
    </SettingDetailShell>
  );
}

function SettingDetailPanel({
  item,
  snapshot,
  connection,
  onBack,
}: {
  item: SettingItem;
  snapshot: ControlBootstrap;
  connection: ConnectionState;
  onBack: () => void;
}) {
  if (item.id === "accounts") return <AccountsPanel onBack={onBack} />;

  if (item.id === "indicators") {
    return (
      <SettingDetailShell item={item} onBack={onBack}>
        <FormulaResourcePanel kind="metric" />
      </SettingDetailShell>
    );
  }

  if (item.id === "thresholds") {
    return (
      <SettingDetailShell item={item} onBack={onBack}>
        <FormulaResourcePanel kind="threshold" />
      </SettingDetailShell>
    );
  }

  if (item.id === "global-risk") {
    return <AstroGlobalRiskPanel item={item} onBack={onBack} />;
  }

  if (item.id === "strategies") {
    return (
      <SettingDetailShell item={item} onBack={onBack}>
        <FormulaResourcePanel kind="strategy" />
      </SettingDetailShell>
    );
  }

  if (item.id === "statistics") {
    const counts = snapshot.records.reduce<Record<RecordView["kind"], number>>((result, record) => {
      result[record.kind] += 1;
      return result;
    }, { opportunity: 0, order: 0, fill: 0, fee: 0, funding: 0, system: 0 });
    return (
      <SettingDetailShell item={item} onBack={onBack}>
        <p>{t("当前统计来自浏览器已经读取到的最近事实，不推导未提供的收益或费用金额。")}</p>
        <Suspense fallback={<div className="chart-loading">{t("正在加载统计图表...")}</div>}>
          <FactStatisticsChart
            counts={{
              orders: counts.order,
              fills: counts.fill,
              fees: counts.fee,
              fundings: counts.funding,
            }}
          />
        </Suspense>
        <p className="detail-notice">{t("套利轮次、两腿成交、手续费、资金费和峰值仓位均来自后端 Episode 与不可变事实账本。")}</p>
      </SettingDetailShell>
    );
  }

  if (item.id === "spread-history") {
    return <SpreadHistorySettingsPanel item={item} onBack={onBack} />;
  }

  if (item.id === "notifications") {
    return (
      <SettingDetailShell item={item} onBack={onBack}>
        <NotificationsPanel />
      </SettingDetailShell>
    );
  }

  if (item.id === "security") {
    return (
      <SettingDetailShell item={item} onBack={onBack}>
        <SecuritySettings />
      </SettingDetailShell>
    );
  }

  if (item.id === "tokens") {
    return (
      <SettingDetailShell item={item} onBack={onBack}>
        <AccessTokensPanel />
      </SettingDetailShell>
    );
  }

  if (item.id === "export") {
    return (
      <SettingDetailShell item={item} onBack={onBack}>
        <p>{t("导出当前浏览器已经取得的控制快照，包含机会、策略目标、记录摘要和资源计数，不包含账户密钥或私有载荷。")}</p>
        <button className="submit-button setting-action" type="button" onClick={() => exportControlSnapshot(snapshot)}>
          
          {t("下载 JSON 快照")}
        </button>
        <p className="detail-notice">{t("完整设置导入/导出还需要覆盖可编辑资源。当前后端没有带 schema 校验和版本检查的导入接口，因此这里只提供安全的只读快照导出。")}</p>
      </SettingDetailShell>
    );
  }

  return (
    <SettingDetailShell item={item} onBack={onBack}>
      <LogPanel connection={connection} />
    </SettingDetailShell>
  );
}

function connectionLabel(state: ConnectionState): string {
  return { connecting: t("正在连接"), online: t("已连接"), offline: t("未连接") }[state];
}

export function exportControlSnapshot(snapshot: ControlBootstrap) {
  const blob = new Blob([JSON.stringify(snapshot, null, 2)], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = `arbitern-control-${new Date().toISOString().replaceAll(":", "-")}.json`;
  anchor.click();
  URL.revokeObjectURL(url);
}

export function SettingsPanel({
  snapshot,
  connection,
  selectedId,
  onSelectedChange,
}: {
  snapshot: ControlBootstrap;
  connection: ConnectionState;
  selectedId: SettingId | null;
  onSelectedChange: (id: SettingId | null) => void;
}) {
  const selected = settingById(selectedId);

  if (selected) {
    return (
      <SettingDetailPanel
        item={selected}
        snapshot={snapshot}
        connection={connection}
        onBack={() => onSelectedChange(null)}
      />
    );
  }

  return (
    <div className="settings-list">
      <section className="settings-group settings-group--primary">
        <h3>{t("策略资源")}</h3>
        <div className="settings-group__items">
          {PRIMARY_SETTINGS.map((item) => (
            <SettingRow
              key={item.id}
              item={item}
              value={item.countKey ? snapshot.settings[item.countKey] : undefined}
              onSelect={() => onSelectedChange(item.id)}
            />
          ))}
        </div>
      </section>
      {SECONDARY_SETTINGS.map((group) => (
        <section className="settings-group" key={group.title}>
          <h3>{group.title}</h3>
          <div className="settings-group__items">
            {group.items.map((item, index) => (
              <SettingRow
                key={`${item.id}-${index}`}
                item={item}
                value={item.countKey ? snapshot.settings[item.countKey] : undefined}
                onSelect={() => onSelectedChange(item.id)}
              />
            ))}
          </div>
        </section>
      ))}
    </div>
  );
}


export default function App() {
  const notifyBuyFill = useBuyFillNotifications();
  // 控制流在页面外常驻；Tab 只决定展示和页面级只读查询，不启停策略或行情。
  const { snapshot, connection } = useControlPlane(notifyBuyFill);
  const [activeSection, setActiveSection] = useState<SectionId>(sectionFromHash);
  const [episodeScope, setEpisodeScope] = useState<{ id: string; name: string } | null>(null);
  const [selectedOpportunityId, setSelectedOpportunityId] = useState<string | null>(null);
  const [composer, setComposer] = useState<"opportunity" | "hedging" | null>(null);
  const [astroImportOpen, setAstroImportOpen] = useState(false);
  const [editingOpportunity, setEditingOpportunity] = useState<OpportunityView | null>(null);
  const [hedgingPrefill, setHedgingPrefill] = useState<HedgingComposerPrefill | null>(null);
  const [selectedSetting, setSelectedSetting] = useState<SettingId | null>(null);
  const [debugOpen, setDebugOpen] = useState(false);
  const latency = useExecutionApiLatency();
  const debugButtonRef = useRef<HTMLButtonElement>(null);
  const selectedOpportunity = snapshot.opportunities.find(
    (opportunity) => opportunity.id === selectedOpportunityId,
  );
  const navigate = (section: SectionId) => {
    window.location.hash = section;
    setActiveSection(section);
  };

  useEffect(() => {
    const onHashChange = () => setActiveSection(sectionFromHash());
    window.addEventListener("hashchange", onHashChange);
    return () => window.removeEventListener("hashchange", onHashChange);
  }, []);

  useEffect(() => {
    const toggleDebug = (event: KeyboardEvent) => {
      if (event.shiftKey && event.key.toLowerCase() === "d") {
        const target = event.target;
        if (target instanceof HTMLElement && (target.isContentEditable || target.closest("input, textarea, select"))) return;
        event.preventDefault();
        setDebugOpen((value) => !value);
      } else if (event.key === "Escape" && debugOpen) {
        setDebugOpen(false);
        window.requestAnimationFrame(() => debugButtonRef.current?.focus());
      }
    };
    window.addEventListener("keydown", toggleDebug);
    return () => window.removeEventListener("keydown", toggleDebug);
  }, [debugOpen]);

  return (
    <Layout className="app-shell tab-shell">
      <Layout.Header className="topbar">
        <a className="brand" href="#trading" aria-label={t("Arbitern 首页")}>
          <Logo />
          <span className="brand-name brand-wordmark">Arbitern</span>
          <small className="brand-version" aria-label={t("前端版本 v{0}", [version])} title={t("当前应用版本")}>v{version}</small>
        </a>
        <nav className="workspace-tabs" role="tablist" aria-label={t("主导航")}>
          {(Object.entries(SECTION_LABELS) as Array<[SectionId, string]>).map(([section, label], index, tabs) => (
            <button
              key={section}
              id={`tab-${section}`}
              type="button"
              role="tab"
              aria-selected={activeSection === section}
              aria-controls={`page-${section}`}
              tabIndex={activeSection === section ? 0 : -1}
              onClick={() => navigate(section)}
              onKeyDown={(event) => {
                let next = index;
                if (event.key === "ArrowRight") next = (index + 1) % tabs.length;
                else if (event.key === "ArrowLeft") next = (index - 1 + tabs.length) % tabs.length;
                else if (event.key === "Home") next = 0;
                else if (event.key === "End") next = tabs.length - 1;
                else return;
                event.preventDefault();
                navigate(tabs[next][0]);
                document.getElementById(`tab-${tabs[next][0]}`)?.focus();
              }}
            >{label}</button>
          ))}
        </nav>
        <div className="topbar-actions">
          <ConnectionBadge
            state={connection}
            accountCount={snapshot.settings.accounts}
            expanded={activeSection === "exchanges"}
            onClick={() => navigate("exchanges")}
          />
          <Button
            className="topbar-icon-button"
            variant="outline"
            size="icon"
            type="button"
            aria-label={t("打开设置")}
            title={t("设置")}
            onClick={() => { setSelectedSetting(null); navigate("settings"); }}
          >
            <GearSix size={18} weight="regular" />
          </Button>
        </div>
      </Layout.Header>

      <Layout.Content className="tab-workspace">
        <section
          key={activeSection}
          id={`page-${activeSection}`}
          className={`workspace-page workspace-page--${activeSection}`}
          role="tabpanel"
          aria-labelledby={`tab-${activeSection}`}
          tabIndex={0}
        >
          {activeSection === "trading" ? (
            <>
              <PanelHeader title={t("交易策略")} secondaryAction={{ label: t("导入策略"), icon: <UploadSimple size={16} weight="bold" />, onClick: () => setAstroImportOpen(true) }} action={{ label: t("添加策略"), onClick: () => {
                setHedgingPrefill(null);
                setComposer("hedging");
              } }} />
              <ArbiternHedgingList onViewEpisodes={(id, name) => {
                setEpisodeScope({ id, name });
                navigate("profits");
              }} />
            </>
          ) : activeSection === "monitoring" ? (
            <>
              <PanelHeader title={t("行情监控")} count={snapshot.opportunities.length} action={{ label: t("添加监控"), onClick: () => {
                setEditingOpportunity(null);
                setComposer("opportunity");
              } }} />
              <WatchedOpportunityList watches={snapshot.opportunities} onOpen={setSelectedOpportunityId} />
              <ExecutionApiLatencyMobileTrigger latency={latency} />
            </>
          ) : activeSection === "profits" ? (
            <>
              <PanelHeader title={episodeScope ? t("{0} · 交易轮次", [episodeScope.name]) : t("交易轮次与收益")}
                action={episodeScope ? { label: t("全部策略"), icon: <CirclesFour size={16} />, onClick: () => setEpisodeScope(null) } : undefined} />
              {episodeScope ? <BackToList label={t("返回策略")} onClick={() => navigate("trading")} /> : null}
              <EpisodeList key={episodeScope?.id ?? "all"} hedgingId={episodeScope?.id} />
            </>
          ) : activeSection === "exchanges" ? (
            <>
              <PanelHeader title={t("交易所与账户")} count={snapshot.settings.accounts} />
              <AccountsPanel overview />
            </>
          ) : activeSection === "events" ? (
            <>
              <PanelHeader title={t("事实流水")} count={snapshot.records.length} />
              <RecordList items={snapshot.records} />
            </>
          ) : activeSection === "settings" ? (
            <>
              <PanelHeader title={t("设置")} />
              <SettingsPanel snapshot={snapshot} connection={connection}
                selectedId={selectedSetting} onSelectedChange={setSelectedSetting} />
            </>
          ) : (
            <>
              <PanelHeader title={t("运行日志")} />
              <LogPanel connection={connection} />
            </>
          )}
        </section>
      </Layout.Content>

      <ExecutionApiLatencyFooter latency={latency} />

      <WorkspaceModal open={Boolean(selectedOpportunity)} size="wide" label={t("监控组合详情")}
        onClose={() => setSelectedOpportunityId(null)}>
        {selectedOpportunity ? (
          <WatchedOpportunityDetail
            watch={selectedOpportunity}
            onBack={() => setSelectedOpportunityId(null)}
            onCreateStrategy={() => {
              setHedgingPrefill(suggestedHedgingMarkets(selectedOpportunity));
              setSelectedOpportunityId(null);
              navigate("trading");
              setComposer("hedging");
            }}
            onEdit={() => {
              setEditingOpportunity(selectedOpportunity);
              setSelectedOpportunityId(null);
              setComposer("opportunity");
            }}
            onDeleted={() => setSelectedOpportunityId(null)}
          />
        ) : null}
      </WorkspaceModal>

      <WorkspaceModal open={composer === "opportunity"} size="form"
        label={editingOpportunity ? t("修改监控") : t("添加监控")}
        onClose={() => { setComposer(null); setEditingOpportunity(null); }}>
        <OpportunityComposer
          key={editingOpportunity?.id ?? "new-opportunity"}
          opportunity={editingOpportunity ?? undefined}
          onClose={() => { setComposer(null); setEditingOpportunity(null); }}
        />
      </WorkspaceModal>

      <WorkspaceModal open={composer === "hedging"} size="strategy-form" label={t("添加策略")}
        onClose={() => { setComposer(null); setHedgingPrefill(null); }}>
        <HedgingComposer
          key={hedgingPrefill
            ? `${marketIdentity(hedgingPrefill.long)}>${marketIdentity(hedgingPrefill.short)}`
            : "new-hedging"}
          initialMarkets={hedgingPrefill ?? undefined}
          onClose={() => { setComposer(null); setHedgingPrefill(null); }}
          onCreated={() => undefined}
          onManageAccounts={() => { setComposer(null); navigate("exchanges"); }}
        />
      </WorkspaceModal>

      <WorkspaceModal open={astroImportOpen} size="strategy-form" label={t("导入策略")}
        onClose={() => setAstroImportOpen(false)}>
        <AstroImportComposer
          onClose={() => setAstroImportOpen(false)}
          onCreated={() => undefined}
        />
      </WorkspaceModal>

      <Button ref={debugButtonRef} className="debug-corner-trigger" variant="ghost"
        size="icon-sm" type="button" aria-label={t("打开 Store 调试")}
        aria-controls="debug-store-panel" aria-expanded={debugOpen}
        title={t("Store 调试 (Shift+D)")} onClick={() => setDebugOpen((value) => !value)}>
        <Bug size={11} weight="regular" />
      </Button>
      {debugOpen ? <div id="debug-store-panel"><DebugStorePanel onClose={() => {
        setDebugOpen(false);
        window.requestAnimationFrame(() => debugButtonRef.current?.focus());
      }} /></div> : null}
    </Layout>
  );
}
