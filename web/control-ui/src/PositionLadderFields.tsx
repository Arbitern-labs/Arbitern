import { useEffect, useRef, useState, type ReactNode } from "react";
import type { PositionLadder, PositionLadderStep } from "./api/contracts";
import { ratioInputText, ratioInputRaw } from "./futuresRatio";
import { addDecimal, halfDecimal, shiftDecimal, spreadValueForDisplay, spreadValueToBps, type SpreadInputUnit } from "./spreadUnits";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Checkbox } from "antd";
import { Req, UnitField } from "./ui/FormField";
import "./position-ladder.css";
import { t } from "./i18n";

const MAX_ROWS = 500;
type LadderSide = "open" | "close";

interface DraftStep {
  id: number;
  threshold: string;
  rawThreshold?: string;
  targetNotional: string;
  budgetPart?: 0 | 1 | 2;
}

export interface PositionLadderFieldsProps {
  defaultValue?: PositionLadder | null;
  futuresRatio?: boolean;
  unit?: SpreadInputUnit;
  regressionRatio?: string | null;
  defaultEnabled?: boolean;
  positionLimit: string;
  baseThresholds: Record<LadderSide, string>;
  singleInputs: Record<LadderSide, ReactNode>;
  disableOpen?: boolean;
  disableClose?: boolean;
}

function displayRows(
  steps: PositionLadderStep[],
  futuresRatio: boolean,
  unit: SpreadInputUnit,
  regressionRatio: string,
  nextId: () => number,
): DraftStep[] {
  return steps.map((step) => ({
    id: nextId(),
    threshold: futuresRatio
      ? ratioInputText(String(step.threshold), regressionRatio)
      : spreadValueForDisplay(String(step.threshold), unit),
    ...(futuresRatio ? { rawThreshold: String(step.threshold) } : {}),
    targetNotional: String(step.target_notional),
  }));
}

