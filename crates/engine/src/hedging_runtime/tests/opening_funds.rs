//! 覆盖正常 Tick 下单的组合保证金、现金余额和金额步长边界。
//!
//! 测试只装配进程内 `HedgingStrategyWorker`、TickStore、AccountMirror 和纸面执行 Port；不启动
//! SQLite、账户采集或交易所连接。它们固定资金门禁、双腿 prepare/place 准入、BBO/pending
//! 阻塞、合约按名义 ÷ 杠杆读取可用保证金并先缩到最小块、双腿 minNotional 与共同步长、期汇独立步长和较大腿预算、剩余额度不足时静默等待
//! 但仍可平仓，以及市场最小批次与最大仓位的取整边界；自动开平共用模式等待与方向盘口，
//! 盘口按源时间 freshness 准入；有限阶梯平仓可低于开仓最小块且仍走双腿计划，零档保持全平，
//! 异常停单、停用与风险强减有独立顺序。

mod leg_completion;

use super::super::executor::{
    self, LegTargets, PlannedPairBatch, TargetExecutionContext, TargetExecutionSize,
    leg_available_opening_balance, plan_order_legs,
};
use super::*;
use crate::{AccountExecutionPorts, OpeningBalancePolicy};
use crate::{ExchangeEventHub, MarketChangeHub, MarketStore, RuntimeHedgingStore, TickStore};
use arb_domain::{
    AccountBalance, BalanceKey, HedgingExecutionSettings, HedgingNotionalExecutionSettings,
    HedgingRecord, OrderAcknowledgement, ReferenceData, StoredHedging, SubmitOrder,
};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderPreparationPort};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{borrow::Cow, sync::Arc};
use tokio::sync::mpsc;

struct OpeningFixture {
    long: HedgingLeg,
    short: HedgingLeg,
    runtime: SharedRuntimeHedging,
    ticks: Arc<TickStore>,
    accounts: Arc<AccountMirror>,
    worker: HedgingStrategyWorker,
    submissions: mpsc::UnboundedReceiver<PaperSubmission>,
}

struct RejectPreparationPort {
    inner: PaperExecutionPort,
}

#[async_trait]
impl OrderPreparationPort for RejectPreparationPort {
    async fn prepare_order(&self, _: &arb_domain::PrepareOrder) -> Result<(), OrderExecutionError> {
        Err(OrderExecutionError::rejected(
            400,
            "opening-funds-fixture",
            "prepare denied",
        ))
    }
}

struct NamespacedCashPreparationPort;

#[async_trait]
impl OrderPreparationPort for NamespacedCashPreparationPort {
    async fn prepare_order(&self, _: &arb_domain::PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }

    fn cash_balance_asset<'a>(&self, _: &str, asset: &'a str) -> Option<Cow<'a, str>> {
        Some(Cow::Owned(format!("BINANCE:{asset}")))
    }
}

#[async_trait]
impl OrderExecutionPort for RejectPreparationPort {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        self.inner.submit_order(order).await
    }
}

fn notional(position: i64) -> HedgingNotionalExecutionSettings {
    HedgingNotionalExecutionSettings {
        max_position_notional: Decimal::from(position),
    }
}

fn metadata_with_step(leg: &HedgingLeg, step: Decimal) -> ReferenceData {
    let ReferenceData::Instrument(mut metadata) = metadata(leg) else {
        unreachable!("metadata fixture must be an instrument");
    };
    metadata.quantity_step = Some(step);
    metadata.min_quantity = Some(step);
    ReferenceData::Instrument(metadata)
}

#[allow(clippy::too_many_lines)] // Assemble a single offline execution boundary explicitly.
async fn opening_fixture(
    prices: (i64, i64),
    settings: HedgingNotionalExecutionSettings,
    policies: (OpeningBalancePolicy, OpeningBalancePolicy),
    status: HedgingStatus,
    target: Decimal,
    reject_short_prepare: bool,
) -> OpeningFixture {
    let long = leg(
        Venue::Okx,
        MarketType::Swap,
        "BTC-USDT-SWAP",
        "opening-long",
    );
    let short = leg(
        Venue::Binance,
        MarketType::UsdmFutures,
        "BTCUSDT",
        "opening-short",
    );
    let record = HedgingRecord {
        state: StoredHedging {
            hedging: arb_domain::Hedging {
                id: "opening-funds".into(),
                long: long.clone(),
                short: short.clone(),
                scale: Decimal::ONE,
                quantity: target,
                status,
                strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                params: vec![
                    Some(settings.max_position_notional),
                    Some(Decimal::from(-10_000)),
                    Some(Decimal::from(-20_000)),
                ],
                position_ladder: None,
                created_at_ns: 1,
            },
            display_name: "opening funds".into(),
            keyword: "opening-funds".into(),
            written_notional: None,
        },
        execution: HedgingExecutionSettings {
            mode: arb_domain::TradingMode::Boost,
            notional: Some(settings),
            ..HedgingExecutionSettings::default()
        },
    };
    let runtime_store = Arc::new(RuntimeHedgingStore::new());
    let runtime = Arc::new(RuntimeHedgingState {
        record: runtime_store.install(record).await,
        ratio_ranges: Mutex::new((None, None)),
        card: runtime_store.card("opening-funds").await,
        observation: Mutex::new(None),
    });

    runtime.card.lock().await.started_at_ns = None;
    let ticks = Arc::new(TickStore::new());
    ticks
        .reset(HashSet::from([
            hedging_pair_id(&long),
            hedging_pair_id(&short),
        ]))
        .await;
    let changes = Arc::new(MarketChangeHub::new());
    changes
        .reset(HashSet::from([
            hedging_pair_id(&long),
            hedging_pair_id(&short),
        ]))
        .await;
    let markets = Arc::new(MarketStore::new());
    markets
        .reset(HashSet::from([hedging_pair(&long), hedging_pair(&short)]))
        .await;
    markets
        .apply(metadata_with_step(&long, Decimal::new(1, 2)))
        .await;
    markets
        .apply(metadata_with_step(&short, Decimal::new(1, 2)))
        .await;

    let (fact_sender, _fact_receiver) = mpsc::channel(8);
    let accounts = Arc::new(AccountMirror::new(fact_sender));
    accounts
        .apply_position_frame(position(&long, PositionSide::Long))
        .await;
    accounts
        .apply_position_frame(position(&short, PositionSide::Short))
        .await;

    let (submission_sender, submissions) = mpsc::unbounded_channel();
    let long_port = Arc::new(PaperExecutionPort {
        label: "long",
        submissions: submission_sender.clone(),
    });
    let short_port = Arc::new(PaperExecutionPort {
        label: "short",
        submissions: submission_sender.clone(),
    });
    let execution = Arc::new(AccountExecutionRegistry::default());
    execution
        .register(
            hedging_account_scope(&long),
            long.market_type,
            AccountExecutionPorts {
                order_latency: Arc::default(),
                preparation: long_port.clone(),
                execution: long_port,
                recovery: None,
                supervisor: None,
                history: None,
                health: None,
                managed_instruments: None,
                opening_balance_policy: policies.0,
            },
        )
        .await;
    if reject_short_prepare {
        let short_port = Arc::new(RejectPreparationPort {
            inner: PaperExecutionPort {
                label: "short",
                submissions: submission_sender,
            },
        });
        execution
            .register(
                hedging_account_scope(&short),
                short.market_type,
                AccountExecutionPorts {
                    order_latency: Arc::default(),
                    preparation: short_port.clone(),
                    execution: short_port,
                    recovery: None,
                    supervisor: None,
                    history: None,
                    health: None,
                    managed_instruments: None,
                    opening_balance_policy: policies.1,
                },
            )
            .await;
    } else {
        execution
            .register(
                hedging_account_scope(&short),
                short.market_type,
                AccountExecutionPorts {
                    order_latency: Arc::default(),
                    preparation: short_port.clone(),
                    execution: short_port,
                    recovery: None,
                    supervisor: None,
                    history: None,
                    health: None,
                    managed_instruments: None,
                    opening_balance_policy: policies.1,
                },
            )
            .await;
    }

    let locks = Arc::new(PairLockRegistry::new());
    let worker = HedgingStrategyWorker {
        runtime_hedgings: runtime_store.clone(),
        runtime_settings: Arc::default(),
        id: "opening-funds".into(),
        runtime_state: runtime.clone(),
        ticks: ticks.clone(),
        markets,
        accounts: accounts.clone(),
        changes,
        execution,
        exchange_events: Arc::new(ExchangeEventHub::new()),
        locks,
        trade_logs: test_trade_logs(),
        fx: Arc::default(),
    };
    let fixture = OpeningFixture {
        long,
        short,
        runtime,
        ticks,
        accounts,
        worker,
        submissions,
    };
    fixture.publish_bbo(prices.0, prices.1, 0).await;
    fixture
}

impl OpeningFixture {
    async fn publish_bbo(&self, long_price: i64, short_price: i64, age_ns: i64) {
        let now_ns = unix_timestamp_ns().unwrap();
        self.ticks
            .apply(bbo_frame(&self.long, long_price, now_ns - age_ns))
            .await;
        self.ticks
            .apply(bbo_frame(&self.short, short_price, now_ns - age_ns))
            .await;
    }

    async fn evaluate(&self) {
        let mut revision = None;
        let mut observation = TickLogState::default();
        Box::pin(self.worker.evaluate_tick(&mut revision, &mut observation))
            .await
            .unwrap();
    }

    async fn balance(&self, leg: &HedgingLeg, available: Decimal) {
        accounts_apply_balance(&self.accounts, leg, available).await;
    }

    async fn set_positions(&self, long_quantity: Decimal, short_quantity: Decimal) {
        let mut long = position(&self.long, PositionSide::Long);
        long.quantity = long_quantity;
        let mut short = position(&self.short, PositionSide::Short);
        short.quantity = short_quantity;
        self.accounts.apply_position_frame(long).await;
        self.accounts.apply_position_frame(short).await;
        let quotes = self.context().await.quotes;
        let hedging = &self.runtime.record.read().await.state.hedging;
        crate::test_support::seed_owned_position(
            &self.accounts,
            hedging,
            PositionSide::Long,
            long_quantity,
            (quotes.first.bid_price + quotes.first.ask_price) / Decimal::TWO,
        )
        .await;
        crate::test_support::seed_owned_position(
            &self.accounts,
            hedging,
            PositionSide::Short,
            short_quantity,
            (quotes.second.bid_price + quotes.second.ask_price) / Decimal::TWO,
        )
        .await;
    }

    fn submissions(&mut self) -> Vec<PaperSubmission> {
        let mut values = Vec::new();
        while let Ok(value) = self.submissions.try_recv() {
            values.push(value);
        }
        values
    }

    async fn observation(&self) -> HedgingTickObservation {
        self.runtime.observation.lock().await.unwrap()
    }

    async fn context(&self) -> TargetExecutionContext {
        TargetExecutionContext {
            hl_close_allow_reverse_position: false,
            fx: QuoteFx::SAME,
            record: self.runtime.record.read().await.clone(),
            quotes: self
                .ticks
                .fresh_pair_bbo(
                    hedging_pair_id(&self.long),
                    hedging_pair_id(&self.short),
                    unix_timestamp_ns().unwrap(),
                )
                .await
                .unwrap(),
            long_actual: position(&self.long, PositionSide::Long),
            short_actual: position(&self.short, PositionSide::Short),
            long_metadata: self
                .worker
                .markets
                .instrument(&hedging_pair(&self.long))
                .await
                .unwrap(),
            short_metadata: self
                .worker
                .markets
                .instrument(&hedging_pair(&self.short))
                .await
                .unwrap(),
            long_ports: self
                .worker
                .execution
                .resolve(&hedging_account_scope(&self.long), self.long.market_type)
                .await
                .unwrap(),
            short_ports: self
                .worker
                .execution
                .resolve(&hedging_account_scope(&self.short), self.short.market_type)
                .await
                .unwrap(),
            unresolved: self.worker.unresolved_legs("opening-funds").await,
            now_ns: unix_timestamp_ns().unwrap(),
        }
    }
}

async fn accounts_apply_balance(accounts: &AccountMirror, leg: &HedgingLeg, available: Decimal) {
    accounts
        .apply_balance_frame(AccountBalance {
            key: BalanceKey {
                account: hedging_account_scope(leg),
                market_type: leg.market_type,
                asset: "USDT".into(),
            },
            total: available,
            available,
            source_version: Some(1),
            observed_at_ns: unix_timestamp_ns().unwrap(),
            source: "opening-funds-fixture".into(),
        })
        .await;
}

fn assert_pair_orders(orders: &[PaperSubmission], quantity: Decimal, reduce_only: bool) {
    assert_eq!(orders.len(), 2);
    assert_eq!(
        orders
            .iter()
            .map(|submission| submission.label)
            .collect::<HashSet<_>>(),
        HashSet::from(["long", "short"])
    );
    for submission in orders {
        assert_eq!(submission.order.quantity, quantity);
        assert_eq!(submission.order.reduce_only, reduce_only);
    }
}

