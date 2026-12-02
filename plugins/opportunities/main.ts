import type { CoreClient, JsonValue, MarketRow, Plugin } from "arbitern:plugin";
import { fetchBoards, normalizeBoards, pairMarkets, parseSourceUrl, rank } from "./boards.ts";

type Market = ReturnType<typeof normalizeBoards>[number];
type Pair = ReturnType<typeof pairMarkets>[number];
type Board = "spread" | "carry";
const specs = new Map<string, MarketRow>();
let specsUntil = 0;

async function confirm(core: CoreClient, markets: Market[]) {
  const catalog = await core.catalog();
  const candidates = markets.filter(({ symbol }) =>
    catalog.has(symbol) && catalog.get(symbol)?.trading_status !== "halted");
  if (Date.now() >= specsUntil) {
    specs.clear();
    specsUntil = Date.now() + 30_000;
  }
  const needed = [...new Set(candidates.map(({ symbol }) => symbol))].filter((symbol) => !specs.has(symbol));
  const batches = [];
  for (let i = 0; i < needed.length; i += 64) batches.push(core.markets.specs(needed.slice(i, i + 64)));
  for (const row of (await Promise.all(batches)).flat()) specs.set(row.symbol, row);
  return candidates.filter(({ symbol }) => {
    const row = specs.get(symbol);
    return row !== undefined && (row.data as { trading_status?: string } | null)?.trading_status !== "halted";
  });
}

async function load(core: CoreClient, source: string) {
  // Fetch independently of the panel. Each pipe request remains short even on a cold catalog.
  const [price, funding] = await fetchBoards(parseSourceUrl(source));
  const markets = await confirm(core, normalizeBoards(price, funding));
  const pairs = pairMarkets(markets);
  return {
    markets: new Map(markets.map((market) => [market.symbol, market])),
    spread: rank(pairs, "spread"),
    carry: rank(pairs, "carry"),
    ids: new Map<string, Pair>(pairs.map((pair) => [pair.id, pair])),
  };
}

let scoreboard: Awaited<ReturnType<typeof load>> | undefined;
let revision = 0;
const snapshots = new Map<number, NonNullable<typeof scoreboard>>();
let refresh: Promise<void> | undefined;
let retryAt = 0;
let lastLive: { id: string; until: number; data: JsonValue } | undefined;

function boardPage(args: unknown): JsonValue {
  const { board, offset, revision } = args as { board: Board; offset: number; revision: number };
  const snapshot = snapshots.get(revision);
  if (!snapshot || (board !== "spread" && board !== "carry") || !Number.isSafeInteger(offset) || offset < 0) {
    throw new Error("Invalid board page");
  }
  const rows: Pair[] = [];
  const markets: Record<string, Market> = {};
  let bytes = 0;
  const encoder = new TextEncoder();
  for (const row of snapshot[board].slice(offset, offset + 100)) {
    const legs = Object.fromEntries([row.long, row.short].filter((symbol) => !(symbol in markets))
      .map((symbol) => [symbol, snapshot.markets.get(symbol)!]));
    bytes += encoder.encode(JSON.stringify({ row, legs })).length;
    if (bytes > 48 * 1024) {
      if (!rows.length) throw new Error("Board row too large");
      break;
    }
    rows.push(row);
    Object.assign(markets, legs);
  }
  return { rows, markets, next: offset + rows.length < snapshot[board].length ? offset + rows.length : null };
}

const plugin: Plugin = {
  operations: {
    boards(_args, { core, settings, log }): JsonValue {
      const source = settings.sourceUrl;
      if (typeof source !== "string" || !source) return { status: "unconfigured" };
      if (!refresh && Date.now() >= retryAt) {
        refresh = load(core, source).then((board) => {
          scoreboard = board;
          snapshots.set(++revision, board);
          if (snapshots.size > 4) snapshots.delete(revision - 4);
          retryAt = Date.now() + 1000;
        }).catch(() => {
          scoreboard = undefined;
          retryAt = Date.now() + 5000;
          log.warn("board_refresh_failed");
        }).finally(() => { refresh = undefined; });
      }
      if (scoreboard) return { status: "ready", revision };
      return { status: refresh ? "loading" : "unavailable" };
    },
    "board.page": boardPage,
    async live(args, { core }) {
      const id = (args as { pair: string }).pair;
      const pair = scoreboard?.ids.get(id);
      if (!pair) throw new Error("Pair unavailable");
      if (lastLive?.id === id && lastLive.until > Date.now()) return lastLive.data;
      const symbols = [pair.long, pair.short];
      const [spec, snapshotRows, funding] = await Promise.all([
        core.markets.specs(symbols, 900), core.markets.snapshot(symbols, 900), core.markets.funding(symbols, 900),
      ]);
      const bbo = await core.markets.liveBbo(symbols, snapshotRows, 800);
      const projection = (rows: MarketRow[], symbol: string) =>
        rows.find((row) => row.symbol === symbol) ?? { status: "unavailable", data: null };
      const data = Object.fromEntries(symbols.map((symbol) => [symbol, {
        spec: projection(spec, symbol), bbo: bbo.get(symbol) ?? { status: "unavailable", data: null },
        funding: projection(funding, symbol),
      }])) as JsonValue;
      lastLive = { id, until: Date.now() + 1000, data };
      return data;
    },
  },
};

export default plugin;
