// The external boards supply discovery, comparison prices, quote turnover and fallback funding.
const CONTRACT = new Map(Object.entries({
  binance: "usdm_futures", okx: "swap", bybit: "futures", bitget: "futures",
  gate: "futures", hyperliquid: "futures", aster: "futures", kraken: "futures",
}));

type Side = "long" | "short";
type Fields = Record<string, unknown>;
type SourceRow = Fields & { long?: Fields; short?: Fields; funding?: Fields };
type SourceBoard = {
  priceOpportunities?: SourceRow[];
  fundingOpportunities?: SourceRow[];
  pairFunding?: Record<string, Partial<Record<Side, { status: string; observation?: Fields }>>>;
  marketData?: Record<string, Fields>;
};
type Funding = { rate: string; hours: number; next: number | null; source: "upstream" };
export type Market = {
  symbol: string;
  venue: string;
  instrument: string;
  market_type: string;
  identity: string;
  base: string;
  kind: "spot" | "contract";
  quote: string;
  comparison: { bid: string; ask: string; unit: string; divider: number; receivedAt: number };
  volume: number | null;
  funding: Funding | null;
};

export function parseSourceUrl(value: string) {
  const error = "sourceUrl must be an HTTP(S) URL without credentials";
  let url;
  try {
    url = new URL(value);
  } catch {
    throw new Error(error);
  }
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password) {
    throw new Error(error);
  }
  return url;
}

export async function fetchBoards(source: string | URL, request: typeof fetch = fetch) {
  async function board(mode: "price" | "funding"): Promise<SourceBoard> {
    const url = new URL(source);
    url.search = new URLSearchParams({ mode, offset: "0", limit: "100", maxAgeMs: "30000" }).toString();
    const response = await request(url, { redirect: "error", signal: AbortSignal.timeout(5000) });
    if (!response.ok) throw new Error("Opportunity board unavailable");
    const payload = await response.json() as SourceBoard;
    if (!Array.isArray(payload?.[mode === "price" ? "priceOpportunities" : "fundingOpportunities"])) {
      throw new Error("Invalid opportunity board");
    }
    return payload;
  }
  return Promise.all([board("price"), board("funding").catch(() => null)]);
}

const number = (value: unknown) => {
  if ((typeof value !== "number" && typeof value !== "string") || value === ""
      || !Number.isFinite(Number(value))) return null;
  return Number(value);
};

function fundingOf(board: SourceBoard, row: SourceRow, side: Side) {
  const leg = typeof row.id === "string" ? board.pairFunding?.[row.id]?.[side] : undefined;
  const observation = leg && ["current", "disconnected"].includes(leg.status) && leg.observation;
  if (observation) return [observation.rate, observation.intervalHours, observation.nextSettlementMs];
  return ["Rate", "IntervalHours", "NextSettlementMs"].map((field) => row.funding?.[side + field]);
}

export function normalizeBoards(price: SourceBoard, funding: SourceBoard | null) {
  const markets = new Map<string, Market>();
  for (const [board, key] of [[price, "priceOpportunities"], [funding, "fundingOpportunities"]] as const) {
    if (!board) continue;
    for (const row of board[key] ?? []) {
      if (!row || typeof row.asset !== "string") continue;
      for (const side of ["long", "short"] as const) {
        const leg = row[side];
        if (!leg || typeof leg.venue !== "string" || typeof leg.marketId !== "string"
            || typeof leg.nativeSymbol !== "string" || !leg.nativeSymbol
            || !((number(leg.comparisonBid) ?? 0) > 0) || !((number(leg.comparisonAsk) ?? 0) > 0)) continue;
        const spot = leg.product === "spot";
        const contract = CONTRACT.get(leg.venue);
        if (!contract) continue;
        const marketType = spot ? "spot" : contract;
        if (!markets.has(leg.marketId)) {
          const multiplier = number(leg.priceMultiplier) ?? 0;
          markets.set(leg.marketId, {
            symbol: [leg.venue, marketType, leg.nativeSymbol].join(":"),
            venue: leg.venue, instrument: leg.nativeSymbol, market_type: marketType,
            identity: typeof leg.identity === "string" ? leg.identity : row.asset,
            base: row.asset, kind: spot ? "spot" : "contract",
            quote: typeof leg.quote === "string" ? leg.quote : "USDT",
            comparison: { bid: String(leg.comparisonBid), ask: String(leg.comparisonAsk),
              unit: "USDT per underlying", divider: multiplier > 0 ? 1 / multiplier : 1,
              receivedAt: number(leg.receivedAtMs) ?? 0 },
            volume: number(price?.marketData?.[leg.marketId]?.quoteVolume24h),
            funding: null,
          });
        }
        const market = markets.get(leg.marketId)!;
        if (market.kind !== "spot" && !market.funding) {
          const [rate, hours, next] = fundingOf(board, row, side);
          if (number(rate) !== null && (number(hours) ?? 0) > 0) {
            market.funding = { rate: String(rate), hours: Number(hours), next: number(next), source: "upstream" };
          }
        }
      }
    }
  }
  return [...markets.values()];
}

const midpoint = ({ comparison }: Market) => (Number(comparison.bid) + Number(comparison.ask)) / 2;

export function pairMarkets(markets: Market[]) {
  const groups = new Map<string, Map<string, Market>>();
  for (const market of markets) {
    if (!groups.has(market.identity)) groups.set(market.identity, new Map());
    groups.get(market.identity)!.set(market.symbol, market);
  }
  const rows = [];
  for (const group of groups.values()) {
    const legs = [...group.values()].sort((a, b) => midpoint(a) - midpoint(b) || a.symbol.localeCompare(b.symbol));
    const observedAt = legs.reduce((latest, leg) => Math.max(latest, leg.comparison.receivedAt), 0);
    for (let i = 0; i < legs.length; i++) {
      for (const short of legs.slice(i + 1)) {
        const long = legs[i];
        const a = midpoint(long), b = midpoint(short);
        const carry = long.funding && short.funding
          ? 800 * (Number(short.funding.rate) / short.funding.hours - Number(long.funding.rate) / long.funding.hours)
          : null;
        rows.push({
          id: JSON.stringify([long.symbol, short.symbol]), long: long.symbol, short: short.symbol,
          base: long.base, kind: [long.kind, short.kind].filter((kind) => kind === "contract").length,
          spread: 200 * (b - a) / (a + b), carry,
          volume: long.volume === null || short.volume === null ? null : Math.min(long.volume, short.volume),
          observedAt,
        });
      }
    }
  }
  return rows;
}

export function rank(rows: ReturnType<typeof pairMarkets>, board: "spread" | "carry") {
  const metric = (row: (typeof rows)[number]) => row[board] ?? -Infinity;
  return [...rows].sort((a, b) => (metric(b) - metric(a)) || a.base.localeCompare(b.base) || a.id.localeCompare(b.id));
}
