//! Cross-sectional ratio monitor plugin operations.
//!
//! This module adapts the panel's catalog search and selected-pair quote reads to the Core v1
//! SDK. Candle history remains a host-owned operation because it is rate limited and mapped to
//! the control-plane market route; storage, watch actions, and panel lifecycle are also outside
//! this module.

import type { CoreClient, JsonValue, MarketRow, Plugin } from "arbitern:plugin";

type ObjectArgs = Record<string, unknown>;

const objectArgs = (value: unknown): ObjectArgs => {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new TypeError("object args required");
  }
  return value as ObjectArgs;
};

const symbolsOf = (value: unknown): string[] => {
  const args = objectArgs(value);
  if (!Array.isArray(args.symbols) || args.symbols.length !== 2
      || args.symbols.some((symbol) => typeof symbol !== "string" || symbol.length === 0 || symbol.length > 256)) {
    throw new TypeError("exactly two symbols required");
  }
  const symbols = args.symbols as string[];
  if (symbols[0] === symbols[1]) throw new TypeError("pair symbols must differ");
  return symbols;
};

const rowText = (row: Record<string, unknown>, key: string): string => {
  const value = row[key];
  return typeof value === "string" ? value : "";
};

async function catalog(args: unknown, core: CoreClient): Promise<JsonValue> {
  const query = rowText(objectArgs(args), "q").trim().toUpperCase();
  if (!query || query.length > 100) throw new TypeError("invalid catalog query");
  const rows = (await core.catalogPage({ q: query, limit: 80 }, 1_700)).items;
  return rows.filter((row) => {
    const kind = rowText(row, "kind");
    return (kind === "spot" || kind === "contract")
      && ["instrument", "name", "base_asset"].some((key) => rowText(row, key).toUpperCase().includes(query));
  }).slice(0, 80) as unknown as JsonValue;
}

function projection(rows: MarketRow[], symbol: string): MarketRow {
  return rows.find((row) => row.symbol === symbol) ?? { symbol, status: "unavailable", data: null };
}

async function pairQuotes(args: unknown, core: CoreClient): Promise<JsonValue> {
  const symbols = symbolsOf(args);
  const [fundingResult, snapshotResult] = await Promise.allSettled([
    core.markets.funding(symbols, 900),
    core.markets.snapshot(symbols, 900),
  ]);
  if (fundingResult.status === "rejected" && snapshotResult.status === "rejected") {
    throw new Error("pair unavailable");
  }
  const funding = fundingResult.status === "fulfilled" ? fundingResult.value : [];
  const snapshot = snapshotResult.status === "fulfilled" ? snapshotResult.value : [];
  const bbo = await core.markets.liveBbo(symbols, snapshot, 800);
  return {
    bbo: symbols.map((symbol) => bbo.get(symbol) ?? projection([], symbol)),
    funding: symbols.map((symbol) => projection(funding, symbol)),
  } as unknown as JsonValue;
}

const plugin: Plugin = {
  operations: {
    catalog: (args, { core }) => catalog(args, core),
    "pair-quotes": (args, { core }) => pairQuotes(args, core),
  },
};

export default plugin;
