//! 利润页的累计曲线（TradingView lightweight-charts）：基线面积图以 0 为界，盈利段用涨色、亏损段用跌色；
//! 同图底部叠加按北京时间的每日净收益柱。十字光标移动时把所在点交给调用方（页面大字随之“回放”），
//! 调用方传入 focusT 时把十字光标移到该时刻（回合列表悬停联动）。
//! 数据每次变化整体替换（点数为回合数，量很小）；主题切换只改颜色。不负责读取与汇总数据。
import { useEffect, useRef } from "react";
import {
  BaselineSeries, ColorType, CrosshairMode, HistogramSeries, LineStyle, TickMarkType, createChart,
  type IChartApi, type ISeriesApi, type Time, type UTCTimestamp,
} from "lightweight-charts";
import { beijingDayStart } from "./profitModel";

const toTime = (ms: number) => Math.floor(ms / 1000) as UTCTimestamp;
const BJ = new Intl.DateTimeFormat("zh-CN", { timeZone: "Asia/Shanghai", month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false });
const BJ_DAY = new Intl.DateTimeFormat("zh-CN", { timeZone: "Asia/Shanghai", month: "numeric", day: "numeric" });
const label = (t: Time, withTime: boolean) => (withTime ? BJ : BJ_DAY).format(new Date((t as number) * 1000));

function themeOf(el: HTMLElement) {
  const css = getComputedStyle(el), c = (n: string) => css.getPropertyValue(n).trim();
  return { text: c("--text"), line: c("--line"), line2: c("--line-2"), up: c("--up"), down: c("--down"), upWeak: c("--up-weak"), downWeak: c("--down-weak"), font: c("--font-num") };
}

export function ProfitCurve({ curve, daily, digits, focusT, onHover }: {
  curve: Array<{ t: number; v: number }>;
  daily: Array<{ day: string; net: number }>;
  digits: number;
  focusT: number | null;
  onHover: (t: number | null) => void;
}) {
  const wrapRef = useRef<HTMLDivElement>(null);
  const hostRef = useRef<HTMLDivElement>(null);
  const ref = useRef<{ chart: IChartApi; line: ISeriesApi<"Baseline">; bars: ISeriesApi<"Histogram"> } | null>(null);
  const hoverRef = useRef(onHover);
  hoverRef.current = onHover;
  const digitsRef = useRef(digits);
  digitsRef.current = digits;
  const dailyRef = useRef(daily);
  dailyRef.current = daily;
  const curveRef = useRef(curve);
  curveRef.current = curve;
  /** 按当前主题上色并重设每日柱（柱色随正负与主题变化）。 */
  const paintRef = useRef(() => {});

  useEffect(() => {
    const host = hostRef.current, wrap = wrapRef.current;
    if (!host || !wrap) return;
    const fmt = (v: number) => `${v > 0 ? "+" : ""}${v.toFixed(digitsRef.current)}`;
    const chart = createChart(host, {
      autoSize: true,
      layout: { background: { type: ColorType.Solid, color: "transparent" }, fontSize: 11, attributionLogo: false },
      grid: { vertLines: { visible: false } },
      rightPriceScale: { borderVisible: false, scaleMargins: { top: 0.12, bottom: 0.26 } },
      timeScale: { borderVisible: false, timeVisible: true, secondsVisible: false, rightOffset: 3, fixLeftEdge: true,
        tickMarkFormatter: (t: Time, type: TickMarkType) => label(t, type > TickMarkType.DayOfMonth) },
      localization: { locale: "zh-CN", timeFormatter: (t: Time) => label(t, true), priceFormatter: fmt },
      crosshair: { mode: CrosshairMode.Magnet, horzLine: { visible: false, labelVisible: false } },
      handleScroll: false, handleScale: false,
    });
    const line = chart.addSeries(BaselineSeries, { baseValue: { type: "price", price: 0 }, lineWidth: 2, priceLineVisible: false, lastValueVisible: true,
      crosshairMarkerRadius: 4, priceFormat: { type: "custom", formatter: fmt, minMove: 1e-8 } });
    const bars = chart.addSeries(HistogramSeries, { priceScaleId: "daily", priceLineVisible: false, lastValueVisible: false, base: 0 });
    chart.priceScale("daily").applyOptions({ scaleMargins: { top: 0.8, bottom: 0 }, visible: false });
    ref.current = { chart, line, bars };
    chart.subscribeCrosshairMove((p) => hoverRef.current(p.time == null || !p.point ? null : (p.time as number) * 1000));
    const paint = () => {
      const C = themeOf(wrap);
      chart.applyOptions({
        layout: { textColor: C.text, fontFamily: C.font },
        grid: { horzLines: { color: C.line } },
        crosshair: { vertLine: { color: C.line2, style: LineStyle.Dashed, labelBackgroundColor: C.line2 } },
      });
      line.applyOptions({
        topLineColor: C.up, topFillColor1: C.upWeak.replace(/[\d.]+\)$/, ".32)"), topFillColor2: C.upWeak.replace(/[\d.]+\)$/, ".02)"),
        bottomLineColor: C.down, bottomFillColor1: C.downWeak.replace(/[\d.]+\)$/, ".02)"), bottomFillColor2: C.downWeak.replace(/[\d.]+\)$/, ".32)"),
      });
      // 每日柱画在当天正午所在的时间格上，一天一根
      const up = C.upWeak.replace(/[\d.]+\)$/, ".6)"), down = C.downWeak.replace(/[\d.]+\)$/, ".6)");
      const grid = curveRef.current;
      bars.setData(dailyRef.current.flatMap((d) => {
        const noon = beijingDayStart(d.day) + 43_200_000;
        const cell = [...grid].reverse().find((p) => p.t <= noon);
        return cell ? [{ time: toTime(cell.t), value: d.net, color: d.net >= 0 ? up : down }] : [];
      }).filter((x, i, all) => i === 0 || x.time !== all[i - 1].time));
    };
    paintRef.current = paint;
    paint();
    const themed = wrap.closest("[data-theme]");
    const mo = new MutationObserver(paint);
    if (themed) mo.observe(themed, { attributes: true, attributeFilter: ["data-theme"] });
    return () => { mo.disconnect(); chart.remove(); ref.current = null; };
  }, []);

  useEffect(() => {
    const c = ref.current;
    if (!c) return;
    c.line.setData(curve.map((p) => ({ time: toTime(p.t), value: p.v })));
    paintRef.current();
    c.chart.timeScale().fitContent();
  }, [curve, daily]);

  useEffect(() => {
    const c = ref.current;
    if (!c) return;
    c.line.applyOptions({ priceFormat: { type: "custom", formatter: (v: number) => `${v > 0 ? "+" : ""}${v.toFixed(digits)}`, minMove: 1e-8 } });
  }, [digits]);

  useEffect(() => {
    const c = ref.current;
    if (!c) return;
    if (focusT == null) { c.chart.clearCrosshairPosition(); return; }
    const point = [...curve].reverse().find((p) => p.t <= focusT);
    if (point) c.chart.setCrosshairPosition(point.v, toTime(point.t), c.line);
  }, [focusT, curve]);

  return <div ref={wrapRef} className="pf-chart"><div ref={hostRef} className="pf-chart-host" /></div>;
}
