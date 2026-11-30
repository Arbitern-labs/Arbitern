//! 回合分享卡：利润页点回合流水的一行后，在变暗的背景上直接显示这一轮的晒单卡片，可截图或点「保存图片」导出 PNG 分享。
//! 卡片内容：Arbitern 标志、币对、本轮收益率大字、金额、持有时长；底部是两腿交易所图标与名称和一句产品介绍。
//! 输入是 profitModel 的 `ProfitRound` 与计价币；配色跟随控制台主题；卡片是普通 DOM，按 640×800 设计稿等比缩放。
//! 卡片下方按钮可分别隐藏收益率与金额，「保存图片」用 html-to-image 把当前卡片按 1280px 宽导出下载；只能用 × 或 Esc 关闭。收益率 = 净收益 ÷ 两腿开仓名义金额的平均值，不年化。
//! 不负责利润口径本身，也不读写后端。
import { type CSSProperties, useEffect, useRef, useState } from "react";
import { toPng } from "html-to-image";
import aster from "../assets/exchanges/aster.webp";
import binance from "../assets/exchanges/binance.webp";
import bitget from "../assets/exchanges/bitget.webp";
import bybit from "../assets/exchanges/bybit.webp";
import gate from "../assets/exchanges/gate.webp";
import hyperliquid from "../assets/exchanges/hyperliquid.webp";
import okx from "../assets/exchanges/okx.webp";
import { arbiternMarketName } from "../hedgingModel";
import type { ProfitRound } from "./profitModel";
import { t } from "../i18n";

const ICONS: Record<string, string> = { aster, binance, bitget, bybit, gate, "gate-crossex": gate, hyperliquid, okx };
// 背景装饰曲线（设计稿坐标 640×800），放在卡片中下部，底部信息区落在均匀的填充上
const RISE = "M0 596 C 90 590, 140 560, 220 566 S 360 530, 430 500 S 560 452, 640 422";
const FALL = "M0 500 C 100 494, 160 524, 240 530 S 380 518, 450 554 S 560 578, 640 584";

// 涨跌色与曲线透明度只在这里定义：曲线直接用实际值（导出图片时 SVG 子元素拿不到 CSS 变量），文字经 --tone 引用
const TONE = {
  dark: { up: "#2fcf8b", down: "#f0565d", fill: 0.08, line: 0.45 },
  light: { up: "#12a36b", down: "#d3333b", fill: 0.06, line: 0.35 },
} as const;

const signed = (v: number, digits: number) => `${v > 0 ? "+" : v < 0 ? "−" : ""}${Math.abs(v).toFixed(digits)}`;
const venueKey = (market: string) => market.replace(/-(spot|futures|stock)$/, "");
const venueName = (market: string) => arbiternMarketName(market).split(" · ")[0];

function holdText(ms: number): string {
  const m = Math.max(0, Math.round(ms / 60_000));
  if (m < 60) return t("持有 {0} 分钟", [m]);
  const h = Math.floor(m / 60);
  return h < 48 ? t("持有 {0} 小时 {1} 分", [h, m % 60]) : t("持有 {0} 天 {1} 小时", [Math.floor(h / 24), h % 24]);
}

/** 收益率（百分数），缺开仓名义金额时为 null。 */
export function roundReturn(round: ProfitRound): number | null {
  return round.notional > 0 ? (round.net / round.notional) * 100 : null;
}

export function ShareCardDialog({ theme, round, currency, onClose }: { theme: "dark" | "light"; round: ProfitRound; currency: string; onClose: () => void }) {
  const [showRate, setShowRate] = useState(true);
  const [showAmount, setShowAmount] = useState(true);
  const [saving, setSaving] = useState(false);
  const cardRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); e.stopImmediatePropagation(); onClose(); } };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  const win = round.net >= 0;
  const curve = win ? RISE : FALL;
  const rate = roundReturn(round);
  const palette = TONE[theme], tone = win ? palette.up : palette.down;

  const save = async () => {
    const el = cardRef.current;
    if (!el || saving) return;
    setSaving(true);
    try {
      // 导出成直角无阴影的 1280px 宽图，避免透明圆角在社交平台上显示成黑边
      const url = await toPng(el, { pixelRatio: 1280 / el.offsetWidth, style: { borderRadius: "0", boxShadow: "none" } });
      const a = document.createElement("a");
      a.href = url;
      a.download = `arbitern-${round.name.replace(/[^\w-]+/g, "")}-${new Date(round.closeTime).toISOString().slice(0, 10)}.png`;
      a.click();
    } catch (err) {
      console.error("share card export failed", err);
      window.alert(t("保存图片失败"));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="wbp" data-theme={theme} style={{ display: "contents" }}>
      <div className="scrim pf-share" style={{ zIndex: 70 }}>
        <div className="pf-share-box">
          <div ref={cardRef} className="pf-sc" data-theme={theme} style={{ "--tone": tone } as CSSProperties} role="img" aria-label={t("{0} 回合分享图", [round.name])}>
            <svg className="pf-sc-curve" viewBox="0 0 640 800" aria-hidden="true">
              {/* 用属性而非类样式：导出图片时 html-to-image 整体复制 SVG，子元素的类样式会丢失 */}
              <path fill={tone} fillOpacity={palette.fill} d={`${curve} L 640 800 L 0 800 Z`} />
              <path fill="none" stroke={tone} strokeOpacity={palette.line} strokeWidth={3} d={curve} />
            </svg>
            <div className="pf-sc-in">
            <div className="pf-sc-brand"><span className="pf-sc-mark" />ARBITERN</div>
            <div className="pf-sc-main">
              <div className="pf-sc-title"><b>{round.name}</b>{showRate ? <span>{t("本轮收益率")}</span> : null}</div>
              {showRate ? <div className="pf-sc-rate">{rate == null ? "--" : `${signed(rate, 2)}%`}</div> : null}
              {showAmount ? <div className="pf-sc-amount">{signed(round.net, Math.abs(round.net) >= 0.01 ? 2 : 4)}<span>{currency}</span></div> : null}
              <div className="pf-sc-hold">{holdText(round.closeTime - round.openTime)}</div>
            </div>
            <div className="pf-sc-foot">
              <div>
                <div className="pf-sc-venues">
                  {round.markets.map((market, i) => (
                    <span key={i}>
                      {i > 0 ? <i>⇄</i> : null}
                      {ICONS[venueKey(market)] ? <img src={ICONS[venueKey(market)]} alt="" /> : null}
                      {venueName(market)}
                    </span>
                  ))}
                </div>
                <div className="pf-sc-tag">{t("跨所价差与资金费套利引擎")}</div>
              </div>
            </div>
            </div>
          </div>
          <div className="pf-share-bar">
            <button type="button" className="pf-pill" onClick={() => setShowRate((v) => !v)}>{showRate ? t("隐藏收益率") : t("显示收益率")}</button>
            <button type="button" className="pf-pill" onClick={() => setShowAmount((v) => !v)}>{showAmount ? t("隐藏金额") : t("显示金额")}</button>
            <button type="button" className="pf-pill pf-share-save" onClick={save} disabled={saving}>{saving ? t("保存中…") : t("保存图片")}</button>
            <button type="button" className="pf-pill pf-share-close" onClick={onClose} title={t("关闭")} aria-label={t("关闭")}>
              <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 4l8 8M12 4l-8 8" /></svg>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
