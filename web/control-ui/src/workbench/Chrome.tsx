//! 工作台外框（方案 A2）：顶栏（品牌、套利工作台 / 利润 / 已启用插件 / 设置、搜索价差或命令、总余额、添加价差）、命令面板（⌘K / “/”）与状态栏。只做深色。
//! 状态栏显示各交易所下单延迟、权益合计、今日净收益与最高风险，权益与收益各自定时读取；命令面板只调用工作台传入的动作。
//! 不负责页面内容与交易写操作。
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { getHostMetrics, listEpisodes, type HostMetrics as HostMetricsView } from "../api/control-api";
import { useAccountEquity } from "./equityStore";
import type { AccountView, ExecutionApiLatencyResponse, HedgingRecord, Venue } from "../api/contracts";
import { accountSyncDegradedMessage } from "../App";
import { summarizeProfit } from "../profit-display";
import { VENUE_LABELS } from "../VenueLogo";
import { moneyText, signedText, type CardView } from "./cardModel";
import { UpdateBadge } from "./UpdateBadge";
import { BalanceMenu, type SettingsTarget } from "./BalanceMenu";
import { VenueBadge } from "./VenueBadge";
import { t } from "../i18n";
import { usePageVisible } from "../usePageVisible";

/** 左上角显示的应用版本（SemVer，如 v1.4.0 或开发版 v1.5.0-dev.3）。 */
const APP_VERSION = __APP_VERSION__;

export type Page = "watch" | "profit" | "settings" | `plugin:${string}`;

export function TopBar({ theme, page, counts, plugins, accounts, onPage, onPalette, onAdd, onManage }: {
  theme: "dark" | "light";
  page: Page;
  counts: { watch: number };
  plugins: ReadonlyArray<{ id: string; title: string }>;
  accounts: AccountView[];
  onPage: (p: Page) => void;
  onPalette: () => void;
  onAdd: () => void;
  onManage: (target: SettingsTarget) => void;
}) {
  const tab = (key: Page, label: string, n: number | null = null) => (
    <button key={key} type="button" role="tab" aria-selected={page === key} className={`page ${page === key ? "on" : ""}`} onClick={() => onPage(key)}>{label}{n == null ? null : <span className="n">{n.toLocaleString("en-US")}</span>}</button>);
  return (
    // .wbp 包装用 display: contents，不占工作台网格行，只给原型样式提供作用域与主题。
    <div className="wbp" data-theme={theme} style={{ display: "contents" }}><header className="topbar">
      <div className="brand"><span className="a2-logo" aria-hidden="true" /><b>arbitern</b></div>
      <nav className="pages" role="tablist" aria-label={t("页面")}>
        {tab("watch", t("套利工作台"), counts.watch)}
        {tab("profit", t("利润"))}
        {plugins.map(({ id, title }) => tab(`plugin:${id}`, title))}
        {tab("settings", t("设置"))}
      </nav>
      <button type="button" className="cmd" aria-label={t("打开命令面板")} onClick={onPalette}><span>{t("搜索")}</span><kbd>⌘K</kbd></button>
      <div className="tb-right">
        <UpdateBadge theme={theme} />
        <BalanceMenu accounts={accounts} onManage={onManage} />
        <button type="button" className="btn primary" onClick={onAdd}>{t("+ 添加价差")} <kbd>N</kbd></button>
      </div>
    </header></div>
  );
}

export interface PaletteItem { group: string; label: string; sub?: string; key?: string; run: () => void }

