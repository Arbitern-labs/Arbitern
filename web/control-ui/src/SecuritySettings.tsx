//! 控制台 TOTP 设置。独立模式展示绑定状态，默认模式提供绑定和移除操作。

import { useEffect, useState, type FormEvent } from "react";
import {
  confirmSetup,
  disableTotp,
  loadSetupStatus,
  setupConsole,
  type SetupStatus,
  type TotpEnrollment,
} from "./api/control-api";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { t } from "./i18n";

export function SecuritySettings() {
  const [status, setStatus] = useState<SetupStatus | null>(null);
  const [enrollment, setEnrollment] = useState<TotpEnrollment | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    void loadSetupStatus()
      .then((current) => {
        if (active) setStatus(current);
      })
      .catch((cause: unknown) => {
        if (active) setError(errorMessage(cause));
      });
    return () => {
      active = false;
    };
  }, []);

  const beginEnrollment = async () => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      setEnrollment(await setupConsole());
      setCode("");
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  const confirmEnrollment = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await confirmSetup(code);
      setStatus((current) => current ? { ...current, totp_enabled: true } : current);
      setEnrollment(null);
      setCode("");
      setNotice(t("TOTP 已启用，之后进入控制台需要输入动态验证码。"));
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  const removeEnrollment = async () => {
    if (!window.confirm(t("移除 TOTP 后将只使用 Cloudflare Zero Trust 保护，确定继续？"))) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await disableTotp();
      setStatus((current) => current ? { ...current, totp_enabled: false } : current);
      setEnrollment(null);
      setCode("");
      setNotice(t("TOTP 已移除，当前仅使用 Cloudflare Zero Trust 保护。"));
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  if (status?.standalone) {
    return (
      <section className="totp-settings">
        <p>{t("独立模式必须使用 TOTP。")}</p>
        <div className="totp-settings__status">
          <span>{t("当前保护")}</span>
          <strong>{status.totp_enabled ? t("TOTP 已绑定") : t("TOTP 未绑定")}</strong>
        </div>
      </section>
    );
  }

  return (
    <section className="totp-settings">
      <p>{t("Cloudflare Zero Trust 是默认身份边界。TOTP 只是可选的第二道验证，不绑定也能正常使用控制台。")}</p>
      <div className="totp-settings__status">
        <span>{t("当前保护")}</span>
        <strong>{status?.totp_enabled ? "Zero Trust + TOTP" : "Cloudflare Zero Trust"}</strong>
      </div>

      {!status ? <p className="inline-state">{t("正在读取安全设置…")}</p> : null}
      {status && !status.auth_required ? (
        <p className="detail-notice">{t("当前运行环境未启用应用内 TOTP 功能。")}</p>
      ) : null}
      {status?.auth_required && status.totp_enabled ? (
        <Button variant="destructive" size="sm" type="button" disabled={busy} onClick={() => void removeEnrollment()}>
          {busy ? t("正在移除…") : t("移除 TOTP")}
        </Button>
      ) : null}
      {status?.auth_required && !status.totp_enabled && !enrollment ? (
        <Button variant="outline" size="sm" type="button" disabled={busy} onClick={() => void beginEnrollment()}>
          {busy ? t("正在生成…") : t("绑定 TOTP 验证器")}
        </Button>
      ) : null}

      {enrollment ? (
        <div className="totp-settings__enrollment">
          <a className="auth-gate__uri" href={enrollment.otpauth_uri}>{t("在验证器中打开")}</a>
          <div className="auth-gate__secret">
            <span>{t("手动输入密钥")}</span>
            <code>{enrollment.secret}</code>
          </div>
          <form onSubmit={(event) => void confirmEnrollment(event)}>
            <label>
              <span>{t("动态验证码")}</span>
              <Input
                value={code}
                inputMode="numeric"
                autoComplete="one-time-code"
                maxLength={6}
                onChange={(event) => setCode(event.target.value.replace(/\D/g, ""))}
                required
              />
            </label>
            <div className="totp-settings__actions">
              <Button type="submit" size="sm" disabled={busy || code.length !== 6}>
                {busy ? t("正在确认…") : t("确认绑定")}
              </Button>
              <Button variant="ghost" type="button" size="sm" disabled={busy} onClick={() => setEnrollment(null)}>
                
                {t("取消")}
              </Button>
            </div>
          </form>
        </div>
      ) : null}

      {error ? <p className="form-message form-message--error" role="alert">{error}</p> : null}
      {notice ? <p className="form-message" role="status">{notice}</p> : null}
    </section>
  );
}

function errorMessage(cause: unknown): string {
  return cause instanceof Error ? cause.message : t("安全设置请求失败，请稍后重试。");
}
