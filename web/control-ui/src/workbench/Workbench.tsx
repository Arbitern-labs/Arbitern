//! 新工作台（方案 I）的应用外壳。
//! 启动顺序：挂载即建立控制流（useControlPlane，含只看行情的监控组合）、策略轮询（useHedgingWall）与账户读取，再按页面渲染：
//!   自选（卡片墙：有规则的策略 + 只看行情的价差；选中后三栏：卡片 / 详情中栏 / 右栏摘要）、机会（现有监控列表）、利润（已结算回合的利润曲线与拆解）、设置（交易所设置页）。
//! 插件清单独立读取，选中已配置的插件后才挂载沙箱面板。面板卸载或重载时关闭消息通道。
//! 顶栏有命令面板（⌘K 或 /）与添加价差（N）；底部面板为持仓 / 订单 / 成交 / 资金费 / 回合 / 日志，可最小化；状态栏显示下单延迟、权益、今日净收益与最高风险。
//! 添加价差先加入自选（创建监控组合），设置规则与编辑策略都在策略窗口里进行；策略卡片可创建 A/B 两腿对调的反向卡片（同样经设置规则窗口）。卸载时各数据源各自取消请求。
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import type { AccountView, HedgingLeg, HedgingRecord, OpportunityView, RegisteredMarketView, SpreadHistoryPeriod, SpreadHistorySource } from "../api/contracts";
import { closeHedging, createOpportunity, deleteHedging, deleteOpportunity, listAccounts, listHaltedMarkets, listOpportunityMetrics, rebalanceHedging, searchMarkets, updateHedging, updateOpportunity } from "../api/control-api";
import { useControlPlane } from "../useControlPlane";
import { shareMap } from "../structuralShare";
import { usePageVisible } from "../usePageVisible";
import { useBuyFillNotifications } from "../buyFillNotifications";
import { useExecutionApiLatency } from "../App";
import { SettingsPage } from "./SettingsPage";
import { accountRouteOptions, catalogPairForLeg, defaultEligibleRouteId, arbiternMarketId } from "../ArbiternPanels";
import { HEDGING_CARD_METRICS, message, supportsManualLeverageMarket } from "../hedgingModel";
import { strategyCoinLabel } from "../strategyMarkets";
import { hedgingUpdateRequest, setHedgingStatus } from "./actions";
import { AddSpread, defaultBasis, marketId, useCoinNameMappings, type AddCommit } from "./AddSpread";
import { canRemove, cardView, isManualClose, removeHint, symbolOf, type CardView } from "./cardModel";
import { CardWall } from "./CardWall";
import { CardMenu, ConfirmDialog, Palette, StatusBar, TopBar, type CardMenuItem, type ConfirmRequest, type Page, type PaletteItem } from "./Chrome";
import { DetailCenter, DetailSide, WatchCenter, WatchSide, type Draft } from "./Detail";
import { DEFAULT_RANGE, type ChartRange } from "./SpreadChart";
import { OppsPage, useOpportunityFeed } from "./Opps";
import { ProfitPage } from "./ProfitPage";
import { monitorWatch } from "./monitorWatch";
import { MonitorPage } from "./MonitorPage";
import { HistoryPluginEntry, PluginHost, usePluginRegistry, type PreparePluginWatch } from "./PluginHost";
import { copyText } from "./clipboard";
import { useNewErrorNotice } from "./errorLog";
import { oneClickClose, oneClickOpen, oneClickRestore } from "./oneClick";
import { blankRecord, regressionFromMidBps, regressionFromRatio } from "./ruleDraft";
import { StrategyWindow } from "./StrategyWindow";
import { Terminal } from "./Terminal";
import { useHedgingWall } from "./useHedgingWall";
import { baseGuess, coveredBy, haltedKey, isWatchId, watchId, watchView as watchViewOf, type HaltedMarkets } from "./watchModel";
import "./workbench.css";
import "./proto.css";
import { t } from "../i18n";

const SIDE_W = 300, AUTO_DETAIL = 640;

type Editor =
  | { mode: "edit"; id: string }
  | { mode: "create"; record: HedgingRecord; view: CardView; basis: "spread" | "ratio"; history: { source: SpreadHistorySource; id: string }; watch: string };

function useAccountsList() {
  const [accounts, setAccounts] = useState<AccountView[]>([]);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => listAccounts(controller.signal).then(setAccounts).catch(() => undefined);
    void load();
    const timer = window.setInterval(() => void load(), 15_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [visible]);
  return accounts;
}

/** 订阅中、交易所已停止交易的品种（键见 haltedKey → 交易所原始状态），每分钟刷新；读取失败时保留上一次结果。 */
function useHaltedMarkets(): HaltedMarkets {
  const [halted, setHalted] = useState<HaltedMarkets>(new Map());
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => listHaltedMarkets(controller.signal)
      .then((items) => setHalted((prev) => shareMap(prev, new Map(items.map((m) => [haltedKey(m.venue, m.market_type, m.instrument), m.status])))))
      .catch(() => undefined);
    void load();
    const timer = window.setInterval(() => void load(), 60_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [visible]);
  return halted;
}

