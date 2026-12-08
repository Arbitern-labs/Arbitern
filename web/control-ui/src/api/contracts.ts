export type DecimalString = string;
export type IsoTimestamp = string;

export type ConnectionState = "connecting" | "online" | "offline";

export type Venue =
  | "binance"
  | "okx"
  | "bybit"
  | "bitget"
  | "gate"
  | "gate_cross_ex"
  | "hyperliquid"
  | "aster"
  | "kraken";

export type AccountMarketType =
  | "spot"
  | "cross_margin"
  | "swap"
  | "futures"
  | "usdm_futures"
  | "stock"
  | "cross_ex_futures"
  | "cross_ex_spot";

export type AccountWalletProfile =
  | "standard"
  | "binance_classic"
  | "binance_portfolio"
  | "bitget_classic"
  | "bitget_unified"
  | "gate_classic"
  | "gate_unified";

export interface OpportunityLegView {
  instrument: string;
  venue: Venue;
  market_type: AccountMarketType;
  price: DecimalString;
  size: DecimalString;
}

/** 订阅中、但交易所已停止交易（下架、结算或暂停）的品种；status 是交易所原始状态。 */
export interface HaltedMarketView {
  venue: Venue;
  market_type: AccountMarketType;
  instrument: string;
  status: string;
}

export interface OpportunityView {
  id: string;
  symbol: string;
  status: "live" | "waiting_for_market_data" | "blocked";
  direction: "long_a_short_b" | "short_a_long_b";
  a_leg: OpportunityLegView;
  b_leg: OpportunityLegView;
  gross_spread_bps: DecimalString;
  key_spread_threshold_bps: DecimalString | null;
  /** 不同标的组合的比值回归基准（加入自选后首次行情的两腿比值）；同一标的或尚未写入时为空。 */
  regression_ratio?: DecimalString | null;
  age_ms: number;
  observed_at: IsoTimestamp;
}

export interface RecordView {
  id: string;
  kind: "opportunity" | "order" | "fill" | "fee" | "funding" | "system";
  summary: string;
  occurred_at: IsoTimestamp;
}

export type OperatorLogLevel = "fatal" | "error" | "warn" | "info" | "debug" | "trace";

export interface OperatorLogRecord {
  id: number;
  timestamp: number;
  level: OperatorLogLevel;
  event: string;
  trace: string | null;
  message: string;
  data: Record<string, unknown> | null;
}

export type OperatorLogCursor = string;

export interface OperatorLogPage {
  items: OperatorLogRecord[];
  cursor: OperatorLogCursor | null;
}

export type EpisodeStatus = "open" | "settling" | "closed";
export type EpisodeLegSide = "long" | "short";

export type EpisodeCursor = string;

export interface EpisodePage {
  items: EpisodeReadView[];
  cursor: EpisodeCursor | null;
}

export type EpisodeEventCursor = string;

export interface ArbiternLeg {
  market: string;
  pair: string;
  account: string;
}

export interface EpisodeAccounting {
  longCashFlow: number;
  longBasisNotional: number | null;
  longFee: number | null;
  longFunding: number | null;
  shortCashFlow: number;
  shortBasisNotional: number | null;
  shortFee: number | null;
  shortFunding: number | null;
}

export interface EpisodeView extends EpisodeAccounting {
  id: string;
  hedging: string;
  long: ArbiternLeg;
  short: ArbiternLeg;
  status: EpisodeStatus;
  openTime: number;
  closeTime: number | null;
  longBaseFee: number;
  longOpenQuantity: number;
  longOpenNotional: number;
  longCloseQuantity: number;
  longCloseNotional: number;
  longPeakQuantity: number;
  longPeakNotional: number;
  longCount: number;
  shortBaseFee: number;
  shortOpenQuantity: number;
  shortOpenNotional: number;
  shortCloseQuantity: number;
  shortCloseNotional: number;
  shortOpenScaledQuantity: number | null;
  shortCloseScaledQuantity: number | null;
  shortPeakScaledQuantity: number | null;
  shortPeakQuantity: number;
  shortPeakNotional: number;
  shortCount: number;
}

