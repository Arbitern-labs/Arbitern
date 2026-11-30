//! 工作台对策略的写操作：统一构造完整的更新请求（沿用策略现有的执行参数），供运行开关、一键开仓与恢复共用。
//! 只改调用方指定的字段；后端仍按原有校验与执行合同处理。读取与展示不在这里。
import { updateHedging } from "../api/control-api";
import type { HedgingRecord, HedgingStatus, PositionLadder } from "../api/contracts";
import { executionUpdate } from "../hedgingModel";
import { t } from "../i18n";

export interface HedgingOverrides {
  status?: HedgingStatus;
  params?: Array<number | null>;
  ladder?: PositionLadder | null;
  startTimeMs?: number;
}

export function hedgingUpdateRequest(record: HedgingRecord, over: HedgingOverrides = {}) {
  const execution = executionUpdate(record);
  if (!execution) throw new Error(t("该策略缺少仓位限额，请先编辑补齐。"));
  const cardOptions = record.execution.card_options;
  return {
    name: record.name,
    scale: record.hedging.scale,
    quantity: record.hedging.quantity,
    status: over.status ?? record.hedging.status,
    strategy: record.hedging.strategy,
    params: over.params ?? record.hedging.params,
    ...(over.ladder !== undefined ? { position_ladder: over.ladder } : {}),
    ...execution,
    ...(cardOptions && over.startTimeMs !== undefined ? { card_options: { ...cardOptions, start_time_ms: over.startTimeMs } } : {}),
    slippage_ticks: record.execution.slippage_ticks,
  };
}

export function setHedgingStatus(record: HedgingRecord, status: HedgingStatus): Promise<void> {
  return updateHedging(record.hedging.id, hedgingUpdateRequest(record, { status }));
}