/** 自选组合的两腿指标（资金费等，顺序同 HEDGING_CARD_METRICS），5 秒刷新；读取失败保留上一份。 */
function useOpportunityMetrics(): Map<string, HedgingRecord["metrics"]> {
  const [metrics, setMetrics] = useState<Map<string, HedgingRecord["metrics"]>>(new Map());
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    const load = () => listOpportunityMetrics(HEDGING_CARD_METRICS, controller.signal)
      .then((items) => setMetrics((prev) => shareMap(prev, new Map(items.map((m) => [m.id, m.metrics])))))
      .catch(() => undefined);
    void load();
    const timer = window.setInterval(() => void load(), 5_000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [visible]);
  return metrics;
}

/** 两腿目录项 → 新建规则的两腿：按默认钱包规则为每条腿选账户；缺钱包的腿列出名称。 */
function legsFor(a: RegisteredMarketView, b: RegisteredMarketView, accounts: AccountView[]) {
  const routes = accountRouteOptions(accounts);
  const leg = (m: RegisteredMarketView): HedgingLeg | null => {
    const route = routes.find((r) => r.id === defaultEligibleRouteId(routes, m));
    const market = arbiternMarketId(m.venue, m.market_type);
    return route && market ? { market, pair: m.instrument, account: route.account.exchange_account_id } : null;
  };
  return { long: leg(a), short: leg(b) };
}
const sameLeg = (x: HedgingLeg, y: HedgingLeg) => x.market === y.market && x.pair === y.pair && x.account === y.account;
const catalogOf = (l: OpportunityView["a_leg"]): RegisteredMarketView => ({ venue: l.venue, market_type: l.market_type, instrument: l.instrument });
/** 自选的腿只有交易所、产品与原生品种；从目录取完整条目（含规范化标的 group），取不到时为 null。 */
async function catalogEntryOf(l: Pick<RegisteredMarketView, "venue" | "market_type" | "instrument">, signal?: AbortSignal): Promise<RegisteredMarketView | null> {
  const page = await searchMarkets(l.instrument, signal, { venue: l.venue, market_type: l.market_type });
  return page.items.find((m) => m.venue === l.venue && m.market_type === l.market_type && m.instrument === l.instrument) ?? null;
}

function pluginLeg(symbol: unknown): Parameters<typeof catalogEntryOf>[0] {
  const match = typeof symbol === "string" && symbol.length <= 160
    ? /^([a-z][a-z0-9_]*):([a-z][a-z0-9_]*):([^\s\p{Cc}]+)$/u.exec(symbol) : null;
  if (!match) throw new Error("Invalid market identity");
  const [, venue, market_type, instrument] = match;
  const leg = { venue, market_type, instrument } as Parameters<typeof catalogEntryOf>[0];
  if (!marketId(leg)) throw new Error("Unsupported market");
  return leg;
}

function pluginPair(args: unknown, allowAnchor = false) {
  if (!args || typeof args !== "object" || !("long" in args) || !("short" in args)
      || args.long === args.short
      || Object.keys(args).some((key) => key !== "long" && key !== "short" && !(allowAnchor && key === "anchorRatio"))) {
    throw new Error("Invalid watch pair");
  }
  return { long: pluginLeg(args.long), short: pluginLeg(args.short) };
}