export interface EpisodeReadView {
  episode: EpisodeView;
  quoteAsset?: string | null;
  longPair: ArbiternPairView | null;
  shortPair: ArbiternPairView | null;
  longLastPrice: number | null;
  shortLastPrice: number | null;
}

export interface EpisodeFillView {
  side: EpisodeLegSide;
  item: {
    id: string;
    order: string;
    pair: string;
    quantity: number;
    price: number;
    fee: number;
    feeAsset: string;
    reason: "user" | "liquidation" | "adl" | "other";
    timestamp: number;
  };
}

/** 一条策略的订单：本地意图（腿、方向、数量、限价、只减仓）与交易所最新状态；没有状态回报时为 unknown。 */
export interface HedgingOrderView {
  client_order_id: string;
  venue_order_id: string | null;
  side: EpisodeLegSide;
  direction: "buy" | "sell";
  quantity: number;
  price: number;
  reduce_only: boolean;
  status: "pending" | "unknown" | "partially_filled" | "filled" | "cancelled" | "rejected";
  filled_quantity: number | null;
  average_price: number | null;
  code: string | null;
  message: string | null;
  created_at: number;
}

export interface HedgingOrderPage {
  items: HedgingOrderView[];
}

export interface EpisodeFillPage {
  items: EpisodeFillView[];
  cursor: EpisodeEventCursor | null;
}

export interface EpisodeFundingView {
  side: EpisodeLegSide;
  item: {
    id: string;
    pair: string;
    amount: number;
    asset: string;
    timestamp: number;
  };
}

export interface EpisodeFundingPage {
  items: EpisodeFundingView[];
  cursor: EpisodeEventCursor | null;
}

export interface SettingsSummary {
  indicators: number;
  thresholds: number;
  strategies: number;
  statistics: number;
  accounts: number;
  tokens: number;
}

export interface CardGlobalRiskSettings {
  max_hold: DecimalString;
  mmr_forbid_open: DecimalString;
  mmr_force_reduce: DecimalString;
  liq_forbid_open: DecimalString;
  liq_force_reduce: DecimalString;
  adl_liq_clean: boolean;
}

export interface CardGlobalRiskResponse {
  settings: CardGlobalRiskSettings;
  configured: boolean;
  held_cost: DecimalString;
}

/** Installed plugin metadata exposed by the protected control API. Secrets are
 * intentionally omitted from `settings` by the server after they are saved. */
export type PluginSettingType = "string" | "number" | "boolean";

export interface PluginSettingDefinition {
  type: PluginSettingType;
  secret?: boolean;
  required?: boolean;
}

export interface PluginPermissionGrants {
  cardIds: string[];
  symbolKeys: string[];
  commandCardIds: string[];
}

export interface PluginPermissions {
  net: string[];
  core: {
    scopes: string[];
    grants: PluginPermissionGrants;
  };
}

export interface PluginPackageView {
  networkUrlSetting?: string | null;
  id: string;
  version: string;
  title: string;
  description: string;
  source: string;
  enabled: boolean;
  status: string;
  permissions: PluginPermissions;
  effectivePermissions: PluginPermissions;
  settingsSchema: Record<string, PluginSettingDefinition>;
  settings: Record<string, unknown>;
}

export interface PluginPackageUpdateRequest {
  enabled?: boolean;
  approval?: PluginPermissions;
  settings?: Record<string, unknown>;
}

export type PluginRegistryEntry = {
  id: string;
  version: string;
  title: string;
  entry: string;
  capabilities: string[];
} | { id: string; active: false };

export interface AccessTokenView {
  id: string;
  alias: string;
  scopes: AccessTokenScope[];
  grants?: AccessTokenGrant;
  createdAt: number;
  lastUsedAt: number | null;
}

