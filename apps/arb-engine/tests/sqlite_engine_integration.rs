//! 验证 Engine 通过公开持久化端口和 SQLite 完成账本回填、资金费结算与重启恢复。
//! 测试在 Apps 层装配两者，确保 Adapter 不依赖 Engine；SQLite 内部存储细节由 Adapter 自行测试。

use adapter_sqlite::SqlitePersistenceAdapter;
use arb_domain::{
    AccountFact, AccountOrderCause, AccountPosition, AccountScope, ClientOrderId, Episode,
    EpisodeFill, EpisodeLeg, EpisodeStatus, ExecutionHistoryPage, ExecutionHistoryQuery,
    FundingPayment, Hedging, HedgingExecutionSettings, HedgingLeg, HedgingRecord, HedgingStatus,
    HistoryWindow, LedgerEvent, LedgerFact, LiquidityRole, MANUAL_STRATEGY_ID, MarketType,
    OrderIntentFact, OrderOwnership, OrderSide, OrderStateFact, OrderStatus, PairCatalogEntry,
    PositionKey, PositionSide, StoredHedging, TimeInForce, TradeFill, Venue,
};
use arb_engine_core::{LedgerService, StrategyPositions};
use arb_ports::{
    AccountDataError, AppendOutcome, ControlStatePort, EpisodeStatePort, ExecutionHistoryPort,
    ExecutionHistoryResolverPort, PersistencePort,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_DATABASE: AtomicU64 = AtomicU64::new(1);

struct TestDatabase {
    path: PathBuf,
}

impl TestDatabase {
    fn new() -> Self {
        let id = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "arbitern-engine-sqlite-{}-{id}.sqlite3",
            std::process::id()
        ));
        Self { path }
    }

    fn adapter(&self) -> SqlitePersistenceAdapter {
        SqlitePersistenceAdapter::open(&self.path).unwrap()
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.path.display()));
        }
    }
}

fn account() -> AccountScope {
    AccountScope {
        venue: Venue::Binance,
        account_id: "main".into(),
    }
}

fn event(event_id: &str, occurred_at_ns: i64, fact: LedgerFact) -> LedgerEvent {
    LedgerEvent {
        event_id: event_id.into(),
        occurred_at_ns,
        recorded_at_ns: occurred_at_ns + 1,
        source: "test".into(),
        fact,
    }
}

fn fill(price: i64) -> TradeFill {
    TradeFill {
        account: account(),
        market_type: MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        fill_id: "fill-1".into(),
        venue_order_id: "order-1".into(),
        client_order_id: Some("client-1".into()),
        signed_quantity: Decimal::ONE,
        price: Decimal::new(price, 0),
        fee_asset: Some("USDT".into()),
        fee: Some(Decimal::new(-1, 1)),
        liquidity: LiquidityRole::Taker,
        cause: AccountOrderCause::Regular,
        timestamp_ns: 50,
        source: "test fill".into(),
    }
}

fn hedging_record(id: &str, status: HedgingStatus) -> HedgingRecord {
    HedgingRecord {
        state: StoredHedging {
            hedging: Hedging {
                id: id.into(),
                long: HedgingLeg {
                    venue: Venue::Okx,
                    market_type: MarketType::Swap,
                    instrument: "BTC-USDT-SWAP".into(),
                    account_id: "okx-main".into(),
                },
                short: HedgingLeg {
                    venue: Venue::Binance,
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                    account_id: "binance-main".into(),
                },
                scale: Decimal::ONE,
                quantity: Decimal::ZERO,
                status,
                strategy: MANUAL_STRATEGY_ID.into(),
                params: vec![Some(Decimal::from(100_u32))],
                position_ladder: None,
                created_at_ns: 1,
            },
            display_name: id.into(),
            keyword: "btc|btc-usdt-swap|btcusdt".into(),
            written_notional: None,
        },
        execution: HedgingExecutionSettings::default(),
    }
}

fn episode_seed(id: &str, hedging: &str) -> Episode {
    Episode::open(
        id.into(),
        hedging.into(),
        HedgingLeg {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            account_id: "okx-main".into(),
        },
        HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "binance-main".into(),
        },
        1_000,
    )
}