export function Workbench() {
  const notifyBuyFill = useBuyFillNotifications();
  // 工作台不展示 snapshot.records（导出时现读），因此不轮询记录。
  const { snapshot, connection } = useControlPlane(notifyBuyFill, { pollRecords: false });
  /* 自选的监控组合以控制流推送为准；加入 / 移除成功后先在本地生效（卡片立即出现或消失），
     推送到达后自然由真实数据接管，避免推送延迟时看起来像没加进去。 */
  const [pendingAdd, setPendingAdd] = useState<OpportunityView[]>([]);
  const [pendingDel, setPendingDel] = useState<Set<string>>(new Set());
  const opportunities = useMemo(() => {
    const live = new Set(snapshot.opportunities.map((o) => o.id));
    return [...snapshot.opportunities.filter((o) => !pendingDel.has(o.id)), ...pendingAdd.filter((o) => !live.has(o.id) && !pendingDel.has(o.id))];
  }, [snapshot.opportunities, pendingAdd, pendingDel]);
  useEffect(() => {
    const live = new Set(snapshot.opportunities.map((o) => o.id));
    setPendingAdd((cur) => (cur.some((o) => live.has(o.id)) ? cur.filter((o) => !live.has(o.id)) : cur));
    setPendingDel((cur) => ([...cur].some((id) => !live.has(id)) ? new Set([...cur].filter((id) => live.has(id))) : cur));
  }, [snapshot.opportunities]);
  const latency = useExecutionApiLatency();
  const { items, loading, error, refresh } = useHedgingWall();
  const accounts = useAccountsList();
  const [page, setPage] = useState<Page>("watch");
  const plugins = usePluginRegistry();
  const plugin = plugins.find(({ id }) => page === `plugin:${id}`);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  /* 价差图默认看最近 1 天、5 分钟一根；回看范围与周期始终各有一个选中 */
  const [period, setPeriod] = useState<SpreadHistoryPeriod>(DEFAULT_RANGE[2]);
  const [range, setRange] = useState<ChartRange | null>(DEFAULT_RANGE[0]);
  const pending = useRef(new Set<string>());
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [toasts, setToasts] = useState<Array<{ id: number; text: string; kind: "ok" | "err" | "info" }>>([]);
  const [termMin, setTermMin] = useState(() => localStorage.getItem("arbitern.wb.term-min") === "1");
  const [theme, setTheme] = useState<"dark" | "light">(() => (localStorage.getItem("arbitern.wb.theme") === "light" ? "light" : "dark"));
  const [editor, setEditor] = useState<Editor | null>(null);
  const [adding, setAdding] = useState(false);
  const [palette, setPalette] = useState(false);
  const oppFeed = useOpportunityFeed(page === "opps");
  const halted = useHaltedMarkets();
  const mappings = useCoinNameMappings();
  const watchMetrics = useOpportunityMetrics();
  /* 卡片视图按输入对象缓存：行情只替换变化的组合、轮询结果结构共享，因此未变化的卡片拿到同一个视图对象，memo 生效。 */
  /* 每个监控组合的默认开平依据（与设置规则同一判断：目录规范化标的 + 币名映射）。目录查询是异步的，
     查到之前按差价显示；查询失败保守地按差价。键为组合 id。 */
  const [watchBasis, setWatchBasis] = useState<Map<string, "spread" | "ratio">>(() => new Map());
  const watchCache = useRef(new WeakMap<OpportunityView, { halted: HaltedMarkets; metrics: HedgingRecord["metrics"] | undefined; ratio: boolean; view: CardView }>());
  const watchView = useCallback((o: OpportunityView) => {
    const metrics = watchMetrics.get(o.id);
    const ratio = watchBasis.get(o.id) === "ratio";
    const hit = watchCache.current.get(o);
    if (hit && hit.halted === halted && hit.metrics === metrics && hit.ratio === ratio) return hit.view;
    const view = watchViewOf(o, halted, metrics, ratio);
    watchCache.current.set(o, { halted, metrics, ratio, view });
    return view;
  }, [halted, watchMetrics, watchBasis]);
  const [menu, setMenu] = useState<{ id: string; x: number; y: number } | null>(null);
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  /** 已提交全平、等待账户确认的策略；持仓归零后提示自然消失。 */
  const [closing, setClosing] = useState<Set<string>>(new Set());
  const copy = (text: string) => void copyText(text).then((ok) => notice(ok ? t("已复制 {0}", [text]) : t("复制失败，请手动复制：{0}", [text]), ok ? "ok" : "err"));
  const mainRef = useRef<HTMLElement>(null);
  const [cardCols, setCardColsState] = useState(() => Number(localStorage.getItem("arbitern.wb.cols")) || 0);
  const setCardCols = (n: number) => { setCardColsState(n); localStorage.setItem("arbitern.wb.cols", String(n)); };

  const cardCache = useRef(new WeakMap<HedgingRecord, CardView>());
  const views = useMemo(() => new Map(items.map((r) => {
    let v = cardCache.current.get(r);
    if (!v) { v = cardView(r); cardCache.current.set(r, v); }
    return [r.hedging.id, v];
  })), [items]);
  useEffect(() => {
    setClosing((c) => { const n = new Set([...c].filter((id) => views.get(id)?.hasPosition)); return n.size === c.size ? c : n; });
  }, [views]);
  /* 只看行情的价差：已有规则的组合（两腿相同）只显示策略卡片 */
  const watchList = useMemo(() => opportunities.filter((o) => !coveredBy(o, items)), [opportunities, items]);
  const watchViews = useMemo(() => watchList.map(watchView), [watchList, watchView]);
  // 行情推送会频繁生成新的 watchList；查询中的组合记在 ref 里，避免重复请求目录。
  const basisPending = useRef(new Set<string>());
  useEffect(() => {
    const missing = watchList.filter((o) => !watchBasis.has(o.id) && !basisPending.current.has(o.id));
    for (const o of missing) {
      basisPending.current.add(o.id);
      void Promise.all([catalogEntryOf(o.a_leg), catalogEntryOf(o.b_leg)])
        .catch(() => [null, null] as const)
        .then(([a, b]) => {
          basisPending.current.delete(o.id);
          setWatchBasis((cur) => new Map(cur).set(o.id, a && b ? defaultBasis(a, b, mappings) : "spread"));
        });
    }
  }, [watchList, watchBasis, mappings]);
  /* 按比值显示的组合还没有回归比例时，用第一份实时行情的两腿比值写入一次（后端保存在监控组合上），
     之后卡片与详情显示相对它的偏离 %，新建规则也默认用它。写入中的组合记在 ref 里避免重复提交。 */
  const regressionPending = useRef(new Set<string>());
  useEffect(() => {
    for (const o of watchList) {
      if (watchBasis.get(o.id) !== "ratio" || o.regression_ratio || o.status !== "live" || regressionPending.current.has(o.id)) continue;
      const v = watchView(o);
      const regression = regressionFromMidBps(v.midBps);
      if (!regression) continue;
      regressionPending.current.add(o.id);
      void updateOpportunity(o.id, { first: catalogOf(o.a_leg), second: catalogOf(o.b_leg), key_spread_threshold_bps: o.key_spread_threshold_bps, regression_ratio: regression })
        .catch(() => regressionPending.current.delete(o.id));
    }
  }, [watchList, watchBasis, watchView]);
  const record = selectedId && !isWatchId(selectedId) ? items.find((r) => r.hedging.id === selectedId) ?? null : null;
  const view = record ? views.get(record.hedging.id) ?? null : null;
  const watch = selectedId && isWatchId(selectedId) ? opportunities.find((o) => watchId(o) === selectedId) ?? null : null;
  const watchSel = watch ? watchView(watch) : null;
  const hasDetail = Boolean((record && view) || watchSel);

  const notice = useCallback((text: string, kind: "ok" | "err" | "info" = "info") => {
    const id = Date.now() + Math.random();
    setToasts((t) => [...t, { id, text, kind }]);
    window.setTimeout(() => setToasts((t) => t.filter((x) => x.id !== id)), 3500);
  }, []);
  /* 执行错误常只出现几秒；新出现时弹提示，历史在详情右栏「错误记录」里回看（后端日志保留）。 */
  useNewErrorNotice(views, (name, text) => notice(`${name}：${text}`, "err"));
  const beginMutation = useCallback((id: string) => {
    if (pending.current.has(id)) return;
    pending.current.add(id);
    setBusy(new Set(pending.current));
    return () => {
      pending.current.delete(id);
      setBusy(new Set(pending.current));
    };
  }, []);
  const run = useCallback(async (id: string, work: () => Promise<void>, ok?: string) => {
    const finish = beginMutation(id);
    if (!finish) return;
    try { await work(); if (ok) notice(ok, "ok"); await refresh(); }
    catch (reason: unknown) { notice(message(reason, t("操作失败")), "err"); }
    finally { finish(); }
  }, [beginMutation, notice, refresh]);

  /* 打开详情前先记下当前卡片宽度：三栏布局只减少列数，卡片保持原尺寸（与原型一致，不出现左右缩放） */
  const lockCardWidth = useCallback(() => {
    const grid = mainRef.current?.querySelector<HTMLElement>(".wb-grid");
    const card = grid?.querySelector<HTMLElement>(".wb-card");
    if (grid && card && !grid.style.getPropertyValue("--card-w")) grid.style.setProperty("--card-w", `${card.getBoundingClientRect().width}px`);
  }, []);
  const select = useCallback((id: string | null) => {
    lockCardWidth();
    setSelectedId((cur) => (cur === id ? null : id));
    setDraft(null);
  }, [lockCardWidth]);
  const openDetail = (id: string) => { lockCardWidth(); setSelectedId(id); };
  const actions = useMemo(() => ({
    onSelect: (id: string) => select(id),
    onMenu: (id: string, x: number, y: number) => setMenu({ id, x, y }),
    onToggle: (r: HedgingRecord) => isManualClose(r) ? undefined : void run(r.hedging.id, () => setHedgingStatus(r, r.hedging.status === "disabled" ? "running" : "disabled"), r.hedging.status === "disabled" ? t("策略已启用") : t("策略已暂停")),
    onOneClick: (r: HedgingRecord, kind: "open" | "close") => void run(r.hedging.id, () => (kind === "open" ? oneClickOpen(r) : oneClickClose(r)), kind === "open" ? t("已一键开仓，将分批开到规模上限") : t("清仓已提交，两腿按已确认仓位只减仓")),
  }), [run, select]);

  /* 规则创建后，选中的只看行情价差被策略卡片取代：选中随之切到策略 */
  useEffect(() => {
    if (!selectedId || !isWatchId(selectedId)) return;
    const o = opportunities.find((x) => watchId(x) === selectedId);
    const owner = o ? coveredBy(o, items) : null;
    if (owner) setSelectedId(owner.hedging.id);
  }, [selectedId, opportunities, items]);

  /** 为一对两腿打开“设置规则”：按默认钱包选账户，起点为原型的默认规则。 */
  const openRule = (a: RegisteredMarketView, b: RegisteredMarketView, basis: "spread" | "ratio", opportunityId: string, view: CardView, legs = legsFor(a, b, accounts)) => {
    if (!legs.long || !legs.short) { notice(t("缺少钱包，添加账户后才能设置规则"), "err"); return; }
    const name = strategyCoinLabel(a.base_asset || baseGuess(a.instrument), b.base_asset || baseGuess(b.instrument));
    const ctx = { aContract: supportsManualLeverageMarket(legs.long.market), bContract: supportsManualLeverageMarket(legs.short.market) };
    setEditor({ mode: "create", record: blankRecord(legs.long, legs.short, name, ctx), view: { ...view, name }, basis, history: { source: "opportunity", id: opportunityId }, watch: opportunityId });
  };
  /* 默认依据与添加价差一致：不同标的按比值、同一标的按差价（规范化名与币名映射判断）。
     目录查询失败时无法判断是否同一标的，保守地按差价打开，用户仍可切换。 */
  const openRuleForWatch = (o: OpportunityView) => {
    void Promise.all([catalogEntryOf(o.a_leg), catalogEntryOf(o.b_leg)])
      .catch(() => [null, null] as const)
      .then(([a, b]) => openRule(a ?? catalogOf(o.a_leg), b ?? catalogOf(o.b_leg), a && b ? defaultBasis(a, b, mappings) : "spread", o.id, watchView(o)));
  };
  const missingWallets = (o: OpportunityView) => {
    const legs = legsFor(catalogOf(o.a_leg), catalogOf(o.b_leg), accounts);
    const v = watchView(o);
    return [legs.long ? null : v.legs[0].short, legs.short ? null : v.legs[1].short].filter((x): x is string => x != null);
  };
  /** 新建的监控组合在推送到达前先显示一张“等待行情”的卡片。 */
  const showProvisional = (opportunityId: string, a: RegisteredMarketView, b: RegisteredMarketView, regression: string | null = null) => {
    const provisional: OpportunityView = {
      id: opportunityId, symbol: "", status: "waiting_for_market_data", direction: "long_a_short_b",
      a_leg: { instrument: a.instrument, venue: a.venue, market_type: a.market_type, price: "", size: "" },
      b_leg: { instrument: b.instrument, venue: b.venue, market_type: b.market_type, price: "", size: "" },
      gross_spread_bps: "", key_spread_threshold_bps: null, regression_ratio: regression, age_ms: 0, observed_at: new Date().toISOString(),
    };
    setPendingAdd((cur) => [...cur.filter((o) => o.id !== provisional.id), provisional]);
    return provisional;
  };
  const committed = async (c: AddCommit, regression?: string | null) => {
    setAdding(false);
    const provisional = showProvisional(c.opportunityId, c.a, c.b, regression);
    if (c.stay) { notice(t("已加入自选，开始订阅两条腿的行情"), "ok"); return; }
    setPage("watch");
    openDetail(`w:${c.opportunityId}`);
    if (c.mode === "rule") {
      openRule(c.a, c.b, c.basis, c.opportunityId, watchView(provisional));
      notice(t("已加入自选，请完成规则设置"), "ok");
    } else notice(t("已加入自选，开始订阅两条腿的行情"), "ok");
  };
  const pluginWatchLookup = (args: unknown) => {
    const { long, short } = pluginPair(args);
    return monitorWatch(long, short, opportunities, items);
  };
  const openExisting = (id: string) => { setPage("watch"); openDetail(id); };
  const preparePluginWatch: PreparePluginWatch = async (args, signal, pluginId) => {
    const { long, short } = pluginPair(args, pluginId === "xsec");
    const [first, second] = await Promise.all([catalogEntryOf(long, signal), catalogEntryOf(short, signal)]);
    if (!first || !second) throw new Error("Unknown market");
    const basis = defaultBasis(first, second, mappings);
    const anchor = args && typeof args === "object" && "anchorRatio" in args ? args.anchorRatio : null;
    const regression = basis === "ratio" && typeof anchor === "number" ? regressionFromRatio(anchor) : null;
    return {
      body: t("买入 {0}，卖出 {1}。", [`${long.venue}:${long.market_type}:${long.instrument}`,
        `${short.venue}:${short.market_type}:${short.instrument}`]),
      commit: async () => {
        const created = await createOpportunity({ first, second, ...(regression ? { regression_ratio: regression } : {}) });
        await committed({ mode: "watch", opportunityId: created.opportunity_id, a: first, b: second, basis, stay: true }, regression);
        return created.opportunity_id;
      },
    };
  };
  /** 创建反向卡片：A/B 两腿对调（原 B 腿做多、原 A 腿做空），每条腿沿用原来的钱包；价差依据跟随原卡，
   *  其余参数从默认规则开始，由用户在“设置规则”窗口里调整，创建后默认暂停。反向组合没有监控时先加入自选，供价差图与实时行情使用。 */
  const openReverse = async (r: HedgingRecord, v: CardView) => {
    const long = r.hedging.short, short = r.hedging.long;
    const existing = items.find((x) => sameLeg(x.hedging.long, long) && sameLeg(x.hedging.short, short));
    if (existing) { openDetail(existing.hedging.id); notice(t("反向卡片已存在，已为你打开"), "info"); return; }
    const pa = catalogPairForLeg(long), pb = catalogPairForLeg(short);
    if (!pa || !pb) throw new Error(t("无法识别两腿的交易所产品，不能创建反向卡片"));
    const [a, b] = await Promise.all([catalogEntryOf(pa).catch(() => null), catalogEntryOf(pb).catch(() => null)]);
    const first = a ?? pa, second = b ?? pb;
    const reversed = { ...r, hedging: { ...r.hedging, long, short } };
    let watchOf = opportunities.find((o) => coveredBy(o, [reversed]));
    if (!watchOf) watchOf = showProvisional((await createOpportunity({ first, second })).opportunity_id, first, second);
    openDetail(watchId(watchOf));
    openRule(first, second, v.ratio ? "ratio" : "spread", watchOf.id, watchView(watchOf), { long, short });
  };
  /** 从自选移除：有规则的删除策略，并一并删除同两腿的监控组合；只看行情的删除监控组合。 */
  const removeSpread = async (id: string) => {
    if (isWatchId(id)) { await deleteOpportunity(id.slice(2)); setPendingDel((cur) => new Set(cur).add(id.slice(2))); }
    else {
      const r = items.find((x) => x.hedging.id === id);
      await deleteHedging(id);
      if (r) for (const o of opportunities.filter((x) => coveredBy(x, [r]))) { await deleteOpportunity(o.id).catch(() => undefined); setPendingDel((cur) => new Set(cur).add(o.id)); }
    }
    setEditor(null); setSelectedId(null); notice(t("已从自选移除"), "ok"); await refresh();
  };

  /* 打开详情时锁定卡片宽度：左栏只减少列数，卡片不变大；默认优先保证详情至少 640px */
  useLayoutEffect(() => {
    const main = mainRef.current;
    if (!main || page !== "watch") return;
    const grid = main.querySelector<HTMLElement>(".wb-grid");
    if (!selectedId || !grid) { main.style.removeProperty("--cards-w"); grid?.style.removeProperty("--card-w"); return; }
    if (!grid.style.getPropertyValue("--card-w")) grid.style.setProperty("--card-w", "268px");
    const cw = parseFloat(grid.style.getPropertyValue("--card-w")) || 268, gap = 8, chrome = 34;
    const auto = Math.max(1, Math.min(3, Math.floor((main.clientWidth - SIDE_W - 4 - AUTO_DETAIL - chrome + gap) / (cw + gap))));
    const max = Math.max(1, Math.min(4, Math.floor((main.clientWidth - SIDE_W - 4 - 480 - chrome + gap) / (cw + gap))));
    const cols = Math.min(max, cardCols || auto);
    main.style.setProperty("--cards-w", `${cols * cw + (cols - 1) * gap + chrome}px`);
  }, [selectedId, page, cardCols]);

  /* 拖动卡片区与详情之间的分隔条：按整列卡片吸附，卡片大小不变；列数记在本浏览器 */
  const dragSplit = (e: ReactPointerEvent<HTMLDivElement>) => {
    const main = mainRef.current, grid = main?.querySelector<HTMLElement>(".wb-grid");
    if (!main || !grid) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    const cw = parseFloat(grid.style.getPropertyValue("--card-w")) || 268, left = main.getBoundingClientRect().left;
    const max = Math.max(1, Math.min(4, Math.floor((main.clientWidth - SIDE_W - 4 - 480 - 34 + 8) / (cw + 8))));
    const move = (ev: PointerEvent) => {
      const cols = Math.max(1, Math.min(max, Math.round((ev.clientX - left - 34 + 8) / (cw + 8))));
      setCardCols(cols);
    };
    const target = e.currentTarget;
    const up = () => { target.removeEventListener("pointermove", move); target.removeEventListener("pointerup", up); };
    target.addEventListener("pointermove", move);
    target.addEventListener("pointerup", up);
  };

  /* 键盘：⌘K 或 / 打开命令面板，N 添加价差，Esc 收起详情（光标在输入框里时先离开输入框） */
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") { e.preventDefault(); setPalette((v) => !v); return; }
      if (editor || adding || palette || menu || confirm) return;
      const typing = (e.target as HTMLElement)?.closest?.("input, textarea, select");
      if (e.key === "Escape") {
        if (typing) { (e.target as HTMLElement).blur(); return; }
        if (selectedId) { setSelectedId(null); setDraft(null); }
        return;
      }
      if (typing || e.metaKey || e.ctrlKey || e.altKey) return;
      if (e.key === "/") { e.preventDefault(); setPalette(true); }
      else if (e.key.toLowerCase() === "n") { e.preventDefault(); setAdding(true); }
      else if (page === "watch" && ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) {
        // 与原型一致：方向键按卡片墙当前顺序切换到相邻卡片
        const ids = [...document.querySelectorAll<HTMLElement>("[data-card]")].map((el) => el.dataset.card!).filter(Boolean);
        if (!ids.length) return;
        e.preventDefault();
        const at = selectedId ? ids.indexOf(selectedId) : -1, step = e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 1;
        const next = ids[Math.max(0, Math.min(ids.length - 1, at < 0 ? 0 : at + step))];
        if (next) { openDetail(next); setDraft(null); document.querySelector(`[data-card="${next}"]`)?.scrollIntoView({ block: "nearest" }); }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [selectedId, editor, adding, palette, page, menu, confirm]);

  const saveDraft = () => {
    if (!record || !draft) return;
    const params = [...record.hedging.params];
    params[1] = draft.entryBps; params[2] = draft.exitBps;
    void run(record.hedging.id, async () => { await updateHedging(record.hedging.id, hedgingUpdateRequest(record, { params })); setDraft(null); }, t("阈值已保存"));
  };
  const toggleTerm = (v: boolean) => { setTermMin(v); localStorage.setItem("arbitern.wb.term-min", v ? "1" : "0"); };
  const toggleTheme = () => { const t = theme === "dark" ? "light" : "dark"; setTheme(t); localStorage.setItem("arbitern.wb.theme", t); };
  const pageFull = page !== "watch";
  const closeAll = (r: HedgingRecord, name: string) => {
    const v = views.get(r.hedging.id);
    setConfirm({
      title: t("平掉全部仓位？"), ok: t("平掉全部仓位"), danger: true,
      body: t("{0}（{1}）两腿将按已确认的仓位分别只减仓。提交后等待账户确认，不代表已经成交。", [name, v ? `${v.legs[0].short} ⇄ ${v.legs[1].short}` : ""]),
      onOk: () => void run(r.hedging.id, async () => { await closeHedging(r.hedging.id); setClosing((c) => new Set(c).add(r.hedging.id)); }, t("平仓已提交，等待账户确认")),
    });
  };
  /** 从自选移除前确认：有规则时说明规则一起删除。 */
  const askRemove = (id: string) => {
    const r = isWatchId(id) ? null : items.find((x) => x.hedging.id === id) ?? null;
    const v = r ? views.get(id) : watchViews.find((x) => x.id === id);
    if (!v) return;
    setConfirm({
      title: t("从自选移除？"), ok: t("移除"), danger: true,
      body: t("{0}（{1} ⇄ {2}）会停止订阅行情{3}。历史回合与成交保留。", [v.name, v.legs[0].short, v.legs[1].short, r ? t("，规则一起删除") : ""])
        + (v.positionUnconfirmed ? t("账户同步异常，卡片上的持仓无法确认；若交易所仍有仓位，移除后需到交易所手动处理。") : ""),
      onOk: () => void run(id, () => removeSpread(id)),
    });
  };
  const menuItems = (id: string): CardMenuItem[] => {
    const r = isWatchId(id) ? null : items.find((x) => x.hedging.id === id) ?? null;
    const o = r ? null : opportunities.find((x) => watchId(x) === id) ?? null;
    const v = r ? views.get(id) : o ? watchView(o) : null;
    if (!v) return [];
    const missing = o ? missingWallets(o) : [];
    const on = r != null && r.hedging.status !== "disabled" && !isManualClose(r);
    return [
      r ? { label: t("编辑规则"), run: () => { openDetail(id); setEditor({ mode: "edit", id }); } }
        : { label: t("设置规则"), disabled: missing.length > 0, title: missing.length ? t("缺少钱包：{0}", [missing.join("、")]) : undefined, run: () => { openDetail(id); if (o) openRuleForWatch(o); } },
      ...(r ? [{ label: on ? t("暂停规则") : t("启用规则"), disabled: busy.has(id) || isManualClose(r), title: isManualClose(r) ? t("正在平掉全部仓位，完成后保持暂停") : undefined, run: () => actions.onToggle(r) }] : []),
      ...(r ? [{ label: t("创建反向卡片"), title: t("{0} 做多 ⇄ {1} 做空，参数在设置规则里调整", [v.legs[1].short, v.legs[0].short]), run: () => void run(id, () => openReverse(r, v)) }] : []),
      { label: t("复制品种代码"), run: () => copy(`${symbolOf(v.legs[0].market, v.legs[0].pair)} ⇄ ${symbolOf(v.legs[1].market, v.legs[1].pair)}`) },
      { label: t("平掉全部仓位"), danger: true, separatorBefore: true, disabled: !v.hasPosition, title: v.hasPosition ? t("两腿按已确认仓位分别只减仓") : t("没有已确认的持仓"), run: () => { if (r) closeAll(r, v.name); } },
      { label: t("从自选移除"), danger: true, disabled: !canRemove(v), title: removeHint(v), run: () => askRemove(id) },
    ];
  };

  const paletteItems: PaletteItem[] = [
    ...items.map((r) => { const v = views.get(r.hedging.id)!; return { group: t("价差"), label: v.name, sub: `${v.legs[0].short} ⇄ ${v.legs[1].short} · ${v.legs[0].pair} ⇄ ${v.legs[1].pair}`, run: () => { setPage("watch"); openDetail(r.hedging.id); } }; }),
    ...watchViews.map((v) => ({ group: t("价差"), label: v.name, sub: t("{0} ⇄ {1} · 只看行情", [v.legs[0].short, v.legs[1].short]), run: () => { setPage("watch"); openDetail(v.id); } })),
    { group: t("操作"), label: t("添加价差"), key: "N", run: () => setAdding(true) },
    { group: t("页面"), label: t("打开自选"), run: () => setPage("watch") },
    { group: t("页面"), label: t("打开机会"), run: () => setPage("opps") },
    { group: t("页面"), label: t("打开进阶机会"), run: () => setPage("monitor") },
    { group: t("页面"), label: t("打开利润"), run: () => setPage("profit") },
    { group: t("页面"), label: t("打开设置"), run: () => setPage("settings") },
    { group: t("操作"), label: t("切换深浅主题"), run: toggleTheme },
  ];

  /* 新建规则窗口跟随该组合的实时行情；行情到达前用打开时的视图 */
  const createWatch = editor?.mode === "create" ? opportunities.find((o) => o.id === editor.watch) ?? null : null;
  const createView = editor?.mode === "create" ? (createWatch ? { ...watchView(createWatch), name: editor.view.name } : editor.view) : null;
  const editRecord = editor?.mode === "edit" ? items.find((x) => x.hedging.id === editor.id) ?? null : null;

  return (
    <HistoryPluginEntry.Provider value={plugins.find(({ id }) => id === "history")?.entry}>
    <div className={`wb ${termMin ? "term-min" : ""} ${pageFull ? "page-full" : ""}`} data-theme={theme}>
      <TopBar theme={theme} page={page} plugins={plugins} counts={{ watch: items.length + watchViews.length, opps: oppFeed.feed ? oppFeed.count : null }}
        onPage={setPage} onPalette={() => setPalette(true)} onTheme={toggleTheme} onAdd={() => setAdding(true)} />

      {page === "watch" ? (
        <main ref={mainRef} className={`wb-main ${hasDetail ? "has-detail" : ""}`}>
          {loading && !items.length ? <div className="wb-empty">{t("正在读取策略…")}</div>
            : error && !items.length ? <div className="wb-empty"><b>{t("策略读取失败")}</b><span>{error}</span></div>
            : <CardWall records={items} views={views} watches={watchViews} selectedId={selectedId} busyIds={busy} actions={actions} onAdd={() => setAdding(true)} onNotice={notice} />}
          {record && view ? <>
            <div className="wb-split-v" aria-hidden="true" onPointerDown={dragSplit} />
            <DetailCenter record={record} view={view} draft={draft} period={period} onPeriod={setPeriod} range={range} onRange={setRange}
              walletOf={(id) => accounts.find((x) => x.exchange_account_id === id)?.alias ?? null}
              closing={closing.has(record.hedging.id)} onCopy={copy}
              onRebalance={(mode) => void run(record.hedging.id, () => rebalanceHedging(record.hedging.id, mode), mode === "fill" ? t("已请求补齐欠腿") : t("已请求减掉多出的仓位"))}
              onDrag={(field, percent) => setDraft((d) => {
                const base = d ?? { id: record.hedging.id, entryBps: view.entryBps ?? 0, exitBps: view.exitBps ?? 0 };
                return { ...base, [field === "entry" ? "entryBps" : "exitBps"]: Math.round(percent * 100 * 10) / 10 };
              })} />
            <DetailSide record={record} view={view} draft={draft} busy={busy.has(record.hedging.id)}
              onClose={() => { setSelectedId(null); setDraft(null); }}
              onEdit={() => setEditor({ mode: "edit", id: record.hedging.id })}
              onToggle={() => actions.onToggle(record)}
              onSaveDraft={saveDraft} onRevertDraft={() => setDraft(null)}
              onCloseAll={() => closeAll(record, view.name)}
              onRestore={() => void run(record.hedging.id, () => oneClickRestore(record), t("已恢复原来的设置"))}
              onRecordsTab={() => toggleTerm(false)} />
          </> : watch && watchSel ? <>
            <div className="wb-split-v" aria-hidden="true" onPointerDown={dragSplit} />
            <WatchCenter watch={watch} view={watchSel} period={period} onPeriod={setPeriod} range={range} onRange={setRange}
              missing={missingWallets(watch)} onCopy={copy} onWallets={() => setPage("settings")} />
            <WatchSide watch={watch} view={watchSel} missing={missingWallets(watch)} busy={busy.has(watchSel.id)}
              onClose={() => setSelectedId(null)}
              onSetRule={() => openRuleForWatch(watch)}
              onRemove={() => askRemove(watchSel.id)} />
          </> : null}
        </main>
      ) : page === "opps" ? (
        <OppsPage theme={theme} feed={oppFeed.feed} error={oppFeed.error} watches={opportunities} records={items} onCommitted={committed}
          onOpenExisting={openExisting} />
      ) : page === "profit" ? (
        <ProfitPage theme={theme} records={items} views={views} onOpen={(id) => { setPage("watch"); openDetail(id); }} />
      ) : page === "monitor" ? (
        <MonitorPage theme={theme} watches={opportunities} records={items} onCommitted={committed}
          onOpenExisting={openExisting} />
      ) : plugin ? (
        <PluginHost key={plugin.id} plugin={plugin} theme={theme} prepareWatch={preparePluginWatch}
          lookupWatch={pluginWatchLookup} openWatch={openExisting} />
      ) : (
        <SettingsPage theme={theme} snapshot={snapshot} latency={latency.snapshot} records={items} views={views} />
      )}

      <div className="wb-split-h" aria-hidden="true" />
      <Terminal theme={theme} records={items} views={views} selectedId={selectedId} min={termMin} onMin={toggleTerm}
        onSelect={(id) => { setPage("watch"); openDetail(id); }} />
      <StatusBar theme={theme} latency={latency.snapshot} records={items} views={views} accounts={accounts} />

      {editor?.mode === "edit" && editRecord ? (
        <StrategyWindow key={editRecord.hedging.id} theme={theme} record={editRecord} view={views.get(editRecord.hedging.id) ?? cardView(editRecord)} period={period} range={range} onPeriod={setPeriod} onRange={setRange}
          onClose={() => setEditor(null)}
          onSaved={async (text) => { notice(text, "ok"); await refresh(); }}
          cardBusy={busy.has(editRecord.hedging.id)}
          beginSave={() => beginMutation(editRecord.hedging.id)}
          onToggle={() => actions.onToggle(editRecord)}
          onCloseAll={() => closeAll(editRecord, editRecord.name)}
          onRemove={() => askRemove(editRecord.hedging.id)} />
      ) : editor?.mode === "create" ? (
        <StrategyWindow key={`new-${editor.watch}`} theme={theme} record={editor.record} isNew basis={editor.basis} history={editor.history} view={createView!} period={period} range={range} onPeriod={setPeriod} onRange={setRange}
          onClose={() => setEditor(null)}
          onSaved={async (text) => { notice(text, "ok"); await refresh(); }}
          onToggle={() => undefined}
          onCloseAll={() => undefined}
          onRemove={() => askRemove(`w:${editor.watch}`)} />
      ) : null}

      {adding ? <div className="wbp" data-theme={theme} style={{ display: "contents" }}>
        <AddSpread watches={opportunities} records={items} onClose={() => setAdding(false)} onCommitted={committed}
          onOpenExisting={(id) => { setAdding(false); setPage("watch"); openDetail(id); }} />
      </div> : null}
      {palette ? <Palette theme={theme} items={paletteItems} onClose={() => setPalette(false)} /> : null}

      {menu ? <CardMenu x={menu.x} y={menu.y} items={menuItems(menu.id)} onClose={() => setMenu(null)} /> : null}
      {confirm ? <ConfirmDialog theme={theme} request={confirm} onClose={() => setConfirm(null)} /> : null}

      <div className="wb-toasts" aria-live="polite">{toasts.map((t) => <div key={t.id} className={`wb-toast ${t.kind}`}>{t.text}</div>)}</div>
    </div>
    </HistoryPluginEntry.Provider>
  );
}
