import { ArrowClockwise } from "@phosphor-icons/react/dist/csr/ArrowClockwise";
import { Pause } from "@phosphor-icons/react/dist/csr/Pause";
import { Play } from "@phosphor-icons/react/dist/csr/Play";
import { X } from "@phosphor-icons/react/dist/csr/X";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Segmented } from "antd";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { TradingGrid, type ColDef } from "./ui/LazyTradingGrid";
import type {
  MarketEntryDebugView,
  StoreDebugSnapshot,
  TickMarketDebugView,
} from "./api/contracts";
import { ControlApiError, loadStoreDebugSnapshot } from "./api/control-api";
import { t } from "./i18n";
import { displayTickValues } from "./bookDepth";

type StoreTab = "tick" | "market";

const DEBUG_REFRESH_MS = 1_000;

type TickValueRow = TickMarketDebugView["values"][number];

const TICK_VALUE_COLUMNS: ColDef<TickValueRow>[] = [
  { field: "tick_type", headerName: t("类型"), flex: 1, minWidth: 116 },
  { field: "value", headerName: t("值"), flex: 1, minWidth: 120, cellClass: "numeric-cell" },
  { field: "frame_version", headerName: t("帧"), width: 88, cellClass: "numeric-cell" },
  { field: "source_sequence", headerName: t("序列"), width: 96, valueFormatter: ({ value }) => value ?? "-" },
  { field: "received_at_ns", headerName: t("接收时间"), width: 126, valueFormatter: ({ value }) => formatNsTime(value ?? null) },
];

