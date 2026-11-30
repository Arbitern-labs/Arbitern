import { ArrowDown, ArrowsLeftRight, ArrowLeft, ArrowRight, CaretRight, Copy, DotsThree, PencilSimple, PushPin, Question, Trash } from "@phosphor-icons/react";
import { Checkbox, Popover, Segmented, Select, Switch, Tooltip } from "antd";
import { Fragment, lazy, Suspense, useEffect, useId, useMemo, useRef, useState, type CSSProperties, type FormEvent, type HTMLAttributes, type ReactNode } from "react";
import type {
  AccountView,
  CoinNameMapping,
  AccountMarketType,
  AstroCardOptions,
  AstroScheduledAdjustment,
  AdjustmentCursor,
  AdjustmentView,
  CreateHedgingRequest,
  EpisodeLeg,
  HedgingCursor,
  HedgingLeg,
  HedgingSideView,
  LeverageLimits,
  HedgingRecord,
  HedgingProfitRecord,
  HedgingProfitSummary,
  HedgingStatus,
  RiskMetricView,
  OpportunityView,
  RegisteredMarketView,
  Venue,
  DecimalString,
  PositionLadder,
  TradingMode,
} from "./api/contracts";
import {
  closeHedging,
  openHedging,
  createHedging,
  deleteHedging,
  deleteHedgingProfit,
  deleteOpportunity,
  createHedgingProfit,
  forceCalculateHedging,
  getHedgingProfitSummary,
  getLeverageLimits,
  listAccounts,
  listCoinNameMappings,
  listAdjustments,
  listHedgings,
  listHedgingProfits,
  rebalanceHedging,
  resetHedgingPosition,
  searchMarkets,
  updateHedging,
} from "./api/control-api";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { WorkspaceModal, WorkspaceModalHeader } from "./ui/WorkspaceModal";
import { Req, UnitField } from "./ui/FormField";
import "./strategy-card-form.css";
import { accountRiskDisplay, hedgingSideDisplay, positionRiskText, positionRiskTitle, riskText } from "./risk-display";
import { episodeNetProfit, nullableTotal } from "./profit-display";
import {
  addDecimal,
  maxDecimal,
  shiftDecimal,
  spreadValueForDisplay,
  spreadValueToBps,
  type SpreadInputUnit,
} from "./spreadUnits";
import { positionAmountQuoteUnit, ratioToRegressionPercent, ratioInputText, ratioInputRaw } from "./futuresRatio";
import { VENUE_LABELS as VENUES } from "./VenueLogo";
import { resolveStrategyMarket, strategyCoinSymbols, strategyCoinLabel, hedgingCoinLabel, mappedStrategySymbol, strategyCoinName, STRATEGY_COIN_FORMAT_ERROR } from "./strategyMarkets";
import { exactAstroMarket, parseAstroQuickCopy, type AstroStrategyDraft } from "./astroImport";
import { OpeningAmountFields, type OpeningAmountFieldsProps } from "./OpeningAmountFields";
import { PositionLadderFields } from "./PositionLadderFields";
import {
  FUTURES_RATIO_POSITION_STRATEGY_ID,
  HEDGING_CARD_METRICS,
  MANUAL_LEVERAGE_MARKETS,
  MARKETS,
  NOTIONAL_UNIT_LABEL,
  SPOT_RATIO_POSITION_STRATEGY_ID,
  SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
  STRATEGY_TYPES,
  TRADING_MODES,
  cardNumber,
  executionDiagnosticMessage,
  executionUpdate,
  finiteMetric,
  fundingCountdown,
  futuresRatioSetting,
  hasActualPosition,
  hasPositionSettings,
  hasUnavailableMarketData,
  isAbort,
  isFuturesRatioPosition,
  isPositionCycleStrategy,
  isSpreadThresholdPosition,
  leverageMarketType,
  marketLabel,
  message,
  number,
  percent,
  arbiternMarketName,
  statusLabel,
  strategyParam,
  strategySpreadBps,
  strategyTypeFromMarkets,
  supportsManualLeverage,
  supportsManualLeverageMarket,
  tradingMode,
  hasFuturesRatioSettings,
  ratioNumber,
  ratioWithRegression,
  currentOpenCloseValue,
  regressionForDisplay,
  episodeRatio,
  type StrategyType,
} from "./hedgingModel";
import { t } from "./i18n";

const OpportunityCharts = lazy(async () => {
  const module = await import("./OpportunityCharts");
  return { default: module.OpportunityCharts };
});

const SpreadHistoryChart = lazy(async () => {
  const module = await import("./OpportunityCharts");
  return { default: module.SpreadHistoryChart };
});




type PairKind = "spot" | "contract";



function catalogKind(pair: RegisteredMarketView): RegisteredMarketView["kind"] {
  // Older control snapshots omit kind, but retain the market_type classified by the collector.
  if (pair.kind) return pair.kind;
  if (pair.market_type === "spot" || pair.market_type === "cross_ex_spot") return "spot";
  return supportsManualLeverage(pair.market_type) ? "contract" : "other";
}


function parseEpisodeLeg(value: FormDataEntryValue | null): EpisodeLeg | null {
  return value === "long" || value === "short" ? value : null;
}

export const DEFAULT_ASTRO_CARD_OPTIONS: AstroCardOptions = {
  start_time_ms: 0,
  adjustment: null,
  transfer: null,
  disable_hl_reverse_close: false,
  price_alert: null,
  price_alert_only_rise: false,
  greater_price_alert: null,
  less_price_alert: null,
  rate_multiply: "1",
};

