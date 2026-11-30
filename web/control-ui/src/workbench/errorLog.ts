//! 卡片执行错误记录：后端每秒采样卡片的执行诊断，在出现 / 消失时写入 `hedging.diagnostic` 日志（trace 为卡片 ID，保留 30 天）。
//! 这里读取这些日志并把“出现 / 消失”配成一条错误（开始、结束），供详情右栏回看；另在轮询里发现卡片新出现错误时弹提示。
//! 日志只用于诊断，不是订单或仓位的事实源。
import { useEffect, useRef, useState } from "react";
import { listLogs } from "../api/control-api";
import type { OperatorLogRecord } from "../api/contracts";
import { isAbort } from "../hedgingModel";
import type { CardView } from "./cardModel";
import { usePageVisible } from "../usePageVisible";

const EVENT = "hedging.diagnostic";

export interface CardError {
  at: number;
  /** 已消失的时间；仍在显示时为 null。 */
  ended: number | null;
  text: string;
}

/** 日志按时间倒序；正序配对后再倒回去，最新在前。 */
function pairUp(items: OperatorLogRecord[]): CardError[] {
  const out: CardError[] = [];
  for (const r of [...items].reverse()) {
    if (r.data?.state === "end") {
      let open: CardError | undefined;
      for (let i = out.length - 1; i >= 0 && !open; i--) if (out[i].ended == null && out[i].text === r.message) open = out[i];
      // 开始记录超出本次读取范围的结束记录无法配对，直接略过。
      if (open) open.ended = r.timestamp;
    } else out.push({ at: r.timestamp, ended: null, text: r.message });
  }
  return out.reverse();
}

/** 读取一张卡片的错误记录，每 10 秒刷新；null 表示还在读取。 */
export function useCardErrors(hedgingId: string): CardError[] | null {
  const [rows, setRows] = useState<CardError[] | null>(null);
  const visible = usePageVisible();
  useEffect(() => setRows(null), [hedgingId]);
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => listLogs({ levels: ["warn", "info"], event: EVENT, trace: hedgingId, limit: 100 }, controller.signal)
      .then((page) => { if (!controller.signal.aborted) setRows(pairUp(page.items)); })
      .catch((reason: unknown) => { if (!isAbort(reason)) setRows((r) => r ?? []); });
    void load();
    const timer = window.setInterval(() => void load(), 10_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [hedgingId, visible]);
  return rows;
}

/** 轮询中卡片新出现（或换成另一条）错误时回调，用于弹提示；首次加载已有的错误不提示。 */
export function useNewErrorNotice(views: Map<string, CardView>, onNew: (name: string, text: string) => void) {
  const last = useRef<Map<string, string | null> | null>(null);
  const onNewRef = useRef(onNew);
  onNewRef.current = onNew;
  useEffect(() => {
    const prev = last.current;
    last.current = new Map([...views].map(([id, v]) => [id, v.diagnostic]));
    if (!prev) return;
    for (const [id, v] of views) if (v.diagnostic && prev.has(id) && prev.get(id) !== v.diagnostic) onNewRef.current(v.name, v.diagnostic);
  }, [views]);
}