#[tokio::test]
async fn futures_ratio_rounds_distinct_lots_and_requires_both_opening_preparations() {
    for reject_prepare in [false, true] {
        let mut fixture = opening_fixture(
            (4000, 90),
            notional(500),
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::ZERO,
            reject_prepare,
        )
        .await;
        {
            let mut record = fixture.runtime.record.write().await;
            record.state.hedging.strategy = arb_domain::FUTURES_RATIO_STRATEGY_ID.into();
            record.state.hedging.params = arb_domain::FuturesRatioConfig {
                entry_ratio: Decimal::from(45),
                exit_ratio: Decimal::from(46),
                position_value_ratio: Decimal::ONE,
                regression_ratio: None,
            }
            .params(Decimal::from(500));
        }
        fixture
            .worker
            .markets
            .apply(metadata_with_step(&fixture.long, Decimal::new(1, 3)))
            .await;
        fixture
            .worker
            .markets
            .apply(metadata_with_step(&fixture.short, Decimal::new(1, 1)))
            .await;
        let (events, _queue) = crate::core_events::EventPublisher::full_for_test();
        fixture
            .worker
            .runtime_hedgings
            .install_event_publisher(events.clone());
        if !reject_prepare {
            let mut record = fixture.runtime.record.write().await;
            record.execution.card_options.greater_price_alert = Some(Decimal::ONE);
            fixture
                .runtime
                .card
                .lock()
                .await
                .price_alert
                .last_warning_at_ms = Some(0);
        }
        fixture.publish_bbo(4000, 90, 0).await;
        fixture.evaluate().await;
        let orders = fixture.submissions();
        assert!(events.dropped() > 0);
        let lock = fixture
            .worker
            .locks
            .try_acquire(
                "after-event".to_owned(),
                pair_leg_lock_key(&fixture.long),
                pair_leg_lock_key(&fixture.short),
            )
            .await
            .expect("the event queue must not hold the trading lock");
        assert!(fixture.worker.locks.release(&lock).await);
        if reject_prepare {
            assert!(orders.is_empty());
            assert!(fixture.runtime.card.lock().await.stopped);
            continue;
        }
        assert_eq!(orders.len(), 2, "{:?}", fixture.observation().await);
        let long = orders
            .iter()
            .find(|order| order.label == "long")
            .unwrap()
            .order
            .quantity;
        let short = orders
            .iter()
            .find(|order| order.label == "short")
            .unwrap()
            .order
            .quantity;
        assert_eq!(long, Decimal::new(4, 3));
        assert_eq!(short, Decimal::new(2, 1));
        assert!(long * Decimal::from(4000) <= Decimal::from(30));
        assert!(short * Decimal::from(90) <= Decimal::from(30));
        assert!(long * Decimal::from(4001) <= Decimal::from(500));
    }
}

#[tokio::test]
async fn both_exchange_margin_legs_place_without_cash_balances() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::from(2),
        false,
    )
    .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert_pair_orders(&fixture.submissions(), Decimal::new(121, 2), false);
}

#[tokio::test]
async fn missing_or_zero_cash_on_one_cash_leg_blocks_both_orders() {
    for available in [None, Some(Decimal::ZERO)] {
        let mut fixture = opening_fixture(
            (10, 10),
            notional(50),
            (
                OpeningBalancePolicy::CashAvailable,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::ONE,
            false,
        )
        .await;
        if let Some(available) = available {
            fixture.balance(&fixture.long.clone(), available).await;
        }
        fixture.publish_bbo(10, 10, 0).await;
        fixture.evaluate().await;
        assert!(fixture.submissions().is_empty());
        assert!(matches!(
            fixture.observation().await,
            HedgingTickObservation::OpeningBalanceUnavailable { role: "long" }
                | HedgingTickObservation::OpeningBalanceInsufficient { role: "long", .. }
        ));
    }
}

#[tokio::test]
async fn one_cash_leg_caps_pair_while_margin_peer_has_no_cash_row() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::CashAvailable,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::from(2),
        false,
    )
    .await;
    fixture
        .balance(&fixture.long.clone(), Decimal::from(12))
        .await;
    // 12 cannot carry the smallest block at its worst price; 13 can.
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::OpeningBalanceInsufficient { role: "long", .. }
    ));
    assert_running_untouched(&fixture).await;
    fixture
        .balance(&fixture.long.clone(), Decimal::from(13))
        .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert_pair_orders(&fixture.submissions(), Decimal::new(121, 2), false);
}

#[tokio::test]
async fn two_cash_legs_use_the_smaller_available_balance() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::CashAvailable,
            OpeningBalancePolicy::CashAvailable,
        ),
        HedgingStatus::Running,
        Decimal::from(2),
        false,
    )
    .await;
    fixture
        .balance(&fixture.long.clone(), Decimal::from(100))
        .await;
    fixture
        .balance(&fixture.short.clone(), Decimal::from(11))
        .await;
    // 11 cannot carry the smallest block at its worst price; 13 can.
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::OpeningBalanceInsufficient { role: "short", .. }
    ));
    assert_running_untouched(&fixture).await;
    fixture
        .balance(&fixture.short.clone(), Decimal::from(13))
        .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert_pair_orders(&fixture.submissions(), Decimal::new(121, 2), false);
}

#[tokio::test]
async fn closing_ignores_cash_balance_gate() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::CashAvailable,
            OpeningBalancePolicy::CashAvailable,
        ),
        HedgingStatus::ReduceOnly,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture
        .set_positions(Decimal::new(1, 2), Decimal::new(1, 2))
        .await;
    fixture.publish_bbo(10, 10, 0).await;
    // Tick yields explicit close to the independent scanner; the shared planner still ignores
    // opening cash gates for reductions.
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    {
        let mut record = fixture.runtime.record.write().await;
        record.state.hedging.status = HedgingStatus::Running;
        record.state.hedging.params[1] = Some(Decimal::from(20_000));
        record.state.hedging.params[2] = Some(Decimal::from(10_000));
    }
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert_pair_orders(&fixture.submissions(), Decimal::new(1, 2), true);
}

#[tokio::test]
async fn zero_point_zero_one_step_reports_pair_minimum_and_does_not_place() {
    let mut fixture = opening_fixture(
        (1929, 1953),
        notional(20),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::new(1, 2),
        false,
    )
    .await;
    fixture.publish_bbo(1929, 1953, 0).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::OpeningBlockAboveCapacity {
            minimum_quantity,
            ..
        } if minimum_quantity == Decimal::new(1, 2)
    ));
}

#[tokio::test]
async fn position_budget_and_exchange_minimums_set_the_executable_quantity() {
    for (budget, exchange_minimum, expected_quantity) in [
        (Decimal::from(6), Decimal::ZERO, Some(Decimal::from(10))),
        (
            Decimal::from(6),
            Decimal::from(5),
            Some(Decimal::from(1140)),
        ),
        (
            Decimal::new(1_005_024, 5),
            Decimal::from(5),
            Some(Decimal::from(1140)),
        ),
    ] {
        let settings = HedgingNotionalExecutionSettings {
            max_position_notional: budget,
        };
        let mut fixture = opening_fixture(
            (1, 1),
            settings,
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::ZERO,
            false,
        )
        .await;
        {
            let mut record = fixture.runtime.record.write().await;
            record.execution.min_order_notional = Decimal::new(1, 2);
            record.execution.max_order_notional = Decimal::from(30);
            record.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
            record.state.hedging.params = vec![
                Some(Decimal::ONE),
                Some(Decimal::from(18)),
                Some(Decimal::from(16)),
            ];
        }
        for (leg, bid, ask) in [
            (&fixture.long, Decimal::new(4399, 6), Decimal::new(44, 4)),
            (&fixture.short, Decimal::new(4408, 6), Decimal::new(4409, 6)),
        ] {
            let ReferenceData::Instrument(mut metadata) = metadata_with_step(leg, Decimal::TEN)
            else {
                unreachable!();
            };
            metadata.price_tick = Some(Decimal::new(1, 6));
            metadata.min_notional = Some(exchange_minimum);
            fixture
                .worker
                .markets
                .apply(ReferenceData::Instrument(metadata))
                .await;
            fixture
                .ticks
                .apply(
                    MarketFrame::new(
                        hedging_pair_id(leg),
                        None,
                        unix_timestamp_ns().unwrap(),
                        0,
                        [
                            (TickType::BidPrice, bid),
                            (TickType::AskPrice, ask),
                            (TickType::BidSize, Decimal::from(100_000)),
                            (TickType::AskSize, Decimal::from(100_000)),
                        ],
                    )
                    .unwrap(),
                )
                .await;
        }
        fixture.evaluate().await;
        let orders = fixture.submissions();
        if let Some(quantity) = expected_quantity {
            assert_pair_orders(&orders, quantity, false);
            assert!(fixture.observation().await.diagnostic().is_none());
        } else {
            assert!(orders.is_empty());
            assert!(matches!(
                fixture.observation().await,
                HedgingTickObservation::BatchIdle {
                    reason: "batch-quantity-unavailable"
                }
            ));
        }
        assert_eq!(
            fixture.runtime.record.read().await.execution.notional,
            Some(settings),
            "execution must never raise the user's saved budget"
        );
    }
}

#[tokio::test]
async fn forty_pair_notional_reaches_both_zero_point_zero_one_orders() {
    let mut fixture = opening_fixture(
        (1929, 1953),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    {
        // The incident workflow starts from a running spread strategy with no dynamic target.
        let mut record = fixture.runtime.record.write().await;
        record.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
        record.state.hedging.params = vec![
            Some(Decimal::ONE),
            Some(Decimal::from(94)),
            Some(Decimal::from(80)),
        ];
    }
    fixture.publish_bbo(1929, 1953, 0).await;
    fixture.evaluate().await;
    assert_pair_orders(&fixture.submissions(), Decimal::new(1, 2), false);
    assert_eq!(
        fixture.runtime.record.read().await.state.hedging.quantity,
        Decimal::new(1, 2)
    );
}

#[tokio::test]
async fn prepare_rejection_stops_both_openings_and_reports_the_error() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ONE,
        true,
    )
    .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    let card = fixture.runtime.card.lock().await;
    assert!(card.stopped);
    assert!(
        card.execution_error
            .as_ref()
            .unwrap()
            .contains("prepare denied")
    );
}

/// A shortage seen only in the local cache sends nothing and leaves no trace on the card.
async fn assert_running_untouched(fixture: &OpeningFixture) {
    assert_eq!(
        fixture.runtime.record.read().await.state.hedging.status,
        HedgingStatus::Running
    );
    let card = fixture.runtime.card.lock().await;
    assert!(!card.stopped && !card.disable_open && !card.pause_to_persist);
    assert!(card.execution_error.is_none() && card.funds_shortage.is_none());
}

#[tokio::test]
async fn cached_margin_shortage_does_not_use_up_the_order_rate_of_other_cards() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ONE,
        false,
    )
    .await;
    let now_ns = unix_timestamp_ns().unwrap();
    fixture
        .runtime
        .record
        .write()
        .await
        .execution
        .short_leverage = Some(Decimal::ONE);
    fixture
        .accounts
        .apply_risk_frame(arb_domain::AccountRisk {
            account: hedging_account_scope(&fixture.short),
            market_type: fixture.short.market_type,
            liquidation_probability: None,
            risk_metrics: vec![arb_domain::RiskMetric::available_margin(
                Some(Decimal::ONE),
                "USDT",
                now_ns,
                "test",
            )],
            source_version: Some(1),
            observed_at_ns: now_ns,
            source: "test".into(),
        })
        .await;
    for _ in 0..12 {
        fixture.publish_bbo(10, 10, 0).await;
        fixture.evaluate().await;
        assert!(matches!(
            fixture.observation().await,
            HedgingTickObservation::ExecutionResult {
                second: "margin-insufficient",
                ..
            }
        ));
    }
    assert!(fixture.submissions().is_empty());
    assert_running_untouched(&fixture).await;
    assert!(
        fixture
            .worker
            .runtime_hedgings
            .allows_trades(
                &[&fixture.long, &fixture.short],
                unix_timestamp_ns().unwrap()
            )
            .await
    );
}

