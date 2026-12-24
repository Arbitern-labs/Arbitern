//! 新工作台（方案 I）的应用外壳。
//! 启动顺序：挂载即建立控制流（useControlPlane，含只看行情的监控组合）、策略轮询（useHedgingWall）与账户读取，再按页面渲染：
//!   自选（卡片墙：有规则的策略 + 只看行情的价差；选中后三栏：卡片 / 详情中栏 / 右栏摘要）、机会（现有监控列表）、利润（已结算回合的利润曲线与拆解）、设置（交易所设置页）。
//! 插件清单独立读取，选中已配置的插件后才挂载沙箱面板。面板卸载或重载时关闭消息通道。
//! 顶栏有命令面板（⌘K 或 /）与添加价差（N）；底部面板为持仓 / 订单 / 成交 / 资金费 / 回合 / 日志，可最小化；状态栏显示下单延迟、权益、今日净收益与最高风险。
//! 添加价差先加入自选（创建监控组合），设置规则与编辑策略都在策略窗口里进行；策略卡片可创建 A/B 两腿对调的反向卡片（同样经设置规则窗口）。卸载时各数据源各自取消请求。
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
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
import { WatchList, orderItems, type WatchItem } from "./WatchList";
import type { SettingsTarget } from "./BalanceMenu";
import { CardMenu, ConfirmDialog, Palette, StatusBar, TopBar, type CardMenuItem, type ConfirmRequest, type Page, type PaletteItem } from "./Chrome";
import { DetailCenter, DetailSide, WatchCenter, WatchSide, type Draft } from "./Detail";
import { DEFAULT_RANGE, type ChartRange } from "./SpreadChart";
import { ProfitPage } from "./ProfitPage";
import { monitorWatch } from "./monitorWatch";
import { PluginHost, PluginPageSkeleton, usePluginRegistry, type PreparePluginWatch } from "./PluginHost";
import { copyText } from "./clipboard";
import { useNewErrorNotice } from "./errorLog";
import { oneClickClose, oneClickOpen, oneClickRestore } from "./oneClick";
import { blankRecord, regressionFromMidBps, regressionFromRatio } from "./ruleDraft";
import { StrategyWindow } from "./StrategyWindow";
import { Terminal } from "./Terminal";
import { useHedgingWall } from "./useHedgingWall";
import { baseGuess, coveredBy, haltedKey, isWatchId, watchId, watchView as watchViewOf, type HaltedMarkets } from "./watchModel";
import "@fontsource-variable/geist";
import "./workbench.css";
import "./proto.css";
import "../ui/motion.css";
import { installExitAnimations } from "../ui/motion";
import { t } from "../i18n";
import { WorkbenchSkeleton } from "./WorkbenchSkeleton";
import { parseRoute, routePath } from "./route";
import { PageActive } from "../usePageVisible";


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
  // 首次打开按地址还原页面、选中的价差与设置分区（见 route.ts）。
  const initialRoute = useMemo(() => parseRoute(window.location.pathname), []);
  const [page, setPage] = useState<Page>(initialRoute.page);
  const [settingsPath, setSettingsPath] = useState<string | null>(initialRoute.settings);
  const [visited, setVisited] = useState<ReadonlySet<Page>>(() => new Set([initialRoute.page]));
  useEffect(() => { setVisited((cur) => (cur.has(page) ? cur : new Set(cur).add(page))); }, [page]);
  const keep = (key: Page, node: ReactNode) => (visited.has(key) || page === key ? (
    <PageActive.Provider key={key} value={page === key}>
      <div className="wb-keep" hidden={page !== key}>{node}</div>
    </PageActive.Provider>
  ) : null);
  const pluginRegistry = usePluginRegistry();
  const plugins = useMemo(() => pluginRegistry ?? [], [pluginRegistry]);
  const plugin = plugins.find(({ id }) => page === `plugin:${id}`);
  const [selectedId, setSelectedId] = useState<string | null>(initialRoute.selected);
  const [draft, setDraft] = useState<Draft | null>(null);
  /* 价差图默认看最近 1 天、5 分钟一根；回看范围与周期始终各有一个选中 */
  const [period, setPeriod] = useState<SpreadHistoryPeriod>(DEFAULT_RANGE[2]);
  const [range, setRange] = useState<ChartRange | null>(DEFAULT_RANGE[0]);
  const pending = useRef(new Set<string>());
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [toasts, setToasts] = useState<Array<{ id: number; text: string; kind: "ok" | "err" | "info" }>>([]);
  // 底部面板：用户手动收起 / 展开过就按记住的；没动过时屏幕不高（< 900px）默认收起，图表优先。
  const [termMin, setTermMin] = useState(() => { const v = localStorage.getItem("arbitern.wb.term-min"); return v == null ? window.innerHeight < 900 : v === "1"; });
  /** 窄屏（≤ 860px）一次只显示一块：自选列表、行情与规则、记录；底部导航切换。 */
  const [mview, setMview] = useState<"watch" | "chart" | "term">("watch");
  // 方案 A2 只做深色；各组件仍接收 theme，固定传 dark。
  const theme = "dark" as const;
  // 顶栏总余额点「管理 / 连接」时让设置页打开对应标签；n 递增保证同一目标再次点击也生效。
  const [settingsTarget, setSettingsTarget] = useState<{ target: SettingsTarget; n: number } | null>(null);
  const [editor, setEditor] = useState<Editor | null>(null);
  const [adding, setAdding] = useState(false);
  const [palette, setPalette] = useState(false);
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
  /* 左栏列表：有规则的价差与只看行情的价差同一顺序；工作台默认选中第一行，三栏常驻。 */
  const listItems = useMemo<WatchItem[]>(() => [
    ...items.flatMap((r) => { const v = views.get(r.hedging.id); return v ? [{ id: r.hedging.id, view: v, record: r }] : []; }),
    ...watchViews.map((v) => ({ id: v.id, view: v, record: null })),
  ], [items, views, watchViews]);
  const walletOf = (id: string) => accounts.find((x) => x.exchange_account_id === id)?.alias ?? null;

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

  const select = useCallback((id: string | null) => {
    setSelectedId(id);
    setDraft(null);
  }, []);
  const openDetail = (id: string) => setSelectedId(id);
  const actions = useMemo(() => ({
    onSelect: (id: string) => { select(id); if (window.matchMedia("(max-width: 860px)").matches) setMview("chart"); },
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

  /* 地址同步：换页面记一条历史（后退回到上一页）；同一页内换价差、换设置分区只替换当前地址。
     前进 / 后退时按地址恢复。插件页在注册表读到之前不改地址，避免把 /plugins/<id> 冲成首页。 */
  const route = routePath({ page, selected: page === "watch" ? selectedId : null, settings: page === "settings" ? settingsPath : null });
  useEffect(() => {
    if (route === window.location.pathname) return;
    const samePage = parseRoute(window.location.pathname).page === page;
    window.history[samePage ? "replaceState" : "pushState"](null, "", route + window.location.search);
  }, [route, page]);
  useEffect(() => {
    const onPop = () => {
      const next = parseRoute(window.location.pathname);
      setPage(next.page);
      if (next.page === "watch") { setSelectedId(next.selected); setDraft(null); }
      if (next.page === "settings") setSettingsPath(next.settings);
    };
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  /* 地址指向的插件不存在（已卸载）时回到工作台 */
  useEffect(() => {
    if (page.startsWith("plugin:") && pluginRegistry && !plugin) setPage("watch");
  }, [page, pluginRegistry, plugin]);

  useEffect(() => installExitAnimations(), []);

  /* 选中的价差不在列表里（刚删除、地址里的 id 不存在或首次打开）时，默认选中列表第一行。
     策略与监控组合分别到达：先等策略读到，地址指向监控组合时再等控制流首次连上（或失败），
     否则先到的那份列表会把地址里的价差冲掉。 */
  const strategiesPending = loading || (error != null && !items.length);
  useEffect(() => {
    if (page !== "watch" || !listItems.length || strategiesPending) return;
    if (isWatchId(selectedId) && connection === "connecting") return;
    if (selectedId && listItems.some((x) => x.id === selectedId)) return;
    if (selectedId && isWatchId(selectedId) && opportunities.some((o) => watchId(o) === selectedId)) return;
    setSelectedId(orderItems(listItems)[0].id);
    setDraft(null);
  }, [page, listItems, selectedId, opportunities, strategiesPending, connection]);

  /* 键盘：⌘K 或 / 打开命令面板，N 添加价差，↑ ↓ 切换自选，Esc 撤销图上拖动的草稿（光标在输入框里时先离开输入框） */
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") { e.preventDefault(); setPalette((v) => !v); return; }
      if (editor || adding || palette || menu || confirm) return;
      const typing = (e.target as HTMLElement)?.closest?.("input, textarea, select");
      if (e.key === "Escape") {
        if (typing) { (e.target as HTMLElement).blur(); return; }
        setDraft(null);
        return;
      }
      if (typing || e.metaKey || e.ctrlKey || e.altKey) return;
      if (e.key === "/") { e.preventDefault(); setPalette(true); }
      else if (e.key.toLowerCase() === "n") { e.preventDefault(); setAdding(true); }
      else if (page === "watch" && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
        // 方向键按自选列表当前顺序（含筛选）切换到相邻一行
        const ids = [...document.querySelectorAll<HTMLElement>("[data-card]")].map((el) => el.dataset.card!).filter(Boolean);
        if (!ids.length) return;
        e.preventDefault();
        const at = selectedId ? ids.indexOf(selectedId) : -1, step = e.key === "ArrowUp" ? -1 : 1;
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
    { group: t("页面"), label: t("打开套利工作台"), run: () => setPage("watch") },
    { group: t("页面"), label: t("打开利润"), run: () => setPage("profit") },
    { group: t("页面"), label: t("打开设置"), run: () => setPage("settings") },
    ...plugins.map(({ id, title }) => ({ group: t("页面"), label: title, run: () => setPage(`plugin:${id}`) })),
  ];

  /* 新建规则窗口跟随该组合的实时行情；行情到达前用打开时的视图 */
  const createWatch = editor?.mode === "create" ? opportunities.find((o) => o.id === editor.watch) ?? null : null;
  const createView = editor?.mode === "create" ? (createWatch ? { ...watchView(createWatch), name: editor.view.name } : editor.view) : null;
  const editRecord = editor?.mode === "edit" ? items.find((x) => x.hedging.id === editor.id) ?? null : null;

  return (
    <div className={`wb ${termMin ? "term-min" : ""} ${pageFull ? "page-full" : ""}`} data-theme={theme} data-mview={mview}>
      <TopBar theme={theme} page={page} plugins={plugins} counts={{ watch: items.length + watchViews.length }}
        accounts={accounts} onPage={setPage} onPalette={() => setPalette(true)} onAdd={() => setAdding(true)}
        onManage={(target) => { setPage("settings"); setSettingsTarget((cur) => ({ target, n: (cur?.n ?? 0) + 1 })); }} />

      {/* 访问过的页面切走后保留（隐藏、不卸载），切回时立刻显示上次的数据，并在后台刷新；
          隐藏期间 PageActive 为 false，页面里的轮询随之暂停。 */}
      {keep("watch", (
        <main className="wbp wb-main a2w" data-theme={theme}>
          {loading && !items.length ? <WorkbenchSkeleton />
            : error && !items.length ? <div className="wb-empty"><b>{t("策略读取失败")}</b><span>{error}</span></div>
            : <>
              <WatchList items={listItems} selectedId={selectedId} onSelect={actions.onSelect} onMenu={actions.onMenu} onAdd={() => setAdding(true)} />
              {record && view ? <>
                <DetailCenter record={record} view={view} draft={draft} period={period} onPeriod={setPeriod} range={range} onRange={setRange}
                  walletOf={walletOf} closing={closing.has(record.hedging.id)} onCopy={copy} onPalette={() => setPalette(true)}
                  onRebalance={(mode) => void run(record.hedging.id, () => rebalanceHedging(record.hedging.id, mode), mode === "fill" ? t("已请求补齐欠腿") : t("已请求减掉多出的仓位"))}
                  onDrag={(field, percent) => setDraft((d) => {
                    const base = d ?? { id: record.hedging.id, entryBps: view.entryBps ?? 0, exitBps: view.exitBps ?? 0 };
                    return { ...base, [field === "entry" ? "entryBps" : "exitBps"]: Math.round(percent * 100 * 10) / 10 };
                  })} />
                <DetailSide record={record} view={view} draft={draft} busy={busy.has(record.hedging.id)} walletOf={walletOf}
                  onEdit={() => setEditor({ mode: "edit", id: record.hedging.id })}
                  onToggle={() => actions.onToggle(record)}
                  onSaveDraft={saveDraft} onRevertDraft={() => setDraft(null)}
                  onCloseAll={() => closeAll(record, view.name)}
                  onOneClickOpen={() => actions.onOneClick(record, "open")}
                  onRestore={() => void run(record.hedging.id, () => oneClickRestore(record), t("已恢复原来的设置"))} />
              </> : watch && watchSel ? <>
                <WatchCenter watch={watch} view={watchSel} period={period} onPeriod={setPeriod} range={range} onRange={setRange}
                  missing={missingWallets(watch)} onCopy={copy} onWallets={() => setPage("settings")} onPalette={() => setPalette(true)} />
                <WatchSide view={watchSel} missing={missingWallets(watch)} busy={busy.has(watchSel.id)}
                  onSetRule={() => openRuleForWatch(watch)}
                  onRemove={() => askRemove(watchSel.id)} onWallets={() => setPage("settings")} />
              </> : <div className="a2c a2-none"><div className="cempty"><div className="big">{listItems.length ? t("选择一个价差") : t("还没有价差")}</div>
                {listItems.length ? null : <button type="button" className="btn primary" onClick={() => setAdding(true)}>{t("+ 添加价差")}</button>}</div></div>}
            </>}
        </main>
      ))}
      {keep("profit", <ProfitPage theme={theme} records={items} views={views} onOpen={(id) => { setPage("watch"); openDetail(id); }} />)}
      {keep("settings", <SettingsPage theme={theme} snapshot={snapshot} latency={latency.snapshot} records={items} views={views} target={settingsTarget}
          path={settingsPath} onPath={setSettingsPath} />)}
      {plugins.map((p) => keep(`plugin:${p.id}`, <PluginHost plugin={p} theme={theme} prepareWatch={preparePluginWatch}
          lookupWatch={pluginWatchLookup} openWatch={openExisting} />))}
      {page.startsWith("plugin:") && !plugin ? <PluginPageSkeleton /> : null}

      <div className="wb-split-h" aria-hidden="true" />
      <Terminal theme={theme} records={items} views={views} selectedId={selectedId} min={termMin} onMin={toggleTerm} loading={loading && !items.length}
        onSelect={(id) => { setPage("watch"); openDetail(id); }} />
      <StatusBar theme={theme} latency={latency.snapshot} records={items} views={views} accounts={accounts} />
      {page === "watch" ? <div className="wbp" data-theme={theme} style={{ display: "contents" }}>
        <nav className="mnav" aria-label={t("视图切换")}>
          {([["watch", t("自选")], ["chart", t("行情")], ["term", t("记录")]] as const).map(([k, l]) => (
            <button key={k} type="button" className={mview === k ? "on" : ""} aria-pressed={mview === k} onClick={() => setMview(k)}><i />{l}</button>))}
        </nav>
      </div> : null}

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
  );
}
