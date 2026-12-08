// Adapter 调试页把共享 Store 的最新只读快照重新按 Venue/MarketType 分组，帮助定位
// 每条公共行情管线实际采集到了什么；它不接触订阅生命周期、私有账户载荷或交易所凭据。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type {
  AccountMarketType,
  MarketEntryDebugView,
  MarketRouteView,
  PairCatalogPage,
  RegisteredMarketView,
  StoreDebugSnapshot,
  TickMarketDebugView,
  Venue,
} from "./api/contracts";
import {
  ControlApiError,
  listMarketRoutes,
  loadStoreDebugSnapshot,
  searchMarkets,
} from "./api/control-api";
import { VenueLogo } from "./VenueLogo";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { TradingGrid, type ColDef } from "./ui/LazyTradingGrid";
import { t } from "./i18n";
import { displayTickValues } from "./bookDepth";
import { Sk, SkRows } from "./ui/Skeleton";

const DEBUG_REFRESH_MS = 1_000;
const CATALOG_SEARCH_DEBOUNCE_MS = 250;
const MAX_RENDERED_ROWS = 200;

type AdapterTickValueRow = TickMarketDebugView["values"][number];

const ADAPTER_TICK_COLUMNS: ColDef<AdapterTickValueRow>[] = [
  { field: "tick_type", headerName: t("字段"), flex: 1, minWidth: 124 },
  { field: "value", headerName: t("值"), flex: 1, minWidth: 120, cellClass: "numeric-cell" },
  { field: "time_ns", headerName: t("事件时间"), width: 126, valueFormatter: ({ value }) => formatNsTime(value ?? null) },
  { field: "timeliness_ns", headerName: t("延迟"), width: 104, valueFormatter: ({ value }) => value === undefined ? "-" : formatDurationNs(String(value)) },
  { field: "source_sequence", headerName: t("序列"), width: 96, valueFormatter: ({ value }) => value ?? "-" },
];

