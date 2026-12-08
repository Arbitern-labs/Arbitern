// 状态栏右下角的部署机器资源：CPU / 内存 / 磁盘的当前占用（每 5 秒读一次）。
// 点开后向上弹出历史面板：1 小时、24 小时、7 天三档（后端每分钟采样一次，最多保留 7 天）。
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { getHostMetrics, getHostMetricsHistory, type HostHistory, type HostHistoryRange, type HostMetrics as HostMetricsView, type HostSample } from "../api/control-api";
import { t } from "../i18n";
import { usePageVisible } from "../usePageVisible";
import { Sk, SkGroup } from "../ui/Skeleton";

const GB = 1024 ** 3;
export const gbText = (bytes: number) => (bytes / GB).toFixed(bytes >= 100 * GB ? 0 : 1);

type Usage = { used_bytes: number; total_bytes: number } | null;
const share = (u: Usage) => (u && u.total_bytes > 0 ? (u.used_bytes / u.total_bytes) * 100 : null);
const level = (pct: number | null) => (pct == null ? "" : pct >= 90 ? "err" : pct >= 75 ? "warn" : "");

const RANGES: { id: HostHistoryRange; label: string }[] = [
  { id: "1h", label: "1 小时" },
  { id: "24h", label: "24 小时" },
  { id: "7d", label: "7 天" },
];
const SPAN_MS: Record<HostHistoryRange, number> = { "1h": 3_600_000, "24h": 86_400_000, "7d": 7 * 86_400_000 };

function timeText(ms: number, range: HostHistoryRange) {
  const d = new Date(ms), p = (n: number) => String(n).padStart(2, "0");
  const hm = `${p(d.getHours())}:${p(d.getMinutes())}`;
  return range === "7d" ? `${d.getMonth() + 1}/${d.getDate()} ${hm}` : hm;
}

type Metric = {
  key: "cpu" | "mem" | "disk";
  label: string;
  pct: (s: HostSample) => number | null;
  detail: (s: HostSample) => string;
};
const METRICS: Metric[] = [
  { key: "cpu", label: "CPU", pct: (s) => s.cpu_percent, detail: (s) => (s.cpu_percent == null ? "--" : `${s.cpu_percent.toFixed(1)}%`) },
  { key: "mem", label: "内存", pct: (s) => share(s.memory), detail: (s) => (s.memory ? `${gbText(s.memory.used_bytes)} / ${gbText(s.memory.total_bytes)} GB` : "--") },
  { key: "disk", label: "磁盘", pct: (s) => share(s.disk), detail: (s) => (s.disk ? `${gbText(s.disk.used_bytes)} / ${gbText(s.disk.total_bytes)} GB` : "--") },
];

const W = 360, H = 64;

