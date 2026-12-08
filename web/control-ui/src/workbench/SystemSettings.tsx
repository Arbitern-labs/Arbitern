//! 设置页“系统”分组的各子页面：全局风控、两步验证、浏览器通知、访问令牌、MCP、价差历史、导出与关于（含初始化）、公式资源和插件包管理。
//! 每页自己读写对应的控制接口；不负责交易所账户（在设置页其他标签）与单个价差的规则。
import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from "react";
import { Skeleton } from "antd";
import {
  clearSpreadHistory, confirmSetup, disableTotp, getCardGlobalSettings, issueAccessToken,
  listAccessTokens, loadSelfCheck, loadSetupStatus, renameAccessToken, revokeAccessToken, runSelfCheck, saveSelfCheckSettings, setupConsole,
  saveUiLanguage, startFactoryReset, getTradingReset, updateCardGlobalSettings, type SetupStatus, type TotpEnrollment,
  listRecords, getUpdateStatus, saveAutoUpdate, getMcpSettings, saveMcpEnabled,
} from "../api/control-api";
import type { AccessTokenScope, AccessTokenView, McpSettings, CardGlobalRiskSettings, ControlBootstrap, SelfCheckCategory, SelfCheckCheck, SelfCheckRun, SelfCheckResponse, SelfCheckSettings, SelfCheckStatus } from "../api/contracts";
import {
  CARD_GLOBAL_RISK_FIELDS, DEFAULT_CARD_GLOBAL_SETTINGS, exportControlSnapshot, normalizeCardGlobalSettings, validDecimalInput,
} from "../App";
import { FormulaResourcePanel, type FormulaResourceKind } from "../FormulaResources";
import { formatMilliseconds } from "../OperatorResources";
import {
  browserNotificationPermission,
  requestBrowserNotificationPermission,
  type BrowserNotificationPermissionState,
} from "../buyFillNotifications";
import { isAbort, message } from "../hedgingModel";
import { ConfirmDialog, type ConfirmRequest } from "./Chrome";
import { copyText } from "./clipboard";
import { SGrp, SItem, Tgl } from "./settingsKit";
import { currentLanguage, LANGUAGES, t, type Language } from "../i18n";
import { clearHistoryCache } from "../spreadHistoryCache";
import { AccessTokenScopeList, AccessTokenScopeSelector } from "../accessTokenScopes";
import { PluginPackages } from "./PluginPackages";
import { ReleaseNotes, releaseHistory } from "./ReleaseNotes";
import { Sk, SkGroup, SkRows } from "../ui/Skeleton";

export type SystemPage = "risk" | "self-check" | "totp" | "browser" | "tokens" | "mcp" | "history" | "about" | "formula" | "plugins";
export const SYSTEM_PAGES: Array<[SystemPage, string]> = [
  ["risk", t("全局风控")], ["self-check", t("交易所自检")], ["totp", t("两步验证")], ["browser", t("浏览器通知")], ["tokens", t("访问令牌")], ["mcp", "MCP"], ["history", t("价差历史")], ["about", t("导出与关于")], ["formula", t("公式资源")], ["plugins", t("插件")],
];

type Ask = (r: ConfirmRequest) => void;
type Status = { text: string; bad: boolean } | null;

const Head = ({ title, desc, side }: { title: string; desc: string; side?: ReactNode }) => (
  <div className="shead"><div><h2>{title}</h2><p>{desc}</p></div>{side}</div>
);
const Note = ({ s }: { s: Status }) => (s ? <div className={`pnote ${s.bad ? "warn" : ""}`} role={s.bad ? "alert" : "status"} style={{ marginBottom: 14 }}>{s.text}</div> : null);
const TextInp = ({ value, onChange, ...rest }: { value: string; onChange: (v: string) => void } & Omit<React.InputHTMLAttributes<HTMLInputElement>, "value" | "onChange">) => (
  <div className="inp txt"><input value={value} autoComplete="off" spellCheck={false} {...rest} onChange={(e) => onChange(e.target.value)} /></div>
);

/** 系统设置的一个子页面；确认弹窗由这里统一渲染。 */
export function SystemSettings({ page, theme, snapshot }: { page: SystemPage; theme: "dark" | "light"; snapshot: ControlBootstrap }) {
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  return (
    <div className="sys">
      {page === "risk" ? <GlobalRisk />
        : page === "self-check" ? <SelfCheck />
        : page === "totp" ? <TwoStep ask={setConfirm} />
        : page === "browser" ? <BrowserNotifications />
        : page === "tokens" ? <Tokens ask={setConfirm} />
        : page === "mcp" ? <Mcp />
        : page === "history" ? <History ask={setConfirm} />
        : page === "about" ? <About snapshot={snapshot} ask={setConfirm} />
        : page === "formula" ? <Formula />
        : <PluginPackages ask={setConfirm} />}
      {confirm ? <ConfirmDialog theme={theme} request={confirm} onClose={() => setConfirm(null)} /> : null}
    </div>
  );
}

/* ---------- 浏览器通知：买入成交的前台提示、效果音与后台系统通知 ---------- */
const BROWSER_PERMISSION_LABELS: Record<BrowserNotificationPermissionState, string> = {
  default: t("未授权"),
  granted: t("已授权"),
  denied: t("已拒绝"),
  unsupported: t("不支持"),
  insecure: t("需要安全连接"),
};

