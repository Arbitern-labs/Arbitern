//! 浏览器页签是否可见、以及所在的工作台页面是否在前台的单一事实源：轮询类数据源在页签隐藏或页面
//! 切到后台时暂停，重新可见时立即刷新一次。
//! 输入是 document.visibilityState / visibilitychange 事件与 PageActive 上下文，输出是 React hook 与非组件代码可用的订阅函数。
//! 不负责具体请求、定时器或 WebSocket 连接；各数据源只把可见性作为自己是否运行的条件之一。
import { createContext, useContext, useSyncExternalStore } from "react";

export const pageVisible = () => typeof document === "undefined" || document.visibilityState !== "hidden";

export function onPageVisibilityChange(listener: () => void): () => void {
  document.addEventListener("visibilitychange", listener);
  return () => document.removeEventListener("visibilitychange", listener);
}

/** 工作台里访问过的页面切走后保留（不卸载、只隐藏），以便切回时立刻显示上次的数据；隐藏期间为 false。 */
export const PageActive = createContext(true);

/** 页签可见且所在页面在前台。把它放进轮询 effect 的条件与依赖：隐藏时 effect 清理定时器，可见时重新执行并立即读取一次。 */
export function usePageVisible(): boolean {
  const tab = useSyncExternalStore(onPageVisibilityChange, pageVisible, () => true);
  return useContext(PageActive) && tab;
}