fn episode_fill(event_id: &str, episode: &str, leg: EpisodeLeg, quantity: Decimal) -> EpisodeFill {
    let (venue, account_id, market_type, instrument) = match leg {
        EpisodeLeg::Long => (Venue::Okx, "okx-main", MarketType::Swap, "BTC-USDT-SWAP"),
        EpisodeLeg::Short => (
            Venue::Binance,
            "binance-main",
            MarketType::UsdmFutures,
            "BTCUSDT",
        ),
    };
    EpisodeFill {
        event_id: event_id.into(),
        episode: episode.into(),
        leg,
        fill: TradeFill {
            account: AccountScope {
                venue,
                account_id: account_id.into(),
            },
            market_type,
            instrument: instrument.into(),
            fill_id: format!("native-{event_id}"),
            venue_order_id: format!("order-{event_id}"),
            client_order_id: None,
            signed_quantity: quantity,
            price: Decimal::new(100, 0),
            fee_asset: Some("USDT".into()),
            fee: Some(Decimal::new(-1, 1)),
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::Regular,
            timestamp_ns: 1_100,
            source: "test".into(),
        },
        scale: Some(Decimal::new(2, 0)),
        fee_quote: Some(Decimal::new(-1, 1)),
        base_fee: Decimal::ZERO,
        reason: arb_domain::AccountOrderCause::Regular,
    }
}

struct History;

#[async_trait]
impl ExecutionHistoryPort for History {
    async fn fetch_fills(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        Ok(ExecutionHistoryPage {
            items: vec![fill(100)],
            next_cursor: query.cursor.is_none().then(|| "next".into()),
        })
    }

    async fn fetch_fundings(
        &self,
        _query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        Ok(ExecutionHistoryPage {
            items: vec![FundingPayment {
                account: account(),
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                payment_id: "funding-history-1".into(),
                asset: "USDT".into(),
                amount: Decimal::new(3, 1),
                timestamp_ns: 60,
                source: "history".into(),
            }],
            next_cursor: None,
        })
    }
}

#[tokio::test]
async fn history_backfill_pages_and_deduplicates_fill_fee_and_funding() {
    let database = TestDatabase::new();
    let persistence: Arc<dyn PersistencePort> = Arc::new(database.adapter());
    let service = LedgerService::new(persistence);
    let report = service
        .backfill_execution_history(
            &History,
            ExecutionHistoryQuery {
                account: account(),
                market_type: MarketType::UsdmFutures,
                instrument: Some("BTCUSDT".into()),
                window: HistoryWindow {
                    start_ns: 1,
                    end_ns: 100,
                },
                cursor: None,
                limit: 100,
            },
        )
        .await
        .unwrap();
    assert_eq!(report.fill_pages, 2);
    assert_eq!(report.funding_pages, 1);
    assert_eq!(report.fills_seen, 2);
    assert_eq!(report.fundings_seen, 1);
    assert_eq!(report.inserted_events, 3);
    assert_eq!(report.duplicate_events, 2);
}

#[derive(Clone, Default)]
struct DelayedFundingHistory(Arc<tokio::sync::Mutex<Vec<FundingPayment>>>);

#[async_trait]
impl ExecutionHistoryResolverPort for DelayedFundingHistory {
    async fn resolve_history(
        &self,
        _: &AccountScope,
        _: MarketType,
    ) -> Option<Arc<dyn ExecutionHistoryPort>> {
        Some(Arc::new(self.clone()))
    }
}

#[async_trait]
impl ExecutionHistoryPort for DelayedFundingHistory {
    async fn fetch_fills(
        &self,
        _: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        panic!("funding reconciliation must not fetch fills")
    }

    async fn fetch_fundings(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        assert!(query.cursor.is_none());
        Ok(ExecutionHistoryPage {
            items: self
                .0
                .lock()
                .await
                .iter()
                .filter(|funding| {
                    funding.account == query.account
                        && funding.market_type == query.market_type
                        && Some(funding.instrument.as_str()) == query.instrument.as_deref()
                        && funding.timestamp_ns >= query.window.start_ns
                        && funding.timestamp_ns < query.window.end_ns
                })
                .cloned()
                .collect(),
            next_cursor: None,
        })
    }
}

fn owned_intent(
    seed: &Episode,
    hedging: &str,
    episode_leg: EpisodeLeg,
    client_order_id: &str,
    quantity: Decimal,
) -> OrderIntentFact {
    let leg = match episode_leg {
        EpisodeLeg::Long => &seed.long,
        EpisodeLeg::Short => &seed.short,
    };
    let side = match episode_leg {
        EpisodeLeg::Long => OrderSide::Buy,
        EpisodeLeg::Short => OrderSide::Sell,
    };
    OrderIntentFact {
        order_type: arb_domain::OrderType::Limit,
        quote_quantity: None,
        account: AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        },
        intent_id: client_order_id.into(),
        strategy_id: None,
        ownership: Some(OrderOwnership {
            transfer: None,
            hedging: hedging.into(),
            long: seed.long.clone(),
            short: seed.short.clone(),
            leg: episode_leg,
            opening: true,
            scale: Decimal::ONE,
            base_asset: "USDT".into(),
        }),
        market_type: leg.market_type,
        instrument: leg.instrument.clone(),
        side,
        position_side: match episode_leg {
            EpisodeLeg::Long => PositionSide::Long,
            EpisodeLeg::Short => PositionSide::Short,
        },
        quantity,
        limit_price: Decimal::new(100, 0),
        time_in_force: TimeInForce::Ioc,
        reduce_only: false,
        client_order_id: ClientOrderId::new(client_order_id).unwrap(),
    }
}

