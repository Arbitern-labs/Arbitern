import { ArrowLeft, Plus, Trash } from "@phosphor-icons/react";
import { useEffect, useState, type ChangeEvent, type FormEvent, type ReactNode } from "react";
import type {
  FormulaDimension,
  FormulaParameter,
  MetricDefinition,
  StrategyDefinition,
  ThresholdDefinition,
} from "./api/contracts";
import {
  createMetric,
  createStrategy,
  createThreshold,
  deleteMetric,
  deleteStrategy,
  deleteThreshold,
  listMetrics,
  listStrategies,
  listThresholds,
  restoreMetric,
  restoreStrategy,
  restoreThreshold,
  updateMetric,
  updateStrategy,
  updateThreshold,
} from "./api/control-api";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { t } from "./i18n";
import { SkRows } from "./ui/Skeleton";

export type FormulaResourceKind = "strategy" | "metric" | "threshold";
type Resource = StrategyDefinition | MetricDefinition | ThresholdDefinition;

const BUILTINS = {
  strategy: new Set(["none", "spread-grid", "spread-threshold-position", "target-position", "futures-ratio-position"]),
  metric: new Set([
    "open_spread", "close_spread", "last_spread", "mark_spread", "index_spread",
    "premium_spread", "funding_spread", "funding_spread_apr", "long_quantity",
    "short_quantity", "hedging_notional", "net_deviation", "long_liq_risk",
    "short_liq_risk", "long_book_spread", "short_book_spread",
  ]),
  threshold: new Set([
    "net_deviation_warn", "long_liq_warn", "short_liq_warn", "min_quote_open_interest",
    "min_quote_volume", "same_settle_time", "same_settle_interval", "max_book_spread",
  ]),
};

const DIMENSIONS: Array<{ value: FormulaDimension; label: string }> = [
  { value: "bps", label: t("基点 (bps)") },
  { value: "percent", label: t("百分比") },
  { value: "usd", label: "USD" },
  { value: "decimal", label: t("数值") },
  { value: "duration", label: t("时长") },
  { value: "timestamp", label: t("时间戳") },
];

function isBuiltin(kind: FormulaResourceKind, value?: Resource): boolean {
  return value !== undefined && BUILTINS[kind].has(value.id);
}

function errorMessage(reason: unknown): string {
  return reason instanceof Error ? reason.message : t("资源操作失败。");
}

