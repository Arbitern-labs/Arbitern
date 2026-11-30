//! 清理服务的离线合同验证：用真实 `SQLite` 和纸面交易所验证当前仓位清理、历史状态丢弃与本次原单确认。
//! 不访问网络，不重启进程，也不修改真实账户；全局按钮装配由 UI 工作流另外覆盖。

use super::*;
use adapter_sqlite::SqlitePersistenceAdapter;
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, BalanceKey, ClientOrderId, InstrumentKind,
    OrderAcknowledgement, OrderLocator, OrderSide, OrderState, OrderStatus, PositionSide,
    PrepareOrder, RiskLimitSource, SubmitOrder, Venue,
};
use arb_engine_core::{LedgerService, cleanup_cash_positions, cleanup_read};
use arb_ports::{
    AccountDataError, AccountSnapshotPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use rust_decimal::Decimal;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::{collections::VecDeque, time::Duration};
use tokio_util::sync::CancellationToken;

static NEXT_DATABASE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
enum Outcome {
    Full,
    Partial,
    Unknown,
    Timeout,
    Stale,
    InvalidOrder,
}

struct PaperAccount {
    positions: Mutex<Vec<AccountPosition>>,
    orders: Mutex<Vec<SubmitOrder>>,
    open_orders: Mutex<Vec<OrderLocator>>,
    cancel_calls: Mutex<Vec<ClientOrderId>>,
    queries: Mutex<Vec<(ClientOrderId, tokio::time::Instant)>>,
    snapshot_calls: AtomicU64,
    snapshot_failures: Mutex<VecDeque<u64>>,
    open_order_failures: AtomicBool,
    cancel_timeout: AtomicBool,
    query_invalid: AtomicBool,
    outcome: Outcome,
    confirmed: AtomicBool,
    coverage: bool,
}

fn account() -> AccountScope {
    AccountScope {
        venue: Venue::Binance,
        account_id: "reset-test".into(),
    }
}
fn position(side: PositionSide, quantity: i64) -> AccountPosition {
    AccountPosition {
        key: PositionKey {
            account: account(),
            market_type: arb_domain::MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            side,
        },
        net_side: None,
        quantity: Decimal::from(quantity),
        entry_price: None,
        liquidation_price: None,
        leverage: None,
        risk_metrics: Vec::new(),
        source_version: None,
        observed_at_ns: 1,
        source: "paper".into(),
    }
}
fn request() -> AccountSnapshotRequest {
    AccountSnapshotRequest {
        account: account(),
        instruments: vec![AccountInstrument {
            key: AccountInstrumentKey {
                market_type: arb_domain::MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
            },
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
        }],
    }
}

#[async_trait]
impl AccountSnapshotPort for PaperAccount {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        Ok(self
            .positions
            .lock()
            .unwrap()
            .iter()
            .filter(|position| position.quantity > Decimal::ZERO)
            .map(|position| position.key.instrument.clone())
            .collect())
    }
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        let call = self.snapshot_calls.fetch_add(1, Ordering::AcqRel) + 1;
        let should_fail = self.snapshot_failures.lock().unwrap().front().copied() == Some(call);
        if should_fail {
            self.snapshot_failures.lock().unwrap().pop_front();
            return Err(AccountDataError::Transport(format!(
                "snapshot attempt {call} failed"
            )));
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: if self.coverage {
                request.instruments.iter().map(|i| i.key.clone()).collect()
            } else {
                vec![]
            },
            covered_balance_markets: vec![],
            positions: self.positions.lock().unwrap().clone(),
            balances: vec![],
            risks: vec![],
            observed_at_ns: 1,
            source: "paper".into(),
        })
    }
}
#[async_trait]
impl OrderPreparationPort for PaperAccount {
    async fn prepare_order(&self, _: &PrepareOrder) -> Result<(), OrderExecutionError> {
        panic!("pure reduction must not change leverage or borrow funds")
    }
}
#[async_trait]
impl OrderExecutionPort for PaperAccount {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        assert!(order.reduce_only);
        self.orders.lock().unwrap().push(order.clone());
        if matches!(self.outcome, Outcome::InvalidOrder) {
            return Err(OrderExecutionError::InvalidOrder(
                "OKX 51000: Parameter error".into(),
            ));
        }
        if matches!(self.outcome, Outcome::Timeout) {
            tokio::time::sleep(Duration::from_secs(21)).await;
            return Err(OrderExecutionError::Transport(
                "lost submission response".into(),
            ));
        }
        if matches!(self.outcome, Outcome::Unknown) {
            // An HTTP-success error envelope can still mean outcome unknown (OKX 50004).
            return Err(OrderExecutionError::rejected(
                200,
                "50004",
                "request outcome unknown",
            ));
        }
        let filled = if matches!(self.outcome, Outcome::Partial) {
            order.quantity.min(Decimal::ONE)
        } else {
            order.quantity
        };
        if !matches!(self.outcome, Outcome::Stale) {
            self.positions
                .lock()
                .unwrap()
                .iter_mut()
                .find(|p| p.key.side == order.position_side)
                .unwrap()
                .quantity -= filled;
        }
        Ok(OrderAcknowledgement {
            venue: order.venue,
            market_type: order.market_type,
            instrument: order.instrument,
            venue_order_id: order.client_order_id.to_string(),
            client_order_id: order.client_order_id,
            immediately_filled: filled,
        })
    }
}
#[async_trait]
impl OrderRecoveryPort for PaperAccount {
    async fn list_open_orders(
        &self,
        _: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        if self.open_order_failures.load(Ordering::Acquire) {
            return Err(OrderExecutionError::Transport(
                "open orders temporarily unavailable".into(),
            ));
        }
        Ok(self.open_orders.lock().unwrap().clone())
    }
    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        self.queries
            .lock()
            .unwrap()
            .push((locator.client_order_id.clone(), tokio::time::Instant::now()));
        if self.query_invalid.load(Ordering::Acquire) {
            return Err(OrderExecutionError::InvalidOrder(
                "OKX 51000: Parameter clOrdId error".into(),
            ));
        }
        if matches!(self.outcome, Outcome::Unknown | Outcome::Timeout)
            && !self.confirmed.load(Ordering::Acquire)
        {
            return Err(OrderExecutionError::Transport(
                "original order not yet confirmed".into(),
            ));
        }
        let Some(order) = self
            .orders
            .lock()
            .unwrap()
            .iter()
            .find(|order| order.client_order_id == locator.client_order_id)
            .cloned()
        else {
            self.open_orders
                .lock()
                .unwrap()
                .retain(|open| open.client_order_id != locator.client_order_id);
            return Ok(OrderState {
                locator: locator.clone(),
                venue_order_id: locator.venue_order_id.clone(),
                status: OrderStatus::Cancelled,
                requested_quantity: Decimal::ONE,
                filled_quantity: Decimal::ZERO,
                average_fill_price: None,
                source_version: None,
                observed_at_ns: 1,
            });
        };
        let filled = if matches!(self.outcome, Outcome::Partial) {
            Decimal::ONE
        } else {
            order.quantity
        };
        if matches!(self.outcome, Outcome::Unknown | Outcome::Timeout) {
            self.positions
                .lock()
                .unwrap()
                .iter_mut()
                .find(|p| p.key.side == order.position_side)
                .unwrap()
                .quantity = Decimal::ZERO;
        }
        Ok(OrderState {
            locator: locator.clone(),
            venue_order_id: Some(order.client_order_id.to_string()),
            status: OrderStatus::Cancelled,
            requested_quantity: order.quantity,
            filled_quantity: filled,
            average_fill_price: None,
            source_version: None,
            observed_at_ns: 1,
        })
    }
    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        self.cancel_calls
            .lock()
            .unwrap()
            .push(locator.client_order_id.clone());
        if self.cancel_timeout.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_secs(21)).await;
            return Err(OrderExecutionError::Transport(
                "lost cancel response".into(),
            ));
        }
        self.query_order(locator).await
    }
}
#[async_trait]
impl AccountCleanupMarketPort for PaperAccount {
    async fn closing_market(
        &self,
        position: &PositionKey,
    ) -> Result<(InstrumentMetadata, ExecutionQuote), AccountDataError> {
        Ok((
            InstrumentMetadata {
                pair: "binance:usdm_futures:BTCUSDT".into(),
                venue: Venue::Binance,
                market_type: position.market_type,
                instrument: position.instrument.clone(),
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
                instrument_kind: InstrumentKind::Perpetual,
                contract_multiplier: None,
                contract_multiplier_asset: None,
                price_tick: Some(Decimal::ONE),
                quantity_step: Some(Decimal::ONE),
                min_quantity: Some(Decimal::ONE),
                max_market_quantity: None,
                min_notional: None,
                status: "trading".into(),
                trading_status: arb_domain::InstrumentTradingStatus::Trading,
                risk_limit_source: RiskLimitSource::NotApplicable,
                maintenance_margin_tiers: None,
                time: 1,
                timeliness: i64::MAX,
                source: "paper".into(),
            },
            ExecutionQuote {
                best_bid: Decimal::from(100),
                best_ask: Decimal::from(101),
                observed_at_ns: 1,
                valid_until_ns: i64::MAX,
            },
        ))
    }
}

