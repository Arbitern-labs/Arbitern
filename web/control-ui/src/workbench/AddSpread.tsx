//! 添加价差（方案 I 原型）：两条腿各自搜索选择（交易所、产品、原生品种），可以跨交易所、跨产品，也可以是不同的币。
//! 搜索结果列出每个品种的 24h 成交量、成交额与平台持仓（后端按需读取并缓存 60 秒，仅供选品参考）。
//! 选好后列出加入前的检查项与开平依据，按钮为“加入自选，只看行情”和“加入并设置规则”。
//! 加入自选即创建后端的监控组合（开始订阅两条腿的行情）；设置规则由工作台随后打开策略窗口完成。
//! 不负责规则参数与下单。
import { useEffect, useMemo, useRef, useState } from "react";
import { createOpportunity, getCatalogStats, listAccounts, listCoinNameMappings, searchMarkets } from "../api/control-api";
import type { AccountView, CoinNameMapping, HedgingRecord, MarketStats, OpportunityView, RegisteredMarketView } from "../api/contracts";
import { mappedCoinName } from "../strategyMarkets";
import { VENUE_LABELS } from "../VenueLogo";
import { accountRouteOptions, defaultEligibleRouteId, arbiternMarketId } from "../ArbiternPanels";
import { isAbort, message } from "../hedgingModel";
import { currentLanguage, t } from "../i18n";
import { Sk, SkGroup, SkRows } from "../ui/Skeleton";

type Slot = "A" | "B";
export type Product = "spot" | "perp" | "delivery";
export const PRODUCTS: Record<Product, string> = { spot: t("现货"), perp: t("永续"), delivery: t("交割") };
/** 交割合约的品种名带到期日，如 BTCUSDT-26DEC26、BTC-USDT-261226、BTCUSD_260925。 */
const DELIVERY = /[-_](\d{6}|\d{2}[A-Z]{3}\d{2})$/;
export const productOf = (m: RegisteredMarketView): Product | null =>
  m.kind === "spot" ? "spot" : m.kind === "contract" ? (DELIVERY.test(m.instrument) ? "delivery" : "perp") : null;
export const marketId = (m: Pick<RegisteredMarketView, "venue" | "market_type">) => arbiternMarketId(m.venue, m.market_type);
export const same = (x: RegisteredMarketView | null, y: RegisteredMarketView | null) => Boolean(x && y && x.venue === y.venue && x.market_type === y.market_type && x.instrument === y.instrument);
export const baseOf = (m: RegisteredMarketView) => m.base_asset || m.instrument;
/** 判断“是不是同一标的”用的名字：先用币名映射，再用后端规范化的 group.name（1000BONK 与 kBONK 都是 BONK），
 *  最后才退回交易所原始 base。各交易所对同一标的命名不同，不能直接比较原始名字。 */
export const underlyingOf = (m: RegisteredMarketView, mappings: CoinNameMapping[] = []) =>
  (mappedCoinName(m, mappings) || m.group?.name || baseOf(m)).toUpperCase();
/** 卖出腿是合约时才能按比值开平。 */
export const ratioAllowedFor = (b: RegisteredMarketView) => productOf(b) !== "spot";
/** 新规则的默认开平依据：不同标的且允许比值时为比值，否则为差价；用户仍可手动切换。 */
export function defaultBasis(a: RegisteredMarketView, b: RegisteredMarketView, mappings: CoinNameMapping[] = []): "spread" | "ratio" {
  return ratioAllowedFor(b) && underlyingOf(a, mappings) !== underlyingOf(b, mappings) ? "ratio" : "spread";
}
const unitOf = (m: RegisteredMarketView) => Number((m as { group?: { divider?: string }; price_unit?: number }).group?.divider ?? (m as { price_unit?: number }).price_unit ?? 1) || 1;
const fmt = (v: number, d: number) => v.toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
/** 成交额、持仓等大数：中文以亿 / 万为单位，英文以 B / M / K 为单位；添加弹窗与机会页共用。 */
export const fmtVol = (v: number | null) => {
  if (v == null) return "—";
  if (currentLanguage() === "en") {
    return v >= 1e9 ? `${fmt(v / 1e9, 2)}B` : v >= 1e6 ? `${fmt(v / 1e6, v < 1e7 ? 2 : 1)}M` : v >= 1e3 ? `${fmt(v / 1e3, v < 1e4 ? 2 : 1)}K` : fmt(v, v < 100 ? 2 : 0);
  }
  return v >= 1e8 ? `${fmt(v / 1e8, 1)} 亿` : v >= 1e4 ? `${fmt(v / 1e4, v < 1e5 ? 2 : v < 1e6 ? 1 : 0)} 万` : fmt(v, v < 100 ? 2 : 0);
};
const num = (v: string | undefined) => (v == null ? null : Number(v));
const statsKey = (m: { venue: string; market_type: string; instrument: string }) => `${m.venue}:${m.market_type}:${m.instrument}`;
/** 每次请求的品种上限（与后端一致）。 */
const STATS_BATCH = 100;

