//! 控制流状态：建立 WebSocket 控制流并把 snapshot 与增量事件归并成控制台快照，断线 2 秒后重连；另每 2 秒拉取最近记录（调用方可关闭；页签隐藏时暂停）。
//! 增量事件按到达顺序排队、每 250ms 一次性提交，避免行情事件逐条触发整页渲染；snapshot 到达或重连时丢弃未提交的旧事件。
//! 不负责页面渲染、写操作或成交通知的展示。
import { useEffect, useRef, useState } from "react";
import { listRecords, openControlStream } from "./api/control-api";
import { onPageVisibilityChange, pageVisible, usePageVisible } from "./usePageVisible";
import type {
  ConnectionState,
  ControlBootstrap,
  ControlEvent,
  RecordView,
  SettingsSummary,
} from "./api/contracts";

const EMPTY_SETTINGS: SettingsSummary = {
  indicators: 0,
  thresholds: 0,
  strategies: 0,
  statistics: 0,
  accounts: 0,
  notifications: 0,
  tokens: 0,
};

/** 增量事件合并提交的间隔：期间到达的事件按原顺序一次性归并，整页每秒最多重渲染约 4 次。
 *  页签隐藏时放慢到 2 秒，连接保持、排队有界，重新可见时立即提交。 */
const EVENT_FLUSH_MS = 250;
const HIDDEN_EVENT_FLUSH_MS = 2_000;

const EMPTY_BOOTSTRAP: ControlBootstrap = {
  revision: 0,
  generated_at: new Date(0).toISOString(),
  opportunities: [],
  records: [],
  settings: EMPTY_SETTINGS,
};

function applyEvent(state: ControlBootstrap, event: ControlEvent): ControlBootstrap {
  if (event.type === "snapshot") return event.data;
  if (event.type === "snapshot_required") return state;
  if (event.revision <= state.revision) return state;

  switch (event.type) {
    case "opportunity_upserted":
      return {
        ...state,
        revision: event.revision,
        // 行情 Tick 只替换对应监控的内容，不改变现有卡片位置；新建监控追加到末尾。
        // 初始 snapshot 已按稳定 ID 排序，因此实时更新和重连后都不会因更新先后上下跳动。
        opportunities: state.opportunities.some((item) => item.id === event.data.id)
          ? state.opportunities.map((item) => item.id === event.data.id ? event.data : item)
          : [...state.opportunities, event.data],
      };
    case "opportunity_removed":
      return {
        ...state,
        revision: event.revision,
        opportunities: state.opportunities.filter((item) => item.id !== event.id),
      };
    case "record_appended":
      return {
        ...state,
        revision: event.revision,
        records: [event.data, ...state.records].slice(0, 200),
      };
    case "settings_changed":
      return { ...state, revision: event.revision, settings: event.data };
  }
}

export function useControlPlane(
  onRecordAppended?: (record: RecordView) => void,
  { pollRecords = true }: { pollRecords?: boolean } = {},
) {
  const [snapshot, setSnapshot] = useState<ControlBootstrap>(EMPTY_BOOTSTRAP);
  const [connection, setConnection] = useState<ConnectionState>("connecting");
  const recordsRevisionRef = useRef(0);
  const onRecordAppendedRef = useRef(onRecordAppended);
  onRecordAppendedRef.current = onRecordAppended;
  const visible = usePageVisible();

  useEffect(() => {
    let disposed = false;
    let generation = 0;
    let closeStream: (() => void) | undefined;
    let retryTimer: number | undefined;
    // 增量事件先按到达顺序排队，定时一次性归并进快照；顺序与 revision 语义与逐条应用完全相同。
    let pending: ControlEvent[] = [];
    let flushTimer: number | undefined;
    const dropPending = () => {
      pending = [];
      if (flushTimer !== undefined) window.clearTimeout(flushTimer);
      flushTimer = undefined;
    };
    const flush = () => {
      flushTimer = undefined;
      const batch = pending;
      pending = [];
      if (batch.length) setSnapshot((current) => batch.reduce(applyEvent, current));
    };
    const showFlush = () => {
      if (!pageVisible() || flushTimer === undefined) return;
      window.clearTimeout(flushTimer);
      flush();
    };
    const stopShowFlush = onPageVisibilityChange(showFlush);

    const scheduleReconnect = () => {
      if (disposed || retryTimer !== undefined) return;
      retryTimer = window.setTimeout(() => {
        retryTimer = undefined;
        connect();
      }, 2_000);
    };

    function connect() {
      const currentGeneration = ++generation;
      closeStream?.();
      dropPending();
      closeStream = openControlStream(
        (event) => {
          if (disposed || currentGeneration !== generation) return;
          if (event.type === "snapshot") {
            dropPending();
            recordsRevisionRef.current += 1;
            setSnapshot(event.data);
            setConnection("online");
            return;
          }
          if (event.type === "snapshot_required") {
            closeStream?.();
            return;
          }
          if (event.type === "record_appended") {
            recordsRevisionRef.current += 1;
            onRecordAppendedRef.current?.(event.data);
          }
          pending.push(event);
          flushTimer ??= window.setTimeout(flush, pageVisible() ? EVENT_FLUSH_MS : HIDDEN_EVENT_FLUSH_MS);
        },
        () => {
          if (disposed || currentGeneration !== generation) return;
          setConnection("offline");
          scheduleReconnect();
        },
      );
    }

    connect();

    return () => {
      disposed = true;
      generation += 1;
      closeStream?.();
      dropPending();
      stopShowFlush();
      if (retryTimer !== undefined) window.clearTimeout(retryTimer);
    };
  }, []);

  useEffect(() => {
    if (!pollRecords || !visible) return;
    const controller = new AbortController();
    let requestInFlight = false;
    const refresh = window.setInterval(() => {
      if (requestInFlight) return;
      requestInFlight = true;
      const startedAtRevision = recordsRevisionRef.current;
      void listRecords(controller.signal)
        .then((records) => setSnapshot((current) =>
          recordsRevisionRef.current === startedAtRevision
            ? { ...current, records: records.slice(0, 200) }
            : current,
        ))
        .catch((error: unknown) => {
          if (!(error instanceof DOMException && error.name === "AbortError")) {
            // The control stream remains authoritative for live strategy state; a transient
            // ledger read failure must not force the whole console offline.
          }
        })
        .finally(() => {
          requestInFlight = false;
        });
    }, 2_000);
    return () => {
      controller.abort();
      window.clearInterval(refresh);
    };
  }, [pollRecords, visible]);

  return { snapshot, connection };
}