function datetimeLocalValue(timestamp: number | null | undefined): string {
  if (timestamp == null || !Number.isFinite(timestamp) || timestamp <= 0) return "";
  const date = new Date(timestamp);
  if (Number.isNaN(date.getTime())) return "";
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function datetimeLocalMillis(value: string): number | null {
  if (!value.trim()) return null;
  const timestamp = new Date(value).getTime();
  return Number.isFinite(timestamp) ? timestamp : null;
}

function decimalFormValue(value: FormDataEntryValue | null): string | null {
  const text = String(value ?? "").trim();
  return text || null;
}

function readAstroCardOptions(
  data: FormData,
  ratioMode: boolean,
  transferAllowed: boolean,
): AstroCardOptions {
  const startText = String(data.get("start_time_local") ?? "");
  const startTime = datetimeLocalMillis(startText);
  if (startText.trim() && startTime == null) throw new Error(t("开始时间格式无效。"));

  let adjustment: AstroScheduledAdjustment | null = null;
  if (data.get("adjustment_enabled") !== null) {
    const atText = String(data.get("adjustment_at_local") ?? "");
    const atMs = datetimeLocalMillis(atText);
    if (atMs == null || atMs <= 0) throw new Error(t("定时调仓必须填写有效时间。"));
    adjustment = {
      at_ms: atMs,
      done: String(data.get("adjustment_done") ?? "false") === "true",
      entry: decimalFormValue(data.get("adjustment_entry")),
      exit: decimalFormValue(data.get("adjustment_exit")),
      min_order_notional: decimalFormValue(data.get("adjustment_min_order_notional")),
      max_order_notional: decimalFormValue(data.get("adjustment_max_order_notional")),
    };
  }

  const transfer = String(data.get("transfer") ?? "");
  const selectedTransfer = transferAllowed && (transfer === "short-a-to-b" || transfer === "long-b-to-a")
    ? transfer
    : null;
  return {
    start_time_ms: startTime ?? 0,
    adjustment,
    transfer: selectedTransfer,
    disable_hl_reverse_close: data.get("disable_hl_reverse_close") !== null,
    price_alert: decimalFormValue(data.get("price_alert")),
    price_alert_only_rise: data.get("price_alert_only_rise") !== null,
    greater_price_alert: ratioMode
      ? decimalFormValue(data.get("greater_price_alert"))
      : spreadValueToBps(decimalFormValue(data.get("greater_price_alert")) ?? "", "percent") || null,
    less_price_alert: ratioMode
      ? decimalFormValue(data.get("less_price_alert"))
      : spreadValueToBps(decimalFormValue(data.get("less_price_alert")) ?? "", "percent") || null,
    rate_multiply: "1",
  };
}

function StrategyFormRow({ label, required, children, className = "" }: { label: string; required?: boolean; children: ReactNode; className?: string }) {
  return <div className={`strategy-form-row ${className}`}>
    <span className="strategy-form-row__label">{required ? <Req /> : null}{label}</span>
    <div className="strategy-form-row__control">{children}</div>
  </div>;
}

function StrategyTypePicker({ value, onChange }: { value: StrategyType; onChange?: (value: StrategyType) => void }) {
  return <div className="strategy-type-options" role="group" aria-label={t("策略类型")}>
    {STRATEGY_TYPES.map((item) => <button key={item.value} type="button"
      title={item.label} aria-label={`${item.value} ${item.label}`} aria-pressed={value === item.value}
      disabled={!onChange} onClick={() => onChange?.(item.value)}>
      <strong aria-hidden="true">{[...item.value].map((letter, index) =>
        <span key={index} data-kind={letter}>{letter}</span>)}</strong><span>{item.shortLabel}</span>
    </button>)}
  </div>;
}

interface FuturesRatioInputDefaults {
  entryRatio: string | number;
  exitRatio: string | number;
  positionValueRatio: string | number;
  regressionRatio?: string | number | null;
}

function StrategyCardFields({ coin, status, type, onType, mode, onMode, entry, exit, ratio, ladder, defaultLadderEnabled = false, amounts, orderNotionals, execution, leverage, exchanges, slippage = 5 }: {
  coin: ReactNode; status: ReactNode; type: StrategyType | null; onType?: (value: StrategyType) => void;
  mode: TradingMode; onMode: (value: TradingMode) => void;
  entry: string | number; exit: string | number; ratio?: FuturesRatioInputDefaults; amounts: OpeningAmountFieldsProps;
  orderNotionals: { min_order_notional?: number | DecimalString | null; max_order_notional?: number | DecimalString | null };
  execution?: HedgingRecord["execution"];
  ladder?: PositionLadder | null;
  defaultLadderEnabled?: boolean;
  leverage: ReactNode; exchanges: ReactNode; slippage?: number;
}) {
  const futuresRatio = ratio != null;
  const astroFutures = type === "FR";
  const positionValueRatio = normalizeFuturesPositionValueRatio(ratio?.positionValueRatio);
  const [positionLimit, setPositionLimit] = useState(String(amounts.defaults?.max_position_notional ?? ""));
  const exchangeFields = <StrategyFormRow label={t("交易所")} required className="strategy-form-row--exchanges">{exchanges}</StrategyFormRow>;
  const leverageFields = <StrategyFormRow label={t("杠杆")} className="strategy-form-row--leverage"><div className="strategy-leverage-row">{leverage}</div></StrategyFormRow>;
  const modeFields = <StrategyFormRow label={t("交易模式")} required>
    <div className="strategy-mode-options" role={astroFutures ? "group" : "radiogroup"} aria-label={t("交易模式")}>
      {astroFutures ? <>
        <input type="hidden" name="execution_mode" value={mode} />
        {(["slow", "boost"] as const).map((value) => <label key={value}>
          <input type="checkbox" checked={mode === value} onChange={(event) => onMode(event.target.checked ? value : "standard")} />
          {value === "slow" ? t("慢速模式（滑点低）") : t("抢单模式（滑点高）")}
        </label>)}
      </> : (Object.entries(TRADING_MODES) as Array<[TradingMode, { label: string; description: string }]>).map(([value, item]) => (
        <label key={value}>
          <input type="radio" name="execution_mode" value={value} checked={mode === value}
            onChange={() => onMode(value)} required />{item.label}
        </label>
      ))}
    </div>
    {!astroFutures ? <small className="strategy-form-note">{TRADING_MODES[mode].description}{t("不是固定下单间隔。")}</small> : null}
  </StrategyFormRow>;
  const executionControls = <StrategyExecutionControls defaults={execution} ratioMode={futuresRatio}
    allowAbFirst={type === "SF" || type === "SS"} inlineFutures={astroFutures} />;
  return <>
    <div className="strategy-basics-grid">
      <StrategyFormRow label={t("币种")} required>{coin}</StrategyFormRow>
    </div>
    <div className="strategy-options-grid">
      <StrategyFormRow label={t("状态")}>{status}</StrategyFormRow>
      <StrategyFormRow label={t("类型")} required>{type ? <StrategyTypePicker value={type} onChange={onType} /> : <span>{t("既有市场组合")}</span>}</StrategyFormRow>
      {!astroFutures ? <>{exchangeFields}{modeFields}</> : null}
    </div>
    {futuresRatio
      ? <FuturesRatioInputs defaults={ratio} ladder={ladder} fixedPositionValueRatio={type === "SR"}
          positionValueRatio={positionValueRatio} execution={execution} positionLimit={positionLimit} defaultLadderEnabled={astroFutures && defaultLadderEnabled} />
      : <SpreadThresholdInputs defaultEntryBps={entry} defaultExitBps={exit} ladder={ladder}
          defaultLadderEnabled={defaultLadderEnabled} positionLimit={positionLimit} execution={execution} />}
    <OpeningAmountFields {...amounts} futuresRatio={futuresRatio}
      valueRatio={futuresRatio ? positionValueRatio : undefined} onPositionLimitChange={setPositionLimit} />
    {astroFutures ? <>{leverageFields}{exchangeFields}</> : null}
    <SingleOrderNotionalFields defaults={orderNotionals} compactLabels={astroFutures} />
    {!astroFutures ? leverageFields : null}
    {!astroFutures ? <p className="strategy-form-note">{futuresRatio
      ? t("比值策略金额按较大腿原币种名义值；两腿可为不同 USD 稳定币，比值按实时汇率换算。开清条件按当前价格比值判断，数量参考开仓均价与成本差，每批独立按盘口和产品规则定量。")
      : t("金额为逐腿持仓额度，每批按当前信号定量；现货不加杠杆。")}</p> : null}
    {astroFutures ? <AstroCardOptionsControls defaults={execution} ratioMode transferAllowed={false}
      inlineFutures
      afterStart={<>{modeFields}<StopLossField defaults={execution} ratioMode label={t("止损")} /></>} /> : null}
    {astroFutures ? <details className="strategy-card-options"><summary>{t("高级设置")}</summary>
      <div className="strategy-card-options__body"><SlippageControl defaultTicks={slippage} />{executionControls}
        {positionValueRatio !== "1" ? <small className="strategy-form-note">{t("已有持仓比例（A/B）：")}{positionValueRatio}{t("，保存时保留。")}</small> : null}
      </div>
    </details> : <>
      <SlippageControl defaultTicks={slippage} />{executionControls}
      <AstroCardOptionsControls defaults={execution} ratioMode={futuresRatio} transferAllowed={type === "FF"} />
    </>}
    <StrategyExecutionRuleDetails futuresRatio={futuresRatio} />
  </>;
}

function StopLossField({ defaults, ratioMode, label = t("止损阈值") }: {
  defaults?: HedgingRecord["execution"];
  ratioMode: boolean;
  label?: string;
}) {
  return <label className="strategy-form-row">
    <span className="strategy-form-row__label">{label}</span>
    <span className="strategy-form-row__control"><UnitField unit={ratioMode ? "A/B" : "%"}>
      <Input name="stop_loss" type="number" min={ratioMode ? "0.00000001" : "-10"} max={ratioMode ? undefined : "10"} step="any"
        defaultValue={defaults?.stop_loss == null ? "" : ratioMode ? defaults.stop_loss : spreadValueForDisplay(String(defaults.stop_loss), "percent")} placeholder={t("留空禁用")} />
    </UnitField></span>
  </label>;
}

function StrategyExecutionControls({ defaults, allowAbFirst, ratioMode, inlineFutures = false }: {
  defaults?: HedgingRecord["execution"];
  allowAbFirst: boolean;
  ratioMode: boolean;
  inlineFutures?: boolean;
}) {
  return (
    <div className="strategy-execution-controls">
      <div className="strategy-control-grid">
        {!inlineFutures ? <><label className="strategy-form-row strategy-control-toggle">
          <span className="strategy-form-row__label">{t("满仓后")}</span>
          <span className="strategy-form-row__control"><span className="strategy-checkbox-line">
            <input type="checkbox" name="full_to_disable_open" defaultChecked={defaults?.full_to_disable_open ?? false} />{t("达到仓位限额后禁止开仓（仅普通价差策略）")}
          </span></span>
        </label>
        <StopLossField defaults={defaults} ratioMode={ratioMode} /></> : defaults?.full_to_disable_open ? <input type="hidden" name="full_to_disable_open" value="true" /> : null}
        {allowAbFirst ? <label className="strategy-form-row">
          <span className="strategy-form-row__label">{t("首腿偏好")}</span>
          <span className="strategy-form-row__control">
            <NativeSelect name="ab_first" defaultValue={defaults?.ab_first ?? ""}>
              <option value="">{t("自动")}</option>
              <option value="long">{t("A（多腿）")}</option>
              <option value="short">{t("B（空腿）")}</option>
            </NativeSelect>
          </span>
        </label> : <input type="hidden" name="ab_first" value="" />}
      </div>
      <div className="strategy-risk-thresholds">
        <small className="strategy-form-note">{t("风险阈值（百分比；0 表示禁用）")}</small>
        <div className="strategy-control-grid">
          {([
            ["mmr_forbid_open", t("MMR 禁止开仓")],
            ["mmr_force_reduce", t("MMR 强制减仓")],
            ["liq_forbid_open", t("爆仓距离禁止开仓")],
            ["liq_force_reduce", t("爆仓距离强制减仓")],
          ] as const).map(([name, label]) => <label className="strategy-form-row" key={name}>
            <span className="strategy-form-row__label">{label}</span>
            <span className="strategy-form-row__control"><UnitField unit="%">
              <Input name={name} type="number" min="0" max="100" step="any"
                defaultValue={defaults?.[name] ?? "0"} />
            </UnitField></span>
          </label>)}
        </div>
      </div>
    </div>
  );
}

function AstroCardOptionsControls({ defaults, ratioMode, transferAllowed, inlineFutures = false, afterStart }: {
  defaults?: HedgingRecord["execution"];
  ratioMode: boolean;
  transferAllowed: boolean;
  inlineFutures?: boolean;
  afterStart?: ReactNode;
}) {
  const options = defaults?.card_options ?? DEFAULT_ASTRO_CARD_OPTIONS;
  const adjustmentDefaults = options.adjustment;
  const [adjustmentEnabled, setAdjustmentEnabled] = useState(Boolean(adjustmentDefaults));
  const [adjustmentUnit, setAdjustmentUnit] = useState<SpreadInputUnit>("percent");
  const [entryValue, setEntryValue] = useState(() => {
    const value = String(adjustmentDefaults?.entry ?? "");
    return ratioMode ? value : spreadValueForDisplay(value, "percent");
  });
  const [exitValue, setExitValue] = useState(() => {
    const value = String(adjustmentDefaults?.exit ?? "");
    return ratioMode ? value : spreadValueForDisplay(value, "percent");
  });
  useEffect(() => {
    const entry = String(adjustmentDefaults?.entry ?? "");
    const exit = String(adjustmentDefaults?.exit ?? "");
    setEntryValue(ratioMode ? entry : spreadValueForDisplay(entry, "percent"));
    setExitValue(ratioMode ? exit : spreadValueForDisplay(exit, "percent"));
    setAdjustmentUnit("percent");
  }, [ratioMode, adjustmentDefaults?.entry, adjustmentDefaults?.exit]);
  const entryCanonical = ratioMode ? entryValue : spreadValueToBps(entryValue, adjustmentUnit);
  const exitCanonical = ratioMode ? exitValue : spreadValueToBps(exitValue, adjustmentUnit);
  const changeAdjustmentUnit = (nextUnit: SpreadInputUnit) => {
    if (ratioMode) return;
    setEntryValue(spreadValueForDisplay(entryCanonical, nextUnit));
    setExitValue(spreadValueForDisplay(exitCanonical, nextUnit));
    setAdjustmentUnit(nextUnit);
  };
  const adjustment = adjustmentEnabled ? adjustmentDefaults : null;
  const Container = inlineFutures ? "div" : "details";
  const Advanced = inlineFutures ? "details" : "div";
  const riseToggle = <label className="strategy-checkbox-line">
    <input type="checkbox" name="price_alert_only_rise" defaultChecked={options.price_alert_only_rise} />{inlineFutures ? t("仅上涨") : t("只提醒上涨")}
  </label>;
  const advancedControls = (
        <Advanced className="strategy-card-options__advanced">
        {inlineFutures ? <summary>{t("定时调仓与交易所选项")}</summary> : null}
        <label className="strategy-form-row strategy-control-toggle">
          <span className="strategy-form-row__label">{t("定时调仓")}</span>
          <span className="strategy-form-row__control"><span className="strategy-checkbox-line">
            <input type="checkbox" name="adjustment_enabled" checked={adjustmentEnabled} onChange={(event) => setAdjustmentEnabled(event.target.checked)} />{t("启用一次性调仓")}
          </span></span>
        </label>
        <div className="strategy-card-options__adjustment" hidden={!adjustmentEnabled}>
          <StrategyFormRow label={t("调仓时间")}>
            <Input name="adjustment_at_local" type="datetime-local" defaultValue={datetimeLocalValue(adjustment?.at_ms)} disabled={!adjustmentEnabled} />
          </StrategyFormRow>
          <div className="strategy-control-grid">
            <StrategyFormRow label={t("调仓开仓")}>
              <UnitField unit={ratioMode ? "A/B" : adjustmentUnit === "bps" ? "bps" : "%"}>
                <Input aria-label={t("调仓开仓阈值")} type="number" step="any" value={entryValue} disabled={!adjustmentEnabled}
                  onChange={(event) => setEntryValue(event.target.value)} />
              </UnitField>
            </StrategyFormRow>
            <StrategyFormRow label={t("调仓平仓")}>
              <UnitField unit={ratioMode ? "A/B" : adjustmentUnit === "bps" ? "bps" : "%"}>
                <Input aria-label={t("调仓平仓阈值")} type="number" step="any" value={exitValue} disabled={!adjustmentEnabled}
                  onChange={(event) => setExitValue(event.target.value)} />
              </UnitField>
            </StrategyFormRow>
          </div>
          {!ratioMode ? <div className="spread-unit-control">
            <span>{t("调仓阈值单位")}</span>
            <Segmented aria-label={t("调仓阈值单位")} size="small" value={adjustmentUnit}
              options={[{ label: t("百分比 (%)"), value: "percent" }, { label: "bps", value: "bps" }]}
              onChange={(value) => changeAdjustmentUnit(value as SpreadInputUnit)} />
            <small className="spread-value-equivalent">{spreadEquivalent(entryCanonical)} / {spreadEquivalent(exitCanonical)}</small>
          </div> : <small className="strategy-form-note">{t("比值策略直接保存原始 A/B 比值。")}</small>}
          <input type="hidden" name="adjustment_entry" value={entryCanonical} />
          <input type="hidden" name="adjustment_exit" value={exitCanonical} />
          <input type="hidden" name="adjustment_done" value={String(adjustmentDefaults?.done ?? false)} />
          <div className="strategy-control-grid">
            <StrategyFormRow label={t("调仓最小金额")}>
              <UnitField unit={t("计价币")}><Input name="adjustment_min_order_notional" type="number" min="0" step="any" defaultValue={adjustment?.min_order_notional ?? ""} disabled={!adjustmentEnabled} /></UnitField>
            </StrategyFormRow>
            <StrategyFormRow label={t("调仓最大金额")}>
              <UnitField unit={t("计价币")}><Input name="adjustment_max_order_notional" type="number" min="0" step="any" defaultValue={adjustment?.max_order_notional ?? ""} disabled={!adjustmentEnabled} /></UnitField>
            </StrategyFormRow>
          </div>
        </div>
        {transferAllowed ? <StrategyFormRow label={t("移仓方向")}>
          <NativeSelect name="transfer" defaultValue={options.transfer ?? ""}>
            <option value="">{t("不移仓")}</option>
            <option value="short-a-to-b">{t("空 A → B")}</option>
            <option value="long-b-to-a">{t("多 B → A")}</option>
          </NativeSelect>
        </StrategyFormRow> : <input type="hidden" name="transfer" value="" />}
        <label className="strategy-form-row strategy-control-toggle">
          <span className="strategy-form-row__label">Hyperliquid</span>
          <span className="strategy-form-row__control"><span className="strategy-checkbox-line">
            <input type="checkbox" name="disable_hl_reverse_close" defaultChecked={options.disable_hl_reverse_close} />{t("禁止反向平仓")}
          </span></span>
        </label>
        </Advanced>
  );
  return (
    <Container className={`strategy-card-options${inlineFutures ? " strategy-card-options--inline" : ""}`}>
      {!inlineFutures ? <summary>{t("Astro 卡片控制")}</summary> : null}
      <div className="strategy-card-options__body">
        <StrategyFormRow label={t("开始时间")}>
          <Input name="start_time_local" type="datetime-local" defaultValue={datetimeLocalValue(options.start_time_ms)} />
        </StrategyFormRow>
        <small className="strategy-form-note">{t("留空立即生效；使用本地时间。")}</small>
        {afterStart}
        {!inlineFutures ? advancedControls : null}
        <div className="strategy-control-grid">
          <StrategyFormRow label={inlineFutures ? t("价格涨跌幅报警") : t("价格提醒")}>
            <div className={inlineFutures ? "strategy-alert-line" : undefined}>
              <UnitField unit="%"><Input name="price_alert" type="number" min="0.01" step="any" defaultValue={options.price_alert ?? ""} /></UnitField>
              {inlineFutures ? riseToggle : null}
            </div>
          </StrategyFormRow>
          {!inlineFutures ? <div className="strategy-form-row strategy-control-toggle">
            <span className="strategy-form-row__label">{t("提醒方向")}</span>
            <span className="strategy-form-row__control">{riseToggle}</span>
          </div> : null}
          <StrategyFormRow label={inlineFutures ? t("实时差价大于报警") : t("高于提醒")}>
            <UnitField unit={ratioMode ? "A/B" : "%"}><Input name="greater_price_alert" type="number" min={ratioMode ? "0.00000001" : undefined} step="any"
              defaultValue={options.greater_price_alert == null ? "" : ratioMode ? options.greater_price_alert : spreadValueForDisplay(String(options.greater_price_alert), "percent")} /></UnitField>
          </StrategyFormRow>
          <StrategyFormRow label={inlineFutures ? t("实时差价小于报警") : t("低于提醒")}>
            <UnitField unit={ratioMode ? "A/B" : "%"}><Input name="less_price_alert" type="number" min={ratioMode ? "0.00000001" : undefined} step="any"
              defaultValue={options.less_price_alert == null ? "" : ratioMode ? options.less_price_alert : spreadValueForDisplay(String(options.less_price_alert), "percent")} /></UnitField>
          </StrategyFormRow>
        </div>
        {inlineFutures ? advancedControls : null}
      </div>
    </Container>
  );
}

function SingleOrderNotionalFields({ defaults, compactLabels = false }: {
  defaults: { min_order_notional?: number | DecimalString | null; max_order_notional?: number | DecimalString | null };
  compactLabels?: boolean;
}) {
  return (
    <div className="strategy-amount-grid">
      <label className="strategy-form-row strategy-amount-row">
            <span className="strategy-form-row__label"><Req />{compactLabels ? t("最小单笔额") : t("每腿单笔最小金额")}</span>
        <span className="strategy-form-row__control">
          <UnitField unit={t("计价币")}>
            <Input name="min_order_notional" type="number" min="0.00000001" step="any"
              defaultValue={defaults.min_order_notional ?? "12"} required />
          </UnitField>
        </span>
      </label>
      <label className="strategy-form-row strategy-amount-row">
            <span className="strategy-form-row__label"><Req />{compactLabels ? t("最大单笔额") : t("每腿单笔最大金额")}</span>
        <span className="strategy-form-row__control">
          <UnitField unit={t("计价币")}>
            <Input name="max_order_notional" type="number" min="0.00000001" step="any"
              defaultValue={defaults.max_order_notional ?? "100"} required />
          </UnitField>
        </span>
      </label>
      <small className="strategy-form-note">{t("每腿数量块的参考金额，不乘杠杆；成本差修正和平仓尾量可超出参考范围。")}</small>
    </div>
  );
}








function supportedFuturesPositionValueRatio(value: number): boolean {
  return Number.isFinite(value) && value >= 0.1 && value <= 10;
}

function normalizeFuturesPositionValueRatio(value: string | number | null | undefined): string {
  const text = String(value ?? "").trim();
  return supportedFuturesPositionValueRatio(Number(text)) ? text : "1";
}








function openPositionUnavailableReason(record: HedgingRecord, configured: boolean): string | null {
  if (!configured) return t("配置不完整，无法开仓");
  if (record.hedging.status !== "running") return t("请先运行策略");
  if (record.execution.disable_open) return t("卡片已设置禁止开仓");
  return null;
}

function closePositionUnavailableReason(_record: HedgingRecord): string | null {
  // Closing also cancels orders and resets the card, including an already-flat card.
  return null;
}




function bpsPercent(value: string | number | null | undefined): string {
  const numeric = Number(value);
  return value != null && Number.isFinite(numeric) ? percent(numeric / 10_000) : t("暂无");
}

function targetNotional(record: HedgingRecord): number | null {
  const longPrice = finiteMetric(record, 1);
  const shortPrice = finiteMetric(record, 2);
  const quantity = Number(record.hedging.quantity);
  const scale = Number(record.hedging.scale);
  if (longPrice == null || shortPrice == null || !Number.isFinite(quantity) || !Number.isFinite(scale)) return null;
  return Math.abs(quantity) * longPrice + Math.abs(quantity * scale) * shortPrice;
}



function futuresRatioMigrationNotice(record: HedgingRecord): string | null {
  if (record.hedging.strategy !== SPOT_RATIO_POSITION_STRATEGY_ID) return null;
  const raw = record.hedging.params[3];
  const value = raw == null ? 1 : Number(raw);
  if (value === 1) return null;
  return t("此 SR 策略的持仓价值比例 {0} 无效，必须固定为 1。请编辑策略后再启用。", [raw ?? t("缺失")]);
}

const ENTRY_SPREAD_HELP = t("开仓价差（%）= 2 × (B 买一 − A 卖一) ÷ (A 卖一 + B 买一) × 100：买入 A 时取 A 卖一，卖出 B 时取 B 买一。");
const EXIT_SPREAD_HELP = t("平仓价差（%）= 2 × (B 卖一 − A 买一) ÷ (A 买一 + B 卖一) × 100：卖出 A 时取 A 买一，买回 B 时取 B 卖一。");
const SPREAD_UNIT_HELP = t("页面默认使用百分比，也可切换为 bps；1% = 100 bps，0.8% = 80 bps。提交时统一换算为服务端的 bps。");
const CYCLE_HELP = t("当前开仓价差严格大于开仓阈值时开始分批开仓；当前平仓价差严格小于平仓阈值时开始分批平仓。开仓和平仓阈值均可为正数、0 或负数，平仓阈值须小于开仓阈值。");

function SpreadRuleHelp({ futuresRatio = false, astroFutures = false }: { futuresRatio?: boolean; astroFutures?: boolean } = {}) {
  return (
    <Popover
      title={futuresRatio ? t("比值策略开清条件说明") : t("价差规则说明")}
      placement="bottom"
      trigger={["hover", "focus", "click"]}
      content={(
        <div className="spread-rule-help-content">
          {astroFutures ? <>
            <p>{t("回归值留空时显示 A/B 比值：当前开仓比值严格低于开仓汇率时开仓，当前清仓比值严格高于清仓汇率时清仓。")}</p>
            <p>{t("填写回归值后显示百分比，达到回归值时为 0%；开仓百分比严格高于开仓条件时开仓，清仓百分比严格低于清仓条件时清仓。")}</p>
            <p>{t("倍数同时缩放比值与回归值的显示；切换显示方式不改变已保存的原始开清阈值。")}</p>
          </> : futuresRatio ? <>
            <p>{t("开仓条件：当前开仓百分比严格大于开仓阈值。")}</p>
            <p>{t("清仓条件：当前清仓百分比严格小于清仓阈值。")}</p>
            <p>{t("百分比以回归基准 R 换算，达到基准时为 0%；未配置基准时按 1 展示。开仓均价用于成本差，每批数量独立计算。")}</p>
          </> : <>
            <p>{SPREAD_UNIT_HELP}</p>
            <p>{ENTRY_SPREAD_HELP}</p>
            <p>{EXIT_SPREAD_HELP}</p>
            <p>{CYCLE_HELP}</p>
          </>}
        </div>
      )}
    >
      <button className="spread-rule-help-trigger" type="button" aria-label={futuresRatio ? t("查看比值策略开清条件说明") : t("查看价差规则说明")}>
        <Question size={14} weight="bold" aria-hidden="true" />
      </button>
    </Popover>
  );
}





function validLeverage(value: string): boolean {
  const numeric = Number(value);
  return Number.isInteger(numeric) && numeric >= 1;
}

function validLeverageRange(value: string, limits: LeverageLimits): boolean {
  const numeric = Number(value);
  const min = Number(limits.min);
  const max = Number(limits.max);
  const step = Number(limits.step);
  if (!validLeverage(value) || ![min, max, step].every(Number.isFinite) || step <= 0 || numeric < min || numeric > max) return false;
  const steps = (numeric - min) / step;
  return Math.abs(steps - Math.round(steps)) <= 1e-8;
}

function leverageOptions(limits: LeverageLimits | null): { value: string; label: string }[] {
  if (!limits) return [];
  // Product policy offers whole multipliers only; exchange rules still constrain them.
  const options = [];
  for (let current = Math.ceil(Number(limits.min)); current <= Number(limits.max); current += 1) {
    const value = String(current);
    if (validLeverageRange(value, limits)) options.push({ value, label: `${value}×` });
  }
  return options;
}

function leverageLabel(market: string, configured: number | null | undefined, compact = false): string | null {
  if (!supportsManualLeverageMarket(market)) return null;
  return configured == null ? (compact ? t("沿用交易所") : t("杠杆未设置（沿用交易所）")) : `${compact ? "" : t("配置杠杆 ")}${number(configured)}×`;
}

function LeverageField({
  leg,
  name,
  marketType,
  value,
  onChange,
  onValidityChange,
}: {
  leg: HedgingLeg | null;
  name: string;
  marketType: AccountMarketType | null;
  value: string;
  onChange: (value: string) => void;
  onValidityChange?: (valid: boolean) => void;
}) {
  const applicable = marketType != null && supportsManualLeverage(marketType);
  const queryKey = applicable && leg ? `${leg.market}:${leg.pair}:${leg.account}` : "";
  const [limits, setLimits] = useState<LeverageLimits | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const options = useMemo(() => leverageOptions(limits), [limits]);
  useEffect(() => {
    if (!applicable || !leg) {
      setLimits(null);
      setLoading(false);
      setError(null);
      return;
    }
    const controller = new AbortController();
    setLimits(null);
    setLoading(true);
    setError(null);
    onValidityChange?.(false);
    const timer = window.setTimeout(() => {
      void getLeverageLimits(leg, controller.signal)
        .then((next) => {
          if (!controller.signal.aborted) setLimits(next);
        })
        .catch((reason: unknown) => {
          if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : t("交易所杠杆范围读取失败。"));
        })
        .finally(() => {
          if (!controller.signal.aborted) setLoading(false);
        });
    }, 0);
    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [applicable, onValidityChange, queryKey, retry]);

  const inRange = Boolean(limits && validLeverageRange(value, limits));
  useEffect(() => {
    onValidityChange?.(!applicable || Boolean(queryKey && limits && !loading && !error && inRange));
  }, [applicable, error, inRange, limits, loading, onValidityChange, queryKey]);

  if (!applicable) return null;

  const inputDisabled = !leg || loading || Boolean(error) || !limits;
  const legLabel = name === "long_leverage" ? "A" : "B";
  return (
    <div className="leverage-field" role="group" aria-label={t("{0} 腿合约杠杆", [legLabel])}>
      <span>{legLabel}  {t("合约杠杆")}</span>
      <div className="leverage-field__controls">
        <input type="hidden" name={name} value={value} />
        {limits ? <div className="leverage-field__presets" role="group" aria-label={t("{0} 腿常用杠杆", [legLabel])}>
          {[1, 2, 3, 5, 10, 20].filter((preset) => validLeverageRange(String(preset), limits)).map((preset) => (
            <button key={preset} type="button" disabled={inputDisabled}
              aria-pressed={Number(value) === preset} onClick={() => onChange(String(preset))}>
              {preset}×
            </button>
          ))}
        </div> : null}
        <Select
          className="leverage-field__select"
          value={inRange ? value : undefined}
          options={options}
          disabled={inputDisabled}
          loading={loading}
          showSearch={{ optionFilterProp: "label" }}
          placeholder={t("选择倍数")}
          status={limits && !inRange ? "error" : undefined}
          aria-invalid={limits ? !inRange : undefined}
          onChange={onChange}
          aria-label={t("{0} 腿杠杆", [legLabel])}
        />
      </div>
      {!leg ? <small>{t("选择执行账户后读取交易所范围")}</small>
        : loading ? <small>{t("正在读取交易所杠杆范围…")}</small>
          : error ? <small className="leverage-field__error">{error} <button type="button" onClick={() => setRetry((current) => current + 1)}>{t("重试")}</button></small>
            : limits ? <small className={inRange ? undefined : "leverage-field__error"}>
              
              {t("可选")} {limits.min}–{limits.max}×{inRange ? "" : t("；请选择允许的整数倍数")}
            </small>
              : null}
    </div>
  );
}




function spreadEquivalent(valueBps: string): string {
  const numeric = Number(valueBps);
  return Number.isFinite(numeric)
    ? `${number(numeric / 100, 4)}% · ${number(numeric, 4)} bps`
    : t("请输入有效数值");
}

function SlippageControl({ defaultTicks = 5 }: { defaultTicks?: number }) {
  const [custom, setCustom] = useState(defaultTicks !== 5);
  return (
    <div className="slippage-advanced-control">
      <Checkbox checked={custom} onChange={(event) => setCustom(event.target.checked)}>
        
        {t("自定义滑点")}
      </Checkbox>
      {custom ? (
        <label>
          <span>{t("滑点 tick")}</span>
          <Input name="slippage_ticks" type="number" min="0" step="1" defaultValue={defaultTicks} required />
        </label>
      ) : <input type="hidden" name="slippage_ticks" value="5" />}
      <small>{custom ? t("显式减仓 IOC 偏移") : t("显式减仓默认 5 tick")}</small>
    </div>
  );
}

function SpreadThresholdInputs({
  defaultEntryBps,
  defaultExitBps,
  ladder,
  defaultLadderEnabled,
  positionLimit,
  execution,
}: {
  defaultEntryBps: string | number;
  defaultExitBps: string | number;
  ladder?: PositionLadder | null;
  defaultLadderEnabled: boolean;
  positionLimit: string;
  execution?: HedgingRecord["execution"];
}) {
  const [unit, setUnit] = useState<SpreadInputUnit>("percent");
  const [entryValue, setEntryValue] = useState(() => spreadValueForDisplay(String(defaultEntryBps), "percent"));
  const [exitValue, setExitValue] = useState(() => spreadValueForDisplay(String(defaultExitBps), "percent"));
  const entryBps = spreadValueToBps(entryValue, unit);
  const exitBps = spreadValueToBps(exitValue, unit);
  const unitLabel = unit === "bps" ? "bps" : "%";
  const changeUnit = (nextUnit: SpreadInputUnit) => {
    setEntryValue(spreadValueForDisplay(entryBps, nextUnit));
    setExitValue(spreadValueForDisplay(exitBps, nextUnit));
    setUnit(nextUnit);
  };
  return (
    <div className="spread-threshold-inputs">
      <div className="spread-unit-control">
        <span>{t("输入单位")}</span>
        <Segmented
          aria-label={t("价差输入单位")}
          size="small"
          value={unit}
          options={[
            { label: t("百分比 (%)"), value: "percent" },
            { label: "bps", value: "bps" },
          ]}
          onChange={(value) => changeUnit(value as SpreadInputUnit)}
        />
        <SpreadRuleHelp />
      </div>
      <PositionLadderFields defaultValue={ladder} unit={unit} defaultEnabled={defaultLadderEnabled}
        positionLimit={positionLimit} baseThresholds={{ open: entryBps, close: exitBps }}
        disableOpen={execution?.disable_open} disableClose={execution?.disable_close}
        singleInputs={{ open:
          <span className="strategy-form-row__control">
          <span className="spread-step-control">
          <UnitField unit={unitLabel}>
            <Input
              aria-label={t("开仓价差（{0}）", [unitLabel])}
              type="number"
              step="any"
              value={entryValue}
              onChange={(event) => setEntryValue(event.target.value)}
              required
            />
          </UnitField>
          <button type="button" aria-label={t("减少开仓差价")} onClick={() => setEntryValue(addDecimal(entryValue, unit === "bps" ? "-1" : "-0.01"))}>−</button>
          <button type="button" aria-label={t("增加开仓差价")} onClick={() => setEntryValue(addDecimal(entryValue, unit === "bps" ? "1" : "0.01"))}>+</button>
          </span>
          <small className="spread-value-equivalent">{spreadEquivalent(entryBps)}</small>
          </span>, close:
          <span className="strategy-form-row__control">
          <span className="spread-step-control">
          <UnitField unit={unitLabel}>
            <Input
              aria-label={t("平仓价差（{0}）", [unitLabel])}
              type="number"
              step="any"
              value={exitValue}
              onChange={(event) => setExitValue(event.target.value)}
              required
            />
          </UnitField>
          <button type="button" aria-label={t("减少清仓差价")} onClick={() => setExitValue(addDecimal(exitValue, unit === "bps" ? "-1" : "-0.01"))}>−</button>
          <button type="button" aria-label={t("增加清仓差价")} onClick={() => setExitValue(addDecimal(exitValue, unit === "bps" ? "1" : "0.01"))}>+</button>
          </span>
          <small className="spread-value-equivalent">{spreadEquivalent(exitBps)}</small>
          </span> }} />
      <input type="hidden" name="entry_spread_bps" value={entryBps} />
      <input type="hidden" name="exit_spread_bps" value={exitBps} />
    </div>
  );
}

function FuturesRatioInputs({ defaults, ladder, fixedPositionValueRatio = false, positionValueRatio, execution, positionLimit, defaultLadderEnabled = false }: {
  defaults: FuturesRatioInputDefaults;
  ladder?: PositionLadder | null;
  fixedPositionValueRatio?: boolean;
  positionValueRatio: string;
  execution?: HedgingRecord["execution"];
  positionLimit: string;
  defaultLadderEnabled?: boolean;
}) {
  const astroFutures = !fixedPositionValueRatio;
  const inputId = useId();
  const [entryRatio, setEntryRatio] = useState(String(defaults.entryRatio));
  const [exitRatio, setExitRatio] = useState(String(defaults.exitRatio));
  const [regressionRatio, setRegressionRatio] = useState(String(defaults.regressionRatio ?? ""));
  const [entryPercentDraft, setEntryPercentDraft] = useState<string | null>(null);
  const [exitPercentDraft, setExitPercentDraft] = useState<string | null>(null);
  const percentMode = !astroFutures || regressionRatio.trim() !== "";
  const displayValue = (ratio: string, draft: string | null) => {
    if (draft != null) return draft;
    return ratioInputText(ratio, percentMode ? regressionRatio || "1" : "");
  };
  const updatePercent = (input: HTMLInputElement, setDraft: (value: string) => void, setRatio: (value: string) => void) => {
    const value = input.value;
    setDraft(value);
    const ratio = ratioInputRaw(value, percentMode ? regressionRatio || "1" : "");
    input.setCustomValidity(value.trim() && ratio == null
      ? percentMode ? t("百分比必须严格介于 -200 和 200 之间，回归值须大于 0") : t("汇率必须大于 0") : "");
    setRatio(ratio == null ? "" : String(ratio));
  };
  const regressionField = <label className="strategy-form-row">
    <span className="strategy-form-row__label">{astroFutures ? t("回归值（归零点）") : t("回归基准")}</span>
    <span className="strategy-form-row__control">
      <Input name={astroFutures ? "regression_value" : "regression_ratio"} aria-label={astroFutures ? t("回归值（归零点）") : t("回归基准")}
        type="number" min="0" step="any" placeholder={astroFutures ? t("不填：按比值显示") : undefined}
        value={regressionRatio}
        onChange={(event) => {
          setRegressionRatio(event.target.value);
          setEntryPercentDraft(null); setExitPercentDraft(null);
        }} />
      <small className="spread-value-equivalent">{astroFutures
        ? t("不填按比值；填写后按百分比显示，达到回归值时为 0%。")
        : t("未填写时按 1 展示；达到基准时为 0%")}</small>
    </span>
  </label>;
  const thresholdInputs = {
    open: <UnitField unit={percentMode ? "%" : "A/B"}>
      <Input id={`${inputId}-entry`} key={`entry-${percentMode}`} aria-label={percentMode ? t("开仓回归百分比") : t("开仓汇率")}
        type="number" min={percentMode ? "-200" : "0"} max={percentMode ? "200" : undefined} step="any"
        required value={displayValue(entryRatio, entryPercentDraft)}
        onChange={(event) => updatePercent(event.target, setEntryPercentDraft, setEntryRatio)} />
    </UnitField>,
    close: <UnitField unit={percentMode ? "%" : "A/B"}>
      <Input id={`${inputId}-exit`} key={`exit-${percentMode}`} aria-label={percentMode ? t("平仓回归百分比") : t("清仓汇率")}
        type="number" min={percentMode ? "-200" : "0"} max={percentMode ? "200" : undefined} step="any"
        required value={displayValue(exitRatio, exitPercentDraft)}
        onChange={(event) => updatePercent(event.target, setExitPercentDraft, setExitRatio)} />
    </UnitField>,
  };
  return (
    <div className={`spread-threshold-inputs futures-ratio-inputs${astroFutures ? " futures-ratio-inputs--astro" : ""}`}>
      {!astroFutures ? <div className="spread-unit-control">
        <span>{t("比值开清条件")}</span>
        <small>{t("A 多 / B 空；当前开仓条件 > 开仓阈值，清仓条件 < 清仓阈值")}</small>
        <SpreadRuleHelp futuresRatio />
      </div> : null}
      <div className="hedging-spread-grid">
        {astroFutures ? <>
          {regressionField}
          <input type="hidden" name="regression_ratio" value={regressionRatio} />
          <input type="hidden" name="position_value_ratio" value={positionValueRatio} />
        </> : <label className="strategy-form-row">
          <span className="strategy-form-row__label"><Req />{t("持仓价值比例")}</span>
          <span className="strategy-form-row__control">
            <UnitField unit="A/B"><span className="strategy-fixed-value">1</span></UnitField>
            <input type="hidden" name="position_value_ratio" value="1" />
            <small className="spread-value-equivalent">{t("SR 固定为 1。")}</small>
          </span>
        </label>}
        <PositionLadderFields defaultValue={ladder} futuresRatio regressionRatio={percentMode ? regressionRatio || "1" : ""}
          defaultEnabled={defaultLadderEnabled}
          positionLimit={positionLimit} baseThresholds={{ open: entryRatio, close: exitRatio }} singleInputs={thresholdInputs}
          disableOpen={execution?.disable_open} disableClose={execution?.disable_close} />
        {!astroFutures ? regressionField : null}
      </div>
      {astroFutures ? <small className="strategy-form-note">{percentMode
        ? t("当前开仓百分比 > 开仓条件时开仓；当前清仓百分比 < 清仓条件时清仓。")
        : t("当前开仓比值 < 开仓汇率时开仓；当前清仓比值 > 清仓汇率时清仓。")}</small> : null}
      <input type="hidden" name="entry_raw_ratio" value={entryRatio} />
      <input type="hidden" name="exit_raw_ratio" value={exitRatio} />
    </div>
  );
}


export function arbiternMarketId(venue: Venue, marketType: AccountMarketType): string | null {
  const key = `${venue}:${marketType}`;
  return {
    "binance:usdm_futures": "binance-futures",
    "binance:spot": "binance-spot",
    "binance:stock": "binance-stock",
    "bybit:futures": "bybit-futures",
    "bybit:spot": "bybit-spot",
    "bitget:futures": "bitget-futures",
    "bitget:spot": "bitget-spot",
    "gate:futures": "gate-futures",
    "gate:spot": "gate-spot",
    "gate:stock": "gate-stock",
    "okx:swap": "okx-futures",
    "okx:spot": "okx-spot",
    "hyperliquid:futures": "hyperliquid-futures",
    "hyperliquid:spot": "hyperliquid-spot",
    "aster:futures": "aster-futures",
    "aster:spot": "aster-spot",
    "kraken:futures": "kraken-futures",
    "kraken:spot": "kraken-spot",
    "gate:cross_ex_futures": "gate-crossex-futures",
    "gate:cross_ex_spot": "gate-crossex-spot",
    "gate_cross_ex:futures": "gate-crossex-futures",
    "gate_cross_ex:spot": "gate-crossex-spot",
  }[key] ?? null;
}


function hedgingLegLabel(marker: "A" | "B", role: "做多" | "做空", leg: HedgingLeg): string {
  return `${marker} ${t(role)} ${arbiternMarketName(leg.market)} · ${leg.pair}`;
}

function StrategyLegSummary({
  record,
}: {
  record: HedgingRecord;
}) {
  const longLeverage = leverageLabel(record.hedging.long.market, record.execution.long_leverage);
  const shortLeverage = leverageLabel(record.hedging.short.market, record.execution.short_leverage);
  return (
    <section className="strategy-leg-summary" aria-label={t("策略交易组合")}>
      <div data-leg="a">
        <span className="strategy-leg-summary__marker">A</span>
        <span className="strategy-leg-summary__identity">
          <strong>{t("计划做多 ·")} {record.hedging.long.pair}</strong>
          <small>{arbiternMarketName(record.hedging.long.market)}  {t("· 账户")} {record.hedging.long.account}{longLeverage ? ` · ${longLeverage}` : ""}</small>
        </span>
      </div>
      <div data-leg="b">
        <span className="strategy-leg-summary__marker">B</span>
        <span className="strategy-leg-summary__identity">
          <strong>{t("计划做空 ·")} {record.hedging.short.pair}</strong>
          <small>{arbiternMarketName(record.hedging.short.market)}  {t("· 账户")} {record.hedging.short.account}{shortLeverage ? ` · ${shortLeverage}` : ""}</small>
        </span>
      </div>
    </section>
  );
}

const WATCH_STATUS_LABEL: Record<OpportunityView["status"], string> = {
  live: t("实时"),
  waiting_for_market_data: t("等待行情"),
  blocked: t("行情阻塞"),
};

const WATCH_STATUS_TITLE: Record<OpportunityView["status"], string> = {
  live: t("两腿完整 BBO 均在 2 秒有效期内"),
  waiting_for_market_data: t("尚未同时收到两腿完整 BBO"),
  blocked: t("任一腿超过 2 秒未更新或 BBO 不完整；当前保留最后一次有效报价"),
};

export function WatchedOpportunityList({
  watches,
  onOpen,
}: {
  watches: OpportunityView[];
  onOpen: (id: string) => void;
}) {
  if (watches.length === 0) {
    return (
      <div className="empty-state">
        <p>{t("尚无监控组合")}</p>
        <small>{t("点击右上角“+”可从公开币对目录添加 A/B 监控，不要求先绑定交易账户。")}</small>
      </div>
    );
  }
  return (
    <div className="pair-table">
      <div className="pair-table__columns" aria-hidden="true">
        <span>{t("腿")}</span>
        <span>{t("币对 · 交易所 · 市场")}</span>
        <span>{t("可执行价")}</span>
        <span>{t("一档量")}</span>
      </div>
      <ul className="data-list pair-list">
        {watches.map((watch) => (
          <WatchedOpportunity
            key={`watch:${watch.id}`}
            watch={watch}
            onOpen={() => onOpen(watch.id)}
          />
        ))}
      </ul>
    </div>
  );
}

/// 两腿同名时只显示一次交易对；跨所同一资产用不同计价符号时并列显示两个名字。
function pairTitle(watch: OpportunityView): string {
  const a = watch.a_leg.instrument;
  const b = watch.b_leg.instrument;
  return a === b ? a : `${a} · ${b}`;
}

/// 一档量按量级选精度：稳定币深度动辄六位数，两位小数既放不下也没有判断价值；
/// 完整数值仍保留在单元格的 title 上。
function depthSizeLabel(value: string): string {
  const numeric = Number(value);
  if (!Number.isFinite(numeric)) return value;
  const magnitude = Math.abs(numeric);
  const fraction = magnitude >= 1000 ? 0 : magnitude >= 1 ? 2 : 6;
  return numeric.toLocaleString("zh-CN", { maximumFractionDigits: fraction });
}

function PairLeg({
  marker,
  leg,
  maxSize,
}: {
  marker: "A" | "B";
  leg: OpportunityView["a_leg"];
  maxSize: number;
}) {
  const size = Number(leg.size);
  const depth = maxSize > 0 && Number.isFinite(size)
    ? Math.max(0, Math.min(100, (Math.abs(size) / maxSize) * 100))
    : 0;
  return (
    <span className="pair-leg" data-side={marker.toLowerCase()}>
      <i aria-hidden="true">{marker}</i>
      <span className="pair-leg__venue" title={`${leg.instrument} · ${VENUES[leg.venue]} · ${marketLabel(leg.venue, leg.market_type)}`}>
        <b>{leg.instrument}</b>
        <em>{VENUES[leg.venue]} · {marketLabel(leg.venue, leg.market_type)}</em>
      </span>
      <span className="pair-leg__price" title={t("盘口价 {0}", [number(leg.price)])}>{number(leg.price)}</span>
      <span className="pair-leg__size" style={{ "--depth": `${depth}%` } as CSSProperties} title={t("一档量 {0}", [leg.size])}>
        <span>{depthSizeLabel(leg.size)}</span>
      </span>
    </span>
  );
}

function WatchedOpportunity({
  watch,
  onOpen,
}: {
  watch: OpportunityView;
  onOpen: () => void;
}) {
  const spreadBps = Number(watch.gross_spread_bps);
  const maxSize = Math.max(Math.abs(Number(watch.a_leg.size)) || 0, Math.abs(Number(watch.b_leg.size)) || 0);
  const directionLabel = watch.direction === "long_a_short_b" ? t("买 A / 卖 B") : t("卖 A / 买 B");
  return (
    <li className="pair-row" data-status={watch.status}>
      <button
        type="button"
        className="pair-row__open"
        aria-label={t("查看 A {0} {1} {2} 与 B {3} {4} {5} 的行情和价差曲线", [VENUES[watch.a_leg.venue], marketLabel(watch.a_leg.venue, watch.a_leg.market_type), watch.a_leg.instrument, VENUES[watch.b_leg.venue], marketLabel(watch.b_leg.venue, watch.b_leg.market_type), watch.b_leg.instrument])}
        onClick={onOpen}
      >
        <span className="pair-row__head">
          <span className="pair-row__state" data-status={watch.status} title={WATCH_STATUS_TITLE[watch.status]}>
            {WATCH_STATUS_LABEL[watch.status]}
          </span>
          <span className="pair-row__id" title={pairTitle(watch)}>
            <strong>{pairTitle(watch)}</strong>
          </span>
          {/* 毛价差属于行情，不是盈利或开仓信号；买卖方向单独展示。 */}
          <span className="pair-row__spread" title={t("两腿行情的毛价差，不含手续费，不代表开仓信号")}>
            <small>{t("价差")}</small>
            <b>{bpsPercent(Number.isFinite(spreadBps) ? spreadBps : null)}</b>
          </span>
        </span>
        <span className="pair-row__quotes">
          <span className="pair-row__quote-columns" aria-hidden="true"><span>{t("交易面")}</span><span>{t("盘口价")}</span><span>{t("一档量")}</span></span>
          <PairLeg marker="A" leg={watch.a_leg} maxSize={maxSize} />
          <PairLeg marker="B" leg={watch.b_leg} maxSize={maxSize} />
        </span>
        <span className="pair-row__foot">
          <span>{directionLabel}</span>
          <span>{t("更新")} {formatAge(watch.age_ms)}</span>
          <span className="pair-row__detail">{t("查看详情")}<CaretRight size={12} aria-hidden="true" /></span>
        </span>
      </button>
    </li>
  );
}

/// 行情新鲜度按秒展示；超过一分钟改用分钟，避免脚注里出现四位数秒。
function formatAge(ageMs: number): string {
  if (!Number.isFinite(ageMs) || ageMs < 0) return t("时间未知");
  if (ageMs < 1000) return t("刚刚");
  const seconds = ageMs / 1000;
  if (seconds < 60) return t("{0}s 前", [seconds.toFixed(1)]);
  const minutes = Math.floor(seconds / 60);
  return minutes < 60 ? t("{0} 分钟前", [minutes]) : t("{0} 小时前", [Math.floor(minutes / 60)]);
}

export function WatchedOpportunityDetail({
  watch,
  onBack,
  onCreateStrategy,
  onEdit,
  onDeleted,
}: {
  watch: OpportunityView;
  onBack: () => void;
  onCreateStrategy: () => void;
  onEdit: () => void;
  onDeleted: () => void;
}) {
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const maxSize = Math.max(
    Math.abs(Number(watch.a_leg.size)) || 0,
    Math.abs(Number(watch.b_leg.size)) || 0,
  );
  const spreadBps = Number(watch.gross_spread_bps);
  const directionLabel = watch.direction === "long_a_short_b" ? t("买 A / 卖 B") : t("卖 A / 买 B");
  return (
    <div className="watch-detail">
      <WorkspaceModalHeader
        title={pairTitle(watch)}
        subtitle={`A ${VENUES[watch.a_leg.venue]} ${marketLabel(watch.a_leg.venue, watch.a_leg.market_type)} · B ${VENUES[watch.b_leg.venue]} ${marketLabel(watch.b_leg.venue, watch.b_leg.market_type)}`}
        status={(
          <span className="watch-detail__state" data-status={watch.status} title={WATCH_STATUS_TITLE[watch.status]}>
            {WATCH_STATUS_LABEL[watch.status]}
          </span>
        )}
        onClose={onBack}
      />
      {deleteError ? <div className="opportunity-detail__delete-error" role="alert">{deleteError}</div> : null}

      {/* 报价条直接复用监控栏的腿行结构，详情和列表是同一套读法 */}
      <div className="watch-detail__quotes pair-table" data-status={watch.status}>
        <div className="watch-detail__spread">
          <span>{directionLabel}  {t("可执行价差")}</span>
          <output>{bpsPercent(Number.isFinite(spreadBps) ? spreadBps : null)}</output>
          <small>{formatAge(watch.age_ms)}</small>
        </div>
        <div className="pair-table__columns" aria-hidden="true">
          <span>{t("腿")}</span>
          <span>{t("币对 · 交易所 · 市场")}</span>
          <span>{t("可执行价")}</span>
          <span>{t("一档量")}</span>
        </div>
        <PairLeg marker="A" leg={watch.a_leg} maxSize={maxSize} />
        <PairLeg marker="B" leg={watch.b_leg} maxSize={maxSize} />
      </div>

      <div className="watch-detail__chart">
        <Suspense fallback={<div className="chart-loading">{t("正在加载行情图表...")}</div>}>
          <OpportunityCharts watch={watch} />
        </Suspense>
      </div>

      <footer className="watch-detail__foot">
        <span>{t("监控只采集公开行情；填入策略只生成草稿，不会自动创建或交易。")}</span>
        <div className="watch-detail__foot-actions">
          <Button
            className="detail-footer-action"
            type="button"
            size="sm"
            disabled={deleting}
            title={watch.status === "live" ? t("按当前建议买卖方向填入策略") : t("按最后一次有效行情的建议方向填入策略")}
            onClick={onCreateStrategy}
          >
            <ArrowRight size={14} aria-hidden="true" />{t("填入策略")}
          </Button>
          <Button
            className="detail-footer-action"
            type="button"
            variant="outline"
            size="sm"
            disabled={deleting}
            onClick={onEdit}
          >
            <PencilSimple size={14} aria-hidden="true" />{t("修改")}
          </Button>
          <Button
            className="detail-footer-action"
            type="button"
            variant="destructive"
            size="sm"
            disabled={deleting}
            aria-busy={deleting}
            onClick={() => {
              if (!window.confirm(t("删除这个监控币对？这会停止观察并从列表移除，不会产生交易。"))) return;
              setDeleting(true);
              setDeleteError(null);
              void deleteOpportunity(watch.id)
                .then(onDeleted)
                .catch((reason: unknown) => setDeleteError(message(reason, t("删除监控失败。"))))
                .finally(() => setDeleting(false));
            }}
          >
            <Trash size={14} aria-hidden="true" />{deleting ? t("正在删除…") : t("删除")}
          </Button>
        </div>
      </footer>
    </div>
  );
}

function HedgingEditor({ record, onCancel, onSaved }: {
  record: HedgingRecord;
  onCancel: () => void;
  onSaved: () => Promise<void>;
}) {
  return <HedgingComposer record={record} onClose={onCancel} onCreated={onSaved} />;
}


function positionAllocationHint(allocation: HedgingSideView["allocation"]): string | null {
  if (!allocation || ![allocation.accountQuantity, allocation.allocatedQuantity, allocation.unallocatedQuantity]
    .every((value) => typeof value === "number" && Number.isFinite(value))) return null;
  return t("账户数量 {0}；分账合计 {1}；未分配 {2}", [cardNumber(allocation.accountQuantity, 8), cardNumber(allocation.allocatedQuantity, 8), cardNumber(allocation.unallocatedQuantity, 8)]);
}

function cardPercent(value: number | null | undefined): string {
  return value == null || !Number.isFinite(value) ? "--" : percent(value).replace("%", "").replace(/^\+/, "");
}

// Reuse the risk formatter's native scales; units and missing-state explanations stay in titles.
function cardRiskNumber(text: string): string {
  return text.match(/^[+-]?[\d,.]+(?:\/\d+)?/)?.[0] ?? "--";
}


function PositionDirectionNotice({ record }: { record: HedgingRecord }) {
  if (record.hedging.status === "disabled") return null;
  const notices = [hedgingSideDisplay(record.long, "buy"), hedgingSideDisplay(record.short, "sell")];
  if (!notices.some((side) => side.notice)) return null;
  return <div className="strategy-position-notice" role="status">
    <strong>{t("持仓方向与策略不一致")}</strong>
    {notices.map((side, index) => side.notice ? <span key={index}>{index === 0 ? "A" : "B"}：{side.notice}</span> : null)}
    <small>{t("仓位指标方向见交易所标签；双向有仓时优先展示计划方向。策略未更改。")}</small>
  </div>;
}

function EpisodeHistoryButton({ count, className, onClick }: { count: number | undefined; className?: string; onClick: () => void }) {
  return <Button type="button" className={className} variant="outline" size="sm" onClick={onClick}
    title={t("累计交易轮次，包含进行中和待结算；点击查看明细")}>{t("交易轮次 ·")} {count ?? "--"}</Button>;
}

function CardHint({ as: Tag = "span", title, ...props }: HTMLAttributes<HTMLElement> & { as?: "span" | "div" | "dt" | "dd" }) {
  return <Tooltip title={title} mouseEnterDelay={0} mouseLeaveDelay={0} trigger={["hover", "focus"]}>
    <Tag {...props} data-hint={title} tabIndex={title ? 0 : undefined} />
  </Tooltip>;
}

function positionCondition(record: HedgingRecord, side: "open" | "close", fallback: string) {
  const steps = record.hedging.positionLadder?.[side];
  if (!steps?.length) return fallback;
  const ratio = isFuturesRatioPosition(record);
  const conditions = steps.map((step) => `${ratio ? ratioWithRegression(record, Number(step.threshold)) : spreadValueForDisplay(step.threshold, "percent") + "%"} → ${step.target_notional}`).join("；");
  return <CardHint title={t("{0}阈值 → 目标仓位金额（{1}计价币）：{2}", [side === "open" ? t("开仓") : t("清仓"), ratio ? t("较大腿") : t("逐腿"), conditions])}>{t("阶梯")} {steps.length}  {t("档")}</CardHint>;
}

function StrategyRow({ record, pinned, busy, onPin, onOpen, onEdit, onCopy, onRemove, onOpenPosition, onClosePosition, onViewEpisodes, onStatusChange }: {
  record: HedgingRecord;
  pinned: boolean;
  busy: boolean;
  onPin: () => void;
  onOpen: () => void;
  onEdit: () => void;
  onCopy: () => void;
  onRemove: () => void;
  onOpenPosition: () => void;
  onClosePosition: () => void;
  onViewEpisodes: () => void;
  onStatusChange: (status: HedgingStatus) => void;
}) {
  const status = record.hedging.status;
  const pairLabel = hedgingCoinLabel(record);
  const closeUnavailable = closePositionUnavailableReason(record);
  const mode = tradingMode(record.execution.mode);
  const diagnostic = executionDiagnosticMessage(record);
  const marketUnavailable = hasUnavailableMarketData(record);
  const migrationNotice = futuresRatioMigrationNotice(record);
  const ratioMode = isFuturesRatioPosition(record);
  const configured = isPositionCycleStrategy(record) && hasPositionSettings(record)
    && (!ratioMode || hasFuturesRatioSettings(record));
  const openUnavailable = openPositionUnavailableReason(record, configured);
  const type = strategyTypeFromMarkets(record.hedging.long.market, record.hedging.short.market, record.hedging.strategy);
  const legs = [hedgingSideDisplay(record.long, "buy"), hedgingSideDisplay(record.short, "sell")];
  const positions = legs.map((side) => side.position);
  const combinedPnl = nullableTotal(positions.map((position) => position?.quantity === 0 ? 0 : position?.unrealizedPnl ?? null));
  const quote = positionAmountQuoteUnit(record.long.pair?.quote, record.short.pair?.quote) ?? NOTIONAL_UNIT_LABEL;
  const episode = record.latest_episode;
  const roundProfit = episode?.status === "open" && episode.accounting
    && positionAmountQuoteUnit(record.long.pair?.quote, record.short.pair?.quote)
    ? episodeNetProfit(episode.accounting, combinedPnl) : null;
  const hasFunding = legs.map((side) => supportsManualLeverageMarket(side.leg.market)
    && (side.pair?.capabilities.settlesFunding ?? true));
  // 列表已有 1s 刷新；倒计时随同一批快照重绘，不为每张卡片新建定时器或 REST。
  const now = Date.now();
  const pairMetric = (first: number, format: (value: number | null) => string) =>
    `${format(finiteMetric(record, first))} / ${format(finiteMetric(record, first + 1))}`;
  const spread = (value: number | null | undefined) => value == null || !Number.isFinite(value) ? "--" : `${(value / 100).toFixed(2)}%`;
  const regressionRatio = ratioMode ? futuresRatioSetting(record, 4) : null;
  const rawRatio = type === "FR" && regressionRatio == null;
  const ratioUnit = rawRatio ? t("比值") : t("百分比");
  const ratioCondition = <>{positionCondition(record, "open", ratioMode
    ? ratioWithRegression(record, futuresRatioSetting(record, 1)) : spread(strategySpreadBps(record, 1)))} / {positionCondition(record, "close", ratioMode
    ? ratioWithRegression(record, futuresRatioSetting(record, 2)) : spread(strategySpreadBps(record, 2)))}</>;
  const ratioCurrentOpen = currentOpenCloseValue(record, "open");
  const ratioCurrentClose = currentOpenCloseValue(record, "close");
  const ratioActual = ratioMode
    ? `${ratioWithRegression(record, episodeRatio(record, "open"))} / ${ratioWithRegression(record, episodeRatio(record, "close"))}`
    : `${spread(episode?.open_spread_bps)} / ${spread(episode?.close_spread_bps)}`;
  const fundingInterval = (index: number) => {
    const interval = finiteMetric(record, 8 + index);
    return cardNumber(hasFunding[index] && interval != null && interval > 0 ? interval / 3_600_000 : null, 2);
  };
  const fundingRates = hasFunding.map((supported, index) => supported ? finiteMetric(record, 6 + index) : null);
  const fundingDelta = fundingRates[0] != null && fundingRates[1] != null
    && finiteMetric(record, 8) != null && finiteMetric(record, 8)! > 0
    && finiteMetric(record, 8) === finiteMetric(record, 9)
    ? fundingRates[1] - fundingRates[0] : null;
  const fundingBounds = legs.map((_, index) => t("{0} 费率下限/上限：{1}", [index === 0 ? "A" : "B", hasFunding[index]
    ? `${percent(finiteMetric(record, 14 + index))} / ${percent(finiteMetric(record, 12 + index))}` : t("不适用")]));
  const allocationHelp = legs.map((side, index) => {
    const hint = positionAllocationHint(side.allocation);
    return hint ? `${index === 0 ? "A" : "B"}：${hint}` : null;
  }).filter((value): value is string => value !== null).join("；");
  const pnl = (value: number | null | undefined) => <span data-profit={value == null ? undefined : value < 0 ? "loss" : value > 0 ? "gain" : undefined}>{cardNumber(value)}</span>;
  const riskValues = (kinds: RiskMetricView["kind"][]) => legs.map((side, index) => {
    const metric = side.risk?.positionMetrics.find((item) => kinds.includes(item.kind));
    const display = supportsManualLeverageMarket(side.leg.market) ? positionRiskText(side.risk, metric, kinds[0]) : t("不适用");
    const text = kinds[0].startsWith("adl_") && display.endsWith("%") ? display : cardRiskNumber(display);
    return <CardHint key={index} title={`${display}；${positionRiskTitle(side.risk, metric, kinds[0])}`}>{index > 0 ? " / " : ""}{text}</CardHint>;
  });

  return (
    <article className="strat-row strategy-card" data-hedging-id={record.hedging.id}
      data-status={status} data-pinned={pinned || undefined} aria-label={pairLabel}>
      <header className="strategy-card__head">
        <span className="strategy-card__status" data-status={status}>
          <Switch className="strategy-card__toggle" size="small" aria-label={t("策略启用")}
            checked={status !== "disabled"} disabled={busy || !hasPositionSettings(record)}
            title={!hasPositionSettings(record) ? t("请先编辑并补齐仓位限额") : status === "disabled" ? t("启用策略，按当前配置自动交易") : t("停用策略，保留已有仓位")}
            onChange={(checked) => onStatusChange(checked ? "running" : "disabled")} />
          {status === "running" ? t("已启用") : status === "disabled" ? t("已暂停") : statusLabel(status)}
        </span>
        <button className="strategy-card__name" type="button" aria-label={t("查看策略详情")} title={pairLabel} onClick={onOpen}>
          {type ? <span className="strategy-card__type-marker" data-type={type} title={STRATEGY_TYPES.find((item) => item.value === type)?.label} /> : null}
          {mode !== "standard" ? <span className="strategy-card__type" title={TRADING_MODES[mode].description}>{TRADING_MODES[mode].label}</span> : null}
          <strong>{pairLabel}</strong>
        </button>
        <div className="strategy-card__tools">
          <button type="button" aria-label={pinned ? t("取消置顶") : t("置顶策略")} title={pinned ? t("取消置顶") : t("置顶（仅此浏览器）")} aria-pressed={pinned} onClick={onPin}><PushPin size={13} weight={pinned ? "fill" : "regular"} /></button>
          <button type="button" aria-label={t("编辑策略")} title={t("编辑策略")} disabled={busy || !isPositionCycleStrategy(record)} onClick={onEdit}><PencilSimple size={13} /></button>
          <button type="button" aria-label={t("复制策略")} title={t("复制策略")} disabled={busy || !isPositionCycleStrategy(record)} onClick={onCopy}><Copy size={13} /></button>
          <button type="button" aria-label={t("删除策略")} title={t("删除策略")} disabled={busy} onClick={onRemove}><Trash size={13} /></button>
          <Popover trigger="click" placement="bottomRight" title={t("卡片数据与操作")} content={<div className="strategy-card__help">
            <div className="strategy-card__metrics strategy-card__extra" aria-label={t("额外指标")}>
              <dl className="strategy-card__metric-group">
                <CardHint as="div" data-field="combined-pnl" title={t("两腿当前持仓估算浮盈相加，单位 {0}；A {1} / B {2}；不含已实现损益、手续费和资金费", [quote, cardNumber(positions[0]?.unrealizedPnl), cardNumber(positions[1]?.unrealizedPnl)])}><dt>{t("总盈亏")} <small>{quote}  {t("· 未含费用")}</small></dt><dd>{pnl(combinedPnl)}</dd></CardHint>
                <div><dt>{t("强平价格")}</dt><dd>{riskValues(["liquidation_price"])}</dd></div>
                <div><dt>{t("强平距离")}<small>（%）</small></dt><dd>{legs.map((side, index) => { const display = supportsManualLeverageMarket(side.leg.market) ? positionRiskText(side.risk, side.risk?.liquidationDistance, "liquidation_distance") : t("不适用"); return <CardHint key={index} title={`${display}；${positionRiskTitle(side.risk, side.risk?.liquidationDistance, "liquidation_distance")}`}>{index > 0 ? " / " : ""}{cardRiskNumber(display)}</CardHint>; })}</dd></div>
                <div><dt>{t("账户风险率")}<small>（%）</small></dt><dd>{legs.map((side, index) => { const account = accountRiskDisplay(side.risk); return <CardHint key={index} title={`${account.text}；${account.title}`}>{index > 0 ? " / " : ""}{cardRiskNumber(account.text)}</CardHint>; })}</dd></div>
                <div><dt>{t("杠杆")}<small>{t("（倍）")}</small></dt><dd>{legs.map((side, index) => <CardHint key={index} title={leverageLabel(side.leg.market, index === 0 ? record.execution.long_leverage : record.execution.short_leverage, true) ?? t("现货不适用")}>{index > 0 ? " / " : ""}{supportsManualLeverageMarket(side.leg.market) ? cardNumber(index === 0 ? record.execution.long_leverage : record.execution.short_leverage) : "--"}</CardHint>)}</dd></div>
              </dl>
            </div>
            <p>{t("交易面：A 买入")} {arbiternMarketName(record.hedging.long.market)} · {record.hedging.long.pair}{t("；B 卖出")} {arbiternMarketName(record.hedging.short.market)} · {record.hedging.short.pair}。</p>
            <p>{t("数值顺序为 A / B，实际方向见交易所标签提示。仓位数量和均价来自本卡片按订单身份累计的仓位；账户真实仓位用于可交易量约束和风险参考，不用于替换本卡片持仓。保证金、杠杆和账户风险仍按账户共享。")}{allocationHelp ? t("分账：{0}。", [allocationHelp]) : ""}{ratioMode ? t("比值策略仓位限额按较大腿 {0} 计；数量参考开仓均价与成本差，每批按实时盘口与交易所限制独立定量。", [quote]) : t("仓位限额按逐腿 {0} 计，杠杆不放大金额；下单金额按实时盘口与交易所限制自动定量。", [quote])}</p>
            <p>{t("开清条件与当前值使用")}{ratioUnit}{t("；两腿数据按 A / B 顺序展示，带下划线的数值可悬停查看说明及费率上下限，尚未收到及不适用均显示 --，具体原因见数值提示。仓位价值优先使用最新收到的成交价，成本回退在提示中注明。“合计盈余”是两腿显示仓位的估算浮盈按正负号相加，不对空腿再次取反；不含已实现损益、手续费和资金费，也不是交易所保证金占用。")}</p>
            <p>{type === "FR" ? t("期汇回归值留空时显示比值，填写后显示回归百分比；倍数同时缩放比值和回归值。当前值来自两腿 BBO，实开实清来自最近一轮成交均价。") : ratioMode ? t("比值策略当前值、开清条件与实开实清统一显示回归百分比；未设置回归基准时按 1 展示。当前值来自两腿 BBO，实开实清来自最近一轮成交均价。") : t("开仓价差用于买入 A、卖出 B；平仓价差用于卖出 A、买回 B，单位均为百分比。实开实清是最近一轮 Episode 两腿成交均价的价差；结算前暂计在数值提示中说明，仍可能更新。")}</p>
            <p>{fundingBounds.join("；")}{t("。不同周期的费率不直接相减。")}</p>
            <p>{t("持仓 MMR 为交易所维持保证金率；账户风险率另行展示，悬停可查看口径、来源和观测时间。ADL 按原生等级占满档的比例或原生排位显示百分比，悬停可查看原始值；不是爆仓概率。强平距离按标记价计算，不使用成交价；过期或缺失数据不表示安全。普通现货不适用合约风险字段。")}</p>
            <p>{legs.map((side, index) => { const amount = side.risk?.positionMetrics.find((metric) => metric.kind === "maintenance_margin_amount"); return t("{0} 持仓维持保证金：{1}", [index === 0 ? "A" : "B", riskText(amount)]); }).join("；")}。</p>
            <EpisodeHistoryButton count={record.episode_count} onClick={onViewEpisodes} />
            <p>{t("手动开仓命令尚未接入；平仓命令按当前目标和只减仓状态提交，提交成功不表示已经成交。")}</p>
          </div>}>
            <button type="button" aria-label={t("卡片数据说明")} title={t("卡片数据说明")}><DotsThree size={16} /></button>
          </Popover>
        </div>
      </header>
      {migrationNotice ? <div className="strategy-migration-notice" role="status">{migrationNotice}</div> : null}
      {diagnostic ? <div className="strategy-card__diagnostic strat-row__diagnostic" role="status" title={diagnostic}>{diagnostic}</div> : null}
      <PositionDirectionNotice record={record} />
      <div className="strategy-card__body" onClick={(event) => { if (!(event.target as Element).closest("button")) onOpen(); }}>
        <div className="strategy-card__markets">
          <span className="strategy-card__market-label">{t("交易所:")}</span>
          <span className="strategy-card__venues" aria-label={t("实际持仓：A {0} / B {1}", [legs[0].directionLabel, legs[1].directionLabel])}>{legs.map((side, index) => <span key={index} title={t("计划{0} · 实际{1} · {2} · {3}", [index === 0 ? t("买入") : t("卖出"), side.directionLabel, arbiternMarketName(side.leg.market), side.leg.pair])}>
            {arbiternMarketName(side.leg.market).split(" · ")[0].toLowerCase()}
          </span>)}</span>
        </div>
        <div className="strategy-card__metrics" data-market-unavailable={marketUnavailable || undefined} role="group" aria-label={t("策略只读指标")}>
          <dl className="strategy-card__metric-group">
            <div data-field="current-open-close"><dt>{t("实时开清")}</dt>
              <dd aria-label={ratioMode ? t("当前开平{0}", [ratioUnit]) : t("当前开平价差")}>
                <CardHint data-field={ratioMode ? "open-ratio" : "open-spread"} aria-label={ratioMode ? t("当前开仓{0}", [ratioUnit]) : t("开仓价差")} title={ratioMode ? t("当前 BBO 开仓{0}", [ratioUnit]) : t("开仓价差（%）：买入 A、卖出 B")}>{ratioCurrentOpen}</CardHint>
                <span aria-hidden="true"> / </span>
                <CardHint data-field={ratioMode ? "close-ratio" : "close-spread"} aria-label={ratioMode ? t("当前平仓{0}", [ratioUnit]) : t("平仓价差")} title={ratioMode ? t("当前 BBO 清仓{0}", [ratioUnit]) : t("平仓价差（%）：卖出 A、买回 B")}>{ratioCurrentClose}</CardHint>
              </dd>
            </div>
            <div data-field="position-notional"><dt>{t("仓位价值(")}{quote === "USDT" ? "U" : quote})</dt><dd>{positions.map((position, index) => <CardHint key={index} title={position?.valuationSource === "entry" && position.quantity !== 0 ? t("成本：按开仓均价回退估值") : position?.valuationSource === "mark" ? t("无最新成交价，按标记价估值") : position?.valuationSource === "bid" ? t("按买一价（平多可成交价）估值") : position?.valuationSource === "ask" ? t("按卖一价（平空可成交价）估值") : t("无盘口，按有效最新成交价估值；缺失不补零")}>
              {index > 0 ? " / " : ""}{position?.valuationSource != null || position?.quantity === 0 ? cardNumber(position?.notional, 2) : "--"}
            </CardHint>)}{hasActualPosition(record) ? <CardHint className="strategy-card__round-profit" data-field="round-profit" aria-label={t("本轮净利润")} title={t("本轮暂计净利润（{0}）：已实现盈亏 + 当前持仓浮盈 + 手续费与资金费净额，支出扣除、收入计入；缺少本轮账目、浮盈或统一计价币时显示 --，随成交和对账更新。", [quote])}>{pnl(roundProfit)}</CardHint> : null}</dd></div>
            <div><dt>{t("开清条件")}</dt><dd><CardHint title={record.hedging.positionLadder ? undefined : rawRatio ? t("当前开仓比值 < 开仓汇率；当前清仓比值 > 清仓汇率") : ratioMode ? t("当前开仓百分比 > 开仓阈值；当前清仓百分比 < 清仓阈值") : isSpreadThresholdPosition(record) ? t("当前开仓价差 > 开仓阈值；当前平仓价差 < 平仓阈值") : t("自定义公式，无内置开平仓阈值")}>{isPositionCycleStrategy(record) ? ratioCondition : "--"}</CardHint>{ratioMode && !rawRatio ? <CardHint className="strategy-card__regression" title={type === "FR" ? t("回归值（归零点）") : t("回归基准 R")}>{regressionForDisplay(record)}</CardHint> : null}</dd></div>
            {hasActualPosition(record) ? <div><dt>{t("实开实清")}</dt><CardHint as="dd" title={rawRatio ? t("最近一轮两腿成交均价的比值，按显示倍数换算") : ratioMode ? t("最近一轮两腿成交均价按回归值换算的百分比") : t("最近一轮两腿成交均价价差；{0}", [episode && episode.status !== "closed" ? t("结算前暂计，最终以成交结算为准") : t("已结算或暂无匹配成交")])}>{ratioMode ? ratioActual : `${spread(episode?.open_spread_bps)} / ${spread(episode?.close_spread_bps)}`}</CardHint></div> : null}
            <div><dt>{t("开仓均价")}</dt><dd>{positions.map((position, index) => <CardHint key={index} title={t("价格变化：{0}", [percent(position?.priceChangeRate)])}>{index > 0 ? " / " : ""}{cardNumber(position?.entryPrice, 8)}</CardHint>)}</dd></div>
            <div data-field="position-quantities">
                <dt>{t("仓位数量")}</dt>
                <dd>{positions.map((position, index) => <Fragment key={index}>
                  {index > 0 ? " / " : ""}<CardHint data-field={index === 0 ? "long-quantity" : "short-quantity"} title={[`${index === 0 ? "A" : "B"} · ${legs[index].directionLabel} · ${legs[index].pair?.base ?? ""}`, positionAllocationHint(legs[index].allocation)].filter(Boolean).join("；")}><span>{cardNumber(position?.quantity, 8)}</span></CardHint>
                </Fragment>)}</dd>
              </div>
            <div><CardHint as="dt" title={ratioMode ? t("按较大腿计价币的仓位限额") : t("逐腿仓位限额")}>{t("仓位限额(")}{quote === "USDT" ? "U" : quote})</CardHint><dd><CardHint title={ratioMode ? t("按较大腿计价币的仓位限额") : t("逐腿仓位限额")}>{cardNumber(record.execution.max_position_notional, 2)}</CardHint><button type="button" aria-label={t("修改仓位限额")} title={t("编辑仓位限额")} disabled={busy || !isPositionCycleStrategy(record)} onClick={onEdit}><PencilSimple size={12} /></button></dd></div>
            <CardHint as="div" title={t("每腿参考金额；实际按盘口、成本差和交易规则定量")}><dt>{t("下单范围")}</dt><dd>{cardNumber(record.execution.min_order_notional ?? 12, 2)}–{cardNumber(record.execution.max_order_notional ?? 100, 2)}</dd></CardHint>
          </dl>
          <dl className="strategy-card__metric-group">
            <CardHint as="div" title={t("溢价指数（Premium Index），不是标的指数价格；展示最新收到值，尚未收到时不补零")}><dt>{t("实时指数")}</dt><dd>{pairMetric(4, cardPercent)}</dd></CardHint>
          </dl>
          <dl className="strategy-card__metric-group" aria-label={t("两腿资金费率与结算")}>
            <div><dt>{t("实时费率")}</dt><dd>{hasFunding.map((supported, index) => <Fragment key={index}>{index > 0 ? " / " : ""}<CardHint data-field={`funding-${index}`} title={supported ? finiteMetric(record, 12 + index) != null || finiteMetric(record, 14 + index) != null ? fundingBounds[index] : undefined : t("普通现货不适用资金费率")}>{fundingRates[index] == null ? "--" : percent(fundingRates[index])}</CardHint></Fragment>)}</dd></div>
            <div><dt>{t("结算周期")}</dt><dd>{hasFunding.map((supported, index) => <Fragment key={index}>{index > 0 ? " / " : ""}<CardHint title={supported ? t("资金费结算周期（小时）") : t("普通现货不适用资金结算")}>{supported ? `${fundingInterval(index)}h` : "--"}</CardHint></Fragment>)}</dd></div>
            <div><dt>{t("费率结算")}</dt><dd>{hasFunding.map((supported, index) => <Fragment key={index}>{index > 0 ? " / " : ""}<CardHint title={supported ? t("距下次结算的时:分:秒；缺失或已到期显示 --") : t("普通现货不适用资金结算")}>{supported ? fundingCountdown(finiteMetric(record, 10 + index), now) : "--"}</CardHint></Fragment>)}</dd></div>
          </dl>
          {fundingDelta != null ? <div className="strategy-card__funding-delta" data-profit={fundingDelta < 0 ? "loss" : fundingDelta > 0 ? "gain" : undefined}>{t("费差（B−A）：")}<CardHint title={t("相同结算周期的 B−A 资金费率差")}>{percent(fundingDelta)}</CardHint></div> : null}
          <dl className="strategy-card__metric-group strategy-card__risk">
            <div><CardHint as="dt" title={t("持仓维持保证金率，不是账户风险率，也不是维持保证金金额")}>{t("实时MMR")}<small>（%）</small></CardHint><dd>{riskValues(["maintenance_margin_rate"])}</dd></div>
            <div><dt>ADL</dt><dd>{riskValues(["adl_rank0_to4", "adl_rank1_to5", "adl_fraction"])}</dd></div>
          </dl>
        </div>
      </div>
      <footer className="strategy-card__footer">
        {!configured ? <small className="strategy-card__unavailable">{isPositionCycleStrategy(record) ? t("配置不完整 · 不执行") : t("自定义公式策略")}</small> : null}
        <div className="strategy-card__actions">
          <Button type="button" aria-label={t("一键开仓")} variant="outline" size="sm" title={openUnavailable ?? t("按点击时盘口以下单范围最小金额开一批，仍受最大仓位、余额和风控限制")} disabled={busy || openUnavailable !== null} onClick={onOpenPosition}><span aria-hidden="true">🚀</span>{t("一键开仓")}</Button>
          <Button type="button" aria-label={t("一键清仓")} variant="outline" size="sm" title={closeUnavailable ?? t("按策略配置提交原有平仓命令，不按展示的实际方向改写订单")} disabled={busy || closeUnavailable !== null} onClick={onClosePosition}><span aria-hidden="true">🚨</span>{t("一键清仓")}</Button>
        </div>
      </footer>
    </article>
  );
}

