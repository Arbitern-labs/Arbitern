//! 卡片一键开仓 / 清仓 / 恢复。
//! 一键开仓与 Astro 一致：把入场 / 出场阈值各下调 10 个百分点（到边界写 −9.9999% / −10%），并清空仓位梯度与开始时间，
//! 让常规的行情触发流程分批开到规模上限；不新增下单路径。比值策略在比值低于入场线时开仓，因此改为把入场 / 出场比值同乘 1.1（各上调 10%）。进入前的设置保存在本浏览器，用于“恢复原设置”。
//! 一键清仓直接调用已有的人工全平命令（只减仓，完成后后端自动停用策略）。界面只展示状态，不展示改写后的阈值。
//! 一键状态下打开策略窗口时编辑的是进入前的设置，保存即退出一键状态。
import { closeHedging, updateHedging } from "../api/control-api";
import { hedgingUpdateRequest } from "./actions";
import type { HedgingRecord, PositionLadder } from "../api/contracts";
import { executionUpdate, isFuturesRatioPosition } from "../hedgingModel";
import { t } from "../i18n";

interface Saved { params: Array<number | null>; ladder: PositionLadder | null; start: number }
const KEY = (id: string) => `arbitern.one-click.${id}`;

export function oneClickSaved(id: string): Saved | null {
  try { return JSON.parse(localStorage.getItem(KEY(id)) ?? "null") as Saved | null; } catch { return null; }
}

/** 一键开仓期间编辑看到的是进入一键前的设置：把本机保存的阈值、梯度与开始时间放回记录副本。 */
export function recordBeforeOneClick(record: HedgingRecord): HedgingRecord {
  const saved = isOneClickOpen(record) ? oneClickSaved(record.hedging.id) : null;
  if (!saved) return record;
  const options = record.execution.card_options;
  return {
    ...record,
    hedging: { ...record.hedging, params: saved.params, positionLadder: saved.ladder },
    execution: { ...record.execution, ...(options ? { card_options: { ...options, start_time_ms: saved.start } } : {}) },
  };
}

/** 在策略窗口里保存即退出一键状态，不再需要“恢复原设置”。 */
export function forgetOneClick(id: string): void {
  localStorage.removeItem(KEY(id));
}

/** 一键开仓状态：本机保存过原设置，且入场阈值已被改写（差价下调到 −9% 以下，比值高于原入场线）。 */
export function isOneClickOpen(record: HedgingRecord): boolean {
  const saved = oneClickSaved(record.hedging.id);
  if (!saved) return false;
  const entry = Number(record.hedging.params[1]);
  return isFuturesRatioPosition(record) ? entry > Number(saved.params[1]) : entry <= -900;
}

export function oneClickOpenBlock(record: HedgingRecord): string | null {
  if (record.hedging.status !== "running") return record.hedging.status === "disabled" ? t("策略已暂停") : t("只减仓状态不开仓");
  if (record.execution.disable_open) return t("策略设为禁开");
  if (!executionUpdate(record)) return t("请先补齐仓位限额");
  return null;
}

export async function oneClickOpen(record: HedgingRecord): Promise<void> {
  const params = [...record.hedging.params];
  if (!oneClickSaved(record.hedging.id)) {
    const saved: Saved = { params, ladder: record.hedging.positionLadder ?? null, start: record.execution.card_options?.start_time_ms ?? 0 };
    localStorage.setItem(KEY(record.hedging.id), JSON.stringify(saved));
  }
  let entry: number, exit: number;
  if (isFuturesRatioPosition(record)) {
    entry = Number((Number(params[1]) * 1.1).toPrecision(12)); exit = Number((Number(params[2]) * 1.1).toPrecision(12));
  } else {
    entry = Number(params[1]) - 1000; exit = Number(params[2]) - 1000;
    if (entry < -999.99 || exit < -1000) { entry = -999.99; exit = -1000; }
  }
  const next = [...params];
  next[1] = entry; next[2] = exit;
  await updateHedging(record.hedging.id, hedgingUpdateRequest(record, { params: next, ladder: null, startTimeMs: 0 }));
}

export async function oneClickClose(record: HedgingRecord): Promise<void> {
  await closeHedging(record.hedging.id);
}

export async function oneClickRestore(record: HedgingRecord): Promise<void> {
  const saved = oneClickSaved(record.hedging.id);
  if (!saved) return;
  await updateHedging(record.hedging.id, hedgingUpdateRequest(record, { params: saved.params, ladder: saved.ladder, startTimeMs: saved.start }));
  localStorage.removeItem(KEY(record.hedging.id));
}
