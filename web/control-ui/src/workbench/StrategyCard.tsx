//! 卡片墙上的一张策略卡片：上半部为开仓 / 清仓两侧价差（分别取 bid / ask，不显示中位值）、一句话状态与入 / 出线，中部为 A / B 两腿对照（持仓、名义、资金费），
//! 下部醒目的盈亏行与成交价差 / 强平距离 / 规模上限三项指标，底部一键开仓 / 清仓；入 / 出线在大号价差下单独一行。点卡片空白处选中并打开详情；开关与操作按钮不触发选中。
//! 右键或标题的 ⋯ 打开更多操作菜单；行情暂时没有更新时只把价差置灰。
//! 确认面板从卡片底部向上覆盖：确认键放在与触发键相反的一侧，弹出 0.4 秒内的点击不生效，5 秒不确认自动取消，Esc 取消。
import { memo, useEffect, useRef, useState, type DragEvent } from "react";
import type { HedgingRecord } from "../api/contracts";
import { bpsText, closeDisplayLeg, countdownText, executedHint, executedText, isManualClose, moneyText, positionQuantityText, qtyText, signedText, type CardView, type LegView } from "./cardModel";
import { isOneClickOpen, oneClickOpenBlock } from "./oneClick";
import { t } from "../i18n";

export interface CardActions {
  onSelect: (id: string) => void;
  /** 打开卡片的更多操作菜单（右键或 ⋯），坐标为屏幕位置。 */
  onMenu: (id: string, x: number, y: number) => void;
  onToggle: (record: HedgingRecord) => void;
  onOneClick: (record: HedgingRecord, kind: "open" | "close") => void;
}

/** 卡片标题右侧的 ⋯：与右键相同的更多操作菜单。 */
function MoreButton({ id, onMenu }: { id: string; onMenu: CardActions["onMenu"] }) {
  return <button type="button" className="wmore" aria-label={t("更多操作")} title={t("更多操作")}
    onClick={(e) => { e.stopPropagation(); const r = e.currentTarget.getBoundingClientRect(); onMenu(id, r.left, r.bottom + 2); }}>⋯</button>;
}

function StatusToggle({ record, busy, onToggle }: { record: HedgingRecord; busy: boolean; onToggle: CardActions["onToggle"] }) {
  const closing = isManualClose(record);
  const status = closing ? "disabled" : record.hedging.status;
  const on = status !== "disabled";
  return (
    <button type="button" className={`tgl mini ${on ? "on" : ""}`} role="switch" aria-checked={on} disabled={busy || closing}
      title={closing ? t("正在平掉全部仓位，完成后保持暂停") : on ? t("暂停策略（保留已有仓位）") : t("启用策略")} onClick={(e) => { e.stopPropagation(); onToggle(record); }}>
      <i /><span>{status === "running" ? t("运行") : status === "reduce-only" ? t("只减仓") : t("暂停")}</span>
    </button>
  );
}

function Confirm({ view, kind, onOk, onCancel }: { view: CardView; kind: "open" | "close"; onOk: () => void; onCancel: () => void }) {
  const opened = useRef(Date.now());
  useEffect(() => {
    const timer = window.setTimeout(onCancel, 5000);
    const esc = (e: KeyboardEvent) => { if (e.key === "Escape") { e.stopPropagation(); onCancel(); } };
    window.addEventListener("keydown", esc, true);
    return () => { window.clearTimeout(timer); window.removeEventListener("keydown", esc, true); };
  }, [onCancel]);
  const open = kind === "open";
  const [a, b] = view.legs;
  const legMax = Math.max(a.notional ?? 0, b.notional ?? 0);
  const rem = view.maxNotional == null ? null : Math.max(0, view.maxNotional - legMax);
  const line = (leg: typeof a, side: string, qty: number | null, showMissing = false) => (
    <div className="cl"><span className={`legtag ${leg.marker.toLowerCase()}`}>{leg.marker}</span><span>{side}</span>
      <b className="num">{qty == null ? (showMissing ? "--" : "") : `${qtyText(qty)} ${leg.base}`}</b><span className="cv">{leg.short}</span></div>
  );
  const cancel = <button type="button" className="btn ghost sm" onClick={onCancel} title={t("也可以按 Esc")}>{t("取消")}</button>;
  const go = <button type="button" className="btn sm go" onClick={() => { if (Date.now() - opened.current >= 400) onOk(); }}>{open ? t("确认开仓") : t("确认清仓")}</button>;
  return (
    <div className={`wb-conf ${kind}`} role="alertdialog" aria-label={open ? t("确认开仓") : t("确认清仓")} onClick={(e) => e.stopPropagation()}>
      <div className="ct"><b>{open ? t("开仓至规模上限") : t("清仓 {0}", [view.name])}</b>
        <span>{open ? (rem == null ? "" : t("还可开约 {0} {1}", [moneyText(rem, 0), view.quote])) : t("两腿全部平掉")}</span></div>
      {open ? <>{line(a, t("买入"), null)}{line(b, t("卖出"), null)}</>
        : <>{line(a, t("卖出"), a.quantity, true)}{line(b, t("买回"), b.quantity, true)}</>}
      {/* 确认键与触发键在相反一侧：连点两下不会落到确认上 */}
      <div className="cb">{open ? <>{cancel}{go}</> : <>{go}{cancel}</>}</div>
      <i className="timer" aria-hidden="true" />
    </div>
  );
}

