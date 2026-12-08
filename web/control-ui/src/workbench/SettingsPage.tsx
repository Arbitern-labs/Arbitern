//! 设置页（方案 A2）：只管交易所。左侧竖排标签（全部交易所、已添加账户、未添加交易所，另有系统设置），右侧是内容：
//! 总览是指标卡（总权益、账户、连接、持仓）与交易所卡片（已添加 / 未添加），底部是危险操作；
//! 单个交易所是头部（图标、名称、连接状态、权益）加两栏：左边是我们自己的可改设置（账户名称、按钱包分组的产品是否允许交易、
//! 币名映射、移除账户；未添加的交易所为添加表单），修改后底部撤销 / 保存；右边是从交易所读到的账户状态卡片，只读。
//! 账户列表每 5 秒刷新，权益合计与按钱包拆分来自共用的 equityStore（每 15 秒一轮）。
//! 系统分组（全局风控、两步验证、浏览器通知、访问令牌等）由 SystemSettings 渲染，没有右侧状态。
//! 不负责单个价差的交易参数（在策略窗口里）。
import { useEffect, useMemo, useState, type ReactNode } from "react";
import {
  createAccount, createCoinNameMapping, deleteAccount, deleteCoinNameMapping, getAccountState, getEgressIp, cachedEgressIp,
  listAccountRoutes, listAccounts, listCoinNameMappings, listRegisteredMarkets, refreshAccount, replaceAccountCredential, arbiternMarketId, updateAccount,
} from "../api/control-api";
import type {
  AccountMarketType, AccountRouteView, AccountStateView, AccountView, CoinNameMapping, ControlBootstrap, ExecutionApiLatencyResponse,
  HedgingRecord, RegisteredMarketView, Venue,
} from "../api/contracts";
import { ACCOUNT_PROFILE_LABELS, accountConnectionIndicator, accountRuntimeLabel, accountSyncDegradedMessage, usesAccountProductDiscovery } from "../App";
import { TradingReset } from "../TradingReset";
import { VENUE_LABELS } from "../VenueLogo";
import { isAbort, marketLabel, message } from "../hedgingModel";
import { moneyText, qtyText, type CardView } from "./cardModel";
import { copyText } from "./clipboard";
import { accountWalletEquity, useAccountEquity } from "./equityStore";
import { SGrp, SItem, Tgl } from "./settingsKit";
import type { SettingsTarget } from "./BalanceMenu";
import { SYSTEM_PAGES, SystemSettings, type SystemPage } from "./SystemSettings";
import { VenueBadge } from "./VenueBadge";
import { t } from "../i18n";
import { usePageVisible } from "../usePageVisible";

type Tab = { kind: "overview" } | { kind: "account"; id: string } | { kind: "add"; venue: Venue } | { kind: "system"; page: SystemPage };
const tabKey = (t: Tab) => (t.kind === "account" ? `a:${t.id}` : t.kind === "add" ? `v:${t.venue}` : t.kind === "system" ? `s:${t.page}` : t.kind);
/** 设置分区在地址里的写法（/settings/ 之后的部分，见 route.ts）；总览为 null。 */
const tabPath = (t: Tab): string | null => (t.kind === "account" ? `account/${t.id}` : t.kind === "add" ? `add/${t.venue}` : t.kind === "system" ? t.page : null);
function tabFromPath(path: string | null | undefined): Tab {
  if (!path) return { kind: "overview" };
  const [head, rest] = [path.split("/")[0], path.split("/").slice(1).join("/")];
  if (head === "account" && rest) return { kind: "account", id: rest };
  if (head === "add" && rest) return { kind: "add", venue: rest as Venue };
  const page = SYSTEM_PAGES.find(([p]) => p === head)?.[0];
  return page ? { kind: "system", page } : { kind: "overview" };
}

/** 右栏的状态卡：标题条 + 内容。 */
const SSec = ({ title, side, children }: { title: string; side?: ReactNode; children: ReactNode }) => (
  <section className="a2s-box"><h4><span>{title}</span>{side}</h4>{children}</section>
);
const Kv = ({ k, v, cls = "" }: { k: string; v: ReactNode; cls?: string }) => <div className="a2s-kv"><span>{k}</span><b className={cls}>{v}</b></div>;
/** 连接状态小标：绿点 + 延迟或「已同步」；红点 + 原因；未添加为灰点。 */
const Status = ({ cls, text }: { cls: "ok" | "err" | "off"; text: string }) => <span className={`a2s-st ${cls === "ok" ? "" : cls}`}><i />{text}</span>;
const GRID_ICON = <span className="a2-sico" aria-hidden="true"><svg viewBox="0 0 16 16"><rect x="2" y="2" width="5" height="5" rx="1.5" /><rect x="9" y="2" width="5" height="5" rx="1.5" /><rect x="2" y="9" width="5" height="5" rx="1.5" /><rect x="9" y="9" width="5" height="5" rx="1.5" /></svg></span>;
const timeText = (iso?: string) => (iso ? `${new Date(iso).toLocaleTimeString("zh-CN", { hour12: false, timeZone: "UTC" })} UTC` : "—");