fn owned_position(
    leg: &HedgingLeg,
    episode_leg: EpisodeLeg,
    quantity: Decimal,
    observed_at_ns: i64,
) -> AccountPosition {
    AccountPosition {
        risk_metrics: Vec::new(),
        net_side: None,
        key: PositionKey {
            account: AccountScope {
                venue: leg.venue,
                account_id: leg.account_id.clone(),
            },
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            side: match episode_leg {
                EpisodeLeg::Long => PositionSide::Long,
                EpisodeLeg::Short => PositionSide::Short,
            },
        },
        quantity,
        entry_price: None,
        liquidation_price: None,
        leverage: None,
        source_version: None,
        observed_at_ns,
        source: "test account snapshot".into(),
    }
}

async fn persist_owned_order_and_fill(
    ledger: &LedgerService,
    intent: OrderIntentFact,
    fill_id: &str,
    timestamp_ns: i64,
    signed_quantity: Decimal,
) {
    let account = intent.account.clone();
    let fill = TradeFill {
        account,
        market_type: intent.market_type,
        instrument: intent.instrument.clone(),
        fill_id: fill_id.into(),
        venue_order_id: format!("venue-{fill_id}"),
        client_order_id: Some(intent.client_order_id.to_string()),
        signed_quantity,
        price: Decimal::new(100, 0),
        fee_asset: None,
        fee: None,
        liquidity: LiquidityRole::Taker,
        cause: AccountOrderCause::Regular,
        timestamp_ns,
        source: "owned test fill".into(),
    };
    ledger
        .record(event(
            &format!("intent-{}", intent.client_order_id),
            timestamp_ns.saturating_sub(1),
            LedgerFact::OrderIntent(intent),
        ))
        .await
        .unwrap();
    ledger
        .persist_account_fact(AccountFact::Fill(fill), timestamp_ns)
        .await
        .unwrap();
}

async fn persist_owned_position(ledger: &LedgerService, position: AccountPosition, event_id: &str) {
    ledger
        .record(event(
            event_id,
            position.observed_at_ns,
            LedgerFact::PositionSnapshot(position),
        ))
        .await
        .unwrap();
}

async fn restore_strategy_account(
    ledger: &LedgerService,
    positions: &StrategyPositions,
    account: AccountScope,
) {
    let mut cursor = None;
    loop {
        let events = ledger
            .replay(&arb_ports::LedgerReplayQuery {
                account: account.clone(),
                window: HistoryWindow {
                    start_ns: 0,
                    end_ns: i64::MAX,
                },
                kinds: vec![
                    arb_domain::LedgerFactKind::OrderIntent,
                    arb_domain::LedgerFactKind::ExchangeAcknowledgement,
                    arb_domain::LedgerFactKind::OrderState,
                    arb_domain::LedgerFactKind::Fill,
                    arb_domain::LedgerFactKind::PositionSnapshot,
                    arb_domain::LedgerFactKind::FundingAllocation,
                ],
                after_sequence: cursor,
                limit: 1_000,
            })
            .await
            .unwrap();
        if events.is_empty() {
            break;
        }
        for persisted in &events {
            positions.replay(&persisted.event).await;
        }
        cursor = events.last().map(|persisted| persisted.sequence);
    }
}

