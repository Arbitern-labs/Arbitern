//! 统一订单/成交事实的不可变落账、历史补拉、恢复重放与审计应用服务。
//!
//! 本模块接收归一化账户事实或执行历史，通过 `PersistencePort` 写入并输出去重/补拉报告与查询结果（含按卡片归属的只读订单历史）；
//! 私有协议采集、数据库 schema、Episode 生命周期、策略决策和通知投递不属于本模块。

use arb_domain::{
    AccountFact, AccountOrderUpdate, AccountScope, AccountSnapshot, ExecutionHistoryQuery, FeeFact,
    FundingPayment, HistoryWindow, LedgerEvent, LedgerFact, LedgerFactKind, MarketType,
    OrderStateFact, TradeFill,
};
use arb_ports::{
    AccountDataError, AppendOutcome, ExecutionHistoryPort, FillAuditTrail, LedgerReplayQuery,
    OrderAuditTrail, OwnedOrderRecord, PersistedLedgerEvent, PersistenceError, PersistencePort,
    RestartRecovery,
};
use std::{collections::HashSet, sync::Arc};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct BackfillReport {
    pub fill_pages: u64,
    pub funding_pages: u64,
    pub fills_seen: u64,
    pub fundings_seen: u64,
    pub inserted_events: u64,
    pub duplicate_events: u64,
}

/// Application service that turns live/history account facts into durable ledger events.
#[derive(Clone)]
pub struct LedgerService {
    persistence: Arc<dyn PersistencePort>,
}

impl LedgerService {
    #[must_use]
    pub fn new(persistence: Arc<dyn PersistencePort>) -> Self {
        Self { persistence }
    }

    /// Appends one caller-built immutable event.
    ///
    /// # Errors
    ///
    /// Returns the underlying persistence validation, conflict, or storage error.
    pub async fn record(&self, event: LedgerEvent) -> Result<AppendOutcome, LedgerServiceError> {
        Ok(self.persistence.append(event).await?)
    }

    /// Converts the `AccountMirror`'s reliable fact queue into the immutable ledger.
    ///
    /// # Errors
    ///
    /// Returns an invalid-fact error or the underlying persistence failure.
    pub async fn persist_account_fact(
        &self,
        fact: AccountFact,
        recorded_at_ns: i64,
    ) -> Result<Vec<AppendOutcome>, LedgerServiceError> {
        if recorded_at_ns < 0 {
            return Err(LedgerServiceError::InvalidFact(
                "recorded timestamp must not be negative".into(),
            ));
        }
        let events = account_fact_events(fact, recorded_at_ns)?;
        Ok(self.persistence.append_batch(events).await?)
    }