export function Palette({ theme, items, onClose }: { theme: "dark" | "light"; items: PaletteItem[]; onClose: () => void }) {
  const [q, setQ] = useState("");
  const [index, setIndex] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);
  const norm = (s: string) => s.toUpperCase().replace(/[\s/\-_:]/g, "");
  const list = useMemo(() => items.filter((it) => !q || norm(it.label + (it.sub ?? "")).includes(norm(q))), [items, q]);
  const at = Math.min(index, Math.max(0, list.length - 1));
  const run = (i: number) => { const it = list[i]; if (!it) return; onClose(); it.run(); };
  useEffect(() => { listRef.current?.querySelector(".pitem.on")?.scrollIntoView({ block: "nearest" }); }, [at]);
  let group = "";
  return (
    <div className="wbp" data-theme={theme} style={{ display: "contents" }}>
      <div className="scrim" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose(); }}>
        <div className="palette" role="dialog" aria-modal="true" aria-label={t("命令面板")}>
          <input autoFocus placeholder={t("搜索价差、操作…")} autoComplete="off" spellCheck={false} aria-label={t("搜索价差或操作")} value={q}
            onChange={(e) => { setQ(e.target.value); setIndex(0); }}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); setIndex((i) => Math.max(0, Math.min(list.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)))); }
              else if (e.key === "Enter") { e.preventDefault(); run(at); }
              else if (e.key === "Escape") { e.preventDefault(); onClose(); }
            }} />
          <div className="plist" ref={listRef}>
            {list.length ? list.map((it, i) => {
              const head = it.group !== group ? <div className="pgroup">{(group = it.group)}</div> : null;
              return <div key={`${it.group}-${it.label}-${i}`}>{head}
                <div className={`pitem ${i === at ? "on" : ""}`} onMouseEnter={() => setIndex(i)} onClick={() => run(i)}>
                  <div style={{ minWidth: 0 }}><div>{it.label}</div>{it.sub ? <div className="s2 num">{it.sub}</div> : null}</div>
                  <span className="k num">{it.key ? <kbd>{it.key}</kbd> : null}</span></div></div>;
            }) : <div className="tempty">{t("没有匹配的价差或操作")}</div>}
          </div>
          <div className="pfoot"><span><kbd>↑</kbd> <kbd>↓</kbd>  {t("选择")}</span><span><kbd>Enter</kbd>  {t("执行")}</span><span><kbd>Esc</kbd>  {t("关闭")}</span></div>
        </div>
      </div>
    </div>
  );
}

/** 权益合计（所有账户钱包权益之和，来自共用的权益读取）与今日净收益（北京时间当天结束的回合，按 USDT 计）。 */
function useTotals() {
  const byAccount = useAccountEquity();
  const values = Object.values(byAccount).filter((x): x is number => x != null);
  const equity = values.length ? values.reduce((s, v) => s + v, 0) : null;
  const [today, setToday] = useState<number | null>(null);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = async () => {
      const page = await listEpisodes({ limit: 200, statuses: ["closed"] }, controller.signal);
      if (!controller.signal.aborted) setToday(summarizeProfit(page.items, "USDT", "month", Date.now()).today);
    };
    void load().catch(() => undefined);
    const timer = window.setInterval(() => void load().catch(() => undefined), 30_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [visible]);
  return { equity, today };
}

/** 所有有持仓腿里账户维持保证金比率最高的一项。 */
function highestRisk(records: HedgingRecord[], views: Map<string, CardView>): { text: string; venue: string } | null {
  let best: { value: number; venue: string } | null = null;
  for (const r of records) {
    if (!views.get(r.hedging.id)?.hasPosition) continue;
    for (const side of [r.long, r.short]) {
      const m = side.risk?.accountMetrics.find((x) => x.kind === "account_maintenance_ratio" && x.status === "fresh");
      const v = m?.value == null ? NaN : Number(m.value);
      if (Number.isFinite(v) && (!best || v > best.value)) best = { value: v, venue: side.leg.market.split("-")[0] };
    }
  }
  return best ? { text: `MMR ${(best.value * 100).toFixed(0)}%`, venue: best.venue } : null;
}

/** 部署这台机器的 CPU / 内存 / 磁盘（方案 A2 状态栏右下）。后端还没有主机指标接口，先显示 --；接口加上后在这里读取并填入百分比。 */
const GB = 1024 ** 3;
const gbText = (bytes: number) => (bytes / GB).toFixed(bytes >= 100 * GB ? 0 : 1);

