// 加载中的占位（骨架屏）：按最终内容的形状预留空间，数据到了直接替换，页面不跳动。
// 规则：控制台里任何读取过程都用骨架屏，不出现“正在读取…”之类的文字；屏幕阅读器通过 aria-busy 与隐藏标签得知正在加载。
import type { CSSProperties, ReactNode } from "react";
import { t } from "../i18n";
import "./skeleton.css";

type Size = number | string;
const px = (v: Size | undefined) => (typeof v === "number" ? `${v}px` : v);

/** 单块占位：默认一行文字高度。 */
export function Sk({ w = "100%", h = 12, r = 4, style, className = "" }: { w?: Size; h?: Size; r?: Size; style?: CSSProperties; className?: string }) {
  return <span className={`a2-sk ${className}`} aria-hidden="true" style={{ width: px(w), height: px(h), borderRadius: px(r), ...style }} />;
}

/** 包住一组占位块：对辅助技术声明“正在加载”，视觉上只有骨架。 */
export function SkGroup({ label, children, className = "", style }: { label?: string; children: ReactNode; className?: string; style?: CSSProperties }) {
  return (
    <div className={`a2-skg ${className}`} role="status" aria-busy="true" style={style}>
      <span className="a2-sk-sr">{label ?? t("正在加载")}</span>
      {children}
    </div>
  );
}

/** 列表 / 表格的占位行：每行若干列，宽度按比例。 */
export function SkRows({ rows = 4, cols = [40, 20, 25], h = 12, gap = 14, rowH = 34, label, className = "" }: {
  rows?: number; cols?: number[]; h?: number; gap?: number; rowH?: number; label?: string; className?: string;
}) {
  return (
    <SkGroup label={label} className={`a2-sk-rows ${className}`}>
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="a2-sk-row" style={{ height: rowH, gap }}>
          {cols.map((c, j) => <Sk key={j} w={`${c}%`} h={h} style={{ opacity: 1 - i * 0.12 }} />)}
        </div>
      ))}
    </SkGroup>
  );
}