export const ACCESS_TOKEN_SCOPE_VALUES = [
  "read:markets", "read:catalog", "read:events", "read:cards", "cmd:cards", "read:selfcheck", "run:selfcheck",
] as const;
export type AccessTokenScope = typeof ACCESS_TOKEN_SCOPE_VALUES[number];

export interface AccessTokenGrant {
  cardIds: string[];
  symbolKeys: string[];
  /** 允许发送卡片命令的卡片；与读取授权分开。 */
  commandCardIds?: string[];
}

export interface IssuedAccessTokenView {
  item: AccessTokenView;
  token: string;
}

export type SelfCheckTrigger = "schedule" | "manual" | "rc";
export type SelfCheckStatus = "pass" | "fail" | "skipped";
export type SelfCheckCategory = "public" | "private" | "order_chain";

export interface SelfCheckSettings {
  enabled: boolean;
  time_utc: string;
}

export interface SelfCheckCheck {
  venue: string;
  market: string;
  account: string | null;
  instrument?: string | null;
  category: SelfCheckCategory;
  check: string;
  status: SelfCheckStatus;
  error_kind: string | null;
  field: string | null;
  message: string | null;
  duration_ms: number;
}

export interface SelfCheckAnomaly {
  venue: string;
  market: string;
  dropped: number;
  halted: number;
  degraded: number;
}

export interface SelfCheckSummary {
  pass: number;
  fail: number;
  skipped: number;
  instruments_halted: number;
  specs_rejected: number;
}

export interface SelfCheckRun {
  id: string;
  trigger: SelfCheckTrigger;
  started_at: string;
  finished_at: string;
  version: string;
  summary: SelfCheckSummary;
  checks: SelfCheckCheck[];
  data_anomalies: SelfCheckAnomaly[];
}

export interface SelfCheckResponse {
  settings: SelfCheckSettings;
  latest: SelfCheckRun | null;
  history: SelfCheckRun[];
  running: boolean;
}

/** One user-facing entry in the release manifest changelog. */
export interface ReleaseChange {
  level: string;
  zh: string;
  en: string;
}

/** A release and its user-facing changes, newest first in the manifest. */
export interface ReleaseHistoryEntry {
  version: string;
  changes: ReleaseChange[];
}

export interface UpdateManifest {
  version: string;
  image: string;
  changes: ReleaseChange[];
  history: ReleaseHistoryEntry[];
  notes: string;
}

export interface UpdateProgress {
  phase: string;
  message?: string;
  version?: string;
}

/** Online-update status returned by the control API. */
export interface McpToolInfo {
  name: string;
  scope: AccessTokenScope;
  readOnly: boolean;
}

export interface McpSettings {
  enabled: boolean;
  /** 相对站点根的入口路径，例如 /api/core/v1/mcp。 */
  path: string;
  tools: McpToolInfo[];
}

export interface UpdateStatus {
  enabled: boolean;
  autoUpdate: boolean;
  current_version: string;
  latest: UpdateManifest | null;
  status: UpdateProgress | null;
  available: boolean;
  pending: boolean;
}

export interface AccountView {
  id: string;
  venue: Venue;
  enabled_markets: AccountMarketType[];
  available_markets: AccountMarketType[];
  disabled: boolean;
  exchange_account_id: string;
  alias: string;
  key_hint: string;
  verification_status: "verified" | "unverified" | "pending_rediscovery";
  verified_at: IsoTimestamp;
  funds_permission_enabled: boolean;
  wallet_profile: AccountWalletProfile;
  runtime?: AccountRuntimeView;
  discovery_error?: string;
}

export interface AccountRuntimeView {
  phase: "waiting_for_market_metadata" | "starting" | "running" | "stopped";
  snapshot_revision: number;
  stream_attempts: number;
  stream_events: number;
  last_snapshot_at?: IsoTimestamp;
  last_event_received_at?: IsoTimestamp;
  markets: Array<{
    market_type: AccountMarketType;
    phase: AccountRuntimeView["phase"];
    status_message: string;
    /** 仍在重试但 REST 快照最近失败：账户数据停在上次成功快照。 */
    degraded?: boolean;
    snapshot_revision: number;
    stream_attempts: number;
    stream_events: number;
    last_snapshot_at?: IsoTimestamp;
    last_event_received_at?: IsoTimestamp;
  }>;
}

