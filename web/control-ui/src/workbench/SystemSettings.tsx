//! 设置页“系统”分组的各子页面（原型没有，按设置页原型的 sItem / sGrp 风格设计）：全局风控、两步验证、通知、
//! 访问令牌、价差历史、导出与关于（含初始化）、公式资源和插件包管理。每页自己读写对应的控制接口，校验与渠道配置沿用原有的单一实现
//! （App 的全局风控字段与校验、OperatorResources 的通知渠道配置）。不负责交易所账户（在设置页其他标签）与单个价差的规则。
import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import {
  clearSpreadHistory, confirmSetup, createNotification, deleteNotification, disableTotp, getCardGlobalSettings, issueAccessToken,
  listAccessTokens, listNotifications, loadSetupStatus, renameAccessToken, revokeAccessToken, setupConsole, testNotification,
  saveUiLanguage, startFactoryReset, getTradingReset, updateCardGlobalSettings, updateNotification, type SetupStatus, type TotpEnrollment,
  listRecords,
} from "../api/control-api";
import type { AccessTokenScope, AccessTokenView, CardGlobalRiskSettings, ControlBootstrap, NotificationChannel, NotificationView } from "../api/contracts";
import {
  CARD_GLOBAL_RISK_FIELDS, DEFAULT_CARD_GLOBAL_SETTINGS, exportControlSnapshot, normalizeCardGlobalSettings, validDecimalInput,
} from "../App";
import { FormulaResourcePanel, type FormulaResourceKind } from "../FormulaResources";
import { BARK_LEVELS, BARK_SOUNDS, BROWSER_PERMISSION_LABELS, CHANNEL_LABELS, formatMilliseconds, notificationConfig } from "../OperatorResources";
import { browserNotificationPermission, requestBrowserNotificationPermission } from "../buyFillNotifications";
import { isAbort, message } from "../hedgingModel";
import { ConfirmDialog, type ConfirmRequest } from "./Chrome";
import { copyText } from "./clipboard";
import { SGrp, SItem, Tgl } from "./settingsKit";
import { currentLanguage, LANGUAGES, t, type Language } from "../i18n";
import { clearHistoryCache } from "../spreadHistoryCache";
import { AccessTokenScopeList, AccessTokenScopeSelector } from "../accessTokenScopes";
import { PluginPackages } from "./PluginPackages";

export type SystemPage = "risk" | "totp" | "notify" | "tokens" | "history" | "about" | "formula" | "plugins";
export const SYSTEM_PAGES: Array<[SystemPage, string]> = [
  ["risk", t("全局风控")], ["totp", t("两步验证")], ["notify", t("通知")], ["tokens", t("访问令牌")], ["history", t("价差历史")], ["about", t("导出与关于")], ["formula", t("公式资源")], ["plugins", t("插件")],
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
        : page === "totp" ? <TwoStep ask={setConfirm} />
        : page === "notify" ? <Notifications ask={setConfirm} />
        : page === "tokens" ? <Tokens ask={setConfirm} />
        : page === "history" ? <History ask={setConfirm} />
        : page === "about" ? <About snapshot={snapshot} ask={setConfirm} />
        : page === "formula" ? <Formula />
        : <PluginPackages ask={setConfirm} />}
      {confirm ? <ConfirmDialog theme={theme} request={confirm} onClose={() => setConfirm(null)} /> : null}
    </div>
  );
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
      <SItem label={t("全局门槛")}><span className={`pill ${configured ? "ok" : ""}`} style={{ margin: 0 }}>{loading ? t("读取中") : configured ? t("已启用") : t("未配置，沿用卡片设置")}</span></SItem>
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