/** 一条 0–100% 的折线：横轴是整个时间范围，缺数据（停机、读不到）的地方断开不连线。 */
function Spark({ history, metric, hover, onHover }: {
  history: HostHistory;
  metric: Metric;
  hover: number | null;
  onHover: (at: number | null) => void;
}) {
  const end = Date.now(), start = end - SPAN_MS[history.range];
  const x = (ms: number) => ((ms - start) / (end - start)) * W;
  const y = (pct: number) => H - 2 - (Math.min(100, Math.max(0, pct)) / 100) * (H - 4);
  const gap = history.step_ms * 2.5;
  const segs: string[] = [];
  let cur = "", prev: number | null = null;
  for (const s of history.points) {
    const v = metric.pct(s);
    if (v == null || (prev != null && s.at_ms - prev > gap)) { if (cur) segs.push(cur); cur = ""; }
    if (v != null) cur += `${cur ? "L" : "M"}${x(s.at_ms).toFixed(1)},${y(v).toFixed(1)}`;
    prev = v == null ? null : s.at_ms;
  }
  if (cur) segs.push(cur);
  const values = history.points.map(metric.pct).filter((v): v is number => v != null);
  const last = values.length ? values[values.length - 1] : null;
  const avg = values.length ? values.reduce((a, b) => a + b, 0) / values.length : null;
  const peak = values.length ? Math.max(...values) : null;
  const hp = hover == null ? null : history.points.find((s) => s.at_ms === hover) ?? null;
  const hv = hp ? metric.pct(hp) : null;
  const pctText = (v: number | null) => (v == null ? "--" : `${v.toFixed(0)}%`);
  const pick = (e: React.MouseEvent<SVGSVGElement>) => {
    const r = e.currentTarget.getBoundingClientRect();
    const at = start + ((e.clientX - r.left) / r.width) * (end - start);
    let best: HostSample | null = null;
    for (const s of history.points) if (!best || Math.abs(s.at_ms - at) < Math.abs(best.at_ms - at)) best = s;
    onHover(best && Math.abs(best.at_ms - at) <= gap ? best.at_ms : null);
  };
  return (
    <div className={`a2-hh-m ${level(last)}`}>
      <div className="a2-hh-mh">
        <b>{t(metric.label)}</b>
        {hp ? <span className="num">{timeText(hp.at_ms, history.range)} · {metric.detail(hp)}{metric.key === "cpu" ? "" : ` · ${pctText(hv)}`}</span>
          : <span>{t("现在")} <b className="num">{pctText(last)}</b> · {t("平均")} <span className="num">{pctText(avg)}</span> · {t("峰值")} <span className="num">{pctText(peak)}</span></span>}
      </div>
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" className="a2-hh-svg" role="img"
        aria-label={t("{0} 占用：现在 {1}，平均 {2}，峰值 {3}", [t(metric.label), pctText(last), pctText(avg), pctText(peak)])}
        onMouseMove={pick} onMouseLeave={() => onHover(null)}>
        {[75, 90].map((g) => <line key={g} className={`g g${g}`} x1={0} x2={W} y1={y(g)} y2={y(g)} />)}
        {segs.map((d, i) => <path key={i} className="ln" d={d} />)}
        {hp && hv != null ? <><line className="cur" x1={x(hp.at_ms)} x2={x(hp.at_ms)} y1={0} y2={H} /><circle className="dot" cx={x(hp.at_ms)} cy={y(hv)} r={2.5} /></> : null}
      </svg>
    </div>
  );
}