#[tokio::test]
async fn all_modes_reject_stale_or_future_source_books_despite_fresh_receive_time() {
    for mode in [
        arb_domain::TradingMode::Standard,
        arb_domain::TradingMode::Boost,
        arb_domain::TradingMode::Slow,
    ] {
        let mut fixture = opening_fixture(
            (10, 11),
            notional(50),
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::ZERO,
            false,
        )
        .await;
        fixture.runtime.record.write().await.execution.mode = mode;
        for offset in [-60_000_000_000, 60_000_000_000] {
            let now = unix_timestamp_ns().unwrap();
            for (leg, price) in [(&fixture.long, 10), (&fixture.short, 11)] {
                let mut frame = bbo_frame(leg, price, now + offset);
                frame.timeliness_ns = -offset;
                fixture.ticks.apply(frame).await.unwrap();
            }
            fixture.evaluate().await;
            assert!(fixture.submissions().is_empty());
            assert!(matches!(
                fixture.observation().await,
                HedgingTickObservation::BatchIdle {
                    reason: "card-book-freshness"
                }
            ));
        }
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Keep mode wait, disappearing exit and submitted orders in one flow.
async fn automatic_close_uses_selected_mode_and_directional_taker_depth() {
    for strategy in [
        SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
        FUTURES_RATIO_STRATEGY_ID,
    ] {
        for mode in [
            arb_domain::TradingMode::Standard,
            arb_domain::TradingMode::Boost,
            arb_domain::TradingMode::Slow,
        ] {
            let mut fixture = opening_fixture(
                (11, 10),
                notional(50),
                (
                    OpeningBalancePolicy::ExchangeMargin,
                    OpeningBalancePolicy::ExchangeMargin,
                ),
                HedgingStatus::Running,
                Decimal::from(5),
                false,
            )
            .await;
            fixture
                .set_positions(Decimal::from(5), Decimal::from(5))
                .await;
            {
                let mut record = fixture.runtime.record.write().await;
                record.execution.mode = mode;
                record.execution.min_order_notional = Decimal::new(1, 2);
                record.state.hedging.strategy = strategy.into();
                record.state.hedging.params = if strategy == FUTURES_RATIO_STRATEGY_ID {
                    FuturesRatioConfig {
                        entry_ratio: Decimal::new(95, 2),
                        exit_ratio: Decimal::new(105, 2),
                        position_value_ratio: Decimal::ONE,
                        regression_ratio: None,
                    }
                    .params(Decimal::from(50))
                } else {
                    vec![
                        Some(Decimal::from(50)),
                        Some(Decimal::from(300)),
                        Some(Decimal::from(100)),
                    ]
                };
            }
            // The seeded ratio legs differ in cost; keep this test on pair sizing.
            fixture.runtime.card.lock().await.single_leg = strategy == FUTURES_RATIO_STRATEGY_ID;
            let mut revision = None;
            let mut observation = TickLogState::default();
            if mode != arb_domain::TradingMode::Boost {
                Box::pin(
                    fixture
                        .worker
                        .evaluate_tick(&mut revision, &mut observation),
                )
                .await
                .unwrap();
                assert!(fixture.submissions().is_empty());
                let actual = fixture.observation().await;
                assert!(
                    matches!(
                        actual,
                        HedgingTickObservation::BatchIdle {
                            reason: "mode-signal-wait"
                        }
                    ),
                    "{strategy} {mode:?}: {actual:?}"
                );
                assert_eq!(
                    fixture.runtime.record.read().await.state.hedging.quantity,
                    Decimal::from(5)
                );
                assert!(
                    !fixture
                        .worker
                        .locks
                        .is_held(&pair_leg_lock_key(&fixture.long))
                        .await
                );
                if strategy == FUTURES_RATIO_STRATEGY_ID {
                    let h = fixture.runtime.record.read().await.state.hedging.clone();
                    assert_eq!(
                        fixture
                            .worker
                            .runtime_hedgings
                            .closing_ratio(&h, Decimal::from(4), Decimal::TWO)
                            .await,
                        Some(Decimal::TWO),
                        "waiting for mode did not cache the discarded 5/5 ratio"
                    );
                }
                tokio::time::sleep(Duration::from_millis(310)).await;
                Box::pin(
                    fixture
                        .worker
                        .evaluate_tick(&mut revision, &mut observation),
                )
                .await
                .unwrap();
                assert!(
                    fixture.submissions().is_empty(),
                    "no new Tick means no delayed close"
                );
                fixture.publish_bbo(10, 11, 0).await;
                Box::pin(
                    fixture
                        .worker
                        .evaluate_tick(&mut revision, &mut observation),
                )
                .await
                .unwrap();
                let orders = fixture.submissions();
                assert!(
                    orders.is_empty(),
                    "a disappeared exit must not latch zero: {strategy} {mode:?} {:?}",
                    orders
                        .iter()
                        .map(|o| (o.label, o.order.side, o.order.quantity))
                        .collect::<Vec<_>>()
                );
                assert_eq!(
                    fixture.runtime.record.read().await.state.hedging.quantity,
                    Decimal::from(5)
                );
            }
            // FR evaluates at most once per 20ms.
            tokio::time::sleep(Duration::from_millis(21)).await;
            // Closing consumes long bid size 2 / short ask size 3, not opening's 7 / 9.
            // The reappeared exit has to hold for the whole wait again.
            let waits: &[u64] = if mode == arb_domain::TradingMode::Boost {
                &[0]
            } else {
                &[0, 310]
            };
            for wait_ms in waits {
                assert!(fixture.submissions().is_empty());
                tokio::time::sleep(Duration::from_millis(*wait_ms)).await;
                let now_ns = unix_timestamp_ns().unwrap();
                for (leg, bid, ask, bid_size, ask_size) in [
                    (&fixture.long, 109, 111, 2, 7),
                    (&fixture.short, 99, 101, 9, 3),
                ] {
                    fixture
                        .ticks
                        .apply(
                            MarketFrame::new(
                                hedging_pair_id(leg),
                                None,
                                now_ns,
                                0,
                                [
                                    (TickType::BidPrice, Decimal::new(bid, 1)),
                                    (TickType::AskPrice, Decimal::new(ask, 1)),
                                    (TickType::BidSize, Decimal::from(bid_size)),
                                    (TickType::AskSize, Decimal::from(ask_size)),
                                ],
                            )
                            .unwrap(),
                        )
                        .await
                        .unwrap();
                }
                Box::pin(
                    fixture
                        .worker
                        .evaluate_tick(&mut revision, &mut observation),
                )
                .await
                .unwrap();
            }
            let orders = fixture.submissions();
            assert_eq!(orders.len(), 2);
            let long_quantity = if strategy == FUTURES_RATIO_STRATEGY_ID {
                Decimal::new(184, 2)
            } else {
                // Effective minNotional=5 gives a strict-above-minimum 0.51 block.
                Decimal::new(153, 2)
            };
            let short_quantity = if strategy == FUTURES_RATIO_STRATEGY_ID {
                Decimal::new(134, 2)
            } else {
                // Effective minNotional=5 gives a strict-above-minimum 0.51 block.
                Decimal::new(153, 2)
            };
            assert_eq!(
                fixture.runtime.record.read().await.state.hedging.quantity,
                Decimal::from(5) - long_quantity
            );
            for submission in orders {
                assert_eq!(
                    submission.order.quantity,
                    if submission.label == "long" {
                        long_quantity
                    } else {
                        short_quantity
                    }
                );
                assert!(submission.order.reduce_only);
                let (side, price) = if submission.label == "long" {
                    (arb_domain::OrderSide::Sell, Decimal::new(109, 1))
                } else {
                    (arb_domain::OrderSide::Buy, Decimal::new(101, 1))
                };
                assert_eq!(submission.order.side, side);
                assert_eq!(submission.order.limit_price, price);
                assert_eq!(submission.order.order_type, arb_domain::OrderType::Limit);
                assert_eq!(submission.order.time_in_force, arb_domain::TimeInForce::Ioc);
            }
        }
    }
}

#[tokio::test]
async fn stale_source_books_block_before_execution() {
    let mut stale = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ONE,
        false,
    )
    .await;
    stale.publish_bbo(10, 10, 3_000_000_000).await;
    stale.evaluate().await;
    assert!(stale.submissions().is_empty());
    assert!(matches!(
        stale.observation().await,
        HedgingTickObservation::BatchIdle {
            reason: "card-book-freshness"
        }
    ));

    let offset = -2_000_000_000;
    let source_now = unix_timestamp_ns().unwrap() + offset;
    for leg in [&stale.long, &stale.short] {
        let mut frame = bbo_frame(leg, 10, source_now);
        frame.timeliness_ns = -offset;
        stale.ticks.apply(frame).await.unwrap();
    }
    // Keep the learned freshness window out of this check for the calibration input.
    stale.runtime.card.lock().await.books = crate::card_books::CardBooks::default();
    stale.evaluate().await;
    assert!(matches!(
        stale.observation().await,
        HedgingTickObservation::BatchIdle {
            reason: "card-book-freshness"
        }
    ));
    stale
        .worker
        .runtime_settings
        .clock_offset_ms
        .store(-2_000, Ordering::Release);
    stale.evaluate().await;
    assert!(!matches!(
        stale.observation().await,
        HedgingTickObservation::BatchIdle {
            reason: "card-book-freshness"
        }
    ));
}

#[tokio::test]
async fn thin_bbo_uses_the_exchange_minimum_without_a_configured_batch_floor() {
    let mut fixture = opening_fixture(
        (1929, 1953),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::new(1, 2),
        false,
    )
    .await;
    let thin = MarketFrame::new(
        hedging_pair_id(&fixture.long),
        None,
        unix_timestamp_ns().unwrap(),
        0,
        [
            (TickType::BidPrice, Decimal::from(1929)),
            (TickType::AskPrice, Decimal::new(19291, 1)),
            (TickType::BidSize, Decimal::new(1, 3)),
            (TickType::AskSize, Decimal::new(1, 3)),
        ],
    )
    .unwrap();
    fixture.ticks.apply(thin).await;
    fixture.evaluate().await;
    assert_pair_orders(&fixture.submissions(), Decimal::new(1, 2), false);
    assert!(
        fixture.observation().await.diagnostic().is_none(),
        "market minimum is executable even when the first level is thinner"
    );
}

#[tokio::test]
async fn margin_policy_does_not_bypass_product_readiness_or_min_notional() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(8),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ONE,
        false,
    )
    .await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    let observation = fixture.observation().await;
    let HedgingTickObservation::OpeningBlockAboveCapacity {
        minimum_notional,
        capacity_notional,
        position_limit,
        ..
    } = observation
    else {
        panic!("expected a limit-too-small diagnosis, got {observation:?}");
    };
    assert_eq!(position_limit, Decimal::from(8));
    assert!(minimum_notional > capacity_notional);
    assert_eq!(
        observation.diagnostic().map(|diagnostic| diagnostic.code),
        Some("opening-block-above-capacity")
    );
    fixture
        .worker
        .execution
        .unregister(
            &hedging_account_scope(&fixture.short),
            fixture.short.market_type,
        )
        .await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::ExecutionPortUnavailable { role: "short" }
    ));
}

#[tokio::test]
async fn crossex_cash_lookup_uses_adapter_namespace_and_never_another_wallet() {
    let leg = leg(
        Venue::GateCrossEx,
        MarketType::Spot,
        "BINANCE_SPOT_BTC_USDT",
        "cross-fixture",
    );
    let ReferenceData::Instrument(metadata) = metadata(&leg) else {
        unreachable!()
    };
    let accounts = AccountMirror::new(mpsc::channel(8).0);
    // The product adapter's pure cash-asset namespace mapping is represented by a Port fake;
    // credentials and network setup are intentionally outside this Engine test.
    let preparation = Arc::new(NamespacedCashPreparationPort);
    let ports = AccountExecutionPorts {
        order_latency: Arc::default(),
        preparation,
        execution: Arc::new(PaperExecutionPort {
            label: "unused",
            submissions: mpsc::unbounded_channel().0,
        }),
        recovery: None,
        supervisor: None,
        history: None,
        health: None,
        managed_instruments: None,
        opening_balance_policy: OpeningBalancePolicy::CashAvailable,
    };
    for asset in ["USDT", "OKX:USDT"] {
        accounts
            .apply_balance_frame(AccountBalance {
                key: BalanceKey {
                    account: hedging_account_scope(&leg),
                    market_type: MarketType::Spot,
                    asset: asset.into(),
                },
                total: Decimal::from(100),
                available: Decimal::from(100),
                source_version: Some(1),
                observed_at_ns: 1,
                source: "namespace-fixture".into(),
            })
            .await;
    }
    assert_eq!(
        leg_available_opening_balance(&accounts, &leg, &metadata, &ports, "long", Decimal::ONE)
            .await,
        None
    );
    accounts
        .apply_balance_frame(AccountBalance {
            key: BalanceKey {
                account: hedging_account_scope(&leg),
                market_type: MarketType::Spot,
                asset: "BINANCE:USDT".into(),
            },
            total: Decimal::from(100),
            available: Decimal::from(12),
            source_version: Some(1),
            observed_at_ns: 1,
            source: "namespace-fixture".into(),
        })
        .await;
    assert_eq!(
        leg_available_opening_balance(&accounts, &leg, &metadata, &ports, "long", Decimal::ONE)
            .await,
        Some(Decimal::from(12))
    );
}