/** 右下角的部署机器资源：每 5 秒读一次后端；读不到（旧后端、非 Linux）显示 --。超过 75% 标黄，超过 90% 标红。 */
function HostMetrics() {
  const [m, setM] = useState<HostMetricsView | null>(null);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => getHostMetrics(controller.signal).then(setM).catch(() => undefined);
    void load();
    const timer = window.setInterval(() => void load(), 5000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [visible]);
  const item = (label: string, pct: number | null, text: string, tip: string) => {
    const lv = pct == null ? "" : pct >= 90 ? "err" : pct >= 75 ? "warn" : "";
    return <span className={`a2-host ${lv}`}><span title={tip}>{label}</span><span className="a2-hbar" aria-hidden="true"><i style={{ width: `${Math.min(100, Math.max(0, pct ?? 0)).toFixed(0)}%` }} /></span><span className="num">{text}</span></span>;
  };
  const cpu = m?.cpu_percent ?? null;
  const mem = m?.memory ?? null, disk = m?.disk ?? null;
  const share = (u: { used_bytes: number; total_bytes: number } | null) => (u && u.total_bytes > 0 ? (u.used_bytes / u.total_bytes) * 100 : null);
  const mp = share(mem), dp = share(disk);
  return (
    <span className="a2-hosts" aria-label={t("部署机器资源")}>
      {item("CPU", cpu, cpu == null ? "--" : `${cpu.toFixed(0)}%`, t("部署这台机器的 CPU 使用率\n全部核心平均\n超过 75% 标黄，超过 90% 标红"))}
      {item(t("内存"), mp, mem ? `${gbText(mem.used_bytes)}/${gbText(mem.total_bytes)} GB` : "--",
        mem ? t("部署这台机器的内存\n已用 {0} GB / 共 {1} GB（{2}%）", [gbText(mem.used_bytes), gbText(mem.total_bytes), mp!.toFixed(0)]) : t("部署这台机器的内存使用"))}
      {item(t("磁盘"), dp, dp == null ? "--" : `${dp.toFixed(0)}%`,
        disk ? t("数据目录所在磁盘\n已用 {0} GB / 共 {1} GB\n满了以后行情与成交记录无法写入", [gbText(disk.used_bytes), gbText(disk.total_bytes)]) : t("部署这台机器的磁盘使用\n满了以后行情与成交记录无法写入"))}
    </span>
  );
}

export function StatusBar({ theme, latency, records, views, accounts }: {
  theme: "dark" | "light";
  latency: ExecutionApiLatencyResponse | null;
  records: HedgingRecord[];
  views: Map<string, CardView>;
  accounts: AccountView[];
}) {
  const { equity, today } = useTotals();
  const [now, setNow] = useState(Date.now());
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    setNow(Date.now());
    const t = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, [visible]);
  const venues = useMemo(() => {
    const out = new Map<Venue, { ms: number | null; off: boolean }>();
    for (const item of latency?.items ?? []) {
      const cur = out.get(item.venue), off = item.status === "failed";
      const ms = item.rtt_ms ?? null;
      if (!cur) out.set(item.venue, { ms, off });
      else out.set(item.venue, { ms: cur.ms == null ? ms : ms == null ? cur.ms : Math.min(cur.ms, ms), off: cur.off && off });
    }
    return [...out.entries()];
  }, [latency]);
  const risk = highestRisk(records, views);
  const has = records.length > 0;
  const pad = (n: number) => String(n).padStart(2, "0");
  const d = new Date(now);
  return (
    <div className="wbp" data-theme={theme} style={{ display: "contents" }}><footer className="statusbar">
      {venues.map(([v, s]) => {
        const degraded = accounts.filter((a) => a.venue === v).map(accountSyncDegradedMessage).find(Boolean);
        const name = <><VenueBadge venue={v} size="xs" /><span className="vn">{VENUE_LABELS[v]}</span></>;
        return degraded
        ? <span key={v} className="vs off" title={t("{0} 账户同步异常\n{1}", [VENUE_LABELS[v], degraded])}><i />{name} <span className="num">{t("异常")}</span></span>
        : s.off
        ? <span key={v} className="vs off" title={t("{0} 下单接口失败\n相关价差恢复前不下单", [VENUE_LABELS[v]])}><i />{name} <span className="num">{t("断开")}</span></span>
        : <span key={v} className={`vs ${s.ms != null && s.ms > 150 ? "slow" : ""}`} title={t("{0} 下单延迟 {1}ms", [VENUE_LABELS[v], s.ms ?? "--"])}><i />{name} <span className="num">{s.ms == null ? "--" : `${s.ms}ms`}</span></span>;
      })}
      <span className="sb-sep" />
      <span>{t("权益")} <b className="num" style={{ fontWeight: 500, color: "var(--text)" }}>{equity == null ? "--" : moneyText(equity, 2)}</b> USDT</span>
      <span>{t("今日净收益")} <b className={`num ${today == null ? "" : today >= 0 ? "up" : "down"}`} style={{ fontWeight: 500 }}>{has && today != null ? signedText(today) : "--"}</b></span>
      <span title={risk ? t("{0} 账户维持保证金率\n超过阈值时风控会禁止建仓或强制减仓", [VENUE_LABELS[risk.venue as Venue] ?? risk.venue]) : t("没有持仓或交易所未提供")}>{t("最高风险")} <b className="num warn" style={{ fontWeight: 500 }}>{risk?.text ?? "--"}</b></span>
      <span className="sb-right"><HostMetrics /><span className="sb-sep" /><span className="num ver" title={t("当前应用版本")} aria-label={t("应用版本 v{0}", [APP_VERSION])}>v{APP_VERSION}</span><span className="num">UTC {pad(d.getUTCHours())}:{pad(d.getUTCMinutes())}:{pad(d.getUTCSeconds())}</span></span>
    </footer></div>
  );
}