struct Fixture {
    cleanup: AccountCleanup,
    paper: Arc<PaperAccount>,
    path: std::path::PathBuf,
}
impl Fixture {
    fn new(outcome: Outcome, positions: Vec<AccountPosition>, coverage: bool) -> Self {
        let path = std::env::temp_dir().join(format!(
            "reset-contract-{}-{}.sqlite3",
            std::process::id(),
            NEXT_DATABASE.fetch_add(1, Ordering::Relaxed)
        ));
        let paper = Arc::new(PaperAccount {
            positions: Mutex::new(positions),
            orders: Mutex::new(vec![]),
            open_orders: Mutex::new(vec![]),
            cancel_calls: Mutex::new(vec![]),
            queries: Mutex::new(vec![]),
            snapshot_calls: AtomicU64::new(0),
            snapshot_failures: Mutex::new(VecDeque::new()),
            open_order_failures: AtomicBool::new(false),
            cancel_timeout: AtomicBool::new(false),
            query_invalid: AtomicBool::new(false),
            outcome,
            confirmed: AtomicBool::new(false),
            coverage,
        });
        let cleanup = AccountCleanup {
            request: request(),
            market_type: arb_domain::MarketType::UsdmFutures,
            snapshots: paper.clone(),
            preparation: paper.clone(),
            execution: paper.clone(),
            recovery: paper.clone(),
            markets: paper.clone(),
            ledger: LedgerService::new(Arc::new(SqlitePersistenceAdapter::open(&path).unwrap())),
            cash_assets: HashSet::new(),
        };
        Self {
            cleanup,
            paper,
            path,
        }
    }
    async fn run(
        &self,
        prefix: &str,
    ) -> Result<AccountCleanupReport, arb_engine_core::AccountCleanupError> {
        let mut sequence = 0;
        self.cleanup
            .run(
                &["BTCUSDT".into()],
                || {
                    sequence += 1;
                    Ok(ClientOrderId::new(format!("{prefix}{sequence}")).unwrap())
                },
                &CancellationToken::new(),
            )
            .await
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.path.display()));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cleanup_read_retries_transport_and_http_failures_with_bounded_backoff() {
    let attempts = Arc::new(AtomicU64::new(0));
    let started = tokio::time::Instant::now();
    let result: Result<(), _> = cleanup_read("test read", {
        let attempts = attempts.clone();
        move || {
            let attempt = attempts.fetch_add(1, Ordering::AcqRel);
            async move {
                match attempt {
                    0 => Err(AccountDataError::Transport("offline".into())),
                    1 => Err(AccountDataError::Rejected {
                        status: 408,
                        code: "timeout".into(),
                        message: "retry".into(),
                    }),
                    2 => Err(AccountDataError::Rejected {
                        status: 429,
                        code: "rate_limit".into(),
                        message: "retry".into(),
                    }),
                    3 => Err(AccountDataError::Rejected {
                        status: 500,
                        code: "server".into(),
                        message: "retry".into(),
                    }),
                    4 => Err(AccountDataError::Rejected {
                        status: 503,
                        code: "unavailable".into(),
                        message: "retry".into(),
                    }),
                    5 => Err(AccountDataError::Rejected {
                        status: 200,
                        code: "business_rate_limit".into(),
                        message: "retry".into(),
                    }),
                    _ => Ok(()),
                }
            }
        }
    })
    .await;
    assert!(result.is_ok());
    assert_eq!(attempts.load(Ordering::Acquire), 7);
    assert_eq!(
        tokio::time::Instant::now().duration_since(started),
        Duration::from_secs(195)
    );
}

