//! 机会页的组合计算（与原型 oppPairs 一致）：把上游推送里每个币的各条腿两两组合，每对只出现一次，
//! A 为中间价较低的一腿（买入）、B 为较高的一腿（卖出）。中位价差用与卡片相同的对称口径 200(B−A)/(A+B)。
//! 资金费差：卖出腿费率 − 买入腿费率，两腿各自按 8h 折算后相减；任一腿缺资金费数据时不给差值。
//! 输入是 OpportunityFeed，输出是表格行；只做计算，不请求、不渲染。
import type { OpportunityFeed, OpportunityFeedCoin, OpportunityFeedLeg, Venue } from "../api/contracts";
import { VENUE_LABELS } from "../VenueLogo";

export type OppKind = "sc" | "cc" | "ss";
export interface OppRow {
  key: string; base: string; coin: OpportunityFeedCoin; A: OpportunityFeedLeg; B: OpportunityFeedLeg; kind: OppKind;
  /** 中位价差（%）。 */
  mid: number;
  /** 较小一腿的 24h 成交额；任一腿缺失时为 null。 */
  vol: number | null;
  /** 资金费差（%，每 period 小时）；周期不同或都不适用时为 null。 */
  carry: number | null; period: number | null; mixed: boolean;
}

const isContract = (l: OpportunityFeedLeg) => l.kind !== "spot";
export const legKey = (l: OpportunityFeedLeg) => `${l.venue}:${l.market_type}:${l.instrument}`;
/** 每个标的的中间价（按 price_unit 折算成 1 个标的）。 */
export const midOf = (l: OpportunityFeedLeg) => (Number(l.bid) + Number(l.ask)) / 2 / (l.price_unit || 1);
const num = (v: string | null) => (v == null || !Number.isFinite(Number(v)) ? null : Number(v));

export function oppPairs(coin: OpportunityFeedCoin): OppRow[] {
  const out: OppRow[] = [], L = coin.legs.filter((l) => midOf(l) > 0);
  for (let i = 0; i < L.length; i++) for (let j = i + 1; j < L.length; j++) {
    let A = L[i], B = L[j];
    if (midOf(B) < midOf(A)) [A, B] = [B, A];
    const fa = num(A.funding_rate), fb = num(B.funding_rate);
    // 资金费差 = 卖出腿(B)费率 − 买入腿(A)费率，即“多 A 空 B”每期的资金费净收入。
    // 两腿都有费率才计算，并各自按 8h 折算（周期不同也可直接相减）；缺任一腿数据时不给出差值，避免把单腿费率当作差值。
    let carry: number | null = null, period: number | null = null;
    const mixed = false;
    if (fa != null && fb != null && A.funding_interval_hours && B.funding_interval_hours) {
      carry = (fb * 8) / B.funding_interval_hours - (fa * 8) / A.funding_interval_hours;
      period = 8;
    }
    const va = num(A.volume_24h_quote), vb = num(B.volume_24h_quote);
    const pa = midOf(A), pb = midOf(B);
    out.push({
      key: `${legKey(A)}|${legKey(B)}`, base: coin.base, coin, A, B,
      kind: isContract(A) && isContract(B) ? "cc" : !isContract(A) && !isContract(B) ? "ss" : "sc",
      mid: (200 * (pb - pa)) / (pa + pb), vol: va == null || vb == null ? null : Math.min(va, vb),
      carry: carry == null ? null : carry * 100, period, mixed,
    });
  }
  return out;
}

export const allPairs = (feed: OpportunityFeed | null) => (feed ? feed.coins.flatMap(oppPairs) : []);
/** 机会源里出现的交易所：先按账户添加顺序，其余按固定的交易所顺序，避免随推送顺序跳动。 */
export const feedVenues = (feed: OpportunityFeed | null, accountVenues: Venue[]): Venue[] => {
  if (!feed) return [];
  const seen = new Set(feed.coins.flatMap((c) => c.legs.map((l) => l.venue)));
  const order = [...new Set([...accountVenues, ...(Object.keys(VENUE_LABELS) as Venue[])])];
  return order.filter((v) => seen.has(v));
};
