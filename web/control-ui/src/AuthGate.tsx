//! 控制台首次 TOTP 绑定及会话验证。独立模式使用初始化码执行强制绑定。
//! 验证由后端完成，浏览器仅在绑定过程中展示临时密钥。

import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { Input, QRCode, type InputProps } from "antd";
import {
  confirmSetup,
  ControlApiError,
  loadAuthSession,
  loadSetupStatus,
  loginConsole,
  setupConsole,
  type TotpEnrollment,
} from "./api/control-api";
import { t } from "./i18n";
import { SHELL_SKELETON_HTML } from "./ui/shellSkeletonHtml";

type GateMode = "loading" | "setup-code" | "offer" | "enroll" | "login" | "ready";

export function AuthGate({ children }: { children: ReactNode }) {
  const [mode, setMode] = useState<GateMode>("loading");
  const [standalone, setStandalone] = useState(false);
  const [setupCode, setSetupCode] = useState("");
  const [justEnrolled, setJustEnrolled] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [totpCode, setTotpCode] = useState("");
  const [enrollment, setEnrollment] = useState<TotpEnrollment | null>(null);

  useEffect(() => {
    let active = true;
    void loadSetupStatus()
      .then((status) => {
        if (!active) return;
        setStandalone(status.standalone);
        if (!status.auth_required) {
          setMode("ready");
          return;
        }
        if (!status.totp_enabled) {
          setMode(status.standalone ? "setup-code" : "offer");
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
    // 访问检查期间沿用启动骨架（控制台轮廓）；只有连不上时才显示错误。
    if (!error) return <div style={{ display: "contents" }} dangerouslySetInnerHTML={{ __html: SHELL_SKELETON_HTML }} />;
    return <AuthPanel title={t("无法连接控制台")} error={error}>{null}</AuthPanel>;
  }
  if (mode === "setup-code") {
    return (
      <AuthPanel title={t("初始化控制台")} error={error}>
        <p>{t("请输入安装时显示的初始化码。")}</p>
        <form onSubmit={(event) => { event.preventDefault(); void handleBeginSetup(); }}>
          <label className="auth-gate__field">
            <span>{t("初始化码")}</span>
            <Input value={setupCode} onChange={(event) => setSetupCode(event.target.value)}
              placeholder="XXXX-XXXX" autoComplete="off" spellCheck={false} autoFocus required />
          </label>
          <Submit disabled={busy}>{t("继续绑定")}</Submit>
        </form>
      </AuthPanel>
    );
  }
  if (mode === "offer") {
    return (
      <AuthPanel title={t("增强账户安全")} error={error}>
        <p>{t("Cloudflare Access 已完成身份验证。TOTP 是可选的第二道验证，可以现在绑定，也可以稍后在设置中完成。")}</p>
        <p className="auth-gate__trust"><span aria-hidden="true">✓</span>  {t("身份准入由 Cloudflare Zero Trust 管理")}</p>
        <div className="auth-gate__actions">
          <Submit disabled={busy} onClick={() => void handleBeginSetup()}>{t("现在绑定")}</Submit>
          <button className="auth-gate__secondary" type="button" onClick={() => setMode("ready")}>{t("稍后设置")}</button>
        </div>
      </AuthPanel>
    );
  }
  if (mode === "login") {
    return (
      <AuthPanel title={t("TOTP 验证")} error={error}>
        <p>{standalone ? t("请输入验证器中的 6 位动态验证码。") : t("账户身份已由 Cloudflare Access 验证。请输入验证器中的 6 位动态验证码。")}</p>
        {justEnrolled ? <p role="status">{t("绑定成功。请等待验证器显示下一组验证码后登录。")}</p> : null}
        <form onSubmit={(event) => void handleLogin(event)}>
          <Field label={t("动态验证码")} value={totpCode} onChange={setTotpCode} inputMode="numeric" autoComplete="one-time-code" maxLength={6} autoFocus />
          <Submit disabled={busy}>{t("验证并进入")}</Submit>
        </form>
      </AuthPanel>
    );
  }
  return (
    <AuthPanel title={t("绑定 TOTP 验证器")} error={error}>
      {standalone && enrollment ? (
        <>
          <p>{t("用 TOTP 验证器扫描二维码，再输入显示的 6 位动态验证码。")}</p>
          <QRCode value={enrollment.otpauth_uri} color="#000" bgColor="#fff" marginSize={4} />
        </>
      ) : <p>{t("在 Google Authenticator 或其他 TOTP 验证器中打开下方地址；不支持直接打开时，可手动输入密钥。")}</p>}
      <a className="auth-gate__uri" href={enrollment?.otpauth_uri}>{t("在验证器中打开")}</a>
      <div className="auth-gate__secret">
        <span>{t("手动输入密钥")}</span>
        <code>{enrollment?.secret}</code>
      </div>
      <form onSubmit={(event) => void handleConfirm(event)}>
        <Field label={t("动态验证码")} value={totpCode} onChange={setTotpCode} inputMode="numeric" autoComplete="one-time-code" maxLength={6} autoFocus />
        <Submit disabled={busy}>{standalone ? t("确认绑定") : t("确认绑定并进入")}</Submit>
      </form>
      {!standalone ? <button className="auth-gate__secondary" type="button" onClick={() => setMode("ready")}>{t("稍后设置")}</button> : null}
    </AuthPanel>
  );

  async function handleBeginSetup() {
    setBusy(true);
    setError(null);
    try {
      setEnrollment(await setupConsole(standalone ? setupCode : undefined));
      setTotpCode("");
      setMode("enroll");
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  async function handleConfirm(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await confirmSetup(totpCode, standalone ? setupCode : undefined);
      setSetupCode("");
      setEnrollment(null);
      setTotpCode("");
      setJustEnrolled(standalone);
      setMode(standalone ? "login" : "ready");
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  async function handleLogin(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await loginConsole(totpCode);
      setMode("ready");
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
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

function Submit({ children, disabled, onClick }: { children: ReactNode; disabled: boolean; onClick?: () => void }) {
  return (
    <button className="submit-button auth-gate__submit" type={onClick ? "button" : "submit"} onClick={onClick} disabled={disabled}>
      {children}
    </button>
  );
}

function errorMessage(cause: unknown): string {
  if (cause instanceof ControlApiError) {
    if (cause.code === "invalid_setup_code") return t("初始化码无效。");
    if (cause.code === "too_many_attempts") return t("验证尝试过多，请稍后重试。");
    if (cause.code === "invalid_totp_code") return t("验证器验证码无效。");
  }
  return cause instanceof Error ? cause.message : t("请求失败，请稍后重试。");
}
