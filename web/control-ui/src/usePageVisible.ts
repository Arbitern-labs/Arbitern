//! 浏览器页签是否可见的单一事实源：轮询类数据源在页签隐藏时暂停，重新可见时立即刷新一次。
//! 输入是 document.visibilityState 与 visibilitychange 事件，输出是 React hook 与非组件代码可用的订阅函数。
//! 不负责具体请求、定时器或 WebSocket 连接；各数据源只把可见性作为自己是否运行的条件之一。
import { useSyncExternalStore } from "react";

export const pageVisible = () => typeof document === "undefined" || document.visibilityState !== "hidden";

export function onPageVisibilityChange(listener: () => void): () => void {
  document.addEventListener("visibilitychange", listener);
  return () => document.removeEventListener("visibilitychange", listener);
}

/** 页签当前是否可见。把它放进轮询 effect 的条件与依赖：隐藏时 effect 清理定时器，可见时重新执行并立即读取一次。 */
export function usePageVisible(): boolean {
  return useSyncExternalStore(onPageVisibilityChange, pageVisible, () => true);
}
