//! 离线串联卡片策略 Watch、账户事实队列与账本 Port fake。
//!
//! 输入是可控 BBO、模拟 prepare/place 回执和独立到达的账户事实；输出断言订单、Intent、
//! 独立准备、部分成交后等待新信号、AB 顺序与止损行为。测试显式取消并 join 后台任务，不装配交易所连接、
//! 凭据发现、HTTP 服务或真实历史端点；mock ACK 不能替代权威仓位回报。账本和 Episode 通过
//! `TestState` 实现的 Ports 接收事实，不依赖具体存储 Adapter。

use super::*;
use crate::AccountRuntimeSystem;
use crate::test_support::EmptyInstrumentScope;
use crate::{EpisodeProjector, PairCatalogStore};
use arb_domain::{
    AccountBalance, AccountEvent, AccountOrderCause, AccountOrderKey, AccountOrderUpdate,
    BalanceKey, ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LiquidityRole,
    OrderStatus, TradeFill,
};
use arb_ports::{AccountDataError, AccountEventSink, ExecutionHistoryPort, MarketStoreWriter};
use std::{
    future::Future,
    sync::atomic::{AtomicBool, AtomicI64, AtomicU64},
};

const ID: &str = "offline-workflow";

#[derive(Clone, Debug)]
struct Submission {
    order: SubmitOrder,
    fill: TradeFill,
}

struct SimulatedPort {
    account: AccountScope,
    fill_clock_offset_ns: Arc<AtomicI64>,
    instrument_execution_block: AtomicBool,
    reject_prepare: AtomicBool,
    prepare_calls: AtomicU64,
    expected_leverage: Decimal,
    partial_next: AtomicBool,
    submissions: mpsc::UnboundedSender<Submission>,
    history: Mutex<Vec<TradeFill>>,
}