#[tokio::test(start_paused = true)]
async fn cleanup_read_stops_after_retry_budget_is_exhausted() {
    let attempts = AtomicU64::new(0);
    let started = tokio::time::Instant::now();
    let result: Result<(), _> = cleanup_read("offline", || {
        attempts.fetch_add(1, Ordering::Relaxed);
        async { Err(AccountDataError::Transport("offline".into())) }
    })
    .await;
    assert!(result.is_err());
    assert_eq!(attempts.load(Ordering::Relaxed), 7);
    assert_eq!(started.elapsed(), Duration::from_secs(195));
}

#[tokio::test(start_paused = true)]
async fn cleanup_read_does_not_retry_parameter_errors() {
    let attempts = Arc::new(AtomicU64::new(0));
    let result: Result<(), _> = cleanup_read("test parameters", {
        let attempts = attempts.clone();
        move || {
            attempts.fetch_add(1, Ordering::AcqRel);
            async { Err(AccountDataError::InvalidRequest("bad request".into())) }
        }
    })
    .await;
    assert!(result.is_err());
    assert_eq!(attempts.load(Ordering::Acquire), 1);
}

#[test]
fn cleanup_metadata_error_preserves_http_status_for_retry_classification() {
    let response = axum::http::Response::builder()
        .status(429)
        .body(String::new())
        .unwrap();
    let rate_limited = reqwest::Response::from(response)
        .error_for_status()
        .unwrap_err();
    let rate_limited = anyhow::Error::from_boxed(Box::new(rate_limited)).context("metadata lookup");
    let mapped = super::cleanup_metadata_error(rate_limited);
    assert!(matches!(
        mapped,
        AccountDataError::Rejected { status: 429, .. }
    ));
    assert!(mapped.is_retryable_read());

    let response = axum::http::Response::builder()
        .status(400)
        .body(String::new())
        .unwrap();
    let bad_request = reqwest::Response::from(response)
        .error_for_status()
        .unwrap_err();
    let mapped = super::cleanup_metadata_error(
        anyhow::Error::from_boxed(Box::new(bad_request)).context("metadata lookup"),
    );
    assert!(matches!(
        mapped,
        AccountDataError::Rejected { status: 400, .. }
    ));
    assert!(!mapped.is_retryable_read());
}

