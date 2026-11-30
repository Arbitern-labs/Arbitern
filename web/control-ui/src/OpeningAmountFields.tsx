import { useEffect, useId, useMemo, useState } from "react";
import type { DecimalString, HedgingLeg } from "./api/contracts";
import { getMinimumPairOrderAmount } from "./api/control-api";
import { Input } from "@/components/ui/input";
import { Req, UnitField } from "./ui/FormField";
import "./OpeningAmountFields.css";
import { t } from "./i18n";

export interface OpeningAmountDefaults {
  max_position_notional?: number | DecimalString | null;
}

export interface OpeningAmountFieldsProps {
  defaults?: OpeningAmountDefaults;
  long: Pick<HedgingLeg, "market" | "pair"> | null;
  short: Pick<HedgingLeg, "market" | "pair"> | null;
  valueRatio?: number | DecimalString;
  futuresRatio?: boolean;
  onPositionLimitChange?: (value: string) => void;
}

export function OpeningAmountFields({ defaults, long, short, valueRatio, futuresRatio = false, onPositionLimitChange }: OpeningAmountFieldsProps) {
  const hintId = useId();
  const query = useMemo(() => long && short ? [
    { market: long.market, pair: long.pair }, { market: short.market, pair: short.pair },
  ] : null,
    [long?.market, long?.pair, short?.market, short?.pair]);
  const key = JSON.stringify({ query, valueRatio: String(valueRatio) });
  const [snapshot, setSnapshot] = useState<{ key: string; amount: string | null } | null>(null);

  useEffect(() => {
    if (!query) return;
    const controller = new AbortController();
    // Defer until mount settles so StrictMode's discarded effect makes no REST request.
    const timer = window.setTimeout(() => {
      void getMinimumPairOrderAmount(query[0], query[1], controller.signal, valueRatio).then((amount) => {
        if (!controller.signal.aborted) setSnapshot({ key, amount });
      }).catch(() => {
        if (!controller.signal.aborted) {
          setSnapshot({ key, amount: null });
        }
      });
    }, 0);
    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [query, key, valueRatio]);

  // Changed legs never inherit the previous pair's limit, including during an in-flight read.
  const preview = snapshot?.key === key ? snapshot : null;
  const minimum = preview?.amount ?? "0.00000001";
  return (
    <>
      <div className="strategy-amount-grid">
        <label className="strategy-form-row strategy-amount-row strategy-amount-row--position">
          <span className="strategy-form-row__label"><Req />{t("仓位限额")}</span>
          <span className="strategy-form-row__control">
            <UnitField unit={t("计价币")}>
              <Input
                name="max_position_notional"
                type="number"
                min={minimum}
                step="any"
                defaultValue={defaults?.max_position_notional ?? ""}
                onChange={(event) => onPositionLimitChange?.(event.target.value)}
                required
                aria-describedby={query ? hintId : undefined}
              />
            </UnitField>
          </span>
        </label>
      </div>
      {query ? (
        <span id={hintId} className="opening-amount-minimum" role="status" aria-label={t("动态开仓最低金额参考")}>
          {preview?.amount ? t("当前市场的{0}开仓最低参考为 {1} 计价币。填写更低金额也无法绕过交易所要求；实际开仓按实时行情再次检查，平仓按单独规则判断。", [futuresRatio ? t("较大腿") : t("逐腿限额"), preview.amount])
            : preview ? t("暂时无法获取开仓最低金额参考；实际开仓仍按交易所要求检查，平仓按单独规则判断。") : t("正在查询当前开仓最低金额参考…")}
        </span>
      ) : null}
    </>
  );
}
