/** 交易所页的币名映射管理；从真实目录选择来源并保存控制配置，不修改账户或已有策略。 */
import { useEffect, useState, type FormEvent } from "react";
import { Select } from "antd";
import { Plus, Trash } from "@phosphor-icons/react";
import type { CoinNameMapping, RegisteredMarketView, Venue } from "./api/contracts";
import { createCoinNameMapping, deleteCoinNameMapping, listCoinNameMappings, searchMarkets } from "./api/control-api";
import { Input } from "./components/ui/input";
import { Button } from "./components/ui/button";
import { NativeSelect } from "./components/ui/native-select";
import { VENUE_LABELS, VenueLogo } from "./VenueLogo";
import "./coin-name-mappings.css";
import { t } from "./i18n";

export function CoinNameMappings() {
  const [mappings, setMappings] = useState<CoinNameMapping[]>([]);
  const [loading, setLoading] = useState(true);
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [venue, setVenue] = useState<Venue>("binance");
  const [kind, setKind] = useState<CoinNameMapping["kind"]>("contract");
  const [query, setQuery] = useState("");
  const [original, setOriginal] = useState<RegisteredMarketView | null>(null);
  const [unified, setUnified] = useState("");
  const [catalog, setCatalog] = useState<RegisteredMarketView[]>([]);
  const [searching, setSearching] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    void listCoinNameMappings(controller.signal).then(setMappings).catch((reason: unknown) => {
      if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : t("币名映射读取失败"));
    }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, []);

  useEffect(() => {
    if (!adding) return;
    const controller = new AbortController();
    setCatalog([]);
    setSearching(true);
    const timer = window.setTimeout(() => {
      void searchMarkets(query, controller.signal, { venue, kind }).then((page) => {
        if (!controller.signal.aborted) setCatalog(page.items);
      }).catch((reason: unknown) => {
        if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : t("原始币名查询失败"));
      }).finally(() => { if (!controller.signal.aborted) setSearching(false); });
    }, 120);
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [adding, query, venue, kind]);

  const resetSource = () => { setOriginal(null); setQuery(""); setError(null); };
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!original) { setError(t("请从目录选择原始名。")); return; }
    setBusy(true); setError(null);
    try {
      const saved = await createCoinNameMapping({ venue, kind, original_name: original.instrument, unified_name: unified.trim().toUpperCase() });
      setMappings((current) => [...current, saved]);
      setAdding(false); setOriginal(null); setUnified(""); setQuery("");
    } catch (reason) { setError(reason instanceof Error ? reason.message : t("币名映射保存失败")); }
    finally { setBusy(false); }
  };
  const remove = async (mapping: CoinNameMapping) => {
    if (!window.confirm(t("删除 {0} 的 {1} → {2} 币名映射？", [VENUE_LABELS[mapping.venue], mapping.original_name, mapping.unified_name]))) return;
    setBusy(true); setError(null);
    try {
      await deleteCoinNameMapping(mapping.id);
      setMappings((current) => current.filter((item) => item.id !== mapping.id));
    } catch (reason) { setError(reason instanceof Error ? reason.message : t("币名映射删除失败")); }
    finally { setBusy(false); }
  };
  const sourceOptions = (original && !catalog.some((item) => item.instrument === original.instrument)
    ? [original, ...catalog] : catalog).map((item) => ({ value: item.instrument, label: `${item.instrument} · ${item.base_asset ?? item.name ?? ""}`, item }));

  return <section className="coin-name-mappings" aria-labelledby="coin-name-mappings-title">
    <div className="section-heading-row">
      <h4 id="coin-name-mappings-title">{t("币名映射")}</h4>
      <Button size="sm" type="button" aria-label={t("添加币名映射")} disabled={loading || busy || adding}
        onClick={() => { setAdding(true); setError(null); }}><Plus size={14} />{t("添加")}</Button>
    </div>
    <p className="form-hint">{t("将交易所原始币名统一命名，选币时自动匹配。例如 xyz:SKHX → SKHYNIX。")}</p>
    {adding ? <form className="coin-name-mappings__form" onSubmit={submit}>
      <fieldset disabled={busy}>
        <label><span>{t("交易所")}</span><NativeSelect aria-label={t("映射交易所")} value={venue}
          onChange={(event) => { setVenue(event.target.value as Venue); resetSource(); }}>
          {(Object.entries(VENUE_LABELS) as Array<[Venue, string]>).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
        </NativeSelect></label>
        <label><span>{t("类型")}</span><NativeSelect aria-label={t("映射类型")} value={kind}
          onChange={(event) => { setKind(event.target.value as CoinNameMapping["kind"]); resetSource(); }}>
          <option value="contract">{t("合约")}</option><option value="spot">{t("现货")}</option>
        </NativeSelect></label>
        <label><span>{t("原始名")}</span><Select aria-label={t("映射原始名")} value={original?.instrument}
          showSearch={{ filterOption: false, searchValue: query, onSearch: (value) => { setQuery(value); setOriginal(null); } }}
          options={sourceOptions} loading={searching} placeholder={t("搜索并选择原生品种")}
          notFoundContent={searching ? t("正在搜索…") : t("没有匹配产品")}
          onChange={(_, option) => { if (option && !Array.isArray(option)) { setOriginal(option.item); setQuery(""); } }}
          popupMatchSelectWidth={false} styles={{ popup: { root: { maxWidth: "calc(100vw - 24px)" } } }}
        /></label>
        <label><span>{t("统一名")}</span><Input aria-label={t("统一币名")} value={unified} placeholder={t("例如 SKHYNIX")} required maxLength={64}
          pattern="[A-Za-z0-9_:.]+" title={t("使用字母、数字、下划线、冒号或点，填写单个币种")}
          onChange={(event) => setUnified(event.target.value.toUpperCase())} /></label>
        <div className="coin-name-mappings__actions">
          <Button variant="ghost" type="button" aria-label={t("取消映射")} onClick={() => { setAdding(false); resetSource(); setUnified(""); }}>{t("取消")}</Button>
          <Button type="submit" disabled={busy || !original}>{busy ? t("正在保存…") : t("保存映射")}</Button>
        </div>
      </fieldset>
    </form> : null}
    {error ? <p className="form-error" role="alert">{error}</p> : null}
    {loading ? <p className="inline-state" role="status">{t("正在读取币名映射…")}</p> : mappings.length === 0
      ? <p className="inline-state">{t("尚无自定义映射")}</p>
      : <div className="coin-name-mappings__table"><table>
        <thead><tr><th>{t("交易所")}</th><th>{t("类型")}</th><th>{t("原始名")}</th><th>{t("映射名")}</th><th>{t("操作")}</th></tr></thead>
        <tbody>{mappings.map((mapping) => <tr key={mapping.id}>
          <td><span className="coin-name-mappings__venue"><VenueLogo venue={mapping.venue} />{VENUE_LABELS[mapping.venue]}</span></td>
          <td>{mapping.kind === "contract" ? t("合约") : t("现货")}</td>
          <td>{mapping.original_name}</td><td className="coin-name-mappings__unified">{mapping.unified_name}</td>
          <td><Button variant="ghost" size="sm" type="button" disabled={busy} aria-label={t("删除币名映射 {0}", [mapping.unified_name])}
            onClick={() => void remove(mapping)}><Trash size={14} />{t("删除")}</Button></td>
        </tr>)}</tbody>
      </table></div>}
  </section>;
}