/** 搜索结果的 24h 成交与持仓：结果变化后补读还没有的品种，弹窗打开期间保留；读不到的记为 null，不再重复请求。 */
function useCatalogStats(markets: RegisteredMarketView[]) {
  const [stats, setStats] = useState<Map<string, MarketStats | null>>(new Map());
  const requested = useRef(new Set<string>());
  const controller = useRef<AbortController | null>(null);
  useEffect(() => { controller.current = new AbortController(); return () => controller.current?.abort(); }, []);
  useEffect(() => {
    const timer = window.setTimeout(() => {
      const groups = new Map<string, RegisteredMarketView[]>();
      for (const m of markets) {
        const k = statsKey(m);
        if (requested.current.has(k)) continue;
        requested.current.add(k);
        const g = `${m.venue}:${m.market_type}`;
        groups.set(g, [...(groups.get(g) ?? []), m]);
      }
      for (const group of groups.values()) {
        for (let i = 0; i < group.length; i += STATS_BATCH) {
          const batch = group.slice(i, i + STATS_BATCH);
          void getCatalogStats(batch[0].venue, batch[0].market_type, batch.map((m) => m.instrument), controller.current?.signal)
            .catch(() => [] as MarketStats[])
            .then((items) => {
              const byInstrument = new Map(items.map((x) => [x.instrument, x]));
              setStats((cur) => { const next = new Map(cur); for (const m of batch) next.set(statsKey(m), byInstrument.get(m.instrument) ?? null); return next; });
            });
        }
      }
    }, 300);
    return () => window.clearTimeout(timer);
  }, [markets]);
  return stats;
}

export const legLong = (m: RegisteredMarketView) => `${VENUE_LABELS[m.venue]} ${PRODUCTS[productOf(m) ?? "perp"]} ${m.instrument}`;

/** 每条腿可用的执行钱包（按已添加账户的允许交易产品）与可交易的“交易所 + 产品”列表（去重），并带出原始账户列表（保持添加顺序）；添加弹窗与机会页共用。 */
export function useWalletRoutes() {
  const [accounts, setAccounts] = useState<AccountView[]>([]);
  useEffect(() => {
    const controller = new AbortController();
    void listAccounts(controller.signal).then(setAccounts).catch(() => undefined);
    return () => controller.abort();
  }, []);
  const routes = useMemo(() => accountRouteOptions(accounts), [accounts]);
  const tradable = useMemo(() => [...new Map(routes.map((r) => [`${r.account.venue}:${r.market_type}`, { venue: r.account.venue, market_type: r.market_type }])).values()], [routes]);
  // 钱包只取决于“交易所 + 产品”：按它缓存，排序和渲染上千行时不再逐行遍历全部账户路由
  const wallet = useMemo(() => {
    const cache = new Map<string, string | null>();
    return (m: RegisteredMarketView) => {
      const k = `${m.venue}:${m.market_type}`;
      if (!cache.has(k)) cache.set(k, routes.find((r) => r.id === defaultEligibleRouteId(routes, m))?.account.alias ?? null);
      return cache.get(k)!;
    };
  }, [routes]);
  return { wallet, tradable, accounts };
}

/** 品种搜索（添加价差弹窗与截面价差的监控组编辑共用）：除了全目录搜索，再对每个有钱包的“交易所 + 产品”各搜一次，
 *  每页回来就合并显示；结果按“有钱包 → 标的与搜索词相同 → 交易所 → 产品 → 计价币”排序。 */
