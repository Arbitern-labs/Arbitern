import { useEffect, useState } from "react";
import type { AccessTokenScope, AccessTokenView } from "./api/contracts";
import { AccessTokenScopeList, AccessTokenScopeSelector } from "./accessTokenScopes";
import { issueAccessToken, listAccessTokens, renameAccessToken, revokeAccessToken } from "./api/control-api";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { t } from "./i18n";

function message(reason: unknown, fallback: string): string {
  return reason instanceof Error ? reason.message : fallback;
}

export function AccessTokensPanel() {
  const [items, setItems] = useState<AccessTokenView[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [issuedToken, setIssuedToken] = useState<string | null>(null);
  const [scopes, setScopes] = useState<AccessTokenScope[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    void listAccessTokens(controller.signal)
      .then((loaded) => {
        setItems(loaded);
        setError(null);
      })
      .catch((reason: unknown) => {
        if (!(reason instanceof DOMException && reason.name === "AbortError")) {
          setError(message(reason, t("访问令牌读取失败。")));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, []);

  const selected = items.find((item) => item.id === selectedId);
  const run = async (operation: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await operation();
    } catch (reason: unknown) {
      setError(message(reason, t("访问令牌操作失败。")));
    } finally {
      setBusy(false);
    }
  };

  if (selected) {
    return (
      <div className="operator-resource">
        <Button className="back-button" variant="ghost" size="sm" type="button" onClick={() => setSelectedId(null)}>{t("← 返回令牌列表")}</Button>
        <form
          className="account-form"
          onSubmit={(event) => {
            event.preventDefault();
            const alias = String(new FormData(event.currentTarget).get("alias") ?? "");
            void run(async () => {
              await renameAccessToken(selected.id, alias);
              setItems((current) => current.map((item) => item.id === selected.id ? { ...item, alias } : item));
              setNotice(t("令牌名称已更新。"));
            });
          }}
        >
          <div className="section-heading-row"><h4>{selected.alias}</h4><span>arbitern_…</span></div>
          <fieldset disabled={busy}>
            <label><span>{t("名称")}</span><Input name="alias" defaultValue={selected.alias} required /></label>
            <dl className="detail-list">
              <div><dt>{t("权限")}</dt><dd><AccessTokenScopeList scopes={selected.scopes} /></dd></div>
              <div><dt>{t("创建时间")}</dt><dd>{formatMilliseconds(selected.createdAt)}</dd></div>
              <div><dt>{t("最近使用")}</dt><dd>{selected.lastUsedAt === null ? t("尚未使用") : formatMilliseconds(selected.lastUsedAt)}</dd></div>
            </dl>
            {error ? <div className="form-error" role="alert">{error}</div> : null}
            {notice ? <p className="form-message">{notice}</p> : null}
            <Button className="submit-button" size="sm" type="submit">{busy ? t("正在保存…") : t("保存名称")}</Button>
            <button
              className="danger-button"
              type="button"
              disabled={busy}
              onClick={() => {
                if (!window.confirm(t("撤销令牌“{0}”？撤销后无法恢复。", [selected.alias]))) return;
                void run(async () => {
                  await revokeAccessToken(selected.id);
                  setItems((current) => current.filter((item) => item.id !== selected.id));
                  setSelectedId(null);
                });
              }}
            >
              
              {t("撤销令牌")}
            </button>
          </fieldset>
        </form>
      </div>
    );
  }

  return (
    <div className="operator-resource">
      <p>{t("访问令牌预留给未来的只读 Core API；该 API 尚未启用。令牌以 arbitern_ 开头，明文只在签发时显示一次，服务端只保存摘要。")}</p>
      {issuedToken ? (
        <div className="token-reveal" role="status">
          <strong>{t("立即复制并妥善保存")}</strong>
          <code>{issuedToken}</code>
          <div className="operator-actions">
            <button type="button" className="compact-action setting-action" onClick={() => void navigator.clipboard.writeText(issuedToken)}>{t("复制令牌")}</button>
            <button type="button" className="compact-action setting-action" onClick={() => setIssuedToken(null)}>{t("我已保存")}</button>
          </div>
        </div>
      ) : null}
      <section>
        <div className="section-heading-row"><h4>{t("已签发令牌")}</h4><span>{items.length}</span></div>
        {loading ? <p className="inline-state">{t("正在读取访问令牌…")}</p> : null}
        {!loading && items.length === 0 ? <p className="inline-state">{t("尚未签发访问令牌")}</p> : null}
        {items.length > 0 ? (
          <ul className="resource-list operator-resource-list">
            {items.map((item) => (
              <li key={item.id}>
                <button type="button" onClick={() => setSelectedId(item.id)}>
                  <span><strong>{item.alias}</strong><small>{t("创建于")} {formatMilliseconds(item.createdAt)}</small><AccessTokenScopeList scopes={item.scopes} /></span>
                  <output>{item.lastUsedAt === null ? t("未使用") : t("已使用")}</output>
                </button>
              </li>
            ))}
          </ul>
        ) : null}
      </section>
      <form
        className="account-form"
        onSubmit={(event) => {
          event.preventDefault();
          const form = event.currentTarget;
          const alias = String(new FormData(form).get("alias") ?? "");
          if (scopes.length === 0) {
            setError(t("至少选择一项。"));
            return;
          }
          void run(async () => {
            const issued = await issueAccessToken(alias, scopes);
            setItems((current) => [issued.item, ...current]);
            setIssuedToken(issued.token);
            setScopes([]);
            form.reset();
          });
        }}
        autoComplete="off"
      >
        <div className="section-heading-row"><h4>{t("签发令牌")}</h4><span>{t("明文仅显示一次")}</span></div>
        <fieldset disabled={busy}>
          <label><span>{t("名称")}</span><Input name="alias" placeholder={t("例如 Agent 主机")} required /></label>
          <div className="account-form__field"><span>{t("权限")}</span><AccessTokenScopeSelector scopes={scopes} onChange={setScopes} disabled={busy} /></div>
          <p className="form-hint">{t("至少选择一项。")}</p>
          {error ? <div className="form-error" role="alert">{error}</div> : null}
          {notice ? <p className="form-message">{notice}</p> : null}
          <Button className="submit-button" size="sm" type="submit" disabled={scopes.length === 0}>{busy ? t("正在签发…") : t("签发访问令牌")}</Button>
        </fieldset>
      </form>
      <p className="detail-notice">{t("PWA 固定通过本机 loopback 控制面直接访问，当前控制面不以访问令牌恢复浏览器认证门禁。")}</p>
    </div>
  );
}

export function formatMilliseconds(value: number): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? String(value) : date.toLocaleString("zh-CN", { hour12: false });
}