function Actions({ record, view, actions, busy }: { record: HedgingRecord; view: CardView; actions: CardActions; busy: boolean }) {
  const [confirm, setConfirm] = useState<"open" | "close" | null>(null);
  const oc = isOneClickOpen(record);
  const openBlock = oc ? null : oneClickOpenBlock(record);
  const closeBlock = view.hasPosition ? null : t("空仓，没有可清的仓位");
  const closeLeg = closeDisplayLeg(view.legs);
  return (
    <div className="wb-acts" onClick={(e) => e.stopPropagation()}>
      <span className="slot" title={openBlock ?? undefined}>
        <button type="button" className="act open" disabled={busy || oc || openBlock != null} onClick={() => setConfirm("open")}>
          {oc ? <><span className="spin" />{t("一键开仓中")}</> : <>{t("开仓")}<small>{t("至上限")}</small></>}
        </button>
      </span>
      <span className="slot" title={closeBlock ?? undefined}>
        <button type="button" className="act close" disabled={busy || closeBlock != null} onClick={() => setConfirm("close")}>
          
          {t("清仓")}{view.hasPosition ? <small>{positionQuantityText(closeLeg)}</small> : null}
        </button>
      </span>
      {confirm ? <Confirm view={view} kind={confirm} onCancel={() => setConfirm(null)}
        onOk={() => { setConfirm(null); actions.onOneClick(record, confirm); }} /> : null}
    </div>
  );
}

/** 一条腿的下次资金费率与结算周期；策略卡片与只看卡片共用。 */
function Funding({ leg }: { leg: LegView }) {
  return leg.fundingRate == null
    ? <i>{leg.fundingApplicable ? "--" : leg.market.endsWith("-spot") ? t("现货无") : t("无")}</i>
    : <span title={t("下次结算 {0}", [countdownText(leg.nextSettle, Date.now())])}><span className={leg.fundingRate > 0 ? "up" : leg.fundingRate < 0 ? "down" : ""}>{signedText(leg.fundingRate * 100, 4)}%</span><i>/{leg.fundingHours == null ? "--" : `${Number(leg.fundingHours.toFixed(2))}h`}</i></span>;
}

// 实开 / 实清紧跟设定的入 / 出，没有成交时不占位。
function Actual({ record, side }: { record: HedgingRecord; side: "open" | "close" }) {
  const text = executedText(record, side);
  return text === "--" ? null : <span className="mute" title={executedHint(record)}>{side === "open" ? t("（实开 {0}）", [text]) : t("（实清 {0}）", [text])}</span>;
}

/** 卡片墙共享的拖拽处理（引用稳定，按卡片 id 调用）；拖拽中的状态单独以标量传入。 */
export type CardDrag = {
  start: (id: string, e: DragEvent) => void;
  over: (id: string, e: DragEvent) => void;
  drop: (id: string, e: DragEvent) => void;
  end: () => void;
};
export type DropMark = "" | "drop-before" | "drop-after";