#[async_trait]
impl OrderPreparationPort for SimulatedPort {
    fn instrument_execution_block(&self, _instrument: &str) -> Option<&'static str> {
        self.instrument_execution_block
            .load(Ordering::SeqCst)
            .then_some("fixture instrument blocked")
    }

    async fn prepare_order(
        &self,
        preparation: &arb_domain::PrepareOrder,
    ) -> Result<(), OrderExecutionError> {
        // Both normal opening and independent FillLess repair must retain this leg's preference.
        assert_eq!(preparation.leverage, Some(self.expected_leverage));
        self.prepare_calls.fetch_add(1, Ordering::SeqCst);
        if self.reject_prepare.load(Ordering::SeqCst) {
            return Err(OrderExecutionError::rejected(
                400,
                "fixture",
                "prepare denied",
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl OrderExecutionPort for SimulatedPort {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        let filled = if self.partial_next.swap(false, Ordering::SeqCst) {
            order.quantity / Decimal::from(2)
        } else {
            order.quantity
        };
        let native_id = format!("sim-{}", order.client_order_id);
        let fill = TradeFill {
            account: self.account.clone(),
            market_type: order.market_type,
            instrument: order.instrument.clone(),
            fill_id: native_id.clone(),
            venue_order_id: native_id.clone(),
            client_order_id: Some(order.client_order_id.to_string()),
            signed_quantity: if order.side == OrderSide::Buy {
                filled
            } else {
                -filled
            },
            price: order.limit_price,
            fee_asset: Some("USDT".into()),
            fee: Some(Decimal::new(-1, 2)),
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::Regular,
            timestamp_ns: unix_timestamp_ns().unwrap()
                + self.fill_clock_offset_ns.load(Ordering::SeqCst),
            source: "offline-exchange".into(),
        };
        self.history.lock().await.push(fill.clone());
        self.submissions
            .send(Submission {
                order: order.clone(),
                fill,
            })
            .unwrap();
        Ok(OrderAcknowledgement {
            venue: order.venue,
            market_type: order.market_type,
            instrument: order.instrument,
            venue_order_id: native_id,
            client_order_id: order.client_order_id,
            immediately_filled: filled,
        })
    }
}

#[async_trait]
impl ExecutionHistoryPort for SimulatedPort {
    async fn fetch_fills(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        assert_eq!(query.account, self.account);
        assert!(query.cursor.is_none());
        Ok(ExecutionHistoryPage {
            items: self
                .history
                .lock()
                .await
                .iter()
                .filter(|fill| {
                    fill.market_type == query.market_type
                        && query.instrument.as_deref() == Some(fill.instrument.as_str())
                        && fill.timestamp_ns >= query.window.start_ns
                        && fill.timestamp_ns <= query.window.end_ns
                })
                .cloned()
                .collect(),
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        _: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

struct Workflow {
    long: HedgingLeg,
    short: HedgingLeg,
    runtime: SharedRuntimeHedging,
    ingestor: MarketIngestor,
    markets: Arc<MarketStore>,
    accounts: Arc<AccountMirror>,
    account_system: AccountRuntimeSystem,
    long_port: Arc<SimulatedPort>,
    short_port: Arc<SimulatedPort>,
    submissions: mpsc::UnboundedReceiver<Submission>,
    locks: Arc<PairLockRegistry>,
    repairs: Arc<RepairCoordinator>,
    shutdown: CancellationToken,
    worker: tokio::task::JoinHandle<Result<()>>,
}

impl Workflow {
    #[allow(clippy::too_many_lines)] // One isolated assembly; no production configuration is read.
    async fn start() -> Self {
        let long = leg(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "offline-a");
        let short = leg(
            Venue::Binance,
            MarketType::UsdmFutures,
            "BTCUSDT",
            "offline-b",
        );
        let flow = Self::start_with(
            long,
            short,
            SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            vec![
                Some(Decimal::ONE),
                Some(Decimal::from(100)),
                Some(Decimal::from(30)),
            ],
            HedgingExecutionSettings {
                // Strictly-above block at price 100 and step .001 is exactly 1.
                min_order_notional: Decimal::new(999, 1),
                max_order_notional: Decimal::from(100),
                mode: arb_domain::TradingMode::Boost,
                long_leverage: Some(Decimal::ONE),
                short_leverage: Some(Decimal::TEN),
                notional: Some(HedgingNotionalExecutionSettings {
                    max_position_notional: Decimal::from(105),
                }),
                ..HedgingExecutionSettings::default()
            },
            ["BTC", "BTC"],
        )
        .await;
        // Warm the ordinary block at B midpoint 100. The later 102 quote stays within its 10%
        // refresh interval; downstream lifecycle tests keep a one-unit order / half-unit fill.
        flow.prices(100, 0).await;
        flow.wait_idle().await;
        flow
    }

    // The fixture takes ownership of the complete settings stored in its new record.
    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::large_types_passed_by_value
    )]
    async fn start_with(
        long: HedgingLeg,
        short: HedgingLeg,
        strategy: &'static str,
        params: Vec<Option<Decimal>>,
        execution: HedgingExecutionSettings,
        base_assets: [&str; 2],
    ) -> Self {
        let state = TestState::new();
        let record = HedgingRecord {
            state: StoredHedging {
                hedging: arb_domain::Hedging {
                    id: ID.into(),
                    long: long.clone(),
                    short: short.clone(),
                    scale: Decimal::ONE,
                    quantity: Decimal::ZERO,
                    status: HedgingStatus::Running,
                    strategy: strategy.into(),
                    params,
                    position_ladder: None,
                    created_at_ns: 1,
                },
                display_name: "离线流程".into(),
                keyword: "offline".into(),
                written_notional: None,
            },
            execution,
        };
        state.control.insert_hedging(record.clone()).await.unwrap();
        let runtime_store = Arc::new(RuntimeHedgingStore::new());
        let runtime = Arc::new(RuntimeHedgingState {
            record: runtime_store.install(record).await,
            ratio_ranges: Mutex::new((None, None)),
            card: runtime_store.card(ID).await,
            observation: Mutex::new(None),
        });
        runtime.card.lock().await.started_at_ns = None;
        let pair_ids = HashSet::from([hedging_pair_id(&long), hedging_pair_id(&short)]);
        let ticks = Arc::new(TickStore::new());
        ticks.reset(pair_ids.clone()).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(pair_ids).await;
        let markets = Arc::new(MarketStore::new());
        markets
            .reset(HashSet::from([hedging_pair(&long), hedging_pair(&short)]))
            .await;
        let catalog = Arc::new(PairCatalogStore::new());
        for (leg, base_asset) in [(&long, base_assets[0]), (&short, base_assets[1])] {
            markets.apply(workflow_metadata(leg, base_asset)).await;
            catalog
                .seed([PairCatalogEntry::new(
                    leg.venue,
                    leg.market_type,
                    &leg.instrument,
                    base_asset,
                    "USDT",
                )])
                .await;
        }
        let shutdown = CancellationToken::new();
        let exchange_events = Arc::new(ExchangeEventHub::new());
        let projector = Arc::new(EpisodeProjector::new(
            state.control.clone(),
            state.clone(),
            catalog.clone(),
            ticks.clone(),
            runtime_store.clone(),
        ));
        // Start the real fact consumer, but never register real accounts with its manager.
        let account_system = AccountRuntimeSystem::start(
            Arc::new(EmptyInstrumentScope),
            state.clone(),
            projector,
            exchange_events.clone(),
            shutdown.clone(),
        );
        let accounts = account_system.mirror();
        let (sender, submissions) = mpsc::unbounded_channel();
        let fill_clock_offset_ns = Arc::new(AtomicI64::new(0));
        let expected_long_leverage = execution.long_leverage.unwrap_or(Decimal::ONE);
        let expected_short_leverage = execution.short_leverage.unwrap_or(Decimal::TEN);
        let execution = Arc::new(AccountExecutionRegistry::default());
        let mut ports = Vec::new();
        for (leg, side) in [(&long, PositionSide::Long), (&short, PositionSide::Short)] {
            let seed_side =
                if PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot {
                    PositionSide::OneWay
                } else {
                    side
                };
            let seed = position(leg, seed_side);
            let account = seed.key.account.clone();
            accounts.apply_position_frame(seed).await;
            accounts
                .apply_balance_frame(AccountBalance {
                    key: BalanceKey {
                        account: account.clone(),
                        market_type: leg.market_type,
                        asset: "USDT".into(),
                    },
                    total: Decimal::from(1000),
                    available: Decimal::from(1000),
                    source_version: Some(1),
                    observed_at_ns: unix_timestamp_ns().unwrap(),
                    source: "offline-wallet".into(),
                })
                .await;
            let port = Arc::new(SimulatedPort {
                account: account.clone(),
                fill_clock_offset_ns: fill_clock_offset_ns.clone(),
                instrument_execution_block: AtomicBool::new(false),
                reject_prepare: AtomicBool::new(false),
                prepare_calls: AtomicU64::new(0),
                expected_leverage: if side == PositionSide::Long {
                    expected_long_leverage
                } else {
                    expected_short_leverage
                },
                partial_next: AtomicBool::new(false),
                submissions: sender.clone(),
                history: Mutex::new(Vec::new()),
            });
            execution
                .register(
                    account,
                    leg.market_type,
                    AccountExecutionPorts {
                        order_latency: Arc::default(),
                        preparation: port.clone(),
                        execution: port.clone(),
                        recovery: None,
                        supervisor: None,
                        history: Some(port.clone()),
                        health: None,
                        managed_instruments: Some(Arc::new(HashSet::from([leg
                            .instrument
                            .clone()]))),
                        opening_balance_policy: OpeningBalancePolicy::CashAvailable,
                    },
                )
                .await;
            ports.push(port);
        }
        let short_port = ports.pop().unwrap();
        let long_port = ports.pop().unwrap();
        let locks = Arc::new(PairLockRegistry::new());
        let trade_logs = test_trade_logs();
        let repairs = Arc::new(RepairCoordinator::new(
            ticks.clone(),
            markets.clone(),
            accounts.clone(),
            execution.clone(),
            locks.clone(),
            runtime_store.clone(),
            trade_logs.clone(),
            shutdown.clone(),
        ));
        repairs.start().await;
        let strategy = HedgingStrategyWorker {
            runtime_hedgings: runtime_store.clone(),
            runtime_settings: Arc::default(),
            id: ID.into(),
            runtime_state: runtime.clone(),
            ticks: ticks.clone(),
            markets: markets.clone(),
            accounts: accounts.clone(),
            changes: changes.clone(),
            execution: execution.clone(),
            exchange_events,
            locks: locks.clone(),
            trade_logs,
            fx: Arc::default(),
        };
        let worker = tokio::spawn(strategy.run(shutdown.clone()));
        Self {
            long,
            short,
            runtime,
            ingestor: MarketIngestor::new(ticks.clone(), changes),
            markets,
            accounts,
            account_system,
            long_port,
            short_port,
            submissions,
            locks,
            repairs,
            shutdown,
            worker,
        }
    }

    async fn prices(&self, short_price: i64, age_ns: i64) {
        let time = unix_timestamp_ns().unwrap() - age_ns;
        self.ingestor
            .handle(bbo_frame(&self.long, 100, time))
            .await
            .unwrap();
        self.ingestor
            .handle(bbo_frame(&self.short, short_price, time))
            .await
            .unwrap();
    }

    async fn no_orders(&mut self) {
        assert!(
            tokio::time::timeout(Duration::from_millis(180), self.submissions.recv())
                .await
                .is_err(),
            "unexpected order during a blocked/idle workflow phase"
        );
    }

    async fn next_order(&mut self) -> Submission {
        tokio::time::timeout(Duration::from_secs(3), self.submissions.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn pair_orders(&mut self, closing: bool) -> [Submission; 2] {
        self.pair_orders_with_quantities(closing, [Decimal::ONE, Decimal::ONE])
            .await
    }

    async fn pair_orders_with_quantities(
        &mut self,
        closing: bool,
        quantities: [Decimal; 2],
    ) -> [Submission; 2] {
        let mut orders = [self.next_order().await, self.next_order().await];
        orders.sort_by_key(|order| {
            order.order.venue != self.long.venue || order.order.instrument != self.long.instrument
        });
        assert_eq!(orders[0].order.venue, self.long.venue);
        assert_eq!(orders[1].order.venue, self.short.venue);
        assert_eq!(
            orders[0].order.side,
            if closing {
                OrderSide::Sell
            } else {
                OrderSide::Buy
            }
        );
        assert_eq!(
            orders[1].order.side,
            if closing {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            }
        );
        for (order, quantity) in orders.iter().zip(quantities) {
            assert_eq!(order.order.quantity, quantity);
            assert_eq!(
                order.order.reduce_only,
                closing
                    && PairMarketKind::from_market_type(order.order.market_type)
                        != PairMarketKind::Spot
            );
        }
        orders
    }

    async fn authority(&self, long: Decimal, short: Decimal, version: u64) {
        for (leg, side, quantity) in [
            (&self.long, PositionSide::Long, long),
            (&self.short, PositionSide::Short, short),
        ] {
            let spot = PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot;
            let mut value = position(leg, if spot { PositionSide::OneWay } else { side });
            if spot {
                self.accounts
                    .apply_balance_frame(AccountBalance {
                        key: BalanceKey {
                            account: value.key.account.clone(),
                            market_type: leg.market_type,
                            asset: "BTC".into(),
                        },
                        total: quantity,
                        available: quantity,
                        source_version: Some(version),
                        observed_at_ns: unix_timestamp_ns().unwrap(),
                        source: "offline-spot-wallet".into(),
                    })
                    .await;
            }
            value.quantity = quantity;
            value.source_version = Some(version);
            value.observed_at_ns = unix_timestamp_ns().unwrap();
            self.accounts
                .apply_account_event(AccountEvent::Position(value))
                .await
                .unwrap();
        }
    }

    async fn publish_fills(&self, orders: &[Submission]) {
        for order in orders {
            // Filled quantity in an ACK is not enough to terminate a partial IOC; publish its
            // independent terminal order event before the separate position authority arrives.
            self.accounts
                .apply_account_event(AccountEvent::Order(AccountOrderUpdate {
                    key: AccountOrderKey {
                        account: order.fill.account.clone(),
                        market_type: order.order.market_type,
                        instrument: order.order.instrument.clone(),
                        venue_order_id: order.fill.venue_order_id.clone(),
                    },
                    client_order_id: Some(order.order.client_order_id.to_string()),
                    side: order.order.side,
                    position_side: order.order.position_side,
                    status: if order.fill.signed_quantity.abs() < order.order.quantity {
                        OrderStatus::Cancelled
                    } else {
                        OrderStatus::Filled
                    },
                    requested_quantity: order.order.quantity,
                    filled_quantity: order.fill.signed_quantity.abs(),
                    average_fill_price: Some(order.fill.price),
                    cause: AccountOrderCause::Regular,
                    reason: None,
                    source_version: None,
                    observed_at_ns: order.fill.timestamp_ns,
                    source: "offline-exchange".into(),
                }))
                .await
                .unwrap();
            self.accounts
                .apply_account_event(AccountEvent::Fill(order.fill.clone()))
                .await
                .unwrap();
        }
    }

    async fn wait_unlocked(&self) {
        wait_until(|| async {
            self.repairs.job_count().await == 0
                && !self.locks.is_held(&pair_leg_lock_key(&self.long)).await
                && !self.locks.is_held(&pair_leg_lock_key(&self.short)).await
        })
        .await;
    }

    async fn wait_idle(&self) {
        wait_until(|| async {
            matches!(
                *self.runtime.observation.lock().await,
                Some(HedgingTickObservation::BatchIdle {
                    reason: "no-current-signal"
                })
            )
        })
        .await;
    }
}

async fn wait_until<F, Fut>(mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    tokio::time::timeout(Duration::from_secs(3), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("workflow condition did not become true");
}

fn workflow_metadata(leg: &HedgingLeg, base_asset: &str) -> ReferenceData {
    ReferenceData::Instrument(Box::new(InstrumentMetadata {
        pair: hedging_pair(leg),
        venue: leg.venue,
        market_type: leg.market_type,
        instrument: leg.instrument.clone(),
        base_asset: base_asset.into(),
        quote_asset: "USDT".into(),
        settle_asset: Some("USDT".into()),
        instrument_kind: if PairMarketKind::from_market_type(leg.market_type)
            == PairMarketKind::Spot
        {
            InstrumentKind::Spot
        } else {
            InstrumentKind::Perpetual
        },
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(Decimal::ONE),
        quantity_step: Some(Decimal::new(1, 3)),
        min_quantity: Some(Decimal::new(1, 3)),
        max_market_quantity: None,
        min_notional: Some(Decimal::from(5_u32)),
        status: "TRADING".into(),
        trading_status: arb_domain::InstrumentTradingStatus::Trading,
        risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
        maintenance_margin_tiers: None,
        time: 1,
        timeliness: 0,
        source: "test".into(),
    }))
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn futures_ratio_price_move_is_idle_and_partial_close_does_not_auto_repair() {
    async fn quotes(flow: &Workflow, long_bid: i64, long_ask: i64) {
        let now = unix_timestamp_ns().unwrap();
        for (leg, bid, ask) in [
            (&flow.long, long_bid, long_ask),
            (&flow.short, 133_986, 133_987),
        ] {
            flow.ingestor
                .handle(
                    MarketFrame::new(
                        hedging_pair_id(leg),
                        None,
                        now,
                        0,
                        [
                            (TickType::BidPrice, Decimal::new(bid, 2)),
                            (TickType::AskPrice, Decimal::new(ask, 2)),
                            (TickType::BidSize, Decimal::ONE),
                            (TickType::AskSize, Decimal::ONE),
                        ],
                    )
                    .unwrap(),
                )
                .await
                .unwrap();
        }
    }

    for (budget, partial_close) in [(15, false), (30, true)] {
        let mut flow = Workflow::start_with(
            leg(
                Venue::Binance,
                MarketType::UsdmFutures,
                "SKHYUSDT",
                "round-a",
            ),
            leg(
                Venue::Binance,
                MarketType::UsdmFutures,
                "SKHYNIXUSDT",
                "round-b",
            ),
            FUTURES_RATIO_STRATEGY_ID,
            FuturesRatioConfig {
                entry_ratio: Decimal::from_str_exact("0.13952095808383233").unwrap(),
                exit_ratio: Decimal::from_str_exact("0.14024024024").unwrap(),
                position_value_ratio: Decimal::ONE,
                regression_ratio: Some(Decimal::new(1, 1)),
            }
            .params(Decimal::from(budget)),
            HedgingExecutionSettings {
                mode: arb_domain::TradingMode::Boost,
                long_leverage: Some(Decimal::TWO),
                short_leverage: Some(Decimal::TWO),
                long_slippage_ticks: 0,
                short_slippage_ticks: 0,
                notional: Some(HedgingNotionalExecutionSettings {
                    max_position_notional: Decimal::from(budget),
                }),
                ..HedgingExecutionSettings::default()
            },
            ["SKHY", "SKHYNIX"],
        )
        .await;
        let _cancel_on_failure = flow.shutdown.clone().drop_guard();
        flow.short_port.partial_next.store(false, Ordering::SeqCst);
        for (leg, base) in [(&flow.long, "SKHY"), (&flow.short, "SKHYNIX")] {
            let ReferenceData::Instrument(mut metadata) = workflow_metadata(leg, base) else {
                unreachable!();
            };
            metadata.price_tick = Some(Decimal::new(1, 2));
            metadata.quantity_step = Some(Decimal::new(1, 2));
            metadata.min_quantity = Some(Decimal::new(1, 2));
            flow.markets
                .apply(ReferenceData::Instrument(metadata))
                .await;
        }
        // Refresh each side from its own minimum block; the position budget does not
        // multiply the first executable batch.
        let quantities = [Decimal::new(7, 2), Decimal::new(1, 2)];
        quotes(&flow, 18_691, 18_692).await;
        let opening = flow.pair_orders_with_quantities(false, quantities).await;
        flow.publish_fills(&opening).await;
        flow.authority(quantities[0], quantities[1], 2).await;
        flow.wait_unlocked().await;
        for _ in 0..3 {
            // 187.50/187.51 is between the entry and exit ratios: a price move alone must
            // disappear the opening signal instead of creating a reverse batch.
            quotes(&flow, 18_750, 18_751).await;
            flow.no_orders().await;
        }
        assert_eq!(
            flow.runtime.record.read().await.state.hedging.quantity,
            quantities[0]
        );

        // Both normal close submissions must arrive before we deliver any closing account facts.
        // Partial closes do not create an autonomous fill task.
        flow.short_port
            .partial_next
            .store(partial_close, Ordering::SeqCst);
        quotes(&flow, 18_800, 18_801).await;
        let closing = flow.pair_orders_with_quantities(true, quantities).await;
        assert_eq!(
            flow.runtime.record.read().await.state.hedging.quantity,
            Decimal::ZERO
        );
        flow.publish_fills(&closing).await;
        let short_remaining = if partial_close {
            quantities[1] / Decimal::TWO
        } else {
            Decimal::ZERO
        };
        flow.authority(Decimal::ZERO, short_remaining, 3).await;
        if partial_close {
            // No follow-up order is allowed without another market signal.
            flow.wait_unlocked().await;
        }
        flow.wait_unlocked().await;
        flow.no_orders().await;
        flow.shutdown.cancel();
        flow.worker.await.unwrap().unwrap();
        flow.repairs.join().await;
        flow.account_system.join().await.unwrap();
    }
}

impl Workflow {
    async fn finish(self) {
        self.shutdown.cancel();
        self.worker.await.unwrap().unwrap();
        self.repairs.join().await;
        self.account_system.join().await.unwrap();
    }
}

#[tokio::test]
async fn invalid_rules_block_the_signal_until_valid_metadata_returns() {
    let mut flow = Workflow::start().await;
    let _guard = flow.shutdown.clone().drop_guard();
    flow.markets
        .reject_instrument_metadata(
            flow.long.venue,
            flow.long.market_type,
            &flow.long.instrument,
            arb_domain::data_anomaly::DataParseError::missing("ctVal"),
        )
        .await;
    flow.prices(102, 0).await;
    flow.no_orders().await;
    assert_eq!(flow.long_port.prepare_calls.load(Ordering::SeqCst), 0);
    assert_eq!(flow.short_port.prepare_calls.load(Ordering::SeqCst), 0);

    flow.markets
        .apply(workflow_metadata(&flow.long, "BTC"))
        .await;
    flow.prices(102, 0).await;
    let _ = flow.pair_orders(false).await;
    flow.finish().await;
}

#[tokio::test]
async fn prepare_failure_stops_the_card_without_submitting_the_peer() {
    let mut flow = Workflow::start().await;
    let _guard = flow.shutdown.clone().drop_guard();
    flow.long_port.reject_prepare.store(true, Ordering::SeqCst);
    flow.prices(102, 0).await;
    flow.wait_unlocked().await;
    flow.no_orders().await;
    assert_eq!(flow.long_port.prepare_calls.load(Ordering::SeqCst), 1);
    assert_eq!(flow.short_port.prepare_calls.load(Ordering::SeqCst), 1);
    flow.finish().await;
}

#[tokio::test]
async fn partial_opening_fill_is_completed_at_market() {
    let mut flow = Workflow::start().await;
    let _guard = flow.shutdown.clone().drop_guard();
    flow.short_port.partial_next.store(true, Ordering::SeqCst);
    flow.prices(102, 0).await;
    let opening = flow.pair_orders(false).await;
    flow.publish_fills(&opening).await;
    flow.authority(Decimal::ONE, Decimal::new(5, 1), 2).await;
    // No new price arrives; the fallback poll sees the short leg is half missing.
    let missing = flow.next_order().await;
    assert_eq!(missing.order.venue, flow.short.venue);
    assert_eq!(missing.order.side, OrderSide::Sell);
    assert_eq!(missing.order.quantity, Decimal::new(5, 1));
    assert_eq!(missing.order.order_type, arb_domain::OrderType::Market);
    flow.publish_fills(&[missing]).await;
    flow.authority(Decimal::ONE, Decimal::ONE, 3).await;
    flow.wait_unlocked().await;
    flow.prices(101, 0).await;
    flow.no_orders().await;
    flow.prices(99, 0).await;
    let closing = flow.pair_orders(true).await;
    flow.publish_fills(&closing).await;
    flow.authority(Decimal::ZERO, Decimal::ZERO, 4).await;
    flow.wait_unlocked().await;
    flow.no_orders().await;
    flow.finish().await;
}

#[tokio::test]
async fn partial_opening_fill_is_completed_after_the_entry_line_is_lost() {
    let mut flow = Workflow::start().await;
    let _guard = flow.shutdown.clone().drop_guard();
    flow.short_port.partial_next.store(true, Ordering::SeqCst);
    flow.prices(102, 0).await;
    let opening = flow.pair_orders(false).await;
    // Neither an entry nor an exit at this price; both orders are still unknown.
    flow.prices(101, 0).await;
    flow.no_orders().await;
    flow.publish_fills(&opening).await;
    flow.authority(Decimal::ONE, Decimal::new(5, 1), 2).await;
    let missing = flow.next_order().await;
    assert_eq!(missing.order.venue, flow.short.venue);
    assert_eq!(missing.order.side, OrderSide::Sell);
    assert_eq!(missing.order.quantity, Decimal::new(5, 1));
    flow.publish_fills(&[missing]).await;
    flow.authority(Decimal::ONE, Decimal::ONE, 3).await;
    flow.wait_unlocked().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    flow.no_orders().await;
    flow.finish().await;
}

#[tokio::test]
async fn stop_loss_overrides_disable_close_and_latches_disable_open() {
    let mut flow = Workflow::start().await;
    let _guard = flow.shutdown.clone().drop_guard();
    flow.prices(102, 0).await;
    let opening = flow.pair_orders(false).await;
    flow.publish_fills(&opening).await;
    flow.authority(Decimal::ONE, Decimal::ONE, 2).await;
    flow.wait_unlocked().await;
    {
        let mut record = flow.runtime.record.write().await;
        record.execution.disable_close = true;
        record.execution.stop_loss = Some(Decimal::from(250));
    }
    flow.prices(104, 0).await;
    let closing = flow.pair_orders(true).await;
    flow.publish_fills(&closing).await;
    flow.authority(Decimal::ZERO, Decimal::ZERO, 3).await;
    flow.wait_unlocked().await;
    assert!(flow.runtime.card.lock().await.disable_open);
    flow.prices(102, 0).await;
    flow.no_orders().await;
    flow.finish().await;
}

#[tokio::test]
async fn stop_loss_keeps_closing_after_the_spread_recovers() {
    let mut flow = Workflow::start().await;
    let _guard = flow.shutdown.clone().drop_guard();
    flow.prices(102, 0).await;
    let opening = flow.pair_orders(false).await;
    flow.publish_fills(&opening).await;
    flow.authority(Decimal::ONE, Decimal::ONE, 2).await;
    flow.wait_unlocked().await;
    flow.runtime.record.write().await.execution.stop_loss = Some(Decimal::from(250));
    // The crossing batch only half fills, then the spread falls back under the stop line.
    flow.long_port.partial_next.store(true, Ordering::SeqCst);
    flow.short_port.partial_next.store(true, Ordering::SeqCst);
    flow.prices(104, 0).await;
    let first = flow.pair_orders(true).await;
    flow.publish_fills(&first).await;
    let half = Decimal::new(5, 1);
    flow.authority(half, half, 3).await;
    flow.wait_unlocked().await;
    {
        let card = flow.runtime.card.lock().await;
        assert!(card.disable_open && card.stop_loss_closing);
        assert!(card.stop_loss_at_ms.is_some());
    }
    flow.prices(102, 0).await;
    let rest = flow.pair_orders_with_quantities(true, [half; 2]).await;
    flow.publish_fills(&rest).await;
    flow.authority(Decimal::ZERO, Decimal::ZERO, 4).await;
    flow.wait_unlocked().await;
    flow.prices(102, 0).await;
    flow.no_orders().await;
    let card = flow.runtime.card.lock().await;
    assert!(card.disable_open && !card.stop_loss_closing);
    drop(card);
    flow.finish().await;
}

#[tokio::test]
async fn ab_second_leg_follows_the_ledger_whether_or_not_the_signal_holds() {
    for signal_holds in [true, false] {
        let mut flow = Workflow::start_with(
            leg(Venue::Okx, MarketType::Spot, "BTC-USDT", "ab-a"),
            leg(Venue::Binance, MarketType::UsdmFutures, "BTCUSDT", "ab-b"),
            SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            vec![
                Some(Decimal::ONE),
                Some(Decimal::from(100)),
                Some(Decimal::from(30)),
            ],
            HedgingExecutionSettings {
                ab_first: Some(arb_domain::EpisodeLeg::Long),
                min_order_notional: Decimal::new(999, 1),
                max_order_notional: Decimal::from(100),
                mode: arb_domain::TradingMode::Boost,
                long_leverage: Some(Decimal::ONE),
                short_leverage: Some(Decimal::TEN),
                notional: Some(HedgingNotionalExecutionSettings {
                    max_position_notional: Decimal::from(105),
                }),
                ..HedgingExecutionSettings::default()
            },
            ["BTC", "BTC"],
        )
        .await;
        let _guard = flow.shutdown.clone().drop_guard();
        flow.prices(100, 0).await;
        flow.wait_idle().await;
        flow.prices(102, 0).await;
        let first = flow.next_order().await;
        assert_eq!(first.order.venue, flow.long.venue);
        if !signal_holds {
            flow.prices(100, 0).await;
        }
        // A complete ACK already settles the first leg; no later push is required.
        let quantity = first.order.quantity;
        flow.publish_fills(&[first]).await;
        flow.authority(quantity, Decimal::ZERO, 2).await;
        let next = flow.next_order().await;
        assert_eq!(next.order.quantity, quantity);
        assert_eq!(next.order.side, OrderSide::Sell);
        assert_eq!(next.order.venue, flow.short.venue);
        assert_eq!(next.order.order_type, arb_domain::OrderType::Market);
        flow.wait_unlocked().await;
        flow.finish().await;
    }
}
