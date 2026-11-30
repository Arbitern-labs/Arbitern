//! 自选卡片墙：顶部汇总条、工具条（一次性整理、密度、筛选）与卡片网格。
//! 卡片不分类、位置固定：顺序由用户拖动或“整理一次”决定并保存在本浏览器，行情变化不自动重排；新策略排在最后。
//! 卡片包括有规则的策略和只看行情的价差（虚线边框），两者同一个顺序。
//! 选中卡片后由工作台切换为三栏，这里只负责左侧卡片区；数据读取与写操作由工作台传入。
import { useMemo, useRef, useState, type DragEvent } from "react";
import type { HedgingRecord } from "../api/contracts";
import { moneyText, signedText, triggerDistance, bpsText, type CardView } from "./cardModel";
import { StrategyCard, WatchCard, type CardActions, type CardDrag } from "./StrategyCard";
import { t } from "../i18n";

const ORDER_KEY = "arbitern.wb.order";
const DENSE_KEY = "arbitern.wb.dense";
type Arrange = "trigger" | "pnl" | "notional";
const ARRANGE: Array<[Arrange, string]> = [["trigger", t("按距触发")], ["pnl", t("按盈亏")], ["notional", t("按名义价值")]];

function loadOrder(): string[] {
  try { const v: unknown = JSON.parse(localStorage.getItem(ORDER_KEY) ?? "[]"); return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []; } catch { return []; }
}
const legNotional = (v: CardView) => (v.legs[0].notional ?? 0) + (v.legs[1].notional ?? 0);
/** 需处理只算执行错误；行情暂时没有更新属于正常情况，只在卡片上置灰。 */
const needsAttention = (v: CardView) => v.diagnostic != null;

