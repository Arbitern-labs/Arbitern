import { readFileSync } from "node:fs";
import path from "node:path";
import { sentryVitePlugin } from "@sentry/vite-plugin";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import { devMock } from "./mock/devMock";
import { SHELL_SKELETON_CSS, SHELL_SKELETON_HTML, SHELL_SKELETON_SCRIPT } from "./src/ui/shellSkeletonHtml";

const PWA_PORT = 5173;
const BACKEND_PORT = 8787;
// ARBITERN_MOCK=1 时用进程内模拟控制 API 代替后端（只在开发服务器生效，不影响生产构建）。
const MOCK = process.env.ARBITERN_MOCK === "1";
// 界面版本：设置 → 导出与关于里显示，与 package.json 一致。
const APP_VERSION = (JSON.parse(readFileSync(path.resolve(import.meta.dirname, "package.json"), "utf8")) as { version: string }).version;
// 有 SENTRY_AUTH_TOKEN（发布镜像构建）时生成隐藏 source map，上传到 Sentry 后从产物删除，
// 让生产错误能对回源码；没有 token 时照常构建，不生成也不上传。
const SENTRY_AUTH_TOKEN = process.env.SENTRY_AUTH_TOKEN;
const sentryPlugins = SENTRY_AUTH_TOKEN
  ? [sentryVitePlugin({
    org: "saas-kd",
    project: "arbitern-frontend",
    authToken: SENTRY_AUTH_TOKEN,
    release: { name: `arbitern@${APP_VERSION}` },
    sourcemaps: { delete: true },
    telemetry: false,
  })]
  : [];

// 启动骨架只有一份（src/ui/shellSkeletonHtml.ts）：注入 index.html，首帧即与工作台同一几何。
const bootShell: Plugin = {
  name: "arbitern-boot-shell",
  transformIndexHtml: (html) => html
    .replace("<!--boot-shell-head-->", `<script>${SHELL_SKELETON_SCRIPT}</script><style>${SHELL_SKELETON_CSS}</style>`)
    .replace("<!--boot-shell-->", SHELL_SKELETON_HTML),
};

export default defineConfig({
  plugins: [bootShell, react(), tailwindcss(), ...(MOCK ? [devMock()] : []), ...sentryPlugins],
  build: { sourcemap: SENTRY_AUTH_TOKEN ? "hidden" : false },
  define: { __APP_VERSION__: JSON.stringify(APP_VERSION) },
  resolve: {
    alias: {
      "@": path.resolve(import.meta.dirname, "./src"),
    },
  },
  server: {
    host: "127.0.0.1",
    port: PWA_PORT,
    strictPort: true,
    proxy: MOCK ? undefined : {
      "/api": {
        target: `http://127.0.0.1:${BACKEND_PORT}`,
        ws: true,
      },
      "/plugin-panels": { target: `http://127.0.0.1:${BACKEND_PORT}` },
    },
  },
  preview: {
    host: "127.0.0.1",
    port: PWA_PORT,
    strictPort: true,
  },
});
