//! 顶栏「总余额」（方案 A2）：按钮显示已连接交易所的图标叠放与全部账户权益之和，点开列出已连接交易所（权益、账户名、管理）
//! 和支持但未连接的交易所（接入方式、连接），底部说明密钥保存方式。
//! 权益读共用的 equityStore；支持的交易所来自账户路由。只读，管理与连接交给设置页（onManage）。
import { TickNum } from "../ui/motion";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { listAccountRoutes } from "../api/control-api";
import type { AccountView, Venue } from "../api/contracts";
import { VENUE_LABELS } from "../VenueLogo";
import { useAccountEquity } from "./equityStore";
import { moneyText } from "./cardModel";
import { VenueBadge } from "./VenueBadge";
import { t } from "../i18n";

/** 设置页要打开的标签：某个账户，或添加某个交易所的账户。 */
export type SettingsTarget = { kind: "account"; id: string } | { kind: "add"; venue: Venue };

/** 链上永续用 API 钱包（代理私钥，只能交易、不能提币）；其余中心化交易所用 API 密钥。 */
const authOf = (v: Venue) => (v === "hyperliquid" ? t("API 钱包") : t("API 密钥"));
const usd = (n: number | null) => (n == null ? "--" : `$${moneyText(n, 2)}`);

/** 账户路由里出现过的交易所（支持接入的全部交易所），读一次；失败时为空。 */
function useSupportedVenues(): Venue[] {
  const [venues, setVenues] = useState<Venue[]>([]);
  useEffect(() => {
    const controller = new AbortController();
    listAccountRoutes(controller.signal)
      .then((routes) => setVenues(routes.reduce<Venue[]>((list, r) => (list.includes(r.venue) ? list : [...list, r.venue]), [])))
      .catch(() => undefined);
    return () => controller.abort();
  }, []);
  return venues;
}

