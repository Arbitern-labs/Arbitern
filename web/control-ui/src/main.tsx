//! PWA 入口：先确定界面语言，再加载并渲染控制台。
//!
//! 启动顺序：读取后端保存的语言（失败时用本浏览器上次的语言，最后回退中文）→ 全新部署尚未
//! 选择时显示语言选择页 → 激活语言（英文按需加载词典）→ 动态加载控制台页面树。语言必须在
//! 业务模块求值前确定，因此控制台模块只通过动态 import 加载。
import * as Sentry from "@sentry/react";
import { initErrorReporting } from "./instrument";
import { StrictMode, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { loadUiPreferences } from "./api/control-api";
import { activateLanguage, type Language } from "./i18n";
import { LanguagePicker } from "./i18n/LanguagePicker";
// 全局样式在入口按原顺序加载，语言选择页与控制台共用。
import "antd/dist/reset.css";
import "./styles.css";
import "./workspace-tabs.css";

const LANGUAGE_CACHE_KEY = "arbitern.language";
const root = createRoot(document.getElementById("root")!, {
  // React 19 错误钩子：未被边界捕获、被边界捕获和自动恢复的渲染错误都上报 Sentry。
  onUncaughtError: Sentry.reactErrorHandler(),
  onCaughtError: Sentry.reactErrorHandler(),
  onRecoverableError: Sentry.reactErrorHandler(),
});
const render = (node: ReactNode) => root.render(<StrictMode>{node}</StrictMode>);

function cachedLanguage(): Language {
  try {
    return localStorage.getItem(LANGUAGE_CACHE_KEY) === "en" ? "en" : "zh-CN";
  } catch {
    return "zh-CN";
  }
}

async function boot() {
  await initErrorReporting();
  const saved = await loadUiPreferences().then((preferences) => preferences.language, () => cachedLanguage());
  const language = saved ?? await new Promise<Language>((resolve) => render(<LanguagePicker onPick={resolve} />));
  try {
    localStorage.setItem(LANGUAGE_CACHE_KEY, language);
  } catch {
    // 浏览器禁用存储时只影响后端不可达时的回退语言。
  }
  await activateLanguage(language);
  const { ConsoleRoot } = await import("./console");
  render(<ConsoleRoot />);
}

void boot();


if ("serviceWorker" in navigator && import.meta.env.PROD) {
  window.addEventListener("load", () => {
    void navigator.serviceWorker.register("/sw.js");
  });
}