function positionDecimal(value: number | null | undefined): string {
  return value == null || !Number.isFinite(value) ? "0" : String(value);
}

const ASTRO_PROFIT_KIND_LABELS: Record<number, string> = {
  0: t("SF 开平"),
  1: t("FF 开平"),
  2: t("SR 开平"),
  3: t("FR 开平"),
  4: t("FS 开平"),
  5: t("SS 开平"),
  102: t("估算资金费 · SF/SR"),
  103: t("估算资金费"),
  104: t("估算资金费 · FS"),
  200: t("手工利润"),
};

function astroProfitKindLabel(profit: HedgingProfitRecord): string {
  return ASTRO_PROFIT_KIND_LABELS[profit.type] ?? (profit.manual ? t("手工利润") : t("利润类型 {0}", [profit.type ?? t("未知")]));
}

function profitTimestamp(value: number | null | undefined): string {
  if (value == null || !Number.isFinite(value)) return t("开始时间未知");
  return new Date(value).toLocaleString("zh-CN", { hour12: false });
}

function profitTotal(items: HedgingProfitRecord[]): string {
  const values = items.map((item) => Number(item.amount));
  if (!values.length || values.some((value) => !Number.isFinite(value))) return "--";
  return number(values.reduce((total, value) => total + value, 0));
}

