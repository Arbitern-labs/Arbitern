//! 工作台地址：当前页面、选中的价差与设置分区写进 URL，刷新、前进后退、书签与分享链接都能回到同一处。
//!
//!   /                         套利工作台（未选价差）
//!   /watch/<价差 id>           套利工作台并打开该价差（id 经 encodeURIComponent）
//!   /profit                   利润
//!   /settings                 设置总览；/settings/<系统页>、/settings/account/<账户 id>、/settings/add/<交易所>
//!   /plugins/<插件 id>         插件页
//!
//! 后端 `with_console_pages`（crates/adapters/control-api/src/lib.rs）为这些路径返回 200；新增路径时两边同步。
import type { Page } from "./Chrome";

export type Route = { page: Page; selected: string | null; settings: string | null };

const seg = (value: string) => encodeURIComponent(value);
const unseg = (value: string) => { try { return decodeURIComponent(value); } catch { return value; } };

export function parseRoute(pathname: string): Route {
  const parts = pathname.split("/").filter(Boolean).map(unseg);
  const none: Route = { page: "watch", selected: null, settings: null };
  switch (parts[0]) {
    case "watch": return { ...none, selected: parts[1] ?? null };
    case "profit": return { ...none, page: "profit" };
    case "settings": return { ...none, page: "settings", settings: parts.length > 1 ? parts.slice(1).join("/") : null };
    case "plugins": return parts[1] ? { ...none, page: `plugin:${parts[1]}` } : none;
    default: return none;
  }
}

export function routePath({ page, selected, settings }: Route): string {
  if (page === "profit") return "/profit";
  if (page === "settings") return settings ? `/settings/${settings.split("/").map(seg).join("/")}` : "/settings";
  if (page.startsWith("plugin:")) return `/plugins/${seg(page.slice("plugin:".length))}`;
  return selected ? `/watch/${seg(selected)}` : "/";
}
