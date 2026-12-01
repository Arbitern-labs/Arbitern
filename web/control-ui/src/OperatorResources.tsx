import { useEffect, useState, type FormEvent } from "react";
import type {
  AccessTokenScope,
  AccessTokenView,
  BarkLevel,
  NotificationChannel,
  NotificationConfig,
  NotificationView,
} from "./api/contracts";
import { AccessTokenScopeList, AccessTokenScopeSelector } from "./accessTokenScopes";
import {
  createNotification,
  deleteNotification,
  issueAccessToken,
  listAccessTokens,
  listNotifications,
  renameAccessToken,
  revokeAccessToken,
  testNotification,
  updateNotification,
} from "./api/control-api";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import {
  browserNotificationPermission,
  requestBrowserNotificationPermission,
  type BrowserNotificationPermissionState,
} from "./buyFillNotifications";
import { t } from "./i18n";

export const CHANNEL_LABELS: Record<NotificationChannel, string> = {
  lark: t("飞书 / Lark"),
  bark: "Bark",
  telegram: "Telegram",
};

export const BARK_LEVELS: Array<{ value: BarkLevel; label: string }> = [
  { value: "active", label: t("主动") },
  { value: "timeSensitive", label: t("时效性") },
  { value: "critical", label: t("重要") },
  { value: "passive", label: t("静默") },
];

export const BARK_SOUNDS = [
  "alarm",
  "anticipate",
  "bell",
  "birdsong",
  "bloom",
  "calypso",
  "chime",
  "choo",
  "descent",
  "electronic",
  "fanfare",
  "glass",
  "gotosleep",
  "healthnotification",
  "horn",
  "ladder",
  "mailsent",
  "minuet",
  "multiwayinvitation",
  "newmail",
  "newsflash",
  "noir",
  "paymentsuccess",
  "shake",
  "sherwoodforest",
  "silence",
  "spell",
  "suspense",
  "telegraph",
  "tiptoes",
  "typewriters",
  "update",
] as const;

function message(reason: unknown, fallback: string): string {
  return reason instanceof Error ? reason.message : fallback;
}

export function notificationConfig(data: FormData, channel: NotificationChannel): NotificationConfig {
  if (channel === "lark") {
    return { channel, webhookUrl: String(data.get("webhookUrl") ?? "") };
  }
  if (channel === "bark") {
    return {
      channel,
      pushUrl: String(data.get("pushUrl") ?? ""),
      level: String(data.get("level") ?? "timeSensitive") as BarkLevel,
      sound: String(data.get("sound") ?? "minuet"),
      call: data.get("call") === "on",
      volume: Number(data.get("volume") ?? 5),
    };
  }
  return {
    channel,
    botToken: String(data.get("botToken") ?? ""),
    chatId: String(data.get("chatId") ?? ""),
    disableNotification: data.get("disableNotification") === "on",
  };
}

export const BROWSER_PERMISSION_LABELS: Record<BrowserNotificationPermissionState, string> = {
  default: t("未授权"),
  granted: t("已授权"),
  denied: t("已拒绝"),
  unsupported: t("不支持"),
  insecure: t("需要安全连接"),
};

function BrowserNotificationPermissionControl() {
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

  const disabled = busy || permission !== "default";
  const buttonLabel = permission === "default"
    ? busy ? t("正在申请…") : t("申请浏览器通知权限")
    : permission === "granted"
      ? t("浏览器通知已授权")
      : permission === "denied"
        ? t("浏览器通知已拒绝")
        : t("当前环境无法申请通知");

  return (
    <section className="browser-notification-permission">
      <div className="section-heading-row">
        <h4>{t("浏览器通知")}</h4>
        <span>{BROWSER_PERMISSION_LABELS[permission]}</span>
      </div>
      <p>{t("前台页面会在右下角提示买入成交并播放效果音；授权后，页面在后台时还会显示系统通知。")}</p>
      <Button variant="outline" size="sm" type="button" disabled={disabled} onClick={requestPermission}>
        {buttonLabel}
      </Button>
      {notice ? <p className="form-message" role="status">{notice}</p> : null}
    </section>
  );
}