/* ---------- 两步验证（TOTP）：Cloudflare Zero Trust 之外可选的第二道验证 ---------- */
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
  return <>
    <Head title={t("两步验证")} desc={t("Cloudflare Zero Trust 是默认的身份边界。两步验证（TOTP）是可选的第二道验证，不绑定也能正常使用控制台。")} />
    <Note s={note} />
    <SGrp title={t("保护")}>
      <SItem label={t("身份边界")} desc={t("由部署环境提供")}><span className="ro-v">Cloudflare Zero Trust</span></SItem>
      <SItem label={t("两步验证")} desc={status && !status.auth_required ? t("当前运行环境没有启用应用内两步验证") : t("用验证器 App 生成 6 位动态验证码")}>
        {!status ? <span className="mute">{t("读取中…")}</span>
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

/* ---------- 通知：浏览器通知权限 + 外部通知渠道（列表、编辑、添加、测试） ---------- */
function Notifications({ ask }: { ask: Ask }) {
  const [items, setItems] = useState<NotificationView[] | null>(null);
  const [editId, setEditId] = useState<string | null>(null);
  const [channel, setChannel] = useState<NotificationChannel>("lark");
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<Status>(null);
  const [perm, setPerm] = useState(browserNotificationPermission);
  useEffect(() => {
    const controller = new AbortController();
    void listNotifications(controller.signal).then(setItems).catch((r: unknown) => { if (!isAbort(r)) setNote({ text: message(r, t("通知渠道读取失败")), bad: true }); });
    const refresh = () => setPerm(browserNotificationPermission());
    window.addEventListener("focus", refresh);
    return () => { controller.abort(); window.removeEventListener("focus", refresh); };
  }, []);
  const run = async (work: () => Promise<void>, ok?: string) => {
    setBusy(true); setNote(null);
    try { await work(); if (ok) setNote({ text: ok, bad: false }); } catch (r: unknown) { setNote({ text: message(r, t("通知操作失败")), bad: true }); } finally { setBusy(false); }
  };
  const reload = async () => setItems(await listNotifications());
  const edit = items?.find((x) => x.id === editId) ?? null;
  const submitNew = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const form = e.currentTarget, data = new FormData(form);
    void run(async () => {
      await createNotification({ alias: String(data.get("alias") ?? ""), cooldown: Number(data.get("cooldown") ?? 0) * 1000, config: notificationConfig(data, channel) });
      await reload(); form.reset();
    }, t("通知渠道已保存；凭据不会再显示"));
  };
  return <>
    <Head title={t("通知")} desc={t("阈值消息会发到所有启用的渠道；每个渠道按“渠道 + 完整消息”各自冷却，某个渠道发送失败不影响策略。")} />
    <Note s={note} />
    <SGrp title={t("浏览器通知")}>
      <SItem label={t("系统通知")} desc={t("页面在前台时右下角提示买入成交并播放提示音；授权后，页面在后台时也会弹出系统通知")}>
        <span className={`pill ${perm === "granted" ? "ok" : perm === "denied" ? "warn" : ""}`} style={{ margin: 0 }}>{BROWSER_PERMISSION_LABELS[perm]}</span>
        {perm === "default" ? <button type="button" className="btn sm" onClick={() => void requestBrowserNotificationPermission().then(setPerm).catch(() => setPerm(browserNotificationPermission()))}>{t("申请权限")}</button> : null}
      </SItem>
    </SGrp>
    <SGrp title={t("通知渠道")} side={<small>{items?.length ?? 0}  {t("个")}</small>}>
      {items == null ? <div className="sys-empty">{t("正在读取…")}</div> : !items.length ? <div className="sys-empty">{t("还没有通知渠道，在下面添加")}</div> : (
        <table className="g"><thead><tr><th>{t("名称")}</th><th>{t("渠道")}</th><th className="r">{t("冷却")}</th><th>{t("状态")}</th><th className="r" /></tr></thead>
          <tbody>{items.map((x) => (
            <tr key={x.id} className={x.id === editId ? "selrow" : ""}>
              <td>{x.alias}</td><td>{CHANNEL_LABELS[x.channel]}</td><td className="r num">{x.cooldown / 1000}  {t("秒")}</td>
              <td><Tgl on={!x.disabled} onLabel={t("启用")} offLabel={t("已停用")} disabled={busy}
                onChange={(v) => void run(async () => { await updateNotification(x.id, { alias: x.alias, cooldown: x.cooldown, disabled: !v }); await reload(); })} /></td>
              <td className="r"><span className="sys-acts">
                <button type="button" className="btn ghost sm" disabled={busy} onClick={() => void run(() => testNotification({ target: { kind: "saved", id: x.id } }), t("测试通知已发送，请到对应渠道确认"))}>{t("测试")}</button>
                <button type="button" className="btn ghost sm" onClick={() => setEditId(x.id === editId ? null : x.id)}>{x.id === editId ? t("收起") : t("编辑")}</button>
                <button type="button" className="btn ghost sm danger" disabled={busy} onClick={() => ask({
                  title: t("删除通知渠道？"), ok: t("删除"), danger: true, body: t("删除“{0}”后不再向它发送通知。", [x.alias]),
                  onOk: () => void run(async () => { await deleteNotification(x.id); if (editId === x.id) setEditId(null); await reload(); }),
                })}>{t("删除")}</button></span></td>
            </tr>))}</tbody></table>)}
    </SGrp>
    {edit ? <EditNotification key={edit.id} item={edit} busy={busy} onSave={(req) => void run(async () => { await updateNotification(edit.id, req); await reload(); setEditId(null); }, t("通知设置已更新"))} /> : null}
    <form onSubmit={submitNew} autoComplete="off">
      <SGrp title={t("添加通知渠道")} side={<small>{t("保存前可以先发一条测试")}</small>}>
        <SItem label={t("名称")} desc={t("例如 值班群")}><div className="inp txt"><input name="alias" required spellCheck={false} /></div></SItem>
        <SItem label={t("渠道")}><div className="seg">{(Object.keys(CHANNEL_LABELS) as NotificationChannel[]).map((c) => (
          <button key={c} type="button" className={c === channel ? "on" : ""} onClick={() => setChannel(c)}>{CHANNEL_LABELS[c]}</button>))}</div></SItem>
        {channel === "lark" ? <SItem label={t("Webhook 地址")} desc={t("飞书群机器人的 Webhook，https 开头")}><div className="inp txt"><input name="webhookUrl" type="url" pattern="https://.*" required spellCheck={false} /></div></SItem> : null}
        {channel === "bark" ? <>
          <SItem label={t("推送地址")} desc={t("Bark App 里显示的推送 URL")}><div className="inp txt"><input name="pushUrl" type="url" required spellCheck={false} /></div></SItem>
          <SItem label={t("级别")}><select className="sys-sel" name="level" defaultValue="timeSensitive">{BARK_LEVELS.map((l) => <option key={l.value} value={l.value}>{l.label}</option>)}</select></SItem>
          <SItem label={t("声音")}><select className="sys-sel" name="sound" defaultValue="minuet">{BARK_SOUNDS.map((s) => <option key={s} value={s}>{s}</option>)}</select></SItem>
          <SItem label={t("音量")} desc="0–10"><div className="inp"><input name="volume" type="number" min="0" max="10" step="1" defaultValue="5" required /><span className="u" /></div></SItem>
          <SItem label={t("持续响铃")}><label className="check" style={{ margin: 0 }}><input name="call" type="checkbox" />{t("响铃直到查看")}</label></SItem>
        </> : null}
        {channel === "telegram" ? <>
          <SItem label="Bot Token"><div className="inp txt"><input name="botToken" type="password" autoComplete="new-password" required spellCheck={false} /></div></SItem>
          <SItem label="Chat ID" desc={t("-100… 或 @channel")}><div className="inp txt"><input name="chatId" required spellCheck={false} /></div></SItem>
          <SItem label={t("静默发送")}><label className="check" style={{ margin: 0 }}><input name="disableNotification" type="checkbox" />{t("不响铃")}</label></SItem>
        </> : null}
        <SItem label={t("冷却时间")} desc={t("同一条消息在这段时间内只发一次")}><div className="inp"><input name="cooldown" type="number" min="0" step="1" defaultValue="60" required /><span className="u">{t("秒")}</span></div></SItem>
        <SItem label="">
          <button type="button" className="btn sm" disabled={busy} onClick={(e) => {
            const form = e.currentTarget.form!;
            if (!form.reportValidity()) return;
            void run(() => testNotification({ target: { kind: "config", config: notificationConfig(new FormData(form), channel) } }), t("测试通知已发送，请到对应渠道确认"));
          }}>{t("发送测试")}</button>
          <button type="submit" className="btn primary sm" disabled={busy}>{busy ? t("正在处理…") : t("保存")}</button>
        </SItem>
      </SGrp>
    </form>
  </>;
}

