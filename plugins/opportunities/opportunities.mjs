// The external boards supply discovery, comparison prices, quote turnover and fallback funding.
const CONTRACT = new Map(Object.entries({
  binance: "usdm_futures", okx: "swap", bybit: "futures", bitget: "futures",
  gate: "futures", hyperliquid: "futures", aster: "futures", kraken: "futures",
}));

export function parseSourceUrl(value) {
  const error = "ARBITERN_OPPORTUNITIES_SOURCE_URL must be an HTTP(S) URL without credentials";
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

export async function fetchBoards(source, request = fetch) {
  async function board(mode) {
    const url = new URL(source);
    url.search = new URLSearchParams({ mode, offset: "0", limit: "100", maxAgeMs: "30000" });
    const response = await request(url, { signal: AbortSignal.timeout(5000) });
    if (!response.ok) throw new Error("Opportunity board unavailable");
    const payload = await response.json();
    if (!Array.isArray(payload?.[mode === "price" ? "priceOpportunities" : "fundingOpportunities"])) {
      throw new Error("Invalid opportunity board");
    }
    return payload;
  }
  return Promise.all([board("price"), board("funding").catch(() => null)]);
}

const number = (value) => {
  if ((typeof value !== "number" && typeof value !== "string") || value === ""
      || !Number.isFinite(Number(value))) return null;
  return Number(value);
};

function fundingOf(board, row, side) {
  const leg = board.pairFunding?.[row.id]?.[side];
  const observation = ["current", "disconnected"].includes(leg?.status) && leg.observation;
  if (observation) return [observation.rate, observation.intervalHours, observation.nextSettlementMs];
  return ["Rate", "IntervalHours", "NextSettlementMs"].map((field) => row.funding?.[side + field]);
}

export function normalizeBoards(price, funding) {
  const markets = new Map();
  for (const [board, key] of [[price, "priceOpportunities"], [funding, "fundingOpportunities"]]) {
    for (const row of board?.[key] ?? []) {
      if (!row || typeof row.asset !== "string") continue;
      for (const side of ["long", "short"]) {
        const leg = row[side];
        if (!leg || !CONTRACT.has(leg.venue) || typeof leg.marketId !== "string"
            || typeof leg.nativeSymbol !== "string" || !leg.nativeSymbol
            || !(number(leg.comparisonBid) > 0) || !(number(leg.comparisonAsk) > 0)) continue;
        const spot = leg.product === "spot";
        const marketType = spot ? "spot" : CONTRACT.get(leg.venue);
        if (!markets.has(leg.marketId)) {
          const multiplier = number(leg.priceMultiplier);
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
        const market = markets.get(leg.marketId);
        if (market.kind !== "spot" && !market.funding) {
          const [rate, hours, next] = fundingOf(board, row, side);
          if (number(rate) !== null && number(hours) > 0) {
            market.funding = { rate: String(rate), hours: Number(hours), next: number(next), source: "upstream" };
          }
        }
      }
    }
  }
  return [...markets.values()];
}

const midpoint = ({ comparison }) => (Number(comparison.bid) + Number(comparison.ask)) / 2;

export function pairMarkets(markets) {
  const groups = new Map();
  for (const market of markets) {
    if (!groups.has(market.identity)) groups.set(market.identity, new Map());
    groups.get(market.identity).set(market.symbol, market);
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

export function rank(rows, board) {
  const metric = (row) => row[board] ?? -Infinity;
  return [...rows].sort((a, b) => (metric(b) - metric(a)) || a.base.localeCompare(b.base) || a.id.localeCompare(b.id));
}
