import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { connected, hostRequest, isConnected } from "./host";
import "./panel.css";

type Board = "spread" | "carry";
type Row = {
  id: string; long: string; short: string; base: string; kind: number;
  spread: number; carry: number | null; volume: number | null; observedAt: number;
};
type Market = {
  venue: string; market_type: string; instrument: string; kind: string; quote: string;
  comparison: { bid: string; ask: string; unit: string; divider: number };
  funding: { rate: string; hours: number; next: number | null } | null;
};
type Feed = Record<Board, Row[]> & { markets: Record<string, Market> };
type BoardState = { status: "unconfigured" | "unavailable" | "loading" | "ready"; feed?: Feed };

async function readBoards(): Promise<BoardState> {
  const { status, revision } = await hostRequest("boards", {}) as BoardState & { revision?: number };
  if (status !== "ready") return { status };
  const feed: Feed = { markets: {}, spread: [], carry: [] };
  for (const board of ["spread", "carry"] as const) {
    let offset: number | null = 0;
    while (offset !== null) {
      const { rows, markets, next } = await hostRequest("board.page", { board, offset, revision }) as {
        rows: Row[]; markets: Feed["markets"]; next: number | null;
      };
      feed[board].push(...rows);
      Object.assign(feed.markets, markets);
      offset = next;
    }
  }
  return { status, feed };
}
type Projection<T> = { status: string; data: T | null };
type Live = Record<string, {
  spec: Projection<{ quote_asset: string; trading_status: string }>;
  bbo: Projection<{ bid_price: string; ask_price: string }>;
  funding: Projection<{ rate: string; interval_ns: string | null; next_settlement_ns: string | null }>;
}>;
type Pins = Record<Board, string[]>;
type Sort = "base" | "spread" | "carry" | "volume" | "observedAt";
const COLUMNS: [string, Sort?][] = [
  ["置頂"], ["標的", "base"], ["買入／賣出"], ["資金費／週期"], ["費差／8h", "carry"],
  ["中位價差", "spread"], ["24h 成交額", "volume"], ["更新", "observedAt"], ["自選"],
];

const PAGE_SIZE = 25;
const PIN_KEY = "board-pins";
const percent = (value: number | null, digits = 3) => value === null ? "—" : value.toFixed(digits) + "%";
const age = (value: number) => value > 0 ? Math.max(0, Math.round((Date.now() - value) / 1000)) + "s" : "—";
const volume = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 2 });

