//! 纸面延迟夹具从合成行情经过真实策略 Worker 到模拟提交。
//! 夹具仅供测试和显式启用的基准使用，生产行情与交易装配由应用负责。

use super::{
    AccountExecutionPorts, AccountExecutionRegistry, AccountMirror, AccountPosition, Arc,
    CancellationToken, Decimal, ExchangeEventHub, HedgingLeg, HedgingStatus, HedgingStrategyWorker,
    MarketChangeHub, MarketStore, Mutex, OpeningBalancePolicy, PairLockRegistry, PositionSide,
    Result, RuntimeHedgingStore, SharedRuntimeHedging, TickStore, TradeTraceLog, WorkerBackoff,
    hedging_pair, hedging_pair_id, unix_timestamp_ns, validate_runtime_strategy,
};
use crate::MarketIngestor;
use crate::card_state::RuntimeHedgingState;
use arb_domain::{
    AccountScope, HedgingExecutionSettings, HedgingRecord, InstrumentKind, InstrumentMetadata,
    MarketFrame, MarketType, OrderAcknowledgement, OrderSide, PositionKey, ReferenceData,
    RiskLimitSource, SPREAD_THRESHOLD_POSITION_STRATEGY_ID, StoredHedging, SubmitOrder, TickType,
    Venue,
};
use arb_ports::{OrderExecutionError, OrderExecutionPort, OrderPreparationPort};
use async_trait::async_trait;
use std::{
    collections::HashSet,
    future::Future,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tokio::sync::{RwLock, mpsc};

#[cfg(feature = "paper-bench")]
pub use latency_benchmark::benchmark_latency_with_reader;
#[path = "latency_benchmark.rs"]
mod latency_benchmark;

pub(super) fn test_trade_logs() -> Arc<TradeTraceLog> {
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    drop(receiver);
    Arc::new(TradeTraceLog::new(crate::OperatorLogEmitter::new(
        sender,
        Arc::default(),
    )))
}
pub(super) fn paper_runtime_state(record: HedgingRecord) -> SharedRuntimeHedging {
    validate_runtime_strategy(&record).unwrap();
    Arc::new(RuntimeHedgingState {
        record: Arc::new(RwLock::new(record)),
        spread_cycle_phase: Mutex::new(None),
        ratio_ranges: Mutex::new((None, None)),
        card: Arc::default(),
        observation: Mutex::new(None),
    })
}

pub(super) fn leg(
    venue: Venue,
    market_type: MarketType,
    instrument: &str,
    account_id: &str,
) -> HedgingLeg {
    HedgingLeg {
        venue,
        market_type,
        instrument: instrument.into(),
        account_id: account_id.into(),
    }
}

pub(super) fn metadata(leg: &HedgingLeg) -> ReferenceData {
    ReferenceData::Instrument(Box::new(InstrumentMetadata {
        pair: hedging_pair(leg),
        venue: leg.venue,
        market_type: leg.market_type,
        instrument: leg.instrument.clone(),
        base_asset: "BTC".into(),
        quote_asset: "USDT".into(),
        settle_asset: Some("USDT".into()),
        instrument_kind: InstrumentKind::Perpetual,
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(Decimal::new(1, 1)),
        quantity_step: Some(Decimal::new(1, 3)),
        min_quantity: Some(Decimal::new(1, 3)),
        max_market_quantity: None,
        min_notional: Some(Decimal::from(5_u32)),
        status: "TRADING".into(),
        trading_status: arb_domain::InstrumentTradingStatus::Trading,
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
        time: 1,
        timeliness: 0,
        source: "test".into(),
    }))
}

pub(super) fn frame(leg: &HedgingLeg, price: i64, time_ns: i64) -> MarketFrame {
    MarketFrame::new(
        hedging_pair_id(leg),
        None,
        time_ns,
        0,
        [(TickType::LastPrice, Decimal::from(price))],
    )
    .unwrap()
}

pub(super) fn bbo_frame(leg: &HedgingLeg, price: i64, time_ns: i64) -> MarketFrame {
    MarketFrame::new(
        hedging_pair_id(leg),
        None,
        time_ns,
        0,
        [
            (TickType::BidPrice, Decimal::new(price * 10 - 1, 1)),
            (TickType::BidSize, Decimal::from(100_u32)),
            (TickType::AskPrice, Decimal::new(price * 10 + 1, 1)),
            (TickType::AskSize, Decimal::from(100_u32)),
        ],
    )
    .unwrap()
}

pub(super) fn position(leg: &HedgingLeg, side: PositionSide) -> AccountPosition {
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
            side,
        },
        quantity: Decimal::ZERO,
        entry_price: None,
        liquidation_price: None,
        leverage: None,
        source_version: Some(1),
        observed_at_ns: 1,
        source: "test".into(),
    }
}