function profitAtOrAfter(items: HedgingProfitRecord[], from: number): HedgingProfitRecord[] {
  return items.filter((item) => item.created_at_ms >= from);
}

function astroProfitPeriodStats(items: HedgingProfitRecord[], now = Date.now()) {
  const date = new Date(now);
  const dayStart = new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
  const monthStart = new Date(date.getFullYear(), date.getMonth(), 1).getTime();
  return {
    today: profitTotal(profitAtOrAfter(items, dayStart)),
    month: profitTotal(profitAtOrAfter(items, monthStart)),
    total: profitTotal(items),
    manual: profitTotal(items.filter((item) => item.manual || item.type === 200)),
  };
}

function HedgingCardOperations({ record, onChanged }: { record: HedgingRecord; onChanged: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [profits, setProfits] = useState<HedgingProfitRecord[]>([]);
  const [profitSummary, setProfitSummary] = useState<HedgingProfitSummary | null>(null);
  const [profitAmount, setProfitAmount] = useState("");
  const [profitRemark, setProfitRemark] = useState("");
  const [longQuantity, setLongQuantity] = useState(() => positionDecimal(record.long.position?.quantity));
  const [longPrice, setLongPrice] = useState(() => positionDecimal(record.long.position?.entryPrice ?? record.long.position?.valuationPrice));
  const [shortQuantity, setShortQuantity] = useState(() => positionDecimal(record.short.position?.quantity));
  const [shortPrice, setShortPrice] = useState(() => positionDecimal(record.short.position?.entryPrice ?? record.short.position?.valuationPrice));
  useEffect(() => {
    const controller = new AbortController();
    void listHedgingProfits(record.hedging.id, controller.signal)
      .then((items) => { if (!controller.signal.aborted) setProfits(items); })
      .catch((reason: unknown) => {
        if (!controller.signal.aborted) setError(message(reason, t("手工利润读取失败。")));
      });
    // Older control services and fixtures do not expose the summary endpoint;
    // the profit list and its period totals remain useful without it.
    void getHedgingProfitSummary(record.hedging.id, controller.signal)
      .then((summary) => { if (!controller.signal.aborted) setProfitSummary(summary); })
      .catch(() => {
        if (!controller.signal.aborted) setProfitSummary(null);
      });
    return () => controller.abort();
  }, [record.hedging.id]);
  const refreshProfitSummary = () => {
    void getHedgingProfitSummary(record.hedging.id)
      .then(setProfitSummary)
      .catch(() => setProfitSummary(null));
  };
  const run = async (action: () => Promise<void>, success: string) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await action();
      await onChanged();
      setNotice(success);
    } catch (reason: unknown) {
      setError(message(reason, t("卡片操作失败。")));
    } finally {
      setBusy(false);
    }
  };
  const resetPosition = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const values = [longQuantity, longPrice, shortQuantity, shortPrice].map((value) => value.trim());
    if (!values.every((value) => /^\d+(?:\.\d+)?$/.test(value))) {
      setError(t("重置数量和价格必须填写非负十进制字符串；没有仓位可填 0。"));
      return;
    }
    if (!window.confirm(t("重置这张卡片的数量和价格账务投影？此操作只修改卡片 bookkeeping，不发送交易所订单。"))) return;
    await run(
      () => resetHedgingPosition(record.hedging.id, {
        long_quantity: values[0], long_price: values[1], short_quantity: values[2], short_price: values[3],
      }),
      t("卡片账务投影已重置；未发送交易所订单。"),
    );
  };
  const addProfit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const amount = profitAmount.trim();
    const remark = profitRemark.trim();
    if (!/^-?\d+(?:\.\d+)?$/.test(amount) || !remark) {
      setError(t("手工利润金额必须是十进制字符串，备注不能为空。"));
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await createHedgingProfit(record.hedging.id, { amount, remark });
      setProfits(next);
      refreshProfitSummary();
      setProfitAmount("");
      setProfitRemark("");
      setNotice(t("手工利润已添加。"));
    } catch (reason: unknown) {
      setError(message(reason, t("手工利润保存失败。")));
    } finally {
      setBusy(false);
    }
  };
  const profitStats = astroProfitPeriodStats(profits);
  return (
    <details className="strategy-card-operations">
      <summary>{t("人工操作与卡片账务")}</summary>
      <div className="strategy-card-operations__body">
        <div className="strategy-card-operations__buttons" role="group" aria-label={t("卡片运行操作")}>
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => void run(
            () => rebalanceHedging(record.hedging.id, "fill"), t("已请求补齐欠腿。"),
          )}>{t("补齐欠腿")}</Button>
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => void run(
            () => rebalanceHedging(record.hedging.id, "reduce"), t("已请求减仓配平。"),
          )}>{t("减仓配平")}</Button>
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => void run(
            () => forceCalculateHedging(record.hedging.id), t("已请求立即重算。"),
          )}>{t("立即重算")}</Button>
        </div>
        <form className="strategy-card-operations__reset" onSubmit={resetPosition}>
          <strong>{t("重置卡片账务投影")}</strong>
          <small>{t("只写入这张卡片的数量与价格 bookkeeping，不会撤单、下单或修改交易所仓位。")}</small>
          <div className="strategy-control-grid">
            <label><span>{t("A 数量")}</span><Input aria-label={t("A 卡片数量")} value={longQuantity} onChange={(event) => setLongQuantity(event.target.value)} /></label>
            <label><span>{t("A 价格")}</span><Input aria-label={t("A 卡片价格")} value={longPrice} onChange={(event) => setLongPrice(event.target.value)} /></label>
            <label><span>{t("B 数量")}</span><Input aria-label={t("B 卡片数量")} value={shortQuantity} onChange={(event) => setShortQuantity(event.target.value)} /></label>
            <label><span>{t("B 价格")}</span><Input aria-label={t("B 卡片价格")} value={shortPrice} onChange={(event) => setShortPrice(event.target.value)} /></label>
          </div>
        <Button type="submit" variant="outline" size="sm" disabled={busy}>{t("保存卡片账务投影")}</Button>
        </form>
        {profitSummary ? <section className="strategy-card-operations__summary" aria-label={t("Astro展示账务")}>
          <strong>{t("Astro 展示账务")}</strong>
          <dl>
            <div><dt>{t("已实现利润")}</dt><dd>{profitSummary.realized_profit == null ? "--" : number(profitSummary.realized_profit)}</dd></div>
            <div><dt>{t("A 开仓均价")}</dt><dd>{profitSummary.long_open_average == null ? "--" : number(profitSummary.long_open_average)}</dd></div>
            <div><dt>{t("B 开仓均价")}</dt><dd>{profitSummary.short_open_average == null ? "--" : number(profitSummary.short_open_average)}</dd></div>
            <div><dt>{t("A 平仓均价")}</dt><dd>{profitSummary.long_close_average == null ? "--" : number(profitSummary.long_close_average)}</dd></div>
            <div><dt>{t("B 平仓均价")}</dt><dd>{profitSummary.short_close_average == null ? "--" : number(profitSummary.short_close_average)}</dd></div>
            <div><dt>{t("A 开仓总量")}</dt><dd>{number(profitSummary.long_open_quantity)}</dd></div>
            <div><dt>{t("B 开仓总量")}</dt><dd>{number(profitSummary.short_open_quantity)}</dd></div>
          </dl>
        </section> : null}
        <section className="strategy-card-operations__profits" aria-label={t("手工利润")}>
          <strong>{t("利润统计与手工利润")}</strong>
          <div className="strategy-card-operations__profit-stats" aria-label={t("利润统计")}>
            <span><small>{t("本日")}</small><b>{profitStats.today}</b></span>
            <span><small>{t("本月")}</small><b>{profitStats.month}</b></span>
            <span><small>{t("总计")}</small><b>{profitStats.total}</b></span>
            <span><small>{t("手工利润")}</small><b>{profitStats.manual}</b></span>
          </div>
          <form onSubmit={addProfit} className="strategy-card-operations__profit-form">
            <Input aria-label={t("手工利润金额")} type="number" step="any" placeholder={t("金额")} value={profitAmount} onChange={(event) => setProfitAmount(event.target.value)} />
            <Input aria-label={t("手工利润备注")} placeholder={t("备注")} value={profitRemark} onChange={(event) => setProfitRemark(event.target.value)} />
            <Button type="submit" size="sm" disabled={busy}>{t("添加")}</Button>
          </form>
          {profits.length ? <ul className="strategy-card-operations__profit-list">
            {profits.map((profit) => <li key={profit.id}>
              <span><b>{profit.amount}</b> · {profit.remark}<small>{astroProfitKindLabel(profit)}  {t("· 开始")} {profitTimestamp(profit.start_ts_ms)}  {t("· 记录")} {new Date(profit.created_at_ms).toLocaleString("zh-CN", { hour12: false })}</small></span>
              {profit.manual ? <Button type="button" variant="ghost" size="sm" aria-label={t("删除手工利润 {0}", [profit.id])} disabled={busy} onClick={() => void run(
                async () => {
                  await deleteHedgingProfit(record.hedging.id, profit.id);
                  setProfits((current) => current.filter((item) => item.id !== profit.id));
                }, t("手工利润已删除。"),
              )}>{t("删除")}</Button> : null}
            </li>)}
          </ul> : <small>{t("暂无手工利润。")}</small>}
        </section>
        {notice ? <div className="inline-state" role="status">{notice}</div> : null}
        {error ? <div className="form-error" role="alert">{error}</div> : null}
      </div>
    </details>
  );
}