export function useMarketSearch(term: string, prod: "all" | Product) {
  const [results, setResults] = useState<RegisteredMarketView[]>([]);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const { wallet, tradable } = useWalletRoutes();
  const tradableKey = tradable.map((r) => `${r.venue}:${r.market_type}`).join("|");
  useEffect(() => {
    const controller = new AbortController();
    setSearching(true);
    const timer = window.setTimeout(() => {
      // 目录很大、每次只取前 80 条：除了全目录搜索，再对每个有钱包的“交易所 + 产品”各搜一次，
      // 保证可交易的品种一定在结果里，排序时排在前面。每一页回来就合并显示，不等全部完成。
      const kind = prod === "spot" ? "spot" as const : prod === "all" ? undefined : "contract" as const;
      const q = term.trim();
      const seen = new Set<string>();
      let merged: RegisteredMarketView[] = [], first = true, failed: unknown = null;
      const add = (items: RegisteredMarketView[]) => {
        if (controller.signal.aborted) return;
        const fresh = items.filter((m) => {
          const k = `${m.venue}:${m.market_type}:${m.instrument}`;
          if (seen.has(k)) return false;
          seen.add(k);
          return productOf(m) && marketId(m) && (prod === "all" || productOf(m) === prod);
        });
        merged = first ? fresh : [...merged, ...fresh];
        first = false;
        setResults(merged);
      };
      const pages = [searchMarkets(q, controller.signal, kind ? { kind } : undefined), ...tradable.map((r) => searchMarkets(q, controller.signal, { ...r, kind }))]
        .map((page) => page.then((x) => add(x.items), (r: unknown) => { failed = r; }));
      void Promise.all(pages).then(() => {
        if (controller.signal.aborted) return;
        setSearchError(first && failed && !isAbort(failed) ? message(failed, t("品种搜索失败")) : null);
        setSearching(false);
      });
    }, 150);
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [term, prod, tradableKey]);

  const sorted = useMemo(() => {
    const k = term.trim().toUpperCase();
    const order = Object.keys(VENUE_LABELS);
    const po: Record<Product, number> = { spot: 0, perp: 1, delivery: 2 };
    const qo = (m: RegisteredMarketView) => ({ USDT: 0, USDC: 1 } as Record<string, number>)[m.quote_asset ?? ""] ?? 2;
    // 有钱包（可以下单）的排在前面，其次是标的与搜索词完全相同的
    return [...results].sort((x, y) => Number(wallet(y) != null) - Number(wallet(x) != null)
      || Number(baseOf(y).toUpperCase() === k) - Number(baseOf(x).toUpperCase() === k) || baseOf(x).localeCompare(baseOf(y))
      || order.indexOf(x.venue) - order.indexOf(y.venue) || po[productOf(x)!] - po[productOf(y)!] || qo(x) - qo(y));
  }, [results, term, wallet]);
  return { sorted, searching, searchError, wallet };
}

/** 币名映射（设置里配置的“交易所原名 → 统一币名”），用于判断两腿是否同一标的；读取失败时为空。 */
export function useCoinNameMappings(): CoinNameMapping[] {
  const [mappings, setMappings] = useState<CoinNameMapping[]>([]);
  useEffect(() => {
    const controller = new AbortController();
    void listCoinNameMappings(controller.signal).then(setMappings).catch(() => undefined);
    return () => controller.abort();
  }, []);
  return mappings;
}

/** 已在自选中的同一对（监控组合或策略，按 A / B 两腿）；没有时为 null。返回卡片 id。 */
export function watchedPair(A: Pick<RegisteredMarketView, "venue" | "market_type" | "instrument">, B: typeof A, watches: OpportunityView[], records: HedgingRecord[]): string | null {
  const w = watches.find((x) => x.a_leg.venue === A.venue && x.a_leg.market_type === A.market_type && x.a_leg.instrument === A.instrument
    && x.b_leg.venue === B.venue && x.b_leg.market_type === B.market_type && x.b_leg.instrument === B.instrument);
  if (w) return `w:${w.id}`;
  const r = records.find((x) => x.hedging.long.market === marketId(A) && x.hedging.long.pair === A.instrument && x.hedging.short.market === marketId(B) && x.hedging.short.pair === B.instrument);
  return r?.hedging.id ?? null;
}

/** 加入自选前的检查项（与原型 pairNotes 一致）；添加弹窗与机会页共用。 */
export function pairNotes(A: RegisteredMarketView, B: RegisteredMarketView, wallet: (m: RegisteredMarketView) => string | null, mappings: CoinNameMapping[] = []): Array<[string, string]> {
  const ratioOK = ratioAllowedFor(B), notes: Array<[string, string]> = [];
  const [ua, ub] = [underlyingOf(A, mappings), underlyingOf(B, mappings)];
  notes.push(ua === ub
    ? ["ok", t("两腿同一标的（{0}{1}），默认按差价", [ua, baseOf(A) !== baseOf(B) ? `：${baseOf(A)} / ${baseOf(B)}` : ""])]
    : ["info", t("两腿标的不同（{0} / {1}）{2}", [ua, ub, ratioOK ? t("，默认按比值；若其实是同一标的可切到差价，或在设置里配置币名映射") : ""])]);
  if (A.venue === B.venue) notes.push(["", t("同一交易所内跨产品（{0} {1} ⇄ {2}）", [VENUE_LABELS[A.venue], PRODUCTS[productOf(A)!], PRODUCTS[productOf(B)!]])]);
  if (A.quote_asset && B.quote_asset && A.quote_asset !== B.quote_asset) notes.push(["warn", t("计价币不同（{0} / {1}）：收益按名义金额合计，不换汇", [A.quote_asset, B.quote_asset])]);
  for (const [k, m] of [["A", A], ["B", B]] as const) {
    if (productOf(m) === "delivery") notes.push(["", t("{0} 腿是交割合约；仓位按完整品种单独记账，不与永续合并", [k])]);
    if (unitOf(m) > 1) notes.push(["", t("{0} 腿 1 单位 = {1} {2}；数量按币名映射和交易所规则换算，不按名字前缀猜", [k, unitOf(m), baseOf(m)])]);
    if (!wallet(m)) notes.push(["warn", t("{0} 没有可用钱包：可以加入自选，不能设置规则", [legLong(m)])]);
  }
  if (!ratioOK) notes.push(["", t("卖出腿是现货，只能按差价开平")]);
  return notes;
}

export interface AddCommit { mode: "watch" | "rule"; opportunityId: string; a: RegisteredMarketView; b: RegisteredMarketView; basis: "spread" | "ratio"; /** 机会页的“＋ 自选”：留在当前页。 */ stay?: boolean }

export function AddSpread({ watches, records, onClose, onCommitted, onOpenExisting }: {
  watches: OpportunityView[];
  records: HedgingRecord[];
  onClose: () => void;
  onCommitted: (c: AddCommit) => void | Promise<void>;
  onOpenExisting: (id: string) => void;
}) {
  const [active, setActive] = useState<Slot>("A");
  const [legs, setLegs] = useState<Record<Slot, RegisteredMarketView | null>>({ A: null, B: null });
  const [q, setQ] = useState<Record<Slot, string>>({ A: "", B: "" });
  const [prod, setProd] = useState<"all" | Product>("all");
  const [basis, setBasis] = useState<"spread" | "ratio">("spread");
  const [basisTouched, setBasisTouched] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  const { sorted, searching, searchError, wallet } = useMarketSearch(q[active], prod);
  const mappings = useCoinNameMappings();
  useEffect(() => { inputRef.current?.focus(); }, [active]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); e.stopImmediatePropagation(); onClose(); } };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  const stats = useCatalogStats(sorted);

  const pick = (m: RegisteredMarketView) => {
    const other: Slot = active === "A" ? "B" : "A";
    if (same(legs[other], m)) return;
    setLegs((l) => ({ ...l, [active]: m }));
    setBasisTouched(false);
    if (!legs[other]) { setActive(other); setQ((cur) => (cur[other] ? cur : { ...cur, [other]: baseOf(m) })); }
  };
  const swap = () => { setLegs((l) => ({ A: l.B, B: l.A })); setQ((c) => ({ A: c.B, B: c.A })); setBasisTouched(false); };

  const { A, B } = legs;
  const ratioOK = Boolean(B && ratioAllowedFor(B));
  const effectiveBasis = !A || !B ? basis : basisTouched ? (basis === "ratio" && !ratioOK ? "spread" : basis) : defaultBasis(A, B, mappings);
  const dup = A && B ? watchedPair(A, B, watches, records) : null;
  const notes: Array<[string, string]> = A && B ? [...pairNotes(A, B, wallet, mappings), ...(dup ? [["warn", t("这一对已在自选中")] as [string, string]] : [])] : [];
  const missing = [A, B].filter((m): m is RegisteredMarketView => m != null && !wallet(m));

  const commit = async (mode: "watch" | "rule") => {
    if (!A || !B) return;
    setBusy(true); setError(null);
    try {
      const created = await createOpportunity({ first: A, second: B });
      await onCommitted({ mode, opportunityId: created.opportunity_id, a: A, b: B, basis: effectiveBasis });
    } catch (r: unknown) { setError(message(r, t("加入自选失败"))); }
    finally { setBusy(false); }
  };

  const slot = (k: Slot) => {
    const m = legs[k];
    return (
      <div className={`slot ${active === k ? "active" : ""}`} role="button" tabIndex={0} aria-label={k === "A" ? t("A 买入腿") : t("B 卖出腿")}
        onClick={() => setActive(k)} onKeyDown={(e) => { if (e.key === "Enter") setActive(k); }}>
        {m ? <button type="button" className="clr" aria-label={t("清除")} onClick={(e) => { e.stopPropagation(); setLegs((l) => ({ ...l, [k]: null })); setActive(k); }}>×</button> : null}
        <div className="sh"><span>{k === "A" ? t("A · 买入腿") : t("B · 卖出腿")}</span><span>{m ? `${baseOf(m)}${unitOf(m) > 1 ? ` ×${unitOf(m)}` : ""}` : ""}</span></div>
        {m ? <>
          <div className="ss">{VENUE_LABELS[m.venue]}:{m.instrument}</div>
          <div className="sm"><span className="pill">{PRODUCTS[productOf(m)!]}</span>{m.quote_asset ? <span className="pill">{m.quote_asset}</span> : null}
            {wallet(m) ? <span className="pill ok">{t("钱包")} {wallet(m)}</span> : <span className="pill warn">{t("缺少钱包")}</span>}</div>
        </> : <div className="ph2">{active === k ? t("在下方搜索并选择") : t("点击后搜索")}</div>}
      </div>
    );
  };

  return (
    <div className="scrim a2-add-scrim" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <div className="modal a2-add-drawer" role="dialog" aria-modal="true" aria-label={t("添加价差")}>
        <div className="mhead"><h3>{t("添加价差")}</h3><button type="button" className="btn ghost icon" aria-label={t("关闭")} onClick={onClose}>✕</button></div>
        <div className="mbody">
          <div className="slots">{slot("A")}<button type="button" className="btn icon swapb" aria-label={t("交换两腿")} title={t("交换两腿")} onClick={swap}>⇄</button>{slot("B")}</div>
          <div className="srow">
            <input ref={inputRef} autoComplete="off" spellCheck={false} aria-label={t("搜索品种")} value={q[active]}
              placeholder={t("搜索 {0}：币名、统一名或完整原生品种，如 BTC、SKHYNIX、1000PEPEUSDT", [active === "A" ? t("A 买入腿") : t("B 卖出腿")])}
              onChange={(e) => setQ((c) => ({ ...c, [active]: e.target.value }))}
              onKeyDown={(e) => { if (e.key === "Enter") { const first = sorted.find((m) => !same(legs[active === "A" ? "B" : "A"], m)); if (first) pick(first); } }} />
            <div className="seg">{([["all", t("全部")], ["spot", t("现货")], ["perp", t("永续")], ["delivery", t("交割")]] as const).map(([k, l]) => (
              <button key={k} type="button" className={prod === k ? "on" : ""} onClick={() => setProd(k)}>{l}</button>))}</div>
          </div>
          <div className="results">
            {sorted.length ? <table className="g"><thead><tr><th>{t("交易所")}</th><th>{t("产品")}</th><th>{t("原生品种")}</th><th>{t("标的")}</th><th className="r">{t("24h 成交量")}</th><th className="r">{t("24h 成交额")}</th><th className="r">{t("平台持仓")}</th><th>{t("计价")}</th><th>{t("钱包")}</th></tr></thead><tbody>
              {sorted.map((m) => {
                const dis = same(legs[active === "A" ? "B" : "A"], m);
                const st = stats.get(statsKey(m)), pending = !stats.has(statsKey(m));
                const cell = (v: number | null, title?: string) => <td className="r num" title={title}>{pending ? <span className="mute">…</span> : fmtVol(v)}</td>;
                return <tr key={`${m.venue}:${m.market_type}:${m.instrument}`} className={`clk ${dis ? "dis" : ""} ${same(legs[active], m) ? "selrow" : ""}`} title={dis ? t("已用作另一条腿") : undefined} onClick={() => pick(m)}>
                  <td>{VENUE_LABELS[m.venue]}</td><td>{PRODUCTS[productOf(m)!]}</td>
                  <td className="num">{m.instrument}{productOf(m) === "delivery" ? <span className="pill">{t("交割")}</span> : null}</td>
                  <td>{baseOf(m)}{unitOf(m) > 1 ? <span className="mute"> ×{unitOf(m)}</span> : null}</td>
                  {cell(num(st?.base_volume_24h), st?.base_volume_24h ? `${st.base_volume_24h} ${m.base_asset ?? ""}` : undefined)}
                  {cell(num(st?.quote_volume_24h), st?.quote_volume_24h ? `${st.quote_volume_24h} ${m.quote_asset ?? ""}` : undefined)}
                  {cell(num(st?.open_interest_value), st?.open_interest ? t("持仓 {0} {1}", [st.open_interest, m.base_asset ?? ""]) : undefined)}
                  <td>{m.quote_asset ?? "—"}</td>
                  <td>{wallet(m) ? <span className="up">{wallet(m)}</span> : <span className="warn">{t("未添加")}</span>}</td></tr>;
              })}</tbody></table>
              : searching ? <SkRows rows={5} cols={[12, 8, 22, 8, 10, 10, 10, 8]} rowH={34} label={t("正在搜索")} />
              : <div className="tempty">{t("没有找到「{0}」。可以输入完整原生品种，或在「设置 → 交易所 → 币名映射」里添加统一名。", [q[active]])}</div>}
          </div>
          <div className="decide">
            {A && B ? <>
              <div className="notes">{notes.map(([c, t], i) => <div key={i} className={`note ${c}`}>{t}</div>)}</div>
              <div className="basis-box"><span>{t("开平依据")}</span><div className="seg">{([["spread", t("差价")], ["ratio", t("比值")]] as const).map(([k, l]) => (
                <button key={k} type="button" className={effectiveBasis === k ? "on" : ""} disabled={k === "ratio" && !ratioOK} onClick={() => { setBasis(k); setBasisTouched(true); }}>{l}</button>))}</div></div>
            </> : <div className="notes"><div className="note">{t("两条腿分别选择：可以是不同交易所、不同产品，也可以是不同的币。")}</div>
              <div className="note">{t("选好一条腿后，另一条会按它的标的预填搜索；改成其他币即可组成异币价差。")}</div></div>}
          </div>
        </div>
        <div className="mfoot">
          {!A || !B ? <><span className="why" style={{ color: "var(--text-3)" }}>{t("还需要选择")}{!A && !B ? t("两条腿") : !A ? t(" A 腿") : t(" B 腿")}</span>
            <button type="button" className="btn" onClick={onClose}>{t("取消")}</button><button type="button" className="btn" disabled>{t("加入自选")}</button><button type="button" className="btn primary" disabled>{t("加入并设置规则")}</button></>
            : dup ? <><span className="why">{t("这一对已在自选中")}</span><button type="button" className="btn" onClick={onClose}>{t("取消")}</button>
              <button type="button" className="btn primary" onClick={() => onOpenExisting(dup)}>{t("打开已有价差")}</button></>
            : <>{error ?? searchError ? <span className="why">{error ?? searchError}</span> : missing.length ? <span className="why">{t("缺少钱包：")}{missing.map(legLong).join("、")}</span> : null}
              <button type="button" className="btn" onClick={onClose}>{t("取消")}</button>
              <button type="button" className="btn" disabled={busy} onClick={() => void commit("watch")}>{t("加入自选，只看行情")}</button>
              <button type="button" className="btn primary" disabled={busy || missing.length > 0} onClick={() => void commit("rule")}>{t("加入并设置规则")}</button></>}
        </div>
      </div>
    </div>
  );
}
