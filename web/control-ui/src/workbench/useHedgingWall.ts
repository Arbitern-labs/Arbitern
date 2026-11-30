//! 工作台卡片墙的数据源：每秒读取全部策略（含卡片所需指标），供卡片墙、详情与底部持仓共用。
//! 生命周期随工作台挂载；卸载时取消在途请求与定时器。读取失败保留上一份数据并给出错误，不清空卡片。
//! 编辑、清仓等写操作不在这里，调用方写完后调用 refresh 立即刷新。
//! 每次结果与上一份做结构共享：未变化的策略保持对象引用，避免整墙卡片每秒重渲染。
import { useCallback, useEffect, useRef, useState } from "react";
import { listHedgings } from "../api/control-api";
import type { HedgingRecord } from "../api/contracts";
import { HEDGING_CARD_METRICS, isAbort, message } from "../hedgingModel";
import { shareList } from "../structuralShare";
import { usePageVisible } from "../usePageVisible";
import { t } from "../i18n";

/** 卡片墙一次读取全部策略；后端没有上限，个位到数十张卡片时单页即可。 */
const PAGE_LIMIT = 500;

export function useHedgingWall() {
  const [items, setItems] = useState<HedgingRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const controllerRef = useRef<AbortController | null>(null);
  const visible = usePageVisible();

  const refresh = useCallback(async () => {
    const signal = controllerRef.current?.signal;
    try {
      const page = await listHedgings({ limit: PAGE_LIMIT, metrics: HEDGING_CARD_METRICS }, signal);
      if (signal?.aborted) return;
      // 内容没变的策略沿用旧对象，卡片 memo 与派生视图只为真正变化的策略重算。
      setItems((prev) => shareList(prev, page.items, (r) => r.hedging.id));
      setError(null);
    } catch (reason: unknown) {
      if (!isAbort(reason)) setError(message(reason, t("策略读取失败。")));
    } finally {
      if (!signal?.aborted) setLoading(false);
    }
  }, []);

  useEffect(() => {
    // 页签隐藏时停止轮询；重新可见时 effect 重跑并立即读取一次。
    if (!visible) return;
    const controller = new AbortController();
    controllerRef.current = controller;
    let inFlight = false;
    const tick = () => {
      if (inFlight) return;
      inFlight = true;
      void refresh().finally(() => { inFlight = false; });
    };
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => {
      controller.abort();
      window.clearInterval(timer);
    };
  }, [refresh, visible]);

  return { items, loading, error, refresh };
}
