//! 设置页共用的原型小部件：一行一项（SItem）、分组（SGrp）与开关（Tgl）。
//! 交易所设置与系统设置共用，样式来自原型的 sItem / sGrp；只负责结构，不读写任何数据。
import type { ReactNode } from "react";

/* ---------- 小部件：一行一项，标签与说明在左，控件在右侧固定宽度的列里左对齐（与原型 sItem / sGrp 一致） ---------- */
export function SItem({ label, desc, children }: { label: string; desc?: ReactNode; children?: ReactNode }) {
  return <div className="sitem"><div className="sl"><b>{label}</b>{desc ? <small>{desc}</small> : null}</div><div className="sc">{children}</div></div>;
}
export function SGrp({ title, side, danger, children }: { title?: string; side?: ReactNode; danger?: boolean; children: ReactNode }) {
  return <section className={`sgrp ${danger ? "danger" : ""}`}>{title ? <h3><span>{title}</span>{side}</h3> : null}{children}</section>;
}
export function Tgl({ on, onLabel, offLabel, disabled, onChange }: { on: boolean; onLabel: string; offLabel: string; disabled?: boolean; onChange: (v: boolean) => void }) {
  return <button type="button" className={`tgl ${on ? "on" : ""}`} aria-pressed={on} disabled={disabled} onClick={() => onChange(!on)}><i />{on ? onLabel : offLabel}</button>;
}
