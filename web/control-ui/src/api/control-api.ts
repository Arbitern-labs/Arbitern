import { clearHistoryCache } from "../spreadHistoryCache";
import type {
  AccountView,
  CoinNameMapping,
  AccountRouteView,
  AccountStateView,
  AccountEquityView,
  HedgingLeg,
  ControlBootstrap,
  ControlEvent,
  CreateAccountRequest,
  UpdateAccountRequest,
  CreateOpportunityRequest,
  CreateHedgingRequest,
  HedgingCursor,
  HedgingPage,
  HedgingRecord,
  HedgingProfitRecord,
  HedgingProfitSummary,
  HedgingStatus,
  LeverageLimits,
  DecimalString,
  UpdateHedgingRequest,
  MetricDefinition,
  MarketRouteView,
  OpportunityQueryResponse,
  OpportunityDefinitionView,
  PairCatalogPage,
  RecordView,
  MarketStats,
  RegisteredMarketView,
  StrategyDefinition,
  StrategyPage,
  StrategySource,
  ThresholdDefinition,
  AdjustmentCursor,
  AdjustmentPage,
  EpisodeCursor,
  EpisodeEventCursor,
  EpisodeFillPage,
  EpisodeFundingPage,
  HedgingOrderPage,
  EpisodePage,
  EpisodeStatus,
  EpisodeView,
  ExecutionApiLatencyResponse,
  AccessTokenView,
  AccessTokenScope,
  AccessTokenGrant,
  IssuedAccessTokenView,
  OperatorLogCursor,
  OperatorLogLevel,
  OperatorLogPage,
  StoreDebugSnapshot,
  SpreadHistoryPeriod,
  SpreadHistoryResponse,
  SpreadHistorySource,
  CardGlobalRiskResponse,
  CardGlobalRiskSettings,
  UpdateStatus,
  PluginPackageUpdateRequest,
  PluginPackageView,
  PluginRegistryEntry,
  SelfCheckResponse,
  SelfCheckSettings,
  McpSettings,
} from "./contracts";
import { t, type Language } from "../i18n";

const API_BASE = "/api/v1";

export async function getMinimumOrderAmount(market: string, pair: string, signal?: AbortSignal): Promise<DecimalString> {
  const url = new URL(`${API_BASE}/markets/minimum-order-amount`, window.location.origin);
  url.searchParams.set("market", market);
  url.searchParams.set("pair", pair);
  return readMinimumOrderAmount(url, signal);
}

export async function getMinimumPairOrderAmount(
  long: Pick<HedgingLeg, "market" | "pair">,
  short: Pick<HedgingLeg, "market" | "pair">,
  signal?: AbortSignal,
  valueRatio?: number | DecimalString,
): Promise<DecimalString> {
  const url = new URL(`${API_BASE}/markets/minimum-pair-order-amount`, window.location.origin);
  url.searchParams.set("long_market", long.market);
  url.searchParams.set("long_pair", long.pair);
  url.searchParams.set("short_market", short.market);
  url.searchParams.set("short_pair", short.pair);
  if (valueRatio != null) url.searchParams.set("futures_ratio", String(valueRatio));
  return readMinimumOrderAmount(url, signal);
}

export async function getLeverageLimits(
  leg: HedgingLeg,
  signal?: AbortSignal,
): Promise<LeverageLimits> {
  const url = new URL(`${API_BASE}/markets/leverage-limits`, window.location.origin);
  url.searchParams.set("market", leg.market);
  url.searchParams.set("pair", leg.pair);
  url.searchParams.set("account", leg.account);
  const limits = await getJson<LeverageLimits>(`${url.pathname}${url.search}`, signal);
  const values = [limits.min, limits.max, limits.step];
  if (!values.every((value) => typeof value === "string" && /^\d+(?:\.\d+)?$/.test(value))) {
    throw new Error(t("交易所返回的杠杆范围无效。"));
  }
  const min = Number(limits.min);
  const max = Number(limits.max);
  const step = Number(limits.step);
  if (![min, max, step].every(Number.isFinite) || min <= 0 || max < min || step <= 0) {
    throw new Error(t("交易所返回的杠杆范围无效。"));
  }
  return limits;
}

async function readMinimumOrderAmount(url: URL, signal?: AbortSignal): Promise<DecimalString> {
  const response = await apiFetch(url, { signal, cache: "no-store", headers: { Accept: "application/json" } });
  if (!response.ok) throw await responseError(response);
  const amount: unknown = await response.json();
  if (typeof amount !== "string" || !/^\d+(?:\.\d+)?$/.test(amount) || /^0(?:\.0+)?$/.test(amount)) {
    throw new Error(t("最小金额无效"));
  }
  return amount;
}

function csrfToken(): string | undefined {
  const item = document.cookie
    .split(";")
    .map((part) => part.trim())
    .find((part) => part.startsWith("arbitern_csrf="));
  return item ? decodeURIComponent(item.slice("arbitern_csrf=".length)) : undefined;
}

async function apiFetch(input: RequestInfo | URL, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers);
  headers.set("Accept", headers.get("Accept") ?? "application/json");
  if (init.body && !headers.has("Content-Type")) headers.set("Content-Type", "application/json");
  if (init.method && ["POST", "PUT", "PATCH", "DELETE"].includes(init.method.toUpperCase())) {
    const token = csrfToken();
    if (token) headers.set("X-CSRF-Token", token);
  }
  return fetch(input, { ...init, credentials: "same-origin", headers });
}