#[tokio::test(start_paused = true)]
async fn cleanup_reuses_production_ids_and_records_parameter_rejection_without_querying() {
    let fixture = Fixture::new(
        Outcome::InvalidOrder,
        vec![position(PositionSide::Long, 2)],
        true,
    );
    let error = fixture
        .cleanup
        .run(
            &["BTCUSDT".into()],
            || {
                crate::runtime_support::execution_client_order_id()
                    .map_err(|error| arb_engine_core::AccountCleanupError(error.to_string()))
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.0.contains("51000"));
    {
        let orders = fixture.paper.orders.lock().unwrap();
        assert_eq!(orders.len(), 1);
        let id = orders[0].client_order_id.as_str();
        assert_eq!(id.len(), 18);
        assert!(id.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    }
    assert!(fixture.paper.queries.lock().unwrap().is_empty());
    assert!(
        fixture
            .cleanup
            .ledger
            .recover_account(&account())
            .await
            .unwrap()
            .unresolved_orders
            .is_empty()
    );
    assert_eq!(
        fixture.paper.positions.lock().unwrap()[0].quantity,
        Decimal::TWO
    );
}

#[tokio::test(start_paused = true)]
async fn cleanup_reset_ignores_legacy_invalid_id_and_clears_it_after_exchange_cleanup() {
    let fixture = Fixture::new(
        Outcome::Unknown,
        vec![position(PositionSide::Long, 2)],
        true,
    );
    fixture.paper.query_invalid.store(true, Ordering::Release);
    let started = tokio::time::Instant::now();
    let error = fixture.run("legacy_").await.unwrap_err();
    assert!(error.0.contains("Parameter clOrdId error"));
    assert!(error.0.contains("legacy_1"));
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(fixture.paper.orders.lock().unwrap().len(), 1);

    // The next explicit reset reads the exchange balance, ignoring the historical invalid ID.
    fixture.paper.query_invalid.store(false, Ordering::Release);
    fixture.paper.confirmed.store(true, Ordering::Release);
    fixture.paper.queries.lock().unwrap().clear();
    assert_eq!(fixture.run("reset").await.unwrap().submitted_orders, 1);
    assert_eq!(fixture.paper.orders.lock().unwrap().len(), 2);
    assert!(
        fixture.paper.positions.lock().unwrap()[0]
            .quantity
            .is_zero()
    );
    assert_eq!(
        fixture
            .paper
            .queries
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| id.to_string())
            .collect::<Vec<_>>(),
        ["reset1"],
    );

    // The application uses this same reset after all products finish, deleting old intents too.
    SqlitePersistenceAdapter::open(&fixture.path)
        .unwrap()
        .reset_trading_state()
        .await
        .unwrap();
    assert!(
        fixture
            .cleanup
            .ledger
            .recover_account(&account())
            .await
            .unwrap()
            .unresolved_orders
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn cleanup_retries_first_snapshot_failure_then_submits_once() {
    let fixture = Fixture::new(Outcome::Full, vec![position(PositionSide::Long, 2)], true);
    fixture.paper.snapshot_failures.lock().unwrap().push_back(1);
    let report = fixture.run("snapshot-first").await.unwrap();
    assert_eq!(report.submitted_orders, 1);
    assert_eq!(fixture.paper.orders.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn cleanup_does_not_duplicate_after_post_fill_snapshot_failure() {
    let fixture = Fixture::new(Outcome::Full, vec![position(PositionSide::Long, 2)], true);
    fixture.paper.snapshot_failures.lock().unwrap().push_back(2);
    let report = fixture.run("snapshot-post-fill").await.unwrap();
    assert_eq!(report.submitted_orders, 1);
    assert_eq!(fixture.paper.orders.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn cleanup_queries_original_id_after_submit_timeout_without_resubmitting() {
    let fixture = Fixture::new(
        Outcome::Timeout,
        vec![position(PositionSide::Long, 2)],
        true,
    );
    fixture.paper.confirmed.store(true, Ordering::Release);
    let report = fixture.run("submit-timeout").await.unwrap();
    assert_eq!(report.submitted_orders, 1);
    assert_eq!(fixture.paper.orders.lock().unwrap().len(), 1);
    let queries = fixture.paper.queries.lock().unwrap();
    assert_eq!(queries.len(), 1);
    assert_eq!(queries[0].0.as_str(), "submit-timeout1");
}

#[tokio::test(start_paused = true)]
async fn cleanup_queries_original_id_after_cancel_timeout_without_resubmitting() {
    let fixture = Fixture::new(Outcome::Full, vec![], true);
    let locator = OrderLocator {
        venue: Venue::Binance,
        market_type: arb_domain::MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        venue_order_id: Some("venue-existing-1".into()),
        client_order_id: ClientOrderId::new("existing-1").unwrap(),
    };
    fixture.paper.open_orders.lock().unwrap().push(locator);
    fixture.paper.cancel_timeout.store(true, Ordering::Release);

    let report = fixture.run("cancel-timeout").await.unwrap();
    assert_eq!(report.cancelled_orders, 1);
    assert!(fixture.paper.orders.lock().unwrap().is_empty());
    assert_eq!(
        fixture.paper.cancel_calls.lock().unwrap().as_slice(),
        [ClientOrderId::new("existing-1").unwrap()].as_slice()
    );
    assert_eq!(
        fixture
            .paper
            .queries
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["existing-1"]
    );
    assert!(fixture.paper.open_orders.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn cleanup_cancellation_interrupts_read_backoff() {
    let fixture = Fixture::new(Outcome::Full, vec![], true);
    fixture
        .paper
        .open_order_failures
        .store(true, Ordering::Release);
    let shutdown = CancellationToken::new();
    let catalog = ["BTCUSDT".into()];
    let run = fixture
        .cleanup
        .run(&catalog, || unreachable!("no orders"), &shutdown);
    let cancel = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        shutdown.cancel();
    };
    let (result, ()) = tokio::join!(run, cancel);
    let error = result.unwrap_err();
    assert!(error.0.contains("清理已中断"));
    assert!(fixture.paper.orders.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn cleanup_closes_both_directions_and_retries_only_authoritative_residual() {
    let fixture = Fixture::new(
        Outcome::Partial,
        vec![
            position(PositionSide::Long, 2),
            position(PositionSide::Short, 1),
        ],
        true,
    );
    assert_eq!(fixture.run("partial").await.unwrap().submitted_orders, 3);
    let orders = fixture.paper.orders.lock().unwrap();
    assert_eq!(
        orders
            .iter()
            .map(|order| (order.side, order.quantity))
            .collect::<Vec<_>>(),
        vec![
            (OrderSide::Sell, Decimal::TWO),
            (OrderSide::Sell, Decimal::ONE),
            (OrderSide::Buy, Decimal::ONE)
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn cleanup_reset_uses_current_flat_exchange_state_despite_old_pending() {
    let fixture = Fixture::new(
        Outcome::Unknown,
        vec![position(PositionSide::Long, 2)],
        true,
    );
    assert!(fixture.run("first").await.is_err());
    assert_eq!(fixture.paper.orders.lock().unwrap().len(), 1);
    assert_eq!(
        fixture
            .cleanup
            .ledger
            .recover_account(&account())
            .await
            .unwrap()
            .unresolved_orders
            .len(),
        1
    );
    {
        let queries = fixture.paper.queries.lock().unwrap();
        assert!(queries.iter().all(|(id, _)| id.as_str() == "first1"));
        assert!(
            queries
                .windows(2)
                .all(|pair| pair[1].1.duration_since(pair[0].1)
                    >= arb_engine_core::ASTRO_ORDER_CHECK_DELAY)
        );
    }
    // Venue facts now show the old order already filled. Local pending does not require recovery.
    fixture.paper.positions.lock().unwrap()[0].quantity = Decimal::ZERO;
    fixture.paper.queries.lock().unwrap().clear();
    assert_eq!(fixture.run("reset").await.unwrap().submitted_orders, 0);
    assert_eq!(fixture.paper.orders.lock().unwrap().len(), 1);
    assert!(fixture.paper.queries.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn cleanup_never_resubmits_against_stale_or_incomplete_account_facts() {
    let fixture = Fixture::new(Outcome::Stale, vec![position(PositionSide::Long, 2)], true);
    assert!(fixture.run("stale").await.is_err());
    assert_eq!(fixture.paper.orders.lock().unwrap().len(), 1);
    let fixture = Fixture::new(Outcome::Full, vec![position(PositionSide::Long, 2)], false);
    assert!(fixture.run("uncovered").await.is_err());
    assert!(fixture.paper.orders.lock().unwrap().is_empty());
}

#[test]
fn cleanup_cash_covers_every_wallet_asset_preserves_cash_and_rejects_locked_or_unknown_assets() {
    let fixture = Fixture::new(Outcome::Full, vec![], true);
    let mut request = request();
    request.instruments[0].key.market_type = arb_domain::MarketType::Spot;
    let balance = |asset: &str| AccountBalance {
        key: BalanceKey {
            account: account(),
            market_type: arb_domain::MarketType::Spot,
            asset: asset.into(),
        },
        total: Decimal::TWO,
        available: Decimal::TWO,
        source_version: None,
        observed_at_ns: 1,
        source: "paper".into(),
    };
    let mut snapshot = AccountSnapshot {
        account: account(),
        covered_positions: vec![],
        covered_balance_markets: vec![arb_domain::MarketType::Spot],
        positions: vec![],
        balances: vec![
            balance("BTC"),
            balance("USDT"),
            balance("EUR"),
            balance("ARS"),
        ],
        risks: vec![],
        observed_at_ns: 1,
        source: "paper".into(),
    };
    let cash = HashSet::from(["USDT".into()]);
    let positions = cleanup_cash_positions(
        &snapshot,
        &request,
        arb_domain::MarketType::Spot,
        fixture.paper.as_ref(),
        &cash,
    )
    .unwrap();
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].quantity, Decimal::TWO);
    let mut cash_only = snapshot.clone();
    cash_only.balances.remove(0);
    assert!(
        cleanup_cash_positions(
            &cash_only,
            &request,
            arb_domain::MarketType::Spot,
            fixture.paper.as_ref(),
            &cash,
        )
        .unwrap()
        .is_empty()
    );
    snapshot.balances[0].available = Decimal::ONE;
    assert!(
        cleanup_cash_positions(
            &snapshot,
            &request,
            arb_domain::MarketType::Spot,
            fixture.paper.as_ref(),
            &cash
        )
        .is_err()
    );
    snapshot.balances[0] = balance("NOT-IN-CATALOG");
    assert!(
        cleanup_cash_positions(
            &snapshot,
            &request,
            arb_domain::MarketType::Spot,
            fixture.paper.as_ref(),
            &cash
        )
        .is_err()
    );
}