export function BalanceMenu({ accounts, onManage }: { accounts: AccountView[]; onManage: (target: SettingsTarget) => void }) {
  const equity = useAccountEquity();
  const supported = useSupportedVenues();
  const [open, setOpen] = useState(false);
  const [why, setWhy] = useState(false);
  const btnRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);

  const byVenue = useMemo(() => {
    const out = new Map<Venue, AccountView[]>();
    for (const a of accounts) out.set(a.venue, [...(out.get(a.venue) ?? []), a]);
    return out;
  }, [accounts]);
  const connected = [...byVenue.keys()];
  const missing = supported.filter((v) => !byVenue.has(v));
  const venueEquity = (v: Venue) => {
    const values = (byVenue.get(v) ?? []).map((a) => equity[a.id]).filter((x): x is number => x != null);
    return values.length ? values.reduce((s, x) => s + x, 0) : null;
  };
  const known = connected.map(venueEquity).filter((x): x is number => x != null);
  const total = known.length ? known.reduce((s, x) => s + x, 0) : null;
  // 按钮上的图标：有已连接的交易所就显示它们；一个都没有时显示支持接入的交易所（灰色），提示可以去连接。
  const iconVenues = connected.length ? connected : supported;
  const shown = iconVenues.slice(0, 3);

  // 面板贴按钮右下方，水平方向夹在视口内；高度不超过视口底部。
  const place = () => {
    const el = panelRef.current, btn = btnRef.current;
    if (!el || !btn) return;
    const r = btn.getBoundingClientRect(), margin = 8;
    const w = Math.min(400, innerWidth - margin * 2);
    el.style.width = `${w}px`;
    el.style.left = `${Math.min(Math.max(r.right - w, margin), innerWidth - w - margin)}px`;
    el.style.top = `${r.bottom + 6}px`;
    el.style.maxHeight = `${innerHeight - r.bottom - 6 - margin}px`;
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

  const go = (target: SettingsTarget) => { setOpen(false); onManage(target); };
  const row = (v: Venue, on: boolean) => {
    const list = byVenue.get(v) ?? [];
    return (
      <div key={v} className="a2-bal-row">
        <VenueBadge venue={v} size="md" />
        <span className="a2-bal-name"><b>{VENUE_LABELS[v]}</b>{on ? <small>{list.map((a) => a.alias).join(" · ")}</small> : null}</span>
        {on ? <>
          <span className="a2-bal-amt"><b className="num">{usd(venueEquity(v))}</b></span>
          <button type="button" className="btn sm" onClick={() => go({ kind: "account", id: list[0].id })}>{t("管理")}</button>
        </> : <>
          <span className="a2-bal-auth">{authOf(v)}</span>
          <button type="button" className="btn sm" onClick={() => go({ kind: "add", venue: v })}>{t("连接")}</button>
        </>}
      </div>
    );
  };

  return <>
    <button ref={btnRef} type="button" className="a2-balbtn" aria-haspopup="dialog" aria-expanded={open}
      aria-label={t("总余额 {0}，已连接 {1} 个交易所，查看账户", [usd(total), connected.length])} onClick={() => setOpen((o) => !o)}>
      <span className={`a2-vstack ${connected.length ? "" : "off"}`} aria-hidden="true">
        {shown.map((v) => <VenueBadge key={v} venue={v} />)}
        {iconVenues.length > shown.length ? <i className="num">+{iconVenues.length - shown.length}</i> : null}
      </span>
      <svg className="a2-wal" viewBox="0 0 20 20" aria-hidden="true"><rect x="2.5" y="5" width="15" height="11" rx="2.5" fill="none" stroke="currentColor" strokeWidth="1.5" /><path d="M5 5 13 2.8c.8-.2 1.5.4 1.5 1.2V5" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" /><circle cx="13.8" cy="10.5" r="1.2" fill="currentColor" /></svg>
      <span className="a2-balv"><small>{t("总余额")}</small><b className="num"><TickNum value={usd(total)} /></b></span>
      <svg className="a2-chev" viewBox="0 0 12 12" aria-hidden="true"><path d="M3 4.5 6 7.5 9 4.5" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" /></svg>
    </button>
    {open ? createPortal(
      <div className="wbp" data-theme="dark" style={{ display: "contents" }}>
        <div ref={panelRef} className="a2-bal" role="dialog" aria-label={t("交易所账户")}>
          <div className="a2-bal-scroll">
            <div className="a2-bal-total"><small>{t("总余额")}</small><b className="num">{usd(total)}</b></div>
            <div className="a2-bal-h"><span>{t("已连接")} <span className="num">{connected.length}</span></span><span>{t("权益")}</span></div>
            {connected.length ? connected.map((v) => row(v, true)) : <div className="a2-bal-h"><span>{t("还没有连接交易所")}</span></div>}
            {missing.length ? <><div className="a2-bal-h"><span>{t("未连接")}</span></div>{missing.map((v) => row(v, false))}</> : null}
          </div>
          <div className="a2-bal-safe">
            <svg viewBox="0 0 20 20" aria-hidden="true"><path d="M10 2 3.5 4.6v4.7c0 4 2.8 7.4 6.5 8.7 3.7-1.3 6.5-4.7 6.5-8.7V4.6L10 2Z" fill="currentColor" opacity=".22" /><path d="m7 10 2.1 2.1L13.2 8" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" /></svg>
            <span><b>{t("密钥加密保存在你自己的服务器上")}</b>
              {why
                ? <small className="a2-bal-why">{t("凭据仅发送到本机控制服务，并以 AES-256-GCM 加密保存。系统不会调用提现或资金划转接口；若开启相关权限，账户仍可交易，但页面会持续提示。建议按需关闭并设置 IP 白名单。")}</small>
                : <button type="button" className="a2-link" onClick={() => setWhy(true)}>{t("为什么安全")}</button>}
            </span>
          </div>
        </div>
      </div>, document.body) : null}
  </>;
}
