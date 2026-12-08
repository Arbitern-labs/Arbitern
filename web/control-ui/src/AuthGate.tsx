//! 控制台首次 TOTP 绑定及会话验证。独立模式使用初始化码执行强制绑定。
//! 验证由后端完成，浏览器仅在绑定过程中展示临时密钥。

import { useEffect, useState, type ReactNode } from "react";
import { Input, QRCode } from "antd";
import { AuthShell, PrimaryButton, SecondaryButton, SecretKey } from "./auth/AuthShell";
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
  /** 验证码被拒的次数：变化时输入框摇一下（motion.css 的 .t-shake）。 */
  const [rejected, setRejected] = useState(0);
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
    return (
      <AuthShell title={t("无法连接控制台")} error={error}>
        <PrimaryButton onClick={() => window.location.reload()}>{t("重试")}</PrimaryButton>
      </AuthShell>
    );
  }
  const setupSteps = (current: number): [number, string[]] | undefined =>
    standalone ? [current, [t("输入初始化码"), t("绑定验证器"), t("登录")]] : undefined;
  if (mode === "setup-code") {
    return (
      <AuthShell title={t("初始化控制台")} steps={setupSteps(0)} error={error}
        lead={t("输入安装时显示的 8 位初始化码。它只用于这一次绑定，绑定后自动失效。")}
        footer={t("找不到初始化码？在服务器上查看数据目录中的 control/setup-code.txt。")}>
        <form className="ag-form" onSubmit={(event) => { event.preventDefault(); void handleBeginSetup(); }}>
          <label className="ag-field">
            <span className="ag-label">{t("初始化码")}</span>
            <Input className="ag-input" value={setupCode} onChange={(event) => setSetupCode(event.target.value.toUpperCase())}
              placeholder="XXXX-XXXX" autoComplete="off" spellCheck={false} autoFocus required />
          </label>
          <PrimaryButton busy={busy} disabled={setupCode.replace(/[^0-9A-Z]/gi, "").length < 8}>{t("继续")}</PrimaryButton>
        </form>
      </AuthShell>
    );
  }
  if (mode === "offer") {
    return (
      <AuthShell title={t("增强账户安全")} error={error}
        lead={t("Cloudflare Access 已完成身份验证。TOTP 是可选的第二道验证，可以现在绑定，也可以稍后在设置中完成。")}>
        <p className="ag-note">✓ {t("身份准入由 Cloudflare Zero Trust 管理")}</p>
        <div className="ag-actions">
          <SecondaryButton onClick={() => setMode("ready")}>{t("稍后设置")}</SecondaryButton>
          <PrimaryButton busy={busy} onClick={() => void handleBeginSetup()}>{t("现在绑定")}</PrimaryButton>
        </div>
      </AuthShell>
    );
  }
  if (mode === "login") {
    return (
      <AuthShell title={justEnrolled ? t("登录控制台") : t("验证身份")} steps={justEnrolled ? setupSteps(2) : undefined} error={error}
        lead={standalone ? t("输入验证器中 Arbitern 的 6 位动态验证码。") : t("账户身份已由 Cloudflare Access 验证。请输入验证器中的 6 位动态验证码。")}>
        {justEnrolled ? <p className="ag-note" role="status">{t("绑定成功。刚才的验证码已用过，请等验证器显示下一组再登录。")}</p> : null}
        <form className="ag-form" onSubmit={(event) => { event.preventDefault(); void handleLogin(totpCode); }}>
          <CodeField value={totpCode} shake={rejected} onChange={setTotpCode} onComplete={(code) => void handleLogin(code)} />
          <PrimaryButton busy={busy} disabled={totpCode.length < 6}>{t("验证并进入")}</PrimaryButton>
        </form>
      </AuthShell>
    );
  }
  return (
    <AuthShell wide title={t("绑定验证器")} steps={setupSteps(1)} error={error}
      lead={t("之后每次登录都需要验证器生成的 6 位动态验证码。Google Authenticator、1Password、Authy 等 TOTP 验证器均可使用。")}
      footer={standalone ? t("密钥只在本页显示一次，请勿截图或发给他人。") : (
        <button type="button" onClick={() => setMode("ready")}>{t("稍后设置")}</button>
      )}>
      {enrollment ? (
        <div className="ag-enroll">
          <figure className="ag-qr" style={{ margin: 0 }}>
            <div className="ag-qr-tile">
              <QRCode value={enrollment.otpauth_uri} size={184} color="#000" bgColor="#fff" bordered={false} />
            </div>
            <figcaption>{t("用验证器扫描")}</figcaption>
          </figure>
          <ol className="ag-plan">
            <li>
              <div>
                <h2>{t("添加到验证器")}</h2>
                <p className="ag-desk">{t("扫描左侧二维码；无法扫码时，在验证器中选择「手动输入」并填入下方密钥。")}</p>
                <p className="ag-mob">{t("点下方按钮直接添加到本机验证器；也可以在验证器中选择「手动输入」并填入密钥。")}</p>
                <a className="ag-btn primary ag-open" href={enrollment.otpauth_uri} style={{ marginBottom: 10 }}>{t("在验证器中打开")}</a>
                <SecretKey secret={enrollment.secret} />
              </div>
            </li>
            <li>
              <div>
                <h2>{t("输入验证码")}</h2>
                <p>{t("填入验证器中 Arbitern 当前显示的 6 位数字。")}</p>
                <form className="ag-form" onSubmit={(event) => { event.preventDefault(); void handleConfirm(totpCode); }}>
                  <CodeField value={totpCode} shake={rejected} onChange={setTotpCode} onComplete={(code) => void handleConfirm(code)} />
                  <PrimaryButton busy={busy} disabled={totpCode.length < 6}>{standalone ? t("确认绑定") : t("确认绑定并进入")}</PrimaryButton>
                </form>
              </div>
            </li>
          </ol>
        </div>
      ) : null}
    </AuthShell>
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

  async function handleConfirm(code: string) {
    if (busy || code.length < 6) return;
    setBusy(true);
    setError(null);
    try {
      await confirmSetup(code, standalone ? setupCode : undefined);
      setSetupCode("");
      setEnrollment(null);
      setTotpCode("");
      setJustEnrolled(standalone);
      setMode(standalone ? "login" : "ready");
    } catch (cause) {
      setTotpCode("");
      setRejected((n) => n + 1);
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  async function handleLogin(code: string) {
    if (busy || code.length < 6) return;
    setBusy(true);
    setError(null);
    try {
      await loginConsole(code);
      setMode("ready");
    } catch (cause) {
      setTotpCode("");
      setRejected((n) => n + 1);
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  }
}

/** 6 格动态验证码：只收数字，填满即提交；提交失败后清空以便重输。 */
function CodeField({ value, shake, onChange, onComplete }: {
  value: string; shake: number; onChange: (value: string) => void; onComplete: (code: string) => void;
}) {
  return (
    <div className="ag-field">
      <span className="ag-label" id="ag-code-label">{t("动态验证码")}</span>
      <div key={shake} className={shake ? "t-shake" : undefined}><Input.OTP className="ag-otp" length={6} value={value} autoFocus aria-labelledby="ag-code-label"
        inputMode="numeric" autoComplete="one-time-code"
        formatter={(raw) => raw.replace(/\D/g, "")}
        onInput={(cells) => onChange(cells.join(""))}
        onChange={(code) => { onChange(code); if (/^\d{6}$/.test(code)) onComplete(code); }} /></div>
    </div>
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