export function HedgingList({ onViewEpisodes }: { onViewEpisodes: (id: string, name: string) => void }) {
  type StatusFilter = "all" | HedgingStatus;
  const statusFilters: Array<{ value: StatusFilter; label: string }> = [
    { value: "all", label: t("全部") },
    { value: "running", label: t("运行") },
    { value: "reduce-only", label: t("只减仓") },
    { value: "disabled", label: t("停用") },
  ];
  const [items, setItems] = useState<HedgingRecord[]>([]);
  const [cursor, setCursor] = useState<HedgingCursor | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [searchInput, setSearchInput] = useState("");
  const [search, setSearch] = useState("");
  const [statusFilter, setStatusFilter] = useState<StatusFilter>("all");
  const [editing, setEditing] = useState(false);
  const [copying, setCopying] = useState<HedgingRecord | null>(null);
  const [editingFromCard, setEditingFromCard] = useState(false);
  const [detailTab, setDetailTab] = useState("chart");
  useEffect(() => setDetailTab("chart"), [selected]);
  const [actionNotice, setActionNotice] = useState<string | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [pinnedIds, setPinnedIds] = useState<string[]>(() => {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem("arbitern.strategy-pins") ?? "[]");
      return Array.isArray(saved) ? saved.filter((id): id is string => typeof id === "string") : [];
    } catch { return []; }
  });
  useEffect(() => {
    try { localStorage.setItem("arbitern.strategy-pins", JSON.stringify(pinnedIds)); }
    catch { /* 浏览器禁用存储时，置顶仍在本次页面内生效。 */ }
  }, [pinnedIds]);
  const requestRef = useRef<AbortController | null>(null);
  const queryVersionRef = useRef(0);
  const firstPageIdsRef = useRef(new Set<string>());
  const loadedMoreRef = useRef(false);
  const refresh = async (signal?: AbortSignal, replace = false, queryVersion = queryVersionRef.current) => {
    const statuses = statusFilter === "all" ? undefined : [statusFilter];
    const requestSignal = signal ?? requestRef.current?.signal;
    try {
      const page = await listHedgings({ search, statuses, limit: 20, metrics: HEDGING_CARD_METRICS }, requestSignal);
      if (requestSignal?.aborted || queryVersion !== queryVersionRef.current) return;
      const previousFirstPage = firstPageIdsRef.current;
      const refreshedIds = new Set(page.items.map((item) => item.hedging.id));
      firstPageIdsRef.current = refreshedIds;
      setItems((currentItems) => {
        if (queryVersion !== queryVersionRef.current) return currentItems;
        if (replace) return page.items;
        // 替换上一轮首页（删除/状态变更也生效），只保留已经加载的后页。
        const existing = currentItems.filter((item) => !refreshedIds.has(item.hedging.id) && !previousFirstPage.has(item.hedging.id));
        return [...page.items, ...existing];
      });
      if (replace || !loadedMoreRef.current) setCursor(page.cursor);
      setError(null);
      setLoading(false);
    } catch (reason: unknown) {
      if (!isAbort(reason) && queryVersion === queryVersionRef.current) {
        setError(message(reason, t("策略读取失败。")));
        setLoading(false);
      }
    }
  };
  useEffect(() => {
    const timer = window.setTimeout(() => setSearch(searchInput.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [searchInput]);
  useEffect(() => {
    const controller = new AbortController();
    const queryVersion = ++queryVersionRef.current;
    requestRef.current?.abort();
    requestRef.current = controller;
    firstPageIdsRef.current = new Set();
    loadedMoreRef.current = false;
    setItems([]);
    setCursor(null);
    setLoadingMore(false);
    setError(null);
    setLoading(true);
    void refresh(controller.signal, true, queryVersion);
    const timer = window.setInterval(() => void refresh(controller.signal, false, queryVersion), 1_000);
    return () => {
      controller.abort();
      window.clearInterval(timer);
    };
  }, [search, statusFilter]);
  const setStatus = async (
    record: HedgingRecord,
    status: HedgingStatus,
    quantity: string | number = record.hedging.quantity,
    failureMessage = t("策略状态更新失败。"),
  ) => {
    if (busy) return false;
    setStatusError(null);
    const execution = executionUpdate(record);
    if (!execution) {
      setStatusError(t("该策略缺少金额参数，请先编辑并补齐三项金额。"));
      return false;
    }
    setBusy(true);
    setError(null);
    setActionNotice(null);
    try {
      await updateHedging(record.hedging.id, {
        name: record.name,
        scale: record.hedging.scale,
        quantity,
        status,
        strategy: record.hedging.strategy,
        params: record.hedging.params,
        ...execution,
        slippage_ticks: record.execution.slippage_ticks,
      });
      await refresh();
      return true;
    } catch (reason: unknown) {
      setStatusError(message(reason, failureMessage));
      return false;
    } finally {
      setBusy(false);
    }
  };
  const remove = async (record: HedgingRecord) => {
    // 删除即放弃跟进：有仓位时提醒用户自行处理，其他情况直接删除。
    const holding = [record.long, record.short].some((side) => (side.position?.quantity ?? 0) !== 0);
    if (holding && !window.confirm(t("这张卡片还有仓位。删除后程序不再处理它，剩余仓位、挂单和未结算回合需要你自行在交易所处理。仍要删除？"))) return;
    setBusy(true);
    setActionNotice(null);
    try {
      await deleteHedging(record.hedging.id);
      setItems((items) => items.filter((item) => item.hedging.id !== record.hedging.id));
      setPinnedIds((ids) => ids.filter((id) => id !== record.hedging.id));
      setSelected(null);
      await refresh();
    } catch (reason: unknown) {
      setError(message(reason, t("策略删除失败。")));
    } finally {
      setBusy(false);
    }
  };
  const openPosition = async (record: HedgingRecord) => {
    if (!window.confirm(t("按当前盘口以下单范围最小金额开一批仓位？仍受最大仓位、可用余额和风控限制。"))) return;
    setBusy(true);
    setError(null);
    setActionNotice(null);
    try {
      await openHedging(record.hedging.id);
      await refresh();
      setActionNotice(t("开仓指令已提交，下一笔行情按最小金额下单；这不代表已成交。"));
    } catch (reason: unknown) {
      setError(message(reason, t("开仓指令提交失败。")));
    } finally {
      setBusy(false);
    }
  };
  const closePosition = async (record: HedgingRecord) => {
    const reason = closePositionUnavailableReason(record);
    if (reason) { setError(reason); return; }
    if (!window.confirm(t("清空本策略卡片拥有的仓位？后台撤查本卡旧单并逐腿持续减仓，处理迟到成交。未知平仓单先确认，其他卡片及未分配仓位不在本次范围。"))) return;
    setBusy(true);
    setError(null);
    setActionNotice(null);
    try {
      await closeHedging(record.hedging.id);
      await refresh();
      setActionNotice(t("平仓指令已提交，等待账户事实确认；这不代表两腿已全部成交。"));
    } catch (reason: unknown) {
      setError(message(reason, t("平仓指令提交失败。")));
    } finally {
      setBusy(false);
    }
  };
  const current = items.find((record) => record.hedging.id === selected);
  const detail = ((): ReactNode => {
    if (!current) return null;
    if (editing) {
      return (
        <HedgingEditor
          record={current}
          onCancel={() => { setEditing(false); if (editingFromCard) setSelected(null); }}
          onSaved={async () => { setEditing(false); if (editingFromCard) setSelected(null); await refresh(); }}
        />
      );
    }
    const diagnostic = executionDiagnosticMessage(current);
    const migrationNotice = futuresRatioMigrationNotice(current);
    const closeUnavailable = closePositionUnavailableReason(current);
    const actualLong = hedgingSideDisplay(current.long, "buy");
    const actualShort = hedgingSideDisplay(current.short, "sell");
    const ratioMode = isFuturesRatioPosition(current);
    const regressionRatio = ratioMode ? futuresRatioSetting(current, 4) : null;
    const currentOpen = currentOpenCloseValue(current, "open");
    const currentClose = currentOpenCloseValue(current, "close");
    const actualRatio = ratioMode
      ? `${ratioWithRegression(current, episodeRatio(current, "open"))} / ${ratioWithRegression(current, episodeRatio(current, "close"))}`
      : null;
    return (
      <div className="strategy-detail" data-ratio={ratioMode}>
        <WorkspaceModalHeader
          title={hedgingCoinLabel(current)}
          status={<span className="strategy-status" data-status={current.hedging.status}>{statusLabel(current.hedging.status)}</span>}
          onClose={() => setSelected(null)}
        />

        <div className="strategy-detail__body">
          {!hasPositionSettings(current) || (ratioMode && !hasFuturesRatioSettings(current)) ? (
            <div className="strategy-migration-notice" role="status">{ratioMode ? t("缺少比值参数或仓位限额，当前策略不会下单。进入编辑并补齐配置后恢复。") : t("缺少仓位限额，当前策略不会下单。进入编辑并补齐配置后恢复。")}</div>
          ) : null}
          {migrationNotice ? <div className="strategy-migration-notice" role="status">{migrationNotice}</div> : null}
          {diagnostic ? <div className="execution-diagnostic" role="status">{diagnostic}</div> : null}
          <PositionDirectionNotice record={current} />
          {statusError ? <div className="inline-state error" role="alert">{statusError}</div> : null}

          <StrategyLegSummary record={current} />

          {/* 关键数字按「阈值 / 金额 / 仓位」分三组，而不是十几条等权的定义列表 */}
          <div className="strategy-stats">
            {isPositionCycleStrategy(current) ? (
              <section className="strategy-stats__group">
                <h5>{ratioMode ? t("比值开清条件") : t("价差阈值")}<SpreadRuleHelp futuresRatio={ratioMode} astroFutures={current.hedging.strategy === FUTURES_RATIO_POSITION_STRATEGY_ID} /></h5>
                <div className="strategy-detail__live-values">
                  <div><span>{t("当前开仓")}</span><strong>{currentOpen}</strong></div>
                  <div><span>{t("当前平仓")}</span><strong>{currentClose}</strong></div>
                </div>
                <dl>
                  <div><dt>{t("开仓")}</dt><dd>{positionCondition(current, "open", ratioMode ? ratioWithRegression(current, futuresRatioSetting(current, 1)) : spreadEquivalent(String(strategySpreadBps(current, 1))))}</dd></div>
                  <div><dt>{t("平仓")}</dt><dd>{positionCondition(current, "close", ratioMode ? ratioWithRegression(current, futuresRatioSetting(current, 2)) : spreadEquivalent(String(strategySpreadBps(current, 2))))}</dd></div>
                  {ratioMode && regressionRatio != null ? <div><dt>{current.hedging.strategy === FUTURES_RATIO_POSITION_STRATEGY_ID ? t("回归值（归零点）") : t("回归基准")}</dt><dd>{regressionForDisplay(current)}</dd></div> : null}
                  {ratioMode && hasActualPosition(current) ? <div><dt>{t("实开实清")}</dt><dd>{actualRatio}</dd></div> : null}
                </dl>
              </section>
            ) : null}

            {isPositionCycleStrategy(current) ? (
              <section className="strategy-stats__group">
                <h5>{t("执行金额")}<small>{ratioMode ? t("按较大腿") : t("按逐腿")}</small></h5>
                <dl>
                <div><dt>{t("最大仓位")}</dt><dd>{number(current.execution.max_position_notional, 2)}</dd></div>
                <div><dt>{t("交易模式")}</dt><dd>{TRADING_MODES[tradingMode(current.execution.mode)].label}</dd></div>
                <div><dt>{t("执行控制")}</dt><dd>{[
                  current.execution.disable_open ? t("禁开") : null,
                  current.execution.disable_close ? t("禁平") : null,
                  current.execution.full_to_disable_open ? t("满仓禁开") : null,
                ].filter(Boolean).join("、") || t("默认")}</dd></div>
                <div><dt>{t("止损阈值")}</dt><dd>{current.execution.stop_loss == null ? t("禁用") : (isFuturesRatioPosition(current) ? `${number(current.execution.stop_loss, 6)} A/B` : bpsPercent(current.execution.stop_loss))}</dd></div>
                <div><dt>{t("风险阈值")}</dt><dd>{[
                  [t("MMR 禁开"), current.execution.mmr_forbid_open],
                  [t("MMR 减仓"), current.execution.mmr_force_reduce],
                  [t("爆仓禁开"), current.execution.liq_forbid_open],
                  [t("爆仓减仓"), current.execution.liq_force_reduce],
                ].filter(([, value]) => Number(value) > 0).map(([label, value]) => `${label} ${number(value, 4)}%`).join("、") || t("禁用")}</dd></div>
                <div title={t("每腿参考金额；实际按盘口、成本差和交易规则定量")}><dt>{t("下单范围")}</dt><dd>{cardNumber(current.execution.min_order_notional ?? 12, 2)}–{cardNumber(current.execution.max_order_notional ?? 100, 2)}</dd></div>
                  <div><dt>{t("滑点")}</dt><dd>{current.execution.slippage_ticks} tick</dd></div>
                </dl>
              </section>
            ) : null}

            <section className="strategy-stats__group">
              <h5>{t("目标与实际")}</h5>
              <dl>
                <div data-side="a"><dt>{t("A 做多 目标")}</dt><dd>{number(current.hedging.quantity)}</dd></div>
                <div data-side="a"><dt>A {actualLong.directionLabel}  {t("实际")}</dt><dd>{number(actualLong.position?.quantity)}</dd></div>
                <div data-side="b"><dt>{t("B 做空 目标")}</dt><dd>{number(String(Number(current.hedging.quantity) * Number(current.hedging.scale)))}</dd></div>
                <div data-side="b"><dt>B {actualShort.directionLabel}  {t("实际")}</dt><dd>{number(actualShort.position?.quantity)}</dd></div>
              </dl>
            </section>
          </div>

          <HedgingCardOperations record={current} onChanged={async () => { await refresh(); }} />

          <section className="strategy-detail__analysis" aria-label={t("走势与记录")}>
            {!ratioMode ? (
              <Segmented
                className="strategy-detail__tabs"
                aria-label={t("详情内容")}
                value={detailTab}
                options={[{ value: "chart", label: t("价格与价差") }, { value: "adjustments", label: t("调仓记录") }]}
                onChange={setDetailTab}
              />
            ) : <h4>{t("调仓记录")}</h4>}
            {!ratioMode && detailTab === "chart" ? (
              <div className="opportunity-charts">
                <Suspense fallback={<div className="chart-loading">{t("正在加载价差图表...")}</div>}>
                  <SpreadHistoryChart
                    key={`${current.hedging.id}|${current.hedging.long.market}:${current.hedging.long.pair}|${current.hedging.short.market}:${current.hedging.short.pair}|${current.hedging.status === "disabled"}`}
                    source="hedging"
                    id={current.hedging.id}
                    configurationKey={`${current.hedging.long.market}:${current.hedging.long.pair}|${current.hedging.short.market}:${current.hedging.short.pair}`}
                    firstLabel={t("A 价格")}
                    secondLabel={t("B 价格")}
                    initialDirection="buy_first_sell_second"
                    paused={current.hedging.status === "disabled"}
                    minuteLegs={[current.hedging.long, current.hedging.short]}
                  />
                </Suspense>
              </div>
            ) : (
              <div className="strategy-detail__adjustments">
                <HedgingAdjustments hedging={current.hedging.id} />
              </div>
            )}
          </section>
        </div>

        {/* 状态、编辑和删除统一收在底部固定操作区，避免危险操作紧挨标题栏关闭按钮。 */}
        <footer className="strategy-detail__foot">
          <span>{t("停用后不再下单，已有仓位保持不变；平仓会清零目标，并按当前盘口持续只减仓。")}</span>
          <div className="strategy-detail__foot-row">
            <Segmented
              className="strategy-status-switch"
              value={current.hedging.status}
              disabled={busy || !hasPositionSettings(current)}
              options={(["running", "reduce-only", "disabled"] as HedgingStatus[]).map((status) => ({
                value: status,
                label: statusLabel(status),
              }))}
              onChange={(value) => void setStatus(current, value as HedgingStatus)}
            />
            <div className="strategy-detail__foot-actions">
              <EpisodeHistoryButton className="detail-footer-action" count={current.episode_count} onClick={() => onViewEpisodes(current.hedging.id, hedgingCoinLabel(current))} />
              <Button
                className="detail-footer-action"
                variant="outline"
                size="sm"
                type="button"
                disabled={busy || closeUnavailable !== null}
                title={closeUnavailable ?? t("按当前盘口一键平掉两腿持仓")}
                onClick={() => void closePosition(current)}
              >
                <ArrowDown size={14} aria-hidden="true" />{t("平仓")}
              </Button>
              <Button
                className="detail-footer-action"
                variant="outline"
                size="sm"
                type="button"
                disabled={!isPositionCycleStrategy(current)}
                onClick={() => { setEditingFromCard(false); setEditing(true); }}
              >
                <PencilSimple size={14} />{t("编辑")}
              </Button>
              <Button
                className="detail-footer-action"
                variant="destructive"
                size="sm"
                type="button"
                disabled={busy}
                onClick={() => void remove(current)}
              >
                <Trash size={14} />{t("删除")}
              </Button>
            </div>
          </div>
        </footer>
        {actionNotice ? <div className="inline-state" role="status">{actionNotice}</div> : null}
        {error ? <div className="form-error" role="alert">{error}</div> : null}
      </div>
    );
  })();

  const closeDetail = () => {
    setSelected(null);
    setEditing(false);
  };

  return (
    <>
      <div className="strategy-toolbar">
        <Input
          className="strategy-toolbar__search"
          type="search"
          value={searchInput}
          aria-label={t("搜索策略")}
          placeholder={t("搜索策略")}
          onChange={(event) => setSearchInput(event.target.value)}
        />
        <div className="record-filters" role="group" aria-label={t("策略状态筛选")}>
          {statusFilters.map((filter) => (
            <button
              key={filter.value}
              type="button"
              aria-pressed={statusFilter === filter.value}
              onClick={() => setStatusFilter(filter.value)}
            >
              {filter.label}
            </button>
          ))}
        </div>
      </div>
      {loading && items.length === 0 ? <div className="inline-state" role="status">{t("正在读取策略…")}</div> : null}
      {error && !current ? <div className="form-error" role="alert">{error}</div> : null}
      {actionNotice && !current ? <div className="inline-state" role="status">{actionNotice}</div> : null}
      {statusError && !current ? <div className="inline-state error" role="alert">{statusError}</div> : null}
      {!loading && items.length === 0 && !error ? (
        <div className="empty-state">
          <p>{search || statusFilter !== "all" ? t("没有匹配策略") : t("尚无策略")}</p>
          {search || statusFilter !== "all" ? null : <small>{t("点击右上角“+”配置两腿对冲；A 固定做多、B 固定做空，达到开仓价差后自动建仓。")}</small>}
        </div>
      ) : null}
      <ul className="data-list hedge-list arbitern-hedging-list">
      {[...items].sort((a, b) => Number(pinnedIds.includes(b.hedging.id)) - Number(pinnedIds.includes(a.hedging.id))).map((record) => (
        <li key={record.hedging.id}>
          <StrategyRow record={record} busy={busy} pinned={pinnedIds.includes(record.hedging.id)}
            onPin={() => setPinnedIds((ids) => ids.includes(record.hedging.id) ? ids.filter((id) => id !== record.hedging.id) : [...ids, record.hedging.id])}
            onOpen={() => { setEditing(false); setSelected(record.hedging.id); }}
            onEdit={() => { setSelected(record.hedging.id); setEditingFromCard(true); setEditing(true); }}
            onCopy={() => setCopying(record)}
            onRemove={() => void remove(record)} onOpenPosition={() => void openPosition(record)} onClosePosition={() => void closePosition(record)}
            onStatusChange={(status) => void setStatus(record, status)}
            onViewEpisodes={() => onViewEpisodes(record.hedging.id, hedgingCoinLabel(record))} />
        </li>
      ))}
      </ul>
      {cursor ? (
        <Button
          className="secondary-button load-more-button"
          variant="outline"
          size="sm"
          type="button"
          disabled={busy || loadingMore}
          onClick={() => {
            if (!cursor || loadingMore) return;
            const requestedCursor = cursor;
            const statuses = statusFilter === "all" ? undefined : [statusFilter];
            const queryVersion = queryVersionRef.current;
            setLoadingMore(true);
            void listHedgings({ search, statuses, cursor: requestedCursor, limit: 20, metrics: HEDGING_CARD_METRICS }, requestRef.current?.signal)
              .then((page) => {
                if (queryVersion !== queryVersionRef.current) return;
                loadedMoreRef.current = true;
                setItems((currentItems) => [
                  ...currentItems,
                  ...page.items.filter((item) => !currentItems.some((current) => current.hedging.id === item.hedging.id)),
                ]);
                setCursor(page.cursor);
                setError(null);
              })
              .catch((reason: unknown) => {
                if (!isAbort(reason) && queryVersion === queryVersionRef.current) setError(message(reason, t("策略读取失败。")));
              })
              .finally(() => {
                if (queryVersion === queryVersionRef.current) setLoadingMore(false);
              });
          }}
        >
          {loadingMore ? t("正在读取…") : t("加载更早策略")}
        </Button>
      ) : null}

      <WorkspaceModal open={Boolean(copying)} size="strategy-form" label={t("复制策略")} onClose={() => setCopying(null)}>
        {copying ? <HedgingComposer copyFrom={copying} onClose={() => setCopying(null)} onCreated={() => refresh()} /> : null}
      </WorkspaceModal>
      <WorkspaceModal
        open={Boolean(current)}
        size={editing ? "strategy-form" : "wide"}
        label={editing ? t("编辑策略") : t("策略详情")}
        onClose={closeDetail}
      >
        {detail}
      </WorkspaceModal>
    </>
  );
}


export interface AccountRouteOption {
  id: string;
  account: AccountView;
  market_type: AccountMarketType;
}

export function accountRouteOptions(accounts: AccountView[]): AccountRouteOption[] {
  return accounts
    .filter((account) => !account.disabled)
    .flatMap((account) => account.enabled_markets.map((market_type) => ({
      id: `${account.id}:${market_type}`,
      account,
      market_type,
    })))
    .filter((route) => arbiternMarketId(route.account.venue, route.market_type) !== null);
}

function accountRouteSupportsPair(route: AccountRouteOption, pair: RegisteredMarketView): boolean {
  return arbiternMarketId(route.account.venue, route.market_type)
    === arbiternMarketId(pair.venue, pair.market_type);
}

export function defaultEligibleRouteId(routes: AccountRouteOption[], pair: RegisteredMarketView): string {
  const eligible = routes.filter((route) => accountRouteSupportsPair(route, pair));
  return eligible.sort((a, b) => a.id.localeCompare(b.id))[0]?.id ?? "";
}

async function resolveAstroMarkets(
  draft: AstroStrategyDraft,
  mappings: CoinNameMapping[],
  signal: AbortSignal,
): Promise<[RegisteredMarketView, RegisteredMarketView]> {
  const resolve = async (input: AstroStrategyDraft["long"]) => {
    const leg = { ...input, symbol: mappedStrategySymbol(input.symbol, input.venue, input.kind, mappings) };
    const items: RegisteredMarketView[] = [];
    let cursor: string | undefined;
    do {
      const page = await searchMarkets(leg.symbol, signal, { venue: leg.venue, kind: leg.kind }, cursor);
      items.push(...page.items);
      cursor = page.cursor;
    } while (cursor);
    return exactAstroMarket(leg, items);
  };
  return Promise.all([resolve(draft.long), resolve(draft.short)]);
}

export interface HedgingComposerPrefill {
  long: RegisteredMarketView;
  short: RegisteredMarketView;
}

export function catalogPairForLeg(leg: HedgingLeg): RegisteredMarketView | null {
  for (const venue of Object.keys(VENUES) as Venue[]) {
    for (const marketType of Object.keys(MARKETS) as AccountMarketType[]) {
      // CrossEx wallet routes belong to Gate accounts; the public catalog has its own venue.
      if (marketType === "cross_ex_futures" || marketType === "cross_ex_spot") continue;
      if (arbiternMarketId(venue, marketType) === leg.market) {
        return { venue, market_type: marketType, instrument: leg.pair, name: leg.pair };
      }
    }
  }
  return null;
}

function sameHedgingLeg(a: HedgingLeg, b: HedgingLeg): boolean {
  return a.market === b.market && a.pair === b.pair && a.account === b.account;
}

export function AstroImportComposer({
  onClose,
  onCreated,
}: {
  onClose: () => void;
  onCreated: () => void | Promise<void>;
}) {
  const formId = useId();
  const [importText, setImportText] = useState("");
  const [accounts, setAccounts] = useState<AccountView[]>([]);
  const [coinMappings, setCoinMappings] = useState<CoinNameMapping[]>([]);
  const [dependenciesLoading, setDependenciesLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const requestRef = useRef<AbortController | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    void Promise.all([listAccounts(controller.signal), listCoinNameMappings(controller.signal)])
      .then(([accountRows, mappings]) => {
        if (controller.signal.aborted) return;
        setAccounts(accountRows);
        setCoinMappings(mappings);
      })
      .catch((reason: unknown) => {
        if (!isAbort(reason)) setError(message(reason, t("策略导入依赖加载失败。")));
      })
      .finally(() => {
        if (!controller.signal.aborted) setDependenciesLoading(false);
      });
    return () => {
      controller.abort();
      requestRef.current?.abort();
    };
  }, []);
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!importText.trim()) {
      setError(t("请粘贴完整的 ASTRO-QUICK-COPY 或 JSON。"));
      return;
    }
    const controller = new AbortController();
    requestRef.current?.abort();
    requestRef.current = controller;
    setBusy(true);
    setError(null);
    try {
      const draft = parseAstroQuickCopy(importText);
      const [long, short] = await resolveAstroMarkets(draft, coinMappings, controller.signal);
      if (controller.signal.aborted) return;
      const ratioMode = draft.type === "SR" || draft.type === "FR";
      if (!positionAmountQuoteUnit(long.quote_asset, short.quote_asset)) {
        throw new Error(t("两腿须有相同计价币，或同为 USD 稳定币（USDT/USDC/USD/FDUSD/USD1）；开平信号按实时汇率换算，金额仍按各腿原币计。"));
      }
      const routes = accountRouteOptions(accounts);
      const longRouteId = defaultEligibleRouteId(routes, long);
      const shortRouteId = defaultEligibleRouteId(routes, short);
      const longRoute = routes.find((route) => route.id === longRouteId);
      const shortRoute = routes.find((route) => route.id === shortRouteId);
      if (!longRoute || !shortRoute) {
        throw new Error(t("找不到两腿对应的可用账户市场，请先启用账户的现货或合约市场。"));
      }
      const longMarket = arbiternMarketId(long.venue, long.market_type);
      const shortMarket = arbiternMarketId(short.venue, short.market_type);
      if (!longMarket || !shortMarket) throw new Error(t("导入的合约不属于系统支持的市场。"));
      if (longRoute.account.exchange_account_id === shortRoute.account.exchange_account_id
        && longMarket === shortMarket && long.instrument === short.instrument) {
        throw new Error(t("两腿不能指向同一个账户、市场和交易品种。"));
      }
      const request: CreateHedgingRequest = {
        name: strategyCoinLabel(long.base_asset || long.instrument, short.base_asset || short.instrument),
        long: { market: longMarket, pair: long.instrument, account: longRoute.account.exchange_account_id },
        short: { market: shortMarket, pair: short.instrument, account: shortRoute.account.exchange_account_id },
        max_position_notional: draft.max_position_notional,
        min_order_notional: draft.min_order_notional,
        max_order_notional: draft.max_order_notional,
        entry_spread_bps: draft.entrySpreadBps ?? "0",
        exit_spread_bps: draft.exitSpreadBps ?? "0",
        ...(ratioMode ? {
          futures_ratio: {
            entry_ratio: draft.entryRatio!,
            exit_ratio: draft.exitRatio!,
            position_value_ratio: draft.positionValueRatio!,
            regression_ratio: draft.regressionRatio,
          },
        } : {}),
        position_ladder: draft.position_ladder ?? null,
        enabled: draft.enabled,
        disable_open: draft.disable_open,
        disable_close: draft.disable_close,
        stop_loss: draft.stop_loss,
        full_to_disable_open: draft.full_to_disable_open,
        ab_first: draft.ab_first,
        card_options: draft.card_options,
        execution_mode: draft.execution_mode,
        slippage_ticks: 5,
        ...(draft.long_leverage != null ? { long_leverage: draft.long_leverage } : {}),
        ...(draft.short_leverage != null ? { short_leverage: draft.short_leverage } : {}),
        mmr_forbid_open: "0",
        mmr_force_reduce: "0",
        liq_forbid_open: "0",
        liq_force_reduce: "0",
      };
      await createHedging(request);
      await onCreated();
      onClose();
    } catch (reason: unknown) {
      if (!controller.signal.aborted) setError(message(reason, t("Astro 策略创建失败。")));
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  };
  return (
    <div className="config-form config-form--creator strategy-card-form astro-import">
      <WorkspaceModalHeader
        title={t("导入策略")}
        onClose={onClose}
        actions={<>
          <Button className="strategy-config-cancel" variant="ghost" size="sm" type="button" onClick={onClose} disabled={busy}>{t("取消")}</Button>
          <Button size="sm" type="submit" form={formId} disabled={busy || dependenciesLoading || !importText.trim()}>
            {busy ? t("正在匹配并创建…") : t("导入并创建")}
          </Button>
        </>}
      />
      <div className="config-form__body">
        {dependenciesLoading ? <p className="inline-state" role="status">{t("正在读取账户市场…")}</p> : null}
        <form id={formId} className="account-form inline-composer__form strategy-card-form__form" onSubmit={submit} autoComplete="off" aria-busy={busy || dependenciesLoading}>
          <fieldset disabled={busy || dependenciesLoading}>
            <StrategyFormRow label={t("配置")} required>
              <div>
                <textarea aria-label={t("Astro 配置")} rows={8} value={importText} placeholder="ASTRO-QUICK-COPY: {…}"
                  onChange={(event) => { setImportText(event.target.value); setError(null); }} />
                <small className="strategy-form-note">{t("支持 Astro SF/FF/FS/SS/SR/FR 的 ASTRO-QUICK-COPY 或 JSON；导入状态按原配置创建。")}</small>
              </div>
            </StrategyFormRow>
            {error ? <div className="form-error" role="alert">{error}</div> : null}
          </fieldset>
        </form>
      </div>
    </div>
  );
}

