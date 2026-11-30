// Pure UI formatting regression; no network, credentials or trading actions.
import assert from "node:assert/strict";
import { accountRiskDisplay, hedgingSideDisplay, positionRiskText, positionRiskTitle, riskText, riskTitle } from "../web/control-ui/src/risk-display.ts";

const metric = (kind, value, status = "fresh") => ({ kind, value, status, currency: null, observed_at_ns: 1_000_000_000, source: "fixture" });
assert.equal(riskText(metric("maintenance_margin_rate", "0.015")), "1.50%");
assert.equal(riskText({ ...metric("maintenance_margin_amount", "12.5"), currency: "USD" }), "12.5 USD");
assert.equal(riskText(metric("account_equity_to_maintenance", "3.377")), "337.70%");
assert.equal(riskText(metric("adl_rank1_to5", "3")), "60%");
assert.equal(riskText(metric("adl_rank1_to5", "1")), "20%");
assert.equal(riskText(metric("adl_rank0_to4", "3")), "75%");
assert.equal(riskText(metric("adl_rank0_to4", "0")), "0%");
assert.equal(riskText(metric("adl_fraction", "0.7")), "70%");
assert.equal(riskText(metric("adl_fraction", "0.057")), "5.7%");
assert.equal(riskText(metric("adl_fraction", "0.123456")), "12.35%");
assert.equal(riskText(metric("adl_rank1_to5", "3", "stale")), "已过期");
assert.equal(riskText(metric("adl_fraction", null)), "不可用");
assert.equal(riskText(metric("liquidation_distance", "-0.1")), "-10.00%");
assert.equal(riskText(metric("maintenance_margin_rate", "0.015", "stale")), "已过期");
assert.equal(riskText(metric("maintenance_margin_rate", null)), "不可用");
assert.equal(riskText(undefined), "未采集");
assert.equal(positionRiskText({ positionState: "flat" }, metric("adl_fraction", "0.7")), "无持仓");
assert.equal(positionRiskText({ positionState: "unavailable" }, undefined), "未同步");
assert.equal(positionRiskText({ positionState: "active" }, undefined), "未采集");
assert.equal(positionRiskText({ positionState: "active" }, metric("adl_fraction", "0.057")), "5.7%");
assert.match(positionRiskTitle({ positionState: "flat" }, undefined), /已确认.*数量为 0/);
assert.match(positionRiskTitle({ positionState: "unavailable" }, undefined), /不代表数量为 0/);
assert.equal(positionRiskText({ positionState: "not_applicable" }, undefined), "不适用");
assert.match(riskTitle(metric("account_equity_to_maintenance", "3.377")), /越小风险越高/);
assert.equal(riskText(metric("account_maintenance_ratio", "0.015")), "1.50%");
assert.match(riskTitle(metric("account_maintenance_ratio", "0.015")), /汇总方式以来源为准/);
assert.match(riskTitle(metric("account_maintenance_ratio", "0.015")), /不能当成单仓 MMR/);
assert.match(riskTitle(metric("adl_rank0_to4", "3")), /原生 0–4 等级 3.*原始等级 ÷ 4 × 100%.*不是爆仓概率/);
assert.match(riskTitle(metric("adl_rank1_to5", "3")), /原生 1–5 等级 3.*原始等级 ÷ 5 × 100%.*不是爆仓概率/);
assert.match(riskTitle(metric("adl_fraction", "0.057")), /原生 0–1 排位值 0\.057.*原始值 × 100%.*不是爆仓概率/);
const flatRisk = { positionState: "flat", positionMetrics: [], accountMetrics: [], liquidationDistance: null };
const activeRisk = { ...flatRisk, positionState: "active", positionMetrics: [metric("maintenance_margin_rate", "0.015")] };
const position = (direction, quantity) => ({ direction, quantity, notional: quantity * 100, pair: "BTCUSDT", liqPrice: null });
const side = { leg: { market: "binance-futures" }, position: position("sell", 0), risk: flatRisk, observedPositions: [
  { position: position("sell", 0), risk: flatRisk }, { position: position("buy", 3), risk: activeRisk },
] };
const opposite = hedgingSideDisplay(side, "sell");
assert.equal(opposite.position.quantity, 0, "a card with zero allocated position must remain zero");
assert.equal(opposite.directionLabel, "无持仓");
assert.equal(opposite.risk, flatRisk, "risk must remain the card side risk");
assert.equal(opposite.notice, null, "another account direction must not warn this card");
assert.equal(side.position.quantity, 0, "read-only display must not mutate execution position");
const own = hedgingSideDisplay({ ...side, position: position("sell", 2), risk: activeRisk }, "sell");
assert.equal(own.position.quantity, 2, "the card uses its own allocated position");
assert.equal(own.directionLabel, "空头");
assert.equal(own.notice, null, "the card's planned direction is not a mismatch");
const wrongPlan = hedgingSideDisplay({ ...side, position: position("sell", 2), risk: activeRisk }, "buy");
assert.equal(wrongPlan.directionLabel, "空头");
assert.match(wrongPlan.notice, /计划多头，实际空头 2/, "direction warnings use the card position");
const cards = [
  hedgingSideDisplay({ ...side, position: position("buy", 1), risk: activeRisk }, "buy"),
  hedgingSideDisplay({ ...side, position: position("sell", 2), risk: activeRisk }, "sell"),
];
assert.deepEqual(cards.map(({ position: value }) => value.quantity), [1, 2], "two cards keep separate allocated quantities");
assert.equal(hedgingSideDisplay({ ...side, observedPositions: [] }, "sell").position.quantity, 0, "empty account observations do not replace the card position");
assert.equal(hedgingSideDisplay({ ...side, observedPositions: [side.observedPositions[0]] }, "sell").directionLabel, "无持仓");
assert.equal(hedgingSideDisplay({ ...side, observedPositions: [
  { position: position("buy", 0), risk: flatRisk }, { position: position("sell", 0), risk: flatRisk },
] }, "sell").notice, null, "confirmed zero positions never cause a direction warning");
assert.equal(hedgingSideDisplay({ ...side, observedPositions: undefined, position: position("sell", 2) }, "buy").directionLabel, "空头", "legacy and OneWay Sell still preserve direction and positive quantity");
assert.equal(hedgingSideDisplay({ ...side, position: position(null, 2), observedPositions: [{ position: position("sell", 3), risk: activeRisk }] }, "buy").directionLabel, "方向未知");
assert.equal(hedgingSideDisplay({ ...side, leg: { market: "binance-spot" } }, "sell").notice, null, "cash holdings are not a contract direction mismatch");
assert.equal(accountRiskDisplay(activeRisk).text, "暂无比率");
assert.match(accountRiskDisplay({ ...activeRisk, accountMetrics: [{ ...metric("maintenance_margin_amount", "2"), currency: "USD" }] }).title, /2 USD.*不能用金额代替比率/);
assert.equal(accountRiskDisplay({ ...activeRisk, accountMetrics: [metric("account_maintenance_ratio", "0.015", "stale")] }).text, "已过期");
console.log("risk display: ADL percentages, missing/stale/flat states and actual position direction passed");

assert.equal(positionRiskText(activeRisk, null, "liquidation_price"), "交易所未提供");
assert.equal(positionRiskText(activeRisk, null, "liquidation_distance"), "缺有效强平价");
assert.equal(positionRiskText({ ...activeRisk, positionMetrics: [metric("liquidation_price", "10")] }, null, "liquidation_distance"), "缺有效标记价");
assert.equal(positionRiskText(activeRisk, metric("liquidation_price", "10", "stale")), "已过期");
