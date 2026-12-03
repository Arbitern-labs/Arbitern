//! Public TypeScript contract for sandboxed Arbitern plugins.
//!
//! This module contains the plugin-facing context types and the Core v1 client. The host
//! implementation in `host.ts` supplies storage, settings, logging, and the process protocol;
//! plugin code must not access the supervisor pipe or construct paths outside its data directory.

const CORE_PREFIX = "/api/core/v1";
const MAX_MARKETS = 64;
const DEFAULT_REQUEST_TIMEOUT_MS = 5_000;

export type JsonPrimitive = string | number | boolean | null;
export type JsonValue = JsonPrimitive | JsonValue[] | { [key: string]: JsonValue };

export type PluginSettings = Readonly<Record<string, JsonValue | undefined>>;

export interface PluginLogger {
  debug(event: string): void;
  info(event: string): void;
  warn(event: string): void;
  error(event: string): void;
}

export interface PluginStorage {
  /** Read a file using a path relative to the plugin data directory. */
  read(path: string): Promise<Uint8Array>;
  /** Write a file using a path relative to the plugin data directory. */
  write(path: string, data: Uint8Array | string): Promise<void>;
  /** Read UTF-8 text, returning null when the relative path does not exist. */
  get(path: string): Promise<string | null>;
  /** Write UTF-8 text to a relative path. */
  set(path: string, value: string): Promise<void>;
  /** Remove one relative file. Missing files are ignored. */
  remove(path: string): Promise<void>;
  /** List relative files below an optional relative directory. */
  list(path?: string): Promise<string[]>;
}

export interface CatalogItem {
  symbol: string;
  [key: string]: unknown;
}

export interface CatalogCollection extends Array<CatalogItem> {
  get(symbol: string): CatalogItem | undefined;
  has(symbol: string): boolean;
}

export interface CatalogPage {
  version: number;
  total: number;
  items: CatalogItem[];
  cursor: string | null;
  [key: string]: unknown;
}

export interface CatalogGroup {
  underlying: string;
  name: string;
  members: CatalogItem[];
  [key: string]: unknown;
}

export interface CatalogGroupsPage {
  version: number;
  total: number;
  items: CatalogGroup[];
  cursor: string | null;
  [key: string]: unknown;
}

export interface MarketRow {
  symbol: string;
  status: string;
  data: JsonValue | null;
  [key: string]: unknown;
}

export interface MarketPage {
  items: MarketRow[];
  [key: string]: unknown;
}

export interface MarketStreamFrame {
  type: "snapshot" | "delta" | "renewed" | "error";
  lease_id?: number;
  epoch?: number;
  seq?: number;
  items?: MarketRow[];
  code?: string;
  [key: string]: unknown;
}

export interface EventEnvelope {
  id: string;
  cursor: string;
  occurred_at_ms: number;
  type: string;
  subject: { card_id?: string; symbol?: string; self_check?: boolean };
  data: Record<string, JsonValue>;
  [key: string]: unknown;
}

export interface CardView {
  id: string;
  status: "running" | "disabled" | "reduce-only";
  quantity: string;
  closing: boolean;
  stopped: boolean;
  [key: string]: unknown;
}

export interface CardResponse {
  card: CardView;
  etag: string;
}

export interface CommandResponse {
  command_id: string;
  etag?: string;
  [key: string]: unknown;
}

export interface CoreMarketClient {
  specs(symbols: string[] | string, timeoutMs?: number): Promise<MarketRow[]>;
  funding(symbols: string[] | string, timeoutMs?: number): Promise<MarketRow[]>;
  snapshot(symbols: string[] | string, timeoutMs?: number): Promise<MarketRow[]>;
  liveBbo(symbols: string[], snapshot: MarketRow[], timeoutMs?: number): Promise<Map<string, MarketRow>>;
  lease(symbols: string[] | string, timeoutMs?: number): Promise<Map<string, MarketRow>>;
}

export interface HistoryWindow {
  market: string;
  pair: string;
  from: number;
  to: number;
}

export interface CandleHistory extends HistoryWindow {
  interval: "1m" | "5m";
  last_minute: number | null;
  candles: { timestamp: number; open: string; high: string; low: string; close: string; volume: string }[];
}