export function NotificationsPanel() {
  const [items, setItems] = useState<NotificationView[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [channel, setChannel] = useState<NotificationChannel>("lark");
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    void listNotifications(controller.signal)
      .then((loaded) => {
        setItems(loaded);
        setError(null);
      })
      .catch((reason: unknown) => {
        if (!(reason instanceof DOMException && reason.name === "AbortError")) {
          setError(message(reason, t("通知渠道读取失败。")));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, []);

  const selected = items.find((item) => item.id === selectedId);
  const run = async (operation: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await operation();
    } catch (reason: unknown) {
      setError(message(reason, t("通知操作失败。")));
    } finally {
      setBusy(false);
    }
  };

  const submitNew = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = event.currentTarget;
    const data = new FormData(form);
    void run(async () => {
      await createNotification({
        alias: String(data.get("alias") ?? ""),
        cooldown: Number(data.get("cooldown") ?? 0),
        config: notificationConfig(data, channel),
      });
      setItems(await listNotifications());
      form.reset();
      setNotice(t("通知渠道已保存。凭据不会在列表接口中返回。"));
    });
  };

  const testNew = (form: HTMLFormElement) => {
    const data = new FormData(form);
    void run(async () => {
      await testNotification({
        target: { kind: "config", config: notificationConfig(data, channel) },
      });
      setNotice(t("测试通知已发送。请在目标渠道确认接收结果。"));
    });
  };

  if (selected) {
    return (
      <div className="operator-resource">
        <Button className="back-button" variant="ghost" size="sm" type="button" onClick={() => setSelectedId(null)}>
          
          {t("← 返回通知列表")}
        </Button>
        <form
          className="account-form"
          onSubmit={(event) => {
            event.preventDefault();
            const data = new FormData(event.currentTarget);
            void run(async () => {
              await updateNotification(selected.id, {
                alias: String(data.get("alias") ?? ""),
                disabled: data.get("disabled") === "on",
                cooldown: Number(data.get("cooldown") ?? 0),
              });
              setItems(await listNotifications());
              setNotice(t("通知设置已更新。"));
            });
          }}
        >
          <div className="section-heading-row">
            <h4>{selected.alias}</h4>
            <span>{CHANNEL_LABELS[selected.channel]}</span>
          </div>
          <fieldset disabled={busy}>
            <label><span>{t("名称")}</span><Input name="alias" defaultValue={selected.alias} required /></label>
            <label><span>{t("冷却时间（毫秒）")}</span><Input name="cooldown" type="number" min="0" step="1" defaultValue={selected.cooldown} required /></label>
            <label className="operator-checkbox">
              <input name="disabled" type="checkbox" defaultChecked={selected.disabled} />
              <span>{t("停用此通知渠道")}</span>
            </label>
            <p className="form-hint">{t("渠道凭据已保存且不会回传；为避免覆盖秘密，更新操作只允许修改名称、停用状态和冷却时间。")}</p>
            {error ? <div className="form-error" role="alert">{error}</div> : null}
            {notice ? <p className="form-message">{notice}</p> : null}
            <Button className="submit-button" size="sm" type="submit">{busy ? t("正在保存…") : t("保存通知设置")}</Button>
            <button
              className="compact-action setting-action"
              type="button"
              disabled={busy}
              onClick={() => void run(async () => {
                await testNotification({ target: { kind: "saved", id: selected.id } });
                setNotice(t("测试通知已发送。请在目标渠道确认接收结果。"));
              })}
            >
              
              {t("发送测试通知")}
            </button>
            <button
              className="danger-button"
              type="button"
              disabled={busy}
              onClick={() => {
                if (!window.confirm(t("删除通知“{0}”？", [selected.alias]))) return;
                void run(async () => {
                  await deleteNotification(selected.id);
                  setItems((current) => current.filter((item) => item.id !== selected.id));
                  setSelectedId(null);
                });
              }}
            >
              
              {t("删除通知")}
            </button>
          </fieldset>
        </form>
      </div>
    );
  }

  return (
    <div className="operator-resource">
      <p>{t("阈值消息可发送到所有启用渠道；每个渠道按“渠道 ID + 完整消息”独立冷却，单个渠道发送失败不会阻断策略。")}</p>
      <BrowserNotificationPermissionControl />
      <section>
        <div className="section-heading-row"><h4>{t("通知渠道")}</h4><span>{items.length}</span></div>
        {loading ? <p className="inline-state">{t("正在读取通知渠道…")}</p> : null}
        {!loading && items.length === 0 ? <p className="inline-state">{t("尚未添加通知渠道")}</p> : null}
        {items.length > 0 ? (
          <ul className="resource-list operator-resource-list">
            {items.map((item) => (
              <li key={item.id}>
                <button type="button" onClick={() => setSelectedId(item.id)}>
                  <span><strong>{item.alias}</strong><small>{CHANNEL_LABELS[item.channel]}  {t("· 冷却")} {item.cooldown} ms</small></span>
                  <output>{item.disabled ? t("已停用") : t("已启用")}</output>
                </button>
              </li>
            ))}
          </ul>
        ) : null}
      </section>
      <form className="account-form" onSubmit={submitNew} autoComplete="off">
        <div className="section-heading-row"><h4>{t("添加通知")}</h4><span>{t("保存前可测试")}</span></div>
        <fieldset disabled={busy}>
          <label><span>{t("名称")}</span><Input name="alias" placeholder={t("例如 值班群")} required /></label>
          <label>
            <span>{t("渠道")}</span>
            <NativeSelect value={channel} onChange={(event) => setChannel(event.target.value as NotificationChannel)}>
              {(Object.keys(CHANNEL_LABELS) as NotificationChannel[]).map((value) => (
                <option key={value} value={value}>{CHANNEL_LABELS[value]}</option>
              ))}
            </NativeSelect>
          </label>
          {channel === "lark" ? (
            <label><span>Webhook URL</span><Input name="webhookUrl" type="url" pattern="https://.*" spellCheck={false} required /></label>
          ) : null}
          {channel === "bark" ? (
            <>
              <label><span>{t("推送地址")}</span><Input name="pushUrl" type="url" spellCheck={false} required /></label>
              <div className="form-grid-2">
                <label><span>{t("级别")}</span><NativeSelect name="level" defaultValue="timeSensitive">{BARK_LEVELS.map((level) => <option key={level.value} value={level.value}>{level.label}</option>)}</NativeSelect></label>
                <label><span>{t("声音")}</span><NativeSelect name="sound" defaultValue="minuet">{BARK_SOUNDS.map((sound) => <option key={sound} value={sound}>{sound}</option>)}</NativeSelect></label>
              </div>
              <label><span>{t("音量（0-10）")}</span><Input name="volume" type="number" min="0" max="10" step="1" defaultValue="5" required /></label>
              <label className="operator-checkbox"><input name="call" type="checkbox" /><span>{t("持续响铃")}</span></label>
            </>
          ) : null}
          {channel === "telegram" ? (
            <>
              <label><span>Bot Token</span><Input name="botToken" type="password" autoComplete="new-password" spellCheck={false} required /></label>
              <label><span>Chat ID</span><Input name="chatId" placeholder={t("-100… 或 @channel")} spellCheck={false} required /></label>
              <label className="operator-checkbox"><input name="disableNotification" type="checkbox" /><span>{t("静默发送")}</span></label>
            </>
          ) : null}
          <label><span>{t("冷却时间（毫秒）")}</span><Input name="cooldown" type="number" min="0" step="1" defaultValue="60000" required /></label>
          {error ? <div className="form-error" role="alert">{error}</div> : null}
          {notice ? <p className="form-message">{notice}</p> : null}
          <div className="operator-actions">
            <button className="compact-action setting-action" type="button" disabled={busy} onClick={(event) => testNew(event.currentTarget.form!)}>{t("发送测试")}</button>
            <Button className="submit-button" size="sm" type="submit">{busy ? t("正在处理…") : t("保存通知")}</Button>
          </div>
        </fieldset>
      </form>
    </div>
  );
}

export function AccessTokensPanel() {
  const [items, setItems] = useState<AccessTokenView[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [issuedToken, setIssuedToken] = useState<string | null>(null);
  const [scopes, setScopes] = useState<AccessTokenScope[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    void listAccessTokens(controller.signal)
      .then((loaded) => {
        setItems(loaded);
        setError(null);
      })
      .catch((reason: unknown) => {
        if (!(reason instanceof DOMException && reason.name === "AbortError")) {
          setError(message(reason, t("访问令牌读取失败。")));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, []);

  const selected = items.find((item) => item.id === selectedId);
  const run = async (operation: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await operation();
    } catch (reason: unknown) {
      setError(message(reason, t("访问令牌操作失败。")));
    } finally {
      setBusy(false);
    }
  };

  if (selected) {
    return (
      <div className="operator-resource">
        <Button className="back-button" variant="ghost" size="sm" type="button" onClick={() => setSelectedId(null)}>{t("← 返回令牌列表")}</Button>
        <form
          className="account-form"
          onSubmit={(event) => {
            event.preventDefault();
            const alias = String(new FormData(event.currentTarget).get("alias") ?? "");
            void run(async () => {
              await renameAccessToken(selected.id, alias);
              setItems((current) => current.map((item) => item.id === selected.id ? { ...item, alias } : item));
              setNotice(t("令牌名称已更新。"));
            });
          }}
        >
          <div className="section-heading-row"><h4>{selected.alias}</h4><span>arbitern_…</span></div>
          <fieldset disabled={busy}>
            <label><span>{t("名称")}</span><Input name="alias" defaultValue={selected.alias} required /></label>
            <dl className="detail-list">
              <div><dt>{t("权限")}</dt><dd><AccessTokenScopeList scopes={selected.scopes} /></dd></div>
              <div><dt>{t("创建时间")}</dt><dd>{formatMilliseconds(selected.createdAt)}</dd></div>
              <div><dt>{t("最近使用")}</dt><dd>{selected.lastUsedAt === null ? t("尚未使用") : formatMilliseconds(selected.lastUsedAt)}</dd></div>
            </dl>
            {error ? <div className="form-error" role="alert">{error}</div> : null}
            {notice ? <p className="form-message">{notice}</p> : null}
            <Button className="submit-button" size="sm" type="submit">{busy ? t("正在保存…") : t("保存名称")}</Button>
            <button
              className="danger-button"
              type="button"
              disabled={busy}
              onClick={() => {
                if (!window.confirm(t("撤销令牌“{0}”？撤销后无法恢复。", [selected.alias]))) return;
                void run(async () => {
                  await revokeAccessToken(selected.id);
                  setItems((current) => current.filter((item) => item.id !== selected.id));
                  setSelectedId(null);
                });
              }}
            >
              
              {t("撤销令牌")}
            </button>
          </fieldset>
        </form>
      </div>
    );
  }

  return (
    <div className="operator-resource">
      <p>{t("访问令牌预留给未来的只读 Core API；该 API 尚未启用。令牌以 arbitern_ 开头，明文只在签发时显示一次，服务端只保存摘要。")}</p>
      {issuedToken ? (
        <div className="token-reveal" role="status">
          <strong>{t("立即复制并妥善保存")}</strong>
          <code>{issuedToken}</code>
          <div className="operator-actions">
            <button type="button" className="compact-action setting-action" onClick={() => void navigator.clipboard.writeText(issuedToken)}>{t("复制令牌")}</button>
            <button type="button" className="compact-action setting-action" onClick={() => setIssuedToken(null)}>{t("我已保存")}</button>
          </div>
        </div>
      ) : null}
      <section>
        <div className="section-heading-row"><h4>{t("已签发令牌")}</h4><span>{items.length}</span></div>
        {loading ? <p className="inline-state">{t("正在读取访问令牌…")}</p> : null}
        {!loading && items.length === 0 ? <p className="inline-state">{t("尚未签发访问令牌")}</p> : null}
        {items.length > 0 ? (
          <ul className="resource-list operator-resource-list">
            {items.map((item) => (
              <li key={item.id}>
                <button type="button" onClick={() => setSelectedId(item.id)}>
                  <span><strong>{item.alias}</strong><small>{t("创建于")} {formatMilliseconds(item.createdAt)}</small><AccessTokenScopeList scopes={item.scopes} /></span>
                  <output>{item.lastUsedAt === null ? t("未使用") : t("已使用")}</output>
                </button>
              </li>
            ))}
          </ul>
        ) : null}
      </section>
      <form
        className="account-form"
        onSubmit={(event) => {
          event.preventDefault();
          const form = event.currentTarget;
          const alias = String(new FormData(form).get("alias") ?? "");
          if (scopes.length === 0) {
            setError(t("至少选择一项。"));
            return;
          }
          void run(async () => {
            const issued = await issueAccessToken(alias, scopes);
            setItems((current) => [issued.item, ...current]);
            setIssuedToken(issued.token);
            setScopes([]);
            form.reset();
          });
        }}
        autoComplete="off"
      >
        <div className="section-heading-row"><h4>{t("签发令牌")}</h4><span>{t("明文仅显示一次")}</span></div>
        <fieldset disabled={busy}>
          <label><span>{t("名称")}</span><Input name="alias" placeholder={t("例如 Agent 主机")} required /></label>
          <div className="account-form__field"><span>{t("权限")}</span><AccessTokenScopeSelector scopes={scopes} onChange={setScopes} disabled={busy} /></div>
          <p className="form-hint">{t("至少选择一项。")}</p>
          {error ? <div className="form-error" role="alert">{error}</div> : null}
          {notice ? <p className="form-message">{notice}</p> : null}
          <Button className="submit-button" size="sm" type="submit" disabled={scopes.length === 0}>{busy ? t("正在签发…") : t("签发访问令牌")}</Button>
        </fieldset>
      </form>
      <p className="detail-notice">{t("PWA 固定通过本机 loopback 控制面直接访问，当前控制面不以访问令牌恢复浏览器认证门禁。")}</p>
    </div>
  );
}

export function formatMilliseconds(value: number): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? String(value) : date.toLocaleString("zh-CN", { hour12: false });
}