#[tokio::test]
async fn unfillable_opening_remainder_is_silent_and_still_closes_on_exit_tick() {
    let mut fixture = opening_fixture(
        (10, 11),
        notional(12),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    {
        let mut record = fixture.runtime.record.write().await;
        record.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
        record.state.hedging.params = vec![
            Some(Decimal::from(12)),
            Some(Decimal::from(300)),
            Some(Decimal::from(100)),
        ];
    }
    fixture
        .set_positions(Decimal::new(53, 2), Decimal::new(53, 2))
        .await;
    *fixture.runtime.observation.lock().await =
        Some(HedgingTickObservation::OpeningBlockAboveCapacity {
            minimum_quantity: Decimal::ONE,
            minimum_notional: Decimal::TEN,
            capacity_notional: Decimal::ZERO,
            position_limit: Decimal::TEN,
        });
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::BatchIdle {
            reason: "batch-quantity-unavailable"
        }
    ));
    assert!(
        fixture.observation().await.diagnostic().is_none(),
        "clear the previous quantity warning"
    );
    assert_eq!(
        fixture.runtime.record.read().await.state.hedging.quantity,
        Decimal::ZERO
    );

    fixture.publish_bbo(11, 10, 0).await;
    fixture.evaluate().await;
    assert_eq!(
        fixture.runtime.record.read().await.state.hedging.quantity,
        Decimal::ZERO
    );
    assert_pair_orders(&fixture.submissions(), Decimal::new(53, 2), true);
}

#[tokio::test]
async fn standard_wait_requires_a_new_tick_and_does_not_latch_a_disappeared_signal() {
    let mut fixture = opening_fixture(
        (10, 11),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    {
        let mut record = fixture.runtime.record.write().await;
        record.execution.mode = arb_domain::TradingMode::Standard;
        record.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
        record.state.hedging.params = vec![
            Some(Decimal::from(50)),
            Some(Decimal::from(300)),
            Some(Decimal::from(100)),
        ];
    }
    let mut revision = None;
    let mut observation = TickLogState::default();
    Box::pin(
        fixture
            .worker
            .evaluate_tick(&mut revision, &mut observation),
    )
    .await
    .unwrap();
    assert!(fixture.submissions().is_empty());
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::BatchIdle {
            reason: "mode-signal-wait"
        }
    ));
    assert!(
        !fixture
            .worker
            .locks
            .is_held(&pair_leg_lock_key(&fixture.long))
            .await
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    Box::pin(
        fixture
            .worker
            .evaluate_tick(&mut revision, &mut observation),
    )
    .await
    .unwrap();
    assert!(
        fixture.submissions().is_empty(),
        "elapsed time cannot replay an unchanged Tick"
    );
    fixture.publish_bbo(10, 10, 0).await;
    Box::pin(
        fixture
            .worker
            .evaluate_tick(&mut revision, &mut observation),
    )
    .await
    .unwrap();
    assert!(
        fixture.submissions().is_empty(),
        "the disappeared entry signal must be recalculated"
    );
    // The wait starts over once the signal is back.
    for (wait_ms, orders) in [(0, 0), (120, 2)] {
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        fixture.publish_bbo(10, 11, 0).await;
        Box::pin(
            fixture
                .worker
                .evaluate_tick(&mut revision, &mut observation),
        )
        .await
        .unwrap();
        assert_eq!(fixture.submissions().len(), orders);
    }
}

#[tokio::test]
async fn normal_batches_follow_thinner_depth_and_live_exchange_minimum() {
    for (depth, minimum, expected) in [(10, 5, 51), (110, 5, 102), (300, 5, 255), (110, 8, 81)] {
        let mut fixture = opening_fixture(
            (10, 10),
            notional(200),
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::TEN,
            false,
        )
        .await;
        fixture
            .runtime
            .record
            .write()
            .await
            .execution
            .min_order_notional = Decimal::from(minimum);
        fixture.runtime.card.lock().await.last_trade_ns = Some(unix_timestamp_ns().unwrap());
        for leg in [&fixture.long, &fixture.short] {
            let ReferenceData::Instrument(mut metadata) =
                metadata_with_step(leg, Decimal::new(1, 2))
            else {
                unreachable!()
            };
            metadata.min_notional = Some(Decimal::from(minimum));
            fixture
                .worker
                .markets
                .apply(ReferenceData::Instrument(metadata))
                .await;
            fixture
                .ticks
                .apply(
                    MarketFrame::new(
                        hedging_pair_id(leg),
                        None,
                        unix_timestamp_ns().unwrap(),
                        0,
                        [
                            (TickType::BidPrice, Decimal::new(99, 1)),
                            (TickType::AskPrice, Decimal::new(101, 1)),
                            (
                                TickType::BidSize,
                                if leg == &fixture.short {
                                    Decimal::new(depth, 2)
                                } else {
                                    Decimal::from(100)
                                },
                            ),
                            (TickType::AskSize, Decimal::from(100)),
                        ],
                    )
                    .unwrap(),
                )
                .await;
        }
        fixture.evaluate().await;
        assert_pair_orders(&fixture.submissions(), Decimal::new(expected, 2), false);
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One leveraged-margin scenario table keeps the boundary visible.
async fn contract_margin_uses_leverage_and_shrinks_to_the_minimum_block_without_changing_the_card()
{
    // Depth allows two 0.51 blocks (~10.2 per leg). At 5x the short account needs ~2.06 margin
    // for 1.02 and ~1.03 for 0.51: 3 carries the full batch, 1.5 only the minimum block, and
    // 0.5 not even that, which sends nothing and leaves the card as it was.
    for (available, expected) in [(30, Some(102)), (15, Some(51)), (5, None)] {
        let mut fixture = opening_fixture(
            (10, 10),
            notional(200),
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::TEN,
            false,
        )
        .await;
        {
            let mut record = fixture.runtime.record.write().await;
            record.execution.min_order_notional = Decimal::from(5);
            record.execution.long_leverage = Some(Decimal::from(5));
            record.execution.short_leverage = Some(Decimal::from(5));
        }
        fixture.runtime.card.lock().await.last_trade_ns = Some(unix_timestamp_ns().unwrap());
        for leg in [&fixture.long, &fixture.short] {
            let ReferenceData::Instrument(mut metadata) =
                metadata_with_step(leg, Decimal::new(1, 2))
            else {
                unreachable!()
            };
            metadata.min_notional = Some(Decimal::from(5));
            fixture
                .worker
                .markets
                .apply(ReferenceData::Instrument(metadata))
                .await;
            let now_ns = unix_timestamp_ns().unwrap();
            fixture
                .accounts
                .apply_risk_frame(arb_domain::AccountRisk {
                    account: hedging_account_scope(leg),
                    market_type: leg.market_type,
                    liquidation_probability: None,
                    risk_metrics: vec![arb_domain::RiskMetric::available_margin(
                        Some(if leg == &fixture.short {
                            Decimal::new(available, 1)
                        } else {
                            Decimal::from(1_000)
                        }),
                        "USDT",
                        now_ns,
                        "opening-funds-fixture",
                    )],
                    source_version: Some(1),
                    observed_at_ns: now_ns,
                    source: "opening-funds-fixture".into(),
                })
                .await;
            fixture
                .ticks
                .apply(
                    MarketFrame::new(
                        hedging_pair_id(leg),
                        None,
                        now_ns,
                        0,
                        [
                            (TickType::BidPrice, Decimal::new(99, 1)),
                            (TickType::AskPrice, Decimal::new(101, 1)),
                            (
                                TickType::BidSize,
                                if leg == &fixture.short {
                                    Decimal::new(110, 2)
                                } else {
                                    Decimal::from(100)
                                },
                            ),
                            (TickType::AskSize, Decimal::from(100)),
                        ],
                    )
                    .unwrap(),
                )
                .await;
        }
        fixture.evaluate().await;
        let orders = fixture.submissions();
        if let Some(expected) = expected {
            assert_pair_orders(&orders, Decimal::new(expected, 2), false);
            assert_eq!(
                fixture.runtime.record.read().await.state.hedging.status,
                HedgingStatus::Running
            );
        } else {
            assert!(orders.is_empty(), "available {available}");
            assert_running_untouched(&fixture).await;
        }
    }
}

#[tokio::test]
async fn slow_mode_groups_ss_with_sf_ff_and_keeps_fs_fr_timing() {
    let fixture = opening_fixture(
        (10, 11),
        notional(100),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    for (strategy, long, short, delay) in [
        (
            SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            MarketType::Spot,
            MarketType::UsdmFutures,
            288,
        ),
        (
            SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            MarketType::UsdmFutures,
            MarketType::UsdmFutures,
            288,
        ),
        (
            SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            MarketType::Spot,
            MarketType::Spot,
            288,
        ),
        (
            SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            MarketType::UsdmFutures,
            MarketType::Spot,
            222,
        ),
        (
            FUTURES_RATIO_STRATEGY_ID,
            MarketType::UsdmFutures,
            MarketType::UsdmFutures,
            222,
        ),
    ] {
        let mut record = fixture.runtime.record.read().await.clone();
        record.state.hedging.strategy = strategy.into();
        record.state.hedging.long.market_type = long;
        record.state.hedging.short.market_type = short;
        record.execution.mode = arb_domain::TradingMode::Slow;
        assert_eq!(executor::card_steady_delay_ns(&record), delay * 1_000_000);
    }
}

#[tokio::test]
async fn ordinary_cash_limit_cannot_shrink_the_shared_minimum_block() {
    let mut fixture = opening_fixture(
        (100, 100),
        notional(1000),
        (
            OpeningBalancePolicy::CashAvailable,
            OpeningBalancePolicy::CashAvailable,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    {
        let mut record = fixture.runtime.record.write().await;
        record.state.hedging.strategy = SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into();
        record.state.hedging.params = vec![
            Some(Decimal::from(1000)),
            Some(Decimal::from(-30)),
            Some(Decimal::from(-40)),
        ];
    }
    fixture.balance(&fixture.long, Decimal::new(125, 1)).await;
    fixture.balance(&fixture.short, Decimal::from(100)).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    assert!(matches!(fixture.observation().await,
        HedgingTickObservation::OpeningBalanceInsufficient { role: "long", minimum_per_leg, .. }
            if minimum_per_leg > Decimal::new(13013, 3) && minimum_per_leg < Decimal::new(1308, 2)));
}

#[tokio::test]
async fn legacy_strategies_cannot_submit_or_update_targets_even_when_imbalanced() {
    let mut fixture = opening_fixture(
        (10, 11),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.set_positions(Decimal::ONE, Decimal::ZERO).await;
    for strategy in [
        arb_domain::FIXED_POSITION_STRATEGY_ID,
        arb_domain::SPREAD_GRID_STRATEGY_ID,
        arb_domain::MANUAL_STRATEGY_ID,
        "custom-formula",
    ] {
        fixture.runtime.record.write().await.state.hedging.strategy = strategy.into();
        let error = Box::pin(
            fixture
                .worker
                .evaluate_tick(&mut None, &mut TickLogState::default()),
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("outside the card execution scope")
        );
        assert!(fixture.submissions().is_empty());
        assert_eq!(
            fixture.runtime.record.read().await.state.hedging.quantity,
            Decimal::ZERO
        );
        assert!(
            !fixture
                .worker
                .locks
                .is_held(&pair_leg_lock_key(&fixture.long))
                .await
        );
    }
}

async fn cancel_unfilled(fixture: &OpeningFixture, pending: &crate::PendingOrder) {
    fixture
        .accounts
        .confirm_order(
            &pending.token,
            &arb_domain::OrderState {
                locator: pending.locator.clone(),
                venue_order_id: pending.locator.venue_order_id.clone(),
                status: arb_domain::OrderStatus::Cancelled,
                requested_quantity: pending.order.quantity,
                filled_quantity: Decimal::ZERO,
                average_fill_price: None,
                source_version: None,
                observed_at_ns: unix_timestamp_ns().unwrap(),
            },
        )
        .await;
}

#[tokio::test]
async fn unresolved_orders_block_new_ones_until_both_results_are_known() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert_eq!(fixture.submissions().len(), 2);
    let pending = fixture
        .accounts
        .active_strategy_orders("opening-funds")
        .await;
    // Age never turns an unknown order into a resubmission or a stopped card.
    fixture.runtime.card.lock().await.last_trade_ns =
        Some(unix_timestamp_ns().unwrap() - 9_000_000_000);
    for order in &pending {
        fixture.publish_bbo(10, 10, 0).await;
        fixture.evaluate().await;
        assert!(fixture.submissions().is_empty());
        assert!(!fixture.runtime.card.lock().await.stopped);
        assert!(matches!(
            fixture.observation().await,
            HedgingTickObservation::PendingIntent
        ));
        cancel_unfilled(&fixture, order).await;
    }
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    let next = fixture.submissions();
    assert_eq!(next.len(), 2);
    assert!(next.iter().all(|submission| {
        pending
            .iter()
            .all(|old| old.order.client_order_id != submission.order.client_order_id)
    }));
}

#[tokio::test]
async fn full_to_disable_open_latches_when_planned_block_falls_back_to_minimum() {
    let mut fixture = opening_fixture(
        (100, 100),
        notional(150),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    {
        let mut record = fixture.runtime.record.write().await;
        record.execution.full_to_disable_open = true;
        record.execution.min_order_notional = Decimal::new(999, 1);
        record.execution.max_order_notional = Decimal::from(300);
    }
    fixture.runtime.card.lock().await.last_trade_ns = Some(unix_timestamp_ns().unwrap());
    fixture.publish_bbo(100, 100, 0).await;
    fixture.evaluate().await;
    assert_pair_orders(&fixture.submissions(), Decimal::ONE, false);
    assert!(fixture.runtime.card.lock().await.disable_open);
}

#[tokio::test]
async fn risk_reduction_closes_a_stopped_card_despite_unresolved_openings() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    let shutdown = CancellationToken::new();
    let (dispatcher, events, stream) =
        crate::core_events::EventDispatcher::start(shutdown.clone()).unwrap();
    fixture
        .worker
        .runtime_hedgings
        .install_event_publisher(events);
    let mut subscription = stream.subscribe(None).unwrap();
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert_eq!(fixture.submissions().len(), 2);
    fixture.runtime.card.lock().await.stopped = true;
    fixture.set_positions(Decimal::TWO, Decimal::TWO).await;
    fixture
        .runtime
        .record
        .write()
        .await
        .execution
        .mmr_force_reduce = Decimal::from(80);
    fixture
        .accounts
        .apply_risk_frame(arb_domain::AccountRisk {
            account: hedging_account_scope(&fixture.long),
            market_type: fixture.long.market_type,
            liquidation_probability: None,
            risk_metrics: vec![arb_domain::RiskMetric::new(
                arb_domain::RiskMetricKind::AccountMaintenanceRatio,
                Some(Decimal::new(9, 1)),
                unix_timestamp_ns().unwrap(),
                "fixture",
            )],
            source_version: None,
            observed_at_ns: unix_timestamp_ns().unwrap(),
            source: "fixture".into(),
        })
        .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    let reductions = fixture.submissions();
    assert_eq!(reductions.len(), 2, "{:?}", fixture.observation().await);
    assert!(reductions.iter().all(|order| order.order.reduce_only));
    // Both closes are unknown now, so another round must not double them.
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    assert_eq!(
        fixture
            .accounts
            .active_strategy_orders("opening-funds")
            .await
            .len(),
        4,
        "original openings stay queryable"
    );
    assert!(matches!(
        next_test_event(&mut subscription).await.judgement,
        Judgement::Risk {
            force_reduce: true,
            ..
        }
    ));
    shutdown.cancel();
    dispatcher.join().await;
}

#[tokio::test]
async fn fs_liquidation_risk_reads_source_short_key_while_ff_reads_long() {
    let fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.publish_bbo(10, 10, 0).await;
    let mut context = fixture.context().await;
    context.record.execution.liq_force_reduce = Decimal::from(5);
    let mut long = position(&fixture.long, PositionSide::Long);
    long.quantity = Decimal::ONE;
    long.source_version = Some(2);
    long.risk_metrics.push(arb_domain::RiskMetric::new(
        arb_domain::RiskMetricKind::LiquidationDistance,
        Some(Decimal::new(1, 2)),
        unix_timestamp_ns().unwrap(),
        "fixture",
    ));
    fixture.accounts.apply_position_frame(long).await;
    assert!(fixture.worker.card_risk(&context).await.1);
    context.short_actual.key.market_type = MarketType::Spot;
    assert!(!fixture.worker.card_risk(&context).await.1);
    let mut short = position(&fixture.long, PositionSide::Short);
    short.quantity = Decimal::ONE;
    short.source_version = Some(2);
    short.risk_metrics.push(arb_domain::RiskMetric::new(
        arb_domain::RiskMetricKind::LiquidationDistance,
        Some(Decimal::new(1, 2)),
        unix_timestamp_ns().unwrap(),
        "fixture",
    ));
    fixture.accounts.apply_position_frame(short).await;
    assert!(fixture.worker.card_risk(&context).await.1);
}

#[tokio::test]
async fn disabled_card_pauses_normal_pending_but_allows_account_risk_reduction() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Disabled,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.set_positions(Decimal::TWO, Decimal::TWO).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
    fixture
        .runtime
        .record
        .write()
        .await
        .execution
        .mmr_force_reduce = Decimal::from(80);
    fixture
        .accounts
        .apply_risk_frame(arb_domain::AccountRisk {
            account: hedging_account_scope(&fixture.long),
            market_type: fixture.long.market_type,
            liquidation_probability: None,
            risk_metrics: vec![arb_domain::RiskMetric::new(
                arb_domain::RiskMetricKind::AccountMaintenanceRatio,
                Some(Decimal::new(9, 1)),
                unix_timestamp_ns().unwrap(),
                "fixture",
            )],
            source_version: None,
            observed_at_ns: unix_timestamp_ns().unwrap(),
            source: "fixture".into(),
        })
        .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    let submissions = fixture.submissions();
    assert!(!submissions.is_empty());
    assert!(
        submissions
            .iter()
            .all(|submission| submission.order.reduce_only)
    );
}

#[tokio::test]
async fn stopped_card_only_shrinks_its_larger_leg_and_waits_after_a_refusal() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.runtime.card.lock().await.stopped = true;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty(), "even legs need no order");
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::BatchIdle {
            reason: "card-stop-trade"
        }
    ));

    fixture.set_positions(Decimal::from(3), Decimal::ONE).await;
    fixture.runtime.card.lock().await.completion = crate::LegCompletion::Fill;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    let orders = fixture.submissions();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].label, "long");
    assert_eq!(orders[0].order.quantity, Decimal::TWO);
    assert!(orders[0].order.reduce_only);
    let pending = fixture
        .accounts
        .active_strategy_orders("opening-funds")
        .await;
    cancel_unfilled(&fixture, &pending[0]).await;

    let rejecting = Arc::new(FundsRejectingPort);
    fixture
        .worker
        .execution
        .register(
            hedging_account_scope(&fixture.long),
            fixture.long.market_type,
            AccountExecutionPorts {
                order_latency: Arc::default(),
                preparation: rejecting.clone(),
                execution: rejecting,
                recovery: None,
                supervisor: None,
                history: None,
                health: None,
                managed_instruments: None,
                opening_balance_policy: OpeningBalancePolicy::ExchangeMargin,
            },
        )
        .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(!fixture.runtime.card.lock().await.single_leg);
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::BatchIdle {
            reason: "refused-order-cooldown"
        }
    ));
}