#[derive(Debug)]
pub(super) struct PaperSubmission {
    pub(super) label: &'static str,
    observed_at: Instant,
    pub(super) order: SubmitOrder,
}

pub(super) struct PaperExecutionPort {
    pub(super) label: &'static str,
    pub(super) submissions: mpsc::UnboundedSender<PaperSubmission>,
}

#[async_trait]
impl OrderPreparationPort for PaperExecutionPort {
    async fn prepare_order(
        &self,
        _preparation: &arb_domain::PrepareOrder,
    ) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderExecutionPort for PaperExecutionPort {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        let _ = self.submissions.send(PaperSubmission {
            label: self.label,
            observed_at: Instant::now(),
            order: order.clone(),
        });
        Ok(OrderAcknowledgement {
            venue: order.venue,
            market_type: order.market_type,
            instrument: order.instrument,
            venue_order_id: format!("paper-{}", self.label),
            client_order_id: order.client_order_id,
            immediately_filled: Decimal::ZERO,
        })
    }
}

pub(super) struct PaperMarket {
    ticks: Arc<TickStore>,
    changes: Arc<MarketChangeHub>,
    sender: mpsc::Sender<MarketFrame>,
    queue_full: AtomicU64,
}

impl PaperMarket {
    async fn send(&self, frame: MarketFrame) {
        match self.sender.try_send(frame) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(frame)) => {
                self.queue_full.fetch_add(1, Ordering::Relaxed);
                self.sender.send(frame).await.unwrap();
            }
            Err(mpsc::error::TrySendError::Closed(_)) => panic!("paper consumer closed"),
        }
    }
}