export function HostMetrics() {
  const [m, setM] = useState<HostMetricsView | null>(null);
  const [open, setOpen] = useState(false);
  const [range, setRange] = useState<HostHistoryRange>("24h");
  const [history, setHistory] = useState<HostHistory | null>(null);
  const [failed, setFailed] = useState(false);
  const [hover, setHover] = useState<number | null>(null);
  const visible = usePageVisible();
  const btnRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => getHostMetrics(controller.signal).then(setM).catch(() => undefined);
    void load();
    const timer = window.setInterval(() => void load(), 5000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [visible]);

  // 面板打开时读历史，每分钟刷新一次（与后端采样同频）。
  useEffect(() => {
    if (!open || !visible) return;
    const controller = new AbortController();
    const load = () => getHostMetricsHistory(range, controller.signal)
      .then((h) => { setHistory(h); setFailed(false); })
      .catch((e: unknown) => { if (!controller.signal.aborted) setFailed(!!e); });
    void load();
    const timer = window.setInterval(() => void load(), 60_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [open, range, visible]);

  // 状态栏在底部：面板贴按钮右上方弹出，水平方向夹在视口内。
  const place = () => {
    const el = panelRef.current, btn = btnRef.current;
    if (!el || !btn) return;
    const r = btn.getBoundingClientRect(), margin = 8;
    const w = Math.min(420, innerWidth - margin * 2);
    el.style.width = `${w}px`;
    el.style.left = `${Math.min(Math.max(r.right - w, margin), innerWidth - w - margin)}px`;
    el.style.bottom = `${innerHeight - r.top + 6}px`;
    el.style.maxHeight = `${r.top - 6 - margin}px`;
  };
  useLayoutEffect(() => { if (open) place(); });
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (!panelRef.current?.contains(target) && !btnRef.current?.contains(target)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); setOpen(false); btnRef.current?.focus(); } };
    window.addEventListener("mousedown", onDown, true);
    window.addEventListener("keydown", onKey);
    window.addEventListener("resize", place);
    return () => { window.removeEventListener("mousedown", onDown, true); window.removeEventListener("keydown", onKey); window.removeEventListener("resize", place); };
  }, [open]);

  const item = (label: string, pct: number | null, text: string) => (
    <span className={`a2-host ${level(pct)}`}><span>{label}</span><span className="a2-hbar" aria-hidden="true"><i style={{ width: `${Math.min(100, Math.max(0, pct ?? 0)).toFixed(0)}%` }} /></span><span className="num">{text}</span></span>
  );
  const cpu = m?.cpu_percent ?? null;
  const mem = m?.memory ?? null, disk = m?.disk ?? null;
  const mp = share(mem), dp = share(disk);
  const summary = t("CPU {0}，内存 {1}，磁盘 {2}", [cpu == null ? "--" : `${cpu.toFixed(0)}%`, mp == null ? "--" : `${mp.toFixed(0)}%`, dp == null ? "--" : `${dp.toFixed(0)}%`]);

  return <>
    <button ref={btnRef} type="button" className="a2-hosts" aria-haspopup="dialog" aria-expanded={open}
      aria-label={t("部署机器资源：{0}，查看历史", [summary])}
      title={t("部署这台机器的 CPU、内存和数据盘占用\n超过 75% 标黄，超过 90% 标红\n点击查看最近 7 天的历史")}
      onClick={() => setOpen((o) => !o)}>
      {item("CPU", cpu, cpu == null ? "--" : `${cpu.toFixed(0)}%`)}
      {item(t("内存"), mp, mem ? `${gbText(mem.used_bytes)}/${gbText(mem.total_bytes)} GB` : "--")}
      {item(t("磁盘"), dp, dp == null ? "--" : `${dp.toFixed(0)}%`)}
    </button>
    {open ? createPortal(
      <div className="wbp" data-theme="dark" style={{ display: "contents" }}>
        <div ref={panelRef} className="a2-bal a2-hh" role="dialog" aria-label={t("部署机器资源历史")}>
          <div className="a2-hh-top">
            <b>{t("机器资源")}</b>
            <div className="a2-hh-seg" role="tablist" aria-label={t("时间范围")}>
              {RANGES.map((r) => (
                <button key={r.id} type="button" role="tab" aria-selected={range === r.id} className={range === r.id ? "on" : ""}
                  onClick={() => { setRange(r.id); setHover(null); }}>{t(r.label)}</button>
              ))}
            </div>
          </div>
          <div className="a2-bal-scroll">
            {history && history.range === range
              ? history.points.length
                ? METRICS.map((metric) => <Spark key={metric.key} history={history} metric={metric} hover={hover} onHover={setHover} />)
                : <p className="a2-hh-note">{t("还没有历史数据。后台每分钟记录一次，几分钟后再来看。")}</p>
              : failed ? <p className="a2-hh-note">{t("读取历史失败，稍后自动重试。")}</p>
                : <SkGroup label={t("正在读取机器资源历史")}>{METRICS.map((metric) => (
                  <div key={metric.key} className="a2-hh-m">
                    <div className="a2-hh-mh"><b>{t(metric.label)}</b><Sk w={150} h={10} /></div>
                    <Sk w="100%" h={64} r={6} style={{ display: "block" }} />
                  </div>
                ))}</SkGroup>}
            <p className="a2-hh-foot">{t("每分钟记录一次，最多保留 7 天；虚线为 75% / 90%。")}{disk ? ` ${t("磁盘为数据目录所在的盘。")}` : ""}</p>
          </div>
        </div>
      </div>,
      document.body,
    ) : null}
  </>;
}