export class ControlApiError extends Error {
  constructor(
    message: string,
    readonly status?: number,
    readonly code?: string,
  ) {
    super(message);
    this.name = "ControlApiError";
  }
}

export interface AuthSession {
  totp_enabled: boolean;
}

export interface SetupStatus {
  totp_enabled: boolean;
  auth_required: boolean;
  standalone: boolean;
}

export interface TotpEnrollment {
  secret: string;
  otpauth_uri: string;
}

export interface UiPreferences {
  /** `null` 表示全新部署尚未选择语言。 */
  language: Language | null;
}

export async function loadUiPreferences(): Promise<UiPreferences> {
  return getJson(`${API_BASE}/ui-preferences`);
}

export async function saveUiLanguage(language: Language): Promise<UiPreferences> {
  return writeJson(`${API_BASE}/ui-preferences`, "PUT", { language });
}

export async function loadSetupStatus(): Promise<SetupStatus> {
  return getJson(`${API_BASE}/setup/status`);
}

export async function loadAuthSession(): Promise<AuthSession> {
  return getJson(`${API_BASE}/auth/session`);
}

export async function setupConsole(setup_code?: string): Promise<TotpEnrollment> {
  return writeJson(`${API_BASE}/setup`, "POST", { setup_code });
}

export async function confirmSetup(code: string, setup_code?: string): Promise<AuthSession> {
  return writeJson(`${API_BASE}/setup/confirm`, "POST", { code, setup_code });
}

export async function loginConsole(totp_code: string): Promise<AuthSession> {
  return writeJson(`${API_BASE}/auth/login`, "POST", { totp_code });
}

export async function logoutConsole(): Promise<void> {
  return writeVoid(`${API_BASE}/auth/logout`, "POST", {});
}

export async function disableTotp(): Promise<void> {
  return deleteResource(`${API_BASE}/auth/totp`);
}

export async function loadBootstrap(signal?: AbortSignal): Promise<ControlBootstrap> {
  const response = await apiFetch(`${API_BASE}/bootstrap`, {
    headers: { Accept: "application/json" },
    signal,
  });

  if (!response.ok) {
    throw new ControlApiError(t("控制 API 返回 {0}", [response.status]), response.status);
  }

  return (await response.json()) as ControlBootstrap;
}

export async function loadExecutionApiLatency(signal?: AbortSignal): Promise<ExecutionApiLatencyResponse> {
  return getJson(`${API_BASE}/execution-api-latency`, signal);
}

export async function getCardGlobalSettings(signal?: AbortSignal): Promise<CardGlobalRiskResponse> {
  return getJson(`${API_BASE}/card/settings`, signal);
}

export async function updateCardGlobalSettings(
  settings: CardGlobalRiskSettings,
): Promise<CardGlobalRiskResponse> {
  return writeJson(`${API_BASE}/card/settings`, "PUT", settings);
}

export async function loadStoreDebugSnapshot(signal?: AbortSignal): Promise<StoreDebugSnapshot> {
  return getJson(`${API_BASE}/debug/stores`, signal);
}

