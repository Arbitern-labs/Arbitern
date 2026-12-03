//! 更新日志展示：把控制 API 返回的发行清单按版本分组渲染。
//!
//! 这里不请求网络，也不决定更新时机；顶栏徽章和设置页分别负责请求与动作。本模块只做
//! 版本显示、跳版筛选和当前界面语言下的文案选择，确保确认框与“关于”页使用同一份逻辑。
import type { ReleaseChange, ReleaseHistoryEntry, UpdateStatus } from "../api/contracts";
import { currentLanguage, t } from "../i18n";

export const displayVersion = (version: string) => /^v/i.test(version) ? version : `v${version}`;

const LEVEL_LABEL: Record<string, string> = { major: "重大", feature: "改进", fix: "修复" };

/** 清单通常提供最近五版；旧服务只提供当前版本 changes 时补成一组。 */
export function releaseHistory(latest: UpdateStatus["latest"]): ReleaseHistoryEntry[] {
  if (!latest) return [];
  const history = latest.history?.length
    ? latest.history
    : latest.changes?.length ? [{ version: latest.version, changes: latest.changes }] : [];
  return history.slice(0, 5);
}

function versionKey(version: string): number[] | null {
  const normalized = version.trim().replace(/^v/i, "");
  const core = normalized.split(/[+-]/, 1)[0];
  const parts = core.split(".").map(Number);
  return parts.length >= 3 && parts.slice(0, 3).every(Number.isInteger) ? parts.slice(0, 3) : null;
}

/** 确认更新时只列出高于当前版本的条目；无法解析当前版本时列出清单中的全部条目。 */
export function newerThan(entries: readonly ReleaseHistoryEntry[], current: string): ReleaseHistoryEntry[] {
  const base = versionKey(current);
  if (!base) return [...entries];
  return entries.filter((entry) => {
    const key = versionKey(entry.version);
    if (!key) return false;
    for (let i = 0; i < Math.max(base.length, key.length); i += 1) {
      const next = key[i] ?? 0;
      const previous = base[i] ?? 0;
      if (next !== previous) return next > previous;
    }
    return false;
  });
}

function changeText(change: ReleaseChange): string {
  return currentLanguage() === "en" ? change.en : change.zh;
}

export function ReleaseNotes({ entries, current }: { entries: readonly ReleaseHistoryEntry[]; current?: string }) {
  return <span className="release-notes">
    {entries.map((entry) => <span key={entry.version} className="rn-version">
      <span className="rn-head num">{displayVersion(entry.version)}{entry.version === current ? <em>{t("当前版本")}</em> : null}</span>
      {entry.changes.map((change, index) => {
        const level = change.level in LEVEL_LABEL ? change.level : "fix";
        return <span key={`${entry.version}-${index}`} className={`rn-item ${level}`}>
          <b className="rn-level">{t(LEVEL_LABEL[level])}</b><span>{changeText(change)}</span>
        </span>;
      })}
    </span>)}
  </span>;
}
