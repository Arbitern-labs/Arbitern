import assert from "node:assert/strict";
import { strategyCoinSymbols, strategyCoinLabel, hedgingCoinLabel, resolveStrategyMarket, exactCatalogMarkets } from "../web/control-ui/src/strategyMarkets.ts";

assert.deepEqual(strategyCoinSymbols(" xau-cl "), ["XAU", "CL"]);
assert.deepEqual(strategyCoinSymbols("btc"), ["BTC", "BTC"]);
assert.deepEqual(strategyCoinSymbols(" xau - cl "), ["XAU", "CL"]);
assert.deepEqual(strategyCoinSymbols("BTC-USDT-SWAP - ETH-USDT-SWAP"), ["BTC-USDT-SWAP", "ETH-USDT-SWAP"]);
for (const input of ["", "XAU-", "-CL", "A-B-C", "BTC ETH", "XAU / CL", "XAU/CL", "BTC/USDT", "BTC-USDT-SWAP / ETH-USDT-SWAP"]) {
  assert.equal(strategyCoinSymbols(input), null, input);
}
assert.equal(strategyCoinLabel("XAU", "CL"), "XAU - CL");
assert.equal(strategyCoinLabel("BTC", "BTC"), "BTC");
const record = {
  name: "CL-PAXG",
  hedging: { long: { pair: "XAUUSDT" }, short: { pair: "CLUSDT" } },
  long: { pair: { base: "XAU" } }, short: { pair: { base: "CL" } },
};
assert.equal(hedgingCoinLabel(record), "XAU - CL", "stale custom names must not determine the displayed trading pair");
assert.equal(hedgingCoinLabel({ ...record, long: { pair: null }, short: { pair: null } }), "XAUUSDT - CLUSDT");
const market = (instrument, base_asset, quote_asset = "USDT", kind = "contract", venue = "binance") =>
  ({ instrument, base_asset, quote_asset, kind, venue, market_type: kind === "spot" ? "spot" : "usdm_futures" });
const items = [market("XAUUSDT", "XAU"), market("XAUUSDC", "XAU", "USDC"), market("CLUSDT", "CL"),
  market("XAUUSDT", "XAU", "USDT", "spot"), market("XAU-USDT-SWAP", "XAU", "USDT", "contract", "okx"),
  market("XAUTUSDT", "XAUT"), market("XAUUSDT_260925", "XAU_DELIVERY")];
assert.equal(resolveStrategyMarket("XAU", "binance", "contract", items).instrument, "XAUUSDT");
assert.equal(resolveStrategyMarket("CL", "binance", "contract", items).instrument, "CLUSDT");
assert.equal(resolveStrategyMarket("XAU", "binance", "spot", items).kind, "spot");
assert.equal(resolveStrategyMarket("XAU", "okx", "contract", items).instrument, "XAU-USDT-SWAP");
assert.equal(resolveStrategyMarket("XAUUSDC", "binance", "contract", items).quote_asset, "USDC");
assert.throws(() => resolveStrategyMarket("GOLD", "binance", "contract", items), /未找到/);
assert.throws(() => resolveStrategyMarket("CL", "binance", "spot", items), /未找到/);
assert.throws(() => resolveStrategyMarket("XAU", "binance", "contract", [...items, market("XAUUSDT_260925", "XAU")]), /多个产品/);
assert.equal(resolveStrategyMarket("XAU", "binance", "contract", [items[1]]).quote_asset, "USDC");
assert.equal(exactCatalogMarkets("XAU", "binance", "contract", items).length, 2, "exact catalog lookup still sees ambiguous native contracts");
console.log("strategy market matching checks passed");

const { mappedStrategySymbol, strategyCoinName } = await import("../web/control-ui/src/strategyMarkets.ts");
const mappings = [{ id: "mapping-1", venue: "hyperliquid", kind: "contract", original_name: "xyz:SKHX", unified_name: "SKHYNIX" }];
const native = market("xyz:SKHX", "SKHX", "USDC", "contract", "hyperliquid");
assert.equal(mappedStrategySymbol(" skhynix ", "hyperliquid", "contract", mappings), "xyz:SKHX");
assert.equal(mappedStrategySymbol("SKHYNIX", "binance", "contract", mappings), "SKHYNIX");
assert.equal(mappedStrategySymbol("SKHYNIX", "hyperliquid", "spot", mappings), "SKHYNIX");
assert.equal(mappedStrategySymbol("XYZ:SKHX", "hyperliquid", "contract", mappings), "XYZ:SKHX");
assert.equal(resolveStrategyMarket(mappedStrategySymbol("SKHYNIX", "hyperliquid", "contract", mappings), "hyperliquid", "contract", [native]).instrument, "xyz:SKHX");
assert.equal(strategyCoinName(native, mappings), "SKHYNIX");
assert.equal(strategyCoinName(native, []), "SKHX");
assert.throws(() => resolveStrategyMarket(mappedStrategySymbol("SKHYNIX", "hyperliquid", "contract", []), "hyperliquid", "contract", [native]), /未找到/);
console.log("saved coin name mapping checks passed");
