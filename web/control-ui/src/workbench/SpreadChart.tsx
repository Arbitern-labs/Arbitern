//! 详情价差图（TradingView lightweight-charts）：读取策略或监控组合的价差历史，画中位价差线（开 / 平两个方向的平均）、
//! 入场 / 出场区与线、梯度其余档位与建 / 平成交标记。入场 / 出场线可拖动，结果交给调用方作为草稿（不直接保存）。
//! 数据流：来源、ID、周期或回看范围变化时加载一次历史（本地为主，缺口由 historyFill 估算补上并画成虚线），
//! 之后只用实时中位价增量更新最后一个点或追加新周期，不整图重建；缩放、平移与十字光标由图表库处理。
//! 纵轴以最新值居中；阈值线始终在图内且不贴图边，离得远时压缩纵轴。中位线只用于显示，触发仍按可成交价。不负责历史存储与阈值保存；组件卸载时取消请求并销毁图表。
//! 可选指标（勾选后显示，选择记在本浏览器）：两腿溢价指数与资金费率的实时值写在图上方，并在主图下方各开一个副图。
//! 副图先用交易所公开历史（rateHistory，最近 3 天）画虚线填满可见窗口：溢价指数为交易所溢价 K 线 / 快照，资金费率为
//! 已结算费率阶梯线；打开详情以后收到的实时值（溢价、预测费率）按当前周期取每根最后一个值画实线圆点接在后面，关闭详情即丢弃。
//! 某所没有公开历史或读取失败时只保留实时累积，并在勾选栏标出「该所无历史」。
//! 鼠标悬停时十字线吸附到曲线，并在光标旁浮层显示该时刻的价差与已勾选指标两腿的值；坐标轴右侧标签仍是最新值。
import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  ColorType, CrosshairMode, LineSeries, LineStyle, LineType, TickMarkType, createChart, createSeriesMarkers,
  type AutoscaleInfo, type IChartApi, type MouseEventParams, type IPriceLine, type ISeriesApi, type ISeriesMarkersPluginApi, type ISeriesPrimitive, type LineData, type SeriesAttachedParameter, type SeriesType, type SeriesMarker, type Time, type UTCTimestamp,
} from "lightweight-charts";
import { getSpreadHistory } from "../api/control-api";
import type { SpreadHistoryPeriod, SpreadHistoryResponse, SpreadHistorySource } from "../api/contracts";
import { spreadSeries } from "../charts/SpreadLineChart";
import { isAbort } from "../hedgingModel";
import { fillGaps, type ChartPoint, type LegRef } from "./historyFill";
import { countdownText, fundingDiff, signedText, type LegView } from "./cardModel";
import { fundingSteps, loadRateHistory, premiumBuckets, type RateHistory, type RateHistoryStatus } from "./rateHistory";
import { t } from "../i18n";
import { Sk, SkGroup, SkRows } from "../ui/Skeleton";

export const PERIODS: SpreadHistoryPeriod[] = ["1m", "5m", "15m", "1h", "4h", "1d"];
const PERIOD_MS: Record<string, number> = { "1m": 60_000, "5m": 300_000, "15m": 900_000, "1h": 3_600_000, "4h": 14_400_000, "1d": 86_400_000 };
/** 与原型一致，每个周期只看最近 160 根；服务端历史最多保留 30 天，窗口不超过它。 */
/** 纵轴上下边距（图高比例）。 */
const SCALE_MARGIN = 0.08;
/** 纵轴范围：以最新值为基准，上下两侧各自取“曲线这一侧的幅度”和“阈值线这一侧的距离”的较大者。
 *  阈值线仍然始终在图内（最远的一条离图边约 1/10 图高），但线只撑开它所在的那一侧，
 *  不再为了把最新值摆正中而把对面也等量放大，曲线因此能占到更多纵向高度。 */
export function chartRange(data: { min: number; max: number } | null, last: number, lines: number[]) {
  const floor = Math.max(Math.abs(last) * 2e-3, 1e-6);
  const side = (dataSpan: number, lineSpan: number) => Math.max(Math.max(dataSpan, floor) * 1.15, lineSpan / 0.9);
  const up = side(data ? data.max - last : 0, lines.reduce((m, v) => Math.max(m, v - last), 0));
  const down = side(data ? last - data.min : 0, lines.reduce((m, v) => Math.max(m, last - v), 0));
  return { min: last - down, max: last + up };
}
const POINTS = 160, MAX_WINDOW_MS = 30 * 86_400_000 - 60_000;

/** 回看范围：选中后图表显示这段时间，并自动配一个让点数适中的周期；之后仍可手动换周期，范围保持。 */
export type ChartRange = "1h" | "3h" | "6h" | "1d" | "3d";
export const RANGES: Array<[ChartRange, number, SpreadHistoryPeriod]> = [
  ["1h", 3_600_000, "1m"], ["3h", 10_800_000, "1m"], ["6h", 21_600_000, "1m"], ["1d", 86_400_000, "5m"], ["3d", 259_200_000, "15m"],
];
/** 打开详情时默认的回看范围与周期。 */
export const DEFAULT_RANGE = RANGES[3];

/** 起点对齐到周期边界：第一根是完整的一根，与服务端小时汇总的边界一致。
 *  没有选回看范围时与原型一致，只看最近 160 根。 */
