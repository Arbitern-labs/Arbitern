//! 界面动效的两个小工具（配合 ui/motion.css；节奏与写法参照 transitions.dev 的免费配方，按本项目的暗色变量重写）：
//!
//! - installExitAnimations：弹窗、下拉面板、右键菜单、提示条被 React 移除时，在原位置放一个不可交互的副本播放
//!   退场动画后删掉。这样各处照常用 `{open ? <X/> : null}` 写法，不用每个弹窗自己管理「正在关闭」状态。
//! - TickNum：数值文本变化时让新值轻轻滑入；变化太密（实时报价）时最多每 600ms 动一次，避免抖动。
//!
//! 系统要求减少动态效果时两者都不动。
import { useEffect, useRef, useState, type ReactNode } from "react";

const reduced = () => typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

/** 需要退场动画的浮层根节点；与 motion.css 的 .t-leaving 规则一一对应。 */
const LEAVING = ".scrim, .a2-bal, .wb-ctx, .wb-toast";
const LEAVE_MS = 260;

/** 被移除的节点本身是浮层，或是只包着一个浮层的 .wbp 传送门外壳（BalanceMenu 等用 createPortal 挂到 body）。 */
function leavingRoot(node: Node): HTMLElement | null {
  // 副本自己被删掉时不再复制（否则会一直循环）。
  if (!(node instanceof HTMLElement) || node.hasAttribute("data-exit-ghost")) return null;
  if (node.matches(LEAVING)) return node;
  const first = node.firstElementChild;
  return node.classList.contains("wbp") && node.childElementCount === 1 && first?.matches(LEAVING) ? node : null;
}

/** 在 document.body 上监听浮层移除并播放退场动画；返回卸载函数。 */
export function installExitAnimations(): () => void {
  if (typeof MutationObserver === "undefined" || reduced()) return () => {};
  const observer = new MutationObserver((records) => {
    for (const record of records) {
      for (const node of record.removedNodes) {
        const root = leavingRoot(node);
        // 画布与 iframe 复制后是空白的，这类浮层直接消失。
        if (!root || root.querySelector("canvas, iframe") || !record.target.isConnected) continue;
        const ghost = root.cloneNode(true) as HTMLElement;
        ghost.setAttribute("data-exit-ghost", "");
        ghost.setAttribute("inert", "");
        ghost.setAttribute("aria-hidden", "true");
        const leaving = ghost.matches(LEAVING) ? ghost : (ghost.firstElementChild as HTMLElement);
        leaving.classList.add("t-leaving");
        const next = record.nextSibling && record.nextSibling.parentNode === record.target ? record.nextSibling : null;
        record.target.insertBefore(ghost, next);
        window.setTimeout(() => ghost.remove(), LEAVE_MS);
      }
    }
  });
  observer.observe(document.body, { childList: true, subtree: true });
  return () => observer.disconnect();
}

/** 数值文本：变化时新值轻轻滑入（见 motion.css 的 .t-tick）。 */
export function TickNum({ value }: { value: ReactNode }) {
  const text = typeof value === "string" || typeof value === "number" ? String(value) : null;
  const [n, setN] = useState(0);
  const last = useRef<{ text: string | null; at: number }>({ text, at: 0 });
  useEffect(() => {
    if (text == null || text === last.current.text) return;
    const now = performance.now();
    const prev = last.current;
    last.current = { text, at: prev.text == null || now - prev.at < 600 ? prev.at : now };
    if (prev.text != null && now - prev.at >= 600 && !reduced()) setN((x) => x + 1);
  }, [text]);
  return <span key={n} className={n ? "t-tick" : undefined}>{value}</span>;
}
