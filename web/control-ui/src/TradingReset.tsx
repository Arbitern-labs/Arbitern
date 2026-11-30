import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { getTradingReset, startTradingReset, type TradingResetStatus } from "./api/control-api";
import { WorkspaceModal, WorkspaceModalHeader } from "./ui/WorkspaceModal";
import { clearHistoryCache } from "./spreadHistoryCache";
import { t } from "./i18n";

/** layout="item" 时按设置页一行一项的样式渲染（标签与说明在左，按钮在右），确认弹窗与清理流程不变。 */
export function TradingReset({ layout = "card" }: { layout?: "card" | "item" } = {}) {
  const [status, setStatus] = useState<TradingResetStatus | null>(null);
  const [open, setOpen] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState("");
  const sawActive = useRef(false);
  const busy = submitting || status?.phase === "running" || status?.phase === "restarting" || status?.phase === "factory";

  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await getTradingReset(controller.signal);
        if (controller.signal.aborted) return;
        setStatus(next);
        setError("");
        if (next.phase === "running" || next.phase === "restarting") sawActive.current = true;
        if (next.phase === "completed" && sawActive.current) {
          clearHistoryCache();
          window.location.reload();
          return;
        }
      } catch (reason) {
        if (!controller.signal.aborted) setError(sawActive.current ? t("服务正在重启，等待重新连接…") : reason instanceof Error ? reason.message : t("无法读取清理状态"));
      }
      if (!controller.signal.aborted) timer = setTimeout(poll, 2000);
    };
    void poll();
    return () => { controller.abort(); clearTimeout(timer); };
  }, []);

  const start = async () => {
    setSubmitting(true);
    setError("");
    try { const next = await startTradingReset(); sawActive.current = true; setStatus(next); setOpen(false); }
    catch (reason) { setError(reason instanceof Error ? reason.message : t("启动清理失败")); }
    finally { setSubmitting(false); }
  };

  const confirm = <WorkspaceModal open={open} size="form" label={t("确认全部平仓并重置")} onClose={() => { if (!submitting) setOpen(false); }}>
      <WorkspaceModalHeader title={t("全部平仓并重置")} onClose={() => { if (!submitting) setOpen(false); }} />
      <div className="trading-reset__confirm">
        <p>{t("将停止全部策略，撤销全部已配置账户的挂单，平掉所有合约仓位，并卖出全部非现金现货。包括停用的账户和产品。")}</p>
        <p>{t("保留 USDT、USDC 等计价资金。交易所最小交易单位以下的零头会单独列出；不可执行的仓位会阻止重置。")}</p>
        <p>{t("成功后清空交易记录、轮次、目标、日志和行情历史，重启服务。账户凭据和配置保留，全部策略保持停用。此操作无法撤销。")}</p>
        <div className="trading-reset__actions">
          <Button variant="outline" disabled={submitting} onClick={() => setOpen(false)}>{t("取消清理")}</Button>
          <Button variant="destructive" disabled={submitting} onClick={() => void start()}>{t("确认卖出并重置")}</Button>
        </div>
      </div>
    </WorkspaceModal>;
  const label = busy ? t("正在清理…") : status?.phase === "failed" ? t("重试全部清理") : t("全部平仓并重置…");
  if (layout === "item") {
    return <div className="sitem" aria-label={t("全账户清理")}>
      <div className="sl"><b>{t("全部平仓并重置")}</b>
        <small>{t("先停止所有自动下单，再按各交易所当前挂单、仓位与余额逐个只减仓清理；全部成功后清空交易状态并重启。账户与配置保留，规则全部停用。")}</small>
        {error ? <small role="alert" className="down">{error}</small> : null}
        {status?.message ? <small role="status">{status.message}</small> : null}
        {status?.results.length ? status.results.map((result, index) => <small key={`${result.account}-${result.market}-${index}`} className={result.succeeded ? "" : "down"}>{result.account} / {result.market}：{result.message}</small>) : null}
      </div>
      <div className="sc"><button type="button" className="btn danger sm" disabled={busy || !status} onClick={() => setOpen(true)}>{label}</button></div>
      {confirm}
    </div>;
  }
  return <section className="trading-reset" aria-label={t("全账户清理")}>
    <div className="trading-reset__heading">
      <div><strong>{t("开发清理")}</strong><p>{t("全部账户撤单、平仓并重置交易状态，保留账户与策略配置。")}</p></div>
      <Button variant="destructive" disabled={busy || !status} onClick={() => setOpen(true)}>
        {busy ? t("正在清理…") : status?.phase === "failed" ? t("重试全部清理") : t("全部平仓并重置")}
      </Button>
    </div>
    {error ? <p role="alert">{error}</p> : null}
    {status?.message ? <p role="status">{status.message}</p> : null}
    {status?.results.length ? <ul>{status.results.map((result, index) =>
      <li key={`${result.account}-${result.market}-${index}`} data-failed={!result.succeeded}>
        {result.account} / {result.market}：{result.message}
      </li>)}</ul> : null}
    {confirm}
  </section>;
}
