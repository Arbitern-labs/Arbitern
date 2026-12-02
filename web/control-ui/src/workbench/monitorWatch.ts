import type { HedgingRecord, OpportunityView, RegisteredMarketView } from "../api/contracts";
import { isFuturesRatioPosition } from "../hedgingModel";
import { watchedPair } from "./AddSpread";
import { ratioRegressionBase } from "./cardModel";

type Leg = Pick<RegisteredMarketView, "venue" | "market_type" | "instrument">;

export function monitorWatch(long: Leg, short: Leg, watches: OpportunityView[], records: HedgingRecord[]) {
  const id = watchedPair(long, short, watches, records);
  const record = records.find((r) => r.hedging.id === id);
  const base = record ? (isFuturesRatioPosition(record) ? ratioRegressionBase(record) : null)
    : Number(watches.find((w) => `w:${w.id}` === id)?.regression_ratio);
  return { id, baseline: base != null && Number.isFinite(base) && base > 0 ? base : null };
}