export interface AccountPositionView {
  key: {
    account: { venue: Venue; account_id: string };
    market_type: AccountMarketType;
    instrument: string;
    side: "one_way" | "long" | "short";
  };
  quantity: DecimalString;
  entry_price: DecimalString | null;
  liquidation_price: DecimalString | null;
  leverage: DecimalString | null;
  observed_at_ns: number;
}

export interface AccountBalanceView {
  key: {
    account: { venue: Venue; account_id: string };
    market_type: AccountMarketType;
    asset: string;
  };
  total: DecimalString;
  available: DecimalString;
  observed_at_ns: number;
}

export interface AccountOrderView {
  key: {
    account: { venue: Venue; account_id: string };
    market_type: AccountMarketType;
    instrument: string;
    venue_order_id: string;
  };
  client_order_id: string | null;
  status: string;
  requested_quantity: DecimalString;
  filled_quantity: DecimalString;
  average_fill_price: DecimalString | null;
  observed_at_ns: number;
}

export interface AccountStateView {
  revision: number;
  positions: AccountPositionView[];
  balances: AccountBalanceView[];
  orders: AccountOrderView[];
}

export interface AccountWalletEquityView {
  name: string;
  markets: string[];
  equity: number | null;
}

export interface AccountEquityView {
  items: AccountWalletEquityView[];
}

export interface AccountRouteView {
  venue: Venue;
  market_type: AccountMarketType;
  credential_profile: "api_key_secret" | "api_key_secret_passphrase" | "hyperliquid" | "aster" | "kraken";
}

export interface CreateAccountRequest {
  venue: AccountView["venue"];
  enabled_markets: AccountMarketType[];
  disabled?: boolean;
  alias: string;
  api_key: string;
  api_secret: string;
  passphrase?: string;
  futures_api_key?: string;
  futures_api_secret?: string;
}

export interface UpdateAccountRequest {
  alias: string;
  enabled_markets: AccountMarketType[];
  disabled: boolean;
}

export interface RegisteredMarketView {
  venue: Venue;
  market_type: AccountMarketType;
  kind?: "spot" | "contract" | "margin" | "other";
  instrument: string;
  name?: string;
  base_asset?: string;
  quote_asset?: string;
  /** 目录条目的规范化标的：name 已去掉 1000/k/1M 等倍数前缀（如 1000BONK、kBONK 都为 BONK），divider 是对应倍数。 */
  group?: { name: string; underlying?: string; divider?: string };
}

/** 选品用 24h 统计（GET /catalog/stats）：数量按标的币、金额按计价币；Decimal 以字符串传输，交易所未提供的字段缺省。 */
export interface MarketStats {
  instrument: string;
  last_price?: string;
  base_volume_24h?: string;
  quote_volume_24h?: string;
  open_interest?: string;
  open_interest_value?: string;
}

export interface CoinNameMapping {
  id: string;
  venue: Venue;
  kind: "spot" | "contract";
  original_name: string;
  unified_name: string;
}

export interface MarketRouteView {
  venue: Venue;
  market_type: AccountMarketType;
}

export interface PairCatalogPage {
  version: number;
  total: number;
  items: RegisteredMarketView[];
  cursor?: string;
}

export type FormulaDimension = "bps" | "percent" | "usd" | "decimal" | "duration" | "timestamp";

export interface FormulaParameter {
  label: string;
  dimension: FormulaDimension;
  min?: number;
  max?: number;
  step?: number;
  default?: number;
}

export interface StrategyDefinition {
  id: string;
  name: string;
  note: string;
  expression: string;
  params: FormulaParameter[];
}

export type StrategySource = "any" | "builtin" | "custom";