function useAccounts() {
  const [accounts, setAccounts] = useState<AccountView[] | null>(null);
  const [routes, setRoutes] = useState<AccountRouteView[]>([]);
  const equity = useAccountEquity();
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => listAccounts(controller.signal).then((a) => { setAccounts(a); setError(null); })
      .catch((r: unknown) => { if (!isAbort(r)) setError(message(r, t("账户读取失败"))); });
    void load();
    void listAccountRoutes(controller.signal).then(setRoutes).catch(() => undefined);
    const timer = window.setInterval(() => void load(), 5000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [reload, visible]);
  return { accounts, routes, equity, error, setAccounts, reload: () => setReload((n) => n + 1) };
}

type Leg = { name: string; marker: "A" | "B"; side: string; qty: number | null; base: string };
/** 账户在策略里的持仓腿：按策略两腿的执行账户与已确认持仓统计。 */
function legsOf(account: AccountView, records: HedgingRecord[], views: Map<string, CardView>): Leg[] {
  const prefix = account.venue === "gate_cross_ex" ? "gate-crossex-" : `${account.venue}-`;
  const out: Leg[] = [];
  for (const r of records) {
    const v = views.get(r.hedging.id);
    if (!v) continue;
    ([[r.hedging.long, v.legs[0], t("多")], [r.hedging.short, v.legs[1], t("空")]] as const).forEach(([leg, lv, side]) => {
      if (leg.account === account.exchange_account_id && leg.market.startsWith(prefix) && lv.quantity) out.push({ name: v.name, marker: lv.marker, side, qty: lv.quantity, base: lv.base });
    });
  }
  return out;
}