export interface RateHistory extends HistoryWindow {
  kind: "premium" | "funding";
  points: { timestamp: number; value: string }[];
}

export interface CoreHistoryClient {
  candles(query: HistoryWindow & { interval?: CandleHistory["interval"] }, timeoutMs?: number): Promise<CandleHistory>;
  rates(query: HistoryWindow & { kind: RateHistory["kind"] }, timeoutMs?: number): Promise<RateHistory>;
}

function historyParams(query: HistoryWindow, options: Record<string, string | undefined>): URLSearchParams {
  const params = new URLSearchParams({
    market: query.market, pair: query.pair, from: String(query.from), to: String(query.to),
  });
  for (const [key, value] of Object.entries(options)) {
    if (value !== undefined) params.set(key, value);
  }
  return params;
}

export interface CoreEventClient {
  open(options?: {
    cards?: string[];
    symbols?: string[];
    selfCheck?: boolean;
    cursor?: string;
  }): WebSocket;
}

export interface CoreCardClient {
  get(id: string): Promise<CardResponse>;
  command(
    id: string,
    action: "enable" | "disable" | "close" | "rebalance",
    options?: {
      mode?: "fill" | "reduce";
      idempotencyKey: string;
      etag: string;
    },
  ): Promise<CommandResponse>;
}

/**
 * Core v1 client used by plugins. The bearer is retained only in the client and is never exposed
 * through the plugin context or logger. All HTTP and WebSocket requests carry the same bearer.
 */
export class CoreClient {
  readonly catalogGroups: (query?: { q?: string; cursor?: string; limit?: number }) => Promise<CatalogGroupsPage>;
  readonly markets: CoreMarketClient;
  readonly history: CoreHistoryClient;
  readonly events: CoreEventClient;
  readonly cards: CoreCardClient;
  readonly lease: CoreMarketClient["lease"];

  #origin: URL;
  #bearer: string;
  #catalogCache?: { until: number; items: CatalogItem[] };
  #catalogRequest?: Promise<CatalogItem[]>;

  constructor(baseUrl: string | URL, bearer: string) {
    const origin = new URL(baseUrl);
    if (!(["http:", "https:"].includes(origin.protocol)) || origin.username || origin.password) {
      throw new TypeError("Core base URL must be an HTTP(S) URL without credentials");
    }
    if (typeof bearer !== "string" || bearer.length === 0) {
      throw new TypeError("Core bearer must be a non-empty string");
    }
    origin.pathname = origin.pathname.replace(/\/+$/, "");
    this.#origin = origin;
    this.#bearer = bearer;

    this.catalogGroups = (query = {}) => this.#catalogGroups(query);
    this.markets = {
      specs: (symbols, timeoutMs) => this.#market("specs", symbols, timeoutMs),
      funding: (symbols, timeoutMs) => this.#market("funding", symbols, timeoutMs),
      snapshot: (symbols, timeoutMs) => this.#market("snapshot", symbols, timeoutMs),
      liveBbo: async (symbols, snapshot, timeoutMs) => {
        const quotes = new Map(snapshot.map((row) => [row.symbol, row]));
        const missing = symbols.filter((symbol) => quotes.get(symbol)?.status !== "fresh");
        if (missing.length) {
          const leased = await this.markets.lease(missing, timeoutMs).catch(() => new Map<string, MarketRow>());
          for (const [symbol, row] of leased) quotes.set(symbol, row);
        }
        return quotes;
      },
      lease: (symbols, timeoutMs) => this.#lease(normalizeSymbols(symbols), timeoutMs ?? 1_800),
    };
    this.history = {
      candles: (query, timeoutMs) => this.#getJson("/markets/candles", historyParams(query, { interval: query.interval }), timeoutMs),
      rates: (query, timeoutMs) => this.#getJson("/markets/rates", historyParams(query, { kind: query.kind }), timeoutMs),
    };
    this.lease = this.markets.lease;
    this.events = { open: (options = {}) => this.#openEvents(options) };
    this.cards = {
      get: (id) => this.#getCard(id),
      command: (id, action, options) => this.#commandCard(id, action, options),
    };
  }

  /** Return all catalog rows, following the opaque cursor until the current page ends. */
  async catalog(): Promise<CatalogCollection> {
    const cached = this.#catalogCache;
    if (cached && cached.until > Date.now()) return catalogCollection(cached.items);
    this.#catalogRequest ??= this.#loadCatalog().finally(() => { this.#catalogRequest = undefined; });
    return catalogCollection(await this.#catalogRequest);
  }

  async catalogPage(query: { venue?: string; market_type?: string; q?: string; cursor?: string; limit?: number } = {}, timeoutMs?: number): Promise<CatalogPage> {
    const params = new URLSearchParams();
    for (const key of ["venue", "market_type", "q", "cursor"] as const) {
      const value = query[key];
      if (value !== undefined) params.set(key, value);
    }
    if (query.limit !== undefined) params.set("limit", String(query.limit));
    return this.#getJson<CatalogPage>("/catalog", params, timeoutMs);
  }

  async #loadCatalog(): Promise<CatalogItem[]> {
    const items: CatalogItem[] = [];
    const seen = new Set<string>();
    let cursor: string | undefined;
    do {
      const page = await this.catalogPage({ limit: 200, ...(cursor ? { cursor } : {}) });
      items.push(...page.items);
      if (!page.cursor) break;
      if (seen.has(page.cursor)) throw new Error("Core catalog cursor repeated");
      seen.add(page.cursor);
      cursor = page.cursor;
    } while (true);
    this.#catalogCache = { until: Date.now() + 60_000, items };
    return items;
  }

  async #catalogGroups(query: { q?: string; cursor?: string; limit?: number }): Promise<CatalogGroupsPage> {
    const params = new URLSearchParams();
    if (query.q !== undefined) params.set("q", query.q);
    if (query.cursor !== undefined) params.set("cursor", query.cursor);
    if (query.limit !== undefined) params.set("limit", String(query.limit));
    return this.#getJson<CatalogGroupsPage>("/catalog/groups", params);
  }

