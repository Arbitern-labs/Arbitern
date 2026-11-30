//! Reproduces the 2026-09-06 trading-safety findings with the repository's actual core code.
//!
//! Synthetic positions, fake order ports and temporary SQLite state enter each test; assertions
//! distinguish adopted arbitern protections from intentionally retained gaps after the selective fixes.
//! This isolated package is neither production runtime nor a full safety acceptance suite, and
//! never uses live accounts, credentials or exchange APIs.

#[cfg(test)]
mod tests {
    use arb_domain::*;
    use arb_engine_core::*;
    use arb_ports::*;
    use async_trait::async_trait;
    use rust_decimal::Decimal;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn dec(v: i64) -> Decimal {
        Decimal::from(v)
    }
    fn position(quantity: i64) -> AccountPosition {
        AccountPosition {
            net_side: None,
            key: PositionKey {
                account: AccountScope {
                    venue: Venue::Binance,
                    account_id: "offline-only".into(),
                },
                market_type: MarketType::UsdmFutures,
                instrument: "TESTUSDT".into(),
                side: PositionSide::Long,
            },
            quantity: dec(quantity),
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: Some(100),
            observed_at_ns: 1,
            source: "offline-fixture".into(),
        }
    }
    fn mirror() -> AccountMirror {
        AccountMirror::new(tokio::sync::mpsc::channel(32).0)
    }
    fn metadata(step: Decimal) -> InstrumentMetadata {
        InstrumentMetadata {
            pair: "binance:usdm_futures:TESTUSDT".into(),
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "TESTUSDT".into(),
            base_asset: "TEST".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
            instrument_kind: InstrumentKind::Perpetual,
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: Some(Decimal::new(1, 2)),
            quantity_step: Some(step),
            min_quantity: Some(step),
            max_market_quantity: None,
            min_notional: Some(Decimal::ONE),
            status: "TRADING".into(),
            risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
            time: 1,
            timeliness: 0,
            source: "offline-fixture".into(),
        }
    }
    fn quote(valid_until_ns: i64) -> ExecutionQuote {
        ExecutionQuote {
            best_bid: dec(1000),
            best_ask: dec(1000),
            observed_at_ns: 1,
            valid_until_ns,
        }
    }
    fn input<'a>(
        actual: AccountPosition,
        target: Decimal,
        metadata: &'a InstrumentMetadata,
        now_ns: i64,
        deadline: i64,
    ) -> LegPlanningInput<'a> {
        LegPlanningInput {
            role: HedgingLegRole::Long,
            actual,
            target_quantity: target,
            max_order_quantity: None,
            slippage_ticks: 5,
            quote: quote(deadline),
            metadata,
            client_order_id: ClientOrderId::new("offline-audit-order").unwrap(),
            close_only: false,
            now_ns,
        }
    }

    #[tokio::test]
    async fn arbitern_redelivery_retains_unconfirmed_intent() {
        let mirror = mirror();
        let seed = position(0);
        mirror.apply_position_frame(seed.clone()).await;
        let _token = mirror.begin_position_intent(seed.clone(), dec(1)).await;
        assert!(
            mirror
                .has_pending_position_intents(
                    &seed.key.account,
                    seed.key.market_type,
                    &seed.key.instrument
                )
                .await
        );
        // No ACK, fill, terminal order, or newer source version has been received.
        mirror.apply_position_frame(seed.clone()).await;
        assert!(
            mirror
                .has_pending_position_intents(
                    &seed.key.account,
                    seed.key.market_type,
                    &seed.key.instrument
                )
                .await
        );
        assert_eq!(
            mirror.position(&seed.key).await.unwrap().quantity,
            Decimal::ONE
        );
        println!("FIXED: duplicate unchanged version=100 retains the unconfirmed +1 intent");
    }

    #[tokio::test]
    async fn demonstrates_post_intent_snapshot_clears_unknown_order_without_terminal_fact() {
        let mirror = mirror();
        let mut seed = position(0);
        seed.source_version = None;
        mirror.apply_position_frame(seed.clone()).await;
        let _token = mirror.begin_position_intent(seed.clone(), dec(1)).await;
        let checkpoint = mirror.begin_reconcile(&seed.key.account).await;
        mirror
            .reconcile_snapshot(
                checkpoint,
                AccountSnapshot {
                    account: seed.key.account.clone(),
                    covered_positions: vec![AccountInstrumentKey {
                        market_type: seed.key.market_type,
                        instrument: seed.key.instrument.clone(),
                    }],
                    covered_balance_markets: vec![],
                    positions: vec![seed.clone()],
                    balances: vec![],
                    risks: vec![],
                    observed_at_ns: 2,
                    source: "offline-rest-before-order-execution".into(),
                },
            )
            .await
            .unwrap();
        assert!(
            !mirror
                .has_pending_position_intents(
                    &seed.key.account,
                    seed.key.market_type,
                    &seed.key.instrument
                )
                .await
        );
        println!(
            "RETAINED: unversioned REST position can erase unknown order without terminal proof, also present in arbitern"
        );
    }

    #[tokio::test]
    async fn arbitern_spot_oneway_intent_is_covered_by_same_wallet_key() {
        let mirror = mirror();
        let mut seed = position(0);
        seed.key.market_type = MarketType::Spot;
        seed.key.side = PositionSide::OneWay;
        let token = mirror.begin_position_intent(seed.clone(), dec(1)).await;
        mirror.settle_position_intent(&token, dec(1), None).await;
        let mut wallet_position = seed.clone();
        wallet_position.key.side = PositionSide::OneWay;
        wallet_position.quantity = dec(1);
        wallet_position.source_version = Some(101);
        mirror.apply_position_frame(wallet_position).await;
        mirror
            .apply_balance_frame(AccountBalance {
                key: BalanceKey {
                    account: seed.key.account.clone(),
                    market_type: MarketType::Spot,
                    asset: "TEST".into(),
                },
                total: dec(1),
                available: dec(1),
                source_version: Some(101),
                observed_at_ns: 2,
                source: "offline-wallet".into(),
            })
            .await;
        assert!(
            !mirror
                .has_pending_position_intents(
                    &seed.key.account,
                    MarketType::Spot,
                    &seed.key.instrument
                )
                .await
        );
        println!("FIXED: Spot execution seed and wallet Position use the same OneWay intent key");
    }

    struct SlowPreparation;
    #[async_trait]
    impl OrderPreparationPort for SlowPreparation {
        async fn prepare_order(&self, _: &PrepareOrder) -> Result<(), OrderExecutionError> {
            tokio::time::sleep(Duration::from_millis(2050)).await;
            Ok(())
        }
    }
    struct RecordingExecution {
        deadline: i64,
        stale_submits: AtomicUsize,
    }
    fn now_ns() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as i64
    }
    #[async_trait]
    impl OrderExecutionPort for RecordingExecution {
        async fn submit_order(
            &self,
            order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            if now_ns() > self.deadline {
                self.stale_submits.fetch_add(1, Ordering::SeqCst);
            }
            Ok(OrderAcknowledgement {
                venue: order.venue,
                market_type: order.market_type,
                instrument: order.instrument,
                client_order_id: order.client_order_id,
                venue_order_id: "offline-only".into(),
                immediately_filled: order.quantity,
            })
        }
    }
    #[tokio::test]
    async fn demonstrates_pair_still_submits_after_prepare_exceeds_two_second_ttl() {
        let mirror = mirror();
        let metadata = metadata(Decimal::new(1, 2));
        let now = now_ns();
        let deadline = now + 2_000_000_000;
        let first = plan_leg(input(position(0), dec(1), &metadata, now, deadline));
        let mut peer = position(0);
        peer.key.account.account_id = "offline-peer".into();
        let second = plan_leg(input(peer, dec(1), &metadata, now, deadline));
        let port = RecordingExecution {
            deadline,
            stale_submits: AtomicUsize::new(0),
        };
        let report = PositionConvergenceExecutor::new(&mirror)
            .execute_pair(
                ExecutionLeg {
                    decision: first,
                    leverage: None,
                    preparation: &SlowPreparation,
                    execution: &port,
                },
                ExecutionLeg {
                    decision: second,
                    leverage: None,
                    preparation: &SlowPreparation,
                    execution: &port,
                },
            )
            .await;
        assert!(matches!(report.first, LegExecutionResult::Submitted(_)));
        assert!(matches!(report.second, LegExecutionResult::Submitted(_)));
        assert_eq!(port.stale_submits.load(Ordering::SeqCst), 2);
        println!("CONFIRMED: both place calls occurred after the 2-second quote TTL");
    }

    #[test]
    fn arbitern_own_lot_cap_does_not_block_an_executable_small_leg_repair() {
        let settings = HedgingNotionalExecutionSettings {
            min_order_notional: dec(10),
            max_order_notional: dec(20),
            max_position_notional: dec(2000),
        };
        let bbo = PairNotionalBbo {
            long_price: dec(1000),
            long_size: dec(10),
            short_price: dec(1000),
            short_size: dec(10),
        };
        let common_step = common_lot_step(dec(1), Decimal::new(1, 2), dec(1)).unwrap();
        let cap =
            amount_order_size(settings, bbo, common_step, None, false, Decimal::ZERO).unwrap();
        assert_eq!(cap.quantity, Decimal::ZERO);
        let small_metadata = metadata(Decimal::new(1, 2));
        let mut small_position = position(0);
        small_position.quantity = Decimal::new(99, 2);
        let repair = plan_leg(input(small_position, dec(1), &small_metadata, 2, 10));
        let LegPlanDecision::Ready(repair) = repair else {
            panic!("small leg must be executable")
        };
        assert_eq!(repair.order.quantity, Decimal::new(1, 2));
        let own_cap = amount_order_size(
            settings,
            bbo,
            Decimal::new(1, 2),
            None,
            false,
            Decimal::ZERO,
        )
        .unwrap();
        assert_eq!(own_cap.quantity, Decimal::new(1, 2));
        println!(
            "FIXED: own-step cap allows 0.01; shared lot remains only a normal two-leg constraint"
        );
    }

    fn cycle(phase: Option<SpreadThresholdCyclePhase>) -> SpreadThresholdCycleInput {
        SpreadThresholdCycleInput {
            phase,
            max_quantity: dec(2),
            current_long_quantity: dec(1),
            current_short_quantity: dec(1),
            scale: dec(1),
            pair_is_flat: false,
            entry_spread_bps: dec(100),
            exit_spread_bps: dec(30),
            long_best_bid: Decimal::new(999, 1),
            long_best_ask: dec(100),
            short_best_bid: Decimal::new(1005, 1),
            short_best_ask: Decimal::new(1006, 1),
        }
    }
    #[test]
    fn demonstrates_worker_restart_loses_closing_latch_and_reopens_below_entry() {
        let uninterrupted =
            decide_spread_threshold_cycle(cycle(Some(SpreadThresholdCyclePhase::Closing)));
        assert!(
            matches!(uninterrupted, SpreadThresholdCycleDecision::Target { quantity, .. } if quantity.is_zero())
        );
        let restarted = decide_spread_threshold_cycle(cycle(None));
        assert!(
            matches!(restarted, SpreadThresholdCycleDecision::Target { quantity, open_spread_bps, .. }
            if quantity == dec(2) && open_spread_bps < dec(100))
        );
        println!(
            "CONFIRMED: identical positions/quotes target 0 while Closing, but target 2 after restart below entry"
        );
    }

    #[test]
    fn arbitern_zero_opening_capacity_still_allows_the_closing_target() {
        let settings = HedgingNotionalExecutionSettings {
            min_order_notional: dec(10),
            max_order_notional: dec(20),
            max_position_notional: dec(50),
        };
        let bbo = PairNotionalBbo {
            long_price: dec(1000),
            long_size: dec(10),
            short_price: dec(1000),
            short_size: dec(10),
        };
        let max_quantity = amount_position_quantity(settings, bbo, dec(1)).unwrap();
        assert_eq!(max_quantity, Decimal::ZERO);
        let mut input = cycle(Some(SpreadThresholdCyclePhase::Closing));
        input.max_quantity = max_quantity;
        assert!(matches!(
            decide_spread_threshold_cycle(input),
            SpreadThresholdCycleDecision::Target { quantity, .. } if quantity.is_zero()
        ));
        println!(
            "FIXED: zero opening capacity preserves the Closing zero target; per-order limits remain separate"
        );
    }

    fn hedging(id: &str, long_account: &str, short_account: &str, created: i64) -> HedgingRecord {
        let leg = |account: &str| HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "TESTUSDT".into(),
            account_id: account.into(),
        };
        HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: id.into(),
                    long: leg(long_account),
                    short: leg(short_account),
                    scale: dec(1),
                    quantity: dec(10),
                    status: HedgingStatus::Running,
                    strategy: MANUAL_STRATEGY_ID.into(),
                    params: vec![Some(dec(100))],
                    created_at_ns: created,
                },
                display_name: id.into(),
                keyword: "test".into(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings::default(),
        }
    }

    #[tokio::test]
    async fn arbitern_ambiguous_fill_is_not_misattributed_and_still_skips_adl() {
        use std::sync::Arc;
        let database = Arc::new(
            adapter_sqlite::SqlitePersistenceAdapter::open(
                std::env::temp_dir()
                    .join(format!("arbitern-audit-cross-role-{}.sqlite3", now_ns())),
            )
            .unwrap(),
        );
        // Both are accepted: H1 uses B Short, H2 uses B Long (independent hedge-mode ledgers).
        let first = hedging("h1-short-b", "a", "b", 1);
        let second = hedging("h2-long-b", "b", "c", 2);
        database.insert_hedging(first.clone()).await.unwrap();
        database.insert_hedging(second.clone()).await.unwrap();
        let runtime = Arc::new(RuntimeHedgingStore::new());
        runtime.install(first).await;
        runtime.install(second).await;
        let projector = EpisodeProjector::new(
            database.clone(),
            database.clone(),
            Arc::new(PairCatalogStore::new()),
            Arc::new(TickStore::new()),
            runtime.clone(),
        );
        let fill = TradeFill {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "b".into(),
            },
            market_type: MarketType::UsdmFutures,
            instrument: "TESTUSDT".into(),
            fill_id: "offline-adl".into(),
            venue_order_id: "offline-adl-order".into(),
            client_order_id: None,
            signed_quantity: dec(1),
            price: dec(100),
            fee_asset: None,
            fee: None,
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::AutoDeleveraging,
            timestamp_ns: 10,
            source: "offline-fixture".into(),
        };
        // Buy + ADL on this Short position must reduce H1; H2 Long did not trade.
        LedgerService::new(database.clone())
            .persist_account_fact(AccountFact::Fill(fill.clone()), 10)
            .await
            .unwrap();
        assert_eq!(
            projector
                .observe(&AccountFact::Fill(fill), 10)
                .await
                .unwrap(),
            EpisodeObservation::Unmatched
        );
        let episodes = database
            .query_episodes(EpisodeQuery {
                search: String::new(),
                statuses: vec![],
                hedging: None,
                cursor: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert!(episodes.items.is_empty());
        assert_eq!(
            runtime
                .current("h1-short-b")
                .await
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::Running
        );
        println!(
            "FIXED/RETAINED: ambiguous fill creates no Episode; H1 remains Running, matching arbitern's skipped ambiguous ADL"
        );
    }
}
