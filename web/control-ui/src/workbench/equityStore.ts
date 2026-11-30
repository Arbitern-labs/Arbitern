//! 账户权益的共用读取：状态栏的权益合计与设置页每个账户的权益读同一份数据。
//! 有页面在用且页签可见时每 15 秒读一轮，账户逐个依次请求（交易所侧可能要几秒），不同时占满浏览器对后端的连接，
//! 用户的保存、删除等写请求不用排在一批权益查询后面。输出为 账户 id → 权益合计（读不到为 null），
//! 以及同一轮读到的按钱包拆分（如币安统一账户 / 现货钱包）；只读，不负责展示。
import { useEffect, useState } from "react";
import { getAccountEquity, listAccounts } from "../api/control-api";
import type { AccountWalletEquityView } from "../api/contracts";
import { onPageVisibilityChange, pageVisible } from "../usePageVisible";

type Equity = Record<string, number | null>;
let current: Equity = {};
let wallets: Record<string, AccountWalletEquityView[]> = {};
const listeners = new Set<(e: Equity) => void>();
let timer = 0;
let stopVisibility: (() => void) | null = null;
let running = false;

/** 页签隐藏时不读；重新可见时立即补读一轮。 */
const tick = () => { if (pageVisible()) void round(); };

async function round() {
  if (running) return;
  running = true;
  try {
    const accounts = await listAccounts();
    const next: Equity = {};
    for (const a of accounts) {
      if (!listeners.size) return;
      try {
        const items = (await getAccountEquity(a)).items;
        const values = items.map((x) => x.equity).filter((x): x is number => x != null);
        next[a.id] = values.length ? values.reduce((s, v) => s + v, 0) : null;
        wallets = { ...wallets, [a.id]: items };
      } catch { next[a.id] = null; wallets = { ...wallets, [a.id]: [] }; }
      current = { ...current, [a.id]: next[a.id] };
      listeners.forEach((l) => l(current));
    }
    current = next; // 去掉已移除账户
    wallets = Object.fromEntries(Object.entries(wallets).filter(([id]) => id in next));
    listeners.forEach((l) => l(current));
  } catch { /* 账户列表读失败：保留上一轮结果，下一轮再试 */ } finally { running = false; }
}

/** 订阅账户权益；第一个订阅者开始轮询，最后一个离开时停止。 */
export function useAccountEquity(): Equity {
  const [equity, setEquity] = useState<Equity>(current);
  useEffect(() => {
    listeners.add(setEquity);
    if (listeners.size === 1) {
      tick();
      timer = window.setInterval(tick, 15_000);
      stopVisibility = onPageVisibilityChange(tick);
    } else setEquity(current);
    return () => {
      listeners.delete(setEquity);
      if (!listeners.size) { window.clearInterval(timer); stopVisibility?.(); stopVisibility = null; }
    };
  }, []);
  return equity;
}

/** 某账户最近一轮的按钱包权益；随 useAccountEquity 的刷新一起更新，调用方需已订阅 useAccountEquity。 */
export function accountWalletEquity(accountId: string): AccountWalletEquityView[] {
  return wallets[accountId] ?? [];
}