  async #market(path: "specs" | "funding" | "snapshot", input: string[] | string, timeoutMs?: number): Promise<MarketRow[]> {
    const symbols = normalizeSymbols(input);
    const params = new URLSearchParams();
    for (const symbol of symbols) params.append("symbol", symbol);
    const page = await this.#getJson<MarketPage>(`/markets/${path}`, params, timeoutMs);
    return page.items;
  }

  async #getJson<T>(path: string, query = new URLSearchParams(), timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS): Promise<T> {
    const url = new URL(`${CORE_PREFIX}${path}`, this.#origin);
    url.search = query.toString();
    const response = await fetch(url, {
      headers: { Authorization: `Bearer ${this.#bearer}`, Accept: "application/json" },
      redirect: "error",
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (!response.ok) throw await CoreError.fromResponse(response);
    return await response.json() as T;
  }

  async #getCard(id: string): Promise<CardResponse> {
    assertNonEmpty(id, "card id");
    const url = new URL(`${CORE_PREFIX}/cards/${encodeURIComponent(id)}`, this.#origin);
    const response = await fetch(url, {
      headers: { Authorization: `Bearer ${this.#bearer}`, Accept: "application/json" },
      redirect: "error",
      signal: AbortSignal.timeout(DEFAULT_REQUEST_TIMEOUT_MS),
    });
    if (!response.ok) throw await CoreError.fromResponse(response);
    const body = await response.json() as CardView;
    const etag = response.headers.get("etag");
    if (!etag) throw new CoreError("missing_etag", "Core card response did not include an ETag", response.status);
    return { card: body, etag };
  }

  async #commandCard(
    id: string,
    action: "enable" | "disable" | "close" | "rebalance",
    options?: { mode?: "fill" | "reduce"; idempotencyKey: string; etag: string },
  ): Promise<CommandResponse> {
    assertNonEmpty(id, "card id");
    if (!options || typeof options.idempotencyKey !== "string" || !options.idempotencyKey) {
      throw new TypeError("card command requires an idempotency key");
    }
    if (typeof options.etag !== "string" || !options.etag) throw new TypeError("card command requires an ETag");
    const payload: Record<string, JsonValue> = { action };
    if (action === "rebalance") {
      if (!options.mode) throw new TypeError("rebalance requires mode");
      payload.mode = options.mode;
    }
    const url = new URL(`${CORE_PREFIX}/cards/${encodeURIComponent(id)}/commands`, this.#origin);
    const response = await fetch(url, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${this.#bearer}`,
        Accept: "application/json",
        "Content-Type": "application/json",
        "Idempotency-Key": options.idempotencyKey,
        "If-Match": options.etag,
      },
      body: JSON.stringify(payload),
      redirect: "error",
      signal: AbortSignal.timeout(DEFAULT_REQUEST_TIMEOUT_MS),
    });
    if (!response.ok) throw await CoreError.fromResponse(response);
    return await response.json() as CommandResponse;
  }

  #openEvents(options: { cards?: string[]; symbols?: string[]; selfCheck?: boolean; cursor?: string }): WebSocket {
    const url = new URL(`${CORE_PREFIX}/events/stream`, this.#origin);
    for (const card of options.cards ?? []) url.searchParams.append("card_id", card);
    for (const symbol of options.symbols ?? []) url.searchParams.append("symbol", symbol);
    if (options.selfCheck === true) url.searchParams.set("self_check", "true");
    if (options.cursor !== undefined) url.searchParams.set("cursor", options.cursor);
    return this.#socket(url);
  }

  async #lease(symbols: string[], timeoutMs: number): Promise<Map<string, MarketRow>> {
    if (timeoutMs <= 0 || !Number.isFinite(timeoutMs)) throw new TypeError("invalid lease timeout");
    const socket = this.#socket(new URL(`${CORE_PREFIX}/markets/stream`, this.#origin));
    const quotes = new Map<string, MarketRow>();
    return await new Promise((resolve, reject) => {
      let epoch: number | undefined;
      let seq: number | undefined;
      let done = false;
      let resyncing = false;
      const timer = setTimeout(() => finish(), timeoutMs);
      const close = () => {
        try { socket.close(); } catch { /* already closed */ }
      };
      const finish = (error?: unknown) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        close();
        if (error) reject(error);
        else resolve(quotes);
      };
      const sendSubscribe = () => {
        try {
          socket.send(JSON.stringify({ type: "subscribe", symbols }));
        } catch (error) {
          finish(error);
        }
      };
      addSocketListener(socket, "open", sendSubscribe);
      addSocketListener(socket, "error", () => finish(new Error("Core market stream failed")));
      addSocketListener(socket, "close", () => finish());
      addSocketListener(socket, "message", (event: MessageEvent<string | Blob>) => {
        if (done) return;
        void (async () => {
          try {
            const frame = JSON.parse(await messageText(event.data)) as MarketStreamFrame;
            if (frame.type === "error") return finish(new CoreError(frame.code ?? "stream_error", "Core stream rejected request", 0));
            if (frame.type === "snapshot") {
              quotes.clear();
              resyncing = false;
            } else if (frame.type === "delta") {
              if (resyncing) return;
              if (frame.epoch !== epoch || frame.seq !== (seq ?? 0) + 1) {
                quotes.clear();
                resyncing = true;
                socket.send(JSON.stringify({ type: "resync" }));
                return;
              }
            } else return;
            epoch = frame.epoch;
            seq = frame.seq;
            for (const row of frame.items ?? []) quotes.set(row.symbol, row);
            if (symbols.every((symbol) => quotes.get(symbol)?.status === "fresh")) finish();
          } catch (error) {
            finish(error);
          }
        })();
      });
    });
  }

  #socket(url: URL): WebSocket {
    // Deno's WebSocket accepts the non-standard options object. Keeping the header here (rather
    // than in a query parameter) is important: Core authenticates upgrades with the same bearer
    // contract as REST and must never receive a token in a URL.
    const websocketUrl = new URL(url);
    websocketUrl.protocol = websocketUrl.protocol === "https:" ? "wss:" : "ws:";
    return new WebSocket(websocketUrl, { headers: { Authorization: `Bearer ${this.#bearer}` } } as unknown as string[]);
  }
}