/** 原型的确认框（平掉全部仓位、从自选移除等）：居中弹窗，取消在左、确认在右；Esc 取消。 */
export interface ConfirmRequest { title: string; body: ReactNode; ok: string; danger?: boolean; info?: boolean; onOk?: () => void; onCancel?: () => void }
export function ConfirmDialog({ theme, request, onClose, zIndex }: { theme: "dark" | "light"; request: ConfirmRequest; onClose: () => void; zIndex?: number }) {
  const cancel = () => { onClose(); request.onCancel?.(); };
  const body = typeof request.body === "string" ? <p>{request.body}</p> : request.body;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); e.stopImmediatePropagation(); cancel(); } };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  });
  const dialog = (
    <div className="wbp" data-theme={theme} style={{ display: "contents" }}>
      <div className="scrim" style={{ zIndex: zIndex ?? 70, paddingTop: "22vh" }} onMouseDown={(e) => { if (e.target === e.currentTarget) cancel(); }}>
        <div className="modal sm" role="alertdialog" aria-modal="true" aria-labelledby="wb-confirm-title">
          <div className="mhead"><h3 id="wb-confirm-title">{request.title}</h3></div>
          <div className="mbody">{body}</div>
          <div className="mfoot">
            {request.info ? null : <button type="button" className="btn" autoFocus onClick={cancel}>{t("取消")}</button>}
            <button type="button" className={`btn ${request.danger ? "danger" : "primary"}`} autoFocus={request.info} onClick={() => { onClose(); request.onOk?.(); }}>{request.ok}</button>
          </div>
        </div>
      </div>
    </div>
  );
  return zIndex === undefined ? dialog : createPortal(dialog, document.body);
}

/** 卡片右键 / ⋯ 菜单，与原型一致：编辑（设置）规则、暂停 / 启用规则、复制品种代码、平掉全部仓位、从自选移除。 */
export interface CardMenuItem { label: string; danger?: boolean; disabled?: boolean; title?: string; run: () => void; separatorBefore?: boolean }
export function CardMenu({ x, y, items, onClose }: { x: number; y: number; items: CardMenuItem[]; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ x, y });
  useEffect(() => {
    const el = ref.current;
    if (el) { const r = el.getBoundingClientRect(); setPos({ x: Math.min(x, innerWidth - r.width - 8), y: Math.min(y, innerHeight - r.height - 8) }); }
    const close = (e: Event) => { if (!(e.target instanceof Node && ref.current?.contains(e.target))) onClose(); };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); e.stopImmediatePropagation(); onClose(); } };
    window.addEventListener("mousedown", close, true);
    window.addEventListener("resize", onClose);
    window.addEventListener("keydown", onKey, true);
    return () => { window.removeEventListener("mousedown", close, true); window.removeEventListener("resize", onClose); window.removeEventListener("keydown", onKey, true); };
  }, [x, y, onClose]);
  return (
    <div ref={ref} className="wb-ctx" role="menu" style={{ left: pos.x, top: pos.y }}>
      {items.map((it) => <div key={it.label} style={{ display: "contents" }}>
        {it.separatorBefore ? <hr /> : null}
        <button type="button" role="menuitem" className={it.danger ? "danger" : ""} disabled={it.disabled} title={it.title} onClick={() => { onClose(); it.run(); }}>{it.label}</button>
      </div>)}
    </div>
  );
}