export async function listAccounts(signal?: AbortSignal): Promise<AccountView[]> {
  const response = await apiFetch(`${API_BASE}/account-diagnostics`, {
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as AccountView[];
}

export async function getAccountState(id: string, signal?: AbortSignal): Promise<AccountStateView> {
  return getJson(`${API_BASE}/account-diagnostics/${encodeURIComponent(id)}/state`, signal);
}

function accountResourceId(account: AccountView): string {
  return account.exchange_account_id || account.id;
}

export async function getAccountEquity(account: AccountView, signal?: AbortSignal): Promise<AccountEquityView> {
  const response = await apiFetch(`${API_BASE}/accounts/equity`, {
    method: "POST",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ id: accountResourceId(account), venue: account.venue }),
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as AccountEquityView;
}

/** 出口 IP 由后端在部署启动时探测一次；页面取到后在本标签页内缓存，之后打开添加交易所页不再请求。 */
let egressIpCache: string | null = null;
export const cachedEgressIp = () => egressIpCache;

export async function getEgressIp(signal?: AbortSignal): Promise<string | null> {
  if (egressIpCache) return egressIpCache;
  const response = await apiFetch(`${API_BASE}/egress-ip`, {
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) throw await responseError(response);
  egressIpCache = ((await response.json()) as { ip: string | null }).ip;
  return egressIpCache;
}

/** 部署机器的资源占用：CPU 0–100、内存与数据目录磁盘的已用 / 总字节；读不到的项为 null。 */
export interface HostMetrics {
  cpu_percent: number | null;
  memory: { used_bytes: number; total_bytes: number } | null;
  disk: { used_bytes: number; total_bytes: number } | null;
}

export async function getHostMetrics(signal?: AbortSignal): Promise<HostMetrics> {
  const response = await apiFetch(`${API_BASE}/host-metrics`, {
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as HostMetrics;
}

export type HostHistoryRange = "1h" | "24h" | "7d";

/** 部署机器资源的一个历史采样点（后端每分钟一条、保留 7 天；7 天范围按 10 分钟降采样）。 */
export interface HostSample extends HostMetrics {
  at_ms: number;
}

export interface HostHistory {
  range: HostHistoryRange;
  step_ms: number;
  points: HostSample[];
}

export async function getHostMetricsHistory(range: HostHistoryRange, signal?: AbortSignal): Promise<HostHistory> {
  const response = await apiFetch(`${API_BASE}/host-metrics/history?range=${range}`, {
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as HostHistory;
}

export async function listAccountRoutes(signal?: AbortSignal): Promise<AccountRouteView[]> {
  const response = await apiFetch(`${API_BASE}/account-routes`, {
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as AccountRouteView[];
}

export async function createAccount(request: CreateAccountRequest): Promise<AccountView> {
  const credential = arbiternCredential(request);
  const response = await apiFetch(`${API_BASE}/accounts`, {
    method: "POST",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ alias: request.alias, credential }),
  });
  if (!response.ok) throw await responseError(response);
  const created = (await response.json()) as { id: string; created: boolean };
  const accounts = await listAccounts();
  const account = accounts.find(
    (item) => item.venue === request.venue && accountResourceId(item) === created.id,
  );
  if (!account) throw new ControlApiError(t("账户已保存，但诊断视图尚未就绪，请刷新重试。"));
  return account;
}

export async function updateAccount(
  account: AccountView,
  request: UpdateAccountRequest,
): Promise<AccountView> {
  await writeVoid(
    `${API_BASE}/accounts/${encodeURIComponent(accountResourceId(account))}`,
    "PUT",
    {
      venue: account.venue,
      alias: request.alias,
      disabled: request.disabled,
      enabledMarkets: request.enabled_markets.map((market) => arbiternMarketId(account.venue, market)),
    },
  );
  const accounts = await listAccounts();
  const changed = accounts.find((item) => item.id === account.id);
  if (!changed) throw new ControlApiError(t("账户已更新，但诊断视图尚未就绪，请刷新重试。"));
  return changed;
}

export async function refreshAccount(account: AccountView): Promise<AccountView> {
  const url = new URL(
    `${API_BASE}/accounts/${encodeURIComponent(accountResourceId(account))}/refresh`,
    window.location.origin,
  );
  url.searchParams.set("venue", account.venue);
  const response = await apiFetch(url, {
    method: "POST",
    headers: { Accept: "application/json" },
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as AccountView;
}

/** 更换 API 密钥：服务端先用新凭据验证仍是同一个交易所账户，再替换密文并重建运行时。 */
export async function replaceAccountCredential(account: AccountView, request: Omit<CreateAccountRequest, "alias" | "enabled_markets" | "disabled">): Promise<AccountView> {
  const url = new URL(`${API_BASE}/accounts/${encodeURIComponent(accountResourceId(account))}/credential`, window.location.origin);
  url.searchParams.set("venue", account.venue);
  const response = await apiFetch(url, {
    method: "POST",
    headers: { Accept: "application/json", "Content-Type": "application/json" },
    body: JSON.stringify({ credential: arbiternCredential({ ...request, alias: account.alias, enabled_markets: [], disabled: false }) }),
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as AccountView;
}

export async function deleteAccount(account: AccountView): Promise<void> {
  const url = new URL(`${API_BASE}/accounts/${encodeURIComponent(accountResourceId(account))}`, window.location.origin);
  url.searchParams.set("venue", account.venue);
  return deleteResource(url.toString());
}

function arbiternCredential(request: CreateAccountRequest): Record<string, string> {
  switch (request.venue) {
    case "okx":
    case "bitget":
      return {
        venue: request.venue,
        apiKey: request.api_key,
        apiSecret: request.api_secret,
        passphrase: request.passphrase ?? "",
      };
    case "hyperliquid":
      return {
        venue: request.venue,
        apiPrivateKey: request.api_secret,
        ...(request.api_key ? { subAccount: request.api_key } : {}),
      };
    case "aster":
      return { venue: request.venue, apiPrivateKey: request.api_secret };
    case "kraken":
      return {
        venue: request.venue,
        spotApiKey: request.api_key,
        spotApiSecret: request.api_secret,
        futuresApiKey: request.futures_api_key ?? "",
        futuresApiSecret: request.futures_api_secret ?? "",
      };
    default:
      return { venue: request.venue, apiKey: request.api_key, apiSecret: request.api_secret };
  }
}

/** 账户市场 → arbitern 市场 id（如 binance-spot）；钱包权益的 markets 也用这套 id。 */
export function arbiternMarketId(venue: AccountView["venue"], market: AccountView["enabled_markets"][number]): string {
  const ids: Partial<Record<AccountView["venue"], Partial<Record<AccountView["enabled_markets"][number], string>>>> = {
    binance: { usdm_futures: "binance-futures", spot: "binance-spot", stock: "binance-stock" },
    okx: { swap: "okx-futures", spot: "okx-spot" },
    bybit: { futures: "bybit-futures", spot: "bybit-spot" },
    bitget: { futures: "bitget-futures", spot: "bitget-spot" },
    gate: {
      futures: "gate-futures",
      spot: "gate-spot",
      stock: "gate-stock",
      cross_ex_futures: "gate-crossex-futures",
      cross_ex_spot: "gate-crossex-spot",
    },
    gate_cross_ex: {
      futures: "gate-crossex-futures",
      spot: "gate-crossex-spot",
      cross_ex_futures: "gate-crossex-futures",
      cross_ex_spot: "gate-crossex-spot",
    },
    hyperliquid: { futures: "hyperliquid-futures", spot: "hyperliquid-spot" },
    aster: { futures: "aster-futures", spot: "aster-spot" },
    kraken: { futures: "kraken-futures", spot: "kraken-spot" },
  };
  const id = ids[venue]?.[market];
  if (!id) throw new ControlApiError(t("账户市场不属于系统支持的产品矩阵：{0}/{1}", [venue, market]));
  return id;
}

export async function listRegisteredMarkets(signal?: AbortSignal): Promise<RegisteredMarketView[]> {
  const response = await apiFetch(`${API_BASE}/opportunities`, {
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as RegisteredMarketView[];
}

export async function listMarketRoutes(signal?: AbortSignal): Promise<MarketRouteView[]> {
  return getJson(`${API_BASE}/market-routes`, signal);
}

export async function listCoinNameMappings(signal?: AbortSignal): Promise<CoinNameMapping[]> {
  return getJson(`${API_BASE}/coin-name-mappings`, signal);
}

export async function createCoinNameMapping(request: Omit<CoinNameMapping, "id">): Promise<CoinNameMapping> {
  return writeJson(`${API_BASE}/coin-name-mappings`, "POST", request);
}

export async function deleteCoinNameMapping(id: string): Promise<void> {
  return deleteResource(`${API_BASE}/coin-name-mappings/${encodeURIComponent(id)}`);
}

export async function searchMarkets(
  search: string,
  signal?: AbortSignal,
  route?: { venue?: RegisteredMarketView["venue"]; market_type?: RegisteredMarketView["market_type"]; kind?: "spot" | "contract" },
  cursor?: string,
): Promise<PairCatalogPage> {
  const url = new URL(`${API_BASE}/catalog`, window.location.origin);
  url.searchParams.set("search", search);
  url.searchParams.set("limit", "80");
  if (cursor) url.searchParams.set("cursor", cursor);
  if (route) {
    if (route.venue) url.searchParams.set("venue", route.venue);
    if (route.market_type) url.searchParams.set("market_type", route.market_type);
    if (route.kind) url.searchParams.set("kind", route.kind);
  }
  const response = await apiFetch(url, {
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as PairCatalogPage;
}

/** 一批同“交易所 + 市场类型”品种的 24h 成交与持仓；后端缓存 60 秒，不支持的品种不返回。 */
export async function getCatalogStats(
  venue: RegisteredMarketView["venue"],
  marketType: RegisteredMarketView["market_type"],
  instruments: string[],
  signal?: AbortSignal,
): Promise<MarketStats[]> {
  const url = new URL(`${API_BASE}/catalog/stats`, window.location.origin);
  url.searchParams.set("venue", venue);
  url.searchParams.set("market_type", marketType);
  url.searchParams.set("instruments", instruments.join(","));
  const response = await apiFetch(url, { headers: { Accept: "application/json" }, signal });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as MarketStats[];
}

export async function listRecords(signal?: AbortSignal): Promise<RecordView[]> {
  const response = await apiFetch(`${API_BASE}/records`, {
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as RecordView[];
}

export async function listLogLevels(signal?: AbortSignal): Promise<OperatorLogLevel[]> {
  const response = await getJson<{ items: OperatorLogLevel[] }>(`${API_BASE}/log-levels`, signal);
  return response.items;
}

export async function listLogs(
  query: {
    levels: OperatorLogLevel[];
    event?: string;
    trace?: string;
    cursor?: OperatorLogCursor;
    limit?: number;
  },
  signal?: AbortSignal,
): Promise<OperatorLogPage> {
  const url = new URL(`${API_BASE}/logs`, window.location.origin);
  query.levels.forEach((level) => url.searchParams.append("levels", level));
  url.searchParams.set("limit", String(query.limit ?? 20));
  if (query.event) url.searchParams.set("event", query.event);
  if (query.trace) url.searchParams.set("trace", query.trace);
  if (query.cursor) url.searchParams.set("cursor", query.cursor);
  return getJson(url.toString(), signal);
}

export async function listEpisodes(
  query: {
    search?: string;
    statuses?: EpisodeStatus[];
    hedging?: string;
    cursor?: EpisodeCursor;
    limit?: number;
  },
  signal?: AbortSignal,
): Promise<EpisodePage> {
  const url = new URL(`${API_BASE}/episodes`, window.location.origin);
  url.searchParams.set("limit", String(query.limit ?? 20));
  if (query.search) url.searchParams.set("search", query.search);
  query.statuses?.forEach((status) => url.searchParams.append("statuses", status));
  if (query.hedging) url.searchParams.set("hedging", query.hedging);
  if (query.cursor) url.searchParams.set("cursor", query.cursor);
  return getJson(url.toString(), signal);
}

export async function getEpisode(id: string, signal?: AbortSignal): Promise<import("./contracts").EpisodeReadView> {
  const response = await getJson<{ item: import("./contracts").EpisodeReadView | null }>(
    `${API_BASE}/episodes/${encodeURIComponent(id)}`,
    signal,
  );
  if (!response.item) throw new Error(t("Episode 不存在。"));
  return response.item;
}

export async function listEpisodeFills(
  id: string,
  cursor?: EpisodeEventCursor,
  signal?: AbortSignal,
): Promise<EpisodeFillPage> {
  const url = episodeEventUrl(id, "fills", cursor);
  return getJson(url.toString(), signal);
}

/** 一条策略全部回合的成交 / 资金费（新的在前）；底部面板按策略汇总时使用。 */
export async function listHedgingFills(id: string, signal?: AbortSignal): Promise<EpisodeFillPage> {
  return getJson(`${API_BASE}/hedgings/${encodeURIComponent(id)}/fills?limit=100`, signal);
}

export async function listHedgingOrders(id: string, signal?: AbortSignal): Promise<HedgingOrderPage> {
  return getJson(`${API_BASE}/hedgings/${encodeURIComponent(id)}/orders?limit=100`, signal);
}

export async function listHedgingFundings(id: string, signal?: AbortSignal): Promise<EpisodeFundingPage> {
  return getJson(`${API_BASE}/hedgings/${encodeURIComponent(id)}/fundings?limit=100`, signal);
}

export async function listEpisodeFundings(
  id: string,
  cursor?: EpisodeEventCursor,
  signal?: AbortSignal,
): Promise<EpisodeFundingPage> {
  const url = episodeEventUrl(id, "fundings", cursor);
  return getJson(url.toString(), signal);
}

function episodeEventUrl(
  id: string,
  kind: "fills" | "fundings",
  cursor?: EpisodeEventCursor,
): URL {
  const url = new URL(`${API_BASE}/episodes/${encodeURIComponent(id)}/${kind}`, window.location.origin);
  url.searchParams.set("limit", "100");
  if (cursor) url.searchParams.set("cursor", cursor);
  return url;
}

/** 后端只接受两腿的 venue / market_type / instrument（其余字段会被整体拒绝），
 *  搜索结果和机会推送里的显示字段在这里去掉。 */
const opportunityLeg = ({ venue, market_type, instrument }: RegisteredMarketView) => ({ venue, market_type, instrument });

export async function createOpportunity(
  request: CreateOpportunityRequest,
): Promise<OpportunityDefinitionView> {
  const response = await apiFetch(`${API_BASE}/opportunities`, {
    method: "POST",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ ...request, first: opportunityLeg(request.first), second: opportunityLeg(request.second) }),
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as OpportunityDefinitionView;
}

export async function updateOpportunity(
  id: string,
  request: CreateOpportunityRequest,
): Promise<OpportunityDefinitionView> {
  return writeJson(
    `${API_BASE}/opportunities/${encodeURIComponent(id)}`,
    "PUT",
    request,
  );
}

export async function deleteOpportunity(id: string): Promise<void> {
  return deleteResource(`${API_BASE}/opportunities/${encodeURIComponent(id)}`);
}

/** 自选组合按 A=long、B=short 求出的公式指标，顺序与 metrics 相同。 */
export async function listOpportunityMetrics(metrics: string[], signal?: AbortSignal): Promise<Array<{ id: string; metrics: import("./contracts").HedgingRecord["metrics"] }>> {
  const url = new URL(`${API_BASE}/opportunity-metrics`, window.location.origin);
  metrics.forEach((metric) => url.searchParams.append("metrics", metric));
  return getJson(`${url.pathname}${url.search}`, signal);
}

export async function listHaltedMarkets(signal?: AbortSignal): Promise<import("./contracts").HaltedMarketView[]> {
  return getJson(`${API_BASE}/markets/halted`, signal);
}

export async function getMinuteCandles(
  market: string, pair: string, from: number, to: number, signal?: AbortSignal, interval?: "1m" | "5m",
): Promise<import("./contracts").MinuteCandlesResponse> {
  const query = new URLSearchParams({ market, pair, from: String(from), to: String(to) });
  if (interval) query.set("interval", interval);
  return getJson(`${API_BASE}/markets/minute-candles?${query}`, signal);
}

/** 一条腿的溢价指数或已结算资金费率历史，单次最多 24 小时；交易所没有公开接口时返回 501。 */
export async function getRateHistory(
  market: string, pair: string, kind: import("./contracts").RateHistoryKind, from: number, to: number, signal?: AbortSignal,
): Promise<import("./contracts").RateHistoryResponse> {
  const query = new URLSearchParams({ market, pair, kind, from: String(from), to: String(to) });
  return getJson(`${API_BASE}/markets/rate-history?${query}`, signal);
}

export async function getSpreadHistory(
  source: SpreadHistorySource,
  id: string,
  period: SpreadHistoryPeriod,
  signal?: AbortSignal,
  timeWindow?: { from: number; to: number },
  /** line：只取画线用的 OHLC 桶（不带两腿代表价与关键点），长周期由服务端小时汇总回答。 */
  view?: "line",
): Promise<SpreadHistoryResponse> {
  const url = new URL(`${API_BASE}/spread-history`, window.location.origin);
  url.searchParams.set("source", source);
  url.searchParams.set("id", id);
  url.searchParams.set("period", period);
  if (timeWindow) {
    url.searchParams.set("from", String(timeWindow.from));
    url.searchParams.set("to", String(timeWindow.to));
  }
  if (view) url.searchParams.set("view", view);
  return getJson(`${url.pathname}${url.search}`, signal);
}

export async function clearSpreadHistory(): Promise<number> {
  const response = await apiFetch(`${API_BASE}/spread-history`, {
    method: "DELETE",
    headers: { Accept: "application/json" },
  });
  if (!response.ok) throw await responseError(response);
  clearHistoryCache();
  return ((await response.json()) as { removed: number }).removed;
}

export async function queryOpportunities(
  request: {
    search?: string;
    metrics: string[];
    sort: string;
    direction?: "ascending" | "descending";
    filter?: string;
    underlyings?: string[];
    quotes?: string[];
    limit?: number;
    group_limit?: number;
  },
  signal?: AbortSignal,
): Promise<OpportunityQueryResponse> {
  const response = await apiFetch(`${API_BASE}/opportunity-query`, {
    method: "POST",
    headers: { Accept: "application/json", "Content-Type": "application/json" },
    body: JSON.stringify(request),
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as OpportunityQueryResponse;
}

export async function queryStrategies(
  query: { source?: StrategySource; cursor?: string; limit?: number } = {},
  signal?: AbortSignal,
): Promise<StrategyPage> {
  const url = new URL(`${API_BASE}/strategies`, window.location.origin);
  url.searchParams.set("source", query.source ?? "any");
  if (query.cursor) url.searchParams.set("cursor", query.cursor);
  url.searchParams.set("limit", String(query.limit ?? 20));
  return getJson(`${url.pathname}${url.search}`, signal);
}

export async function listStrategies(signal?: AbortSignal): Promise<StrategyDefinition[]> {
  const strategies: StrategyDefinition[] = [];
  let cursor: string | undefined;
  do {
    const page = await queryStrategies({ source: "any", cursor, limit: 100 }, signal);
    strategies.push(...page.items.map((item) => item.strategy));
    cursor = page.cursor ?? undefined;
  } while (cursor);
  return strategies;
}

export async function listMetrics(signal?: AbortSignal): Promise<MetricDefinition[]> {
  const response = await getJson<{ items: MetricDefinition[] }>(`${API_BASE}/metrics`, signal);
  return response.items;
}

export async function listThresholds(signal?: AbortSignal): Promise<ThresholdDefinition[]> {
  const response = await getJson<{ items: ThresholdDefinition[] }>(`${API_BASE}/thresholds`, signal);
  return response.items;
}

export async function listHedgings(
  query: {
    search?: string;
    strategy?: string;
    statuses?: HedgingStatus[];
    metrics?: string[];
    cursor?: HedgingCursor;
    limit?: number;
  } = {},
  signal?: AbortSignal,
): Promise<HedgingPage> {
  const url = new URL(`${API_BASE}/hedgings`, window.location.origin);
  if (query.search) url.searchParams.set("search", query.search);
  if (query.strategy) url.searchParams.set("strategy", query.strategy);
  query.statuses?.forEach((status) => url.searchParams.append("statuses", status));
  query.metrics?.forEach((metric) => url.searchParams.append("metrics", metric));
  if (query.cursor) url.searchParams.set("cursor", query.cursor);
  url.searchParams.set("limit", String(query.limit ?? 20));
  return getJson(`${url.pathname}${url.search}`, signal);
}

export async function createHedging(request: CreateHedgingRequest): Promise<void> {
  return writeVoid(`${API_BASE}/hedgings`, "POST", request);
}

export async function updateHedging(
  id: string,
  request: UpdateHedgingRequest,
): Promise<void> {
  return writeVoid(`${API_BASE}/hedgings/${encodeURIComponent(id)}`, "PUT", request);
}

export async function openHedging(id: string): Promise<void> {
  return writeVoid(`${API_BASE}/hedgings/${encodeURIComponent(id)}/open`, "POST");
}

export async function closeHedging(id: string): Promise<void> {
  return writeVoid(`${API_BASE}/hedgings/${encodeURIComponent(id)}/close`, "POST");
}

export async function rebalanceHedging(id: string, mode: "fill" | "reduce"): Promise<void> {
  return writeVoid(`${API_BASE}/hedgings/${encodeURIComponent(id)}/rebalance`, "POST", { mode });
}

export async function resetHedgingPosition(
  id: string,
  request: {
    long_quantity: DecimalString;
    long_price: DecimalString;
    short_quantity: DecimalString;
    short_price: DecimalString;
  },
): Promise<void> {
  return writeVoid(`${API_BASE}/hedgings/${encodeURIComponent(id)}/reset-position`, "POST", request);
}

export async function forceCalculateHedging(id: string): Promise<void> {
  return writeVoid(`${API_BASE}/hedgings/${encodeURIComponent(id)}/force-calc`, "POST", {});
}

export async function listHedgingProfits(id: string, signal?: AbortSignal): Promise<HedgingProfitRecord[]> {
  return getJson(`${API_BASE}/hedgings/${encodeURIComponent(id)}/profits`, signal);
}

export async function getHedgingProfitSummary(id: string, signal?: AbortSignal): Promise<HedgingProfitSummary> {
  return getJson(`${API_BASE}/hedgings/${encodeURIComponent(id)}/profit-summary`, signal);
}

export async function createHedgingProfit(
  id: string,
  request: { amount: DecimalString; remark: string },
): Promise<HedgingProfitRecord[]> {
  return writeJson(`${API_BASE}/hedgings/${encodeURIComponent(id)}/profits`, "POST", request);
}

export async function deleteHedgingProfit(id: string, profitId: string): Promise<void> {
  return deleteResource(`${API_BASE}/hedgings/${encodeURIComponent(id)}/profits/${encodeURIComponent(profitId)}`);
}

export async function swapHedgingLegs(id: string): Promise<void> {
  return writeVoid(`${API_BASE}/hedgings/${encodeURIComponent(id)}/swap-legs`, "POST", {});
}

export async function deleteHedging(id: string): Promise<void> {
  return deleteResource(`${API_BASE}/hedgings/${encodeURIComponent(id)}`);
}

export async function listAdjustments(
  scope: { hedging: string } | { episode: string },
  cursor?: AdjustmentCursor,
  signal?: AbortSignal,
): Promise<AdjustmentPage> {
  const url = new URL(
    "hedging" in scope
      ? `${API_BASE}/hedgings/${encodeURIComponent(scope.hedging)}/adjustments`
      : `${API_BASE}/episodes/${encodeURIComponent(scope.episode)}/adjustments`,
    window.location.origin,
  );
  url.searchParams.set("limit", "20");
  if (cursor) url.searchParams.set("cursor", cursor);
  return getJson(url.toString(), signal);
}

export async function createStrategy(
  request: Omit<StrategyDefinition, "id">,
): Promise<void> {
  return writeVoid(`${API_BASE}/strategies`, "POST", request);
}

export async function updateStrategy(resource: StrategyDefinition): Promise<void> {
  const { id, ...request } = resource;
  return writeVoid(`${API_BASE}/strategies/${encodeURIComponent(id)}`, "PUT", request);
}

export async function deleteStrategy(id: string): Promise<void> {
  return deleteResource(`${API_BASE}/strategies/${encodeURIComponent(id)}`);
}

export async function restoreStrategy(id: string): Promise<StrategyDefinition> {
  return writeJson(`${API_BASE}/strategies/${encodeURIComponent(id)}/restore`, "POST", {});
}

export async function createMetric(
  request: Omit<MetricDefinition, "id">,
): Promise<void> {
  return writeVoid(`${API_BASE}/metrics`, "POST", request);
}

export async function updateMetric(resource: MetricDefinition): Promise<void> {
  const { id, ...request } = resource;
  return writeVoid(`${API_BASE}/metrics/${encodeURIComponent(id)}`, "PUT", request);
}

export async function deleteMetric(id: string): Promise<void> {
  return deleteResource(`${API_BASE}/metrics/${encodeURIComponent(id)}`);
}

export async function restoreMetric(id: string): Promise<MetricDefinition> {
  return writeJson(`${API_BASE}/metrics/${encodeURIComponent(id)}/restore`, "POST", {});
}

export async function createThreshold(
  request: Omit<ThresholdDefinition, "id">,
): Promise<void> {
  return writeVoid(`${API_BASE}/thresholds`, "POST", request);
}

export async function updateThreshold(resource: ThresholdDefinition): Promise<void> {
  const { id, ...request } = resource;
  return writeVoid(`${API_BASE}/thresholds/${encodeURIComponent(id)}`, "PUT", request);
}

export async function deleteThreshold(id: string): Promise<void> {
  return deleteResource(`${API_BASE}/thresholds/${encodeURIComponent(id)}`);
}

export async function restoreThreshold(id: string): Promise<ThresholdDefinition> {
  return writeJson(`${API_BASE}/thresholds/${encodeURIComponent(id)}/restore`, "POST", {});
}

export async function listPluginPackages(signal?: AbortSignal): Promise<PluginPackageView[]> {
  return getJson(`${API_BASE}/plugin-packages`, signal, { cache: "no-store" });
}

/** Send the ZIP directly to the package installer. */
export async function uploadPluginPackage(file: Blob): Promise<void> {
  const response = await apiFetch(`${API_BASE}/plugin-packages`, {
    method: "POST",
    headers: { Accept: "application/json", "Content-Type": "application/zip" },
    body: file,
  });
  if (!response.ok) throw await responseError(response);
}

export async function updatePluginPackage(id: string, request: PluginPackageUpdateRequest): Promise<void> {
  return writeVoid(`${API_BASE}/plugin-packages/${encodeURIComponent(id)}`, "PUT", request);
}

export async function deletePluginPackage(id: string): Promise<void> {
  return deleteResource(`${API_BASE}/plugin-packages/${encodeURIComponent(id)}`);
}

export async function reinstallPluginPackage(id: string): Promise<void> {
  return writeVoid(`${API_BASE}/plugin-packages/${encodeURIComponent(id)}/reinstall`, "POST");
}

export async function listPluginRegistry(signal?: AbortSignal): Promise<PluginRegistryEntry[]> {
  return getJson(`${API_BASE}/plugin-registry`, signal, { cache: "no-store" });
}

export async function callPluginPanel(id: string, op: string, args: unknown, signal?: AbortSignal): Promise<unknown> {
  const response = await apiFetch(`${API_BASE}/plugin-packages/${encodeURIComponent(id)}/panel`, {
    method: "POST",
    headers: { Accept: "application/json", "Content-Type": "application/json" },
    body: JSON.stringify({ op, args: args ?? null }),
    signal,
  });
  if (!response.ok) throw await responseError(response);
  return response.json();
}

export async function listAccessTokens(signal?: AbortSignal): Promise<AccessTokenView[]> {
  return (await getJson<{ items: AccessTokenView[] }>(`${API_BASE}/tokens`, signal)).items;
}

export async function issueAccessToken(alias: string, scopes: AccessTokenScope[], grants?: AccessTokenGrant): Promise<IssuedAccessTokenView> {
  return writeJson(`${API_BASE}/tokens`, "POST", { alias, scopes, grants });
}

export async function renameAccessToken(id: string, alias: string): Promise<void> {
  return writeVoid(`${API_BASE}/tokens/${encodeURIComponent(id)}`, "PUT", { alias });
}

export async function revokeAccessToken(id: string): Promise<void> {
  return deleteResource(`${API_BASE}/tokens/${encodeURIComponent(id)}`);
}

export async function loadSelfCheck(signal?: AbortSignal): Promise<SelfCheckResponse> {
  return getJson(`${API_BASE}/self-check`, signal, { cache: "no-store" });
}

export async function saveSelfCheckSettings(settings: SelfCheckSettings): Promise<SelfCheckSettings> {
  return writeJson(`${API_BASE}/self-check/settings`, "PUT", settings);
}

/** Starts a read-only self-check. The console endpoint acknowledges with HTTP 202 and no body. */
export async function runSelfCheck(): Promise<void> {
  return writeVoid(`${API_BASE}/self-check/run`, "POST", {});
}

/** MCP 开关、入口路径与工具清单；入口复用 Core v1 访问令牌。 */
export function getMcpSettings(signal?: AbortSignal): Promise<McpSettings> {
  return getJson(`${API_BASE}/mcp`, signal, { cache: "no-store" });
}

export function saveMcpEnabled(enabled: boolean): Promise<McpSettings> {
  return writeJson(`${API_BASE}/mcp`, "PUT", { enabled });
}

/** Read the release manifest and host-updater progress for the standalone installer. */
export function getUpdateStatus(signal?: AbortSignal): Promise<UpdateStatus> {
  return getJson(`${API_BASE}/update`, signal);
}

export function saveAutoUpdate(autoUpdate: boolean): Promise<void> {
  return writeVoid(`${API_BASE}/update`, "PUT", { autoUpdate });
}

/** Confirm a specific manifest version for the host updater. */
export function confirmUpdate(version: string): Promise<void> {
  return writeVoid(`${API_BASE}/update/confirm`, "POST", { version });
}

async function getJson<T>(url: string, signal?: AbortSignal, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  headers.set("Accept", "application/json");
  const response = await apiFetch(url, { ...init, headers, signal });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as T;
}

async function writeJson<T>(url: string, method: "POST" | "PUT", request: unknown): Promise<T> {
  const response = await apiFetch(url, {
    method,
    headers: { Accept: "application/json", "Content-Type": "application/json" },
    body: JSON.stringify(request),
  });
  if (!response.ok) throw await responseError(response);
  return (await response.json()) as T;
}

async function writeVoid(url: string, method: "POST" | "PUT", request?: unknown): Promise<void> {
  const response = await apiFetch(url, {
    method,
    headers: request === undefined
      ? { Accept: "application/json" }
      : { Accept: "application/json", "Content-Type": "application/json" },
    ...(request === undefined ? {} : { body: JSON.stringify(request) }),
  });
  if (!response.ok) throw await responseError(response);
}

async function deleteResource(url: string): Promise<void> {
  const response = await apiFetch(url, { method: "DELETE", headers: { Accept: "application/json" } });
  if (!response.ok) throw await responseError(response);
}

async function responseError(response: Response): Promise<ControlApiError> {
  try {
    const payload = (await response.json()) as { error?: { code?: string; message?: string } };
    return new ControlApiError(
      payload.error?.message ?? t("控制 API 返回 {0}", [response.status]),
      response.status,
      payload.error?.code,
    );
  } catch {
    return new ControlApiError(t("控制 API 返回 {0}", [response.status]), response.status);
  }
}

export function openControlStream(
  onEvent: (event: ControlEvent) => void,
  onDisconnect: () => void,
): () => void {
  const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
  const url = new URL(`${protocol}//${window.location.host}${API_BASE}/stream`);

  const socket = new WebSocket(url);
  let disconnected = false;
  const disconnectOnce = () => {
    if (disconnected) return;
    disconnected = true;
    onDisconnect();
  };
  socket.addEventListener("message", (message) => {
    try {
      onEvent(JSON.parse(String(message.data)) as ControlEvent);
    } catch {
      disconnectOnce();
      socket.close(1003, "invalid event payload");
    }
  });
  socket.addEventListener("close", disconnectOnce);
  socket.addEventListener("error", disconnectOnce);

  return () => socket.close(1000, "client closed");
}

export interface TradingResetStatus {
  phase: "idle" | "running" | "failed" | "restarting" | "factory" | "completed";
  message: string;
  results: { account: string; market: string; message: string; succeeded: boolean }[];
}

export function getTradingReset(signal?: AbortSignal): Promise<TradingResetStatus> {
  return getJson(`${API_BASE}/trading-reset`, signal);
}

export function startTradingReset(): Promise<TradingResetStatus> {
  return writeJson(`${API_BASE}/trading-reset`, "POST", {});
}

/** 初始化：服务端停机后删除全部设置与数据（保留密钥）并重启；不撤单、不平仓。 */
export function startFactoryReset(): Promise<TradingResetStatus> {
  return writeJson(`${API_BASE}/factory-reset`, "POST", {});
}