export interface StrategyListItem {
  strategy: StrategyDefinition;
  attached: number;
}

export interface StrategyPage {
  items: StrategyListItem[];
  cursor: string | null;
}

export interface MetricDefinition {
  id: string;
  name: string;
  short: string;
  note: string;
  expression: string;
  dimension: {
    dimension: FormulaDimension;
    min?: number;
    max?: number;
    step?: number;
  };
}

export interface ThresholdDefinition {
  id: string;
  name: string;
  note: string;
  expression: string;
  param?: FormulaParameter;
  notify?: number;
}

export type HedgingStatus = "disabled" | "reduce-only" | "running";

export type TradingMode = "standard" | "boost" | "slow";
export type EpisodeLeg = "long" | "short";
export type CardTransferMode = "short-a-to-b" | "long-b-to-a";

export interface CardScheduledAdjustment {
  at_ms: number;
  done: boolean;
  entry: DecimalString | null;
  exit: DecimalString | null;
  min_order_notional: DecimalString | null;
  max_order_notional: DecimalString | null;
}

export interface CardOptions {
  start_time_ms: number;
  adjustment: CardScheduledAdjustment | null;
  transfer: CardTransferMode | null;
  disable_hl_reverse_close: boolean;
  price_alert: DecimalString | null;
  price_alert_only_rise: boolean;
  greater_price_alert: DecimalString | null;
  less_price_alert: DecimalString | null;
  /** Historical JSON compatibility only; ignored by display and calculations. */
  rate_multiply: DecimalString;
}

export interface HedgingRuntimePendingView {
  client_order_id: string;
  attempts: number;
  age_ms: number;
}

export interface HedgingRuntimeStateView {
  worker_running: boolean;
  stopped: boolean;
  single_leg: boolean;
  disable_open: boolean;
  /** 止损已触发且仍有仓位：后台持续只减仓平仓到持平，价差回落也不停。 */
  stop_loss_closing?: boolean;
  /** 最近一次有仓位时止损触发的毫秒时间；价差图据此标出止损点。 */
  stop_loss_at_ms?: number | null;
  risk_reduction: boolean;
  risk_recovery_used: boolean;
  ab_pending: {
    leg: EpisodeLeg;
    opening: boolean;
    quantity: DecimalString;
  } | null;
  pending: HedgingRuntimePendingView[];
  rebalance: "fill" | "reduce" | null;
  /** 最近一次信号 Tick 实际比较的平仓阶梯档；没有平仓阶梯时为 null。 */
  close_ladder?: {
    index: number | null;
    threshold: DecimalString | null;
    /** 持仓已到但按最小数量单位等原生定量无法下单、被跳过的保留档（平仓阶梯下标）。 */
    unexecutable: number[];
  } | null;
}

export interface HedgingProfitRecord {
  id: string;
  amount: DecimalString;
  remark: string;
  created_at_ms: number;
  type: number;
  start_ts_ms: number | null;
  manual: boolean;
}

export interface HedgingProfitSummary {
  long_open_average: DecimalString | null;
  short_open_average: DecimalString | null;
  long_close_average: DecimalString | null;
  short_close_average: DecimalString | null;
  long_open_quantity: DecimalString;
  short_open_quantity: DecimalString;
  realized_profit: DecimalString | null;
}

export type HedgingLeg = ArbiternLeg;

export interface PositionLadderStep {
  threshold: DecimalString;
  target_notional: DecimalString;
}

export interface PositionLadder {
  open: PositionLadderStep[];
  close: PositionLadderStep[];
}

export interface ArbiternPairView {
  id: string;
  market: string;
  name: string;
  capabilities: {
    trade: { openLong: boolean; closeLong: boolean; openShort: boolean; closeShort: boolean };
    settlesFunding: boolean;
    reduceExemptMinNotional: boolean;
    candles: { lastPrice: boolean; markPrice: boolean; indexPrice: boolean; premiumIndex: boolean };
  };
  base: string;
  quote: string;
  settle: string;
  tickSize: number;
  lotSize: number;
  minNotional: number;
  group: { name: string; underlying: string; divider: number };
  reality?: boolean;
  tokenized?: boolean;
  wsname?: string;
  minSize?: number;
}