export const StrategyCard = memo(function StrategyCard({ record, view, selected, dense, busy, actions, dnd, dragging, mark }: {
  record: HedgingRecord;
  view: CardView;
  selected: boolean;
  dense: boolean;
  busy: boolean;
  actions: CardActions;
  dnd: CardDrag;
  dragging: boolean;
  mark: DropMark;
}) {
  const [a, b] = view.legs;
  const oc = isOneClickOpen(record);
  return (
    <article className={`wb-card ${selected ? "sel" : ""} ${view.diagnostic ? "err" : ""} ${mark} ${dragging ? "dragging" : ""}`}
      tabIndex={0} draggable aria-label={t("{0} {1} 对 {2}", [view.name, a.short, b.short])}
      onClick={() => actions.onSelect(view.id)} onKeyDown={(e) => { if (e.key === "Enter" && e.target === e.currentTarget) actions.onSelect(view.id); }}
      onDragStart={(e) => dnd.start(view.id, e)} onDragOver={(e) => dnd.over(view.id, e)} onDrop={(e) => dnd.drop(view.id, e)} onDragEnd={dnd.end}
      onContextMenu={(e) => { e.preventDefault(); actions.onMenu(view.id, e.clientX, e.clientY); }}>
      <header className="ch">
        <StatusToggle record={record} busy={busy} onToggle={actions.onToggle} />
        <div className="cname"><b>{view.name}</b><span>{a.short} ⇄ {b.short}</span></div>
        {view.ratio ? <span className="tag">{t("比值")}</span> : null}
        <MoreButton id={view.id} onMenu={actions.onMenu} />
      </header>
      {/* 行情暂时没有更新（一腿没有新盘口）时只把价差置灰，不另加文字 */}
      <div className="ctop">
        {/* 开仓侧（A 卖一 / B 买一）与清仓侧（A 买一 / B 卖一）分开显示，不再合成中位值 */}
        <div className="cv">
          <div className={`v ${view.stale ? "mute" : view.entryHit ? "acc" : ""}`} title={t("开仓侧：买入 A 取 A 卖一（ask），卖出 B 取 B 买一（bid）")}><i>{t("开")}</i>{view.ratio ? view.ratioText?.open : bpsText(view.openBps)}</div>
          <div className={`v ${view.stale ? "mute" : view.exitHit ? "exi" : ""}`} title={t("清仓侧：卖出 A 取 A 买一（bid），买回 B 取 B 卖一（ask）")}><i>{t("清")}</i>{view.ratio ? view.ratioText?.close : bpsText(view.closeBps)}</div>
        </div>
        <div className="cs">
          <span className={`st ${oc ? "acc" : view.state.tone}`} title={view.state.text}>{oc ? t("一键开仓中") : view.state.text}</span>
        </div>
      </div>
      {!dense && !oc ? <div className="cth"><span>{t("入")} {view.ratio ? view.ratioText?.entry : bpsText(view.entryBps)}<Actual record={record} side="open" /></span><span><span className={view.exitNote?.skipped ? "warn" : ""} title={view.exitNote?.text}>{t("出")} {view.ratio ? view.ratioText?.liveExit : bpsText(view.liveExitBps)}{view.exitNote?.skipped ? " ⚠" : ""}</span><Actual record={record} side="close" /></span></div> : null}
      {!dense && !oc && view.hasPosition && view.exitNote?.skipped ? <div className="cth warn" title={view.exitNote.text}>{view.exitNote.skipped}</div> : null}
      <div className="wb-legs">
        <span className="h">{view.hasPosition ? <span className="pill ok">{t("有持仓")}</span> : null}</span>
        <span className="c h"><span className="legtag a">A</span>{a.short}</span>
        <span className="c h"><span className="legtag b">B</span>{b.short}</span>
        <span className="k">{t("持仓")}</span><span className="c">{positionQuantityText(a)}</span><span className="c">{positionQuantityText(b)}</span>
        <span className="k">{t("名义")}</span><span className="c">{view.hasPosition ? <>{moneyText(a.notional, 0)} <i>{view.quote}</i></> : "--"}</span><span className="c">{view.hasPosition ? <>{moneyText(b.notional, 0)} <i>{view.quote}</i></> : "--"}</span>
        <span className="k">{t("资金费")}</span><span className="c"><Funding leg={a} /></span><span className="c"><Funding leg={b} /></span>
      </div>
      <div className="wb-kv">
        <div className="pnl"><span className="k">{t("盈亏")}</span><span className={`v ${view.roundProfit == null ? "" : view.roundProfit > 0 ? "up" : view.roundProfit < 0 ? "down" : ""}`}>{view.roundProfit == null ? "--" : <>{signedText(view.roundProfit)} <i>{view.quote}</i></>}</span></div>
        <div><span className="k">{t("强平距离")}</span><span className={`v ${view.liqDistance != null && view.liqDistance < 0.2 ? "warn" : ""}`}>{view.liqDistance == null ? "--" : `${(view.liqDistance * 100).toFixed(1)}%`}</span></div>
        <div title={t("单腿限额，两腿合计为 2 倍")}><span className="k">{t("规模上限")}</span><span className="v">{moneyText(view.maxNotional, 0)} <i>{t("/腿")}</i></span></div>
      </div>
      {view.diagnostic ? <div className="alert err">{view.diagnostic}</div> : null}
      <Actions record={record} view={view} actions={actions} busy={busy} />
    </article>
  );
});