    /// Drains already accepted facts after shutdown is requested.
    ///
    /// # Errors
    ///
    /// Returns when any accepted fact cannot be validated or persisted.
    pub async fn run_account_fact_consumer(
        &self,
        mut receiver: mpsc::Receiver<AccountFact>,
        shutdown: CancellationToken,
    ) -> Result<(), LedgerServiceError> {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => {
                    receiver.close();
                    while let Some(fact) = receiver.recv().await {
                        let recorded_at_ns = fact_timestamp(&fact);
                        self.persist_account_fact(fact, recorded_at_ns).await?;
                    }
                    return Ok(());
                }
                fact = receiver.recv() => {
                    let Some(fact) = fact else {
                        return Ok(());
                    };
                    let recorded_at_ns = fact_timestamp(&fact);
                    self.persist_account_fact(fact, recorded_at_ns).await?;
                }
            }
        }
    }

    /// Persists a REST account snapshot as one immutable position event per returned position.
    ///
    /// # Errors
    ///
    /// Returns the underlying persistence validation, conflict, or storage error.
    pub async fn record_account_snapshot(
        &self,
        snapshot: &AccountSnapshot,
        recorded_at_ns: i64,
    ) -> Result<Vec<AppendOutcome>, LedgerServiceError> {
        if snapshot.positions.is_empty() {
            return Ok(Vec::new());
        }
        let events = snapshot
            .positions
            .iter()
            .cloned()
            .map(|position| LedgerEvent {
                event_id: identity(
                    "position",
                    &snapshot.account,
                    &format!(
                        "{}:{}:{:?}:{}",
                        position.key.market_type.as_str(),
                        position.key.instrument,
                        position.key.side,
                        snapshot.observed_at_ns
                    ),
                ),
                occurred_at_ns: snapshot.observed_at_ns,
                recorded_at_ns,
                source: snapshot.source.clone(),
                fact: LedgerFact::PositionSnapshot(position),
            })
            .collect();
        Ok(self.persistence.append_batch(events).await?)
    }

    /// Fetches every page in the requested window. The caller can safely repeat the same window
    /// after a crash; stable native IDs turn the repeated overlap into duplicate outcomes.
    ///
    /// # Errors
    ///
    /// Returns for invalid queries/facts, history errors, repeated cursors, or persistence errors.
    pub async fn backfill_execution_history(
        &self,
        history: &dyn ExecutionHistoryPort,
        query: ExecutionHistoryQuery,
    ) -> Result<BackfillReport, LedgerServiceError> {
        if !query.is_valid() {
            return Err(LedgerServiceError::InvalidFact(
                "history query is invalid".into(),
            ));
        }
        let mut report = BackfillReport::default();
        self.backfill_fills(history, &query, &mut report).await?;
        self.backfill_fundings(history, &query, &mut report).await?;
        Ok(report)
    }

    async fn backfill_fills(
        &self,
        history: &dyn ExecutionHistoryPort,
        base_query: &ExecutionHistoryQuery,
        report: &mut BackfillReport,
    ) -> Result<(), LedgerServiceError> {
        let mut query = base_query.clone();
        let mut seen_cursors = HashSet::new();
        loop {
            let page = history.fetch_fills(&query).await?;
            report.fill_pages = report.fill_pages.saturating_add(1);
            report.fills_seen = report
                .fills_seen
                .saturating_add(u64::try_from(page.items.len()).unwrap_or(u64::MAX));
            let mut events = Vec::new();
            for fill in page.items {
                validate_fill(base_query, &fill)?;
                events.extend(fill_events(fill, base_query.window.end_ns)?);
            }
            if !events.is_empty() {
                count_outcomes(&self.persistence.append_batch(events).await?, report);
            }
            let Some(cursor) = page.next_cursor else {
                return Ok(());
            };
            if !seen_cursors.insert(cursor.clone()) {
                return Err(LedgerServiceError::RepeatedCursor(cursor));
            }
            query.cursor = Some(cursor);
        }
    }

    async fn backfill_fundings(
        &self,
        history: &dyn ExecutionHistoryPort,
        base_query: &ExecutionHistoryQuery,
        report: &mut BackfillReport,
    ) -> Result<(), LedgerServiceError> {
        let mut query = base_query.clone();
        let mut seen_cursors = HashSet::new();
        loop {
            let page = history.fetch_fundings(&query).await?;
            report.funding_pages = report.funding_pages.saturating_add(1);
            report.fundings_seen = report
                .fundings_seen
                .saturating_add(u64::try_from(page.items.len()).unwrap_or(u64::MAX));
            let mut events = Vec::with_capacity(page.items.len());
            for funding in page.items {
                validate_funding(base_query, &funding)?;
                events.push(funding_event(funding, base_query.window.end_ns));
            }
            if !events.is_empty() {
                count_outcomes(&self.persistence.append_batch(events).await?, report);
            }
            let Some(cursor) = page.next_cursor else {
                return Ok(());
            };
            if !seen_cursors.insert(cursor.clone()) {
                return Err(LedgerServiceError::RepeatedCursor(cursor));
            }
            query.cursor = Some(cursor);
        }
    }

    /// Replays one bounded account time window in ledger sequence order.
    ///
    /// # Errors
    ///
    /// Returns the underlying persistence validation or storage error.
    pub async fn replay(
        &self,
        query: &LedgerReplayQuery,
    ) -> Result<Vec<PersistedLedgerEvent>, LedgerServiceError> {
        Ok(self.persistence.replay(query).await?)
    }

    /// Loads the newest immutable facts across all accounts, newest first.
    ///
    /// # Errors
    ///
    /// Returns the underlying persistence validation or storage error.
    pub async fn recent(
        &self,
        limit: u32,
    ) -> Result<Vec<PersistedLedgerEvent>, LedgerServiceError> {
        Ok(self.persistence.recent(limit).await?)
    }

    /// Returns the newest globally persisted funding timestamp for one exact account leg.
    ///
    /// `arbitern` uses this global ledger watermark, rather than the current Episode projection, when it
    /// opens the two-hour overlap window that repairs missed private funding events.
    ///
    /// # Errors
    ///
    /// Returns for an invalid leg identity/time bound or an underlying persistence error.
    pub async fn latest_funding_timestamp(
        &self,
        account: &AccountScope,
        market_type: MarketType,
        instrument: &str,
        end_ns: i64,
    ) -> Result<Option<i64>, LedgerServiceError> {
        if account.account_id.trim().is_empty() || instrument.trim().is_empty() || end_ns < 0 {
            return Err(LedgerServiceError::InvalidFact(
                "funding watermark requires an account leg and non-negative end time".into(),
            ));
        }
        let mut after_sequence = None;
        let mut latest = None;
        loop {
            let page = self
                .persistence
                .replay(&LedgerReplayQuery {
                    account: account.clone(),
                    window: HistoryWindow {
                        start_ns: 0,
                        end_ns: end_ns.saturating_add(1),
                    },
                    kinds: vec![LedgerFactKind::Funding],
                    after_sequence,
                    limit: 10_000,
                })
                .await?;
            for persisted in &page {
                let LedgerFact::Funding(funding) = &persisted.event.fact else {
                    continue;
                };
                if funding.market_type == market_type && funding.instrument == instrument {
                    latest = Some(latest.unwrap_or(i64::MIN).max(funding.timestamp_ns));
                }
            }
            if page.len() < 10_000 {
                return Ok(latest);
            }
            after_sequence = page.last().map(|event| event.sequence);
        }
    }

    /// Loads the complete recorded audit chain for one venue or client order ID.
    ///
    /// # Errors
    ///
    /// Returns the underlying persistence validation or storage error.
    pub async fn audit_order(
        &self,
        account: &AccountScope,
        order_id: &str,
    ) -> Result<OrderAuditTrail, LedgerServiceError> {
        Ok(self.persistence.audit_order(account, order_id).await?)
    }

    /// Loads a fill and every associated fee fact.
    ///
    /// # Errors
    ///
    /// Returns the underlying persistence validation or storage error.
    pub async fn audit_fill(
        &self,
        account: &AccountScope,
        fill_id: &str,
    ) -> Result<FillAuditTrail, LedgerServiceError> {
        Ok(self.persistence.audit_fill(account, fill_id).await?)
    }

    /// Loads unresolved orders and the latest durable positions for process restart.
    ///
    /// # Errors
    ///
    /// Returns the underlying persistence validation, corruption, or storage error.
    pub async fn recover_account(
        &self,
        account: &AccountScope,
    ) -> Result<RestartRecovery, LedgerServiceError> {
        Ok(self.persistence.recover_account(account).await?)
    }

    /// Loads one card's newest attributed order intents with their latest exchange states for
    /// read-only display.
    ///
    /// # Errors
    ///
    /// Returns the underlying persistence validation or storage error.
    pub async fn hedging_orders(
        &self,
        hedging: &str,
        limit: u32,
    ) -> Result<Vec<OwnedOrderRecord>, LedgerServiceError> {
        Ok(self.persistence.hedging_orders(hedging, limit).await?)
    }
}