export function HedgingComposer({
  initialMarkets,
  record,
  copyFrom,
  onClose,
  onCreated,
  onManageAccounts,
}: {
  initialMarkets?: HedgingComposerPrefill;
  record?: HedgingRecord;
  copyFrom?: HedgingRecord;
  onClose: () => void;
  onCreated: () => void | Promise<void>;
  onManageAccounts?: () => void;
}) {
  const formId = useId();
  const source = record ?? copyFrom;
  // Capture the initial identities once; background record refreshes never replace a draft.
  const [prefill] = useState(() => source ? {
    long: catalogPairForLeg(source.hedging.long), short: catalogPairForLeg(source.hedging.short),
  } : initialMarkets);
  const [type, setType] = useState<StrategyType>(() => strategyTypeFromMarkets(
    source?.hedging.long.market ?? (prefill?.long ? arbiternMarketId(prefill.long.venue, prefill.long.market_type) ?? undefined : undefined),
    source?.hedging.short.market ?? (prefill?.short ? arbiternMarketId(prefill.short.venue, prefill.short.market_type) ?? undefined : undefined),
    source?.hedging.strategy,
  ) ?? "SF");
  const selectedType = STRATEGY_TYPES.find((item) => item.value === type)!;
  const [coinQuery, setCoinQuery] = useState(() => {
    const symbols = [prefill?.long, prefill?.short].map((pair) => pair?.base_asset || pair?.instrument || "");
    return strategyCoinLabel(symbols[0], symbols[1]);
  });
  const coinSymbols = strategyCoinSymbols(coinQuery);
  const [aVenue, setAVenue] = useState<Venue | "">(() => prefill?.long?.venue ?? "");
  const [bVenue, setBVenue] = useState<Venue | "">(() => prefill?.short?.venue ?? "");
  const [accounts, setAccounts] = useState<AccountView[]>([]);
  const [coinMappings, setCoinMappings] = useState<CoinNameMapping[]>([]);
  const [aAccountId, setAAccountId] = useState("");
  const [bAccountId, setBAccountId] = useState("");
  const [aPair, setAPair] = useState<RegisteredMarketView | null>(() => prefill?.long ?? null);
  const [bPair, setBPair] = useState<RegisteredMarketView | null>(() => prefill?.short ?? null);
  const [aLeverage, setALeverage] = useState(() => String(source?.execution.long_leverage ?? 1));
  const [bLeverage, setBLeverage] = useState(() => String(source?.execution.short_leverage ?? 1));
  const [aLeverageReady, setALeverageReady] = useState(false);
  const [bLeverageReady, setBLeverageReady] = useState(false);
  const [dependenciesLoading, setDependenciesLoading] = useState(true);
  const [status, setStatus] = useState<HedgingStatus>(() => copyFrom ? "disabled" : source?.hedging.status ?? "running");
  const [executionMode, setExecutionMode] = useState<TradingMode>(() => tradingMode(source?.execution.mode));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    let active = true;
    const hydrate = async (pair: RegisteredMarketView | null | undefined) => {
      if (!pair || pair.base_asset) return pair;
      try {
        const page = await searchMarkets(pair.instrument, controller.signal, { venue: pair.venue, market_type: pair.market_type });
        return page.items.find((item) => item.instrument === pair.instrument) ?? pair;
      } catch { return pair; }
    };
    void Promise.all([listAccounts(controller.signal), hydrate(prefill?.long), hydrate(prefill?.short), listCoinNameMappings(controller.signal)])
      .then(([accountRows, long, short, mappings]) => {
        if (!active) return;
        setAccounts(accountRows);
        setCoinMappings(mappings);
        if (long && short) {
          setAPair(long); setBPair(short);
          const symbols = [long, short].map((pair) => strategyCoinName(pair, mappings));
          setCoinQuery(strategyCoinLabel(symbols[0], symbols[1]));
        }
        const available = accountRouteOptions(accountRows);
        const initialRoute = (pair: RegisteredMarketView | null | undefined, saved?: HedgingLeg) => {
          if (!pair) return "";
          if (saved) return available.find((route) => accountRouteSupportsPair(route, pair)
            && route.account.exchange_account_id === saved.account)?.id ?? "";
          return defaultEligibleRouteId(available, pair);
        };
        setAAccountId(initialRoute(prefill?.long, source?.hedging.long));
        setBAccountId(initialRoute(prefill?.short, source?.hedging.short));
      })
      .catch((reason: unknown) => {
        if (active && !isAbort(reason)) setError(message(reason, t("策略依赖加载失败。")));
      })
      .finally(() => {
        if (active) setDependenciesLoading(false);
      });
    return () => {
      active = false;
      controller.abort();
    };
  }, []);
  const routes = useMemo(() => accountRouteOptions(accounts), [accounts]);
  const aAccount = routes.find((route) => route.id === aAccountId);
  const bAccount = routes.find((route) => route.id === bAccountId);
  const aMarketId = aPair ? arbiternMarketId(aPair.venue, aPair.market_type) : null;
  const bMarketId = bPair ? arbiternMarketId(bPair.venue, bPair.market_type) : null;
  const futuresRatio = type === "FR" || type === "SR";
  const changeType = (next: StrategyType) => {
    setType(next);
    const kinds = STRATEGY_TYPES.find((item) => item.value === next)!;
    if (aPair && catalogKind(aPair) !== kinds.long) { setAPair(null); setAAccountId(""); setALeverage("1"); setALeverageReady(false); }
    if (bPair && catalogKind(bPair) !== kinds.short) { setBPair(null); setBAccountId(""); setBLeverage("1"); setBLeverageReady(false); }
    setError(null);
  };
  const swap = () => {
    setAVenue(bVenue); setBVenue(aVenue);
    if (coinSymbols) setCoinQuery(strategyCoinLabel(coinSymbols[1], coinSymbols[0]));
    setAAccountId(bAccountId);
    setBAccountId(aAccountId);
    setAPair(bPair);
    setBPair(aPair);
    setALeverage(bLeverage);
    setBLeverage(aLeverage);
    setALeverageReady(bLeverageReady);
    setBLeverageReady(aLeverageReady);
    setType((current) => current === "FR" ? "FR" : current === "SR" ? "FS" : `${current[1]}${current[0]}` as StrategyType);
    setError(null);
  };
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!coinSymbols) {
      setError(STRATEGY_COIN_FORMAT_ERROR);
      return;
    }
    if (!aAccount || !bAccount || !aPair || !bPair) {
      setError(t("请填写币种并选择两腿交易所，等待产品与默认钱包匹配完成。"));
      return;
    }
    if (catalogKind(aPair) !== selectedType.long || catalogKind(bPair) !== selectedType.short) {
      setError(t("所选币对与策略类型不一致，请重新选择交易所。"));
      return;
    }
    if (aAccount.id === bAccount.id
      && aPair.venue === bPair.venue
      && aPair.market_type === bPair.market_type
      && aPair.instrument === bPair.instrument) {
      setError(t("两腿不能指向同一个账户、市场和交易品种。"));
      return;
    }
    // Saved/prefilled legs may carry identity only; the backend validates their catalog quotes.
    if (aPair.quote_asset && bPair.quote_asset
      && !positionAmountQuoteUnit(aPair.quote_asset, bPair.quote_asset)) {
      setError(t("两腿须有相同计价币，或同为 USD 稳定币（USDT/USDC/USD/FDUSD/USD1）；开平信号按实时汇率换算，金额仍按各腿原币计。"));
      return;
    }
    const data = new FormData(event.currentTarget);
    const entryRawRatio = String(data.get("entry_raw_ratio") ?? "").trim();
    const exitRawRatio = String(data.get("exit_raw_ratio") ?? "").trim();
    const positionValueRatio = futuresRatio && type === "SR" ? "1" : String(data.get("position_value_ratio") ?? "").trim();
    const regressionRatio = String(data.get("regression_ratio") ?? "").trim();
    const entrySpreadBps = Number(data.get("entry_spread_bps") ?? 0);
    const exitSpreadBps = Number(data.get("exit_spread_bps") ?? 0);
    const maxPositionNotional = Number(data.get("max_position_notional") ?? 0);
    const minOrderNotional = String(data.get("min_order_notional") ?? "").trim();
    const maxOrderNotional = String(data.get("max_order_notional") ?? "").trim();
    const stopLoss = String(data.get("stop_loss") ?? "").trim();
    const riskThresholds = ["mmr_forbid_open", "mmr_force_reduce", "liq_forbid_open", "liq_force_reduce"]
      .map((name) => Number(data.get(name) ?? 0));
    if (stopLoss && (!Number.isFinite(Number(stopLoss)) || (futuresRatio ? Number(stopLoss) <= 0 : Math.abs(Number(stopLoss)) > 10))) {
      setError(t("普通止损须在 -10% 到 10% 之间，比值止损必须大于 0；留空表示禁用。"));
      return;
    }
    if (riskThresholds.some((value) => !Number.isFinite(value) || value < 0 || value > 100)) {
      setError(t("风险阈值必须在 0 到 100 之间，0 表示禁用。"));
      return;
    }
    if (futuresRatio) {
      const entry = Number(entryRawRatio);
      const exit = Number(exitRawRatio);
      const regression = regressionRatio ? Number(regressionRatio) : null;
      if (!Number.isFinite(entry) || entry <= 0 || !Number.isFinite(exit) || exit <= entry) {
        setError(type === "FR" && !regressionRatio
          ? t("开仓汇率、清仓汇率必须大于 0，且开仓汇率小于清仓汇率。")
          : t("开仓百分比必须大于清仓百分比，且均在 -200% 与 200% 之间。"));
        return;
      }
      if (regressionRatio && (regression == null || !Number.isFinite(regression) || regression <= 0)) {
        setError(type === "FR" ? t("回归值必须大于 0。") : t("回归基准必须大于 0。"));
        return;
      }
    } else {
      if (!String(data.get("entry_spread_bps") ?? "").trim() || !Number.isFinite(entrySpreadBps)) {
        setError(t("开仓价差必须为有效数值。"));
        return;
      }
      if (!Number.isFinite(exitSpreadBps) || exitSpreadBps >= entrySpreadBps) {
        setError(t("平仓价差必须小于开仓价差。"));
        return;
      }
    }
    if (!Number.isFinite(maxPositionNotional) || maxPositionNotional <= 0) {
      setError(t("最大仓位金额必须大于 0，并达到交易所最低开仓金额。"));
      return;
    }
    const minimumOrder = shiftDecimal(minOrderNotional, 0);
    const maximumOrder = shiftDecimal(maxOrderNotional, 0);
    if (![minimumOrder, maximumOrder].every((value) => /^\d+(?:\.\d+)?$/.test(value) && value !== "0")
      || maxDecimal(minimumOrder, maximumOrder) !== maximumOrder) {
      setError(t("单笔最小金额必须大于 0 且不超过单笔最大金额。"));
      return;
    }
    if ((supportsManualLeverage(aPair.market_type) && (!validLeverage(aLeverage) || !aLeverageReady))
      || (supportsManualLeverage(bPair.market_type) && (!validLeverage(bLeverage) || !bLeverageReady))) {
      setError(t("两腿杠杆必须在交易所允许范围内。"));
      return;
    }
    let cardOptions: AstroCardOptions;
    try {
      cardOptions = readAstroCardOptions(data, futuresRatio, type === "FF");
    } catch (reason: unknown) {
      setError(message(reason, t("Astro 卡片控制参数无效。")));
      return;
    }
    const request: CreateHedgingRequest = {
      name: strategyCoinLabel(aPair.base_asset || aPair.instrument, bPair.base_asset || bPair.instrument),
      long: {
        market: arbiternMarketId(aPair.venue, aPair.market_type)!,
        pair: aPair.instrument,
        account: aAccount.account.exchange_account_id,
      },
      short: {
        market: arbiternMarketId(bPair.venue, bPair.market_type)!,
        pair: bPair.instrument,
        account: bAccount.account.exchange_account_id,
      },
      max_position_notional: String(data.get("max_position_notional") ?? ""),
      min_order_notional: minOrderNotional,
      max_order_notional: maxOrderNotional,
      entry_spread_bps: futuresRatio ? "0" : String(data.get("entry_spread_bps") ?? ""),
      exit_spread_bps: futuresRatio ? "0" : String(data.get("exit_spread_bps") ?? ""),
      position_ladder: JSON.parse(String(data.get("position_ladder") ?? "null")) as PositionLadder | null,
      ...(futuresRatio ? {
        futures_ratio: {
          entry_ratio: entryRawRatio,
          exit_ratio: exitRawRatio,
          position_value_ratio: positionValueRatio,
          regression_ratio: regressionRatio || null,
        },
      } : {}),
      enabled: status !== "disabled",
      disable_open: data.get("disable_open") !== null,
      disable_close: data.get("disable_close") !== null,
      stop_loss: stopLoss ? (futuresRatio ? stopLoss : spreadValueToBps(stopLoss, "percent")) : null,
      full_to_disable_open: data.get("full_to_disable_open") !== null,
      ab_first: parseEpisodeLeg(data.get("ab_first")),
      card_options: cardOptions,
      execution_mode: tradingMode(data.get("execution_mode")),
      slippage_ticks: Number(data.get("slippage_ticks") ?? 5),
      ...(supportsManualLeverage(aPair.market_type) ? { long_leverage: Number(aLeverage) } : {}),
      ...(supportsManualLeverage(bPair.market_type) ? { short_leverage: Number(bLeverage) } : {}),
      mmr_forbid_open: String(data.get("mmr_forbid_open") ?? "0").trim() || "0",
      mmr_force_reduce: String(data.get("mmr_force_reduce") ?? "0").trim() || "0",
      liq_forbid_open: String(data.get("liq_forbid_open") ?? "0").trim() || "0",
      liq_force_reduce: String(data.get("liq_force_reduce") ?? "0").trim() || "0",
    };
    setBusy(true);
    setError(null);
    try {
      if (record) {
        const swapped = sameHedgingLeg(request.long, record.hedging.short)
          && sameHedgingLeg(request.short, record.hedging.long);
        const rebound = !sameHedgingLeg(request.long, record.hedging.long)
          || !sameHedgingLeg(request.short, record.hedging.short);
        await updateHedging(record.hedging.id, {
          name: request.name,
          ...(swapped ? { swap_legs: true } : rebound ? { long: request.long, short: request.short } : {}),
          scale: futuresRatio ? record.hedging.scale : "1",
          quantity: rebound ? "0" : record.hedging.quantity,
          status,
          strategy: futuresRatio
            ? type === "SR" ? SPOT_RATIO_POSITION_STRATEGY_ID : FUTURES_RATIO_POSITION_STRATEGY_ID
            : SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
          params: futuresRatio
            ? [request.max_position_notional, entryRawRatio, exitRawRatio, positionValueRatio, regressionRatio || null]
            : [request.max_position_notional, request.entry_spread_bps, request.exit_spread_bps],
          max_position_notional: request.max_position_notional,
          min_order_notional: request.min_order_notional,
          max_order_notional: request.max_order_notional,
          position_ladder: request.position_ladder,
          execution_mode: request.execution_mode,
          slippage_ticks: request.slippage_ticks,
          disable_open: request.disable_open,
          disable_close: request.disable_close,
          stop_loss: request.stop_loss,
          full_to_disable_open: request.full_to_disable_open,
          ab_first: request.ab_first,
          card_options: request.card_options,
          mmr_forbid_open: request.mmr_forbid_open,
          mmr_force_reduce: request.mmr_force_reduce,
          liq_forbid_open: request.liq_forbid_open,
          liq_force_reduce: request.liq_force_reduce,
          ...(request.long_leverage !== undefined ? { long_leverage: request.long_leverage } : {}),
          ...(request.short_leverage !== undefined ? { short_leverage: request.short_leverage } : {}),
        });
      } else {
        await createHedging(request);
      }
      await onCreated();
      onClose();
    } catch (reason: unknown) {
      setError(message(reason, record ? t("策略更新失败。") : t("策略创建失败。")));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className={`config-form config-form--${record ? "editor" : "creator"} strategy-card-form`}>
      <WorkspaceModalHeader
        title={record ? t("修改策略") : copyFrom ? t("复制策略") : t("添加策略")}
        onClose={onClose}
        actions={<>
          <Button className="strategy-config-cancel" variant="ghost" size="sm" type="button" onClick={onClose} disabled={busy}>{t("取消")}</Button>
          <Button size="sm" type="submit" form={formId} disabled={busy || dependenciesLoading || !aAccount || !bAccount || !aPair || !bPair || Boolean(record && !isPositionCycleStrategy(record))}>
            {busy ? t("正在保存…") : record ? t("保存修改") : t("创建策略")}
          </Button>
        </>}
      />
      <div className="config-form__body">
        {copyFrom ? <p className="inline-state">{t("已复制配置，副本默认停用；创建后保存为独立策略。")}</p> : null}
        {dependenciesLoading ? <p className="inline-state" role="status">{t("正在读取账户市场…")}</p> : null}
        {!dependenciesLoading && routes.length === 0 ? (
          <div className="composer-blocked-state" role="status">
            <span>{t("尚无可用账户，可先搜索币对。")}</span>
            {onManageAccounts ? <Button variant="outline" size="sm" type="button" onClick={onManageAccounts}>{t("打开账户设置")}</Button> : null}
          </div>
        ) : null}
        {record && !isPositionCycleStrategy(record) ? <div className="form-error" role="alert">{t("该记录不是内置仓位策略，不能继续编辑或执行。请删除后重新创建。")}</div> : null}
        {record && futuresRatioMigrationNotice(record) ? <div className="strategy-migration-notice" role="status">{futuresRatioMigrationNotice(record)}</div> : null}
        <form id={formId} className={`account-form inline-composer__form strategy-card-form__form${record ? " strategy-editor-form" : ""}`}
          data-strategy-type={type} onSubmit={submit} autoComplete="off" aria-busy={busy || dependenciesLoading}>
          <fieldset disabled={busy || dependenciesLoading}>
            <StrategyCardFields
              coin={<>
                <Input type="search" aria-label={t("策略币种")} placeholder={t("BTC 或 XAU - CL")} value={coinQuery} required
                  onChange={(event) => {
                    setCoinQuery(event.target.value);
                    setAPair(null); setBPair(null); setAAccountId(""); setBAccountId("");
                    setALeverage("1"); setBLeverage("1"); setALeverageReady(false); setBLeverageReady(false);
                  }} onBlur={() => {
                    if (coinSymbols) setCoinQuery(strategyCoinLabel(coinSymbols[0], coinSymbols[1]));
                  }} />
                <small className="strategy-form-note">{t("单币用于两腿；XAU - CL 表示 A 买入 XAU、B 卖出 CL。")}</small>
                {coinQuery.trim() && !coinSymbols ? <small role="alert">{STRATEGY_COIN_FORMAT_ERROR}</small> : null}
              </>}
              status={<div className="strategy-status-switch">
                <Switch aria-label={t("策略启用")} checked={status !== "disabled"} onChange={(checked) => setStatus(checked ? "running" : "disabled")} />
                <span>{status === "disabled" ? t("已停用") : t("已启用")}</span>
                {record ? <Checkbox checked={status === "reduce-only"} disabled={status === "disabled"}
                  onChange={(event) => setStatus(event.target.checked ? "reduce-only" : "running")}>{t("只减仓")}</Checkbox> : null}
              </div>}
              type={type}
              onType={changeType}
              mode={executionMode}
              onMode={setExecutionMode}
              execution={source?.execution}
              entry={source?.hedging.params[1] ?? "100"}
              exit={source?.hedging.params[2] ?? "80"}
              ladder={source && isFuturesRatioPosition(source) === futuresRatio
                ? source.hedging.positionLadder : undefined}
              defaultLadderEnabled={!source}
              ratio={futuresRatio ? {
                entryRatio: source ? String(source.hedging.params[1] ?? "1") : "1",
                exitRatio: source ? String(source.hedging.params[2] ?? "2") : "2",
                positionValueRatio: type === "SR" ? "1" : source ? String(source.hedging.params[3] ?? "1") : "1",
                regressionRatio: source ? source.hedging.params[4] ?? null : type === "FR" ? "1" : null,
              } : undefined}
              amounts={{
                defaults: source?.execution ?? undefined,
                long: aPair && aMarketId ? { market: aMarketId, pair: aPair.instrument } : null,
                short: bPair && bMarketId ? { market: bMarketId, pair: bPair.instrument } : null,
              }}
              orderNotionals={{
                min_order_notional: source?.execution.min_order_notional ?? "12",
                max_order_notional: source?.execution.max_order_notional ?? "100",
              }}
              leverage={<>
                {selectedType.long === "contract" ? <LeverageField name="long_leverage"
                  leg={aPair && aMarketId && aAccount ? { market: aMarketId, pair: aPair.instrument, account: aAccount.account.exchange_account_id } : null}
                  marketType={aPair?.market_type ?? "futures"} value={aLeverage} onChange={setALeverage} onValidityChange={setALeverageReady} /> : <small>{t("A 普通现货")}</small>}
                {selectedType.short === "contract" ? <LeverageField name="short_leverage"
                  leg={bPair && bMarketId && bAccount ? { market: bMarketId, pair: bPair.instrument, account: bAccount.account.exchange_account_id } : null}
                  marketType={bPair?.market_type ?? "futures"} value={bLeverage} onChange={setBLeverage} onValidityChange={setBLeverageReady} /> : <small>{t("B 普通现货")}</small>}
              </>}
              exchanges={<>
                <div className="strategy-exchange-row">
                  <AccountPairPicker leg="做多" routes={routes} routeId={aAccountId} onRoute={setAAccountId}
                    pair={aPair} onPair={setAPair} savedLeg={source?.hedging.long} kind={selectedType.long} search={aVenue ? mappedStrategySymbol(coinSymbols?.[0] ?? "", aVenue, selectedType.long, coinMappings) : ""} venue={aVenue} onVenue={setAVenue}
                    onMarketChanged={() => { setALeverage("1"); setALeverageReady(false); }} />
                  <AccountPairPicker leg="做空" routes={routes} routeId={bAccountId} onRoute={setBAccountId}
                    pair={bPair} onPair={setBPair} savedLeg={source?.hedging.short} kind={selectedType.short} search={bVenue ? mappedStrategySymbol(coinSymbols?.[1] ?? "", bVenue, selectedType.short, coinMappings) : ""} venue={bVenue} onVenue={setBVenue}
                    onMarketChanged={() => { setBLeverage("1"); setBLeverageReady(false); }} />
                </div>
                <Button className="hedging-pair-swap" variant="ghost" size="sm" type="button" onClick={swap}
                  disabled={!aPair && !bPair}><ArrowsLeftRight size={14} />{t("互换 A / B")}</Button>
                {record ? <small className="strategy-form-note">{t("更换币种、类型或交易所时，新旧两腿须空仓且无未决订单。")}</small> : null}
              </>}
              slippage={source?.execution.slippage_ticks}
            />
            {error ? <div className="form-error" role="alert">{error}</div> : null}
          </fieldset>
        </form>
      </div>
    </div>
  );
}

