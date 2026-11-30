//! Cloudflare Access 后方控制台的可选 TOTP 引导与验证界面。
//!
//! 未绑定 TOTP 时可以直接沿用 Cloudflare Access 进入控制台；绑定后，Session、TOTP
//! Secret 和 CSRF 校验均由后端完成，PWA 不保存长期凭据。

import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { Input, Skeleton, type InputProps } from "antd";
import {
  confirmSetup,
  loadAuthSession,
  loadSetupStatus,
  loginConsole,
  setupConsole,
  type TotpEnrollment,
} from "./api/control-api";
import { t } from "./i18n";

type GateMode = "loading" | "offer" | "enroll" | "login" | "ready";

export function AuthGate({ children }: { children: ReactNode }) {
  const [mode, setMode] = useState<GateMode>("loading");
  const [error, setError] = useState<string | null>(null);
  const [totpCode, setTotpCode] = useState("");
  const [enrollment, setEnrollment] = useState<TotpEnrollment | null>(null);

  useEffect(() => {
    let active = true;
    void loadSetupStatus()
      .then((status) => {
        if (!active) return;
        if (!status.auth_required) {
          setMode("ready");
          return;
        }
        if (!status.totp_enabled) {
          setMode("offer");
          return;
        }
        return loadAuthSession()
          .then(() => {
            if (active) setMode("ready");
          })
          .catch(() => {
            if (active) setMode("login");
          });
      })
      .catch((cause: unknown) => {
        if (!active) return;
        setError(errorMessage(cause));
        setMode("loading");
      });
    return () => {
      active = false;
    };
  }, []);

  if (mode === "ready") return <>{children}</>;
  if (mode === "loading") {
    return (
      <AuthPanel title={t("正在检查访问状态")} error={error}>
        <Skeleton active paragraph={{ rows: 2 }} />
      </AuthPanel>
    );
  }
  if (mode === "offer") {
    return (
      <AuthPanel title={t("增强账户安全")} error={error}>
        <p>{t("Cloudflare Access 已完成身份验证。TOTP 是可选的第二道验证，可以现在绑定，也可以稍后在设置中完成。")}</p>
        <p className="auth-gate__trust"><span aria-hidden="true">✓</span>  {t("身份准入由 Cloudflare Zero Trust 管理")}</p>
        <div className="auth-gate__actions">
          <Submit onClick={() => void handleBeginSetup()}>{t("现在绑定")}</Submit>
          <button className="auth-gate__secondary" type="button" onClick={() => setMode("ready")}>{t("稍后设置")}</button>
        </div>
      </AuthPanel>
    );
  }
  if (mode === "login") {
    return (
      <AuthPanel title={t("TOTP 验证")} error={error}>
        <p>{t("账户身份已由 Cloudflare Access 验证。请输入验证器中的 6 位动态验证码。")}</p>
        <form onSubmit={(event) => void handleLogin(event)}>
          <Field label={t("动态验证码")} value={totpCode} onChange={setTotpCode} inputMode="numeric" autoComplete="one-time-code" maxLength={6} autoFocus />
          <Submit>{t("验证并进入")}</Submit>
        </form>
      </AuthPanel>
    );
  }
  return (
    <AuthPanel title={t("绑定 TOTP 验证器")} error={error}>
      <p>{t("在 Google Authenticator 或其他 TOTP 验证器中打开下方地址；不支持直接打开时，可手动输入密钥。")}</p>
      <a className="auth-gate__uri" href={enrollment?.otpauth_uri}>{t("在验证器中打开")}</a>
      <div className="auth-gate__secret">
        <span>{t("手动输入密钥")}</span>
        <code>{enrollment?.secret}</code>
      </div>
      <form onSubmit={(event) => void handleConfirm(event)}>
        <Field label={t("动态验证码")} value={totpCode} onChange={setTotpCode} inputMode="numeric" autoComplete="one-time-code" maxLength={6} autoFocus />
        <Submit>{t("确认绑定并进入")}</Submit>
      </form>
      <button className="auth-gate__secondary" type="button" onClick={() => setMode("ready")}>{t("稍后设置")}</button>
    </AuthPanel>
  );

  async function handleBeginSetup() {
    setError(null);
    try {
      setEnrollment(await setupConsole());
      setTotpCode("");
      setMode("enroll");
    } catch (cause) {
      setError(errorMessage(cause));
    }
  }

  async function handleConfirm(event: FormEvent) {
    event.preventDefault();
    setError(null);
    try {
      await confirmSetup(totpCode);
      setMode("ready");
    } catch (cause) {
      setError(errorMessage(cause));
    }
  }

  async function handleLogin(event: FormEvent) {
    event.preventDefault();
    setError(null);
    try {
      await loginConsole(totpCode);
      setMode("ready");
    } catch (cause) {
      setError(errorMessage(cause));
    }
  }
}

function AuthPanel({ title, error, children }: { title: string; error?: string | null; children: ReactNode }) {
  return (
    <main className="auth-gate">
      <div className="auth-gate__panel">
        <header className="auth-gate__brand">
          <span className="logo-mark" aria-hidden="true" />
          <span>
            <strong className="brand-wordmark">Arbitern</strong>
            <small>{title}</small>
          </span>
        </header>
        {error ? <div className="auth-gate__error" role="alert">{error}</div> : null}
        <div className="auth-gate__content">{children}</div>
      </div>
    </main>
  );
}

function Field({
  label,
  value,
  onChange,
  type = "text",
  ...props
}: Omit<InputProps, "value" | "onChange"> & {
  label: string;
  value: string;
  onChange: (value: string) => void;
}) {
  return (
    <label className="auth-gate__field">
      <span>{label}</span>
      <Input {...props} type={type} value={value} onChange={(event) => onChange(event.target.value.replace(/\D/g, ""))} required />
    </label>
  );
}

function Submit({ children, onClick }: { children: ReactNode; onClick?: () => void }) {
  return (
    <button className="submit-button auth-gate__submit" type={onClick ? "button" : "submit"} onClick={onClick}>
      {children}
    </button>
  );
}

function errorMessage(cause: unknown): string {
  return cause instanceof Error ? cause.message : t("请求失败，请稍后重试。");
}
