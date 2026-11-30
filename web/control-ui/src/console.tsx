//! 控制台页面树：主题、TOTP 门禁与按路径选择的页面组件。
//!
//! `main.tsx` 在确定界面语言后才动态加载本模块，保证所有业务模块（包括模块级文案常量）
//! 按所选语言求值。本模块不负责语言选择、Service Worker 注册或 API 状态。
import { Workbench } from "./workbench/Workbench";
import { AuthGate } from "./AuthGate";
import { AdapterDebugPage } from "./AdapterDebugPage";
import { AppTheme } from "./ui/AppTheme";

export function ConsoleRoot() {
  // 生产后端和 Vite 都会把非 API 路径回退到同一个 PWA 入口；这里只选择页面组件。
  // `/debug/adapters` 与主控制台共享同源、仅 loopback 开放的本地 API。
  const page = window.location.pathname.replace(/\/+$/, "") === "/debug/adapters"
    ? <AdapterDebugPage />
    : <Workbench />;
  return (
    <AppTheme>
      <AuthGate>{page}</AuthGate>
    </AppTheme>
  );
}
