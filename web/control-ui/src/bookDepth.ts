import type { TickMarketDebugView } from "./api/contracts";
import { t } from "./i18n";

export function hasAssumedDepth(venue: string, marketType: string): boolean {
  return venue === "gate" && marketType === "stock";
}

export function assumedDepthLabel(): string {
  return t("假定量");
}

export function displayTickValues(market: TickMarketDebugView): TickMarketDebugView["values"] {
  const [venue, marketType] = market.pair?.split(":") ?? [];
  if (!hasAssumedDepth(venue, marketType)) return market.values;
  return market.values.map((row) => (
    row.tick_type === "bid-size" || row.tick_type === "ask-size"
      ? { ...row, value: assumedDepthLabel() }
      : row
  ));
}