function StrategyExecutionRuleDetails({ futuresRatio = false }: { futuresRatio?: boolean }) {
  return (
    <details className="strategy-rule-details">
      <summary><Question size={14} />{t("金额、杠杆与 BBO 计算规则")}</summary>
      <p>{futuresRatio
        ? t("比值策略仓位限额按较大腿原币种名义值计，不是保证金；两腿可为不同 USD 稳定币，比值按实时汇率换算到 A 腿计价币；数量参考开仓均价与两腿成本差，每批按实时盘口、交易所最小额和步长独立定量。SR 为 A 现货/B 合约且价值比例固定为 1；FR 两腿都为合约。平仓仍须满足产品执行规则。")
        : t("仅合约腿可设置杠杆，普通现货不借币。仓位限额是逐腿持仓额度，不是保证金；杠杆不会放大金额。每批按实时盘口、交易所最小额、步长和余额自动定量。每腿单笔金额范围独立参考；剩余数量低于可执行一批时停止扩仓，平仓仍须满足产品执行规则。")}</p>
    </details>
  );
}

function AccountPairPicker({ leg, routes, routeId, onRoute, pair, onPair, savedLeg, kind, search, venue, onVenue, onMarketChanged }: {
  leg: "做多" | "做空";
  routes: AccountRouteOption[];
  routeId: string;
  onRoute: (id: string) => void;
  pair: RegisteredMarketView | null;
  onPair: (pair: RegisteredMarketView | null) => void;
  kind: PairKind;
  search: string;
  savedLeg?: HedgingLeg;
  venue: Venue | "";
  onVenue: (venue: Venue) => void;
  onMarketChanged: () => void;
}) {
  const route = routes.find((item) => item.id === routeId);
  const legCode = leg === "做多" ? "A" : "B";
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Draft changes cancel the previous lookup. Saved/imported exact identities stay bound.
  useEffect(() => {
    setError(null);
    setLoading(false);
    if (pair || !venue || !search) return;
    const controller = new AbortController();
    setLoading(true);
    const timer = window.setTimeout(() => {
      void (async () => {
        const items: RegisteredMarketView[] = [];
        let cursor: string | undefined;
        do {
          const page = await searchMarkets(search, controller.signal, { venue, kind }, cursor);
          items.push(...page.items.map((item) => ({ ...item, kind: catalogKind(item) })));
          cursor = page.cursor;
        } while (cursor);
        const next = resolveStrategyMarket(search, venue, kind, items);
        if (controller.signal.aborted) return;
        onPair(next);
        const unchanged = savedLeg?.market === arbiternMarketId(next.venue, next.market_type) && savedLeg.pair === next.instrument;
        onRoute(unchanged
          ? routes.find((item) => accountRouteSupportsPair(item, next) && item.account.exchange_account_id === savedLeg.account)?.id ?? ""
          : defaultEligibleRouteId(routes, next));
      })().catch((reason: unknown) => {
        if (!controller.signal.aborted) setError(message(reason, t("币种匹配失败")));
      }).finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    }, 120);
    return () => { controller.abort(); window.clearTimeout(timer); };
    // Parent callbacks are setters or draft callbacks; only identity changes restart lookup.
  }, [search, venue, kind, pair, routes]);
  return <div className="strategy-exchange-leg" data-leg={leg === "做多" ? "long" : "short"}>
    <label>
      <span>{legCode} {leg === "做多" ? t("买入") : t("卖出")}</span>
      <NativeSelect aria-label={t("{0} 腿交易所", [legCode])} value={venue} required
        popupContainer={(trigger) => trigger.closest<HTMLElement>(".strategy-exchange-row") ?? document.body}
        onChange={(event) => {
          onMarketChanged(); onPair(null); onRoute(""); onVenue(event.target.value as Venue);
        }}>
        <option value="" disabled>{t("选择交易所")}</option>
        {(Object.entries(VENUES) as Array<[Venue, string]>).map(([value, label]) =>
          <option key={value} value={value}>{label}</option>)}
      </NativeSelect>
    </label>
    {loading ? <small role="status">{t("正在匹配")} {search}…</small> : null}
    {error ? <small className="form-error" role="alert">{error}</small> : null}
    {pair ? <>
      <small className="market-picker__selected-meta" aria-label={t("已选择 {0}，{1}，{2}", [pair.instrument, VENUES[pair.venue], marketLabel(pair.venue, pair.market_type)])}>
        {pair.instrument}
      </small>
      <small className="strategy-default-wallet" role={route ? undefined : "alert"}>
        {route ? t("默认钱包 · {0}", [route.account.alias]) : t("没有可用钱包，请先添加并启用对应市场账户。")}
      </small>
    </> : null}
  </div>;
}