export class CoreError extends Error {
  readonly code: string;
  readonly status: number;
  readonly details?: JsonValue;

  constructor(code: string, message: string, status: number, details?: JsonValue) {
    super(message);
    this.name = "CoreError";
    this.code = code;
    this.status = status;
    this.details = details;
  }

  static async fromResponse(response: Response): Promise<CoreError> {
    let body: unknown;
    try { body = await response.clone().json(); } catch { /* framework errors need no body */ }
    const error = isRecord(body) && isRecord(body.error) ? body.error : undefined;
    const code = typeof error?.code === "string" ? error.code : `http_${response.status}`;
    const message = typeof error?.message === "string" ? error.message : `Core request failed (${response.status})`;
    return new CoreError(code, message, response.status, isJsonValue(error?.details) ? error.details : undefined);
  }
}

export interface DatabaseStatement {
  sql: string;
  params: readonly JsonPrimitive[];
}

export interface DatabaseWriteResult {
  changes: number;
}

export interface PluginDatabase {
  /** Return rows as positional JSON scalar arrays, in SELECT column order. */
  query(sql: string, params: readonly JsonPrimitive[]): Promise<JsonPrimitive[][]>;
  execute(sql: string, params: readonly JsonPrimitive[]): Promise<DatabaseWriteResult>;
  /** Apply a batch of write statements atomically. */
  transaction(statements: readonly DatabaseStatement[]): Promise<DatabaseWriteResult[]>;
}