export function CardWall({ records, views, watches, selectedId, busyIds, actions, onAdd, onNotice }: {
  records: HedgingRecord[];
  views: Map<string, CardView>;
  /** 只看行情的价差（已有规则的组合不在这里）。 */
  watches: CardView[];
  selectedId: string | null;
  busyIds: Set<string>;
  actions: CardActions;
  onAdd: () => void;
  onNotice: (text: string) => void;
}) {
  const [order, setOrder] = useState<string[]>(loadOrder);
  const [dense, setDense] = useState(() => localStorage.getItem(DENSE_KEY) === "1");
  const [query, setQuery] = useState("");
  const [dragId, setDragId] = useState<string | null>(null);
  const [mark, setMark] = useState<{ id: string; after: boolean } | null>(null);
  const saveOrder = (ids: string[]) => { setOrder(ids); localStorage.setItem(ORDER_KEY, JSON.stringify(ids)); };

  type Item = { id: string; view: CardView; record: HedgingRecord | null };
  const items = useMemo<Item[]>(() => [
    ...records.flatMap((record) => { const view = views.get(record.hedging.id); return view ? [{ id: record.hedging.id, view, record }] : []; }),
    ...watches.map((view) => ({ id: view.id, view, record: null })),
  ], [records, views, watches]);
  const ordered = useMemo(() => {
    const index = new Map(order.map((id, i) => [id, i]));
    const q = query.trim().toUpperCase();
    return items
      .map((item, i) => ({ item, at: index.get(item.id) ?? 1e6 + i }))
      .filter(({ item: { view } }) => !q || `${view.name} ${view.legs[0].pair} ${view.legs[1].pair} ${view.legs[0].short} ${view.legs[1].short}`.toUpperCase().includes(q))
      .sort((x, y) => x.at - y.at)
      .map(({ item }) => item);
  }, [items, order, query]);

  const all = items.map((x) => x.view);
  const rules = items.filter((x) => x.record).map((x) => x.view);
  const withPos = all.filter((v) => v.hasPosition);
  const attention = rules.filter(needsAttention);
  const pnl = withPos.map((v) => v.roundProfit).filter((x): x is number => x != null);
  const nearest = rules.filter((v) => v.status === "running" && !needsAttention(v) && Number.isFinite(triggerDistance(v)))
    .sort((x, y) => triggerDistance(x) - triggerDistance(y))[0];

  const arrange = (kind: Arrange | "default") => {
    if (kind === "default") { saveOrder([]); onNotice(t("已恢复默认顺序")); return; }
    const key: Record<Arrange, (v: CardView) => number> = {
      trigger: triggerDistance,
      pnl: (v) => -(v.roundProfit ?? -Infinity),
      notional: (v) => -legNotional(v),
    };
    saveOrder([...all].sort((x, y) => key[kind](x) - key[kind](y)).map((v) => v.id));
    onNotice(t("已{0}整理一次，之后位置不再自动变化", [ARRANGE.find(([k]) => k === kind)?.[1]]));
  };
  const drop = (target: string, after: boolean) => {
    if (!dragId || dragId === target) return;
    const ids = ordered.map((x) => x.id).filter((id) => id !== dragId);
    ids.splice(ids.indexOf(target) + (after ? 1 : 0), 0, dragId);
    const rest = items.map((x) => x.id).filter((id) => !ids.includes(id) && id !== dragId);
    saveOrder([...ids, ...rest]);
  };
  /* 拖拽处理函数只创建一次、按卡片 id 调用，最新拖拽状态从 ref 读取；卡片 props 保持稳定，memo 才能跳过未变化的卡片。 */
  const dragState = useRef({ dragId, mark, drop });
  dragState.current = { dragId, mark, drop };
  const dnd = useMemo<CardDrag>(() => ({
    start: (id, e) => { setDragId(id); e.dataTransfer.effectAllowed = "move"; e.dataTransfer.setData("text/plain", id); },
    over: (id, e) => {
      const { dragId: dragging, mark: current } = dragState.current;
      if (!dragging || dragging === id) return;
      e.preventDefault();
      const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
      const after = e.clientX > r.left + r.width / 2;
      if (current?.id !== id || current.after !== after) setMark({ id, after });
    },
    drop: (id, e) => {
      const { mark: current, drop: dropAt } = dragState.current;
      e.preventDefault(); dropAt(id, current?.id === id ? current.after : false); setMark(null); setDragId(null);
    },
    end: () => { setDragId(null); setMark(null); },
  }), []);
  /* 与原型一致：点“需处理”让对应卡片闪一下，位置不变，并滚到第一张 */
  const ping = () => {
    for (const v of attention) {
      const el = document.querySelector<HTMLElement>(`[data-card="${v.id}"] .wb-card`);
      if (el) { el.classList.remove("ping"); void el.offsetWidth; el.classList.add("ping"); }
    }
    if (attention[0]) document.querySelector(`[data-card="${attention[0].id}"] .wb-card`)?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  };


  return (
    <section className="wb-pane wb-cards" aria-label={t("自选价差卡片")}>
      <div className="wb-sum" aria-label={t("自选汇总")}>
        <span className="it"><b className="num">{all.length}</b>  {t("组")}</span>
        <span className="it">{t("运行")} <b className="num">{all.filter((v) => v.status === "running").length}</b></span>
        <span className="it">{t("有持仓")} <b className="num">{withPos.length}</b></span>
        <button type="button" className={`it ib ${attention.length ? "hot" : ""}`} onClick={ping} title={t("定位到需要处理的卡片")}>{t("需处理")} <b className="num">{attention.length}</b></button>
        <span className="sep" aria-hidden="true" />
        <span className="it">{t("名义合计")} <b className="num">{withPos.length ? moneyText(withPos.reduce((t, v) => t + legNotional(v), 0), 0) : "--"}</b></span>
        <span className="it">{t("盈亏合计")} <b className={`num ${pnl.length ? (pnl.reduce((a, b) => a + b, 0) >= 0 ? "up" : "down") : ""}`}>{pnl.length ? signedText(pnl.reduce((a, b) => a + b, 0)) : "--"}</b></span>
        <span className="sep" aria-hidden="true" />
        <button type="button" className="it ib" disabled={!nearest} onClick={() => nearest && actions.onSelect(nearest.id)}>
          
          {t("最接近触发：")}{nearest ? <><b>{nearest.name}</b> {nearest.legs[0].short} ⇄ {nearest.legs[1].short} {triggerDistance(nearest) <= 0 ? t("已满足") : <>{t("还差")} <b className="num">{bpsText(triggerDistance(nearest)).replace(/^[+−]/, "")}</b></>}</> : "--"}
        </button>
      </div>
      <div className="wb-tool">
        <div className="grp arrange"><span>{t("整理一次")}</span>
          {ARRANGE.map(([k, l]) => <button key={k} type="button" className="btn sm" onClick={() => arrange(k)}>{l}</button>)}
          <button type="button" className="btn ghost sm" onClick={() => arrange("default")}>{t("恢复默认")}</button>
        </div>
        <div className="grp"><span>{t("密度")}</span>
          <div className="seg">{([["std", t("标准")], ["dense", t("紧凑")]] as const).map(([k, l]) => (
            <button key={k} type="button" className={(dense ? "dense" : "std") === k ? "on" : ""} onClick={() => { setDense(k === "dense"); localStorage.setItem(DENSE_KEY, k === "dense" ? "1" : "0"); }}>{l}</button>
          ))}</div>
        </div>
        <input className="search" placeholder={t("筛选")} aria-label={t("筛选自选")} value={query} onChange={(e) => setQuery(e.target.value)} />
      </div>
      <div className={`wb-grid ${dense ? "dense" : ""}`} aria-label={t("自选价差")}>
        {ordered.map(({ id, view, record }) => {
          const dragging = dragId === id;
          const dropMark = mark?.id === id ? (mark.after ? "drop-after" : "drop-before") : "";
          return (
            <div key={id} data-card={id} style={{ display: "contents" }}>
              {record ? <StrategyCard record={record} view={view} selected={id === selectedId} dense={dense} busy={busyIds.has(id)} actions={actions} dnd={dnd} dragging={dragging} mark={dropMark} />
                : <WatchCard view={view} selected={id === selectedId} dense={dense} onSelect={actions.onSelect} onMenu={actions.onMenu} dnd={dnd} dragging={dragging} mark={dropMark} />}
            </div>
          );
        })}
        {!query ? <button type="button" className="wb-add" onClick={onAdd}><span className="plus" aria-hidden="true">＋</span><b>{t("添加价差")}</b><small>{t("两条腿各自选择")}</small></button> : null}
        {!ordered.length && query ? <div className="wb-empty">{t("没有符合筛选的价差")}</div> : null}
      </div>
    </section>
  );
}