export function SettingsPage({ theme, snapshot, latency, records, views, target, path, onPath }: {
  theme: "dark" | "light";
  snapshot: ControlBootstrap;
  latency: ExecutionApiLatencyResponse | null;
  records: HedgingRecord[];
  views: Map<string, CardView>;
  /** 从顶栏总余额进入时要打开的标签；n 每次点击递增。 */
  target?: { target: SettingsTarget; n: number } | null;
  /** 地址里的分区（/settings/ 之后）；切换分区时经 onPath 写回地址。 */
  path?: string | null;
  onPath?: (path: string | null) => void;
}) {
  const { accounts, routes, equity, error, setAccounts, reload } = useAccounts();
  const [tab, setTabState] = useState<Tab>(() => tabFromPath(path));
  const [dirty, setDirty] = useState(false);
  const [catalog, setCatalog] = useState<RegisteredMarketView[]>([]);
  useEffect(() => {
    const controller = new AbortController();
    void listRegisteredMarkets(controller.signal).then(setCatalog).catch(() => undefined);
    return () => controller.abort();
  }, []);
  const venues = useMemo(() => routes.reduce<Venue[]>((list, r) => (list.includes(r.venue) ? list : [...list, r.venue]), []), [routes]);
  const added = new Set((accounts ?? []).map((a) => a.venue));
  const missing = venues.filter((v) => !added.has(v));
  const account = tab.kind === "account" ? accounts?.find((a) => a.id === tab.id) ?? null : null;
  const lat = (venue: Venue) => latency?.items.find((i) => i.venue === venue)?.rtt_ms ?? null;
  const ok = (a: AccountView) => accountConnectionIndicator(a) === "running";
  const down = (accounts ?? []).filter((a) => !ok(a));
  const label = (a: AccountView) => ((accounts ?? []).filter((x) => x.venue === a.venue).length > 1 ? `${VENUE_LABELS[a.venue]} · ${a.alias}` : VENUE_LABELS[a.venue]);
  const count = (venue: Venue, market: string) => catalog.filter((m) => m.venue === venue && m.market_type === market).length;
  const setTab = (next: Tab) => {
    if (tabKey(next) === tabKey(tab)) return;
    if (dirty && !window.confirm(t("有未保存的修改，切换会放弃这些修改。"))) return;
    setDirty(false);
    setTabState(next);
  };
  // 顶栏总余额的「管理 / 连接」：每次点击（n 变化）切到对应标签，有未保存修改时照常确认。
  useEffect(() => {
    if (target) setTab(target.target);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [target?.n]);
  // 地址 ↔ 分区：切换分区写回地址；前进后退改了地址时切到对应分区（有未保存修改照常确认）。
  useEffect(() => { onPath?.(tabPath(tab)); }, [tabKey(tab)]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if ((path ?? null) !== tabPath(tab)) setTab(tabFromPath(path));
  }, [path]); // eslint-disable-line react-hooks/exhaustive-deps
  const legCount = (a: AccountView) => legsOf(a, records, views).length;
  const totalEquity = Object.values(equity).filter((v): v is number => v != null).reduce((s, v) => s + v, 0);
  const totalLegs = (accounts ?? []).reduce((n, a) => n + legCount(a), 0);
  const tabBtn = (t: Tab, text: string, badge?: { text: string; cls?: string }, icon?: ReactNode) => (
    <button key={tabKey(t)} type="button" role="tab" aria-selected={tabKey(t) === tabKey(tab)} className={`stab ${tabKey(t) === tabKey(tab) ? "on" : ""}`} onClick={() => setTab(t)}>
      {icon}<span className="t">{text}</span>{badge ? <span className={`n ${badge.cls ?? ""}`}>{badge.text}</span> : null}</button>
  );
  const status = (a: AccountView): { cls: "ok" | "err"; text: string } => {
    if (ok(a)) { const ms = lat(a.venue); return { cls: "ok", text: ms == null ? t("已同步") : `${ms}ms` }; }
    return { cls: "err", text: a.verification_status === "unverified" ? t("未验证") : accountSyncDegradedMessage(a) ? t("同步异常") : t("连接中断") };
  };
  const withPosition = records.filter((r) => views.get(r.hedging.id)?.hasPosition).length;
  const venueSide = tab.kind === "account" && account
    ? <AccountSide account={account} latency={lat(account.venue)} equity={equity[account.id] ?? null} legs={legsOf(account, records, views)} />
    : tab.kind === "add" ? <aside className="a2s-side" aria-label={t("账户状态")}>
      <SSec title={t("连接")}><Kv k={t("私有账户流")} v={t("未连接")} /><Kv k={t("延迟")} v={t("未添加")} /></SSec>
      <SSec title={t("添加并验证后读取")}><ul className="a2s-list">{[t("权益"), t("持仓、余额与挂单"), t("可交易的产品"), t("账户类型与提现权限")].map((x) => <li key={x}>{x}</li>)}</ul></SSec>
    </aside> : null;

  return (
    <main className="wbp spage a2sp" data-theme={theme} data-tab={tabKey(tab)}>
      <nav className="snav" role="tablist" aria-label={t("交易所")}>
        {tabBtn({ kind: "overview" }, t("全部交易所"), { text: String(accounts?.length ?? 0) }, GRID_ICON)}
        <h5>{t("已添加")}</h5>
        {(accounts ?? []).map((a) => {
          const st = status(a);
          return tabBtn({ kind: "account", id: a.id }, label(a), st, <VenueBadge venue={a.venue} size="sm" />);
        })}
        {missing.length ? <h5>{t("未添加")}</h5> : null}
        {missing.map((v) => tabBtn({ kind: "add", venue: v }, VENUE_LABELS[v], { text: t("添加"), cls: "add" }, <VenueBadge venue={v} size="sm" />))}
        <h5>{t("系统")}</h5>
        {SYSTEM_PAGES.map(([page, text]) => tabBtn({ kind: "system", page }, text))}
      </nav>

      <div className="sbody a2s-body"><div className={`scontent ${tab.kind === "system" ? "" : "a2s-wrap"} ${tab.kind === "account" || tab.kind === "add" ? "venue" : ""}`}>
        {tab.kind === "overview" ? <>
          <header className="shead a2s-head"><div><h2>{t("交易所")}</h2><p>{t("管理交易所账户与账户级设置。每个价差的入场、出场、规模和杠杆在价差详情的规则里设置，不在这里。")}</p></div>
            {missing.length ? <button type="button" className="btn primary" onClick={() => setTab({ kind: "add", venue: missing[0] })}>{t("+ 添加账户")}</button> : null}</header>
          {error ? <div className="pnote warn" style={{ marginBottom: 16 }}>{error}</div> : null}
          <section className="a2s-stats">
            <div className="a2s-stat"><small>{t("总权益")}</small><b className="num">{moneyText(totalEquity, 2)}</b><span>{t("{0} 个账户 · USDT 计", [accounts?.length ?? 0])}</span></div>
            <div className="a2s-stat"><small>{t("连接")}</small><b className="num">{(accounts?.length ?? 0) - down.length}<span> / {t("{0} 正常", [accounts?.length ?? 0])}</span></b>
              {down.length ? <span className="a2s-warn">{down.map((a) => `${label(a)} ${status(a).text}`).join("、")}</span> : <span>{t("全部已同步")}</span>}</div>
            <div className="a2s-stat"><small>{t("持仓腿")}</small><b className="num">{totalLegs}</b><span>{t("{0} 组价差有持仓", [withPosition])}</span></div>
            <div className="a2s-stat"><small>{t("未添加")}</small><b className="num">{missing.length}</b><span>{missing.length ? t("只能看行情，不能下单") : t("全部交易所已添加")}</span></div>
          </section>
          <h3 className="a2s-sec">{t("已添加")} <span className="num">{accounts?.length ?? 0}</span><small>{t("{0} 条持仓腿 · {1} 组价差有持仓", [totalLegs, withPosition])}</small></h3>
          <div className="a2s-grid">
            {(accounts ?? []).map((a) => {
              const st = status(a), legs = legCount(a);
              return (
                <button key={a.id} type="button" className={`a2s-card ${st.cls === "err" ? "down" : ""}`} onClick={() => setTab({ kind: "account", id: a.id })}>
                  <span className="a2s-ctop"><VenueBadge venue={a.venue} size="lg" /><span className="a2s-cname"><b>{label(a)}</b><small>{a.alias} · {ACCOUNT_PROFILE_LABELS[a.wallet_profile]}</small></span><Status {...st} /></span>
                  <span className="a2s-ceq"><small>{t("权益")}</small><b className="num">{equity[a.id] == null ? "—" : moneyText(equity[a.id], 2)}</b></span>
                  <span className="a2s-cfoot"><span className="a2s-tags">{a.enabled_markets.length ? a.enabled_markets.map((m) => <span key={m}>{marketLabel(a.venue, m)}</span>) : <span>{t("只看行情")}</span>}</span>
                    <span className={legs ? "" : "mute"}>{legs ? t("{0} 条持仓腿", [legs]) : t("无持仓")}</span></span>
                </button>
              );
            })}
          </div>
          {missing.length ? <>
            <h3 className="a2s-sec">{t("未添加")} <span className="num">{missing.length}</span></h3>
            <div className="a2s-grid">{missing.map((v) => (
              <button key={v} type="button" className="a2s-card add" onClick={() => setTab({ kind: "add", venue: v })}>
                <span className="a2s-ctop"><VenueBadge venue={v} size="lg" /><span className="a2s-cname"><b>{VENUE_LABELS[v]}</b>
                  <small>{routes.filter((r) => r.venue === v).map((r) => marketLabel(v, r.market_type)).join(" / ")}</small></span></span>
                <span className="a2s-addtxt">{t("未添加账户，只能看行情，不能下单")}</span>
                <span className="btn sm a2s-cta">{t("添加")} {VENUE_LABELS[v]}</span>
              </button>))}</div>
          </> : null}
          <div className="a2s-form"><SGrp title={t("危险操作")} danger><TradingReset layout="item" /></SGrp></div>
        </> : tab.kind === "account" ? (account
          ? <AccountPanel key={account.id} account={account} profile={routes.find((r) => r.venue === account.venue)?.credential_profile} title={label(account)} count={count} legs={legCount(account)} onDirty={setDirty}
            status={status(account)} equity={equity[account.id] ?? null} side={venueSide}
            onChanged={(next) => {
              setAccounts((list) => list?.map((a) => (a.id === account.id ? next : a)) ?? null);
              if (next.id !== account.id) {
                setTabState((active) => active.kind === "account" && active.id === account.id ? { kind: "account", id: next.id } : active);
              }
            }}
            onDeleted={() => { setDirty(false); setAccounts((list) => list?.filter((a) => a.id !== account.id) ?? null); setTabState({ kind: "overview" }); }} />
          : <div className="pnote">{t("账户已不存在")}</div>)
        : tab.kind === "add" ? <AddAccount key={tab.venue} venue={tab.venue} routes={routes.filter((r) => r.venue === tab.venue)} count={count} onDirty={setDirty} side={venueSide}
            onCreated={(a) => { setDirty(false); setAccounts((list) => [...(list ?? []), a]); setTabState({ kind: "account", id: a.id }); reload(); }} />
        : <SystemSettings key={tab.page} page={tab.page} theme={theme} snapshot={snapshot} />}
      </div></div>
    </main>
  );
}