#[tokio::test]
async fn settlement_skips_episodes_of_deleted_cards() {
    use arb_engine_core::{
        EpisodeReconciler, EpisodeReconciliationAction, PairCatalogStore, TickStore,
    };

    struct NoHistory;
    #[async_trait]
    impl ExecutionHistoryResolverPort for NoHistory {
        async fn resolve_history(
            &self,
            _: &AccountScope,
            _: MarketType,
        ) -> Option<Arc<dyn ExecutionHistoryPort>> {
            None
        }
    }

    let database = TestDatabase::new();
    let adapter = Arc::new(database.adapter());
    let seed = episode_seed("deleted-card-episode", "deleted-card");
    adapter
        .record_episode_fill(
            seed.clone(),
            episode_fill(
                "deleted-card-fill",
                &seed.id,
                EpisodeLeg::Long,
                Decimal::ONE,
            ),
        )
        .await
        .unwrap();
    adapter
        .begin_episode_settling(&seed.id, 2_000)
        .await
        .unwrap();
    let reconciler = EpisodeReconciler::new(
        adapter.clone(),
        adapter.clone(),
        Arc::new(NoHistory),
        LedgerService::new(adapter.clone()),
        Arc::new(PairCatalogStore::new()),
        Arc::new(TickStore::new()),
    );
    // A round that went flat just before deletion still attempts its settlement.
    assert!(matches!(
        reconciler
            .settlement_iteration(60_000_000_000)
            .await
            .unwrap()
            .as_slice(),
        [EpisodeReconciliationAction::Blocked { .. }]
    ));
    // Past the short window the deleted card's round is left alone.
    assert!(
        reconciler
            .settlement_iteration(700_000_000_000)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        adapter.get_episode(&seed.id).await.unwrap().unwrap().status,
        EpisodeStatus::Settling
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Verify the complete funding allocation and replay lifecycle.
async fn open_funding_retries_empty_history_within_hour_and_counts_each_payment_once() {
    use arb_engine_core::{
        EpisodeReconciler, EpisodeReconciliationAction, PairCatalogStore, TickStore,
    };

    let database = TestDatabase::new();
    let adapter = Arc::new(database.adapter());
    let seed = episode_seed("delayed-funding", "funding-pair");
    adapter
        .insert_hedging(hedging_record("funding-pair", HedgingStatus::Running))
        .await
        .unwrap();
    adapter
        .record_episode_fill(
            seed.clone(),
            episode_fill("opening-fill", &seed.id, EpisodeLeg::Long, Decimal::ONE),
        )
        .await
        .unwrap();
    let catalog = Arc::new(PairCatalogStore::new());
    catalog
        .seed([&seed.long, &seed.short].map(|leg| {
            PairCatalogEntry::new(leg.venue, leg.market_type, &leg.instrument, "BTC", "USDT")
        }))
        .await;
    let history = Arc::new(DelayedFundingHistory::default());
    let ledger = LedgerService::new(adapter.clone());
    let positions = Arc::new(StrategyPositions::default());
    for (episode_leg, leg, signed_quantity, fill_id, position_id) in [
        (
            EpisodeLeg::Long,
            &seed.long,
            Decimal::ONE,
            "owned-delayed-long-fill",
            "owned-delayed-long-position",
        ),
        (
            EpisodeLeg::Short,
            &seed.short,
            -Decimal::ONE,
            "owned-delayed-short-fill",
            "owned-delayed-short-position",
        ),
    ] {
        let intent = owned_intent(
            &seed,
            &seed.hedging,
            episode_leg,
            &format!("owned-delayed-{episode_leg:?}"),
            Decimal::ONE,
        );
        persist_owned_order_and_fill(&ledger, intent, fill_id, 1_100, signed_quantity).await;
        persist_owned_position(
            &ledger,
            owned_position(leg, episode_leg, Decimal::ONE, 1_200),
            position_id,
        )
        .await;
        restore_strategy_account(
            &ledger,
            &positions,
            AccountScope {
                venue: leg.venue,
                account_id: leg.account_id.clone(),
            },
        )
        .await;
    }
    let reconciler = EpisodeReconciler::new(
        adapter.clone(),
        adapter.clone(),
        history.clone(),
        ledger.clone(),
        catalog,
        Arc::new(TickStore::new()),
    )
    .with_strategy_positions(Arc::clone(&positions));
    // The exchange initially reports no bill; both legs post it later in the same hour.
    assert!(
        reconciler
            .funding_iteration(2_000_000_000)
            .await
            .unwrap()
            .is_empty()
    );
    *history.0.lock().await = [&seed.long, &seed.short]
        .map(|leg| FundingPayment {
            account: AccountScope {
                venue: leg.venue,
                account_id: leg.account_id.clone(),
            },
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            payment_id: "settlement-1".into(),
            asset: "USDT".into(),
            amount: Decimal::new(1, 2),
            timestamp_ns: 5_000_000_000,
            source: "REST history".into(),
        })
        .to_vec();
    assert_eq!(
        reconciler.funding_iteration(62_000_000_000).await.unwrap(),
        vec![EpisodeReconciliationAction::FundingApplied {
            episode: seed.id.clone(),
            events: 2,
        }]
    );
    assert!(
        reconciler
            .funding_iteration(122_000_000_000)
            .await
            .unwrap()
            .is_empty()
    );
    let reopened = database.adapter();
    let episode = reopened.get_episode(&seed.id).await.unwrap().unwrap();
    assert_eq!(episode.long_funding, Some(Decimal::new(1, 2)));
    assert_eq!(episode.short_funding, Some(Decimal::new(1, 2)));
    assert_eq!(
        reopened
            .list_episode_fundings(&seed.id, 10)
            .await
            .unwrap()
            .len(),
        2
    );
    let recent = ledger.recent(10).await.unwrap();
    assert_eq!(
        recent
            .iter()
            .filter(|event| matches!(&event.event.fact, LedgerFact::Funding(_)))
            .count(),
        2
    );
    assert_eq!(
        recent
            .iter()
            .filter(|event| matches!(&event.event.fact, LedgerFact::FundingAllocation(_)))
            .count(),
        2
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Cover bill revision, episode state, and restart replay together.
async fn late_funding_ownership_revision_updates_all_episode_states_after_restart() {
    use arb_engine_core::{
        EpisodeProjector, EpisodeReconciler, PairCatalogStore, RuntimeHedgingStore, TickStore,
    };

    for (status_name, expected_status) in [
        ("open", EpisodeStatus::Open),
        ("settling", EpisodeStatus::Settling),
        ("closed", EpisodeStatus::Closed),
    ] {
        for payment_amount in [Decimal::new(646, 1), Decimal::new(-646, 1)] {
            let sign = if payment_amount.is_sign_positive() {
                Decimal::ONE
            } else {
                -Decimal::ONE
            };
            let sign_name = if sign.is_sign_positive() {
                "positive"
            } else {
                "negative"
            };
            let episode_id = format!("funding-revision-{status_name}-{sign_name}");
            let hedging = format!("funding-pair-{status_name}-{sign_name}");
            let database = TestDatabase::new();
            let adapter = Arc::new(database.adapter());
            let seed = episode_seed(&episode_id, &hedging);
            adapter
                .insert_hedging(hedging_record(&hedging, HedgingStatus::Running))
                .await
                .unwrap();

            for (event_id, leg, quantity) in [
                ("funding-episode-long", EpisodeLeg::Long, Decimal::ONE),
                ("funding-episode-short", EpisodeLeg::Short, -Decimal::ONE),
            ] {
                adapter
                    .record_episode_fill(
                        seed.clone(),
                        episode_fill(event_id, &seed.id, leg, quantity),
                    )
                    .await
                    .unwrap()
                    .unwrap();
            }

            let ledger = LedgerService::new(adapter.clone());
            persist_owned_order_and_fill(
                &ledger,
                owned_intent(
                    &seed,
                    &hedging,
                    EpisodeLeg::Short,
                    "funding-owned-initial",
                    Decimal::new(166, 1),
                ),
                "funding-fill-initial",
                1_100,
                -Decimal::new(166, 1),
            )
            .await;
            ledger
                .record(event(
                    "funding-state-initial",
                    1_101,
                    LedgerFact::OrderState(OrderStateFact {
                        account: AccountScope {
                            venue: seed.short.venue,
                            account_id: seed.short.account_id.clone(),
                        },
                        market_type: seed.short.market_type,
                        instrument: seed.short.instrument.clone(),
                        venue_order_id: Some("venue-funding-fill-initial".into()),
                        client_order_id: Some("funding-owned-initial".into()),
                        status: OrderStatus::Filled,
                        requested_quantity: Decimal::new(166, 1),
                        filled_quantity: Decimal::new(166, 1),
                        average_fill_price: Some(Decimal::new(100, 0)),
                        cause: Some(AccountOrderCause::Regular),
                        reason: None,
                        source_version: None,
                    }),
                ))
                .await
                .unwrap();
            persist_owned_position(
                &ledger,
                owned_position(&seed.short, EpisodeLeg::Short, Decimal::new(646, 1), 1_150),
                "funding-position-before-late-fill",
            )
            .await;

            let funding = FundingPayment {
                account: AccountScope {
                    venue: seed.short.venue,
                    account_id: seed.short.account_id.clone(),
                },
                market_type: seed.short.market_type,
                instrument: seed.short.instrument.clone(),
                payment_id: format!("funding-payment-{status_name}-{sign_name}"),
                asset: "USDT".into(),
                amount: payment_amount,
                timestamp_ns: 1_200,
                source: "REST history".into(),
            };
            let history = Arc::new(DelayedFundingHistory::default());
            *history.0.lock().await = vec![funding.clone()];
            let catalog = Arc::new(PairCatalogStore::new());
            catalog
                .seed([PairCatalogEntry::new(
                    seed.short.venue,
                    seed.short.market_type,
                    &seed.short.instrument,
                    "BTC",
                    "USDT",
                )])
                .await;

            let runtime = Arc::new(RuntimeHedgingStore::new());
            restore_strategy_account(&ledger, &runtime.positions, funding.account.clone()).await;
            let projector = Arc::new(EpisodeProjector::new(
                adapter.clone(),
                adapter.clone(),
                catalog.clone(),
                Arc::new(TickStore::new()),
                Arc::clone(&runtime),
            ));
            let reconciler = EpisodeReconciler::new(
                adapter.clone(),
                adapter.clone(),
                history.clone(),
                ledger.clone(),
                catalog.clone(),
                Arc::new(TickStore::new()),
            )
            .with_projector(Arc::clone(&projector));
            reconciler.funding_iteration(1_500).await.unwrap();

            let original = ledger.recent(100).await.unwrap();
            let allocations: Vec<_> = original
                .iter()
                .filter_map(|event| match &event.event.fact {
                    LedgerFact::FundingAllocation(allocation)
                        if allocation.payment.payment_id == funding.payment_id =>
                    {
                        Some(allocation)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(allocations.len(), 1);
            assert_eq!(allocations[0].revision, 0);
            assert_eq!(allocations[0].shares.len(), 1);
            assert_eq!(allocations[0].shares[0].amount, sign * Decimal::new(166, 1));
            assert_eq!(allocations[0].unallocated_amount, sign * Decimal::from(48));
            let initial_funding = adapter.list_episode_fundings(&seed.id, 10).await.unwrap();
            assert_eq!(initial_funding.len(), 1);
            assert_eq!(initial_funding[0].revision, 0);
            assert_eq!(initial_funding[0].amount, sign * Decimal::new(166, 1));

            let mut duplicate = funding.clone();
            duplicate.source = "private stream".into();
            let duplicate_outcome = ledger
                .persist_account_fact(AccountFact::Funding(duplicate), 1_510)
                .await
                .unwrap();
            assert!(matches!(
                duplicate_outcome.first(),
                Some(AppendOutcome::Duplicate { .. })
            ));

            if expected_status != EpisodeStatus::Open {
                adapter
                    .begin_episode_settling(&seed.id, 2_000)
                    .await
                    .unwrap()
                    .unwrap();
            }
            if expected_status == EpisodeStatus::Closed {
                adapter
                    .close_episode(&seed.id, Decimal::new(101, 0), Decimal::new(99, 0))
                    .await
                    .unwrap()
                    .unwrap();
            }

            persist_owned_order_and_fill(
                &ledger,
                owned_intent(
                    &seed,
                    &hedging,
                    EpisodeLeg::Short,
                    "funding-owned-late",
                    Decimal::from(48),
                ),
                "funding-fill-late",
                1_160,
                -Decimal::from(48),
            )
            .await;
            ledger
                .record(event(
                    "funding-state-late",
                    1_161,
                    LedgerFact::OrderState(OrderStateFact {
                        account: funding.account.clone(),
                        market_type: seed.short.market_type,
                        instrument: seed.short.instrument.clone(),
                        venue_order_id: Some("venue-funding-fill-late".into()),
                        client_order_id: Some("funding-owned-late".into()),
                        status: OrderStatus::Filled,
                        requested_quantity: Decimal::from(48),
                        filled_quantity: Decimal::from(48),
                        average_fill_price: Some(Decimal::new(100, 0)),
                        cause: Some(AccountOrderCause::Regular),
                        reason: None,
                        source_version: None,
                    }),
                ))
                .await
                .unwrap();
            drop(reconciler);
            drop(projector);
            drop(runtime);
            drop(ledger);
            drop(adapter);

            // The next process replays the old allocation plus the late, bill-time fill.
            let adapter = Arc::new(database.adapter());
            let ledger = LedgerService::new(adapter.clone());
            let runtime = Arc::new(RuntimeHedgingStore::new());
            restore_strategy_account(&ledger, &runtime.positions, funding.account.clone()).await;
            let projector = Arc::new(EpisodeProjector::new(
                adapter.clone(),
                adapter.clone(),
                catalog.clone(),
                Arc::new(TickStore::new()),
                Arc::clone(&runtime),
            ));
            let reconciler = EpisodeReconciler::new(
                adapter.clone(),
                adapter.clone(),
                history.clone(),
                ledger.clone(),
                catalog.clone(),
                Arc::new(TickStore::new()),
            )
            .with_projector(Arc::clone(&projector));
            reconciler.funding_iteration(1_700).await.unwrap();
            drop(reconciler);
            drop(projector);
            drop(runtime);
            drop(ledger);
            drop(adapter);

            // A second restart must keep revision 1 and the single upserted episode row.
            let adapter = Arc::new(database.adapter());
            let ledger = LedgerService::new(adapter.clone());
            let runtime = Arc::new(RuntimeHedgingStore::new());
            restore_strategy_account(&ledger, &runtime.positions, funding.account.clone()).await;
            let projector = Arc::new(EpisodeProjector::new(
                adapter.clone(),
                adapter.clone(),
                catalog.clone(),
                Arc::new(TickStore::new()),
                Arc::clone(&runtime),
            ));
            let reconciler = EpisodeReconciler::new(
                adapter.clone(),
                adapter.clone(),
                history,
                ledger.clone(),
                catalog,
                Arc::new(TickStore::new()),
            )
            .with_projector(Arc::clone(&projector));
            reconciler.funding_iteration(2_000).await.unwrap();

            let episode = adapter.get_episode(&seed.id).await.unwrap().unwrap();
            assert_eq!(episode.status, expected_status);
            assert_eq!(episode.short_funding, Some(payment_amount));
            let episode_fundings = adapter.list_episode_fundings(&seed.id, 10).await.unwrap();
            assert_eq!(episode_fundings.len(), 1);
            assert_eq!(episode_fundings[0].revision, 1);
            assert_eq!(episode_fundings[0].amount, payment_amount);

            let recent = ledger.recent(100).await.unwrap();
            let native_fundings: Vec<_> = recent
                .iter()
                .filter_map(|event| match &event.event.fact {
                    LedgerFact::Funding(payment) if payment.payment_id == funding.payment_id => {
                        Some(payment)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(native_fundings.len(), 1);
            assert_eq!(native_fundings[0].source, "REST history");
            let mut allocations: Vec<_> = recent
                .iter()
                .filter_map(|event| match &event.event.fact {
                    LedgerFact::FundingAllocation(allocation)
                        if allocation.payment.payment_id == funding.payment_id =>
                    {
                        Some(allocation)
                    }
                    _ => None,
                })
                .collect();
            allocations.sort_by_key(|allocation| allocation.revision);
            assert_eq!(allocations.len(), 2);
            assert_eq!(allocations[0].revision, 0);
            assert_eq!(allocations[0].payment.amount, payment_amount);
            assert_eq!(allocations[0].shares[0].amount, sign * Decimal::new(166, 1));
            assert_eq!(allocations[0].unallocated_amount, sign * Decimal::from(48));
            assert_eq!(allocations[1].revision, 1);
            assert_eq!(allocations[1].payment.amount, payment_amount);
            assert_eq!(allocations[1].shares[0].amount, payment_amount);
            assert_eq!(allocations[1].unallocated_amount, Decimal::ZERO);
        }
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Verify the complete funding allocation and replay lifecycle.
async fn funding_stream_and_history_count_once_in_ledger_and_profit_after_reopen() {
    use arb_engine_core::{
        EpisodeObservation, EpisodeProjector, PairCatalogStore, RuntimeHedgingStore, TickStore,
    };

    for sources in [
        ["private stream", "REST history"],
        ["REST history", "private stream"],
    ] {
        let database = TestDatabase::new();
        let adapter = Arc::new(database.adapter());
        let mut record = hedging_record("funding-pair", HedgingStatus::Running);
        record.state.hedging.short.venue = Venue::Bybit;
        record.state.hedging.short.market_type = MarketType::Futures;
        let mut seed = episode_seed("funding-episode", "funding-pair");
        seed.short.clone_from(&record.state.hedging.short);
        adapter.insert_hedging(record).await.unwrap();
        adapter
            .record_episode_fill(
                seed.clone(),
                episode_fill("opening-fill", &seed.id, EpisodeLeg::Long, Decimal::ONE),
            )
            .await
            .unwrap();
        let ledger = LedgerService::new(adapter.clone());
        for (episode_leg, leg, signed_quantity, fill_id, position_id) in [
            (
                EpisodeLeg::Long,
                &seed.long,
                Decimal::ONE,
                "owned-stream-long-fill",
                "owned-stream-long-position",
            ),
            (
                EpisodeLeg::Short,
                &seed.short,
                -Decimal::ONE,
                "owned-stream-short-fill",
                "owned-stream-short-position",
            ),
        ] {
            let intent = owned_intent(
                &seed,
                &seed.hedging,
                episode_leg,
                &format!("owned-stream-{episode_leg:?}"),
                Decimal::ONE,
            );
            persist_owned_order_and_fill(&ledger, intent, fill_id, 1_100, signed_quantity).await;
            persist_owned_position(
                &ledger,
                owned_position(leg, episode_leg, Decimal::ONE, 1_150),
                position_id,
            )
            .await;
        }
        drop(adapter);
        let catalog = Arc::new(PairCatalogStore::new());
        catalog
            .seed([PairCatalogEntry::new(
                Venue::Bybit,
                MarketType::Futures,
                "BTCUSDT",
                "BTC",
                "USDT",
            )])
            .await;

        for (index, source) in [sources[0], sources[1], sources[0]].into_iter().enumerate() {
            // Reopen both projections: idempotency must survive process-local state loss.
            let adapter = Arc::new(database.adapter());
            let ledger = LedgerService::new(adapter.clone());
            let runtime = Arc::new(RuntimeHedgingStore::new());
            restore_strategy_account(
                &ledger,
                &runtime.positions,
                AccountScope {
                    venue: seed.long.venue,
                    account_id: seed.long.account_id.clone(),
                },
            )
            .await;
            restore_strategy_account(
                &ledger,
                &runtime.positions,
                AccountScope {
                    venue: seed.short.venue,
                    account_id: seed.short.account_id.clone(),
                },
            )
            .await;
            let projector = EpisodeProjector::new(
                adapter.clone(),
                adapter.clone(),
                catalog.clone(),
                Arc::new(TickStore::new()),
                Arc::clone(&runtime),
            );
            let funding = FundingPayment {
                account: AccountScope {
                    venue: Venue::Bybit,
                    account_id: seed.short.account_id.clone(),
                },
                market_type: MarketType::Futures,
                instrument: "BTCUSDT".into(),
                payment_id: "funding-execution-1".into(),
                asset: "USDT".into(),
                amount: Decimal::new(-25, 2),
                timestamp_ns: 1_200,
                source: source.into(),
            };
            let fact = arb_domain::AccountFact::Funding(funding.clone());
            let outcomes = ledger
                .persist_account_fact(fact.clone(), 2_000)
                .await
                .unwrap();
            assert_eq!(
                matches!(outcomes[0], AppendOutcome::Inserted { .. }),
                index == 0
            );
            assert!(
                runtime
                    .positions
                    .allocate_funding(&ledger, &funding, 2_000)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                projector.observe(&fact, 2_000).await.unwrap(),
                if index == 0 {
                    EpisodeObservation::Applied
                } else {
                    EpisodeObservation::DuplicateOrReplay
                }
            );
            let fundings = adapter.list_episode_fundings(&seed.id, 10).await.unwrap();
            assert_eq!(fundings.len(), 1);
            assert_eq!(
                adapter
                    .latest_episode("funding-pair")
                    .await
                    .unwrap()
                    .unwrap()
                    .short_funding,
                Some(Decimal::new(-25, 2))
            );
            let recent = ledger.recent(10).await.unwrap();
            assert_eq!(
                recent
                    .iter()
                    .filter(|event| matches!(&event.event.fact, LedgerFact::Funding(_)))
                    .count(),
                1
            );
            assert_eq!(
                recent
                    .iter()
                    .filter(|event| {
                        matches!(&event.event.fact, LedgerFact::FundingAllocation(_))
                    })
                    .count(),
                1
            );

            let conflicting = arb_domain::AccountFact::Funding(FundingPayment {
                amount: Decimal::new(-50, 2),
                ..funding
            });
            assert!(
                ledger
                    .persist_account_fact(conflicting, 2_000)
                    .await
                    .is_err()
            );
        }
    }
}

#[tokio::test]
async fn global_funding_watermark_is_scoped_to_the_exact_account_leg() {
    let database = TestDatabase::new();
    let persistence: Arc<dyn PersistencePort> = Arc::new(database.adapter());
    let service = LedgerService::new(persistence);
    for (payment_id, instrument, timestamp_ns) in [
        ("btc-older", "BTCUSDT", 60),
        ("btc-newer", "BTCUSDT", 80),
        ("other-leg", "ETHUSDT", 90),
    ] {
        service
            .persist_account_fact(
                arb_domain::AccountFact::Funding(FundingPayment {
                    account: account(),
                    market_type: MarketType::UsdmFutures,
                    instrument: instrument.into(),
                    payment_id: payment_id.into(),
                    asset: "USDT".into(),
                    amount: Decimal::ONE,
                    timestamp_ns,
                    source: "test".into(),
                }),
                timestamp_ns,
            )
            .await
            .unwrap();
    }

    assert_eq!(
        service
            .latest_funding_timestamp(&account(), MarketType::UsdmFutures, "BTCUSDT", 100,)
            .await
            .unwrap(),
        Some(80)
    );
    assert_eq!(
        service
            .latest_funding_timestamp(&account(), MarketType::UsdmFutures, "BTCUSDT", 70,)
            .await
            .unwrap(),
        Some(60)
    );
}