export interface HedgingRecord {
  name: string;
  hedging: {
    id: string;
    long: HedgingLeg;
    short: HedgingLeg;
    scale: number;
    quantity: number;
    status: HedgingStatus;
    strategy: string;
    params: Array<number | null>;
    positionLadder?: PositionLadder | null;
    createdAt: number;
  };
  execution: {
    card_options?: CardOptions;
    disable_open: boolean;
    disable_close: boolean;
    stop_loss: number | DecimalString | null;
    full_to_disable_open: boolean;
    /** 单回合：一次建仓并全部平仓后自动停用。 */
    stop_after_round?: boolean;
    ab_first: EpisodeLeg | null;
    max_position_notional: number | null;
    min_order_notional: number | DecimalString;
    max_order_notional: number | DecimalString;
    slippage_ticks: number;
    mode?: TradingMode;
    long_leverage?: number | null;
    short_leverage?: number | null;
    mmr_forbid_open: number | DecimalString;
    mmr_force_reduce: number | DecimalString;
    liq_forbid_open: number | DecimalString;
    liq_force_reduce: number | DecimalString;
  };
  runtime_state?: HedgingRuntimeStateView | null;
  execution_diagnostic?: { code: string; message: string } | null;
  episode_count?: number;
  latest_episode?: {
    id: string;
    status: EpisodeStatus;
    accounting?: EpisodeAccounting;
    open_spread_bps: number | null;
    close_spread_bps: number | null;
    open_ratio?: number | null;
    close_ratio?: number | null;
  } | null;
  futures_ratio?: {
    open_ratio: number | null;
    close_ratio: number | null;
    open_spread_bps: number | null;
    close_spread_bps: number | null;
  } | null;
  long: HedgingSideView;
  short: HedgingSideView;
  metrics: Array<number | string | null>;
}

export interface HedgingSideView {
  leg: HedgingLeg;
  pair: ArbiternPairView | null;
  position: HedgingPositionView | null;
  risk?: HedgingRiskView;
  allocation?: HedgingAllocationView | null;
  observedPositions?: Array<{ position: HedgingPositionView; risk: HedgingRiskView }>;
}

export interface HedgingAllocationView {
  accountQuantity: number;
  allocatedQuantity: number;
  unallocatedQuantity: number;
}

export interface RiskMetricView {
  kind: "liquidation_price" | "mark_price" | "liquidation_distance" | "maintenance_margin_rate" | "maintenance_margin_tier_id" | "position_notional" | "maintenance_margin_amount"
    | "account_maintenance_ratio" | "account_equity_to_maintenance" | "adl_rank0_to4" | "adl_rank1_to5" | "adl_fraction";
  value: string | null;
  currency: string | null;
  margin_mode?: "cash" | "cross" | "isolated" | "portfolio" | "unknown" | null;
  observed_at_ns: number;
  reference_observed_at_ns?: number | null;
  source: string;
  status: "fresh" | "stale" | "unavailable";
}

export interface HedgingRiskView {
  positionState: "active" | "flat" | "unavailable" | "not_applicable";
  positionMetrics: RiskMetricView[];
  accountMetrics: RiskMetricView[];
  liquidationDistance: RiskMetricView | null;
}

export interface HedgingPositionView {
  pair: string;
  direction?: "buy" | "sell" | null;
  quantity: number;
  liqPrice: number | null;
  notional: number;
  entryPrice?: number | null;
  valuationPrice?: number | null;
  valuationSource?: "bid" | "ask" | "last" | "mark" | "entry" | null;
  priceChangeRate?: number | null;
  unrealizedPnl?: number | null;
}

export type HedgingCursor = string;

export interface HedgingPage {
  items: HedgingRecord[];
  cursor: HedgingCursor | null;
}

