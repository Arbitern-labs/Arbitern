import assert from "node:assert/strict";
import { registerHooks } from "node:module";

registerHooks({ resolve(specifier, context, nextResolve) {
  return nextResolve(specifier.startsWith(".") && !/\.\w+$/.test(specifier) ? `${specifier}.ts` : specifier, context);
} });
const { positionAmountQuoteUnit, ratioToRegressionPercent, regressionPercentToRatio, ratioInputText, ratioInputRaw } = await import("../web/control-ui/src/futuresRatio.ts");

const spread = ratioToRegressionPercent(99, 100);
assert(Math.abs(spread - (200 / 199)) < 1e-12);
assert(Math.abs(regressionPercentToRatio(spread, 100) - 99) < 1e-10);
assert.equal(ratioToRegressionPercent(0, 100), null);
assert.equal(regressionPercentToRatio(-200, 100), null);

for (const [a, b] of [["USDT", "USDC"], ["usdc", "usdt"]]) {
  assert.equal(positionAmountQuoteUnit(a, b, true), "USDT/USDC（名义）");
  assert.equal(positionAmountQuoteUnit(a, b, false), null);
}
for (const fr of [true, false]) {
  assert.equal(positionAmountQuoteUnit("usdt", "USDT", fr), "USDT");
  for (const [a, b] of [["", ""], ["USDT", undefined], ["USD", "USDC"], ["BTC", "USDT"]]) {
    assert.equal(positionAmountQuoteUnit(a, b, fr), null);
  }
}

for (const invalid of ["", " ", null, undefined, -200, 200, 201]) {
  assert.equal(regressionPercentToRatio(invalid, 10), null);
}
assert.equal(regressionPercentToRatio(0, 10), 10);
assert(Math.abs(ratioToRegressionPercent(7.293558149589278, 10) - 31.3) < 1e-12);
assert(Math.abs(ratioToRegressionPercent(7.414018284719199, 10) - 29.7) < 1e-12);

const rawRatio = "0.016800000000000123";
assert.equal(ratioInputText(rawRatio, ""), rawRatio);
assert.equal(ratioInputRaw(ratioInputText(rawRatio, ""), ""), rawRatio);

// CL's saved value must be displayed honestly, never silently migrated to 0.0226.
assert.equal(ratioInputText("0.7969451931716083", ""), "0.7969451931716083");
assert.equal(ratioInputRaw("22.6", ""), "22.6");
assert.equal(ratioInputText("46.2", "46.2"), "0");
assert.equal(ratioInputRaw("0", "46.2"), "46.2");
for (const invalid of ["0", "-1", "", "NaN", "Infinity"]) {
  assert.equal(ratioInputRaw(invalid, ""), null);
}
assert.equal(ratioInputRaw("200", "1"), null);
assert.equal(ratioInputText("0.009", "0.01"), "10.52631579");
assert(Math.abs(Number(ratioInputRaw("10.526315789473683", "0.01")) - 0.009) < 1e-15);
// Known working SKHY percentage configuration keeps the same raw baseline.
assert.equal(ratioInputText("7.094017094017094", "10"), "34");
console.log("FR raw/percentage modes, raw regression units and precision checks passed");