function BrowserNotifications() {
  const [permission, setPermission] = useState<BrowserNotificationPermissionState>(browserNotificationPermission);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    const refresh = () => setPermission(browserNotificationPermission());
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, []);

  const requestPermission = () => {
    setBusy(true);
    setNotice(null);
    void requestBrowserNotificationPermission()
      .then((nextPermission) => {
        setPermission(nextPermission);
        if (nextPermission === "granted") {
          setNotice(t("浏览器通知已开启。页面在后台时，买入成交会显示系统通知。"));
        } else if (nextPermission === "denied") {
          setNotice(t("浏览器已拒绝通知。请在当前网站的浏览器权限设置中重新开启。"));
        }
      })
      .catch(() => {
        setPermission(browserNotificationPermission());
        setNotice(t("浏览器通知权限申请失败，请检查当前网站的权限设置。"));
      })
      .finally(() => setBusy(false));
  };

  const buttonLabel = permission === "default"
    ? busy ? t("正在申请…") : t("申请浏览器通知权限")
    : permission === "granted"
      ? t("浏览器通知已授权")
      : permission === "denied"
        ? t("浏览器通知已拒绝")
        : t("当前环境无法申请通知");

  return <>
    <Head title={t("浏览器通知")} desc={t("前台页面会在右下角提示买入成交并播放效果音；授权后，页面在后台时还会显示系统通知。")} />
    <Note s={notice ? { text: notice, bad: permission === "denied" } : null} />
    <SGrp title={t("浏览器通知")}>
      <SItem label={t("系统通知")} desc={t("前台页面会在右下角提示买入成交并播放效果音；授权后，页面在后台时还会显示系统通知。")}>
        <span className={`pill ${permission === "granted" ? "ok" : permission === "denied" ? "warn" : ""}`} style={{ margin: 0 }}>
          {BROWSER_PERMISSION_LABELS[permission]}
        </span>
        {permission === "default" ? <button type="button" className="btn sm" disabled={busy} onClick={requestPermission}>{buttonLabel}</button> : null}
      </SItem>
    </SGrp>
  </>;
}

/* ---------- 全局风控：覆盖所有策略卡的门槛，底部撤销 / 保存 ---------- */
function GlobalRisk() {
  const [saved, setSaved] = useState<CardGlobalRiskSettings>(DEFAULT_CARD_GLOBAL_SETTINGS);
  const [form, setForm] = useState<CardGlobalRiskSettings>(DEFAULT_CARD_GLOBAL_SETTINGS);
  const [configured, setConfigured] = useState(false);
  const [held, setHeld] = useState("0");
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<Status>(null);
  useEffect(() => {
    void getCardGlobalSettings().then((r) => {
      const s = normalizeCardGlobalSettings(r.settings);
      setSaved(s); setForm(s); setConfigured(r.configured); setHeld(String(r.held_cost));
    }).catch((r: unknown) => setStatus({ text: message(r, t("全局风控设置读取失败")), bad: true })).finally(() => setLoading(false));
  }, []);
  const dirty = (Object.keys(form) as Array<keyof CardGlobalRiskSettings>).some((k) => form[k] !== saved[k]);
  const save = async () => {
    const pct = CARD_GLOBAL_RISK_FIELDS.slice(1).map(({ key }) => form[key]);
    if (!validDecimalInput(form.max_hold) || pct.some((v) => !validDecimalInput(v))) { setStatus({ text: t("金额和风险阈值必须是非负十进制数"), bad: true }); return; }
    if (pct.some((v) => Number(v) > 100)) { setStatus({ text: t("风险阈值必须在 0 到 100 之间，0 表示禁用"), bad: true }); return; }
    setBusy(true); setStatus(null);
    try {
      const r = await updateCardGlobalSettings({ ...form });
      const s = normalizeCardGlobalSettings(r.settings);
      setSaved(s); setForm(s); setConfigured(r.configured); setHeld(String(r.held_cost));
      setStatus({ text: t("已保存"), bad: false });
    } catch (r: unknown) { setStatus({ text: message(r, t("保存失败")), bad: true }); } finally { setBusy(false); }
  };
  return <>
    <Head title={t("全局风控")} desc={t("全局门槛覆盖所有现有及以后新建的策略卡；没有保存过全局设置时，每张卡沿用自己的阈值。")} />
    <SGrp title={t("当前")}>
      <SItem label={t("全局门槛")}><span className={`pill ${configured ? "ok" : ""}`} style={{ margin: 0 }}>{loading ? <Sk w={96} h={10} /> : configured ? t("已启用") : t("未配置，沿用卡片设置")}</span></SItem>
      <SItem label={t("当前持仓成本")} desc={t("全部策略已确认持仓的成本合计")}><span className="ro-v">{held}</span></SItem>
    </SGrp>
    <SGrp title={t("门槛")} side={<small>{t("填 0 表示不启用这一项")}</small>}>
      {CARD_GLOBAL_RISK_FIELDS.map(({ key, label }, i) => (
        <SItem key={key} label={label} desc={i === 0 ? t("全部策略持仓成本超过它后不再开仓") : key.endsWith("forbid_open") ? t("达到后禁止开仓") : t("达到后强制减仓")}>
          <div className="inp"><input inputMode="decimal" value={form[key]} disabled={loading || busy} aria-label={label}
            onChange={(e) => { const v = e.target.value; setForm((f) => ({ ...f, [key]: v })); }} /><span className="u">{i === 0 ? "USDT" : "%"}</span></div>
        </SItem>))}
      <SItem label={t("ADL / 强平后清理")} desc={t("检测到 ADL 或强平后，允许清理对应的残余仓位")}>
        <Tgl on={form.adl_liq_clean} onLabel={t("允许")} offLabel={t("不清理")} disabled={loading || busy} onChange={(v) => setForm((f) => ({ ...f, adl_liq_clean: v }))} />
      </SItem>
    </SGrp>
    <div className="sfoot">
      <span className={`rstate ${status?.bad ? "bad" : dirty ? "dirty" : ""}`}>{status?.text ?? (dirty ? t("有未保存的修改") : t("没有未保存的修改"))}</span>
      <button type="button" className="btn ghost sm" disabled={!dirty || busy} onClick={() => { setForm(saved); setStatus(null); }}>{t("撤销")}</button>
      <button type="button" className="btn primary sm" disabled={!dirty || busy} onClick={() => void save()}>{busy ? t("正在保存…") : t("保存")}</button>
    </div>
  </>;
}

/* ---------- 交易所自检：只读检查、每日计划与历史报告 ---------- */
const DEFAULT_SELF_CHECK_SETTINGS: SelfCheckSettings = { enabled: true, time_utc: "04:00" };

function selfCheckTime(value: string | null | undefined): string {
  return typeof value === "string" && /^(?:[01]\d|2[0-3]):[0-5]\d$/.test(value) ? value : DEFAULT_SELF_CHECK_SETTINGS.time_utc;
}

function selfCheckDate(value: string | null | undefined): string {
  if (!value) return "—";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return `${date.toLocaleString("zh-CN", { hour12: false, timeZone: "UTC" })} UTC`;
}