export function PositionLadderFields({
  defaultValue,
  futuresRatio = false,
  unit = "percent",
  regressionRatio = "",
  defaultEnabled = false,
  positionLimit,
  baseThresholds,
  singleInputs,
  disableOpen = false,
  disableClose = false,
}: PositionLadderFieldsProps) {
  const nextIdRef = useRef(0);
  const effectiveRegressionRatio = String(regressionRatio ?? "").trim();
  const rawRatioMode = futuresRatio && !effectiveRegressionRatio;
  const defaultRows = (side: LadderSide): DraftStep[] => {
    const first = futuresRatio
      ? ratioInputText(baseThresholds[side], effectiveRegressionRatio)
      : spreadValueForDisplay(baseThresholds[side], unit);
    const other = futuresRatio
      ? ratioInputText(baseThresholds[side === "open" ? "close" : "open"], effectiveRegressionRatio)
      : spreadValueForDisplay(baseThresholds[side === "open" ? "close" : "open"], unit);
    const negativeOther = other.startsWith("-") ? other.slice(1) : `-${other}`;
    const difference = addDecimal(first, negativeOther);
    const step = difference && difference !== "0" ? difference : side === "open" ? "1" : "-1";
    return [first, addDecimal(first, step)].map((threshold, index) => ({
      id: nextIdRef.current++, threshold,
      ...(futuresRatio ? { rawThreshold: index === 0 ? baseThresholds[side] : ratioInputRaw(threshold, effectiveRegressionRatio) ?? "" } : {}),
      targetNotional: "", budgetPart: index === 0 ? 1 : side === "open" ? 2 : 0,
    }));
  };
  const [rows, setRows] = useState<Record<LadderSide, DraftStep[]>>(() => {
    const nextId = () => nextIdRef.current++;
    return {
      open: defaultValue?.open.length ? displayRows(defaultValue.open, futuresRatio, unit, effectiveRegressionRatio, nextId) : defaultRows("open"),
      close: defaultValue?.close.length ? displayRows(defaultValue.close, futuresRatio, unit, effectiveRegressionRatio, nextId) : defaultRows("close"),
    };
  });
  const [enabled, setEnabled] = useState<Record<LadderSide, boolean>>(() => ({
    open: Boolean(defaultValue?.open.length) || (defaultValue == null && defaultEnabled),
    close: Boolean(defaultValue?.close.length) || (defaultValue == null && defaultEnabled),
  }));
  const previousUnitRef = useRef(unit);

  useEffect(() => {
    if (futuresRatio) {
      previousUnitRef.current = unit;
      return;
    }
    if (previousUnitRef.current === unit) return;
    const previousUnit = previousUnitRef.current;
    setRows((current) => ({
      open: current.open.map((row) => ({
        ...row,
        threshold: spreadValueForDisplay(spreadValueToBps(row.threshold, previousUnit), unit),
      })),
      close: current.close.map((row) => ({
        ...row,
        threshold: spreadValueForDisplay(spreadValueToBps(row.threshold, previousUnit), unit),
      })),
    }));
    previousUnitRef.current = unit;
  }, [futuresRatio, unit]);

  useEffect(() => {
    if (!futuresRatio) return;
    const recalculate = (sideRows: DraftStep[]) => sideRows.map((row) => {
      const rawThreshold = row.rawThreshold ?? "";
      return rawThreshold ? { ...row, threshold: ratioInputText(rawThreshold, effectiveRegressionRatio) } : row;
    });
    setRows((current) => ({
      open: recalculate(current.open),
      close: recalculate(current.close),
    }));
  }, [effectiveRegressionRatio, futuresRatio]);

  const updateRow = (side: LadderSide, id: number, patch: Partial<DraftStep>) => {
    setRows((current) => ({
      ...current,
      [side]: current[side].map((row) => row.id === id ? { ...row, ...patch } : row),
    }));
  };

  const updateThreshold = (side: LadderSide, id: number, threshold: string) => {
    if (!futuresRatio) {
      updateRow(side, id, { threshold });
      return;
    }
    const rawThreshold = ratioInputRaw(threshold, effectiveRegressionRatio);
    updateRow(side, id, { threshold, rawThreshold: rawThreshold == null ? "" : String(rawThreshold) });
  };

  const toggleSide = (side: LadderSide, checked: boolean) => {
    setEnabled((current) => ({ ...current, [side]: checked }));
    if (checked) {
      setRows((current) => current[side].length > 0 ? current : {
        ...current,
        [side]: defaultRows(side),
      });
    }
  };

  const addRow = (side: LadderSide, atStart = false) => {
    setRows((current) => {
      if (current[side].length >= MAX_ROWS) return current;
      const row = { id: nextIdRef.current++, threshold: "", ...(futuresRatio ? { rawThreshold: "" } : {}), targetNotional: "" };
      return { ...current, [side]: atStart ? [row, ...current[side]] : [...current[side], row] };
    });
  };

  const removeRow = (side: LadderSide, id: number) => {
    const removesLastRow = rows[side].length === 1 && rows[side][0]?.id === id;
    setRows((current) => ({
      ...current,
      [side]: current[side].filter((row) => row.id !== id),
    }));
    if (removesLastRow) setEnabled((current) => ({ ...current, [side]: false }));
  };

  const amount = (row: DraftStep): string => row.budgetPart === undefined ? row.targetNotional
    : row.budgetPart === 0 ? "0" : row.budgetPart === 1 ? halfDecimal(positionLimit) : shiftDecimal(positionLimit, 0);
  const serializeRows = (side: LadderSide): PositionLadderStep[] => rows[side].map((row) => ({
    threshold: futuresRatio ? (row.rawThreshold ?? "") : spreadValueToBps(row.threshold, unit),
    target_notional: amount(row),
  }));
  const serialized = enabled.open || enabled.close
    ? JSON.stringify({ open: enabled.open ? serializeRows("open") : [], close: enabled.close ? serializeRows("close") : [] })
    : "null";

  const renderSide = (side: LadderSide, label: string) => {
    const sideRows = rows[side];
    const thresholdUnit = rawRatioMode ? t("比值") : unit === "bps" && !futuresRatio ? "bps" : "%";
    const amountLabel = side === "open" ? t("最大持仓") : t("最小持仓");
    const direction = side === "open" ? t("↑ 递增") : t("↓ 递减");
    const thresholdDirection = rawRatioMode ? (side === "open" ? t("↓ 递减") : t("↑ 递增")) : direction;
    return (
      <section className="position-ladder-fields__side" data-side={side} aria-label={t("{0}阶梯", [label])}>
        <div className="strategy-form-row position-ladder-fields__side-header">
          <span className="strategy-form-row__label"><Req />{label}{futuresRatio ? t("条件") : t("价差")}</span>
          <div className="position-ladder-fields__toggles">
            <label className="strategy-checkbox-line"><input type="checkbox"
              name={side === "open" ? "disable_open" : "disable_close"}
              defaultChecked={side === "open" ? disableOpen : disableClose} />{side === "open" ? t("禁开") : t("禁清")}</label>
            <Checkbox checked={enabled[side]} aria-label={t("启用{0}仓位阶梯", [label])}
              onChange={(event) => toggleSide(side, event.target.checked)}>{t("梯度")}</Checkbox>
          </div>
        </div>
        {enabled[side] ? <>
        <div className="position-ladder-fields__direction">
          <strong>1 → {sideRows.length}  {t("阶段")}</strong>
          <span>{rawRatioMode ? t("比值") : futuresRatio ? t("百分比") : t("价差")} {thresholdDirection} · {amountLabel} {direction}</span>
        </div>
        <div className="position-ladder-fields__rows">
          {sideRows.map((row, index) => (
            <div
              className="position-ladder-fields__row"
              key={row.id}
            >
              <span className="position-ladder-fields__stage">{t("{0}阶段", [index + 1])}</span>
              <UnitField unit={thresholdUnit}>
                <Input
                  aria-label={t("{0}第{1}行阈值（{2}）", [label, index + 1, thresholdUnit])}
                  key={`${rawRatioMode}-${effectiveRegressionRatio}`}
                  type="number"
                  min={rawRatioMode ? "0" : futuresRatio ? "-200" : undefined}
                  max={futuresRatio && !rawRatioMode ? "200" : undefined}
                  step="any"
                  required
                  value={row.threshold}
                  ref={(element) => element?.input?.setCustomValidity(
                    futuresRatio && row.threshold.trim() && ratioInputRaw(row.threshold, effectiveRegressionRatio) == null
                      ? rawRatioMode ? t("比值必须大于 0") : t("百分比必须严格介于 -200 和 200 之间") : "",
                  )}
                  onChange={(event) => updateThreshold(side, row.id, event.target.value)}
                />
              </UnitField>
              <label className="position-ladder-fields__amount">
              <span>{amountLabel}</span>
              <UnitField unit={t("计价币")}>
                <Input
                  aria-label={t("{0}第{1}行目标仓位金额", [label, index + 1])}
                  type="number"
                  min="0"
                  step="any"
                  required
                  value={amount(row)}
                  placeholder={t("先填仓位限额")}
                  onChange={(event) => updateRow(side, row.id, { targetNotional: event.target.value, budgetPart: undefined })}
                />
              </UnitField>
              </label>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="position-ladder-fields__remove"
                aria-label={t("删除{0}第{1}行", [label, index + 1])}
                title={t("删除{0}第{1}行", [label, index + 1])}
                onClick={() => removeRow(side, row.id)}
              >
                <span aria-hidden="true">⊖</span>
              </Button>
            </div>
          ))}
        </div>
        <div className="position-ladder-fields__actions">
          <Button type="button" variant="outline" size="sm" aria-label={t("新增{0}阶梯行", [label])}
            onClick={() => addRow(side)} disabled={sideRows.length >= MAX_ROWS}>{t("＋ 添加")}</Button>
          <Button type="button" variant="outline" size="sm" aria-label={t("顶部插入{0}阶梯行", [label])}
            onClick={() => addRow(side, true)} disabled={sideRows.length >= MAX_ROWS}>{t("↑ 顶部插入")}</Button>
          <small>{sideRows.length}/{MAX_ROWS}</small>
        </div>
        <small className="position-ladder-fields__hint">{rawRatioMode
          ? side === "open" ? t("比值小于阶段阈值时开仓；金额是累计持仓上限，仍须满足两腿最低下单要求。") : t("比值大于当前持仓对应阶段的阈值时减仓；金额是减仓后保留额，0 表示清仓。")
          : side === "open"
          ? t("价差大于阶段阈值时开仓；金额是累计持仓上限。每次增仓都须满足两腿各自的最低下单要求，因此剩余上限可能不足一批；是否可执行按实时行情检查，平仓按单独规则判断。")
          : t("价差小于当前持仓对应阶段的阈值时减仓；金额是减仓后保留额，0 表示清仓。")}</small>
        </> : <div className="position-ladder-fields__single">{singleInputs[side]}</div>}
      </section>
    );
  };

  return (
    <div className="position-ladder-fields">
      {renderSide("open", t("开仓"))}
      {renderSide("close", t("清仓"))}
      <input type="hidden" name="position_ladder" value={serialized} />
    </div>
  );
}