fn account_fact_events(
    fact: AccountFact,
    recorded_at_ns: i64,
) -> Result<Vec<LedgerEvent>, LedgerServiceError> {
    match fact {
        AccountFact::Order(order) => Ok(vec![order_event(order, recorded_at_ns)]),
        AccountFact::Fill(fill) => fill_events(fill, recorded_at_ns),
        AccountFact::Funding(funding) => Ok(vec![funding_event(funding, recorded_at_ns)]),
    }
}

fn order_event(order: AccountOrderUpdate, recorded_at_ns: i64) -> LedgerEvent {
    // 交易所可在同一毫秒为同一订单推送多条同状态回报（如 Binance 连续部分成交共用事件时间），
    // 累计成交量是区分这些真实不同状态的最小字段，缺少它会被账本误判为同 ID 冲突。
    let native_identity = format!(
        "{}:{}:{:?}:{:?}:{}",
        order.key.venue_order_id,
        order.source_version.unwrap_or_default(),
        order.status,
        order.observed_at_ns,
        order.filled_quantity.normalize()
    );
    LedgerEvent {
        event_id: identity("order_state", &order.key.account, &native_identity),
        occurred_at_ns: order.observed_at_ns,
        recorded_at_ns,
        source: order.source.clone(),
        fact: LedgerFact::OrderState(OrderStateFact::from_account_update(order)),
    }
}

fn fill_events(
    fill: TradeFill,
    recorded_at_ns: i64,
) -> Result<Vec<LedgerEvent>, LedgerServiceError> {
    if fill.fill_id.trim().is_empty() || fill.venue_order_id.trim().is_empty() {
        return Err(LedgerServiceError::InvalidFact(
            "fill requires native fill and order ids".into(),
        ));
    }
    let fill_identity = format!(
        "{}:{}:{}",
        fill.market_type.as_str(),
        fill.instrument,
        fill.fill_id
    );
    let fill_event_id = identity("fill", &fill.account, &fill_identity);
    let mut events = vec![LedgerEvent {
        event_id: fill_event_id,
        occurred_at_ns: fill.timestamp_ns,
        recorded_at_ns,
        source: fill.source.clone(),
        fact: LedgerFact::Fill(fill.clone()),
    }];
    if let Some(amount) = fill.fee {
        let Some(asset) = fill
            .fee_asset
            .clone()
            .filter(|asset| !asset.trim().is_empty())
        else {
            return Err(LedgerServiceError::InvalidFact(
                "fill fee requires a fee asset".into(),
            ));
        };
        events.push(LedgerEvent {
            event_id: identity(
                "fee",
                &fill.account,
                &format!(
                    "{}:{}:{}:{asset}",
                    fill.market_type.as_str(),
                    fill.instrument,
                    fill.fill_id
                ),
            ),
            occurred_at_ns: fill.timestamp_ns,
            recorded_at_ns,
            source: fill.source.clone(),
            fact: LedgerFact::Fee(FeeFact {
                account: fill.account,
                fee_id: format!("fill:{}:{asset}", fill.fill_id),
                market_type: fill.market_type,
                instrument: fill.instrument,
                venue_order_id: Some(fill.venue_order_id),
                fill_id: Some(fill.fill_id),
                asset,
                amount,
            }),
        });
    }
    Ok(events)
}