function selfCheckTrigger(trigger: SelfCheckRun["trigger"]): string {
  return trigger === "schedule" ? t("计划") : trigger === "rc" ? t("候选版本") : t("手动");
}

function selfCheckStatus(status: SelfCheckStatus): { label: string; cls: string } {
  return status === "pass" ? { label: t("通过"), cls: "ok" }
    : status === "fail" ? { label: t("失败"), cls: "err" }
      : { label: t("跳过"), cls: "warn" };
}

function selfCheckCategory(category: SelfCheckCategory): { label: string; cls: string } {
  return category === "private" ? { label: t("私有"), cls: "private" }
    : category === "order_chain" ? { label: t("下单链路"), cls: "order-chain" }
      : { label: t("公开"), cls: "public" };
}

function SelfCheck() {
  const [data, setData] = useState<SelfCheckResponse | null>(null);
  const [saved, setSaved] = useState(DEFAULT_SELF_CHECK_SETTINGS);
  const [form, setForm] = useState(DEFAULT_SELF_CHECK_SETTINGS);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<Status>(null);

  const refresh = async (signal?: AbortSignal) => {
    const next = await loadSelfCheck(signal);
    setData(next);
    setSaved((current) => (form.enabled === current.enabled && form.time_utc === current.time_utc
      ? { enabled: Boolean(next.settings?.enabled), time_utc: selfCheckTime(next.settings?.time_utc) }
      : current));
    setForm((current) => (current.enabled === saved.enabled && current.time_utc === saved.time_utc
      ? { enabled: Boolean(next.settings?.enabled), time_utc: selfCheckTime(next.settings?.time_utc) }
      : current));
    return next;
  };

  useEffect(() => {
    const controller = new AbortController();
    void refresh(controller.signal).catch((reason: unknown) => {
      if (!isAbort(reason)) setNote({ text: message(reason, t("交易所自检读取失败")), bad: true });
    });
    return () => controller.abort();
  // The initial read intentionally runs once; the polling effect below owns refresh cadence.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (!data) return;
    const controller = new AbortController();
    const timer = window.setInterval(() => {
      void loadSelfCheck(controller.signal).then((next) => setData(next)).catch((reason: unknown) => {
        if (!isAbort(reason)) setNote({ text: message(reason, t("交易所自检刷新失败")), bad: true });
      });
    }, data.running ? 1500 : 15000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [data?.running]);

  const dirty = form.enabled !== saved.enabled || form.time_utc !== saved.time_utc;
  const activeRun = useMemo(() => {
    if (!data) return null;
    return data.history.find((run) => run.id === selectedId) ?? data.latest ?? data.history[0] ?? null;
  }, [data, selectedId]);
  const groups = useMemo(() => {
    const grouped = new Map<string, { venue: string; market: string; checks: SelfCheckCheck[] }>();
    for (const check of activeRun?.checks ?? []) {
      const key = `${check.venue}\u0000${check.market}`;
      const group = grouped.get(key) ?? { venue: check.venue, market: check.market, checks: [] };
      group.checks.push(check);
      grouped.set(key, group);
    }
    return [...grouped.values()];
  }, [activeRun]);

  const save = async () => {
    if (!/^\d{2}:\d{2}$/.test(form.time_utc) || !/^(?:[01]\d|2[0-3]):[0-5]\d$/.test(form.time_utc)) {
      setNote({ text: t("自检时间必须是 24 小时制的 HH:MM"), bad: true });
      return;
    }
    setBusy(true); setNote(null);
    try {
      const result = await saveSelfCheckSettings({ enabled: form.enabled, time_utc: form.time_utc });
      const nextSettings = result;
      setSaved({ enabled: Boolean(nextSettings.enabled), time_utc: selfCheckTime(nextSettings.time_utc) });
      setForm({ enabled: Boolean(nextSettings.enabled), time_utc: selfCheckTime(nextSettings.time_utc) });
      setData((current) => current ? { ...current, settings: nextSettings } : current);
      setNote({ text: t("已保存"), bad: false });
    } catch (reason: unknown) {
      setNote({ text: message(reason, t("自检设置保存失败")), bad: true });
    } finally { setBusy(false); }
  };

  const runNow = async () => {
    setBusy(true); setNote(null);
    try {
      await runSelfCheck();
      setData((current) => current ? { ...current, running: true } : current);
      setNote({ text: t("自检已开始，报告完成后会自动刷新"), bad: false });
    } catch (reason: unknown) {
      setNote({ text: message(reason, t("自检启动失败")), bad: true });
    } finally { setBusy(false); }
  };

  return <>
    <Head title={t("交易所自检")} desc={t("使用已订阅品种和目录样本执行公开检查，无需 API Key。")} side={
      <button type="button" className="btn primary sm" disabled={busy || !data || Boolean(data.running)} onClick={() => void runNow()}>
        {data?.running ? t("正在运行…") : t("立即运行")}
      </button>
    } />
    <Note s={note} />
    <SGrp title={t("运行计划")} side={<small>{t("时间按 UTC 计算")}</small>}>
      <SItem label={t("每日自检")} desc={t("按计划执行一次只读检查；手动运行不受此开关影响")}>
        <Tgl on={form.enabled} onLabel={t("已启用")} offLabel={t("已停用")} disabled={!data || busy} onChange={(enabled) => setForm((current) => ({ ...current, enabled }))} />
      </SItem>
      <SItem label={t("运行时间")} desc={t("24 小时制，例如 04:00")}>
        <div className="inp"><input type="time" step={60} value={form.time_utc} aria-label={t("自检时间（UTC）")} disabled={!data || busy} onChange={(event) => setForm((current) => ({ ...current, time_utc: event.target.value }))} /><span className="u">UTC</span></div>
      </SItem>
    </SGrp>
    <SGrp title={t("最近报告")} side={activeRun ? <small>{selfCheckDate(activeRun.finished_at ?? activeRun.started_at)}</small> : undefined}>
      {!data ? <SkRows rows={4} cols={[30, 18, 34]} label={t("正在读取自检报告")} />
        : !activeRun ? <div className="sys-empty">{t("还没有自检报告。点击“立即运行”开始第一次检查。")}</div>
          : <div className="self-check-report" data-testid="self-check-report">
            <div className="self-check-run-head">
              <div><b>{activeRun.id}</b><span>{selfCheckTrigger(activeRun.trigger)} · {activeRun.version}</span></div>
              <div className="self-check-summary" aria-label={t("检查汇总")}>
                <span className="pill ok">{t("通过")} {activeRun.summary.pass}</span>
                <span className={`pill ${activeRun.summary.fail ? "err" : ""}`}>{t("失败")} {activeRun.summary.fail}</span>
                <span className="pill warn">{t("跳过")} {activeRun.summary.skipped}</span>
                <span>{t("停牌品种")} {activeRun.summary.instruments_halted}</span>
                <span>{t("规格校验失败")} {activeRun.summary.specs_rejected}</span>
              </div>
            </div>
            {groups.length ? <table className="g self-check-table"><thead><tr><th>{t("交易所")}</th><th>{t("账户")}</th><th>{t("品种")}</th><th>{t("检查")}</th><th>{t("类别")}</th><th>{t("状态")}</th><th>{t("字段 / 错误类型")}</th><th className="r">{t("耗时")}</th></tr></thead>
              <tbody>{groups.flatMap((group) => [
                <tr className="grp" key={`${group.venue}:${group.market}`}><td colSpan={8}><b>{group.venue}</b><span className="mute"> · {group.market}</span></td></tr>,
                ...group.checks.map((check, index) => {
                  const state = selfCheckStatus(check.status);
                  const category = selfCheckCategory(check.category);
                  const detail = [check.field, check.error_kind].filter(Boolean).join(" · ");
                  return <tr key={`${group.venue}:${group.market}:${check.check}:${index}`}>
                    <td>{group.venue}</td><td>{check.account || "—"}</td><td>{check.instrument || "—"}</td><td>{check.check}</td>
                    <td><span className={`pill self-check-category ${category.cls}`}>{category.label}</span></td>
                    <td><span className={`pill ${state.cls}`}>{state.label}</span></td>
                    <td><span>{detail || "—"}</span>{check.message ? <small className="self-check-message">{check.message}</small> : null}</td>
                    <td className="r num">{Number.isFinite(check.duration_ms) ? `${check.duration_ms}ms` : "—"}</td>
                  </tr>;
                }),
              ])}</tbody></table> : <div className="sys-empty">{t("这次运行没有返回检查项。")}</div>}
            {activeRun.data_anomalies?.length ? <details className="self-check-anomalies"><summary>{t("数据异常计数")}</summary><pre>{JSON.stringify(activeRun.data_anomalies, null, 2)}</pre></details> : null}
          </div>}
    </SGrp>
    <SGrp title={t("历史报告")} side={<small>{data?.history.length ?? 0} {t("次")}</small>}>
      {!data ? <SkRows rows={3} cols={[26, 14, 14, 30]} label={t("正在读取历史报告")} />
        : !data.history.length ? <div className="sys-empty">{t("暂无历史报告")}</div>
          : <table className="g self-check-history"><thead><tr><th>{t("完成时间")}</th><th>{t("触发")}</th><th>{t("版本")}</th><th>{t("汇总")}</th><th className="r" /></tr></thead><tbody>
            {data.history.map((run) => <tr key={run.id} className={run.id === activeRun?.id ? "selrow" : undefined}>
              <td className="num">{selfCheckDate(run.finished_at ?? run.started_at)}</td><td>{selfCheckTrigger(run.trigger)}</td><td className="num">{run.version}</td>
              <td><span className="self-check-history-summary"><span className="up">{run.summary.pass}</span> / <span className={run.summary.fail ? "down" : ""}>{run.summary.fail}</span> / <span className="warn">{run.summary.skipped}</span></span></td>
              <td className="r"><button type="button" className="btn ghost sm" onClick={() => setSelectedId(run.id)}>{run.id === activeRun?.id ? t("当前") : t("查看")}</button></td>
            </tr>)}
          </tbody></table>}
    </SGrp>
    <div className="sfoot">
      <span className={`rstate ${note?.bad ? "bad" : dirty ? "dirty" : ""}`}>{note?.text ?? (dirty ? t("有未保存的修改") : t("没有未保存的修改"))}</span>
      <button type="button" className="btn ghost sm" disabled={!dirty || busy} onClick={() => { setForm(saved); setNote(null); }}>{t("撤销")}</button>
      <button type="button" className="btn primary sm" disabled={!dirty || busy || !data} onClick={() => void save()}>{busy ? t("正在保存…") : t("保存")}</button>
    </div>
  </>;
}

/* ---------- 两步验证（TOTP） ---------- */
function TwoStep({ ask }: { ask: Ask }) {
  const [status, setStatus] = useState<SetupStatus | null>(null);
  const [enroll, setEnroll] = useState<TotpEnrollment | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<Status>(null);
  useEffect(() => { void loadSetupStatus().then(setStatus).catch((r: unknown) => setNote({ text: message(r, t("安全设置读取失败")), bad: true })); }, []);
  const run = async (work: () => Promise<void>) => {
    setBusy(true); setNote(null);
    try { await work(); } catch (r: unknown) { setNote({ text: message(r, t("操作失败")), bad: true }); } finally { setBusy(false); }
  };
  const on = Boolean(status?.totp_enabled);
  const confirmEnroll = (e: FormEvent) => {
    e.preventDefault();
    void run(async () => { await confirmSetup(code); setStatus((s) => (s ? { ...s, totp_enabled: true } : s)); setEnroll(null); setCode(""); setNote({ text: t("两步验证已启用，之后进入控制台需要输入动态验证码"), bad: false }); });
  };
  if (status?.standalone) return <>
    <Head title={t("两步验证")} desc={t("独立模式必须使用 TOTP。")} />
    <SGrp title={t("保护")}>
      <SItem label={t("两步验证")}>
        <span className={on ? "pill ok" : "pill"} style={{ margin: 0 }}>{on ? t("TOTP 已绑定") : t("TOTP 未绑定")}</span>
      </SItem>
    </SGrp>
  </>;
  return <>
    <Head title={t("两步验证")} desc={t("Cloudflare Zero Trust 是默认的身份边界。两步验证（TOTP）是可选的第二道验证，不绑定也能正常使用控制台。")} />
    <Note s={note} />
    <SGrp title={t("保护")}>
      <SItem label={t("身份边界")} desc={t("由部署环境提供")}><span className="ro-v">Cloudflare Zero Trust</span></SItem>
      <SItem label={t("两步验证")} desc={status && !status.auth_required ? t("当前运行环境没有启用应用内两步验证") : t("用验证器 App 生成 6 位动态验证码")}>
        {!status ? <Sk w={64} h={20} r={10} />
          : !status.auth_required ? <span className="pill" style={{ margin: 0 }}>{t("不可用")}</span>
          : on ? <><span className="pill ok" style={{ margin: 0 }}>{t("已启用")}</span>
              <button type="button" className="btn danger sm" disabled={busy} onClick={() => ask({
                title: t("移除两步验证？"), ok: t("移除"), danger: true, body: t("移除后只使用 Cloudflare Zero Trust 保护控制台。"),
                onOk: () => void run(async () => { await disableTotp(); setStatus((s) => (s ? { ...s, totp_enabled: false } : s)); setNote({ text: t("两步验证已移除"), bad: false }); }),
              })}>{t("移除")}</button></>
          : enroll ? <span className="pill warn" style={{ margin: 0 }}>{t("绑定中")}</span>
          : <button type="button" className="btn primary sm" disabled={busy} onClick={() => void run(async () => { setEnroll(await setupConsole()); setCode(""); })}>{busy ? t("正在生成…") : t("绑定验证器")}</button>}
      </SItem>
    </SGrp>
    {enroll ? (
      <form onSubmit={confirmEnroll}><SGrp title={t("绑定验证器")} side={<small>{t("密钥只在这里显示一次")}</small>}>
        <SItem label={t("扫码或打开链接")} desc={t("在手机上用验证器 App 打开")}><a className="btn sm" href={enroll.otpauth_uri}>{t("在验证器中打开")}</a></SItem>
        <SItem label={t("手动输入密钥")} desc={t("无法打开链接时，在验证器里手动添加")}>
          <code className="ro-v sys-code">{enroll.secret}</code>
          <button type="button" className="btn ghost sm" onClick={() => void copyText(enroll.secret).then((ok) => setNote(ok ? { text: t("密钥已复制"), bad: false } : { text: t("复制失败，请手动选中复制"), bad: true }))}>{t("复制")}</button></SItem>
        <SItem label={t("动态验证码")} desc={t("输入验证器当前显示的 6 位数字")}>
          <TextInp value={code} inputMode="numeric" autoComplete="one-time-code" maxLength={6} onChange={(v) => setCode(v.replace(/\D/g, ""))} />
          <button type="submit" className="btn primary sm" disabled={busy || code.length !== 6}>{busy ? t("正在确认…") : t("确认")}</button>
          <button type="button" className="btn ghost sm" disabled={busy} onClick={() => setEnroll(null)}>{t("取消")}</button></SItem>
      </SGrp></form>
    ) : null}
  </>;
}

/* ---------- 访问令牌：给自动化（AI Agent）用的凭据，明文只在签发时显示一次 ---------- */
function Tokens({ ask }: { ask: Ask }) {
  const [items, setItems] = useState<AccessTokenView[] | null>(null);
  const [issued, setIssued] = useState<string | null>(null);
  const [alias, setAlias] = useState("");
  const [scopes, setScopes] = useState<AccessTokenScope[]>([]);
  const [cardIds, setCardIds] = useState("");
  const [commandCardIds, setCommandCardIds] = useState("");
  const [symbolKeys, setSymbolKeys] = useState("");
  const canReadCards = scopes.includes("read:cards");
  const canCommandCards = scopes.includes("cmd:cards");
  const canReadEvents = scopes.includes("read:events");
  const grantList = (value: string) => [...new Set(value.split(/[,\s]+/).filter(Boolean))];
  const [rename, setRename] = useState<{ id: string; alias: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<Status>(null);
  useEffect(() => {
    const controller = new AbortController();
    void listAccessTokens(controller.signal).then(setItems).catch((r: unknown) => { if (!isAbort(r)) setNote({ text: message(r, t("访问令牌读取失败")), bad: true }); });
    return () => controller.abort();
  }, []);
  const run = async (work: () => Promise<void>) => {
    setBusy(true); setNote(null);
    try { await work(); } catch (r: unknown) { setNote({ text: message(r, t("访问令牌操作失败")), bad: true }); } finally { setBusy(false); }
  };
  return <>
    <Head title={t("访问令牌")} desc={t("访问令牌用于读取 Core API。令牌以 arbitern_ 开头，明文只在签发时显示一次，服务端只保存摘要。")} />
    <Note s={note} />
    {issued ? (
      <div className="pnote" role="status" style={{ marginBottom: 14 }}>
        <b>{t("立即复制并妥善保存，关闭后无法再看到：")}</b>
        <div className="sys-token"><code>{issued}</code>
          <button type="button" className="btn sm" onClick={() => void copyText(issued).then((ok) => setNote(ok ? { text: t("令牌已复制"), bad: false } : { text: t("复制失败，请手动选中复制"), bad: true }))}>{t("复制")}</button>
          <button type="button" className="btn ghost sm" onClick={() => setIssued(null)}>{t("我已保存")}</button></div>
      </div>) : null}
    <SGrp title={t("已签发")} side={<small>{items?.length ?? 0}  {t("个")}</small>}>
      {items == null ? <SkRows rows={3} cols={[28, 24, 20, 14]} label={t("正在读取访问令牌")} /> : !items.length ? <div className="sys-empty">{t("还没有签发过令牌")}</div> : (
        <table className="g"><thead><tr><th>{t("名称")}</th><th>{t("权限")}</th><th>{t("创建时间")}</th><th>{t("最近使用")}</th><th className="r" /></tr></thead>
          <tbody>{items.map((x) => (
            <tr key={x.id}>
              <td>{rename?.id === x.id ? <TextInp value={rename.alias} onChange={(v) => setRename({ id: x.id, alias: v })} autoFocus /> : x.alias}</td>
              <td>
                <AccessTokenScopeList scopes={x.scopes} />
                {[...(x.grants?.cardIds ?? []), ...(x.grants?.symbolKeys ?? [])].map((grant) => <div key={grant}><code>{grant}</code></div>)}
                {(x.grants?.commandCardIds ?? []).map((grant) => <div key={`cmd:${grant}`}><code>{t("命令")}: {grant}</code></div>)}
              </td>
              <td className="num">{formatMilliseconds(x.createdAt)}</td>
              <td className="num">{x.lastUsedAt == null ? <span className="mute">{t("未使用")}</span> : formatMilliseconds(x.lastUsedAt)}</td>
              <td className="r"><span className="sys-acts">
                {rename?.id === x.id ? <>
                  <button type="button" className="btn primary sm" disabled={busy || !rename.alias.trim()} onClick={() => void run(async () => {
                    await renameAccessToken(x.id, rename.alias.trim());
                    setItems((cur) => cur?.map((t) => (t.id === x.id ? { ...t, alias: rename.alias.trim() } : t)) ?? null); setRename(null);
                  })}>{t("保存")}</button>
                  <button type="button" className="btn ghost sm" onClick={() => setRename(null)}>{t("取消")}</button>
                </> : <button type="button" className="btn ghost sm" onClick={() => setRename({ id: x.id, alias: x.alias })}>{t("重命名")}</button>}
                <button type="button" className="btn ghost sm danger" disabled={busy} onClick={() => ask({
                  title: t("撤销访问令牌？"), ok: t("撤销"), danger: true, body: t("撤销“{0}”后，使用它的程序会立即失去访问权限，无法恢复。", [x.alias]),
                  onOk: () => void run(async () => { await revokeAccessToken(x.id); setItems((cur) => cur?.filter((t) => t.id !== x.id) ?? null); }),
                })}>{t("撤销")}</button></span></td>
            </tr>))}</tbody></table>)}
    </SGrp>
    <SGrp title={t("签发新令牌")}>
      <SItem label={t("名称")} desc={t("写清楚给哪个程序或主机用，例如 Agent 主机")}>
        <TextInp aria-label={t("名称")} value={alias} onChange={setAlias} />
      </SItem>
      <SItem label={t("权限")} desc={t("至少选择一项。")}>
        <AccessTokenScopeSelector scopes={scopes} onChange={setScopes} disabled={busy} />
      </SItem>
      {canReadCards && <SItem label={t("卡片 ID")} desc={t("用逗号或空格分隔。")}>
        <TextInp aria-label={t("卡片 ID")} value={cardIds} onChange={setCardIds} disabled={busy} />
      </SItem>}
      {canCommandCards && <SItem label={t("可命令卡片 ID")} desc={t("只有这些卡片接受此令牌的命令。用逗号或空格分隔。")}>
        <TextInp aria-label={t("可命令卡片 ID")} value={commandCardIds} onChange={setCommandCardIds} disabled={busy} />
      </SItem>}
      {canReadEvents && <SItem label={t("品种键")} desc={t("格式为交易所:市场类型:品种，用逗号或空格分隔。")}>
        <TextInp aria-label={t("品种键")} value={symbolKeys} onChange={setSymbolKeys} disabled={busy} />
      </SItem>}
      <SItem label="">
        <button type="button" className="btn primary sm" disabled={busy || !alias.trim() || scopes.length === 0} onClick={() => void run(async () => {
          const grants = {
            cardIds: canReadCards ? grantList(cardIds) : [],
            commandCardIds: canCommandCards ? grantList(commandCardIds) : [],
            symbolKeys: canReadEvents ? grantList(symbolKeys) : [],
          };
          const r = await issueAccessToken(alias.trim(), scopes, grants);
          setItems((cur) => [r.item, ...(cur ?? [])]); setIssued(r.token); setAlias(""); setScopes([]); setCardIds(""); setCommandCardIds(""); setSymbolKeys("");
        })}>{t("签发")}</button></SItem>
    </SGrp>
  </>;
}

/* ---------- MCP：开关、接入地址、客户端配置片段与身份网关白名单说明 ---------- */
function CopyLine({ text, onCopied }: { text: string; onCopied: (ok: boolean) => void }) {
  return (
    <div className="sys-token"><code style={{ whiteSpace: "pre-wrap" }}>{text}</code>
      <button type="button" className="btn sm" onClick={() => void copyText(text).then(onCopied)}>{t("复制")}</button>
    </div>
  );
}

/** 整行宽度的配置片段：标题与说明在上，代码在下。 */
function Snippet({ label, desc, text, onCopied }: { label: string; desc?: string; text: string; onCopied: (ok: boolean) => void }) {
  return (
    <div className="sitem" style={{ display: "block" }}>
      <div className="sl"><b>{label}</b>{desc ? <small>{desc}</small> : null}</div>
      <CopyLine text={text} onCopied={onCopied} />
    </div>
  );
}

function Mcp() {
  const [data, setData] = useState<McpSettings | null>(null);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<Status>(null);
  useEffect(() => {
    const controller = new AbortController();
    void getMcpSettings(controller.signal).then(setData).catch((r: unknown) => { if (!isAbort(r)) setNote({ text: message(r, t("MCP 设置读取失败")), bad: true }); });
    return () => controller.abort();
  }, []);
  const copied = (ok: boolean) => setNote(ok ? { text: t("已复制"), bad: false } : { text: t("复制失败，请手动选中复制"), bad: true });
  const toggle = (enabled: boolean) => {
    setBusy(true); setNote(null);
    void saveMcpEnabled(enabled).then(setData)
      .catch((r: unknown) => setNote({ text: message(r, t("MCP 设置保存失败")), bad: true }))
      .finally(() => setBusy(false));
  };
  const url = `${window.location.origin}${data?.path ?? "/api/core/v1/mcp"}`;
  const claude = `claude mcp add --transport http arbitern ${url} --header "Authorization: Bearer <${t("访问令牌")}>"`;
  const codex = `[mcp_servers.arbitern]\nurl = "${url}"\nbearer_token_env_var = "ARBITERN_TOKEN"`;
  const generic = JSON.stringify({ mcpServers: { arbitern: { type: "http", url, headers: { Authorization: `Bearer <${t("访问令牌")}>` } } } });
  return <>
    <Head title="MCP" desc={t("让 Claude Code、Codex、Cursor 等 AI 客户端通过 MCP（Model Context Protocol）读取行情、品种目录、自检报告和已授权的策略卡片。MCP 使用访问令牌鉴权，能做的事与令牌权限完全相同，不能下原始订单，也接触不到交易所密钥。")} />
    <Note s={note} />
    <SGrp title={t("开关")}>
      <SItem label={t("启用 MCP")} desc={t("关闭时入口返回 404。开关立即生效，无需重启。")}>
        {data == null ? <Skeleton.Button active size="small" /> : <Tgl on={data.enabled} onLabel={t("已启用")} offLabel={t("已关闭")} disabled={busy} onChange={toggle} />}
      </SItem>
    </SGrp>
    <SGrp title={t("接入")}>
      <Snippet label={t("入口地址")} desc={t("Streamable HTTP 传输。请求头带 Authorization: Bearer 加访问令牌。")} text={url} onCopied={copied} />
      <SItem label={t("访问令牌")} desc={t("在“访问令牌”页签发。只勾选 AI 需要的权限；卡片命令建议单独签发令牌，并只授权指定卡片。")} />
      <Snippet label="Claude Code" text={claude} onCopied={copied} />
      <Snippet label="Codex" desc={t("写入 ~/.codex/config.toml，并把令牌放进环境变量 ARBITERN_TOKEN。")} text={codex} onCopied={copied} />
      <Snippet label={t("其他客户端")} desc={t("Cursor 等支持 HTTP 请求头的客户端可用此 JSON。")} text={generic} onCopied={copied} />
    </SGrp>
    <SGrp title={t("身份网关白名单")}>
      <div className="pnote" style={{ margin: "10px 16px 14px" }}>
        {t("如果你用 Cloudflare Zero Trust（Access）或其他身份网关保护了控制台域名，AI 客户端无法完成浏览器登录，请求会被网关拦下。请在网关里为路径 /api/core/v1/* 添加放行（Bypass）规则，至少放行 /api/core/v1/mcp。该路径始终校验访问令牌，放行不会暴露控制台本身。")}
      </div>
    </SGrp>
    <SGrp title={t("可用工具")} side={<small>{data?.tools.length ?? 0}  {t("个")}</small>}>
      {data == null ? <div className="sys-empty"><Skeleton active title={false} paragraph={{ rows: 4 }} /></div> : (
        <table className="g"><thead><tr><th>{t("工具")}</th><th>{t("所需权限")}</th><th>{t("类型")}</th></tr></thead>
          <tbody>{data.tools.map((tool) => (
            <tr key={tool.name}><td><code>{tool.name}</code></td><td><AccessTokenScopeList scopes={[tool.scope]} /></td>
              <td>{tool.readOnly ? t("只读") : t("写入")}</td></tr>))}</tbody></table>)}
    </SGrp>
  </>;
}

/* ---------- 价差历史：保存范围说明与显式清理 ---------- */
function History({ ask }: { ask: Ask }) {
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<Status>(null);
  return <>
    <Head title={t("价差历史")} desc={t("价差图使用的本地历史。只记录你明确添加的价差：自选里的监控组合，以及运行中或只减仓的策略。")} />
    <Note s={note} />
    <SGrp title={t("保存方式")}>
      <SItem label={t("粒度")} desc={t("更长的周期从 1 分钟数据聚合；另有小时汇总供长范围快速画线")}><span className="ro-v">{t("1 分钟")}</span></SItem>
      <SItem label={t("保留")} desc={t("每小时清理一次超过保留期的数据")}><span className="ro-v">{t("30 天")}</span></SItem>
      <SItem label={t("删除价差时")} desc={t("从自选移除或删除策略不会删除它的历史")}><span className="ro-v">{t("保留历史")}</span></SItem>
    </SGrp>
    <SGrp title={t("危险操作")} danger>
      <SItem label={t("清除全部价差历史")} desc={t("删除所有已保存的价差数据并回收空间；自选与策略不受影响，仍在运行的会立即重新开始记录")}>
        <button type="button" className="btn danger sm" disabled={busy} onClick={() => ask({
          title: t("清除全部价差历史？"), ok: t("清除"), danger: true, body: t("所有价差图的历史数据都会被删除，无法恢复。自选与策略不受影响。"),
          onOk: () => {
            setBusy(true); setNote(null);
            void clearSpreadHistory().then((n) => setNote({ text: t("已清除 {0} 条记录", [n.toLocaleString("zh-CN")]), bad: false }))
              .catch((r: unknown) => setNote({ text: message(r, t("清除失败")), bad: true })).finally(() => setBusy(false));
          },
        })}>{busy ? t("正在清除…") : t("清除")}</button></SItem>
    </SGrp>
  </>;
}

/* ---------- 导出与关于：只读运行快照、版本与第三方署名、初始化 ---------- */
const FACTORY_RESET_COUNTDOWN = 10;
function About({ snapshot, ask }: { snapshot: ControlBootstrap; ask: Ask }) {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [resetNote, setResetNote] = useState<Status>(null);
  const [resetting, setResetting] = useState(false);
  const [update, setUpdate] = useState<Awaited<ReturnType<typeof getUpdateStatus>> | null>(null);
  const [savingAutoUpdate, setSavingAutoUpdate] = useState(false);
  const [autoUpdateError, setAutoUpdateError] = useState<string | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    void getUpdateStatus(controller.signal).then(setUpdate, () => { /* 更新未启用或读取失败时不打扰关于页 */ });
    return () => controller.abort();
  }, []);
  const history = update?.enabled ? releaseHistory(update.latest) : [];
  const changeAutoUpdate = async (autoUpdate: boolean) => {
    setSavingAutoUpdate(true);
    setAutoUpdateError(null);
    try {
      await saveAutoUpdate(autoUpdate);
      setUpdate((current) => current && { ...current, autoUpdate });
    } catch (cause) {
      setAutoUpdateError(message(cause, t("保存失败")));
    } finally {
      setSavingAutoUpdate(false);
    }
  };
  // 初始化：服务端停机清空后以 idle 状态重新上线。倒计时结束且服务已恢复时清掉本浏览器的界面缓存再整页重载；
  // 倒计时结束仍未恢复则继续等待，超过 3 分钟提示手动刷新。
  const factoryReset = async () => {
    setResetting(true);
    setResetNote({ text: t("正在初始化…"), bad: false });
    try { await startFactoryReset(); }
    catch (cause) { setResetting(false); setResetNote({ text: message(cause, t("初始化失败")), bad: true }); return; }
    const started = Date.now();
    for (;;) {
      await new Promise((resolve) => setTimeout(resolve, 1000));
      const left = FACTORY_RESET_COUNTDOWN - Math.floor((Date.now() - started) / 1000);
      if (left > 0) { setResetNote({ text: t("服务正在重启，{n} 秒后自动刷新页面", { n: left }), bad: false }); continue; }
      let back = false;
      try {
        const status = await getTradingReset();
        if (status.phase === "failed") { setResetting(false); setResetNote({ text: status.message || t("初始化失败"), bad: true }); return; }
        back = status.phase === "idle";
      } catch { /* 重启期间连接失败是预期的 */ }
      if (back) break;
      if (Date.now() - started > 180_000) { setResetNote({ text: t("服务长时间未恢复，请稍后手动刷新页面"), bad: true }); return; }
      setResetNote({ text: t("服务尚未恢复，继续等待…"), bad: false });
    }
    try { localStorage.clear(); sessionStorage.clear(); } catch { /* 存储不可用时只依赖服务端清空 */ }
    clearHistoryCache();
    window.location.reload();
  };
  const switchLanguage = (language: Language) => {
    if (saving || language === currentLanguage()) return;
    setSaving(true);
    setError(null);
    // 语言在启动时确定，模块级文案也按它求值，因此保存后整页重载。
    void saveUiLanguage(language).then(() => window.location.reload(), (cause: unknown) => {
      setSaving(false);
      setError(message(cause, t("保存失败")));
    });
  };
  return <>
    <Head title={t("导出与关于")} desc={t("导出当前页面已读到的控制快照，以及版本与第三方组件信息。")} />
    <SGrp title={t("导出")}>
      <SItem label={t("运行快照")} desc={t("JSON 文件，包含自选、策略、记录摘要与资源计数；不含账户密钥或私有数据")}>
        {/* 工作台不轮询记录，导出时现读最近记录；读取失败时导出连接时快照里的记录。 */}
        <button type="button" className="btn sm" onClick={() => void listRecords().then((records) => exportControlSnapshot({ ...snapshot, records: records.slice(0, 200) }), () => exportControlSnapshot(snapshot))}>{t("下载 JSON")}</button></SItem>
    </SGrp>
    <SGrp title={t("关于")}>
      <SItem label={t("界面语言")} desc={t("保存在服务端，所有浏览器与之后的版本更新都沿用；切换后页面会重新加载")}>
        {/* 保存期间不用 disabled：分段按钮的禁用样式是删除线，会让两个选项看起来都不可用 */}
        <div className="seg" aria-busy={saving}>{LANGUAGES.map(({ value, label }) => (
          <button key={value} type="button" className={value === currentLanguage() ? "on" : ""}
            onClick={() => switchLanguage(value)}>{label}</button>))}</div>
        {error ? <span className="ro-v" role="alert">{error}</span> : null}</SItem>
      <SItem label={t("界面版本")}><span className="ro-v">{__APP_VERSION__}</span></SItem>
      {update?.enabled ? <SItem label={t("自动更新")} desc={t("無卡片運行時自動更新核心程序")}>
        <Tgl on={update.autoUpdate} onLabel={t("已启用")} offLabel={t("已停用")} disabled={savingAutoUpdate}
          onChange={(enabled) => void changeAutoUpdate(enabled)} />
        {autoUpdateError ? <span className="ro-v" role="alert">{autoUpdateError}</span> : null}
      </SItem> : null}
      {history.length ? <SItem label={t("更新日志")} desc={t("最近 {0} 个版本的主要改动", [history.length])}>
        <button type="button" className="btn sm" onClick={() => ask({
          title: t("更新日志"), info: true, ok: t("关闭"),
          body: <ReleaseNotes entries={history} current={update?.current_version} />,
        })}>{t("查看")}</button>
      </SItem> : null}
      {/* lightweight-charts（Apache-2.0）要求的署名与 TradingView 链接；图上的 logo 已关闭，以这里代替 */}
      <SItem label={t("价差图")} desc="TradingView Lightweight Charts™ · Copyright (c) 2025 TradingView, Inc.">
        <a className="btn ghost sm" href="https://www.tradingview.com/" target="_blank" rel="noreferrer">tradingview.com</a></SItem>
    </SGrp>
    <SGrp title={t("初始化")} danger>
      <SItem label={t("初始化全部设置与数据")} desc={<>
        {t("停止全部策略，删除交易所账户与连接、规则、自选、通知、两步验证、访问令牌、界面偏好、交易记录、价差历史和全部缓存，然后重启服务，回到首次部署状态。不会撤单或平仓：交易所上已有的挂单和仓位保持原样。")}
        {resetNote ? <span className={resetNote.bad ? "down" : "warn"} role={resetNote.bad ? "alert" : "status"} style={{ display: "block", marginTop: 6 }}>{resetNote.text}</span> : null}
      </>}>
        <button type="button" className="btn danger sm" disabled={resetting} onClick={() => ask({
          title: t("确认初始化？"),
          body: t("全部设置与数据都会被删除，服务随后重启，回到首次部署状态。交易所上的挂单和仓位不会被处理，如需先平仓请使用「全部平仓并重置」。此操作无法撤销。"),
          ok: t("初始化"), danger: true, onOk: () => void factoryReset(),
        })}>{resetting ? t("正在初始化…") : t("初始化…")}</button></SItem>
    </SGrp>
  </>;
}

/* ---------- 公式资源：自定义指标、阈值与策略公式（沿用原有编辑器） ---------- */
function Formula() {
  const [kind, setKind] = useState<FormulaResourceKind>("metric");
  return <>
    <Head title={t("公式资源")} desc={t("自定义指标、阈值与策略公式。内置项可以改回默认，自建项可以删除。")}
      side={<div className="seg">{([["metric", t("指标")], ["threshold", t("阈值")], ["strategy", t("策略")]] as const).map(([k, l]) => (
        <button key={k} type="button" className={k === kind ? "on" : ""} onClick={() => setKind(k)}>{l}</button>))}</div>} />
    <SGrp><div className="sys-legacy"><FormulaResourcePanel key={kind} kind={kind} /></div></SGrp>
  </>;
}