#[tokio::test]
async fn transfer_plans_use_physical_sides_and_hl_reverse_close_requires_both_permissions() {
    use arb_domain::{CardTransferMode, OrderSide};
    let fixture = opening_fixture(
        (100, 100),
        notional(500),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    for (transfer, targets, expected) in [
        (
            CardTransferMode::ShortAToB,
            (Decimal::ONE, Decimal::from(3)),
            [(OrderSide::Buy, true), (OrderSide::Sell, false)],
        ),
        (
            CardTransferMode::LongBToA,
            (Decimal::from(3), Decimal::ONE),
            [(OrderSide::Buy, false), (OrderSide::Sell, true)],
        ),
    ] {
        let mut context = fixture.context().await;
        context.record.execution.card_options.transfer = Some(transfer);
        context.long_actual.quantity = Decimal::TWO;
        context.short_actual.quantity = Decimal::TWO;
        context.long_actual.key.side = transfer.position_side();
        context.short_actual.key.side = transfer.position_side();
        let (a, b) = plan_order_legs(
            &context,
            LegTargets {
                target: [targets.0, targets.1],
                limit: [Decimal::ONE, Decimal::ONE],
                band: crate::PriceBand::FORCED,
                close_only: false,
                market: false,
            },
        )
        .unwrap();
        for (decision, (side, reduce)) in [a, b].into_iter().zip(expected) {
            let LegPlanDecision::Ready(plan) = decision else {
                panic!("transfer leg must be executable")
            };
            assert_eq!((plan.order.side, plan.order.reduce_only), (side, reduce));
            assert_eq!(plan.order.position_side, transfer.position_side());
        }
    }
    for (global, forbid, expected_reduce) in [
        (false, false, true),
        (true, true, true),
        (true, false, false),
    ] {
        let mut context = fixture.context().await;
        context.hl_close_allow_reverse_position = global;
        context
            .record
            .execution
            .card_options
            .disable_hl_reverse_close = forbid;
        context.long_actual.quantity = Decimal::TWO;
        context.long_actual.key.account.venue = Venue::Hyperliquid;
        context.long_actual.key.market_type = MarketType::Futures;
        context.long_actual.key.side = PositionSide::OneWay;
        context.long_actual.net_side = Some(OrderSide::Buy);
        let metadata = Arc::make_mut(&mut context.long_metadata);
        metadata.venue = Venue::Hyperliquid;
        metadata.market_type = MarketType::Futures;
        metadata.pair = arb_domain::market_pair(
            Venue::Hyperliquid,
            MarketType::Futures,
            &metadata.instrument,
        );
        let (decision, _) = plan_order_legs(
            &context,
            LegTargets {
                target: [Decimal::ONE, Decimal::ZERO],
                limit: [Decimal::ONE, Decimal::ZERO],
                band: crate::PriceBand::FORCED,
                close_only: true,
                market: false,
            },
        )
        .unwrap();
        let LegPlanDecision::Ready(plan) = decision else {
            panic!("HL close leg must be executable: {decision:?}")
        };
        assert_eq!(plan.order.reduce_only, expected_reduce);
        assert!(
            !plan.opening,
            "wire reverse permission must retain logical closing attribution"
        );
    }
}

#[tokio::test]
async fn explicit_rebalance_is_consumed_once_before_disabled_start_time_and_stop() {
    let mut fixture = opening_fixture(
        (100, 100),
        notional(1_000),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Disabled,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(3))
        .await;
    {
        let mut record = fixture.runtime.record.write().await;
        record.execution.card_options.start_time_ms = i64::MAX;
        record.execution.mode = arb_domain::TradingMode::Slow;
    }
    {
        let mut card = fixture.runtime.card.lock().await;
        card.stopped = true;
        card.single_leg = true;
        card.rebalance = Some(arb_domain::CardRebalanceMode::Fill);
    }
    fixture.publish_bbo(100, 100, 0).await;
    fixture.evaluate().await;
    let orders = fixture.submissions();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].label, "short");
    assert_eq!(orders[0].order.side, arb_domain::OrderSide::Sell);
    assert_eq!(orders[0].order.quantity, Decimal::ONE);
    {
        let card = fixture.runtime.card.lock().await;
        assert!(!card.stopped && !card.single_leg);
        assert!(card.rebalance.is_none());
    }
    fixture.publish_bbo(100, 100, 0).await;
    fixture.evaluate().await;
    assert!(fixture.submissions().is_empty());
}