export function DebugStorePanel({ onClose }: { onClose: () => void }) {
  const [snapshot, setSnapshot] = useState<StoreDebugSnapshot | null>(null);
  const [activeTab, setActiveTab] = useState<StoreTab>("tick");
  const [paused, setPaused] = useState(false);
  const [filter, setFilter] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [changedKeys, setChangedKeys] = useState<Set<string>>(new Set());
  const previousFingerprints = useRef<Map<string, string> | null>(null);
  const requestController = useRef<AbortController | null>(null);
  const requestInFlight = useRef(false);

  const refresh = useCallback(async () => {
    if (requestInFlight.current) return;
    requestInFlight.current = true;
    const controller = new AbortController();
    requestController.current = controller;
    try {
      const next = await loadStoreDebugSnapshot(controller.signal);
      const fingerprints = storeFingerprints(next);
      const previous = previousFingerprints.current;
      setChangedKeys(previous ? changedFingerprintKeys(previous, fingerprints) : new Set());
      previousFingerprints.current = fingerprints;
      setSnapshot(next);
      setError(null);
    } catch (reason: unknown) {
      if (!(reason instanceof DOMException && reason.name === "AbortError")) {
        setError(reason instanceof ControlApiError ? reason.message : t("Store 快照读取失败"));
      }
    } finally {
      if (requestController.current === controller) requestController.current = null;
      requestInFlight.current = false;
    }
  }, []);

  useEffect(() => {
    void refresh();
    return () => requestController.current?.abort();
  }, [refresh]);

  useEffect(() => {
    if (paused) return;
    const timer = window.setInterval(() => void refresh(), DEBUG_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [paused, refresh]);

  const query = filter.trim().toLowerCase();
  const tickMarkets = useMemo(
    () => (snapshot?.tick_store.markets ?? []).filter((market) => matchesTickMarket(market, query)),
    [query, snapshot],
  );
  const marketEntries = useMemo(
    () => (snapshot?.market_store.entries ?? []).filter((entry) => matchesMarketEntry(entry, query)),
    [query, snapshot],
  );

  return (
    <aside className="debug-store-panel" role="dialog" aria-modal="false" aria-labelledby="debug-store-title">
      <header className="debug-store-panel__header">
        <div>
          <strong id="debug-store-title">{t("Store 调试")}</strong>
          <small>{paused ? t("已暂停") : t("每 {0}ms 更新", [DEBUG_REFRESH_MS])} {snapshot ? formatIsoTime(snapshot.generated_at) : t("正在连接")}</small>
        </div>
        <div className="debug-store-panel__actions">
          <Button className="icon-button" variant="ghost" size="icon-sm" type="button" onClick={() => setPaused((value) => !value)} aria-label={paused ? t("继续刷新") : t("暂停刷新")} title={paused ? t("继续刷新") : t("暂停刷新")}>
            {paused ? <Play size={16} /> : <Pause size={16} />}
          </Button>
          <Button className="icon-button" variant="ghost" size="icon-sm" type="button" onClick={() => void refresh()} aria-label={t("立即刷新")} title={t("立即刷新")}>
            <ArrowClockwise size={16} />
          </Button>
          <Button className="icon-button" variant="ghost" size="icon-sm" type="button" onClick={onClose} aria-label={t("关闭 Store 调试")} title={t("关闭")} autoFocus>
            <X size={16} weight="bold" />
          </Button>
        </div>
      </header>

      <div className="debug-store-panel__toolbar">
        <Segmented
          className="debug-store-tabs"
          aria-label={t("Store 类型")}
          value={activeTab}
          options={[
            { value: "tick", label: `TickStore ${snapshot?.tick_store.market_count ?? 0}` },
            { value: "market", label: `MarketStore ${snapshot?.market_store.entry_count ?? 0}` },
          ]}
          onChange={(value) => setActiveTab(value as StoreTab)}
        />
        <label className="debug-store-filter">
          <span>{t("筛选当前 Store")}</span>
          <Input value={filter} onChange={(event) => setFilter(event.target.value)} placeholder="pair / kind / value" />
        </label>
      </div>

      {error ? <p className="debug-store-panel__error" role="alert">{error}</p> : null}
      {!snapshot && !error ? <p className="debug-store-panel__state">{t("正在读取 Store 快照...")}</p> : null}

      {snapshot && activeTab === "tick" ? (
        <section className="debug-store-panel__body" role="tabpanel" aria-label="TickStore">
          <p className="debug-store-panel__summary">
            {tickMarkets.length} / {snapshot.tick_store.market_count}  {t("个市场，")}{snapshot.tick_store.value_count}  {t("个最新值")}
          </p>
          {tickMarkets.length === 0 ? <p className="debug-store-panel__state">{t("没有匹配的 TickStore 数据。")}</p> : tickMarkets.map((market) => (
            <TickMarketRow key={market.pair_id} market={market} changed={changedKeys.has(`tick:${market.pair_id}`)} />
          ))}
        </section>
      ) : null}

      {snapshot && activeTab === "market" ? (
        <section className="debug-store-panel__body" role="tabpanel" aria-label="MarketStore">
          <p className="debug-store-panel__summary">
            {marketEntries.length} / {snapshot.market_store.entry_count}  {t("个参考数据快照")}
          </p>
          {marketEntries.length === 0 ? <p className="debug-store-panel__state">{t("没有匹配的 MarketStore 数据。")}</p> : marketEntries.map((entry) => (
            <MarketEntryRow key={entry.key} entry={entry} changed={changedKeys.has(`market:${entry.key}`)} />
          ))}
        </section>
      ) : null}
    </aside>
  );
}

function TickMarketRow({ market, changed }: { market: TickMarketDebugView; changed: boolean }) {
  return (
    <details className="debug-store-row" data-changed={changed || undefined}>
      <summary>
        <span><strong>{market.pair ?? `PairId ${market.pair_id}`}</strong><small>frame {market.frame_version}</small></span>
        <time>{formatNsTime(market.received_at_ns)}</time>
      </summary>
      <div className="debug-store-table-wrap">
        <TradingGrid
          className="debug-store-table"
          rows={displayTickValues(market)}
          columns={TICK_VALUE_COLUMNS}
          emptyLabel={t("该市场暂无 Tick 值")}
          getRowId={({ data }) => data.tick_type}
          autoHeight
        />
      </div>
    </details>
  );
}

function MarketEntryRow({ entry, changed }: { entry: MarketEntryDebugView; changed: boolean }) {
  return (
    <details className="debug-store-row" data-changed={changed || undefined}>
      <summary>
        <span><strong>{entry.pair}</strong><small>{entry.kind} / {entry.source}</small></span>
        <time>{formatNsTime(entry.received_at_ns)}</time>
      </summary>
      <pre>{JSON.stringify(entry.data, null, 2)}</pre>
    </details>
  );
}

function storeFingerprints(snapshot: StoreDebugSnapshot): Map<string, string> {
  const fingerprints = new Map<string, string>();
  snapshot.tick_store.markets.forEach((market) => {
    fingerprints.set(`tick:${market.pair_id}`, `${market.frame_version}:${market.received_at_ns ?? ""}`);
  });
  snapshot.market_store.entries.forEach((entry) => {
    fingerprints.set(`market:${entry.key}`, JSON.stringify(entry.data));
  });
  return fingerprints;
}

function changedFingerprintKeys(previous: Map<string, string>, next: Map<string, string>): Set<string> {
  return new Set([...next].filter(([key, value]) => previous.get(key) !== value).map(([key]) => key));
}

function matchesTickMarket(market: TickMarketDebugView, query: string): boolean {
  if (!query) return true;
  return [market.pair, String(market.pair_id), ...market.values.flatMap((value) => [value.tick_type, value.value])]
    .some((value) => value?.toLowerCase().includes(query));
}

function matchesMarketEntry(entry: MarketEntryDebugView, query: string): boolean {
  if (!query) return true;
  return [entry.key, entry.pair, entry.kind, entry.source, JSON.stringify(entry.data)]
    .some((value) => value.toLowerCase().includes(query));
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
      ? String(value)
      : date.toLocaleTimeString("zh-CN", { hour12: false, fractionalSecondDigits: 3 });
  } catch {
    return String(value);
  }
}
