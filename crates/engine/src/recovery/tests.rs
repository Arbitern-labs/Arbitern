//! Offline startup replay checks using scripted persistence pages.
//! The fake verifies recovery's query contract and leaves storage and Episode integration to the app.

use super::*;
use arb_domain::{FundingAllocationFact, LedgerEvent, MarketType};
use arb_ports::{
    AppendOutcome, FillAuditTrail, OrderAuditTrail, OwnedOrderRecord, PersistedLedgerEvent,
    PersistenceError, PersistencePort, RestartRecovery,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{collections::VecDeque, sync::Arc};
use tokio::sync::Mutex;

type ReplayPage = (Venue, Option<u64>, Option<u64>);

struct ReplayFixture(Mutex<VecDeque<ReplayPage>>);

#[async_trait]
impl PersistencePort for ReplayFixture {
    async fn replay(
        &self,
        query: &LedgerReplayQuery,
    ) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
        let (venue, cursor, sequence) = self.0.lock().await.pop_front().expect("unexpected query");
        assert_eq!(query.account.venue, venue);
        assert_eq!(query.account.account_id, "exchange-id");
        assert_eq!(query.after_sequence, cursor);
        assert_eq!(
            query.window,
            HistoryWindow {
                start_ns: 0,
                end_ns: i64::MAX
            }
        );
        assert_eq!(query.limit, 10_000);
        assert_eq!(
            query.kinds,
            [
                LedgerFactKind::OrderIntent,
                LedgerFactKind::ExchangeAcknowledgement,
                LedgerFactKind::OrderState,
                LedgerFactKind::Fill,
                LedgerFactKind::PositionSnapshot,
                LedgerFactKind::StrategyPositionReset,
                LedgerFactKind::FundingAllocation,
                LedgerFactKind::ForcedFillAllocation,
            ]
        );
        Ok(sequence
            .map(|sequence| funding_event(query.account.clone(), sequence))
            .into_iter()
            .collect())
    }

    async fn append(&self, _: LedgerEvent) -> Result<AppendOutcome, PersistenceError> {
        unreachable!()
    }

    async fn append_batch(
        &self,
        _: Vec<LedgerEvent>,
    ) -> Result<Vec<AppendOutcome>, PersistenceError> {
        unreachable!()
    }

    async fn recent(&self, _: u32) -> Result<Vec<PersistedLedgerEvent>, PersistenceError> {
        unreachable!()
    }

    async fn audit_order(
        &self,
        _: &AccountScope,
        _: &str,
    ) -> Result<OrderAuditTrail, PersistenceError> {
        unreachable!()
    }

    async fn audit_fill(
        &self,
        _: &AccountScope,
        _: &str,
    ) -> Result<FillAuditTrail, PersistenceError> {
        unreachable!()
    }

    async fn recover_account(&self, _: &AccountScope) -> Result<RestartRecovery, PersistenceError> {
        unreachable!()
    }

    async fn hedging_orders(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<OwnedOrderRecord>, PersistenceError> {
        unreachable!()
    }
}

fn funding_event(account: AccountScope, sequence: u64) -> PersistedLedgerEvent {
    PersistedLedgerEvent {
        sequence,
        event: LedgerEvent {
            event_id: sequence.to_string(),
            occurred_at_ns: 1,
            recorded_at_ns: 1,
            source: "fixture".into(),
            fact: LedgerFact::FundingAllocation(FundingAllocationFact {
                revision: 1,
                payment: FundingPayment {
                    account,
                    market_type: MarketType::Futures,
                    instrument: "BTCUSDT".into(),
                    payment_id: sequence.to_string(),
                    asset: "USDT".into(),
                    amount: Decimal::ONE,
                    timestamp_ns: 1,
                    source: "fixture".into(),
                },
                shares: Vec::new(),
                unallocated_amount: Decimal::ONE,
            }),
        },
    }
}

#[tokio::test]
async fn restore_trading_state_paginates_scopes_and_replays_in_global_sequence_order() {
    let persistence = Arc::new(ReplayFixture(Mutex::new(VecDeque::from([
        (Venue::Gate, None, Some(2)),
        (Venue::Gate, Some(2), Some(4)),
        (Venue::Gate, Some(4), None),
        (Venue::GateCrossEx, None, Some(3)),
        (Venue::GateCrossEx, Some(3), None),
        (Venue::Binance, None, Some(1)),
        (Venue::Binance, Some(1), None),
    ]))));
    let ledger = LedgerService::new(persistence.clone());
    let scopes = [
        AccountScope {
            venue: Venue::Gate,
            account_id: "exchange-id".into(),
        },
        AccountScope {
            venue: Venue::Gate,
            account_id: " ".into(),
        },
        AccountScope {
            venue: Venue::Binance,
            account_id: "exchange-id".into(),
        },
    ];
    let funding = restore_order_ownership(scopes, &ledger, &StrategyPositions::default())
        .await
        .unwrap();

    assert!(persistence.0.lock().await.is_empty());
    assert_eq!(
        funding
            .iter()
            .map(|payment| payment.payment_id.as_str())
            .collect::<Vec<_>>(),
        ["1", "2", "3", "4"]
    );
}