/* ---------- 已添加的交易所：账户、产品、币名映射、移除账户；修改后底部撤销 / 保存 ---------- */
function AccountPanel({ account, profile, title, count, legs, status, equity, side, onDirty, onChanged, onDeleted }: {
  account: AccountView; profile: CredentialProfile; title: string; count: (venue: Venue, market: string) => number; legs: number;
  status: { cls: "ok" | "err"; text: string }; equity: number | null; side: ReactNode;
  onDirty: (v: boolean) => void; onChanged: (a: AccountView) => void; onDeleted: () => void;
}) {
  const [rekey, setRekey] = useState(false);
  const [keyForm, setKeyForm] = useState(EMPTY_FORM);
  const [alias, setAlias] = useState(account.alias);
  const [markets, setMarkets] = useState(account.enabled_markets);
  const [disabled, setDisabled] = useState(account.disabled);
  const [busy, setBusy] = useState(false);
  const [state, setState] = useState<{ text: string; bad: boolean } | null>(null);
  const keyDirty = Object.values(keyForm).some((v) => v.trim());
  const dirty = alias !== account.alias || disabled !== account.disabled
    || markets.length !== account.enabled_markets.length || markets.some((m) => !account.enabled_markets.includes(m));
  useEffect(() => { onDirty(dirty || keyDirty); }, [dirty, keyDirty]);
  const revert = () => { setAlias(account.alias); setMarkets(account.enabled_markets); setDisabled(account.disabled); setState(null); };
  const save = async () => {
    if (!alias.trim()) { setState({ text: t("账户名称不能为空"), bad: true }); return; }
    setBusy(true); setState(null);
    try { onChanged(await updateAccount(account, { alias: alias.trim(), enabled_markets: markets, disabled })); setState({ text: t("已保存"), bad: false }); }
    catch (r: unknown) { setState({ text: message(r, t("保存失败")), bad: true }); }
    finally { setBusy(false); }
  };
  const products = account.available_markets.length ? account.available_markets : account.enabled_markets;
  // 产品按钱包分组（钱包名与权益来自 equityStore 同一轮读数）；不属于任何钱包或权益还没读到时归入「产品」。
  const marketId = (m: AccountMarketType) => { try { return arbiternMarketId(account.venue, m); } catch { return ""; } };
  const walletGroups = accountWalletEquity(account.id).map((w) => ({ name: t(w.name), equity: w.equity as number | null | undefined, markets: products.filter((m) => w.markets.includes(marketId(m))) }));
  const grouped = new Set(walletGroups.flatMap((g) => g.markets));
  const rest = products.filter((m) => !grouped.has(m));
  const productGroups = [...walletGroups, ...(rest.length || !walletGroups.length ? [{ name: t("产品"), equity: undefined, markets: rest }] : [])];
  return <>
    <header className="shead a2s-hero"><VenueBadge venue={account.venue} size="xl" /><div className="a2s-htxt"><h2>{title}</h2><p>{account.alias} · {ACCOUNT_PROFILE_LABELS[account.wallet_profile]}</p></div><Status {...status} />
      <div className="a2s-heq"><small>{t("权益")}</small><b className="num">{equity == null ? "—" : moneyText(equity, 2)}</b><span>USDT</span></div></header>
    <div className="a2s-cols"><div className="a2s-form">
    {account.verification_status !== "verified" || account.discovery_error || accountSyncDegradedMessage(account) ? <div className="pnote warn" style={{ marginBottom: 14 }}>{accountRuntimeLabel(account)}</div> : null}
    <SGrp title={t("账户")}>
      <SItem label={t("账户名称")} desc={t("在价差的两腿上显示")}><div className="inp"><input value={alias} maxLength={64} autoComplete="off" spellCheck={false} onChange={(e) => setAlias(e.target.value)} /><span className="u" /></div></SItem>
      <SItem label={t("API 密钥")} desc={t("只在添加时输入一次，由服务端加密保存，页面不再显示")}><span className="pill ok" style={{ margin: 0 }}>{t("已保存")}</span><span className="ro-v">{account.key_hint}</span>
        <button type="button" className="btn sm" onClick={() => { setRekey((v) => !v); setKeyForm(EMPTY_FORM); }}>{rekey ? t("取消") : t("更换")}</button></SItem>
      {rekey ? <>
        <CredentialFields profile={profile} form={keyForm} setForm={setKeyForm} />
        <SItem label={t("验证并更换")} desc={t("先用新密钥验证仍是同一个交易所账户，通过后才替换；失败时原密钥保持不变")}>
          <button type="button" className="btn primary sm" disabled={busy || credentialIncomplete(profile, keyForm)} onClick={() => {
            setBusy(true); setState(null);
            void replaceAccountCredential(account, credentialRequest(profile, account.venue, keyForm))
              .then((a) => { onChanged(a); setRekey(false); setKeyForm(EMPTY_FORM); setState({ text: t("API 密钥已更换"), bad: false }); })
              .catch((r: unknown) => setState({ text: message(r, t("更换失败，原密钥保持不变")), bad: true })).finally(() => setBusy(false));
          }}>{t("验证并更换")}</button></SItem>
      </> : null}
      <SItem label={t("同步")} desc={t("停用后停止这个账户的全部市场同步，不能下单")}><Tgl on={!disabled} onLabel={t("启用")} offLabel={t("已停用")} onChange={(v) => setDisabled(!v)} /></SItem>
      <SItem label={t("重新验证")} desc={t("重新读取账户类型、权限与可交易的产品")}>
        <button type="button" className="btn sm" disabled={busy} onClick={() => {
          setBusy(true);
          void refreshAccount(account).then((a) => { onChanged(a); setState({ text: t("已重新验证"), bad: false }); })
            .catch((r: unknown) => setState({ text: message(r, t("验证失败")), bad: true })).finally(() => setBusy(false));
        }}>{t("重新验证")}</button></SItem>
    </SGrp>
    {productGroups.map((g, i) => (
      <SGrp key={g.name} title={g.name} side={g.equity !== undefined ? <small className="num">{g.equity == null ? "—" : `${moneyText(g.equity, 2)} USDT`}</small> : i === 0 ? <small>{t("只看行情的产品不会出现在添加价差的可交易腿里")}</small> : undefined}>
        {g.markets.map((m) => (
          <SItem key={m} label={marketLabel(account.venue, m)} desc={t("{0} 个品种", [count(account.venue, m) || "—"])}>
            <Tgl on={markets.includes(m)} onLabel={t("允许交易")} offLabel={t("只看行情")} onChange={(v) => setMarkets((cur) => (v ? [...cur, m] : cur.filter((x) => x !== m)))} />
          </SItem>))}
      </SGrp>))}
    <CoinMappings venue={account.venue} />
    <SGrp title={t("危险操作")} danger>
      <SItem label={t("移除账户")} desc={legs ? t("这个账户上还有 {0} 条持仓腿，先平仓后才能移除", [legs]) : t("移除后这个交易所只能看行情；历史订单与成交保留")}>
        <button type="button" className="btn danger sm" disabled={legs > 0 || busy}
          onClick={() => {
            if (!window.confirm(t("移除 {0} 账户？", [title]))) return;
            setBusy(true);
            void deleteAccount(account).then(onDeleted).catch((r: unknown) => setState({ text: message(r, t("移除失败")), bad: true })).finally(() => setBusy(false));
          }}>{t("移除账户")}</button>
      </SItem>
    </SGrp>
    <div className="sfoot">
      <span className={`rstate ${state?.bad ? "bad" : dirty ? "dirty" : ""}`}>{state?.text ?? (dirty ? t("有未保存的修改") : t("没有未保存的修改"))}</span>
      <button type="button" className="btn ghost sm" disabled={!dirty || busy} onClick={revert}>{t("撤销")}</button>
      <button type="button" className="btn primary sm" disabled={!dirty || busy} onClick={() => void save()}>{busy ? t("正在保存…") : t("保存")}</button>
    </div>
    </div>{side}</div>
  </>;
}