/** 已保存渠道的凭据不回传，所以只能改名称、冷却与停用。 */
function EditNotification({ item, busy, onSave }: { item: NotificationView; busy: boolean; onSave: (r: { alias: string; cooldown: number; disabled: boolean }) => void }) {
  const [alias, setAlias] = useState(item.alias);
  const [cooldown, setCooldown] = useState(String(item.cooldown / 1000));
  return (
    <SGrp title={t("编辑：{0}", [item.alias])} side={<small>{t("渠道凭据已加密保存，不会回传，这里不能修改")}</small>}>
      <SItem label={t("名称")}><TextInp value={alias} onChange={setAlias} /></SItem>
      <SItem label={t("冷却时间")}><div className="inp"><input type="number" min="0" step="1" value={cooldown} onChange={(e) => setCooldown(e.target.value)} /><span className="u">{t("秒")}</span></div></SItem>
      <SItem label=""><button type="button" className="btn primary sm" disabled={busy || !alias.trim() || !(Number(cooldown) >= 0)}
        onClick={() => onSave({ alias: alias.trim(), cooldown: Math.round(Number(cooldown) * 1000), disabled: item.disabled })}>{t("保存")}</button></SItem>
    </SGrp>
  );
}

/* ---------- 访问令牌：给自动化（AI Agent）用的凭据，明文只在签发时显示一次 ---------- */
function Tokens({ ask }: { ask: Ask }) {
  const [items, setItems] = useState<AccessTokenView[] | null>(null);
  const [issued, setIssued] = useState<string | null>(null);
  const [alias, setAlias] = useState("");
  const [scopes, setScopes] = useState<AccessTokenScope[]>([]);
  const [cardIds, setCardIds] = useState("");
  const [symbolKeys, setSymbolKeys] = useState("");
  const canReadCards = scopes.includes("read:cards");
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
      {items == null ? <div className="sys-empty">{t("正在读取…")}</div> : !items.length ? <div className="sys-empty">{t("还没有签发过令牌")}</div> : (
        <table className="g"><thead><tr><th>{t("名称")}</th><th>{t("权限")}</th><th>{t("创建时间")}</th><th>{t("最近使用")}</th><th className="r" /></tr></thead>
          <tbody>{items.map((x) => (
            <tr key={x.id}>
              <td>{rename?.id === x.id ? <TextInp value={rename.alias} onChange={(v) => setRename({ id: x.id, alias: v })} autoFocus /> : x.alias}</td>
              <td>
                <AccessTokenScopeList scopes={x.scopes} />
                {[...(x.grants?.cardIds ?? []), ...(x.grants?.symbolKeys ?? [])].map((grant) => <div key={grant}><code>{grant}</code></div>)}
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
      {canReadEvents && <SItem label={t("品种键")} desc={t("格式为交易所:市场类型:品种，用逗号或空格分隔。")}>
        <TextInp aria-label={t("品种键")} value={symbolKeys} onChange={setSymbolKeys} disabled={busy} />
      </SItem>}
      <SItem label="">
        <button type="button" className="btn primary sm" disabled={busy || !alias.trim() || scopes.length === 0} onClick={() => void run(async () => {
          const grants = {
            cardIds: canReadCards ? grantList(cardIds) : [],
            symbolKeys: canReadEvents ? grantList(symbolKeys) : [],
          };
          const r = await issueAccessToken(alias.trim(), scopes, grants);
          setItems((cur) => [r.item, ...(cur ?? [])]); setIssued(r.token); setAlias(""); setScopes([]); setCardIds(""); setSymbolKeys("");
        })}>{t("签发")}</button></SItem>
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
