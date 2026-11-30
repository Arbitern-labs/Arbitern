import { useEffect, useState } from "react";
import type {
  ConnectionState,
  OperatorLogCursor,
  OperatorLogLevel,
  OperatorLogRecord,
} from "./api/contracts";
import { ControlApiError, listLogLevels, listLogs } from "./api/control-api";
import { Button } from "@/components/ui/button";
import { t } from "./i18n";

const LEVEL_LABELS: Record<OperatorLogLevel, string> = {
  fatal: "Fatal",
  error: "Error",
  warn: "Warn",
  info: "Info",
  debug: "Debug",
  trace: "Trace",
};

export function LogPanel({ connection }: { connection: ConnectionState }) {
  const [availableLevels, setAvailableLevels] = useState<OperatorLogLevel[]>([]);
  const [selectedLevels, setSelectedLevels] = useState<OperatorLogLevel[]>([]);
  const [eventFilter, setEventFilter] = useState("");
  const [traceFilter, setTraceFilter] = useState("");
  const [records, setRecords] = useState<OperatorLogRecord[]>([]);
  const [cursor, setCursor] = useState<OperatorLogCursor | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    void listLogLevels(controller.signal)
      .then((levels) => {
        setAvailableLevels(levels);
        setSelectedLevels(levels);
      })
      .catch((cause: unknown) => {
        if (controller.signal.aborted) return;
        setError(errorMessage(cause));
        setLoading(false);
      });
    return () => controller.abort();
  }, []);

  useEffect(() => {
    if (selectedLevels.length === 0) {
      setRecords([]);
      setCursor(null);
      setLoading(false);
      return;
    }
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    void listLogs({
      levels: selectedLevels,
      event: eventFilter.trim() || undefined,
      trace: traceFilter.trim() || undefined,
    }, controller.signal)
      .then((page) => {
        setRecords(page.items);
        setCursor(page.cursor);
        setLoading(false);
      })
      .catch((cause: unknown) => {
        if (controller.signal.aborted) return;
        setError(errorMessage(cause));
        setLoading(false);
      });
    return () => controller.abort();
  }, [selectedLevels, eventFilter, traceFilter]);

  const toggleLevel = (level: OperatorLogLevel) => {
    setSelectedLevels((current) =>
      current.includes(level) ? current.filter((item) => item !== level) : [...current, level],
    );
  };

  const loadMore = async () => {
    if (!cursor || loadingMore || selectedLevels.length === 0) return;
    setLoadingMore(true);
    setError(null);
    try {
      const page = await listLogs({
        levels: selectedLevels,
        event: eventFilter.trim() || undefined,
        trace: traceFilter.trim() || undefined,
        cursor,
      });
      setRecords((current) => [...current, ...page.items]);
      setCursor(page.cursor);
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setLoadingMore(false);
    }
  };

  return (
    <div className="log-panel">
      <p>{t("服务端运行日志按时间倒序展示；每 5 秒批量持久化一次，最多保留 1 天。")}</p>
      <div className="log-level-filter" role="group" aria-label={t("日志级别")}>
        {availableLevels.map((level) => (
          <label key={level} data-level={level}>
            <input
              type="checkbox"
              checked={selectedLevels.includes(level)}
              onChange={() => toggleLevel(level)}
            />
            <span>{LEVEL_LABELS[level]}</span>
          </label>
        ))}
      </div>
      <div className="log-envelope-filter">
        <label>
          <span>Event</span>
          <input
            value={eventFilter}
            placeholder={t("例如 order.submit.ok")}
            onChange={(event) => setEventFilter(event.target.value)}
          />
        </label>
        <label>
          <span>Trace</span>
          <input
            value={traceFilter}
            placeholder={t("输入完整 trace")}
            onChange={(event) => setTraceFilter(event.target.value)}
          />
        </label>
      </div>
      <p className="detail-notice">{t("控制 API：")}{connectionLabel(connection)}</p>
      {error ? <p className="form-error" role="alert">{error}</p> : null}
      {loading ? <p className="inline-state">{t("正在读取日志…")}</p> : null}
      {!loading && selectedLevels.length === 0 ? (
        <p className="inline-state">{t("请至少选择一个日志级别")}</p>
      ) : null}
      {!loading && selectedLevels.length > 0 && records.length === 0 ? (
        <p className="inline-state">{t("当前筛选条件下没有日志")}</p>
      ) : null}
      {records.length > 0 ? (
        <ol className="log-list">
          {records.map((record) => (
            <li key={record.id} data-level={record.level}>
              <div className="log-list__meta">
                <span>
                  <strong>{LEVEL_LABELS[record.level]}</strong>
                  <code>{record.event}</code>
                </span>
                <time dateTime={new Date(record.timestamp).toISOString()}>
                  {formatLogTimestamp(record.timestamp)}
                </time>
              </div>
              {record.trace ? (
                <button
                  className="log-list__trace"
                  type="button"
                  onClick={() => setTraceFilter(record.trace ?? "")}
                >
                  trace {record.trace}
                </button>
              ) : null}
              <p>{record.message}</p>
              {record.data ? <pre>{JSON.stringify(record.data, null, 2)}</pre> : null}
            </li>
          ))}
        </ol>
      ) : null}
      {cursor ? (
        <Button
          className="submit-button setting-action log-panel__more"
          variant="outline"
          size="sm"
          type="button"
          disabled={loadingMore}
          onClick={() => void loadMore()}
        >
          {loadingMore ? t("正在读取…") : t("加载更早日志")}
        </Button>
      ) : null}
    </div>
  );
}

function formatLogTimestamp(timestamp: number): string {
  return new Intl.DateTimeFormat("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    fractionalSecondDigits: 3,
    hour12: false,
  }).format(new Date(timestamp));
}

function connectionLabel(state: ConnectionState): string {
  return { connecting: t("正在连接"), online: t("已连接"), offline: t("未连接") }[state];
}

function errorMessage(cause: unknown): string {
  if (cause instanceof ControlApiError || cause instanceof Error) return cause.message;
  return t("读取日志失败");
}