/* ---------- 这个交易所的币名映射：原生品种 → 统一币名 ---------- */
function CoinMappings({ venue }: { venue: Venue }) {
  const [items, setItems] = useState<CoinNameMapping[]>([]);
  const [adding, setAdding] = useState(false);
  const [kind, setKind] = useState<CoinNameMapping["kind"]>("contract");
  const [original, setOriginal] = useState("");
  const [unified, setUnified] = useState("");
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    void listCoinNameMappings(controller.signal).then(setItems).catch((r: unknown) => { if (!isAbort(r)) setError(message(r, t("币名映射读取失败"))); });
    return () => controller.abort();
  }, []);
  const rows = items.filter((m) => m.venue === venue);
  const add = async () => {
    setError(null);
    try {
      const saved = await createCoinNameMapping({ venue, kind, original_name: original.trim(), unified_name: unified.trim().toUpperCase() });
      setItems((cur) => [...cur, saved]); setAdding(false); setOriginal(""); setUnified("");
    } catch (r: unknown) { setError(message(r, t("币名映射保存失败"))); }
  };
  return (
    <SGrp title={t("币名映射")} side={<button type="button" className="btn ghost sm" onClick={() => setAdding((v) => !v)}>{adding ? t("取消") : t("+ 添加映射")}</button>}>
      {rows.length || adding ? <table className="g"><thead><tr><th>{t("产品")}</th><th>{t("原生品种")}</th><th>{t("映射为")}</th><th>{t("来源")}</th><th /></tr></thead><tbody>
        {rows.map((m) => (
          <tr key={m.id}><td>{m.kind === "spot" ? t("现货") : t("合约")}</td><td className="num">{m.original_name}</td><td>{m.unified_name}</td><td>{t("手动")}</td>
            <td className="r"><button type="button" className="btn ghost sm"
              onClick={() => void deleteCoinNameMapping(m.id).then(() => setItems((cur) => cur.filter((x) => x.id !== m.id))).catch((r: unknown) => setError(message(r, t("删除失败"))))}>{t("删除")}</button></td></tr>))}
        {adding ? <tr><td><div className="seg">{(["spot", "contract"] as const).map((k) => <button key={k} type="button" className={kind === k ? "on" : ""} onClick={() => setKind(k)}>{k === "spot" ? t("现货") : t("合约")}</button>)}</div></td>
          <td><div className="inp"><input value={original} placeholder={t("原生品种，如 1000PEPEUSDT")} onChange={(e) => setOriginal(e.target.value)} /></div></td>
          <td><div className="inp"><input value={unified} placeholder={t("统一币名，如 PEPE")} onChange={(e) => setUnified(e.target.value)} /></div></td>
          <td>{t("手动")}</td><td className="r"><button type="button" className="btn primary sm" disabled={!original.trim() || !unified.trim()} onClick={() => void add()}>{t("保存")}</button></td></tr> : null}
      </tbody></table> : <SItem label={t("没有映射")} desc={t("这个交易所的品种名与币名一致")} />}
      {error ? <div className="pnote warn" style={{ padding: "8px 16px" }}>{error}</div> : null}
    </SGrp>
  );
}

