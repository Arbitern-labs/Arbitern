//! 全新部署首次打开控制台时的界面语言选择。
//!
//! 只在后端尚未保存语言时由 `main.tsx` 渲染；选择后写入 `/api/v1/ui-preferences`，之后的
//! 镜像更新与刷新都沿用该语言。文案同时给出中英文，不依赖 `t()`，也不渲染任何业务模块。
import { useState } from "react";
import { saveUiLanguage } from "../api/control-api";
import { LANGUAGES, type Language } from ".";
import { AuthShell, PrimaryButton } from "../auth/AuthShell";

export function LanguagePicker({ onPick }: { onPick: (language: Language) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const pick = (language: Language) => {
    setBusy(true);
    setError(null);
    void saveUiLanguage(language)
      .then(() => onPick(language))
      .catch((cause: unknown) => {
        setBusy(false);
        setError(cause instanceof Error ? cause.message : "保存失败 / Save failed");
      });
  };
  return (
    <AuthShell title="选择界面语言 · Choose language" error={error}
      lead={<>首次部署请选择控制台语言，之后更新会一直沿用；可在「设置 → 导出与关于」中修改。<br />Choose the console language for this deployment. Updates keep using it; you can change it later in Settings → Export and about.</>}>
      <div className="ag-actions">
        {LANGUAGES.map(({ value, label }) => (
          <PrimaryButton key={value} disabled={busy} onClick={() => pick(value)}>{label}</PrimaryButton>
        ))}
      </div>
    </AuthShell>
  );
}