const windowOf = (period: SpreadHistoryPeriod, range: ChartRange | null) => {
  const to = Date.now(), step = PERIOD_MS[period] ?? 900_000;
  const span = range ? RANGES.find(([k]) => k === range)![1] : POINTS * step;
  return { from: Math.ceil((to - Math.min(Math.max(span, step), MAX_WINDOW_MS)) / step) * step, to };
};

/** 图表上方的回看范围与周期按钮；详情与只看行情的详情共用。 */
export function ChartTools({ period, range, onPeriod, onRange }: {
  period: SpreadHistoryPeriod;
  range: ChartRange | null;
  onPeriod: (p: SpreadHistoryPeriod) => void;
  onRange: (r: ChartRange | null) => void;
}) {
  return (
    <div className="tools">
      <div className="seg" role="group" aria-label={t("回看范围")} title={t("回看范围：选中后自动配一个周期，之后仍可手动换周期")}>
        {RANGES.map(([k, , auto]) => <button key={k} type="button" className={k === range ? "on" : ""}
          onClick={() => { if (k !== range) { onRange(k); onPeriod(auto); } }}>{k}</button>)}
      </div>
      <div className="seg" role="group" aria-label={t("周期")}>{PERIODS.map((p) => <button key={p} type="button" className={p === period ? "on" : ""} onClick={() => onPeriod(p)}>{p}</button>)}</div>
    </div>
  );
}

interface Lines { entry: number | null; exit: number | null; stop?: number | null; steps?: { open: number[]; close: number[] }; preview?: boolean }

/** 中位价差 =（入场价差 + 出场价差）/ 2，与卡片和报价条的实时中位一致。
 *  历史里“先卖 A”方向存的是出场价差的相反数（卖 A 买 B 的可成交价差），所以这里取负后再平均。 */
function midSeries(history: SpreadHistoryResponse): ChartPoint[] {
  const open = spreadSeries(history, "buy_first_sell_second");
  const sellFirst = new Map(spreadSeries(history, "sell_first_buy_second").map((p) => [p.timestamp, p.value]));
  return open.filter((p) => sellFirst.has(p.timestamp)).map((p) => ({ t: p.timestamp, v: (p.value - sellFirst.get(p.timestamp)!) / 2 }));
}

/** 入场区与出场区的底色：价差与回归偏离 % 入场在线上、出场在线下；原始比值方向相反（低于入场线开仓、高于出场线平仓）。
 *  纵轴范围由 chartRange 决定，这里不参与。 */
class ZonePrimitive implements ISeriesPrimitive<Time> {
  entry: number | null = null;
  exit: number | null = null;
  extra: number[] = [];
  inverted = false;
  colors = { entry: "transparent", exit: "transparent" };
  private series: ISeriesApi<SeriesType> | null = null;
  private request: (() => void) | null = null;
  attached({ series, requestUpdate }: SeriesAttachedParameter<Time>) { this.series = series; this.request = requestUpdate; }
  detached() { this.series = null; this.request = null; }
  set(entry: number | null, exit: number | null, extra: number[], inverted: boolean) { this.entry = entry; this.exit = exit; this.extra = extra; this.inverted = inverted; this.request?.(); }
  paneViews() {
    return [{
      zOrder: () => "bottom" as const,
      renderer: () => ({
        draw: () => {},
        drawBackground: (target: { useMediaCoordinateSpace: <T>(f: (s: { context: CanvasRenderingContext2D; mediaSize: { width: number; height: number } }) => T) => T }) => {
          const series = this.series;
          if (!series || this.entry == null || this.exit == null) return;
          const ye = series.priceToCoordinate(this.entry), yx = series.priceToCoordinate(this.exit);
          target.useMediaCoordinateSpace(({ context: g, mediaSize: { width, height } }) => {
            const above = (y: number, color: string) => { g.fillStyle = color; g.fillRect(0, 0, width, Math.max(0, Math.min(height, y))); };
            const below = (y: number, color: string) => { const v = Math.max(0, Math.min(height, y)); g.fillStyle = color; g.fillRect(0, v, width, height - v); };
            if (ye != null) (this.inverted ? below : above)(ye, this.colors.entry);
            if (yx != null) (this.inverted ? above : below)(yx, this.colors.exit);
          });
        },
      }),
    }];
  }
}

const toTime = (ms: number) => Math.floor(ms / 1000) as UTCTimestamp;
const pad2 = (n: number) => String(n).padStart(2, "0");
/** 图表时间按本地时区显示（库默认按 UTC）。 */
const localLabel = (t: Time, withDate: boolean) => {
  const d = new Date((t as number) * 1000), hm = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  return withDate ? `${d.getMonth() + 1}-${d.getDate()} ${hm}` : hm;
};

/** 序列在某时刻的值：取该时刻或之前最近的点（资金费率阶梯与实时点都是稀疏的）；早于第一点时为空。 */
function valueAt(series: ISeriesApi<"Line">, time: number): number | null {
  const data = series.data() as ReadonlyArray<{ time: Time; value?: number }>;
  let lo = 0, hi = data.length - 1, hit = -1;
  while (lo <= hi) { const mid = (lo + hi) >> 1; if ((data[mid].time as number) <= time) { hit = mid; lo = mid + 1; } else hi = mid - 1; }
  const v = hit < 0 ? undefined : data[hit].value;
  return v != null && Number.isFinite(v) ? v : null;
}