export interface CreateHedgingRequest {
  name: string;
  long: HedgingLeg;
  short: HedgingLeg;
  max_position_notional: number | DecimalString;
  min_order_notional: number | DecimalString;
  max_order_notional: number | DecimalString;
  entry_spread_bps: number | DecimalString;
  exit_spread_bps: number | DecimalString;
  futures_ratio?: {
    entry_ratio: DecimalString;
    exit_ratio: DecimalString;
    position_value_ratio: DecimalString;
    regression_ratio?: DecimalString | null;
  };
  position_ladder?: PositionLadder | null;
  enabled: boolean;
  disable_open: boolean;
  disable_close: boolean;
  stop_loss: number | DecimalString | null;
  full_to_disable_open: boolean;
  stop_after_round?: boolean;
  ab_first: EpisodeLeg | null;
  card_options: CardOptions;
  execution_mode: TradingMode;
  slippage_ticks: number;
  long_leverage?: number | DecimalString;
  short_leverage?: number | DecimalString;
  mmr_forbid_open: number | DecimalString;
  mmr_force_reduce: number | DecimalString;
  liq_forbid_open: number | DecimalString;
  liq_force_reduce: number | DecimalString;
}

export interface UpdateHedgingRequest {
  name: string;
  swap_legs?: boolean;
  long?: HedgingLeg;
  short?: HedgingLeg;
  scale: number | DecimalString;
  quantity: number | DecimalString;
  status: HedgingStatus;
  strategy: string;
  params: Array<number | DecimalString | null>;
  position_ladder?: PositionLadder | null;
  max_position_notional: number | DecimalString;
  min_order_notional?: number | DecimalString;
  max_order_notional?: number | DecimalString;
  execution_mode: TradingMode;
  slippage_ticks: number;
  disable_open?: boolean;
  disable_close?: boolean;
  stop_loss?: number | DecimalString | null;
  full_to_disable_open?: boolean;
  stop_after_round?: boolean;
  ab_first?: EpisodeLeg | null;
  card_options?: CardOptions;
  long_leverage?: number | DecimalString;
  short_leverage?: number | DecimalString;
  mmr_forbid_open?: number | DecimalString;
  mmr_force_reduce?: number | DecimalString;
  liq_forbid_open?: number | DecimalString;
  liq_force_reduce?: number | DecimalString;
}

export interface LeverageLimits {
  min: DecimalString;
  max: DecimalString;
  step: DecimalString;
}

export interface AdjustmentView {
  id: string;
  hedging: string;
  strategy?: string;
  expression: string;
  notional: number;
  quantity: number;
  timestamp: number;
}

export type AdjustmentCursor = string;

export interface AdjustmentPage {
  items: AdjustmentView[];
  cursor: AdjustmentCursor | null;
}

export interface OpportunityPairResult {
  long: { market: string; pair: ArbiternPairView };
  short: { market: string; pair: ArbiternPairView };
  metrics: Array<number | null>;
}

export interface OpportunityGroupResult {
  underlying: string;
  name: string;
  items: OpportunityPairResult[];
  total: number;
}

export interface OpportunityQueryResponse {
  items: OpportunityGroupResult[];
  total: number;
}

export interface CreateOpportunityRequest {
  first: RegisteredMarketView;
  second: RegisteredMarketView;
  key_spread_threshold_bps?: number | DecimalString | null;
  regression_ratio?: DecimalString | null;
}

export type SpreadHistorySource = "opportunity" | "hedging";
export type SpreadHistoryPeriod = "1m" | "5m" | "15m" | "30m" | "1h" | "4h" | "12h" | "1d";
export type SpreadDirection = "sell_first_buy_second" | "buy_first_sell_second";

export interface MinuteCandle {
  timestamp: number;
  open: DecimalString;
  high: DecimalString;
  low: DecimalString;
  close: DecimalString;
}

export interface MinuteCandlesResponse {
  market: string;
  pair: string;
  interval: "1m";
  from: number;
  to: number;
  candles: MinuteCandle[];
}

