//! 顶栏在线更新入口：读取控制 API 的发行清单和主机更新进度，并在确认后轮询状态。
//!
//! 更新由宿主机完成；浏览器只负责展示进度、提交用户明确确认的版本，并在新版本启动后
//! 刷新页面。更新目录未启用时组件保持隐藏，因此普通 Docker / 源码运行不改变顶栏。
import { useEffect, useRef, useState } from "react";
import { confirmUpdate, getUpdateStatus } from "../api/control-api";
import type { UpdateStatus } from "../api/contracts";
import { currentLanguage, t } from "../i18n";
import { ConfirmDialog } from "./Chrome";
import { displayVersion, newerThan, ReleaseNotes, releaseHistory } from "./ReleaseNotes";

const IDLE_POLL_MS = 5 * 60_000;
const UPDATING_POLL_MS = 3_000;

function phaseLabel(status: UpdateStatus): string {
  const phase = status.status?.phase;
  const version = status.status?.version ?? status.latest?.version;
  const shown = version ? displayVersion(version) : "";
  if (phase === "downloading") return t("正在下载 {0}…", [shown]);
  if (phase === "installing") return t("正在安装 {0}…", [shown]);
  if (phase === "restarting") return t("正在重启服务…");
  if (phase === "rolling_back") return t("正在回滚…");
  if (phase === "done") return t("更新完成，正在刷新…");
  return t("正在更新…");
}

export function UpdateBadge({ theme }: { theme: "dark" | "light" }) {
  const [status, setStatus] = useState<UpdateStatus | null>(null);
  const [asking, setAsking] = useState(false);
  const [updating, setUpdating] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState("");
  const from = useRef<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      let fastPoll = Boolean(from.current || updating);
      try {
        const next = await getUpdateStatus(controller.signal);
        if (controller.signal.aborted) return;
        setStatus(next);
        fastPoll = Boolean(from.current || next.pending || updating);
        const updateFinished = !next.pending && (!next.status || next.status.phase === "done");
        if (from.current && next.current_version !== from.current && updateFinished) {
          window.location.reload();
          return;
        }
        if (from.current && !next.pending && next.status?.phase === "failed") {
          from.current = null;
          setUpdating(false);
          setError(next.status.message || t("更新失败，请重试"));
        }
      } catch {
        // 服务重启期间请求失败是预期的；下一次轮询会继续读取状态。
      }
      if (!controller.signal.aborted) timer = window.setTimeout(poll, fastPoll ? UPDATING_POLL_MS : IDLE_POLL_MS);
    };
    void poll();
    return () => { controller.abort(); if (timer !== undefined) window.clearTimeout(timer); };
  }, [updating]);

  const latest = status?.latest;
  const active = Boolean(submitting || updating || status?.pending);
  if (!status?.enabled || (!latest && !active && !error)) return null;
  if (!status.available && !active && !error) return null;

  const history = latest ? releaseHistory(latest) : [];
  const notes = latest ? newerThan(history, status.current_version) : [];
  const start = async () => {
    if (!latest) return;
    setSubmitting(true);
    setError("");
    try {
      await confirmUpdate(latest.version);
      from.current = status.current_version;
      setStatus((current) => current ? {
        ...current,
        pending: true,
        status: { phase: "pending", version: latest.version },
      } : current);
      setUpdating(true);
    } catch (reason) {
      setError(reason instanceof Error ? t(reason.message) : t("启动更新失败"));
    } finally {
      setSubmitting(false);
    }
  };

  const failed = Boolean(error);
  const label = submitting ? t("正在更新…") : active ? phaseLabel(status) : failed
    ? t("更新失败，请重试")
    : t("新版本 {0}", [displayVersion(latest?.version ?? "")]);
  return <>
    <button type="button" className={`btn update-badge ${failed ? "danger" : "primary"}`} disabled={active || !latest} title={error || (active ? status.status?.message : undefined)} onClick={() => setAsking(true)}>
      {label}
    </button>
    {asking && latest ? <ConfirmDialog theme={theme} zIndex={999} onClose={() => setAsking(false)} request={{
      title: t("更新到 {0}", [displayVersion(latest.version)]),
      body: <>
        <p className="update-summary">{t("当前版本 {0}，更新期间服务会重启。运行中的策略会先自动停用，新版本启动后自动恢复为原来的状态；启动失败时自动回滚。", [displayVersion(status.current_version)])}</p>
        {notes.length ? <ReleaseNotes entries={notes} /> : currentLanguage() === "zh-CN" && latest.notes ? <p>{latest.notes}</p> : <p>{t("暂无更新说明")}</p>}
        {error ? <p className="down">{t("上次失败：{0}", [error])}</p> : null}
      </>,
      ok: t("立即更新"),
      onOk: () => void start(),
    }} /> : null}
  </>;
}