/** 悬停浮层的一行：标题加若干段文本，[腿, 文本] 段带 A / B 标签。 */
function hoverRow(label: string, parts: Array<string | [0 | 1, string]>) {
  const row = document.createElement("div"), k = document.createElement("span");
  k.className = "k"; k.textContent = label; row.append(k);
  for (const part of parts) {
    if (typeof part === "string") { row.append(" ", part); continue; }
    const tag = document.createElement("span");
    tag.className = `legtag ${part[0] ? "b" : "a"}`; tag.textContent = part[0] ? "B" : "A";
    row.append(" ", tag, " ", part[1]);
  }
  return row;
}

function themeOf(el: HTMLElement) {
  const css = getComputedStyle(el), c = (n: string) => css.getPropertyValue(n).trim();
  // 方案 A2：主线用琥珀色（当前价差），入场线蓝、出场线紫；坐标轴文字用次要灰。旧令牌缺这些变量时回退。
  return { up: c("--up"), text: c("--text"), axis: c("--text-3") || c("--text"), series: c("--series") || c("--text"), entry: c("--entry") || c("--accent"), line: c("--line"), line2: c("--line-2"), accent: c("--accent"), exit: c("--exit"), down: c("--down"), zIn: c("--zone-entry"), zOut: c("--zone-exit"), bg: c("--panel"), font: c("--font-num") };
}

type Indicator = "premium" | "funding";
const INDICATORS: Array<[Indicator, string]> = [["premium", t("溢价指数")], ["funding", t("资金费率")]];
const SHOWN_KEY = "wb.chart.indicators";
function readShown(): Record<Indicator, boolean> {
  try {
    const v = JSON.parse(localStorage.getItem(SHOWN_KEY) ?? "{}") as Partial<Record<Indicator, unknown>>;
    return { premium: v.premium === true, funding: v.funding === true };
  } catch { return { premium: false, funding: false }; }
}
/** 每条指标线最多保留的实时样本数；超出丢最早的。 */
const MAX_SAMPLES = 20_000;
/** 副图高度相对主图的比例。 */
const PANE_STRETCH = 0.5;
/** 小数费率 / 溢价 → 带符号的百分比文本。 */
const rateText = (v: number | null | undefined) => (v == null ? "--" : `${signedText(Math.abs(v) < 5e-7 ? 0 : v * 100, 4)}%`);
const indFmt = (v: number) => `${v > 0 ? "+" : ""}${v.toFixed(4)}%`;
const emptySamples = (): Record<Indicator, [ChartPoint[], ChartPoint[]]> => ({ premium: [[], []], funding: [[], []] });
type Pair<T> = Record<Indicator, [T, T]>;
const emptyHist = (): Pair<RateHistory | null> => ({ premium: [null, null], funding: [null, null] });
const emptyStatus = (): Pair<RateHistoryStatus | null> => ({ premium: [null, null], funding: [null, null] });
const HIST_TIP: Record<Indicator, string> = {
  premium: t("虚线：交易所公布的溢价指数历史（1 分钟收盘；OKX 为约每分钟快照，Hyperliquid 为小时级）；实线圆点：打开详情后收到的实时值。部分交易所实时值按（标记价 − 指数价）/ 指数价计算，与历史口径可能略有差异"),
  funding: t("虚线阶梯：已结算资金费率（每个结算周期一个值）；实线圆点：打开详情后收到的实时预测费率"),
};

/** 指标勾选与实时值：溢价指数（差 = B − A），资金费率（各腿原生周期；差按较长周期统一，与报价条一致）。 */
function IndicatorBar({ legs: [a, b], shown, since, status, onToggle }: { legs: [LegView, LegView]; shown: Record<Indicator, boolean>; since: number | null; status: Pair<RateHistoryStatus | null>; onToggle: (k: Indicator) => void }) {
  const now = Date.now();
  const premiumDiff = a.premiumIndex != null && b.premiumIndex != null ? b.premiumIndex - a.premiumIndex : null;
  const funding = fundingDiff([a, b]);
  const hours = (l: LegView) => (l.fundingHours == null ? "" : ` / ${Number(l.fundingHours.toFixed(2))}h`);
  const info: Record<Indicator, ReactNode> = {
    premium: <><span className="legtag a">A</span> {rateText(a.premiumIndex)} <span className="legtag b">B</span> {rateText(b.premiumIndex)} <span className="k">{t("差")}</span> {rateText(premiumDiff)}</>,
    funding: <><span className="legtag a">A</span> {a.fundingApplicable ? `${rateText(a.fundingRate)}${hours(a)}` : t("不适用")} <span className="legtag b">B</span> {b.fundingApplicable ? `${rateText(b.fundingRate)}${hours(b)}` : t("不适用")}
      <span className="k">{t("差")}</span> {rateText(funding.diff)}{funding.diff != null ? ` / ${Number(funding.hours.toFixed(2))}h` : ""}
      <span className="k">{t("结算")}</span> {a.fundingApplicable ? countdownText(a.nextSettle, now) : "--"} / {b.fundingApplicable ? countdownText(b.nextSettle, now) : "--"}</>,
  };
  return (
    <div className="wb-ind">
      {INDICATORS.map(([k, label]) => (
        <span key={k} className="it">
          <label title={k === "premium" ? t("溢价指数（Premium Index），不是标的指数价格。{0}", [HIST_TIP.premium]) : t("两腿资金费率。{0}", [HIST_TIP.funding])}>
            <input type="checkbox" checked={shown[k]} onChange={() => onToggle(k)} />{label}</label>
          {shown[k] ? <span className="num v">{info[k]}</span> : null}
          {shown[k] ? status[k].map((st, i) => (st === "unsupported" || st === "failed"
            ? <span key={i} className="nohist" title={st === "failed" ? t("历史读取失败，只画打开详情后的实时值") : t("该交易所没有公开的历史接口，只画打开详情后的实时值")}><span className={`legtag ${i ? "b" : "a"}`}>{i ? "B" : "A"}</span> {st === "failed" ? t("历史读取失败") : t("该所无历史")}</span>
            : null)) : null}
        </span>
      ))}
      {(shown.premium || shown.funding) ? <span className="since" title={[shown.premium ? HIST_TIP.premium : "", shown.funding ? HIST_TIP.funding : ""].filter(Boolean).join("\n")}>
        
        {t("虚线历史")}{shown.funding ? t("（费率为已结算）") : ""}  {t("· 实线实时")}{since == null ? t("（等待第一个值）") : t("（自 {0} 起）", [new Date(since).toLocaleTimeString("zh-CN", { hour12: false, hour: "2-digit", minute: "2-digit" })])}</span> : null}
    </div>
  );
}