#[allow(clippy::too_many_lines)]
pub(super) async fn run_tick_to_trade_paper_sample<F>(
    make_state: impl FnOnce(HedgingRecord) -> F,
    sample: usize,
    instruments: (&str, &str),
    market: Option<&PaperMarket>,
    events: Option<&crate::core_events::EventPublisher>,
) -> (Duration, Duration)
where
    F: Future<Output = SharedRuntimeHedging>,
{
    let long = leg(Venue::Okx, MarketType::Swap, instruments.0, "paper-okx");
    let short = leg(
        Venue::Binance,
        MarketType::UsdmFutures,
        instruments.1,
        "paper-binance",
    );
    let hedging_id = format!("paper-tick-to-trade-{sample}");
    let record = HedgingRecord {
        state: StoredHedging {
            hedging: arb_domain::Hedging {
                id: hedging_id.clone(),
                long: long.clone(),
                short: short.clone(),
                scale: Decimal::ONE,
                quantity: Decimal::ZERO,
                status: HedgingStatus::Running,
                strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                params: vec![
                    Some(Decimal::from(100_u32)),
                    Some(Decimal::from(-1000)),
                    Some(Decimal::from(-2000)),
                ],
                position_ladder: None,
                created_at_ns: i64::try_from(sample + 1).unwrap(),
            },
            display_name: hedging_id.clone(),
            keyword: hedging_id.clone(),
            written_notional: None,
        },
        execution: HedgingExecutionSettings {
            mode: arb_domain::TradingMode::Boost,
            notional: Some(arb_domain::HedgingNotionalExecutionSettings {
                max_position_notional: Decimal::from(100),
            }),
            ..HedgingExecutionSettings::default()
        },
    };
    let runtime_state = make_state(record).await;

    let (ticks, changes) = if let Some(market) = market {
        (market.ticks.clone(), market.changes.clone())
    } else {
        let pair_ids = HashSet::from([hedging_pair_id(&long), hedging_pair_id(&short)]);
        let ticks = Arc::new(TickStore::new());
        ticks.reset(pair_ids.clone()).await;
        let changes = Arc::new(MarketChangeHub::new());
        changes.reset(pair_ids).await;
        (ticks, changes)
    };
    let markets = Arc::new(MarketStore::new());
    markets
        .reset(HashSet::from([hedging_pair(&long), hedging_pair(&short)]))
        .await;
    markets.apply(metadata(&long)).await;
    markets.apply(metadata(&short)).await;

    let (fact_sender, _fact_receiver) = mpsc::channel(8);
    let accounts = Arc::new(AccountMirror::new(fact_sender));
    accounts
        .apply_position_frame(position(&long, PositionSide::Long))
        .await;
    accounts
        .apply_position_frame(position(&short, PositionSide::Short))
        .await;

    let (submission_sender, mut submission_receiver) = mpsc::unbounded_channel();
    let long_port = Arc::new(PaperExecutionPort {
        label: "long",
        submissions: submission_sender.clone(),
    });
    let short_port = Arc::new(PaperExecutionPort {
        label: "short",
        submissions: submission_sender,
    });
    let execution = Arc::new(AccountExecutionRegistry::default());
    let measured = |port: Arc<dyn OrderExecutionPort>| {
        let latest = Arc::default();
        (
            crate::account_execution_registry::MeasuredOrderExecution::wrap(
                port,
                Arc::clone(&latest),
            ),
            latest,
        )
    };
    let (long_execution, long_latency) = measured(long_port.clone());
    let (short_execution, short_latency) = measured(short_port.clone());
    execution
        .register(
            AccountScope {
                venue: long.venue,
                account_id: long.account_id.clone(),
            },
            long.market_type,
            AccountExecutionPorts {
                order_latency: long_latency,
                preparation: long_port,
                execution: long_execution,
                recovery: None,
                supervisor: None,
                history: None,
                health: None,
                managed_instruments: None,
                opening_balance_policy: OpeningBalancePolicy::ExchangeMargin,
            },
        )
        .await;
    execution
        .register(
            AccountScope {
                venue: short.venue,
                account_id: short.account_id.clone(),
            },
            short.market_type,
            AccountExecutionPorts {
                order_latency: short_latency,
                preparation: short_port,
                execution: short_execution,
                recovery: None,
                supervisor: None,
                history: None,
                health: None,
                managed_instruments: None,
                opening_balance_policy: OpeningBalancePolicy::ExchangeMargin,
            },
        )
        .await;

    let locks = Arc::new(PairLockRegistry::new());
    let shutdown = CancellationToken::new();
    let runtime_hedgings = Arc::new(RuntimeHedgingStore::new());
    if let Some(events) = events {
        runtime_hedgings.install_event_publisher(events.clone());
    }
    let worker = HedgingStrategyWorker {
        runtime_hedgings,
        runtime_settings: Arc::default(),
        id: hedging_id.clone(),
        runtime_state,
        ticks: Arc::clone(&ticks),
        markets,
        accounts,
        changes: Arc::clone(&changes),
        execution,
        exchange_events: Arc::new(ExchangeEventHub::new()),
        locks,
        trade_logs: test_trade_logs(),
        fx: Arc::default(),
    };
    let ingestor = MarketIngestor::new(ticks, changes);
    let now_ns = unix_timestamp_ns().unwrap();
    let prime = [
        frame(&long, 100, now_ns),
        bbo_frame(&long, 100, now_ns),
        frame(&short, 100, now_ns),
    ];
    if let Some(market) = market {
        let short_pair = hedging_pair_id(&short);
        let mut primed = market.changes.subscribe(short_pair).await.unwrap();
        let before = primed.borrow_and_update().frame_version();
        for frame in prime {
            market.send(frame).await;
        }
        // Invalidate last round's short BBO before startup evaluation by updating one field.
        let incomplete = MarketFrame::new(
            short_pair,
            None,
            now_ns,
            0,
            [(TickType::BidPrice, Decimal::from(100))],
        )
        .unwrap();
        market.send(incomplete).await;
        tokio::time::timeout(
            Duration::from_secs(2),
            primed.wait_for(|update| update.frame_version() == before + 2),
        )
        .await
        .unwrap()
        .unwrap();
    } else {
        for frame in prime {
            ingestor.handle(frame).await.unwrap();
        }
    }
    let (ready, watch_ready) = tokio::sync::oneshot::channel();
    let worker_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        worker
            .run_session(&worker_shutdown, &mut WorkerBackoff::default(), Some(ready))
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), watch_ready)
        .await
        .unwrap()
        .unwrap();

    let started_at = Instant::now();
    let trigger = bbo_frame(&short, 100, now_ns);
    if let Some(market) = market {
        market.send(trigger).await;
    } else {
        ingestor.handle(trigger).await.unwrap();
    }
    let first = tokio::time::timeout(Duration::from_secs(2), submission_receiver.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(2), submission_receiver.recv())
        .await
        .unwrap()
        .unwrap();

    let labels = HashSet::from([first.label, second.label]);
    assert_eq!(labels, HashSet::from(["long", "short"]));
    for submission in [&first, &second] {
        match submission.label {
            "long" => {
                assert_eq!(submission.order.instrument, instruments.0);
                assert_eq!(submission.order.side, OrderSide::Buy);
            }
            "short" => {
                assert_eq!(submission.order.instrument, instruments.1);
                assert_eq!(submission.order.side, OrderSide::Sell);
            }
            _ => unreachable!(),
        }
    }
    let first_trade = first
        .observed_at
        .min(second.observed_at)
        .duration_since(started_at);
    let both_trades = first
        .observed_at
        .max(second.observed_at)
        .duration_since(started_at);

    shutdown.cancel();
    task.await.unwrap().unwrap();
    (first_trade, both_trades)
}