#[tokio::test]
async fn explicit_rebalance_uses_native_scale_and_rechecks_ratio_capacity() {
    let mut fixture = opening_fixture(
        (1000, 1),
        notional(10_000),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Disabled,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.runtime.record.write().await.state.hedging.scale = Decimal::from(1000);
    fixture
        .set_positions(Decimal::TWO, Decimal::from(1000))
        .await;
    fixture.runtime.card.lock().await.rebalance = Some(arb_domain::CardRebalanceMode::Fill);
    fixture.evaluate().await;
    let orders = fixture.submissions();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].label, "short");
    assert_eq!(orders[0].order.quantity, Decimal::new(11111, 2));

    for limit in [1000, 1100] {
        let mut fixture = opening_fixture(
            (1, 1),
            notional(limit),
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Disabled,
            Decimal::ZERO,
            false,
        )
        .await;
        {
            let mut record = fixture.runtime.record.write().await;
            record.state.hedging.strategy = FUTURES_RATIO_STRATEGY_ID.into();
            record.state.hedging.params = FuturesRatioConfig {
                entry_ratio: Decimal::ONE,
                exit_ratio: Decimal::TWO,
                position_value_ratio: Decimal::TWO,
                regression_ratio: None,
            }
            .params(Decimal::from(limit));
            record.execution.min_order_notional = Decimal::from(13);
        }
        for leg in [&fixture.long, &fixture.short] {
            fixture
                .worker
                .markets
                .apply(metadata_with_step(leg, Decimal::ONE))
                .await;
        }
        fixture
            .set_positions(Decimal::from(1000), Decimal::from(490))
            .await;
        fixture.runtime.card.lock().await.rebalance = Some(arb_domain::CardRebalanceMode::Fill);
        fixture.evaluate().await;
        let orders = fixture.submissions();
        if limit == 1000 {
            assert!(
                orders.is_empty(),
                "minimum fallback must not overfill the short leg"
            );
            assert!(matches!(
                fixture.observation().await,
                HedgingTickObservation::BatchIdle {
                    reason: "rebalance-capacity"
                }
            ));
        } else {
            assert_eq!(orders.len(), 1);
            assert_eq!(orders[0].label, "short");
            // RatioQuantityRange requires notional strictly above 13: price 1 and lot 1 yield 14.
            assert_eq!(orders[0].order.quantity, Decimal::from(14));
        }
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One table of venues, directions and ownership.
async fn uneven_legs_are_evened_before_a_batch_unless_the_operator_owns_them() {
    async fn run_case(
        venue: Venue,
        short_spot: bool,
        single_leg: bool,
        completion: crate::LegCompletion,
    ) -> (HedgingTickObservation, Vec<PaperSubmission>) {
        let mut fixture = opening_fixture(
            (10, 30),
            notional(1_000),
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::ZERO,
            false,
        )
        .await;
        let long_leg = leg(venue, MarketType::Spot, "BTCUSDT", "restored-long");
        let short_leg = if short_spot {
            leg(venue, MarketType::Spot, "ETHUSDT", "restored-short")
        } else {
            leg(
                Venue::Binance,
                MarketType::UsdmFutures,
                "ETHUSDT",
                "restored-short",
            )
        };
        let mut context = fixture.context().await;
        context.record.state.hedging.long = long_leg.clone();
        context.record.state.hedging.short = short_leg.clone();
        context.long_actual = position(&long_leg, PositionSide::Long);
        context.long_actual.quantity = Decimal::from(2);
        context.short_actual = position(&short_leg, PositionSide::Short);
        context.short_actual.quantity = Decimal::ONE;
        let ReferenceData::Instrument(mut long_metadata) = metadata(&long_leg) else {
            unreachable!("metadata fixture must be an instrument");
        };
        long_metadata.quantity_step = Some(Decimal::new(1, 2));
        long_metadata.min_quantity = Some(Decimal::new(1, 2));
        let ReferenceData::Instrument(mut short_metadata) = metadata(&short_leg) else {
            unreachable!("metadata fixture must be an instrument");
        };
        short_metadata.quantity_step = Some(Decimal::new(1, 2));
        short_metadata.min_quantity = Some(Decimal::new(1, 2));
        context.long_metadata = Arc::new(*long_metadata);
        context.short_metadata = Arc::new(*short_metadata);
        {
            let mut card = fixture.runtime.card.lock().await;
            card.stopped = false;
            card.single_leg = single_leg;
            card.completion = completion;
        }
        for actual in [&context.long_actual, &context.short_actual] {
            let mut held = actual.clone();
            held.source_version = Some(2);
            fixture.accounts.apply_position_frame(held).await;
        }
        for (market_leg, held) in [(&long_leg, 2), (&short_leg, 1)] {
            fixture
                .accounts
                .apply_balance_frame(AccountBalance {
                    key: BalanceKey {
                        account: hedging_account_scope(market_leg),
                        market_type: market_leg.market_type,
                        asset: context.long_metadata.base_asset.clone(),
                    },
                    total: Decimal::from(held),
                    available: Decimal::from(held),
                    source_version: Some(2),
                    observed_at_ns: unix_timestamp_ns().unwrap(),
                    source: "fixture".into(),
                })
                .await;
        }
        let observation = fixture.worker.execute_card(context).await.unwrap();
        (observation, fixture.submissions())
    }

    for venue in [Venue::Gate, Venue::Bitget, Venue::Okx] {
        for short_spot in [false, true] {
            let (observation, filled) = Box::pin(run_case(
                venue,
                short_spot,
                false,
                crate::LegCompletion::Fill,
            ))
            .await;
            assert_eq!(filled.len(), 1, "{venue:?} {short_spot}: {observation:?}");
            assert_eq!(filled[0].label, "short");
            assert_eq!(filled[0].order.quantity, Decimal::ONE);

            // The leg left behind by a close is sold, never bought back.
            let (observation, reduced) = Box::pin(run_case(
                venue,
                short_spot,
                false,
                crate::LegCompletion::Reduce,
            ))
            .await;
            assert_eq!(reduced.len(), 1, "{venue:?} {short_spot}: {observation:?}");
            assert_eq!(reduced[0].label, "long");
            assert_eq!(reduced[0].order.side, arb_domain::OrderSide::Sell);
            assert_eq!(reduced[0].order.quantity, Decimal::ONE);

            let (observation, owned) = Box::pin(run_case(
                venue,
                short_spot,
                true,
                crate::LegCompletion::Fill,
            ))
            .await;
            assert_eq!(owned.len(), 2, "{venue:?} {short_spot}: {observation:?}");
        }
    }
}

#[tokio::test]
async fn manual_close_tick_never_retries_old_opening_or_consumes_rebalance() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(!fixture.submissions().is_empty());
    {
        let mut record = fixture.runtime.record.write().await;
        record.state.hedging.status = HedgingStatus::ReduceOnly;
        record.state.hedging.quantity = Decimal::ZERO;
    }
    fixture.runtime.card.lock().await.last_trade_ns =
        Some(unix_timestamp_ns().unwrap() - 9_000_000_000);
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    assert!(
        fixture.submissions().is_empty(),
        "manual close is owned solely by the reducer"
    );
    assert!(matches!(
        fixture.observation().await,
        HedgingTickObservation::BatchIdle {
            reason: "explicit-close"
        }
    ));
}

#[tokio::test]
async fn asymmetric_opening_minimum_blocks_both_legs_and_reaches_card_diagnostic() {
    for ab_first in [
        None,
        Some(arb_domain::EpisodeLeg::Long),
        Some(arb_domain::EpisodeLeg::Short),
    ] {
        let mut fixture = opening_fixture(
            (10, 10),
            notional(30),
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::ZERO,
            false,
        )
        .await;
        let mut context = fixture.context().await;
        context.record.execution.ab_first = ab_first;
        context.long_actual.quantity = Decimal::ZERO;
        context.short_actual.quantity = Decimal::ZERO;
        context.quotes.first.bid_price = Decimal::new(38314, 5);
        context.quotes.first.ask_price = Decimal::new(38315, 5);
        context.quotes.second.bid_price = Decimal::new(38474, 5);
        context.quotes.second.ask_price = Decimal::new(38475, 5);
        Arc::make_mut(&mut context.long_metadata).min_notional = Some(Decimal::ZERO);
        Arc::make_mut(&mut context.short_metadata).min_notional = Some(Decimal::from(5));
        let quantity = Decimal::new(128, 1);
        let (first, second) = plan_order_legs(
            &context,
            LegTargets {
                target: [quantity, quantity],
                limit: [quantity, quantity],
                band: crate::PriceBand::FORCED,
                close_only: false,
                market: false,
            },
        )
        .unwrap();
        assert!(matches!(first, LegPlanDecision::Ready(_)));
        assert!(matches!(
            second,
            LegPlanDecision::Blocked(PlanBlockReason::OpeningNotionalBelowMinimum { .. })
        ));
        let observation = fixture
            .worker
            .submit_planned_batch(
                &context,
                PlannedPairBatch {
                    first,
                    second,
                    long_target: quantity,
                    short_target: quantity,
                    size: TargetExecutionSize {
                        selected_notional: Decimal::new(9_828_992, 6),
                        opening_balance_limit: None,
                    },
                    closing_rate: None,
                    completes_leg: false,
                },
            )
            .await
            .unwrap();
        assert!(fixture.submissions().is_empty());
        assert!(
            fixture
                .accounts
                .active_strategy_orders("opening-funds")
                .await
                .is_empty()
        );
        let diagnostic = observation.diagnostic().unwrap();
        assert_eq!(diagnostic.code, "opening-leg-below-minimum");
        assert!(
            diagnostic
                .message
                .contains("B 做空腿 预计开仓金额 4.924672")
        );
        assert!(diagnostic.message.contains("交易所最低 5"));
    }
}

#[allow(clippy::too_many_lines)] // Keep LSK metadata, account scopes, and both planned close legs together.
#[tokio::test]
async fn lsk_finite_ladder_close_uses_larger_close_value_and_native_reduce_exemption() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(30),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.long = leg(Venue::Okx, MarketType::Spot, "LSK-USDT", "lsk-okx-spot");
    fixture.short = leg(
        Venue::Bybit,
        MarketType::Futures,
        "LSKUSDT",
        "lsk-bybit-linear",
    );
    let ladder_step = |threshold, target_notional| arb_domain::PositionLadderStep {
        threshold: Decimal::from(threshold),
        target_notional: Decimal::from(target_notional),
    };
    {
        let mut record = fixture.runtime.record.write().await;
        record.state.hedging.long = fixture.long.clone();
        record.state.hedging.short = fixture.short.clone();
        record.state.hedging.scale = Decimal::ONE;
        record.state.hedging.params = vec![
            Some(Decimal::from(30)),
            Some(Decimal::from(260)),
            Some(Decimal::from(220)),
        ];
        record.state.hedging.position_ladder = Some(arb_domain::PositionLadder {
            open: vec![
                ladder_step(260, 5),
                ladder_step(290, 10),
                ladder_step(420, 15),
                ladder_step(680, 20),
                ladder_step(850, 25),
            ],
            close: vec![
                ladder_step(580, 20),
                ladder_step(320, 10),
                ladder_step(260, 5),
                ladder_step(220, 0),
            ],
        });
        record.execution.mode = arb_domain::TradingMode::Boost;
        record.execution.notional = Some(notional(30));
        record.execution.min_order_notional = Decimal::ONE;
        record.execution.max_order_notional = Decimal::from(30);
    }

    let pairs = HashSet::from([hedging_pair(&fixture.long), hedging_pair(&fixture.short)]);
    fixture.worker.markets.reset(pairs).await;
    fixture
        .ticks
        .reset(HashSet::from([
            hedging_pair_id(&fixture.long),
            hedging_pair_id(&fixture.short),
        ]))
        .await;
    fixture
        .worker
        .changes
        .reset(HashSet::from([
            hedging_pair_id(&fixture.long),
            hedging_pair_id(&fixture.short),
        ]))
        .await;
    for (market_leg, step, minimum, min_notional, kind) in [
        (
            &fixture.long,
            Decimal::new(1, 7),
            Decimal::new(1, 1),
            Decimal::ZERO,
            arb_domain::InstrumentKind::Spot,
        ),
        (
            &fixture.short,
            Decimal::new(1, 1),
            Decimal::new(1, 1),
            Decimal::from(5),
            arb_domain::InstrumentKind::Perpetual,
        ),
    ] {
        let ReferenceData::Instrument(mut market) = metadata(market_leg) else {
            unreachable!("metadata fixture must be an instrument");
        };
        market.base_asset = "LSK".into();
        market.instrument_kind = kind;
        market.settle_asset =
            (kind == arb_domain::InstrumentKind::Perpetual).then(|| "USDT".into());
        market.price_tick = Some(Decimal::new(1, 5));
        market.quantity_step = Some(step);
        market.min_quantity = Some(minimum);
        market.min_notional = Some(min_notional);
        market.risk_limit_source = if kind == arb_domain::InstrumentKind::Perpetual {
            arb_domain::RiskLimitSource::ExchangeFiltersFallback
        } else {
            arb_domain::RiskLimitSource::NotApplicable
        };
        fixture
            .worker
            .markets
            .apply(ReferenceData::Instrument(market))
            .await;
    }

    let (submission_sender, submissions) = mpsc::unbounded_channel();
    fixture.submissions = submissions;
    for (market_leg, label) in [(&fixture.long, "long"), (&fixture.short, "short")] {
        let port = Arc::new(PaperExecutionPort {
            label,
            submissions: submission_sender.clone(),
        });
        fixture
            .worker
            .execution
            .register(
                hedging_account_scope(market_leg),
                market_leg.market_type,
                AccountExecutionPorts {
                    order_latency: Arc::default(),
                    preparation: port.clone(),
                    execution: port,
                    recovery: None,
                    supervisor: None,
                    history: None,
                    health: None,
                    managed_instruments: None,
                    opening_balance_policy: OpeningBalancePolicy::ExchangeMargin,
                },
            )
            .await;
    }

    let now_ns = unix_timestamp_ns().unwrap();
    for (market_leg, bid, ask) in [
        (&fixture.long, Decimal::new(37, 2), Decimal::new(37134, 5)),
        (
            &fixture.short,
            Decimal::new(38962, 5),
            Decimal::new(38963, 5),
        ),
    ] {
        fixture
            .ticks
            .apply(
                MarketFrame::new(
                    hedging_pair_id(market_leg),
                    None,
                    now_ns,
                    0,
                    [
                        (TickType::BidPrice, bid),
                        (TickType::BidSize, Decimal::from(1_000)),
                        (TickType::AskPrice, ask),
                        (TickType::AskSize, Decimal::from(1_000)),
                    ],
                )
                .unwrap(),
            )
            .await;
    }
    let long_quantity = Decimal::from_str_exact("62.7372").unwrap();
    let short_quantity = Decimal::from_str_exact("62.8").unwrap();
    fixture.set_positions(long_quantity, short_quantity).await;
    {
        let mut card = fixture.runtime.card.lock().await;
        card.stopped = false;
        card.disable_open = false;
        card.last_trade_ns = Some(now_ns);
    }
    let mut context = fixture.context().await;
    context.long_actual.quantity = long_quantity;
    context.long_actual.entry_price = Some(Decimal::from_str_exact("0.3197271974522293").unwrap());
    context.short_actual.quantity = short_quantity;
    context.short_actual.entry_price = Some(Decimal::from_str_exact("0.3451353025477707").unwrap());
    context.now_ns = now_ns;

    for pending in fixture
        .accounts
        .active_strategy_orders("opening-funds")
        .await
    {
        cancel_unfilled(&fixture, &pending).await;
    }
    context.unresolved = Default::default();
    let observation = fixture.worker.execute_card(context).await.unwrap();
    let orders = fixture.submissions();
    assert_eq!(
        orders.len(),
        2,
        "finite LSK tier must plan both legs: {observation:?}"
    );
    let long_order = orders.iter().find(|order| order.label == "long").unwrap();
    let short_order = orders.iter().find(|order| order.label == "short").unwrap();
    assert_eq!(long_order.order.venue, Venue::Okx);
    assert_eq!(long_order.order.market_type, MarketType::Spot);
    assert_eq!(long_order.order.side, arb_domain::OrderSide::Sell);
    assert_eq!(short_order.order.venue, Venue::Bybit);
    assert_eq!(short_order.order.market_type, MarketType::Futures);
    assert_eq!(short_order.order.side, arb_domain::OrderSide::Buy);
    assert!(short_order.order.reduce_only);
    assert_eq!(
        long_order.order.quantity,
        Decimal::from_str_exact("11.5").unwrap()
    );
    assert_eq!(
        short_order.order.quantity,
        Decimal::from_str_exact("11.5").unwrap()
    );
    assert!(
        short_order.order.quantity * Decimal::new(38963, 5) < Decimal::from(5),
        "Bybit reduce-only close is below its native minNotional"
    );
    assert_eq!(
        (long_quantity - long_order.order.quantity) * Decimal::new(37, 2),
        Decimal::from_str_exact("18.957764").unwrap()
    );
    assert_eq!(
        (short_quantity - short_order.order.quantity) * Decimal::new(38963, 5),
        Decimal::from_str_exact("19.988019").unwrap()
    );

    // Pair sizing alone cannot trade a sub-lot peer; evening is exercised separately.
    fixture.runtime.card.lock().await.single_leg = true;
    let sub_lot_short = Decimal::new(5, 2);
    fixture.set_positions(long_quantity, sub_lot_short).await;
    let now_ns = unix_timestamp_ns().unwrap();
    fixture.runtime.card.lock().await.last_trade_ns = Some(now_ns);
    let mut context = fixture.context().await;
    context.long_actual.quantity = long_quantity;
    context.long_actual.entry_price = Some(Decimal::from_str_exact("0.3197271974522293").unwrap());
    context.short_actual.quantity = sub_lot_short;
    context.short_actual.entry_price = Some(Decimal::from_str_exact("0.3451353025477707").unwrap());
    context.now_ns = now_ns;
    for pending in fixture
        .accounts
        .active_strategy_orders("opening-funds")
        .await
    {
        cancel_unfilled(&fixture, &pending).await;
    }
    context.unresolved = Default::default();
    let sub_lot_observation = fixture.worker.execute_card(context).await.unwrap();
    assert!(
        matches!(
            sub_lot_observation,
            HedgingTickObservation::BatchIdle { .. }
        ),
        "{sub_lot_observation:?}"
    );
    assert!(fixture.submissions().is_empty());
}

