const PREFIX = "/api/core/v1";
const MAX_SYMBOLS = 64;

export class CoreClient {
  #catalog;
  #catalogUntil = 0;
  #catalogRequest;
  #specs = new Map();
  #specsUntil = 0;

  constructor(origin, bearer, { request = fetch, Socket = WebSocket } = {}) {
    this.origin = new URL(origin);
    if (!["http:", "https:"].includes(this.origin.protocol) || this.origin.username || this.origin.password) {
      throw new Error("Invalid Core origin");
    }
    this.headers = { Authorization: `Bearer ${bearer}` };
    this.request = request;
    this.Socket = Socket;
  }

  async #get(path, query, signal = AbortSignal.timeout(5000)) {
    const url = new URL(PREFIX + path, this.origin);
    url.search = query;
    const response = await this.request(url, { headers: this.headers, redirect: "error", signal });
    if (!response.ok) {
      if (response.status === 404) this.#catalogUntil = 0;
      throw new Error(`Core request failed (${response.status})`);
    }
    return response.json();
  }

  async catalog() {
    if (Date.now() < this.#catalogUntil) return this.#catalog;
    this.#catalogRequest ??= this.#loadCatalog().finally(() => { this.#catalogRequest = undefined; });
    return this.#catalogRequest;
  }

  async #loadCatalog() {
    const items = new Map();
    const seen = new Set();
    const query = new URLSearchParams({ limit: "200" });
    const signal = AbortSignal.timeout(15_000);
    while (true) {
      const page = await this.#get("/catalog", query, signal);
      for (const item of page.items) items.set(item.symbol, item);
      if (!page.cursor) break;
      if (seen.has(page.cursor)) throw new Error("Core catalog cursor repeated");
      seen.add(page.cursor);
      query.set("cursor", page.cursor);
    }
    this.#catalog = items;
    this.#catalogUntil = Date.now() + 60_000;
    return items;
  }

  async #market(path, symbols) {
    if (!symbols.length || symbols.length > MAX_SYMBOLS) throw new Error("Invalid Core batch size");
    const query = new URLSearchParams(symbols.map((symbol) => ["symbol", symbol]));
    const { items } = await this.#get("/markets/" + path, query);
    return items;
  }

  async confirm(markets) {
    const catalog = await this.catalog();
    const candidates = markets.filter(({ symbol }) =>
      catalog.has(symbol) && catalog.get(symbol).trading_status !== "halted");
    if (Date.now() >= this.#specsUntil) {
      this.#specs.clear();
      this.#specsUntil = Date.now() + 30_000;
    }
    const needed = [...new Set(candidates.map(({ symbol }) => symbol))].filter((symbol) => !this.#specs.has(symbol));
    const batches = [];
    for (let i = 0; i < needed.length; i += MAX_SYMBOLS) batches.push(this.specs(needed.slice(i, i + MAX_SYMBOLS)));
    const specs = (await Promise.all(batches)).flat();
    for (const row of specs) this.#specs.set(row.symbol, row);
    return candidates.filter(({ symbol }) => this.#specs.has(symbol)
      && this.#specs.get(symbol).data?.trading_status !== "halted");
  }

  specs(symbols) { return this.#market("specs", symbols); }
  snapshot(symbols) { return this.#market("snapshot", symbols); }
  funding(symbols) { return this.#market("funding", symbols); }

  // One short-lived lease for the selected markets. Keep any fresh quotes received before expiry.
  lease(symbols, timeout = 1800) {
    if (!symbols.length || symbols.length > MAX_SYMBOLS) throw new Error("Invalid Core lease size");
    const socket = new this.Socket(new URL(PREFIX + "/markets/stream", this.origin), { headers: this.headers });
    return new Promise((resolve) => {
      const quotes = new Map();
      let epoch, seq;
      let done = false;
      let resyncing = false;
      const finish = () => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        socket.close();
        resolve(quotes);
      };
      const timer = setTimeout(finish, timeout);
      socket.addEventListener("open", () => socket.send(JSON.stringify({ type: "subscribe", symbols })));
      socket.addEventListener("error", finish, { once: true });
      socket.addEventListener("close", finish, { once: true });
      socket.addEventListener("message", ({ data }) => {
        if (done) return;
        try {
          const frame = JSON.parse(data);
          if (frame.type === "snapshot") {
            quotes.clear();
            resyncing = false;
          } else if (frame.type === "delta" && !resyncing) {
            if (frame.epoch !== epoch || frame.seq !== seq + 1) {
              quotes.clear();
              resyncing = true;
              socket.send(JSON.stringify({ type: "resync" }));
              return;
            }
          } else {
            if (frame.type === "error") finish();
            return;
          }
          ({ epoch, seq } = frame);
          for (const row of frame.items) quotes.set(row.symbol, row);
          if (symbols.every((symbol) => quotes.get(symbol)?.status === "fresh")) finish();
        } catch { finish(); }
      });
    });
  }

  async liveBbo(symbols, snapshot) {
    const quotes = new Map(snapshot.map((row) => [row.symbol, row]));
    const missing = symbols.filter((symbol) => quotes.get(symbol)?.status !== "fresh");
    if (missing.length) {
      for (const [symbol, row] of await this.lease(missing)) quotes.set(symbol, row);
    }
    return quotes;
  }

  async live(symbols) {
    const [specs, snapshot, funding] = await Promise.all([
      this.specs(symbols), this.snapshot(symbols), this.funding(symbols),
    ]);
    const quotes = await this.liveBbo(symbols, snapshot);
    return Object.fromEntries(symbols.map((symbol, i) => [symbol, {
      spec: specs[i], bbo: quotes.get(symbol), funding: funding[i],
    }]));
  }
}
