import type { HedgingRiskView, HedgingSideView, RiskMetricView } from "./api/contracts";
import { t } from "./i18n/index.ts";

// Read-only card projection. Never use this display projection to build execution commands.
export function hedgingSideDisplay(side: HedgingSideView, planned: "buy" | "sell") {
  const position = side.position;
  const quantity = position?.quantity ?? 0;
  const positionDirection = position?.direction;
  const spot = side.leg.market.endsWith("-spot");
  const direction = (value: "buy" | "sell" | null | undefined) => spot ? t("现货") : value === "buy" ? t("多头") : value === "sell" ? t("空头") : t("方向未知");
  const notice = !spot && quantity > 0 && positionDirection != null && positionDirection !== planned
    ? t("计划{0}，实际{1} {2}", [direction(planned), direction(positionDirection), quantity.toLocaleString("en-US", { maximumFractionDigits: 8 })]) : null;
  return {
    ...side,
    position,
    risk: side.risk,
    directionLabel: !position ? t("未同步") : position.quantity === 0 ? t("无持仓") : direction(position.direction),
    notice,
  };
}

export function accountRiskDisplay(risk: HedgingRiskView | undefined) {
  const ratio = risk?.accountMetrics.find((metric) => ["account_maintenance_ratio", "account_equity_to_maintenance"].includes(metric.kind));
  const amount = risk?.accountMetrics.find((metric) => metric.kind === "maintenance_margin_amount");
  return {
    text: ratio ? riskText(ratio) : t("暂无比率"),
    title: ratio ? riskTitle(ratio) : t("当前账户风险快照未提供比率，不代表账户无持仓或其他数据未同步。{0}", [amount ? t("已返回维持保证金金额：{0}；不能用金额代替比率。", [riskText(amount)]) : ""]),
  };
}

function adlPercent(value: number): string {
  return `${Number(value.toFixed(2))}%`;
}

function adlTitle(metric: RiskMetricView): string | null {
  const value = metric.value ?? t("不可用");
  if (metric.kind === "adl_rank0_to4") {
    return t("ADL 原生 0–4 等级 {0}；显示为原始等级 ÷ 4 × 100%（最多两位小数）。这是 ADL 等级百分比，越高越靠前，不是爆仓概率。", [value]);
  }
  if (metric.kind === "adl_rank1_to5") {
    return t("ADL 原生 1–5 等级 {0}；显示为原始等级 ÷ 5 × 100%（最多两位小数）。这是 ADL 等级百分比，越高越靠前，不是爆仓概率。", [value]);
  }
  if (metric.kind === "adl_fraction") {
    return t("ADL 原生 0–1 排位值 {0}；显示为原始值 × 100%（最多两位小数）。这是 ADL 排位百分比，越高越靠前，不是爆仓概率。", [value]);
  }
  return null;
}

export function riskText(metric: RiskMetricView | null | undefined): string {
  if (!metric) return t("未采集");
  if (metric.status === "stale") return t("已过期");
  if (metric.status !== "fresh" || metric.value == null) return t("不可用");
  const value = Number(metric.value);
  if (!Number.isFinite(value)) return t("不可用");
  if (metric.kind === "adl_rank0_to4") return adlPercent(value / 4 * 100);
  if (metric.kind === "adl_rank1_to5") return adlPercent(value / 5 * 100);
  if (metric.kind === "adl_fraction") return adlPercent(value * 100);
  if (metric.kind === "maintenance_margin_amount") return `${value.toLocaleString("en-US", { maximumFractionDigits: 4 })} ${metric.currency ?? ""}`.trim();
  if (["maintenance_margin_rate", "account_maintenance_ratio", "account_equity_to_maintenance", "liquidation_distance"].includes(metric.kind)) {
    return `${(value * 100).toFixed(2)}%`;
  }
  return value.toLocaleString("en-US", { maximumFractionDigits: 8 });
}

export function positionRiskText(risk: HedgingRiskView | undefined, metric: RiskMetricView | null | undefined, kind = metric?.kind): string {
  if (risk?.positionState === "flat") return t("无持仓");
  if (risk?.positionState === "not_applicable") return t("不适用");
  if (!risk || risk.positionState === "unavailable") return t("未同步");
  if ((!metric || metric.status === "unavailable" || metric.value == null) && metric?.status !== "stale") {
    if (kind === "liquidation_price") return t("交易所未提供");
    if (kind === "liquidation_distance") return risk.positionMetrics?.some((item) => item.kind === "liquidation_price" && item.status === "fresh" && Number(item.value) > 0) ? t("缺有效标记价") : t("缺有效强平价");
  }
  return riskText(metric);
}

export function positionRiskTitle(risk: HedgingRiskView | undefined, metric: RiskMetricView | null | undefined, kind = metric?.kind): string {
  if (risk?.positionState === "flat") return t("账户权威数据已确认该方向数量为 0；无持仓，强平价、持仓 MMR 和 ADL 不适用。账户级风险单独展示。");
  if (risk?.positionState === "not_applicable") return t("该市场不适用合约持仓风险指标。");
  if (!risk || risk.positionState === "unavailable") return t("尚未取得该仓位的权威同步结果，不代表数量为 0；请查看账户同步状态。");
  if (kind === "liquidation_price" && (!metric || metric.value == null)) return t("交易所未返回有效的单仓强平价格；全仓或组合保证金账户可能不提供该值，不自行估算。");
  if (kind === "liquidation_distance" && (!metric || metric.value == null)) return t("需要同一持仓的有效强平价与新鲜标记价才能计算距离；缺少任一项时不补零。");
  return riskTitle(metric);
}

export function riskTitle(metric: RiskMetricView | null | undefined): string {
  if (!metric) return t("尚无该指标的官方数据；缺失不代表安全。");
  const basis = adlTitle(metric) ?? (metric.kind === "account_equity_to_maintenance" ? t("账户权益 / 维持保证金，越小风险越高。")
    : metric.kind === "account_maintenance_ratio" ? t("账户维持保证金风险比，越大风险越高；分母及跨保证金池汇总方式以来源为准，不能当成单仓 MMR。")
    : metric.kind === "liquidation_distance" ? t("多仓 (标记价−强平价)/标记价；空仓 (强平价−标记价)/标记价。不是概率，全仓强平价可能随其他持仓变化。")
    : t("交易所原始口径，不以账户归一化风险值替代。"));
  const mode = metric.margin_mode ? t("；保证金模式：{0}", [({ cash: t("现货"), cross: t("全仓"), isolated: t("逐仓"), portfolio: t("组合"), unknown: t("未知") })[metric.margin_mode]]) : "";
  const reference = metric.reference_observed_at_ns ? t("；档位规则：{0}（有效期 15 分钟）", [new Date(metric.reference_observed_at_ns / 1_000_000).toLocaleTimeString()]) : "";
  return t("{0} 来源：{1}{2}；观测：{3}（有效期 90 秒）{4}；{5}", [basis, metric.source, mode, new Date(metric.observed_at_ns / 1_000_000).toLocaleTimeString(), reference, metric.status === "stale" ? t("数据已过期") : ""]);
}