/* ---------- 凭据输入：添加账户与更换 API 密钥共用，按交易所的凭据类型显示对应字段 ---------- */
const EMPTY_FORM = { alias: "", key: "", secret: "", passphrase: "", fkey: "", fsecret: "" };
type CredentialForm = typeof EMPTY_FORM;
type CredentialProfile = AccountRouteView["credential_profile"] | undefined;
function credentialLabels(profile: CredentialProfile) {
  return {
    key: profile === "hyperliquid" ? t("子账户地址") : profile === "kraken" ? "Spot API Key" : "API Key",
    secret: profile === "hyperliquid" ? t("API Wallet 私钥") : profile === "aster" ? t("API 钱包私钥") : profile === "kraken" ? "Spot API Secret" : "API Secret",
  };
}
const credentialIncomplete = (profile: CredentialProfile, form: CredentialForm) => !form.secret.trim()
  || (profile !== "aster" && profile !== "hyperliquid" && !form.key.trim())
  || (profile === "api_key_secret_passphrase" && !form.passphrase.trim()) || (profile === "kraken" && (!form.fkey.trim() || !form.fsecret.trim()));
const credentialRequest = (profile: CredentialProfile, venue: Venue, form: CredentialForm) => ({
  venue, api_key: profile === "aster" ? "" : form.key.trim(), api_secret: form.secret.trim(),
  passphrase: profile === "api_key_secret_passphrase" ? form.passphrase : undefined,
  futures_api_key: profile === "kraken" ? form.fkey.trim() : undefined,
  futures_api_secret: profile === "kraken" ? form.fsecret.trim() : undefined,
});
/** 本服务公网出口 IP：后端启动时探测一次，页面取到后缓存；未取到前每 10 秒重取，供用户填入交易所 API Key 的 IP 白名单。 */
function EgressIpItem() {
  const [ip, setIp] = useState<string | null>(cachedEgressIp);
  const [copied, setCopied] = useState<boolean | null>(null);
  useEffect(() => {
    if (ip) return;
    const controller = new AbortController();
    const load = () => getEgressIp(controller.signal).then(setIp).catch(() => undefined);
    void load();
    const timer = window.setInterval(() => void load(), 10000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [ip]);
  return <SItem label={t("IP 白名单")} desc={t("在交易所创建 API Key 时把这个 IP 加入白名单，否则验证或下单会被交易所拒绝")}>
    {ip ? <><span className="ro-v">{ip}</span>
      <button type="button" className="btn sm" onClick={() => void copyText(ip).then((ok) => { setCopied(ok); window.setTimeout(() => setCopied(null), 1500); })}>
        {copied === null ? t("复制") : copied ? t("已复制") : t("复制失败")}</button></> : <span className="ro-v">{t("正在获取本服务出口 IP…")}</span>}
  </SItem>;
}

function CredentialFields({ profile, form, setForm }: { profile: CredentialProfile; form: CredentialForm; setForm: (f: (cur: CredentialForm) => CredentialForm) => void }) {
  const labels = credentialLabels(profile);
  const input = (k: keyof CredentialForm, ph: string, secret = false) => (
    <div className="inp"><input type={secret ? "password" : "text"} value={form[k]} placeholder={ph} autoComplete={secret ? "new-password" : "off"} spellCheck={false}
      onChange={(e) => { const v = e.target.value; setForm((f) => ({ ...f, [k]: v })); }} /><span className="u" /></div>
  );
  return <>
    <EgressIpItem />
    {profile !== "aster" ? <SItem label={labels.key} desc={profile === "hyperliquid" ? t("主账户请留空；只有同步子账户时才填写 0x 地址") : undefined}>{input("key", profile === "hyperliquid" ? t("留空即主账户") : t("粘贴 {0}", [labels.key]))}</SItem> : null}
    <SItem label={labels.secret} desc={t("只在添加时输入一次，由服务端加密保存，之后页面不再显示")}>{input("secret", t("粘贴 {0}", [labels.secret]), true)}</SItem>
    {profile === "api_key_secret_passphrase" ? <SItem label="Passphrase">{input("passphrase", t("粘贴 Passphrase"), true)}</SItem> : null}
    {profile === "kraken" ? <><SItem label="Futures API Key">{input("fkey", t("粘贴 Futures API Key"))}</SItem><SItem label="Futures API Secret">{input("fsecret", t("粘贴 Futures API Secret"), true)}</SItem></> : null}
  </>;
}

/* ---------- 未添加的交易所：添加账户表单，“验证并保存” ---------- */
function AddAccount({ venue, routes, count, side, onDirty, onCreated }: {
  venue: Venue; routes: AccountRouteView[]; count: (venue: Venue, market: string) => number; side: ReactNode;
  onDirty: (v: boolean) => void; onCreated: (a: AccountView) => void;
}) {
  const profile = routes[0]?.credential_profile;
  const [form, setForm] = useState(EMPTY_FORM);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dirty = Object.values(form).some((v) => v.trim());
  useEffect(() => { onDirty(dirty); }, [dirty]);
  const incomplete = !form.alias.trim() || credentialIncomplete(profile, form);
  const save = async () => {
    setBusy(true); setError(null);
    try {
      onCreated(await createAccount({
        ...credentialRequest(profile, venue, form),
        enabled_markets: usesAccountProductDiscovery(venue) ? [] : routes.map((r) => r.market_type), disabled: false, alias: form.alias.trim(),
      }));
    } catch (r: unknown) { setError(message(r, t("验证或保存失败"))); }
    finally { setBusy(false); }
  };
  return <>
    <header className="shead a2s-hero"><VenueBadge venue={venue} size="xl" /><div className="a2s-htxt"><h2>{t("添加")} {VENUE_LABELS[venue]}  {t("账户")}</h2><p>{t("还没有添加账户：可以看这个交易所的行情，但不能在这里下单。")}</p></div><Status cls="off" text={t("未添加")} /></header>
    <ol className="a2s-steps">
      <li><b>{t("在 {0} 开通统一账户并创建 API 密钥", [VENUE_LABELS[venue]])}</b><span>{t("只开交易权限，不开提现权限")}</span></li>
      <li><b>{t("设置 IP 白名单")}</b><span>{t("填这台服务器的出口 IP")}</span></li>
      <li><b>{t("粘贴到下面并验证")}</b><span>{t("先用只读接口验证，通过后才保存")}</span></li>
    </ol>
    <div className="a2s-cols"><div className="a2s-form">
    <SGrp title={t("账户")}>
      <SItem label={t("账户名称")} desc={t("在价差的两腿上显示，用来区分同一交易所的多个账户")}>
        <div className="inp"><input value={form.alias} placeholder={t("例如 主账户")} autoComplete="off" spellCheck={false} onChange={(e) => { const v = e.target.value; setForm((f) => ({ ...f, alias: v })); }} /><span className="u" /></div></SItem>
      <CredentialFields profile={profile} form={form} setForm={setForm} />
      <SItem label={t("权限要求")} desc={t("只开交易权限，不开提现权限；保存前先验证凭据")}><span className="ro-v">{t("交易（不含提现）")}</span></SItem>
    </SGrp>
    <SGrp title={t("产品")} side={<small>{t("验证后自动识别账户已开通的产品，之后可逐个设为只看行情")}</small>}>
      {routes.map((r) => <SItem key={r.market_type} label={marketLabel(venue, r.market_type)} desc={t("{0} 个品种", [count(venue, r.market_type) || "—"])}><span className="ro-v">{t("验证后识别")}</span></SItem>)}
    </SGrp>
    <div className="sfoot">
      <span className={`rstate ${error ? "bad" : dirty ? "dirty" : ""}`}>{error ?? (dirty ? t("有未保存的修改") : t("没有未保存的修改"))}</span>
      <button type="button" className="btn ghost sm" disabled={!dirty || busy} onClick={() => { setForm(EMPTY_FORM); setError(null); }}>{t("撤销")}</button>
      <button type="button" className="btn primary sm" disabled={incomplete || busy} onClick={() => void save()}>{busy ? t("正在验证…") : t("验证并保存")}</button>
    </div>
    </div>{side}</div>
  </>;
}

/* ---------- 右栏：从交易所读到的账户状态，只读 ---------- */
function AccountSide({ account, latency, equity, legs }: {
  account: AccountView; latency: number | null; equity: number | null; legs: Leg[];
}) {
  const [state, setState] = useState<AccountStateView | null>(null);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => getAccountState(account.id, controller.signal).then(setState).catch(() => undefined);
    void load();
    const timer = window.setInterval(() => void load(), 5000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [account.id, visible]);
  const running = accountConnectionIndicator(account) === "running";
  const positions = (state?.positions ?? []).filter((p) => Number(p.quantity) !== 0);
  const wallets = accountWalletEquity(account.id);
  return (
    <aside className="a2s-side" aria-label={t("账户状态")}>
      <SSec title={t("连接")}>
        <Kv k={t("私有账户流")} v={running ? t("正常") : accountSyncDegradedMessage(account) ? t("同步异常") : accountRuntimeLabel(account)} cls={running ? "up" : "down"} />
        <Kv k={t("延迟")} v={latency == null ? "—" : `${latency} ms`} />
        <Kv k={t("最后同步")} v={timeText(account.runtime?.last_snapshot_at)} cls={accountSyncDegradedMessage(account) ? "down" : undefined} />
      </SSec>
      <SSec title={t("资金")} side={<small>{t("账户快照")}</small>}>
        <div className="a2s-big num">{equity == null ? "—" : moneyText(equity, 2)}<small> USDT</small></div>
        {wallets.length > 1 && wallets.map((w) => <Kv key={w.name} k={t(w.name)} v={w.equity == null ? "—" : `${moneyText(w.equity, 2)} USDT`} />)}
      </SSec>
      <SSec title={t("持仓")} side={<small>{legs.length || positions.length}  {t("条腿")}</small>}>
        {legs.length ? legs.map((l, i) => <div key={i} className="a2s-leg"><span>{l.name}</span><span className={`legtag ${l.marker.toLowerCase()}`}>{l.marker}</span><span>{l.side}</span><b className="num">{qtyText(l.qty)} {l.base}</b></div>)
          : positions.length ? positions.map((p) => (
            <div key={`${p.key.market_type}-${p.key.instrument}-${p.key.side}`} className="a2s-leg"><span>{p.key.instrument}</span><span /><span>{p.key.side === "short" || Number(p.quantity) < 0 ? t("空") : t("多")}</span>
              <b className="num">{qtyText(Math.abs(Number(p.quantity)))}</b></div>))
          : <p className="a2s-empty">{t("无持仓")}</p>}
      </SSec>
      <SSec title={t("交易所侧设置")}>
        <Kv k={t("账户类型")} v={ACCOUNT_PROFILE_LABELS[account.wallet_profile]} />
        <Kv k={t("API 权限")} v={account.funds_permission_enabled ? t("含提现（建议关闭）") : t("交易（不含提现）")} cls={account.funds_permission_enabled ? "warn" : ""} />
        <Kv k={t("可交易产品")} v={account.enabled_markets.map((m) => marketLabel(account.venue, m)).join(" / ") || "—"} />
      </SSec>
    </aside>
  );
}