export function HedgingAdjustments({ hedging }: { hedging: string }) {
  return <AdjustmentList scope={{ hedging }} />;
}

export function EpisodeAdjustments({ episode }: { episode: string }) {
  return <AdjustmentList scope={{ episode }} />;
}

function AdjustmentList({ scope }: { scope: { hedging: string } | { episode: string } }) {
  const [items, setItems] = useState<AdjustmentView[]>([]);
  const [cursor, setCursor] = useState<AdjustmentCursor | null>(null);
  const [loading, setLoading] = useState(false);
  const scopeKey = "hedging" in scope ? `hedging:${scope.hedging}` : `episode:${scope.episode}`;
  useEffect(() => {
    const controller = new AbortController();
    void listAdjustments(scope, undefined, controller.signal)
      .then((page) => {
        setItems(page.items);
        setCursor(page.cursor);
      })
      .catch(() => undefined);
    return () => controller.abort();
  }, [scopeKey]);

  const loadMore = async () => {
    if (!cursor) return;
    setLoading(true);
    try {
      const page = await listAdjustments(scope, cursor);
      setItems((current) => {
        const ids = new Set(current.map((item) => item.id));
        return [...current, ...page.items.filter((item) => !ids.has(item.id))];
      });
      setCursor(page.cursor);
    } finally {
      setLoading(false);
    }
  };

  return (
    <>
      <ul className="resource-list">
        {items.map((item) => <li key={item.id}><span><strong>{item.strategy ? t("策略调仓") : t("价格漂移")}</strong><small>{item.expression}</small></span><output>{number(item.quantity)}</output></li>)}
      </ul>
      {cursor ? (
        <button className="submit-button setting-action" type="button" disabled={loading} onClick={() => void loadMore()}>
          {loading ? t("正在读取…") : t("加载更早调仓")}
        </button>
      ) : null}
    </>
  );
}
