//! 访问门（语言选择、初始化码、绑定验证器、登录）的共用外壳与小部件。
//! 视觉沿用 A2 工作台的深色令牌（见 auth.css），这些页面在工作台挂载前渲染，不依赖 `.wbp`。
import "@fontsource-variable/geist";
import "./auth.css";
import "../ui/motion.css";
import { useState, type ReactNode } from "react";
import { copyText } from "../workbench/clipboard";
import { t } from "../i18n";

export function AuthShell({
  title,
  lead,
  steps,
  wide = false,
  error,
  children,
  footer,
}: {
  title: string;
  lead?: ReactNode;
  /** 首次设置的进度：`[当前序号, 各步名称]`，序号从 0 开始。 */
  steps?: [number, string[]];
  wide?: boolean;
  error?: string | null;
  children: ReactNode;
  footer?: ReactNode;
}) {
  return (
    <main className="ag">
      <div className="ag-brand" aria-label="Arbitern">
        <span className="logo-mark" aria-hidden="true" />
        <span className="ag-wordmark">Arbitern</span>
      </div>
      <section className={wide ? "ag-card wide" : "ag-card"} aria-labelledby="ag-title">
        {steps ? <Steps current={steps[0]} names={steps[1]} /> : null}
        <header className="ag-head">
          <h1 id="ag-title">{title}</h1>
          {lead ? <p>{lead}</p> : null}
        </header>
        {error ? <div className="ag-error" role="alert">{error}</div> : null}
        {children}
      </section>
      {footer ? <div className="ag-foot">{footer}</div> : null}
    </main>
  );
}

function Steps({ current, names }: { current: number; names: string[] }) {
  return (
    <ol className="ag-steps" aria-label={t("设置进度")}>
      {names.map((name, index) => (
        <li key={name} className={index < current ? "done" : index === current ? "now" : undefined}
          aria-current={index === current ? "step" : undefined}>
          <span className="ag-step-dot" aria-hidden="true">{index < current ? "✓" : index + 1}</span>
          <span>{name}</span>
        </li>
      ))}
    </ol>
  );
}

export function PrimaryButton({ children, disabled, busy, onClick }: {
  children: ReactNode; disabled?: boolean; busy?: boolean; onClick?: () => void;
}) {
  return (
    <button className="ag-btn primary" type={onClick ? "button" : "submit"} onClick={onClick}
      disabled={disabled || busy} aria-busy={busy || undefined}>
      {busy ? <span className="ag-spin" aria-hidden="true" /> : null}
      <span>{children}</span>
    </button>
  );
}

export function SecondaryButton({ children, onClick, href }: { children: ReactNode; onClick?: () => void; href?: string }) {
  if (href) return <a className="ag-btn" href={href}>{children}</a>;
  return <button className="ag-btn" type="button" onClick={onClick}>{children}</button>;
}

/** 密钥按 4 位分组显示，复制时仍是原文。 */
export function SecretKey({ secret }: { secret: string }) {
  const [copied, setCopied] = useState<boolean | null>(null);
  const groups = secret.match(/.{1,4}/g) ?? [];
  return (
    <div className="ag-secret">
      <code aria-label={secret}>{groups.map((group, index) => <span key={index}>{group}</span>)}</code>
      <button type="button" className="ag-copy" onClick={() => void copyText(secret).then((ok) => {
        setCopied(ok);
        window.setTimeout(() => setCopied(null), 1600);
      })}>
        {copied === true ? t("已复制") : copied === false ? t("复制失败") : t("复制")}
      </button>
    </div>
  );
}