/** 只看行情、还没有规则的价差卡片：虚线边框，没有运行开关与仓位，资金费与策略卡片相同，开仓 / 清仓不可用。点卡片打开详情，在详情里“设置规则”。 */
export const WatchCard = memo(function WatchCard({ view, selected, dense, onSelect, onMenu, dnd, dragging, mark }: {
  view: CardView;
  selected: boolean;
  dense: boolean;
  onSelect: (id: string) => void;
  onMenu: CardActions["onMenu"];
  dnd: CardDrag;
  dragging: boolean;
  mark: DropMark;
}) {
  const [a, b] = view.legs;
  return (
    <article className={`wb-card watch ${selected ? "sel" : ""} ${view.diagnostic ? "err" : ""} ${mark} ${dragging ? "dragging" : ""}`}
      tabIndex={0} draggable aria-label={t("{0} {1} 对 {2}，只看行情", [view.name, a.short, b.short])}
      onClick={() => onSelect(view.id)} onKeyDown={(e) => { if (e.key === "Enter" && e.target === e.currentTarget) onSelect(view.id); }}
      onDragStart={(e) => dnd.start(view.id, e)} onDragOver={(e) => dnd.over(view.id, e)} onDrop={(e) => dnd.drop(view.id, e)} onDragEnd={dnd.end}
      onContextMenu={(e) => { e.preventDefault(); onMenu(view.id, e.clientX, e.clientY); }}>
      <header className="ch">
        <span className="cst" title={t("没有规则，只订阅行情")}>{t("只看行情")}</span>
        <div className="cname"><b>{view.name}</b><span>{a.short} ⇄ {b.short}</span></div>
        {view.ratio ? <span className="tag">{t("比值")}</span> : null}
        <MoreButton id={view.id} onMenu={onMenu} />
      </header>
      <div className="ctop">
        <div className={`v ${view.stale ? "mute" : ""}`} title={view.ratio ? t("两腿比值相对回归比例的偏离（不同标的按比值开平），只用于显示") : t("A 买 / B 卖方向的毛价差，只用于显示")}>{view.ratio ? view.ratioText?.open : bpsText(view.midBps)}</div>
        <div className="cs"><span className={`st ${view.state.tone}`}>{view.state.text}</span></div>
      </div>
      {!dense ? <div className="cth">{t("没有规则")}</div> : null}
      <div className="wb-legs">
        <span className="h" />
        <span className="c h"><span className="legtag a">A</span>{a.short}</span>
        <span className="c h"><span className="legtag b">B</span>{b.short}</span>
        <span className="k">{t("持仓")}</span><span className="c"><i>—</i></span><span className="c"><i>—</i></span>
        <span className="k">{t("名义")}</span><span className="c"><i>—</i></span><span className="c"><i>—</i></span>
        <span className="k">{t("资金费")}</span><span className="c"><Funding leg={a} /></span><span className="c"><Funding leg={b} /></span>
        <span className="k">{t("品种")}</span><span className="c">{a.pair}</span><span className="c">{b.pair}</span>
      </div>
      <div className="wb-kv">
        <div className="pnl"><span className="k">{t("盈亏")}</span><span className="v">—</span></div>
        <div><span className="k">{t("强平距离")}</span><span className="v">—</span></div>
        <div><span className="k">{t("规模上限")}</span><span className="v">—</span></div>
      </div>
      {view.diagnostic ? <div className="alert err">{view.diagnostic}</div> : null}
      <div className="wb-acts" onClick={(e) => e.stopPropagation()}>
        <span className="slot" title={t("没有规则，先在详情里设置规则")}><button type="button" className="act open" disabled>{t("开仓")}</button></span>
        <span className="slot" title={t("空仓，没有可清的仓位")}><button type="button" className="act close" disabled>{t("清仓")}</button></span>
      </div>
    </article>
  );
});
