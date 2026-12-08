//! Sentry 前端错误上报：入口启动时先调用 `initErrorReporting`，再加载业务模块。
//!
//! 是否上报由后端 `ARBITERN_ERROR_REPORTING` 决定（默认开启），通过公开的
//! `/api/v1/error-reporting` 读取；读取失败时不上报，避免违背用户的关闭设置。
//!
//! 环境按界面版本推断：开发服务器 → development，`-dev.` → dev，`-rc.` → rc，其余 → production。
//! 本地开发全量采样追踪，其余环境 10%；Session Replay 默认遮盖全部文字、输入与媒体，
//! 只在 10% 会话和全部出错会话中录制。
import * as Sentry from "@sentry/react";

const DSN = "https://7b4431e331e35e6b9230f9989cf71614@o4512564911734784.ingest.us.sentry.io/4512565099233280";

function environment(): string {
  if (import.meta.env.DEV) return "development";
  if (__APP_VERSION__.includes("-dev.")) return "dev";
  if (__APP_VERSION__.includes("-rc.")) return "rc";
  return "production";
}

export async function initErrorReporting(): Promise<void> {
  const enabled = await fetch("/api/v1/error-reporting", { credentials: "same-origin" })
    .then((response) => (response.ok ? response.json() : { enabled: false }))
    .then((body: { enabled?: unknown } | null) => body?.enabled === true, () => false);
  if (!enabled) return;
  const env = environment();
  Sentry.init({
    dsn: DSN,
    release: `arbitern@${__APP_VERSION__}`,
    environment: env,
    // 交易控制台会经手 API key 和账户数据：不收集用户信息、Cookie、请求头和请求/响应体。
    dataCollection: { userInfo: false, cookies: false, httpHeaders: false, httpBodies: [] },
    integrations: [Sentry.browserTracingIntegration(), Sentry.replayIntegration()],
    tracesSampleRate: env === "development" ? 1.0 : 0.1,
    // 只给同源 /api 请求加追踪头，前后端追踪可串起来。
    tracePropagationTargets: [/^\//],
    replaysSessionSampleRate: 0.1,
    replaysOnErrorSampleRate: 1.0,
  });
}
