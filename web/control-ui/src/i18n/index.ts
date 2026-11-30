//! 控制台界面语言：持有当前语言并提供 `t()` 文案查找。
//!
//! 源码中的中文原文就是翻译键；英文时查 `en.ts` 词典，缺失词条回退中文原文。语言在
//! `main.tsx` 渲染任何业务模块之前确定，切换语言通过保存后整页重载生效，因此模块级常量
//! 也会按所选语言求值。语言偏好的持久化由后端 `/api/v1/ui-preferences` 负责，不在本模块。

export type Language = "zh-CN" | "en";

export const LANGUAGES: readonly { value: Language; label: string }[] = [
  { value: "zh-CN", label: "中文" },
  { value: "en", label: "English" },
];

let current: Language = "zh-CN";
let dictionary: Readonly<Record<string, string>> = {};

export function currentLanguage(): Language {
  return current;
}

/** 在首次渲染前调用；英文词典按需加载，中文用户不下载。 */
export async function activateLanguage(language: Language): Promise<void> {
  current = language;
  dictionary = language === "en" ? (await import("./en")).en : {};
  document.documentElement.lang = language;
}

/**
 * 按当前语言返回文案。`vars` 以 `{0}`、`{name}` 占位插值，未提供的占位原样保留。
 */
export function t(source: string, vars?: readonly unknown[] | Readonly<Record<string, unknown>>): string {
  const template = dictionary[source] ?? source;
  if (!vars) return template;
  return template.replace(/\{(\w+)\}/g, (match, key: string) => {
    const value = (vars as Record<string, unknown>)[key];
    return value === undefined ? match : String(value);
  });
}
