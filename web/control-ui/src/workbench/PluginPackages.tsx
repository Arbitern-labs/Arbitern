import { useEffect, useState } from "react";
import {
  deletePluginPackage, listPluginPackages, reinstallPluginPackage, updatePluginPackage, uploadPluginPackage,
} from "../api/control-api";
import type { PluginPackageView, PluginPermissions, PluginSettingDefinition } from "../api/contracts";
import { isAbort, message } from "../hedgingModel";
import { t } from "../i18n";
import { refreshPluginRegistry } from "./PluginHost";
import { SGrp, SItem, Tgl } from "./settingsKit";
import { Sk, SkGroup, SkRows } from "../ui/Skeleton";

type Status = { text: string; bad: boolean } | null;

const lines = (values: string[]) => values.join("\n");
const parseLines = (value: string) => [...new Set(value.split(/[\n,]/).map((item) => item.trim()).filter(Boolean))];

function permissionDraft(value: PluginPermissions) {
  return {
    net: lines(value.net),
    scopes: lines(value.core.scopes),
    cardIds: lines(value.core.grants.cardIds),
    symbolKeys: lines(value.core.grants.symbolKeys),
    commandCardIds: lines(value.core.grants.commandCardIds),
  };
}

function permissionValue(value: ReturnType<typeof permissionDraft>): PluginPermissions {
  return {
    net: parseLines(value.net),
    core: {
      scopes: parseLines(value.scopes),
      grants: {
        cardIds: parseLines(value.cardIds),
        symbolKeys: parseLines(value.symbolKeys),
        commandCardIds: parseLines(value.commandCardIds),
      },
    },
  };
}

function settingInputValue(value: unknown, definition: PluginSettingDefinition) {
  if (value == null) return "";
  if (definition.type === "boolean") return Boolean(value) ? "true" : "false";
  return String(value);
}

function PluginPackageEditor({ item, busy, onSave }: {
  item: PluginPackageView;
  busy: boolean;
  onSave: (approval: PluginPermissions, settings: Record<string, unknown>) => void;
}) {
  const [approval, setApproval] = useState(() => permissionDraft(item.effectivePermissions));
  const [settings, setSettings] = useState<Record<string, unknown>>(() => ({ ...item.settings }));
  const requested = permissionDraft(item.permissions);
  const definitions = Object.entries(item.settingsSchema);
  const source = item.networkUrlSetting ? settings[item.networkUrlSetting] : undefined;
  let sourceAddress = "";
  if (typeof source === "string" && source) {
    try {
      const url = new URL(source);
      if (url.protocol === "http:" || url.protocol === "https:") {
        sourceAddress = `${url.hostname}:${url.port || (url.protocol === "https:" ? "443" : "80")}`;
      }
    } catch { /* Core validates the setting on save. */ }
  }
  const save = () => {
    const next: Record<string, unknown> = {};
    for (const [key, definition] of definitions) {
      const value = settings[key];
      // Secret settings are write-only. An empty control means “keep the
      // existing value”, while non-secret empty values are omitted.
      if (value === undefined || (definition.secret && value === "")) continue;
      next[key] = definition.type === "number" && value === "" ? null : value;
    }
    onSave(permissionValue(approval), next);
  };
  return <div className="plugin-editor" style={{ borderTop: "1px solid var(--line)", padding: "12px 16px" }}>
    <SGrp title={t("插件授权")}>
      {(["net", "scopes", "cardIds", "symbolKeys", "commandCardIds"] as const).map((key) => {
        const label = key === "net" ? t("网络地址") : key === "scopes" ? t("Core 权限范围")
          : key === "cardIds" ? t("卡片授权") : key === "symbolKeys" ? t("品种授权") : t("命令卡授权");
        return <SItem key={key} label={label} desc={(key === "net" && sourceAddress) || requested[key] || t("插件未申请此权限")}>
          <textarea className="plugin-textarea" aria-label={label} disabled={busy} value={approval[key]} rows={key === "net" ? 2 : 3}
            onChange={(event) => setApproval((current) => ({ ...current, [key]: event.target.value }))} />
        </SItem>;
      })}
    </SGrp>
    {definitions.length ? <SGrp title={t("插件设置")}>
      {definitions.map(([key, definition]) => {
        const value = settingInputValue(settings[key], definition);
        const label = definition.required ? `${key} *` : key;
        if (definition.type === "boolean") return <SItem key={key} label={label} desc={definition.secret ? t("敏感设置不会回显") : undefined}>
          <Tgl on={value === "true"} onLabel={t("启用")} offLabel={t("停用")} disabled={busy}
            onChange={(enabled) => setSettings((current) => ({ ...current, [key]: enabled }))} />
        </SItem>;
        return <SItem key={key} label={label} desc={definition.secret ? t("敏感设置不会回显；留空保持原值") : undefined}>
          <div className="inp txt"><input type={definition.secret ? "password" : definition.type === "number" ? "number" : "text"}
            aria-label={key} value={value} placeholder={definition.secret ? t("留空保持原值") : undefined} disabled={busy}
            onChange={(event) => {
              const raw = event.target.value;
              setSettings((current) => ({ ...current, [key]: definition.type === "number" && raw !== "" ? Number(raw) : raw }));
            }} /></div>
        </SItem>;
      })}
    </SGrp> : null}
    <div className="sfoot" style={{ margin: "0 -1px -1px" }}>
      <span className="rstate">{t("授权和设置修改后会重启这个插件")}</span>
      <button type="button" className="btn primary sm" disabled={busy} onClick={save}>{busy ? t("正在保存…") : t("保存")}</button>
    </div>
  </div>;
}