const VENUE_LABELS: Record<Venue, string> = {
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

function marketLabel(venue: Venue, marketType: AccountMarketType): string {
  return venue === "hyperliquid" && marketType === "futures"
    ? t("永续合约")
    : MARKET_LABELS[marketType];
}

const VENUES = new Set<Venue>(Object.keys(VENUE_LABELS) as Venue[]);
const MARKET_TYPES = new Set<AccountMarketType>(Object.keys(MARKET_LABELS) as AccountMarketType[]);

interface AdapterIdentity {
  venue: Venue;
  marketType: AccountMarketType;
}

interface AdapterDebugGroup extends AdapterIdentity {
  key: string;
  catalog: RegisteredMarketView[];
  catalogTotal: number;
  catalogHasMore: boolean;
  catalogLoaded: boolean;
  ticks: TickMarketDebugView[];
  references: MarketEntryDebugView[];
}

export function AdapterDebugPage() {
  const [snapshot, setSnapshot] = useState<StoreDebugSnapshot | null>(null);
  const [routes, setRoutes] = useState<MarketRouteView[]>([]);
  const [catalogs, setCatalogs] = useState<Map<string, PairCatalogPage>>(() => new Map());
  const [paused, setPaused] = useState(false);
  const [filter, setFilter] = useState("");
  const [expandedKey, setExpandedKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const requestController = useRef<AbortController | null>(null);
  const catalogController = useRef<AbortController | null>(null);
  const catalogRequestId = useRef(0);
  const previewCatalogs = useRef<Map<string, PairCatalogPage>>(new Map());
  const previewLoaded = useRef(false);
  const requestInFlight = useRef(false);

  const refresh = useCallback(async () => {
    if (requestInFlight.current) return;
    requestInFlight.current = true;
    const controller = new AbortController();
    requestController.current = controller;
    try {
      const next = await loadStoreDebugSnapshot(controller.signal);
      setSnapshot(next);
      setError(null);
    } catch (reason: unknown) {
      if (!(reason instanceof DOMException && reason.name === "AbortError")) {
        setError(reason instanceof ControlApiError ? reason.message : t("Adapter 调试快照读取失败"));
      }
    } finally {
      if (requestController.current === controller) requestController.current = null;
      requestInFlight.current = false;
    }
  }, []);

  const refreshCatalogs = useCallback(async (nextRoutes: MarketRouteView[], search: string) => {
    const requestId = catalogRequestId.current + 1;
    catalogRequestId.current = requestId;
    catalogController.current?.abort();
    const controller = new AbortController();
    catalogController.current = controller;
    try {
      const pages = await Promise.all(nextRoutes.map(async (route) => {
        const page = await searchMarkets(search, controller.signal, route);
        return [adapterKey(route.venue, route.market_type), page] as const;
      }));
      if (catalogRequestId.current !== requestId || controller.signal.aborted) return;
      const nextCatalogs = new Map(pages);
      setCatalogs(nextCatalogs);
      if (!search) {
        previewCatalogs.current = nextCatalogs;
        previewLoaded.current = true;
      }
      setCatalogError(null);
    } catch (reason: unknown) {
      if (catalogRequestId.current !== requestId || isAbortError(reason)) return;
      setCatalogError(reason instanceof ControlApiError ? reason.message : t("币对目录读取失败"));
    } finally {
      if (catalogController.current === controller) catalogController.current = null;
    }
  }, []);

  useEffect(() => {
    const previousTitle = document.title;
    const controller = new AbortController();
    document.title = t("Adapter 调试 · Arbitern");
    void listMarketRoutes(controller.signal)
      .then((nextRoutes) => {
        setRoutes(nextRoutes);
      })
      .catch((reason: unknown) => {
        if (!(reason instanceof DOMException && reason.name === "AbortError")) {
          setError(reason instanceof ControlApiError ? reason.message : t("Adapter 路由读取失败"));
        }
      });
    void refresh();
    return () => {
      document.title = previousTitle;
      controller.abort();
      requestController.current?.abort();
      catalogController.current?.abort();
      catalogRequestId.current += 1;
    };
  }, [refresh]);

  useEffect(() => {
    if (routes.length === 0) return;
    const search = filter.trim();
    catalogController.current?.abort();
    catalogRequestId.current += 1;

    if (!search) {
      if (previewLoaded.current) {
        setCatalogs(previewCatalogs.current);
      } else {
        void refreshCatalogs(routes, "");
      }
      return;
    }

    const timer = window.setTimeout(() => {
      void refreshCatalogs(routes, search);
    }, CATALOG_SEARCH_DEBOUNCE_MS);
    return () => {
      window.clearTimeout(timer);
      catalogController.current?.abort();
      catalogRequestId.current += 1;
    };
  }, [filter, refreshCatalogs, routes]);

  useEffect(() => {
    if (paused) return;
    const timer = window.setInterval(() => void refresh(), DEBUG_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [paused, refresh]);

  const groups = useMemo(
    () => groupAdapterData(routes, snapshot, catalogs),
    [catalogs, routes, snapshot],
  );
  const visibleGroups = useMemo(
    () => filterAdapterGroups(groups, filter.trim().toLocaleLowerCase()),
    [filter, groups],
  );

  return (
    <main className="adapter-debug-page">
      <header className="adapter-debug-header">
        <div className="adapter-debug-heading">
          <a href="/" aria-label={t("返回控制台")}>{t("← 控制台")}</a>
          <div>
            <h1>{t("Adapter 采集数据")}</h1>
            <p>
              {paused ? t("已暂停自动刷新") : t("每 {0} 秒刷新", [DEBUG_REFRESH_MS / 1_000])}
              {snapshot ? ` · ${formatIsoTime(snapshot.generated_at)}` : t(" · 正在连接")}
            </p>
          </div>
        </div>
        <div className="adapter-debug-actions">
          <a href="/api/v1/catalog?limit=100" target="_blank" rel="noreferrer">{t("目录 JSON")}</a>
          <a href="/api/v1/debug/stores" target="_blank" rel="noreferrer">{t("行情 JSON")}</a>
          <Button variant="outline" size="sm" type="button" onClick={() => setPaused((value) => !value)}>
            {paused ? t("继续") : t("暂停")}
          </Button>
          <Button variant="outline" size="sm" type="button" onClick={() => {
            void refresh();
            void refreshCatalogs(routes, filter.trim());
          }}>{t("立即刷新")}</Button>
        </div>
      </header>

      <section className="adapter-debug-toolbar" aria-label={t("Adapter 调试筛选")}>
        <label>
          <span>{t("筛选 Adapter 或数据字段")}</span>
          <Input
            type="search"
            value={filter}
            onChange={(event) => setFilter(event.target.value)}
            placeholder="Binance / spot / BTCUSDT / funding"
          />
        </label>
        <p>
          
          {t("展示目录 Adapter 写入 PairCatalogStore 的币对，以及行情 Adapter 归一化后写入 TickStore / MarketStore 的最新公共数据；不保存原始 wire 报文，也不包含 API Key、 账户私有消息或历史逐帧流水。")}
        </p>
      </section>

      <section className="adapter-debug-content" aria-live="polite">
        {error ? <p className="adapter-debug-error" role="alert">{error}</p> : null}
        {catalogError ? <p className="adapter-debug-error" role="alert">{catalogError}</p> : null}
        {!snapshot && !error ? <SkRows rows={8} cols={[18, 22, 30, 14]} label={t("正在读取 Adapter 数据")} /> : null}
        {snapshot ? (
          <>
            <div className="adapter-debug-summary">
              <span><strong>{visibleGroups.length}</strong>  {t("条 Adapter 路由")}</span>
              <span><strong>{groups.reduce((total, group) => total + group.catalogTotal, 0)}</strong>  {t("个目录币对")}</span>
              <span><strong>{snapshot.tick_store.market_count}</strong>  {t("个实时市场")}</span>
              <span><strong>{snapshot.market_store.entry_count}</strong>  {t("份参考数据")}</span>
            </div>
            <div className="adapter-debug-groups">
              {visibleGroups.map((group) => {
                const expanded = expandedKey === group.key;
                return (
                  <article className="adapter-debug-group" key={group.key} data-empty={group.catalog.length + group.ticks.length + group.references.length === 0 || undefined}>
                    <Button
                      className="adapter-debug-group__toggle"
                      variant="ghost"
                      type="button"
                      aria-expanded={expanded}
                      onClick={() => setExpandedKey(expanded ? null : group.key)}
                    >
                      <span className="adapter-debug-group__identity">
                        <VenueLogo venue={group.venue} />
                        <span>
                          <strong>{VENUE_LABELS[group.venue]} · {marketLabel(group.venue, group.marketType)}</strong>
                          <small>{group.key}</small>
                        </span>
                      </span>
                      <span className="adapter-debug-group__counts">
                        <span>{group.catalogLoaded ? t("{0}{1} 币对", [group.catalogTotal, group.catalogHasMore ? t("（显示前 {0} 条）", [group.catalog.length]) : ""]) : t("目录…")}</span>
                        <span>{group.ticks.length}  {t("实时")}</span>
                        <span>{group.references.length} REST</span>
                        <b aria-hidden="true">{expanded ? "−" : "+"}</b>
                      </span>
                    </Button>
                    {expanded ? <AdapterGroupBody group={group} /> : null}
                  </article>
                );
              })}
              {visibleGroups.length === 0 ? (
                <p className="adapter-debug-state">{t("没有匹配的 Adapter 或采集数据。")}</p>
              ) : null}
            </div>
          </>
        ) : null}
      </section>
    </main>
  );
}

function AdapterGroupBody({ group }: { group: AdapterDebugGroup }) {
  const visibleCatalog = group.catalog.slice(0, MAX_RENDERED_ROWS);
  const visibleTicks = group.ticks.slice(0, MAX_RENDERED_ROWS);
  const visibleReferences = group.references.slice(0, MAX_RENDERED_ROWS);
  if (group.catalogLoaded && group.catalog.length === 0 && group.ticks.length === 0 && group.references.length === 0) {
    return (
      <p className="adapter-debug-group__empty">
        
        {t("这条路由的目录和行情 Store 当前都没有数据。")}
      </p>
    );
  }
  return (
    <div className="adapter-debug-group__body">
      <section className="adapter-debug-catalog">
        <h2>{t("币对目录")} <span>{group.catalogLoaded ? `${group.catalogTotal}${group.catalogHasMore ? t("（显示前 {0} 条）", [group.catalog.length]) : ""}` : <Sk w={60} h={10} />}</span></h2>
        {visibleCatalog.map((entry) => <CatalogEntry key={entry.instrument} entry={entry} />)}
        {group.catalogHasMore ? (
          <p className="adapter-debug-render-limit">
            
            {t("当前显示该 Adapter 目录匹配结果的前")} {group.catalog.length}  {t("条，共")} {group.catalogTotal}  {t("条；完整目录可通过分页 API 查询。")}
          </p>
        ) : null}
        {group.catalogLoaded && group.catalog.length === 0 ? <p className="adapter-debug-group__empty">{t("币对目录为空。")}</p> : null}
        {!group.catalogLoaded ? <SkRows rows={5} cols={[30, 20, 30]} label={t("正在读取币对目录")} /> : null}
      </section>
      <section>
        <h2>{t("实时帧")} <span>{group.ticks.length}</span></h2>
        {visibleTicks.map((market) => <TickFrame key={market.pair_id} market={market} />)}
        <RenderLimit total={group.ticks.length} />
        {group.ticks.length === 0 ? <p className="adapter-debug-group__empty">{t("暂无实时帧。")}</p> : null}
      </section>
      <section>
        <h2>{t("REST / 参考数据")} <span>{group.references.length}</span></h2>
        {visibleReferences.map((entry) => <ReferenceEntry key={entry.key} entry={entry} />)}
        <RenderLimit total={group.references.length} />
        {group.references.length === 0 ? <p className="adapter-debug-group__empty">{t("暂无参考数据。")}</p> : null}
      </section>
    </div>
  );
}

function CatalogEntry({ entry }: { entry: RegisteredMarketView }) {
  return (
    <details className="adapter-debug-entry">
      <summary>
        <span>
          <strong>{entry.instrument}</strong>
          <small>{entry.name ?? `${VENUE_LABELS[entry.venue]} · ${marketLabel(entry.venue, entry.market_type)}`}</small>
        </span>
        <span className="adapter-debug-entry__kind">catalog</span>
      </summary>
      <pre>{JSON.stringify(entry, null, 2)}</pre>
    </details>
  );
}

function TickFrame({ market }: { market: TickMarketDebugView }) {
  return (
    <details className="adapter-debug-entry">
      <summary>
        <span><strong>{instrumentFromPair(market.pair) ?? `PairId ${market.pair_id}`}</strong><small>frame {market.frame_version}</small></span>
        <time>{formatNsTime(market.received_at_ns)}</time>
      </summary>
      <div className="adapter-debug-table-wrap">
        <TradingGrid
          rows={displayTickValues(market)}
          columns={ADAPTER_TICK_COLUMNS}
          emptyLabel={t("该市场暂无 Tick 值")}
          getRowId={({ data }) => data.tick_type}
          autoHeight
        />
      </div>
    </details>
  );
}

function ReferenceEntry({ entry }: { entry: MarketEntryDebugView }) {
  return (
    <details className="adapter-debug-entry">
      <summary>
        <span><strong>{instrumentFromPair(entry.pair) ?? entry.pair}</strong><small>{entry.kind} · {entry.source}</small></span>
        <time>{formatNsTime(entry.received_at_ns)}</time>
      </summary>
      <pre>{JSON.stringify(entry.data, null, 2)}</pre>
    </details>
  );
}

function RenderLimit({ total }: { total: number }) {
  return total > MAX_RENDERED_ROWS ? (
    <p className="adapter-debug-render-limit">
      
      {t("当前展开前")} {MAX_RENDERED_ROWS}  {t("条；使用上方筛选框缩小范围，完整内容可查看原始 JSON。")}
    </p>
  ) : null;
}

function groupAdapterData(
  routes: MarketRouteView[],
  snapshot: StoreDebugSnapshot | null,
  catalogs: Map<string, PairCatalogPage>,
): AdapterDebugGroup[] {
  const groups = new Map<string, AdapterDebugGroup>();
  const ensure = ({ venue, marketType }: AdapterIdentity) => {
    const key = adapterKey(venue, marketType);
    let group = groups.get(key);
    if (!group) {
      const catalog = catalogs.get(key);
      group = {
        key,
        venue,
        marketType,
        catalog: catalog?.items ?? [],
        catalogTotal: catalog?.total ?? 0,
        catalogHasMore: Boolean(catalog?.cursor),
        catalogLoaded: catalog !== undefined,
        ticks: [],
        references: [],
      };
      groups.set(key, group);
    }
    return group;
  };
  routes.forEach((route) => ensure({ venue: route.venue, marketType: route.market_type }));
  snapshot?.tick_store.markets.forEach((market) => {
    const identity = parseAdapterIdentity(market.pair);
    if (identity) ensure(identity).ticks.push(market);
  });
  snapshot?.market_store.entries.forEach((entry) => {
    const identity = parseAdapterIdentity(entry.pair);
    if (identity) ensure(identity).references.push(entry);
  });
  return [...groups.values()].sort((left, right) => left.key.localeCompare(right.key));
}

function filterAdapterGroups(groups: AdapterDebugGroup[], query: string): AdapterDebugGroup[] {
  if (!query) return groups;
  return groups.flatMap((group) => {
    const routeMatches = [
      group.key,
      VENUE_LABELS[group.venue],
      marketLabel(group.venue, group.marketType),
    ].some((value) => value.toLocaleLowerCase().includes(query));
    if (routeMatches) return [group];
    const ticks = group.ticks.filter((market) => JSON.stringify(market).toLocaleLowerCase().includes(query));
    const references = group.references.filter((entry) => JSON.stringify(entry).toLocaleLowerCase().includes(query));
    // 目录结果由 /catalog 按当前 query 服务端筛选；本地过滤只负责防止防抖等待期间
    // 仍显示上一轮目录缓存，不再把完整目录限制在首次加载的前 80 条。
    const catalog = group.catalog.filter((entry) => JSON.stringify(entry).toLocaleLowerCase().includes(query));
    return catalog.length + ticks.length + references.length > 0
      ? [{ ...group, catalog, ticks, references }]
      : [];
  });
}

function isAbortError(reason: unknown): boolean {
  return (reason instanceof DOMException && reason.name === "AbortError")
    || (reason instanceof Error && reason.name === "AbortError");
}

function parseAdapterIdentity(pair: string | null): AdapterIdentity | null {
  if (!pair) return null;
  const [venue, marketType] = pair.split(":");
  if (!VENUES.has(venue as Venue) || !MARKET_TYPES.has(marketType as AccountMarketType)) return null;
  return { venue: venue as Venue, marketType: marketType as AccountMarketType };
}

function adapterKey(venue: Venue, marketType: AccountMarketType): string {
  return `${venue}:${marketType}`;
}

function instrumentFromPair(pair: string | null): string | null {
  if (!pair) return null;
  const parts = pair.split(":");
  return parts.length >= 3 ? parts.slice(2).join(":") : pair;
}

function formatIsoTime(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleTimeString("zh-CN", { hour12: false });
}

function formatNsTime(value: string | null): string {
  if (value === null) return t("时间不可用");
  try {
    const milliseconds = Number(BigInt(value) / 1_000_000n);
    const date = new Date(milliseconds);
    return Number.isNaN(date.getTime())
      ? value
      : date.toLocaleTimeString("zh-CN", { hour12: false, fractionalSecondDigits: 3 });
  } catch {
    return value;
  }
}

function formatDurationNs(value: string): string {
  try {
    const milliseconds = Number(BigInt(value)) / 1_000_000;
    return `${milliseconds.toFixed(milliseconds < 10 ? 3 : 1)} ms`;
  } catch {
    return `${value} ns`;
  }
}
