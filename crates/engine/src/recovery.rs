//! 启动时回放交易账本并重建卡片归属与 Episode 投影。
//! 输入为已保存账户的交易所身份，持久化通过 Engine 服务和 Ports 完成。
//! 应用负责装配服务、等待恢复完成后启动读写任务，以及处理启动失败。

use crate::{EpisodeProjector, LedgerService, StrategyPositions, unix_timestamp_ns};
use anyhow::Result;
use arb_domain::{
    AccountFact, AccountScope, FundingPayment, HistoryWindow, LedgerFact, LedgerFactKind, Venue,
};
use arb_ports::LedgerReplayQuery;

/// Restores trading state before account streams and trading workers start.
/// Scopes must use exchange account IDs rather than local configuration row IDs.
///
/// # Errors
///
/// Returns the first ledger, projection, or clock error.
pub async fn restore_trading_state(
    scopes: impl IntoIterator<Item = AccountScope>,
    ledger: &LedgerService,
    projector: &EpisodeProjector,
) -> Result<()> {
    let positions = projector.strategy_positions();
    let allocated_funding = restore_order_ownership(scopes, ledger, &positions).await?;
    for fill in positions.attributed_fills().await {
        projector
            .observe(&AccountFact::Fill(fill), unix_timestamp_ns()?)
            .await?;
    }
    for allocation in positions.forced_allocations().await {
        projector
            .observe_forced_allocation(&allocation, unix_timestamp_ns()?)
            .await?;
    }
    // Reconcile saved bill shares after the complete ownership replay, before live writers start.
    // A durable revision whose projection failed is idempotently projected again here.
    for funding in allocated_funding {
        positions
            .allocate_funding(ledger, &funding, unix_timestamp_ns()?)
            .await?;
        projector
            .observe(&AccountFact::Funding(funding), unix_timestamp_ns()?)
            .await?;
    }
    Ok(())
}

async fn restore_order_ownership(
    scopes: impl IntoIterator<Item = AccountScope>,
    ledger: &LedgerService,
    positions: &StrategyPositions,
) -> Result<Vec<FundingPayment>> {
    let mut allocated_funding = Vec::new();
    let mut ownership_replay = Vec::new();
    for account in scopes {
        // 未验证账户尚无交易所身份，不可能存在账本事实；空 account_id 的 replay 会被持久化层拒绝。
        if account.account_id.trim().is_empty() {
            continue;
        }
        for venue in std::iter::once(account.venue)
            .chain((account.venue == Venue::Gate).then_some(Venue::GateCrossEx))
        {
            let mut cursor = None;
            loop {
                let events = ledger
                    .replay(&LedgerReplayQuery {
                        account: AccountScope {
                            venue,
                            account_id: account.account_id.clone(),
                        },
                        window: HistoryWindow {
                            start_ns: 0,
                            end_ns: i64::MAX,
                        },
                        kinds: vec![
                            LedgerFactKind::OrderIntent,
                            LedgerFactKind::ExchangeAcknowledgement,
                            LedgerFactKind::OrderState,
                            LedgerFactKind::Fill,
                            LedgerFactKind::PositionSnapshot,
                            LedgerFactKind::StrategyPositionReset,
                            LedgerFactKind::FundingAllocation,
                            LedgerFactKind::ForcedFillAllocation,
                        ],
                        after_sequence: cursor,
                        limit: 10_000,
                    })
                    .await?;
                if events.is_empty() {
                    break;
                }
                cursor = events.last().map(|event| event.sequence);
                ownership_replay.extend(events);
            }
        }
    }
    // Preserve the global fact order across accounts: opening-derived positionRate depends on
    // both legs at that event, not on which account happened to be replayed first.
    ownership_replay.sort_by_key(|event| event.sequence);
    for event in ownership_replay {
        positions.replay(&event.event).await;
        if let LedgerFact::FundingAllocation(allocation) = event.event.fact {
            allocated_funding.push(allocation.payment);
        }
    }
    Ok(allocated_funding)
}

#[cfg(test)]
mod tests;