#[allow(clippy::too_many_lines)] // Exercise finite and zero ladder tiers through real Gate/Bitget app plans.
#[tokio::test]
async fn gate_bitget_finite_ladder_close_keeps_both_legs_and_zero_tier_still_fully_closes() {
    for venue in [Venue::Gate, Venue::Bitget] {
        let mut fixture = opening_fixture(
            (10, 10),
            notional(30),
            (
                OpeningBalancePolicy::ExchangeMargin,
                OpeningBalancePolicy::ExchangeMargin,
            ),
            HedgingStatus::Running,
            Decimal::ZERO,
            false,
        )
        .await;
        fixture.long = leg(venue, MarketType::Spot, "BTCUSDT", "ladder-close-long");
        let long = fixture.long.clone();
        let short = fixture.short.clone();
        let ladder_step = |threshold, target_notional| arb_domain::PositionLadderStep {
            threshold: Decimal::from(threshold),
            target_notional: Decimal::from(target_notional),
        };
        {
            let mut record = fixture.runtime.record.write().await;
            record.state.hedging.long = long.clone();
            record.state.hedging.short = short.clone();
            record.state.hedging.scale = Decimal::ONE;
            record.state.hedging.params = vec![
                Some(Decimal::from(30)),
                Some(Decimal::from(2)),
                Some(Decimal::ONE),
            ];
            record.state.hedging.position_ladder = Some(arb_domain::PositionLadder {
                open: vec![ladder_step(2, 15)],
                close: vec![ladder_step(1, 20), ladder_step(1, 0)],
            });
            record.execution.notional = Some(notional(30));
            record.execution.min_order_notional = Decimal::from(12);
            record.execution.max_order_notional = Decimal::from(30);
        }
        let pairs = HashSet::from([hedging_pair(&long), hedging_pair(&short)]);
        fixture.worker.markets.reset(pairs).await;
        fixture
            .ticks
            .reset(HashSet::from([
                hedging_pair_id(&long),
                hedging_pair_id(&short),
            ]))
            .await;
        fixture
            .worker
            .changes
            .reset(HashSet::from([
                hedging_pair_id(&long),
                hedging_pair_id(&short),
            ]))
            .await;
        for (market_leg, kind, minimum_notional) in [
            (&long, arb_domain::InstrumentKind::Spot, Decimal::ZERO),
            (
                &short,
                arb_domain::InstrumentKind::Perpetual,
                Decimal::from(5),
            ),
        ] {
            let ReferenceData::Instrument(mut market) =
                metadata_with_step(market_leg, Decimal::new(1, 1))
            else {
                unreachable!("metadata fixture must be an instrument");
            };
            market.base_asset = "BTC".into();
            market.instrument_kind = kind;
            market.settle_asset =
                (kind == arb_domain::InstrumentKind::Perpetual).then(|| "USDT".into());
            market.min_notional = Some(minimum_notional);
            fixture
                .worker
                .markets
                .apply(ReferenceData::Instrument(market))
                .await;
        }
        let (submission_sender, submissions) = mpsc::unbounded_channel();
        fixture.submissions = submissions;
        for (market_leg, label) in [(&long, "long"), (&short, "short")] {
            let port = Arc::new(PaperExecutionPort {
                label,
                submissions: submission_sender.clone(),
            });
            fixture
                .worker
                .execution
                .register(
                    hedging_account_scope(market_leg),
                    market_leg.market_type,
                    AccountExecutionPorts {
                        order_latency: Arc::default(),
                        preparation: port.clone(),
                        execution: port,
                        recovery: None,
                        supervisor: None,
                        history: None,
                        health: None,
                        managed_instruments: None,
                        opening_balance_policy: OpeningBalancePolicy::ExchangeMargin,
                    },
                )
                .await;
        }
        let mut now_ns = unix_timestamp_ns().unwrap();
        for market_leg in [&long, &short] {
            fixture
                .ticks
                .apply(
                    MarketFrame::new(
                        hedging_pair_id(market_leg),
                        None,
                        now_ns,
                        0,
                        [
                            (TickType::BidPrice, Decimal::ONE),
                            (TickType::BidSize, Decimal::from(100)),
                            (TickType::AskPrice, Decimal::ONE),
                            (TickType::AskSize, Decimal::from(100)),
                        ],
                    )
                    .unwrap(),
                )
                .await;
        }

        fixture
            .set_positions(Decimal::from(32), Decimal::from(10))
            .await;
        fixture.runtime.card.lock().await.single_leg = true;
        fixture.runtime.card.lock().await.last_trade_ns = Some(now_ns);
        let mut context = fixture.context().await;
        context.long_actual.quantity = Decimal::from(32);
        context.long_actual.entry_price = Some(Decimal::ONE);
        context.short_actual.quantity = Decimal::from(10);
        context.short_actual.entry_price = Some(Decimal::ONE);
        context.now_ns = now_ns;
        for pending in fixture
            .accounts
            .active_strategy_orders("opening-funds")
            .await
        {
            cancel_unfilled(&fixture, &pending).await;
        }
        context.unresolved = Default::default();
        let finite_observation = fixture.worker.execute_card(context).await.unwrap();
        let finite_orders = fixture.submissions();
        assert_eq!(finite_orders.len(), 2, "{venue:?}: {finite_observation:?}");
        let finite_long = finite_orders
            .iter()
            .find(|order| order.label == "long")
            .unwrap();
        let finite_short = finite_orders
            .iter()
            .find(|order| order.label == "short")
            .unwrap();
        assert_eq!(finite_long.order.market_type, MarketType::Spot);
        assert_eq!(finite_long.order.side, arb_domain::OrderSide::Sell);
        assert_eq!(finite_long.order.quantity, Decimal::from(10), "{venue:?}");
        assert_eq!(finite_short.order.quantity, Decimal::from(10), "{venue:?}");
        assert_eq!(finite_short.order.side, arb_domain::OrderSide::Buy);
        assert!(finite_short.order.reduce_only);

        now_ns = unix_timestamp_ns().unwrap();
        fixture
            .set_positions(Decimal::from(3), Decimal::from(3))
            .await;
        fixture.runtime.card.lock().await.last_trade_ns = Some(now_ns);
        let mut context = fixture.context().await;
        context.long_actual.quantity = Decimal::from(3);
        context.long_actual.entry_price = Some(Decimal::ONE);
        context.short_actual.quantity = Decimal::from(3);
        context.short_actual.entry_price = Some(Decimal::ONE);
        context.now_ns = now_ns;
        for pending in fixture
            .accounts
            .active_strategy_orders("opening-funds")
            .await
        {
            cancel_unfilled(&fixture, &pending).await;
        }
        context.unresolved = Default::default();
        let full_observation = fixture.worker.execute_card(context).await.unwrap();
        let full_orders = fixture.submissions();
        assert_eq!(full_orders.len(), 2, "{venue:?}: {full_observation:?}");
        assert!(
            full_orders
                .iter()
                .all(|order| order.order.quantity == Decimal::from(3))
        );
        assert!(full_orders.iter().any(|order| {
            order.label == "long" && order.order.side == arb_domain::OrderSide::Sell
        }));
        assert!(full_orders.iter().any(|order| {
            order.label == "short"
                && order.order.side == arb_domain::OrderSide::Buy
                && order.order.reduce_only
        }));
    }
}

struct FundsRejectingPort;