/** 溢价指数（交易所公布的溢价 K 线 / 快照）或已结算资金费率（每个结算周期一个点）。 */
export type RateHistoryKind = "premium" | "funding";

export interface RateHistoryResponse {
  market: string;
  pair: string;
  kind: RateHistoryKind;
  from: number;
  to: number;
  /** 毫秒时间与小数值（0.0001 = 0.01%），按时间升序。 */
  points: Array<{ timestamp: number; value: DecimalString }>;
}

export interface SpreadHistoryBucket {
  direction: SpreadDirection;
  timestamp: number;
  open_bps: DecimalString;
  high_bps: DecimalString;
  low_bps: DecimalString;
  close_bps: DecimalString;
  sample_count: number;
}

export interface SpreadHistoryBbo {
  bid_price: DecimalString;
  bid_size: DecimalString;
  ask_price: DecimalString;
  ask_size: DecimalString;
  source_timestamp: number;
  received_timestamp: number;
}

export interface SpreadHistoryKeyPoint {
  direction: SpreadDirection;
  reason: "threshold_crossing" | "range_high" | "range_low";
  timestamp: number;
  spread_bps: DecimalString;
  first: SpreadHistoryBbo;
  second: SpreadHistoryBbo;
  skew_ms: number;
}

export interface SpreadHistoryPricePoint {
  timestamp: number;
  first: SpreadHistoryBbo;
  second: SpreadHistoryBbo;
}

export interface SpreadHistoryResponse {
  source: SpreadHistorySource;
  id: string;
  period: SpreadHistoryPeriod;
  from: number;
  to: number;
  buckets: SpreadHistoryBucket[];
  price_points: SpreadHistoryPricePoint[];
  key_points: SpreadHistoryKeyPoint[];
}

export interface OpportunityDefinitionView {
  opportunity_id: string;
  first: RegisteredMarketView;
  second: RegisteredMarketView;
  state: "starting";
}

export interface ControlBootstrap {
  revision: number;
  generated_at: IsoTimestamp;
  opportunities: OpportunityView[];
  records: RecordView[];
  settings: SettingsSummary;
}

export interface ExecutionApiLatencyResponse {
  generated_at: IsoTimestamp;
  source: "order_request";
  items: ExecutionApiLatencyView[];
}

export interface ExecutionApiLatencyView {
  venue: Venue;
  label: string;
  market_type: AccountMarketType | null;
  status: "no_sample" | "acknowledged" | "rejected" | "indeterminate" | "failed";
  rtt_ms: number | null;
  measured_at: IsoTimestamp | null;
}

export interface StoreDebugSnapshot {
  generated_at: IsoTimestamp;
  tick_store: {
    value_count: number;
    market_count: number;
    markets: TickMarketDebugView[];
  };
  market_store: {
    entry_count: number;
    entries: MarketEntryDebugView[];
  };
}

export interface TickMarketDebugView {
  pair_id: string;
  pair: string | null;
  frame_version: string;
  received_at_ns: string | null;
  values: Array<{
    tick_type: string;
    value: DecimalString;
    time_ns: string;
    timeliness_ns: string;
    received_at_ns: string | null;
    source_sequence: string | null;
    frame_version: string;
  }>;
}

export interface MarketEntryDebugView {
  key: string;
  pair: string;
  kind: "instrument" | "kline_series" | "historical_rate_series";
  time_ns: string;
  timeliness_ns: string;
  received_at_ns: string | null;
  source: string;
  data: unknown;
}

export type ControlEvent =
  | { type: "snapshot"; data: ControlBootstrap }
  | { type: "snapshot_required"; revision: number }
  | { type: "opportunity_upserted"; revision: number; data: OpportunityView }
  | { type: "opportunity_removed"; revision: number; id: string }
  | { type: "record_appended"; revision: number; data: RecordView }
  | { type: "settings_changed"; revision: number; data: SettingsSummary };