function useRead<T>(op: "boards" | "live", interval: number, pair?: string) {
  const [data, setData] = useState<{ pair?: string; value: T }>();
  const [failed, setFailed] = useState(false);
  useEffect(() => {

    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function read() {
      let delay = interval;
      if (!document.hidden && isConnected()) {
        try {
          const value = (op === "boards" ? await readBoards() : await hostRequest("live", { pair })) as T;
          if (controller.signal.aborted) return;
          setData({ pair, value });
          setFailed(false);
        } catch {
          if (controller.signal.aborted) return;
          setFailed(true);
          delay = 5000;
        }
      }
      if (!controller.signal.aborted) timer = setTimeout(read, delay);
    }
    void read();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [op, pair, interval]);
  return { data: data && data.pair === pair ? data.value : undefined, failed };
}

function Funding({ market, live }: { market: Market; live?: Live[string] }) {
  const data = live?.funding.data;
  const hours = Number(data?.interval_ns) / 3.6e12;
  const funding = data && hours > 0
    ? { rate: data.rate, hours, next: data.next_settlement_ns == null ? null : Number(data.next_settlement_ns) / 1e6 }
    : market.funding;
  if (!funding) return <>{market.kind === "spot" ? "不適用（現貨）" : "—"}</>;
  const seconds = funding.next === null ? null : Math.floor((funding.next - Date.now()) / 1000);
  const next = seconds === null ? "" : seconds <= 0 ? " · 結算中" : ` · ${Math.floor(seconds / 3600)}h ${Math.floor(seconds % 3600 / 60)}m`;
  return <>{percent(Number(funding.rate) * 100, 4)} / {funding.hours}h{next}</>;
}

function Detail({ row, markets, close }: { row: Row; markets: Feed["markets"]; close: () => void }) {
  const { data, failed } = useRead<Live>("live", 2500, row.id);
  return <aside>
    <header><h2>{row.base} · 機會詳情</h2><button onClick={close}>關閉</button></header>
    {failed && <p role="status">Core 行情暫不可用</p>}
    {[row.long, row.short].map((symbol, index) => {
      const market = markets[symbol], live = failed ? undefined : data?.[symbol];
      const book = live?.bbo.status === "fresh" ? live.bbo.data : null;
      return <section key={symbol}>
        <h3>{index ? "賣出" : "買入"} · {symbol}</h3>
        <dl>
          <dt>上游比較價（USDT／標的）</dt><dd>{market.comparison.bid} / {market.comparison.ask}</dd>
          <dt>Core 原生盤口（{live?.spec.data?.quote_asset ?? market.quote}）</dt>
          <dd>{book ? `${book.bid_price} / ${book.ask_price}` : live?.bbo.status === "stale" ? "已過期" : "—"}</dd>
          <dt>Core 規格</dt><dd>{live?.spec.status === "available" ? "已確認" : "—"}</dd>
          <dt>資金費（{live?.funding.data && Number(live.funding.data.interval_ns) > 0 ? "Core" : "上游"}）</dt>
          <dd><Funding market={market} live={live} /></dd>
        </dl>
      </section>;
    })}
  </aside>;
}

function App() {
  const { data: result, failed } = useRead<BoardState>("boards", 1000);
  const data = result?.feed;
  const status = failed || result?.status === "unavailable" ? "機會資料暫不可用"
    : result?.status === "unconfigured" ? "source not configured"
    : !data ? "正在讀取機會…" : null;
  const [board, setBoard] = useState<Board>("spread");
  const [sort, setSort] = useState<{ key: Sort; ascending: boolean }>({ key: "spread", ascending: false });
  const [query, setQuery] = useState("");
  const [kind, setKind] = useState(-1);
  const [minVol, setMinVol] = useState(0);
  const [excluded, setExcluded] = useState<string[]>([]);
  const [page, setPage] = useState(0);
  const [selected, setSelected] = useState("");
  const [pins, setPins] = useState<Pins>({ spread: [], carry: [] });
  const [watched, setWatched] = useState<string[]>([]);
  const [onlyNew, setOnlyNew] = useState(false);
  const [action, setAction] = useState("");
  const [busy, setBusy] = useState(false);
  const [ready, setReady] = useState(false);
  const hover = useRef(false);
  const previous = useRef<{ controls: string; order: string[] }>(undefined);

  useEffect(() => {
    const load = async () => {
      setBusy(true);
      try {
        const saved = await hostRequest("storage.get", { key: PIN_KEY });
        if (typeof saved === "string") {
          const value = JSON.parse(saved) as Partial<Pins>;
          const list = (items: unknown) => Array.isArray(items) ? items.filter((id): id is string => typeof id === "string") : [];
          setPins({ spread: list(value?.spread), carry: list(value?.carry) });
        }
      } catch { /* Pins remain available for this session. */ }
      finally { setReady(isConnected()); setBusy(false); }
    };
    if (isConnected()) void load();
    connected.addEventListener("ready", load);
    return () => connected.removeEventListener("ready", load);
  }, []);

  const rows = data?.[board] ?? [];
  const byId = new Map(rows.map((row) => [row.id, row]));
  const pinned = pins[board];
  const filtered = rows.filter((row) => !pinned.includes(row.id)
    && row.base.toUpperCase().includes(query.trim().toUpperCase())
    && (kind < 0 || row.kind === kind) && (row.volume ?? 0) >= minVol
    && (!onlyNew || !watched.includes(row.id))
    && ![row.long, row.short].some((symbol) => excluded.includes(data!.markets[symbol].venue)));
  const controls = JSON.stringify([board, sort, query, kind, minVol, excluded, onlyNew, pinned]);
  if (hover.current && previous.current?.controls === controls) {
    const order = new Map(previous.current.order.map((id, index) => [id, index]));
    filtered.sort((a, b) => (order.get(a.id) ?? Infinity) - (order.get(b.id) ?? Infinity));
  } else if (sort.key !== board || sort.ascending) {
    filtered.sort((a, b) => {
      const left = a[sort.key] ?? -Infinity, right = b[sort.key] ?? -Infinity;
      return (left < right ? -1 : left > right ? 1 : 0) * (sort.ascending ? 1 : -1);
    });
  }
  previous.current = { controls, order: filtered.map(({ id }) => id) };
  const view = [...pinned.flatMap((id) => byId.get(id) ?? []), ...filtered];
  const pages = Math.max(1, Math.ceil(view.length / PAGE_SIZE));
  const current = Math.min(page, pages - 1);
  const row = byId.get(selected);
  const venues = [...new Set(Object.values(data?.markets ?? {}).map(({ venue }) => venue))].sort();
  useEffect(() => setPage(0), [controls]);

  function selectSort(key: Sort, toggle: boolean) {
    if (key === "spread" || key === "carry") setBoard(key);
    setSort({ key, ascending: toggle && sort.key === key ? !sort.ascending : key === "base" });
  }

  async function togglePin(id: string) {
    const next = { ...pins, [board]: pinned.includes(id) ? pinned.filter((pin) => pin !== id) : [id, ...pinned] };
    setPins(next);
    setBusy(true);
    try { await hostRequest("storage.set", { key: PIN_KEY, value: JSON.stringify(next) }); }
    catch { setAction("置頂僅保留於此頁"); }
    finally { setBusy(false); }
  }

  async function add(row: Row) {
    setBusy(true);
    setAction("");
    try {
      await hostRequest("watch.add", { long: row.long, short: row.short });
      setWatched((existing) => [...existing, row.id]);
      setAction("已加入自選");
    } catch (error) {
      setAction(error instanceof Error && error.message === "cancelled" ? "已取消" : "加入自選失敗");
    } finally { setBusy(false); }
  }

  return <main onKeyDown={(event) => {
    if (event.key === "Escape") setSelected("");
    if (!["ArrowDown", "ArrowUp"].includes(event.key) || (event.target as HTMLElement).closest("input, select")) return;
    if (!view.length) return;
    event.preventDefault();
    const index = view.findIndex(({ id }) => id === selected);
    const next = index < 0 ? 0 : Math.min(view.length - 1, Math.max(0, index + (event.key === "ArrowDown" ? 1 : -1)));
    setSelected(view[next].id);
    setPage(Math.floor(next / PAGE_SIZE));
  }}>
    <header aria-label="機會篩選">
      <input aria-label="搜尋標的" placeholder="搜尋標的" value={query} onChange={(e) => setQuery(e.target.value)} />
      <select aria-label="榜單" value={board} onChange={(e) => selectSort(e.target.value as Board, false)}>
        <option value="spread">價差榜</option><option value="carry">資金費榜</option>
      </select>
      <select aria-label="產品組合" value={kind} onChange={(e) => setKind(Number(e.target.value))}>
        <option value="-1">全部組合</option><option value="2">永續 × 永續</option>
        <option value="1">現貨 × 永續</option><option value="0">現貨 × 現貨</option>
      </select>
      <select aria-label="最小成交額" value={minVol} onChange={(e) => setMinVol(Number(e.target.value))}>
        <option value="0">全部成交額</option><option value="1000000">≥1M</option>
        <option value="10000000">≥10M</option>
      </select>
      <label><input type="checkbox" checked={onlyNew} onChange={(e) => setOnlyNew(e.target.checked)} />隱藏本次已加入</label>
      <span role="status">{status ?? `${view.length} 組`}</span>
    </header>
    <header aria-label="交易所篩選">
      {venues.map((venue) => <button key={venue} aria-pressed={!excluded.includes(venue)}
        onClick={() => setExcluded((old) => old.includes(venue) ? old.filter((v) => v !== venue) : [...old, venue])}>{venue}</button>)}
    </header>
    <div className="content">
      <div className="table" onMouseEnter={() => { hover.current = true; }} onMouseLeave={() => { hover.current = false; }}>
        <table>
          <thead><tr>{COLUMNS.map(([label, key]) => (
            <th key={label} aria-sort={key === sort.key ? sort.ascending ? "ascending" : "descending" : undefined}>
              {key ? <button className="column" onClick={() => selectSort(key, true)}>{label}</button> : label}
            </th>
          ))}</tr></thead>
          <tbody>{view.slice(current * PAGE_SIZE, (current + 1) * PAGE_SIZE).map((r) => (
            <tr key={r.id} className={selected === r.id ? "selected" : ""}>
              <td><button aria-label={pinned.includes(r.id) ? "取消置頂" : "置頂"} aria-pressed={pinned.includes(r.id)}
                disabled={busy || !ready} onClick={() => void togglePin(r.id)}>{pinned.includes(r.id) ? "★" : "☆"}</button></td>
              <td><button className="asset" onClick={() => setSelected(selected === r.id ? "" : r.id)}>{r.base}</button></td>
              <td><div>{r.long}</div><div>{r.short}</div></td>
              <td><div><Funding market={data!.markets[r.long]} /></div><div><Funding market={data!.markets[r.short]} /></div></td>
              <td>{percent(r.carry, 4)}</td><td>{percent(r.spread)}</td><td>{r.volume === null ? "—" : volume.format(r.volume)}</td>
              <td>{age(r.observedAt)}</td>
              <td><button disabled={failed || busy || !ready || watched.includes(r.id)} onClick={() => void add(r)}>
                {watched.includes(r.id) ? "已加入" : "加入自選"}</button></td>
            </tr>
          ))}</tbody>
        </table>
        {data && !view.length && !failed && <p>沒有符合條件的組合</p>}
        {pages > 1 && <footer>
          <button disabled={!current} onClick={() => setPage(current - 1)}>上一頁</button>
          <span>{current + 1} / {pages}</span>
          <button disabled={current + 1 >= pages} onClick={() => setPage(current + 1)}>下一頁</button>
        </footer>}
        <p role="status">{action}</p>
      </div>
      {row && data && <Detail key={row.id} row={row} markets={data.markets} close={() => setSelected("")} />}
    </div>
  </main>;
}

createRoot(document.getElementById("root")!).render(<App />);