fn funding_event(funding: FundingPayment, recorded_at_ns: i64) -> LedgerEvent {
    LedgerEvent {
        event_id: identity("funding", &funding.account, &funding.payment_id),
        occurred_at_ns: funding.timestamp_ns,
        recorded_at_ns,
        source: funding.source.clone(),
        fact: LedgerFact::Funding(funding),
    }
}

fn validate_fill(
    query: &ExecutionHistoryQuery,
    fill: &TradeFill,
) -> Result<(), LedgerServiceError> {
    if fill.account != query.account
        || fill.market_type != query.market_type
        || query
            .instrument
            .as_deref()
            .is_some_and(|instrument| instrument != fill.instrument)
        || fill.timestamp_ns < query.window.start_ns
        || fill.timestamp_ns >= query.window.end_ns
    {
        return Err(LedgerServiceError::InvalidFact(
            "fill is outside requested account/product/window".into(),
        ));
    }
    Ok(())
}

fn validate_funding(
    query: &ExecutionHistoryQuery,
    funding: &FundingPayment,
) -> Result<(), LedgerServiceError> {
    if funding.account != query.account
        || funding.market_type != query.market_type
        || query
            .instrument
            .as_deref()
            .is_some_and(|instrument| instrument != funding.instrument)
        || funding.timestamp_ns < query.window.start_ns
        || funding.timestamp_ns >= query.window.end_ns
    {
        return Err(LedgerServiceError::InvalidFact(
            "funding is outside requested account/product/window".into(),
        ));
    }
    Ok(())
}

fn fact_timestamp(fact: &AccountFact) -> i64 {
    match fact {
        AccountFact::Order(value) => value.observed_at_ns,
        AccountFact::Fill(value) => value.timestamp_ns,
        AccountFact::Funding(value) => value.timestamp_ns,
    }
}

fn identity(prefix: &str, account: &AccountScope, native_id: &str) -> String {
    format!(
        "{prefix}:{}:{}#{}:{}#{}",
        account.venue.as_str(),
        account.account_id.len(),
        account.account_id,
        native_id.len(),
        native_id
    )
}

fn count_outcomes(outcomes: &[AppendOutcome], report: &mut BackfillReport) {
    for outcome in outcomes {
        match outcome {
            AppendOutcome::Inserted { .. } => {
                report.inserted_events = report.inserted_events.saturating_add(1);
            }
            AppendOutcome::Duplicate { .. } => {
                report.duplicate_events = report.duplicate_events.saturating_add(1);
            }
        }
    }
}

#[derive(Debug, Error)]
pub enum LedgerServiceError {
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    History(#[from] AccountDataError),
    #[error("invalid ledger fact: {0}")]
    InvalidFact(String),
    #[error("history adapter repeated cursor {0}")]
    RepeatedCursor(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountOrderCause, AccountOrderKey, OrderSide, OrderStatus, PositionSide, Venue,
    };
    use rust_decimal::Decimal;

    fn partial(filled: i64) -> AccountOrderUpdate {
        AccountOrderUpdate {
            key: AccountOrderKey {
                account: AccountScope {
                    venue: Venue::Binance,
                    account_id: "account".into(),
                },
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                venue_order_id: "order-1".into(),
            },
            client_order_id: Some("client-1".into()),
            side: OrderSide::Sell,
            position_side: PositionSide::OneWay,
            status: OrderStatus::PartiallyFilled,
            requested_quantity: Decimal::from(10),
            filled_quantity: Decimal::from(filled),
            average_fill_price: Some(Decimal::from(100)),
            cause: AccountOrderCause::Regular,
            reason: None,
            source_version: Some(1_793_293_232_008),
            observed_at_ns: 1_793_293_232_008_000_000,
            source: "test private stream".into(),
        }
    }

    #[test]
    fn same_millisecond_partial_fills_get_distinct_order_state_ids() {
        let first = order_event(partial(3), 0);
        let second = order_event(partial(5), 0);
        assert_ne!(first.event_id, second.event_id);
        assert_eq!(first.event_id, order_event(partial(3), 1).event_id);
    }
}