function pluginStatusLabel(status: string) {
  switch (status) {
    case "disabled": return "停用";
    case "available": return "可安装";
    case "waiting-config": return "待配置";
    case "starting": return "启动中";
    case "ready": return "就绪";
    case "backoff": return "重试等待";
    default: return status;
  }
}

/** Workbench management surface for installed plugin packages. Runtime
 * registry refresh is signalled after every mutation so open navigation and
 * the sandbox host see the same package state without a full page reload. */
export function PluginPackages({ ask }: { ask: (request: { title: string; body: string; ok: string; danger?: boolean; onOk: () => void }) => void }) {
  const [items, setItems] = useState<PluginPackageView[] | null>(null);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [status, setStatus] = useState<Status>(null);
  const [reload, setReload] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    const load = () => void listPluginPackages(controller.signal).then(setItems).catch((error: unknown) => {
      if (!isAbort(error)) setStatus({ text: message(error, t("插件列表读取失败")), bad: true });
    });
    load();
    const timer = window.setInterval(load, 3000);
    return () => { window.clearInterval(timer); controller.abort(); };
  }, [reload]);
  const refresh = () => { refreshPluginRegistry(); setReload((value) => value + 1); };
  const run = async (id: string, work: () => Promise<unknown>, ok?: string) => {
    setBusy(id); setStatus(null);
    try { await work(); refresh(); if (ok) setStatus({ text: ok, bad: false }); }
    catch (error: unknown) { setStatus({ text: message(error, t("插件操作失败")), bad: true }); }
    finally { setBusy(null); }
  };
  const upload = (file: File | undefined) => {
    if (!file) return;
    void run("__upload__", () => uploadPluginPackage(file), t("插件已上传"));
  };
  const edit = items?.find((item) => item.id === expanded) ?? null;
  return <>
    <div className="shead"><div><h2>{t("插件")}</h2><p>{t("管理已安装插件、授权和运行设置。插件面板在隔离沙箱中运行。")}</p></div>
      <label className="btn primary sm" style={{ cursor: busy ? "wait" : "pointer" }}>{t("上传 ZIP")}
        <input type="file" accept=".zip,application/zip" hidden disabled={busy !== null} onChange={(event) => { upload(event.target.files?.[0]); event.currentTarget.value = ""; }} />
      </label>
    </div>
    {status ? <div className={`pnote ${status.bad ? "warn" : ""}`} role={status.bad ? "alert" : "status"}>{status.text}</div> : null}
    <SGrp title={t("已安装插件")} side={<small>{items?.length ?? 0} {t("个")}</small>}>
      {items == null ? <SkRows rows={3} cols={[30, 16, 34]} label={t("正在读取插件")} /> : !items.length ? <div className="sys-empty">{t("还没有插件")}</div> : (
        <table className="g"><thead><tr><th>{t("插件")}</th><th>{t("来源")}</th><th>{t("状态")}</th><th>{t("启用")}</th><th className="r" /></tr></thead>
          <tbody>{items.map((item) => <tr key={item.id} className={expanded === item.id ? "selrow" : ""}>
            <td><b>{item.title}</b><div className="s2 num">{item.id} · v{item.version}</div>{item.description ? <div className="s2">{item.description}</div> : null}</td>
            <td><span className="pill" style={{ margin: 0 }}>{item.source}</span></td>
            <td>{t(pluginStatusLabel(item.status))}</td>
            <td>{item.status === "available" ? <span className="mute">—</span> : <Tgl on={item.enabled} onLabel={t("启用")} offLabel={t("停用")} disabled={busy !== null}
              onChange={(enabled) => void run(item.id, () => updatePluginPackage(item.id, enabled
                ? { enabled, approval: item.effectivePermissions }
                : { enabled }), enabled ? t("插件已启用") : t("插件已停用"))} />}</td>
            <td className="r"><span className="sys-acts">
              {item.status === "available" ? <button type="button" className="btn ghost sm" disabled={busy !== null}
                onClick={() => void run(item.id, () => reinstallPluginPackage(item.id), t("插件已重装"))}>{t("重装")}</button> : <>
                <button type="button" className="btn ghost sm" disabled={busy !== null} onClick={() => setExpanded(expanded === item.id ? null : item.id)}>{expanded === item.id ? t("收起") : t("授权与设置")}</button>
                {item.source === "bundled" ? <button type="button" className="btn ghost sm" disabled={busy !== null} onClick={() => void run(item.id, () => reinstallPluginPackage(item.id), t("插件已重装"))}>{t("重装")}</button> : null}
                <button type="button" className="btn ghost sm danger" disabled={busy !== null} onClick={() => ask({
                  title: t("删除插件？"), body: t("删除“{0}”后会撤销其运行身份并移除插件文件。", [item.title]), ok: t("删除"), danger: true,
                  onOk: () => void run(item.id, async () => { await deletePluginPackage(item.id); setExpanded(null); }, t("插件已删除")),
                })}>{t("删除")}</button>
              </>}
            </span></td>
          </tr>)}</tbody></table>)}
      {edit ? <PluginPackageEditor key={`${edit.id}:${reload}`} item={edit} busy={busy === edit.id} onSave={(approval, settings) => void run(edit.id, () => updatePluginPackage(edit.id, { approval, settings }), t("插件设置已保存"))} /> : null}
    </SGrp>
  </>;
}