export interface PluginContext {
  readonly core: CoreClient;
  readonly settings: PluginSettings;
  /** Operator-approved network origins and Core grants for this process. */
  readonly approval: PluginSettings;
  readonly storage: PluginStorage;
  readonly db: PluginDatabase;
  readonly log: PluginLogger;
}

export type PluginOperation = (args: unknown, ctx: PluginContext) => JsonValue | Promise<JsonValue>;

export interface Plugin {
  onStart?(ctx: PluginContext): void | Promise<void>;
  onEvent?(event: JsonValue, ctx: PluginContext): void | Promise<void>;
  onStop?(ctx: PluginContext): void | Promise<void>;
  /** Explicit opt-in filter for a Core v1 event stream delivered to `onEvent`. */
  events?: { cards?: string[]; symbols?: string[]; selfCheck?: boolean; cursor?: string };
  /** Operations called by the host after a panel request. */
  operations?: Record<string, PluginOperation>;
  /** `panel` and `routes` are accepted as descriptive aliases for package authors. */
  panel?: Record<string, PluginOperation>;
  routes?: Record<string, PluginOperation>;
}

export function normalizeSymbols(value: string[] | string): string[] {
  const symbols = Array.isArray(value) ? [...value] : [value];
  if (!symbols.length || symbols.length > MAX_MARKETS || symbols.some((symbol) => typeof symbol !== "string" || !symbol)) {
    throw new TypeError(`Core market batch must contain 1-${MAX_MARKETS} symbols`);
  }
  return symbols;
}

function catalogCollection(items: CatalogItem[]): CatalogCollection {
  const result = items.map((item) => ({ ...item })) as CatalogCollection;
  const bySymbol = new Map(result.map((item) => [item.symbol, item]));
  Object.defineProperties(result, {
    get: { value: (symbol: string) => bySymbol.get(symbol), enumerable: false },
    has: { value: (symbol: string) => bySymbol.has(symbol), enumerable: false },
  });
  return result;
}

function assertNonEmpty(value: string, name: string): void {
  if (typeof value !== "string" || value.length === 0) throw new TypeError(`${name} must be non-empty`);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function isJsonValue(value: unknown): value is JsonValue {
  return isJsonValueSeen(value, new WeakSet<object>());
}

function isJsonValueSeen(value: unknown, seen: WeakSet<object>): value is JsonValue {
  if (value === null || typeof value === "string" || typeof value === "boolean") return true;
  if (typeof value === "number") return Number.isFinite(value);
  if (!isRecord(value) && !Array.isArray(value)) return false;
  if (seen.has(value)) return false;
  seen.add(value);
  const valid = Array.isArray(value)
    ? value.every((item) => isJsonValueSeen(item, seen))
    : Object.values(value).every((item) => isJsonValueSeen(item, seen));
  seen.delete(value);
  return valid;
}

function addSocketListener<T extends keyof WebSocketEventMap>(
  socket: WebSocket,
  type: T,
  listener: (event: WebSocketEventMap[T]) => void,
): void {
  socket.addEventListener(type, listener as EventListener);
}

async function messageText(data: string | Blob): Promise<string> {
  return typeof data === "string" ? data : await data.text();
}