export function SpreadChart({ source = "hedging", id, period, range = null, legs, ratio, lines, liveMid, onDrag, marks, indicators }: {
  /** 价差历史的来源：策略或只看行情的监控组合。 */
  source?: SpreadHistorySource;
  id: string;
  period: SpreadHistoryPeriod;
  /** 回看范围；为空时显示最近 160 根。 */
  range?: ChartRange | null;
  /** 两腿身份：本地历史缺数据的周期用外部分钟线估算补上（虚线）；不传则不补。 */
  legs?: [LegRef, LegRef];
  /** 比值策略：曲线换算成与入场 / 出场线同一口径——有回归比例 base 时为相对它的偏离 %，否则为原始比值 A/B。 */
  ratio?: { base: number | null };
  /** 阈值线：差价为 %；比值为上面的口径。 */
  lines: Lines;
  /** 实时中位价差（%），更新当前周期的点（比值策略同样按上面换算）。 */
  liveMid: number | null;
  onDrag?: (field: "entry" | "exit", value: number) => void;
  /** 建 / 平标记：成交时间（毫秒）与是否为建仓，标在该时刻所在周期的点上。 */
  /** 成交建 / 平标记；stop 为止损触发点，单独标成“止损”，与普通平仓区分。 */
  marks?: Array<{ t: number; open: boolean; stop?: boolean }>;
  /** 两腿实时行情：传入时显示溢价指数 / 资金费率勾选项与副图；只看行情的组合没有这些数据，不传。 */
  indicators?: [LegView, LegView];
}) {
  const wrapRef = useRef<HTMLDivElement>(null);
  const hostRef = useRef<HTMLDivElement>(null);
  const tipRef = useRef<HTMLDivElement>(null);
  const hoverTipRef = useRef<HTMLDivElement>(null);
  const chartRef = useRef<{ chart: IChartApi; main: ISeriesApi<"Line">; est: ISeriesApi<"Line">; zones: ZonePrimitive; markers: ISeriesMarkersPluginApi<Time>; priceLines: IPriceLine[] } | null>(null);
  const dragRef = useRef<"entry" | "exit" | null>(null);
  const hoverRef = useRef(false);
  /** 当前序列（已换算口径）：实时更新据此判断是改最后一点还是追加新周期。 */
  const seriesRef = useRef<ChartPoint[]>([]);
  /** 当前入场 / 出场线：纵轴自动范围据此把两线放在 1/4 与 3/4。 */
  const linesRef = useRef<{ entry: number | null; exit: number | null; steps: number[] }>({ entry: null, exit: null, steps: [] });
  const [history, setHistory] = useState<SpreadHistoryResponse | null>(null);
  const [points, setPoints] = useState<ChartPoint[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [hasEst, setHasEst] = useState(false);
  /** 主题切换计数：价格线与标记的颜色在创建时确定，换主题后按新颜色重设。 */
  const [themeTick, setThemeTick] = useState(0);
  const [shown, setShown] = useState(readShown);
  /** 指标副图的序列（A、B 各一条），按勾选重建。 */
  const indRef = useRef<Record<Indicator, Array<{ live: ISeriesApi<"Line">; hist: ISeriesApi<"Line"> }>>>({ premium: [], funding: [] });
  /** 两腿公开历史（% 口径）与读取状态；腿、周期或回看范围变化时重新读取。 */
  const histRef = useRef(emptyHist());
  const histWinRef = useRef<{ from: number; to: number } | null>(null);
  const [histStatus, setHistStatus] = useState(emptyStatus);
  /** 打开详情后收到的指标实时值（% 口径，毫秒时间），换策略时清空。 */
  const samplesRef = useRef(emptySamples());
  const legKey = legs ? legs.map((l) => `${l.market}|${l.pair}`).join("~") : "";
  const base = ratio?.base ?? null, isRatio = Boolean(ratio), rawRatio = isRatio && base == null;
  const stepMs = PERIOD_MS[period] ?? 900_000;

  // 中位价差 m（小数）= 2(B−A)/(A+B)，所以 A/B =（2 − m）/（2 + m）。
  const conv = (spreadPct: number) => {
    if (!isRatio) return spreadPct;
    const m = spreadPct / 100, r = (2 - m) / (2 + m);
    if (!Number.isFinite(r) || r <= 0) return NaN;
    return base == null ? r : (200 * (base - r)) / (base + r);
  };
  const fmt = (v: number) => (rawRatio ? (Math.abs(v) >= 1 ? v.toFixed(2) : String(Number(v.toPrecision(4)))) : `${v > 0 ? "+" : ""}${v.toFixed(2)}%`);
  const fmtRef = useRef(fmt);
  fmtRef.current = fmt;
  const nameRef = useRef("");
  nameRef.current = isRatio ? (rawRatio ? t("比值") : t("偏离")) : t("价差");

  /* 创建图表：只在挂载时一次；主题变化只改颜色，不重建 */
  useEffect(() => {
    const host = hostRef.current, wrap = wrapRef.current;
    if (!host || !wrap) return;
    const chart = createChart(host, {
      autoSize: true,
      layout: { background: { type: ColorType.Solid, color: "transparent" }, fontSize: 11, attributionLogo: false },
      grid: { vertLines: { visible: false } },
      rightPriceScale: { borderVisible: false, scaleMargins: { top: SCALE_MARGIN, bottom: SCALE_MARGIN } },
      timeScale: { borderVisible: false, timeVisible: true, secondsVisible: false, rightOffset: 2,
        tickMarkFormatter: (t: Time, type: TickMarkType) => (type <= TickMarkType.DayOfMonth ? localLabel(t, true).split(" ")[0] : localLabel(t, false)) },
      // 不设图表级 priceFormatter：它会覆盖各序列自己的格式（主序列与指标副图的小数位不同）。
      localization: { locale: "zh-CN", timeFormatter: (t: Time) => localLabel(t, true) },
      crosshair: { mode: CrosshairMode.Magnet },
    });
    // 纵轴范围见 chartRange：主序列含全部点（估算段只是透明），original() 只给曲线自身的范围；
    // 估算序列不单独参与。
    const centered = (original: () => AutoscaleInfo | null): AutoscaleInfo | null => {
      const info = original(), last = seriesRef.current[seriesRef.current.length - 1]?.v;
      if (last == null || !Number.isFinite(last)) return info;
      const { entry, exit } = linesRef.current;
      const lines = [entry, exit, ...linesRef.current.steps].filter((v): v is number => v != null && Number.isFinite(v));
      const r = chartRange(info?.priceRange ? { min: info.priceRange.minValue, max: info.priceRange.maxValue } : null, last, lines);
      return { ...info, priceRange: { minValue: r.min, maxValue: r.max } };
    };
    const main = chart.addSeries(LineSeries, { lineWidth: 2, priceLineVisible: false, lastValueVisible: true, crosshairMarkerRadius: 3, autoscaleInfoProvider: centered,
      priceFormat: { type: "custom", formatter: (v: number) => fmtRef.current(v), minMove: 0.0001 } });
    const est = chart.addSeries(LineSeries, { lineWidth: 2, lineStyle: LineStyle.Dashed, priceLineVisible: false, lastValueVisible: false, crosshairMarkerVisible: false, autoscaleInfoProvider: () => null,
      priceFormat: { type: "custom", formatter: (v: number) => fmtRef.current(v), minMove: 0.0001 } });
    const zones = new ZonePrimitive();
    main.attachPrimitive(zones);
    const markers = createSeriesMarkers(main, []);
    chartRef.current = { chart, main, est, zones, markers, priceLines: [] };
    const paint = () => {
      const C = themeOf(wrap);
      chart.applyOptions({
        layout: { textColor: C.axis, fontFamily: C.font },
        grid: { horzLines: { color: C.line } },
        crosshair: { vertLine: { color: C.line2, labelBackgroundColor: C.line2 }, horzLine: { color: C.line2, labelBackgroundColor: C.line2 } },
      });
      main.applyOptions({ color: C.series });
      est.applyOptions({ color: C.series + "8c" });
      zones.colors = { entry: C.zIn, exit: C.zOut };
    };
    paint();
    // 悬停浮层：光标所在时刻的价差与各副图两腿的值；拖线时或光标不在数据上时隐藏
    const onCrosshair = (param: MouseEventParams<Time>) => {
      const box = hoverTipRef.current, host = hostRef.current, time = param.time as number | undefined;
      if (!box || !host) return;
      if (time == null || !param.point || dragRef.current) { box.style.display = "none"; return; }
      const head = document.createElement("div");
      head.className = "h"; head.textContent = localLabel(time as Time, true);
      const rows = [head];
      const v = valueAt(main, time);
      if (v != null) {
        const est = seriesRef.current.find((p) => toTime(p.t) === time)?.est;
        rows.push(hoverRow(nameRef.current, [fmtRef.current(v) + (est ? ` (${t("估算")})` : "")]));
      }
      for (const [k, label] of INDICATORS) {
        const legs = indRef.current[k];
        if (!legs.length) continue;
        rows.push(hoverRow(label, legs.map(({ live, hist }, i): [0 | 1, string] => {
          const first = live.data()[0]?.time as number | undefined;
          const x = (first != null && time >= first ? valueAt(live, time) : null) ?? valueAt(hist, time);
          return [i ? 1 : 0, x == null ? "--" : indFmt(x)];
        })));
      }
      box.replaceChildren(...rows);
      box.style.display = "block";
      const gap = 14, w = box.offsetWidth, h = box.offsetHeight, { x, y } = param.point;
      box.style.left = `${x + gap + w > host.clientWidth ? Math.max(0, x - gap - w) : x + gap}px`;
      box.style.top = `${Math.max(0, Math.min(y + gap, host.clientHeight - h))}px`;
    };
    chart.subscribeCrosshairMove(onCrosshair);
    // 切换主题时只换颜色，不重建图表
    const themed = wrap.closest("[data-theme]");
    const mo = new MutationObserver(() => { paint(); setThemeTick((n) => n + 1); });
    if (themed) mo.observe(themed, { attributes: true, attributeFilter: ["data-theme"] });
    return () => { mo.disconnect(); chart.unsubscribeCrosshairMove(onCrosshair); chart.remove(); chartRef.current = null; indRef.current = { premium: [], funding: [] }; };
  }, []);

  /* 历史：来源、ID、周期或回看范围变化时加载一次；先画本地点，补齐完成后再替换一次 */
  useEffect(() => {
    const controller = new AbortController();
    setHistory(null); setPoints([]); setError(null);
    const win = windowOf(period, range);
    getSpreadHistory(source, id, period, controller.signal, win, "line")
      .then(async (h) => {
        const local = midSeries(h);
        if (controller.signal.aborted) return;
        setPoints(local); setHistory(h);
        // 本地为主；缺口估算失败（交易所不支持、超时）时只保留本地点，不影响图表。
        const filled = legs ? await fillGaps(local, win, stepMs, legs, controller.signal).catch(() => local) : local;
        if (controller.signal.aborted) return;
        setPoints(filled); setHistory(h);
      })
      .catch((reason: unknown) => { if (!isAbort(reason)) setError(t("价差历史读取失败")); });
    return () => controller.abort();
  }, [source, id, period, range, legKey]);

  /* 整段数据：只在历史或口径变化时 setData；实时点由下一个 effect 增量更新 */
  useEffect(() => {
    const c = chartRef.current;
    if (!c) return;
    const pts = points.map((p) => ({ ...p, v: conv(p.v) })).filter((p) => Number.isFinite(p.v));
    seriesRef.current = pts;
    // 折线会跨过空白点相连，所以两条序列都含全部点，用逐点颜色决定哪段可见（第 i 点的颜色画 i → i+1 这一段）：
    // 两端都是本地点的段画实线，碰到估算点的段画虚线。
    const touchesEst = (i: number) => Boolean(pts[i].est || pts[i + 1]?.est);
    const main: LineData<Time>[] = pts.map((p, i) => (touchesEst(i) ? { time: toTime(p.t), value: p.v, color: "transparent" } : { time: toTime(p.t), value: p.v }));
    const est: LineData<Time>[] = pts.map((p, i) => (touchesEst(i) ? { time: toTime(p.t), value: p.v } : { time: toTime(p.t), value: p.v, color: "transparent" }));
    c.main.setData(main); c.est.setData(est);
    setHasEst(pts.some((p) => p.est));
    if (pts.length) c.chart.timeScale().fitContent();
  }, [points, base, isRatio]);

  /* 实时中位价：同一周期改最后一点，进入新周期追加一点 */
  useEffect(() => {
    const c = chartRef.current, pts = seriesRef.current;
    if (!c || liveMid == null) return;
    const v = conv(liveMid);
    if (!Number.isFinite(v)) return;
    const last = pts[pts.length - 1], bucket = Math.floor(Date.now() / stepMs) * stepMs;
    const t = Math.max(last?.t ?? bucket, bucket);
    if (!last || t > last.t) pts.push({ t, v }); else pts[pts.length - 1] = { t, v };
    c.main.update({ time: toTime(t), value: v });
    if (!last) c.chart.timeScale().fitContent();
  }, [liveMid, points, base, isRatio, stepMs]);

  /* 入场 / 出场线、梯度档位与区间底色。梯度数组每次渲染都由父组件重新构造，按内容比较，避免价格线被反复删除重建。 */
  const stepsKey = JSON.stringify(lines.steps ?? null);
  useEffect(() => {
    const c = chartRef.current, wrap = wrapRef.current;
    if (!c || !wrap) return;
    const C = themeOf(wrap);
    linesRef.current = { entry: lines.entry, exit: lines.exit, steps: [...(lines.steps?.open ?? []), ...(lines.steps?.close ?? []), ...(lines.stop != null ? [lines.stop] : [])] };
    for (const l of c.priceLines) c.main.removePriceLine(l);
    c.priceLines = [];
    const add = (price: number, color: string, title: string, style: LineStyle, label: boolean) =>
      c.priceLines.push(c.main.createPriceLine({ price, color, title, lineStyle: style, lineWidth: 1, axisLabelVisible: label, axisLabelColor: C.bg, axisLabelTextColor: color }));
    const style = lines.preview ? LineStyle.SparseDotted : LineStyle.Dashed;
    if (lines.entry != null) add(lines.entry, C.entry, t("入"), style, true);
    if (lines.exit != null) add(lines.exit, C.exit, t("出"), style, true);
    if (lines.stop != null) add(lines.stop, C.down, t("损"), LineStyle.Dashed, true);
    lines.steps?.open.forEach((v, i) => add(v, C.entry, t("开{0}", [i + 2]), LineStyle.Dotted, false));
    lines.steps?.close.forEach((v, i) => add(v, C.exit, t("清{0}", [i + 2]), LineStyle.Dotted, false));
    c.zones.colors = { entry: C.zIn, exit: C.zOut };
    c.zones.set(lines.entry, lines.exit, [...(lines.steps?.open ?? []), ...(lines.steps?.close ?? [])], rawRatio);
  }, [lines.entry, lines.exit, lines.stop, lines.preview, stepsKey, rawRatio, themeTick]);

  /* 建 / 平 / 止损标记：落在该时刻所在周期的点上；同一周期同类只标一次 */
  useEffect(() => {
    const c = chartRef.current, wrap = wrapRef.current;
    if (!c || !wrap) return;
    const C = themeOf(wrap), have = new Set(seriesRef.current.filter((p) => !p.est).map((p) => p.t)), seen = new Set<string>();
    const list: SeriesMarker<Time>[] = [];
    for (const m of marks ?? []) {
      const at = Math.floor(m.t / stepMs) * stepMs, key = `${at}:${m.stop ? "stop" : m.open}`;
      if (!have.has(at) || seen.has(key)) continue;
      seen.add(key);
      list.push(m.stop ? { time: toTime(at), position: "aboveBar", shape: "square", color: C.down, text: t("止损") } : m.open ? { time: toTime(at), position: "belowBar", shape: "arrowUp", color: C.entry, text: t("建") } : { time: toTime(at), position: "aboveBar", shape: "arrowDown", color: C.exit, text: t("平") });
    }
    c.markers.setMarkers(list.sort((a, b) => (a.time as number) - (b.time as number)));
  }, [marks, points, base, isRatio, themeTick]);

  /* 指标：换策略时清空样本；收到新的实时值时记一笔，再按当前周期重画副图 */
  const syncIndicators = () => {
    for (const [k] of INDICATORS) indRef.current[k].forEach(({ live, hist }, i) => {
      const byBucket = new Map<number, number>();
      for (const p of samplesRef.current[k][i]) byBucket.set(Math.floor(p.t / stepMs) * stepMs, p.v);
      const liveData = [...byBucket].map(([t, v]) => ({ time: toTime(t), value: v }));
      live.setData(liveData);
      // 历史只画到第一个实时周期之前，再连到第一个实时点，让虚线与实线接上。
      const h = histRef.current[k][i], win = histWinRef.current, first = [...byBucket][0];
      if (!h?.points.length || !win) { hist.setData([]); return; }
      const before = first ? first[0] : Math.floor(Date.now() / stepMs) * stepMs + stepMs;
      const pts = (k === "funding" ? fundingSteps(h.points, stepMs, win.from, before) : premiumBuckets(h.points, stepMs, win.from, before)).filter((p) => p.t < before);
      if (first && pts.length) pts.push({ t: first[0], v: first[1] });
      hist.setData(pts.map((p) => ({ time: toTime(p.t), value: p.v })));
    });
  };
  useEffect(() => { samplesRef.current = emptySamples(); syncIndicators(); }, [source, id]);
  /* 指标历史：腿、周期、回看范围或勾选变化时按腿读取（只读适用资金费率的合约腿），读完重画副图 */
  const applicable = indicators ? indicators.map((l) => l.fundingApplicable).join() : "";
  useEffect(() => {
    histRef.current = emptyHist(); setHistStatus(emptyStatus());
    if (!legs || !indicators) { histWinRef.current = null; syncIndicators(); return; }
    const controller = new AbortController(), win = windowOf(period, range);
    histWinRef.current = win;
    for (const [k] of INDICATORS) {
      if (!shown[k]) continue;
      legs.forEach((leg, i) => {
        if (!indicators[i].fundingApplicable) return;
        loadRateHistory(leg, k, win.from, win.to, controller.signal).then((h) => {
          if (controller.signal.aborted) return;
          histRef.current[k][i] = h;
          setHistStatus((prev) => { const next = { ...prev, [k]: [...prev[k]] as [RateHistoryStatus | null, RateHistoryStatus | null] }; next[k][i] = h.status; return next; });
          syncIndicators();
        }).catch(() => undefined);
      });
    }
    syncIndicators();
    return () => controller.abort();
  }, [legKey, period, range, shown.premium, shown.funding, applicable]);
  const indValues: Record<Indicator, [number | null, number | null]> = {
    premium: [indicators?.[0].premiumIndex ?? null, indicators?.[1].premiumIndex ?? null],
    funding: [indicators?.[0].fundingRate ?? null, indicators?.[1].fundingRate ?? null],
  };
  useEffect(() => {
    const now = Date.now();
    for (const [k] of INDICATORS) indValues[k].forEach((v, i) => {
      if (v == null || !Number.isFinite(v)) return;
      const list = samplesRef.current[k][i];
      list.push({ t: now, v: v * 100 });
      if (list.length > MAX_SAMPLES) list.splice(0, list.length - MAX_SAMPLES);
    });
    syncIndicators();
  }, [...indValues.premium, ...indValues.funding, stepMs]);
  /* 指标副图：勾选变化或换主题时重建；主图固定在第 0 个窗格 */
  const hasIndicators = Boolean(indicators);
  useEffect(() => {
    const c = chartRef.current, wrap = wrapRef.current;
    if (!c || !wrap) return;
    for (const [k] of INDICATORS) { for (const { live, hist } of indRef.current[k]) { c.chart.removeSeries(hist); c.chart.removeSeries(live); } indRef.current[k] = []; }
    while (c.chart.panes().length > 1) c.chart.removePane(c.chart.panes().length - 1);
    if (!hasIndicators) return;
    const C = themeOf(wrap);
    for (const [k] of INDICATORS) {
      if (!shown[k]) continue;
      const pane = c.chart.panes().length;
      const priceFormat = { type: "custom" as const, formatter: indFmt, minMove: 0.000001 };
      indRef.current[k] = [C.up, C.down].map((color, i) => ({
        // 历史：虚线、无圆点；资金费率为已结算阶梯线。
        hist: c.chart.addSeries(LineSeries, { color: color + "b3", lineWidth: 1, lineStyle: LineStyle.Dashed, lineType: k === "funding" ? LineType.WithSteps : LineType.Simple,
          priceLineVisible: false, lastValueVisible: false, crosshairMarkerRadius: 2, priceFormat }, pane),
        live: c.chart.addSeries(LineSeries, { color, lineWidth: 1, pointMarkersVisible: true, pointMarkersRadius: 2, priceLineVisible: false, lastValueVisible: true, crosshairMarkerRadius: 3, title: i ? "B" : "A", priceFormat }, pane),
      }));
      c.chart.panes()[pane]?.setStretchFactor(PANE_STRETCH);
    }
    syncIndicators();
  }, [shown.premium, shown.funding, hasIndicators, themeTick]);
  /** 最早一笔指标样本的时间；还没收到时为 null。 */
  const firstSample = () => {
    const ts = INDICATORS.flatMap(([k]) => samplesRef.current[k].map((list) => list[0]?.t)).filter((t): t is number => t != null);
    return ts.length ? Math.min(...ts) : null;
  };
  const toggle = (k: Indicator) => setShown((prev) => {
    const next = { ...prev, [k]: !prev[k] };
    try { localStorage.setItem(SHOWN_KEY, JSON.stringify(next)); } catch { /* 无痕窗口等不可写时只在本页生效 */ }
    return next;
  });

  /* 拖动入场 / 出场线：靠近线时暂停图表的平移缩放，按下后锁定纵轴，拖动中只回传数值 */
  const yOf = (clientY: number) => clientY - (hostRef.current?.getBoundingClientRect().top ?? 0);
  const near = (clientY: number): "entry" | "exit" | null => {
    const c = chartRef.current;
    if (!c || !onDrag) return null;
    for (const f of ["entry", "exit"] as const) {
      const v = lines[f], y = v == null ? null : c.main.priceToCoordinate(v);
      if (y != null && Math.abs(y - yOf(clientY)) <= 6) return f;
    }
    return null;
  };
  const setHover = (on: boolean) => {
    if (hoverRef.current === on) return;
    hoverRef.current = on;
    chartRef.current?.chart.applyOptions({ handleScroll: !on, handleScale: !on });
    if (wrapRef.current) wrapRef.current.style.cursor = on ? "ns-resize" : "";
  };
  /** 拖线取整：可见纵轴范围约 1/100 的整齐步长。 */
  const snap = (v: number) => {
    const c = chartRef.current, h = c?.chart.panes()[0]?.getHeight() ?? 0;
    const top = c?.main.coordinateToPrice(0), bottom = c?.main.coordinateToPrice(h);
    if (top == null || bottom == null) return v;
    const raw = Math.abs(top - bottom) / 100, mag = 10 ** Math.floor(Math.log10(raw)), step = (raw / mag >= 5 ? 5 : raw / mag >= 2 ? 2 : 1) * mag;
    return Number((Math.round(v / step) * step).toPrecision(8));
  };
  const empty = points.length < 2 && (liveMid == null || !Number.isFinite(conv(liveMid))) ? (error ?? (history ? t("暂无价差历史") : null)) : null;
  return (<>
    {indicators ? <IndicatorBar legs={indicators} shown={shown} since={firstSample()} status={histStatus} onToggle={toggle} /> : null}
    <div className="wb-chart" ref={wrapRef}
      onPointerDownCapture={(e) => {
        const f = near(e.clientY), c = chartRef.current;
        if (!f || !c) return;
        e.preventDefault(); e.stopPropagation();
        (e.currentTarget as Element).setPointerCapture(e.pointerId);
        dragRef.current = f;
        c.chart.priceScale("right").applyOptions({ autoScale: false });
      }}
      onPointerMove={(e) => {
        const f = dragRef.current, c = chartRef.current;
        if (!f || !c) { setHover(near(e.clientY) != null); return; }
        const raw = c.main.coordinateToPrice(yOf(e.clientY));
        if (raw == null) return;
        const v = snap(raw);
        onDrag?.(f, v);
        const tip = tipRef.current;
        if (tip) { tip.style.display = "block"; tip.style.top = `${yOf(e.clientY) - 30}px`; tip.style.left = "12px"; tip.textContent = t("{0} {1} · 松开后点「保存」生效", [f === "entry" ? t("入场线") : t("出场线"), fmt(v)]); }
      }}
      onPointerUp={() => {
        if (!dragRef.current) return;
        dragRef.current = null;
        chartRef.current?.chart.priceScale("right").applyOptions({ autoScale: true });
        if (tipRef.current) tipRef.current.style.display = "none";
      }}
      onPointerLeave={() => { if (!dragRef.current) setHover(false); }}>
      <div className="lw" ref={hostRef} role="img" aria-label={t("价差走势：中位价差与入场 / 出场线")} />
      {hasEst && !empty ? <div className="note">{t("虚线：本地无数据，按交易所成交价估算，非可成交{0}", [(isRatio ? t("比值") : t("价差")).toLowerCase()])}</div> : null}
      {empty ? <div className="empty">{empty}</div> : points.length < 2 && !history && !error ? <SkGroup label={t("正在读取价差历史")} className="sk-chart"><Sk w="100%" h="100%" r={6} /></SkGroup> : null}
      <div className="tip" ref={tipRef} />
      <div className="tip hover" ref={hoverTipRef} />
    </div>
  </>);
}