export function FormulaResourcePanel({ kind }: { kind: FormulaResourceKind }) {
  const [items, setItems] = useState<Resource[]>([]);
  const [editing, setEditing] = useState<Resource | "new" | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const load = async (signal?: AbortSignal) => {
    try {
      const rows = kind === "strategy"
        ? await listStrategies(signal)
        : kind === "metric"
          ? await listMetrics(signal)
          : await listThresholds(signal);
      setItems(rows);
      setError(null);
    } catch (reason: unknown) {
      if (!(reason instanceof DOMException && reason.name === "AbortError")) setError(errorMessage(reason));
    } finally {
      setLoading(false);
    }
  };
  useEffect(() => {
    const controller = new AbortController();
    void load(controller.signal);
    return () => controller.abort();
  }, [kind]);

  if (editing) {
    return (
      <div className="formula-resource-editor">
        <Button className="back-button" variant="ghost" size="sm" type="button" onClick={() => setEditing(null)}>
          <ArrowLeft size={17} />{t("返回列表")}
        </Button>
        {kind === "strategy" ? (
          <StrategyForm
            value={editing === "new" ? undefined : editing as StrategyDefinition}
            onSaved={async () => { setEditing(null); await load(); }}
          />
        ) : kind === "metric" ? (
          <MetricForm
            value={editing === "new" ? undefined : editing as MetricDefinition}
            onSaved={async () => { setEditing(null); await load(); }}
          />
        ) : (
          <ThresholdForm
            value={editing === "new" ? undefined : editing as ThresholdDefinition}
            onSaved={async () => { setEditing(null); await load(); }}
          />
        )}
      </div>
    );
  }

  const remove = async (item: Resource) => {
    if (!window.confirm(t("删除“{0}”？", [item.name]))) return;
    try {
      if (kind === "strategy") await deleteStrategy(item.id);
      else if (kind === "metric") await deleteMetric(item.id);
      else await deleteThreshold(item.id);
      await load();
    } catch (reason: unknown) {
      setError(errorMessage(reason));
    }
  };
  const restore = async (item: Resource) => {
    try {
      if (kind === "strategy") await restoreStrategy(item.id);
      else if (kind === "metric") await restoreMetric(item.id);
      else await restoreThreshold(item.id);
      await load();
    } catch (reason: unknown) {
      setError(errorMessage(reason));
    }
  };
  return (
    <div className="formula-resource-panel">
      <div className="resource-toolbar">
        <p>{resourceDescription(kind)}</p>
        <Button className="compact-action" variant="outline" size="sm" type="button" onClick={() => setEditing("new")}>
          <Plus size={15} />{t("新增")}
        </Button>
      </div>
      {loading ? <SkRows rows={4} cols={[30, 40, 14]} label={t("正在读取资源")} /> : null}
      {error ? <div className="form-error" role="alert">{error}</div> : null}
      {!loading && items.length === 0 ? <p className="inline-state">{t("暂无资源")}</p> : null}
      <ul className="resource-list formula-resource-list">
        {items.map((item) => {
          const builtin = BUILTINS[kind].has(item.id);
          return (
            <li key={item.id}>
              <button className="resource-main-action" type="button" onClick={() => setEditing(item)}>
                <span><strong>{item.name}</strong><small>{item.id} · {item.expression}</small></span>
                <output>{builtin ? t("内置") : t("自建")}</output>
              </button>
              <span className="resource-row-actions">
                {builtin ? <button type="button" onClick={() => void restore(item)}>{t("恢复")}</button> : null}
                {!builtin ? <button type="button" aria-label={t("删除 {0}", [item.name])} onClick={() => void remove(item)}><Trash size={14} /></button> : null}
              </span>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

function resourceDescription(kind: FormulaResourceKind): string {
  if (kind === "strategy") return t("策略公式输出两腿合计的目标 quote 名义价值。");
  if (kind === "metric") return t("指标公式返回 number 或 null，可用于机会列与排序。");
  return t("阈值公式返回 boolean，可用于机会过滤和通知判断。");
}

function FormShell({
  title,
  busy,
  error,
  children,
}: {
  title: string;
  busy: boolean;
  error: string | null;
  children: ReactNode;
}) {
  return (
    <>
      <div className="inline-composer__heading"><h3>{title}</h3></div>
      {children}
      {error ? <div className="form-error" role="alert">{error}</div> : null}
      <Button className="submit-button" size="sm" type="submit" disabled={busy}>{busy ? t("正在保存…") : t("保存")}</Button>
    </>
  );
}

function StrategyForm({ value, onSaved }: { value?: StrategyDefinition; onSaved: () => Promise<void> }) {
  const builtin = isBuiltin("strategy", value);
  const [params, setParams] = useState<FormulaParameter[]>(value?.params ?? []);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    setBusy(true);
    setError(null);
    try {
      const resource = {
        name: String(data.get("name")),
        note: String(data.get("note")),
        expression: String(data.get("expression")),
        params,
      };
      if (value) await updateStrategy({ id: value.id, ...resource });
      else await createStrategy(resource);
      await onSaved();
    } catch (reason: unknown) {
      setError(errorMessage(reason));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form className="account-form resource-form" onSubmit={submit}>
      <FormShell title={value ? t("编辑策略") : t("新增策略")} busy={busy} error={error}>
        {builtin ? <p className="resource-lock-note">{t("内置策略仅允许调整参数的最小值、最大值、步长和默认值；名称、说明、表达式以及参数数量、标签、维度均已锁定。")}</p> : null}
        <CommonFormulaFields value={value} locked={builtin} />
        <div className="parameter-heading">
          <strong>{t("参数")}</strong>
          <Button className="compact-action" variant="outline" size="sm" type="button" disabled={builtin || params.length >= 10} onClick={() => setParams((current) => [...current, emptyParameter()])}>
            <Plus size={14} />{t("添加参数")}
          </Button>
        </div>
        {params.map((param, index) => (
          <ParameterEditor
            key={index}
            value={param}
            lockStructure={builtin}
            onChange={(next) => setParams((current) => current.map((item, itemIndex) => itemIndex === index ? next : item))}
            onRemove={builtin ? undefined : () => setParams((current) => current.filter((_, itemIndex) => itemIndex !== index))}
          />
        ))}
      </FormShell>
    </form>
  );
}

function MetricForm({ value, onSaved }: { value?: MetricDefinition; onSaved: () => Promise<void> }) {
  const builtin = isBuiltin("metric", value);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    setBusy(true);
    try {
      const resource = {
        name: String(data.get("name")),
        short: String(data.get("short")),
        note: String(data.get("note")),
        expression: String(data.get("expression")),
        dimension: {
          dimension: String(data.get("dimension")) as FormulaDimension,
          min: optionalNumber(data.get("min")),
          max: optionalNumber(data.get("max")),
          step: optionalNumber(data.get("step")),
        },
      };
      if (value) await updateMetric({ id: value.id, ...resource });
      else await createMetric(resource);
      await onSaved();
    } catch (reason: unknown) { setError(errorMessage(reason)); }
    finally { setBusy(false); }
  };
  return (
    <form className="account-form resource-form" onSubmit={submit}>
      <FormShell title={value ? t("编辑指标") : t("新增指标")} busy={busy} error={error}>
        {builtin ? <p className="resource-lock-note">{t("内置指标可以编辑或恢复默认，但不能删除。")}</p> : null}
        <CommonFormulaFields value={value} short />
        <DimensionBounds value={value?.dimension} />
      </FormShell>
    </form>
  );
}

function ThresholdForm({ value, onSaved }: { value?: ThresholdDefinition; onSaved: () => Promise<void> }) {
  const builtin = isBuiltin("threshold", value);
  const [param, setParam] = useState<FormulaParameter | null>(value?.param ?? null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    setBusy(true);
    try {
      const resource = {
        name: String(data.get("name")),
        note: String(data.get("note")),
        expression: String(data.get("expression")),
        param: param ?? undefined,
        notify: optionalNumber(data.get("notify")),
      };
      if (value) await updateThreshold({ id: value.id, ...resource });
      else await createThreshold(resource);
      await onSaved();
    } catch (reason: unknown) { setError(errorMessage(reason)); }
    finally { setBusy(false); }
  };
  return (
    <form className="account-form resource-form" onSubmit={submit}>
      <FormShell title={value ? t("编辑阈值") : t("新增阈值")} busy={busy} error={error}>
        {builtin ? <p className="resource-lock-note">{t("内置阈值可以编辑或恢复默认，但不能删除。")}</p> : null}
        <CommonFormulaFields value={value} />
        <div className="parameter-heading">
          <strong>{t("阈值参数 #0")}</strong>
          <Button className="compact-action" variant="outline" size="sm" type="button" onClick={() => setParam((current) => current ? null : emptyParameter())}>{param ? t("移除参数") : t("添加参数")}</Button>
        </div>
        {param ? <ParameterEditor value={param} onChange={setParam} /> : null}
        <label><span>{t("通知值（可选）")}</span><Input name="notify" type="number" step="any" defaultValue={value?.notify} /></label>
      </FormShell>
    </form>
  );
}

function CommonFormulaFields({ value, short = false, locked = false }: { value?: Resource; short?: boolean; locked?: boolean }) {
  return (
    <>
      <label><span>{t("名称")}</span><Input name="name" maxLength={128} defaultValue={value?.name} readOnly={locked} required /></label>
      {short ? <label><span>{t("短名")}</span><Input name="short" maxLength={32} defaultValue={(value as MetricDefinition | undefined)?.short} required /></label> : null}
      <label><span>{t("说明")}</span><Textarea name="note" rows={3} maxLength={1000} defaultValue={value?.note} readOnly={locked} required /></label>
      <label><span>{t("表达式")}</span><Textarea className="formula-input" name="expression" rows={5} spellCheck={false} defaultValue={value?.expression} readOnly={locked} required /></label>
    </>
  );
}

function DimensionBounds({ value, locked = false }: { value?: MetricDefinition["dimension"]; locked?: boolean }) {
  return (
    <div className="parameter-editor">
      <label><span>{t("维度")}</span><DimensionSelect name="dimension" value={value?.dimension ?? "decimal"} disabled={locked} /></label>
      <div className="form-grid-2">
        <label><span>{t("最小值（可选）")}</span><Input name="min" type="number" step="any" defaultValue={value?.min} readOnly={locked} /></label>
        <label><span>{t("最大值（可选）")}</span><Input name="max" type="number" step="any" defaultValue={value?.max} readOnly={locked} /></label>
        <label><span>{t("步长（可选）")}</span><Input name="step" type="number" step="any" defaultValue={value?.step} readOnly={locked} /></label>
      </div>
    </div>
  );
}

function ParameterEditor({ value, onChange, onRemove, lockStructure = false }: { value: FormulaParameter; onChange: (value: FormulaParameter) => void; onRemove?: () => void; lockStructure?: boolean }) {
  const set = (patch: Partial<FormulaParameter>) => onChange({ ...value, ...patch });
  return (
    <div className="parameter-editor">
      <div className="parameter-editor__top">
        <Input aria-label={t("参数名称")} placeholder={t("参数名称")} value={value.label} readOnly={lockStructure} onChange={(event) => set({ label: event.target.value })} required />
        <DimensionSelect value={value.dimension} disabled={lockStructure} onChange={(dimension) => set({ dimension })} />
        {onRemove ? <button type="button" aria-label={t("删除参数")} onClick={onRemove}><Trash size={14} /></button> : null}
      </div>
      <div className="parameter-editor__values">
        <label><span>{t("最小")}</span><Input type="number" step="any" value={value.min ?? ""} onChange={(event) => set({ min: event.target.value ? Number(event.target.value) : undefined })} /></label>
        <label><span>{t("最大")}</span><Input type="number" step="any" value={value.max ?? ""} onChange={(event) => set({ max: event.target.value ? Number(event.target.value) : undefined })} /></label>
        <label><span>{t("步长")}</span><Input type="number" step="any" value={value.step ?? ""} onChange={(event) => set({ step: event.target.value ? Number(event.target.value) : undefined })} /></label>
        <label><span>{t("默认")}</span><Input type="number" step="any" value={value.default ?? ""} onChange={(event) => set({ default: event.target.value ? Number(event.target.value) : undefined })} /></label>
      </div>
    </div>
  );
}

function DimensionSelect({ name, value, onChange, disabled = false }: { name?: string; value: FormulaDimension; onChange?: (value: FormulaDimension) => void; disabled?: boolean }) {
  const props = onChange
    ? { value, onChange: (event: ChangeEvent<HTMLSelectElement>) => onChange(event.target.value as FormulaDimension) }
    : { defaultValue: value };
  return (
    <NativeSelect name={name} aria-label={t("数值维度")} disabled={disabled} {...props}>
      {DIMENSIONS.map((item) => <option key={item.value} value={item.value}>{item.label}</option>)}
    </NativeSelect>
  );
}

function emptyParameter(): FormulaParameter {
  return { label: "", dimension: "decimal" };
}

function optionalNumber(value: FormDataEntryValue | null): number | undefined {
  const text = value == null ? "" : String(value).trim();
  return text ? Number(text) : undefined;
}