#[async_trait]
impl OrderPreparationPort for FundsRejectingPort {
    async fn prepare_order(&self, _: &arb_domain::PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderExecutionPort for FundsRejectingPort {
    async fn submit_order(
        &self,
        _order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        Err(OrderExecutionError::insufficient_funds(
            "-2019",
            "Margin is insufficient.",
        ))
    }
}

#[tokio::test]
async fn ab_first_leg_definite_rejection_never_remembers_the_back_leg() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.runtime.record.write().await.execution.ab_first = Some(arb_domain::EpisodeLeg::Long);
    let rejecting = Arc::new(FundsRejectingPort);
    fixture
        .worker
        .execution
        .register(
            hedging_account_scope(&fixture.long),
            fixture.long.market_type,
            AccountExecutionPorts {
                order_latency: Arc::default(),
                preparation: rejecting.clone(),
                execution: rejecting,
                recovery: None,
                supervisor: None,
                history: None,
                health: None,
                managed_instruments: None,
                opening_balance_policy: OpeningBalancePolicy::ExchangeMargin,
            },
        )
        .await;
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    // The operator tops up and allows opening again; no entry signal exists at this price.
    fixture.runtime.card.lock().await.allow_opening();
    fixture.runtime.record.write().await.state.hedging.params[1] = Some(Decimal::from(10_000));
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    let submissions = fixture.submissions();
    assert!(
        submissions
            .iter()
            .all(|submission| submission.label != "short"),
        "the back leg must not open alone"
    );
}
/// A filled front leg whose back leg cannot be sent must still honour the stop loss.
#[tokio::test]
async fn blocked_ab_back_leg_does_not_preempt_stop_loss() {
    let mut fixture = opening_fixture(
        (10, 10),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    let shutdown = CancellationToken::new();
    let (dispatcher, events, stream) =
        crate::core_events::EventDispatcher::start(shutdown.clone()).unwrap();
    fixture
        .worker
        .runtime_hedgings
        .install_event_publisher(events);
    let mut subscription = stream.subscribe(None).unwrap();
    fixture
        .set_positions(Decimal::new(242, 2), Decimal::new(121, 2))
        .await;
    {
        let mut record = fixture.runtime.record.write().await;
        record.execution.ab_first = Some(arb_domain::EpisodeLeg::Long);
        // Capacity no longer admits the remembered back leg.
        record.execution.notional = Some(notional(5));
        record.execution.stop_loss = Some(Decimal::from(-1_000));
    }
    fixture.publish_bbo(10, 10, 0).await;
    fixture.evaluate().await;
    {
        let card = fixture.runtime.card.lock().await;
        assert!(card.stop_loss_closing && card.disable_open);
    }
    let submissions = fixture.submissions();
    assert!(!submissions.is_empty(), "{:?}", fixture.observation().await);
    assert!(
        submissions
            .iter()
            .all(|submission| submission.order.reduce_only)
    );
    assert!(matches!(
        next_test_event(&mut subscription).await.judgement,
        Judgement::StopLoss { value, limit, unit: "bps", .. }
            if value > limit && limit == Decimal::from(-1_000)
    ));
    shutdown.cancel();
    dispatcher.join().await;
}

struct CardCommandSubscriptions {
    state: Arc<arb_test_support::ControlStateFake>,
    expected_status: Mutex<HedgingStatus>,
}

#[async_trait]
impl arb_ports::SubscriptionCoordinator for CardCommandSubscriptions {
    async fn ensure_bbo_many(&self, _: &[arb_domain::PairCatalogEntry]) -> anyhow::Result<()> {
        let stored = self.state.load_hedging("opening-funds").await?.unwrap();
        assert_eq!(
            stored.state.hedging.status,
            *self.expected_status.lock().await
        );
        Ok(())
    }

    async fn reconcile_watched_catalog(
        &self,
        _: &[arb_domain::PairCatalogEntry],
    ) -> anyhow::Result<()> {
        unreachable!()
    }

    async fn replace_bbo_lease(
        &self,
        _: u64,
        _: &[arb_domain::PairCatalogEntry],
    ) -> anyhow::Result<()> {
        unreachable!()
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Exercise one card through failed commit, enable, sync and close.
async fn card_commands_commit_before_handoff_and_join_the_previous_worker() {
    use arb_ports::card_commands::{CardCommand, CardCommandRequest};

    let fixture = opening_fixture(
        (100, 100),
        notional(1_000),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Disabled,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(3))
        .await;
    let id = "opening-funds";
    let state = test_state();
    let record = fixture.runtime.record.read().await.clone();
    state.control.insert_hedging(record).await.unwrap();
    let subscriptions = Arc::new(CardCommandSubscriptions {
        state: state.control.clone(),
        expected_status: Mutex::new(HedgingStatus::Running),
    });
    let worker = fixture.worker;
    let (logs, _) = mpsc::channel(1);
    let runtime = HedgingRuntime::new(
        state.control.clone(),
        worker.ticks,
        worker.markets,
        worker.changes,
        subscriptions.clone(),
        worker.accounts,
        worker.execution,
        worker.exchange_events,
        worker.runtime_hedgings,
        worker.runtime_settings,
        worker.fx,
        crate::OperatorLogEmitter::new(logs, Arc::default()),
        CancellationToken::new(),
    );
    let request = CardCommandRequest {
        token_id: "token".into(),
        key: "rebalance".into(),
        fingerprint: "fingerprint".into(),
        command_id: "command".into(),
        card_id: id.into(),
        action: CardCommand::Rebalance {
            mode: arb_domain::CardRebalanceMode::Fill,
        },
        expected_revision: 0,
        now_ms: 1,
    };
    let error = runtime
        .execute_card_command(request.clone(), false)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        card_commands::CardCommandError::Storage(arb_ports::ControlStateError::Storage(_))
    ));
    assert!(fixture.runtime.card.lock().await.rebalance.is_none());

    let enable = CardCommandRequest {
        action: CardCommand::Enable {},
        ..request
    };
    fixture.runtime.card.lock().await.stopped = true;
    runtime
        .execute_card_command(enable.clone(), false)
        .await
        .unwrap();
    assert!(
        runtime.runtime_state(id).await["stopped"]
            .as_bool()
            .unwrap()
    );
    let first = runtime.tasks.lock().await[id].runtime_state.clone();
    let range = RatioQuantityRange::refresh(
        None,
        Decimal::from(100),
        StrategistMarketInput {
            max_quantity: None,
            last_price: Decimal::from(100),
            lot_size: Decimal::ONE,
            min_quantity: Decimal::ONE,
            min_notional: Decimal::ONE,
        },
        Decimal::ONE,
        Decimal::from(1_000),
    )
    .unwrap();
    *first.ratio_ranges.lock().await = (Some(range), Some(range));
    *first.observation.lock().await = Some(HedgingTickObservation::PairLockBusy);
    runtime.sync(id, "control-update").await.unwrap();
    let next = runtime.tasks.lock().await[id].runtime_state.clone();
    assert!(Arc::ptr_eq(&first.card, &next.card));
    let ranges = next.ratio_ranges.lock().await;
    assert!(ranges.0.is_none() && ranges.1.is_none());
    drop(ranges);
    assert!(next.observation.lock().await.is_none());
    assert!(
        runtime.runtime_state(id).await["stopped"]
            .as_bool()
            .unwrap()
    );
    runtime.execute_card_command(enable, false).await.unwrap();
    assert!(
        runtime.runtime_state(id).await["stopped"]
            .as_bool()
            .unwrap()
    );

    runtime.stop(id).await;
    *subscriptions.expected_status.lock().await = HedgingStatus::ReduceOnly;
    let cancel = CancellationToken::new();
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let task = {
        let cancel = cancel.clone();
        let stopped = stopped.clone();
        let store = runtime.runtime_hedgings.clone();
        tokio::spawn(async move {
            cancel.cancelled().await;
            assert!(store.current(id).await.is_none());
            stopped.store(true, std::sync::atomic::Ordering::Release);
        })
    };
    runtime.tasks.lock().await.insert(
        id.into(),
        RunningHedging {
            cancel,
            task,
            runtime_state: fixture.runtime,
        },
    );
    let settings = runtime.runtime_hedgings.lock_settings().await;
    let close = runtime.close_card(id);
    tokio::pin!(close);
    assert!(futures_util::poll!(&mut close).is_pending());
    assert!(!stopped.load(Ordering::Acquire));
    drop(settings);
    close.await.unwrap();
    assert!(stopped.load(std::sync::atomic::Ordering::Acquire));
    assert!(
        runtime
            .current_record(id)
            .await
            .unwrap()
            .state
            .hedging
            .is_manual_close()
    );
    assert_final_card_flush(&runtime, &state.control, id).await;
}

async fn assert_final_card_flush(
    runtime: &HedgingRuntime,
    state: &arb_test_support::ControlStateFake,
    id: &str,
) {
    let store = &runtime.runtime_hedgings;
    let settings = store.lock_settings().await;
    let card = store.card(id).await;
    // Simulate the final update made by an in-flight Worker on cancellation.
    let (finished, worker_finished) = tokio::sync::oneshot::channel();
    let cancel = CancellationToken::new();
    let worker_cancel = cancel.clone();
    let task = tokio::spawn(async move {
        worker_cancel.cancelled().await;
        card.lock().await.single_leg = true;
        finished.send(()).unwrap();
    });
    let record = runtime.current_record(id).await.unwrap();
    runtime.tasks.lock().await.insert(
        id.into(),
        RunningHedging {
            cancel,
            task,
            runtime_state: paper_runtime_state(record),
        },
    );

    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(runtime.pause_for_reset(), async {
            worker_finished.await.unwrap();
            // This is the command lock order. Shutdown must release lifecycle while
            // still waiting to acquire settings for the final write.
            let lifecycle = runtime.lifecycle.lock().await;
            assert!(store.shared(id).await.is_some());
            assert!(state.checkpoints().is_empty());
            drop(lifecycle);
            drop(settings);
        });
    })
    .await
    .unwrap();
    assert!(state.checkpoints()[0].single_leg);
    assert!(store.shared(id).await.is_none());
    assert!(!store.card(id).await.lock().await.single_leg);
}

struct CardWrites {
    adjustment_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    adjustments: Mutex<Vec<i64>>,
    fail_next_profit: AtomicBool,
    profit_attempts: Mutex<Vec<String>>,
}

impl CardWrites {
    async fn apply_adjustment(&self, at_ms: i64) {
        if let Some((entered, resume)) = self.adjustment_gate.lock().await.take() {
            entered.notify_one();
            resume.notified().await;
        }
        self.adjustments.lock().await.push(at_ms);
    }

    async fn insert_profit(
        &self,
        profit: arb_domain::CardProfit,
    ) -> Result<(), arb_ports::ControlStateError> {
        self.profit_attempts.lock().await.push(profit.id);
        if self.fail_next_profit.swap(false, Ordering::Relaxed) {
            return Err(arb_ports::ControlStateError::Storage(
                "control-state operation is unavailable in hedging fixture".into(),
            ));
        }
        Ok(())
    }
}

#[tokio::test]
async fn card_persistence_acks_only_the_written_adjustment_and_retries_profit() {
    let fixture = opening_fixture(
        (10, 11),
        notional(50),
        (
            OpeningBalancePolicy::ExchangeMargin,
            OpeningBalancePolicy::ExchangeMargin,
        ),
        HedgingStatus::Running,
        Decimal::ZERO,
        false,
    )
    .await;
    fixture.set_positions(Decimal::ONE, Decimal::ONE).await;
    fixture.set_positions(Decimal::ZERO, Decimal::ZERO).await;
    let worker = fixture.worker;
    let record = fixture.runtime.record.read().await.clone();
    let positions = &worker.accounts.strategy_positions;
    assert!(
        positions
            .force_settle_card(
                &record.state.hedging,
                unix_timestamp_ns().unwrap() + 3_000_000_000,
            )
            .await
    );
    let profits = positions.pending_profits().await;
    assert_eq!(profits.len(), 1);

    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let writes = Arc::new(CardWrites {
        adjustment_gate: Mutex::new(Some((entered.clone(), resume.clone()))),
        adjustments: Mutex::default(),
        fail_next_profit: AtomicBool::new(true),
        profit_attempts: Mutex::default(),
    });
    let adjustment_writes = writes.clone();
    let profit_writes = writes.clone();
    let state = Arc::new(
        arb_test_support::ControlStateFake::with_runtime_cards().with_card_write_hooks(
            Box::new(move |at_ms| {
                let writes = adjustment_writes.clone();
                Box::pin(async move { writes.apply_adjustment(at_ms).await })
            }),
            Box::new(move |profit| {
                let writes = profit_writes.clone();
                Box::pin(async move { writes.insert_profit(profit).await })
            }),
        ),
    );
    let card = worker.runtime_hedgings.card(&record.state.hedging.id).await;
    worker.runtime_hedgings.install(record).await;
    card.lock().await.adjustment_to_persist = Some(1);
    let repairs = RepairCoordinator::new(
        worker.ticks,
        worker.markets,
        worker.accounts.clone(),
        worker.execution,
        worker.locks,
        worker.runtime_hedgings.clone(),
        worker.trade_logs,
        CancellationToken::new(),
    )
    .with_control_state(state.clone());
    let (result, ()) = tokio::join!(repairs.persist_card_state(), async {
        entered.notified().await;
        assert!(
            futures_util::FutureExt::now_or_never(worker.runtime_hedgings.lock_settings())
                .is_none()
        );
        card.lock().await.adjustment_to_persist = Some(2);
        resume.notify_one();
    });
    assert!(result.is_err());
    assert_eq!(card.lock().await.adjustment_to_persist, Some(2));
    assert_eq!(positions.pending_profits().await.len(), 1);
    assert_eq!(state.checkpoints().len(), 1);

    repairs.persist_card_state().await.unwrap();
    assert_eq!(card.lock().await.adjustment_to_persist, None);
    assert!(positions.pending_profits().await.is_empty());
    assert_eq!(*writes.adjustments.lock().await, [1, 2]);
    assert_eq!(
        *writes.profit_attempts.lock().await,
        [profits[0].id.clone(), profits[0].id.clone()]
    );
    assert_eq!(state.checkpoints().len(), 1);
    card.lock().await.single_leg = true;
    repairs.persist_card_state().await.unwrap();
    assert_eq!(state.checkpoints().len(), 2);
    assert!(state.checkpoints()[1].single_leg);
}
