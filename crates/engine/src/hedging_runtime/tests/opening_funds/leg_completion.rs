//! What happens to a leg that is left short: finished, undone once, or left alone, never looped.

use super::*;
use crate::LegCompletion;
use arb_domain::{EpisodeLeg, OrderSide, OrderStatus};

#[derive(Clone, Copy)]
enum Reply {
    Accept,
    NotFilled,
    Unknown,
    Refuse,
    NoFunds,
    NoFundsToPrepare,
}

fn no_funds() -> OrderExecutionError {
    OrderExecutionError::insufficient_funds("-2019", "Margin is insufficient.")
}

struct ScriptedPort {
    label: &'static str,
    submissions: mpsc::UnboundedSender<PaperSubmission>,
    reply: Reply,
}

#[async_trait]
impl OrderPreparationPort for ScriptedPort {
    async fn prepare_order(&self, _: &arb_domain::PrepareOrder) -> Result<(), OrderExecutionError> {
        match self.reply {
            Reply::NoFundsToPrepare => Err(no_funds()),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl OrderExecutionPort for ScriptedPort {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        self.submissions
            .send(PaperSubmission {
                label: self.label,
                observed_at: std::time::Instant::now(),
                order: order.clone(),
            })
            .unwrap();
        match self.reply {
            Reply::Accept => Ok(OrderAcknowledgement {
                venue: order.venue,
                market_type: order.market_type,
                instrument: order.instrument,
                venue_order_id: format!("v-{}", order.client_order_id),
                client_order_id: order.client_order_id,
                immediately_filled: Decimal::ZERO,
            }),
            Reply::NotFilled => Err(OrderExecutionError::NotFilled {
                code: "IocCancel".into(),
                message: "no match".into(),
            }),
            Reply::Unknown => Err(OrderExecutionError::indeterminate(&order, "timeout")),
            Reply::Refuse => Err(OrderExecutionError::InvalidOrder("refused".into())),
            Reply::NoFunds | Reply::NoFundsToPrepare => Err(no_funds()),
        }
    }
}

use arb_domain::OrderType;

type Sent = Vec<(&'static str, OrderSide, Decimal)>;

async fn fixture(prices: (i64, i64), entry_bps: i64) -> OpeningFixture {
    let mut fixture = opening_fixture(
        prices,
        notional(5000),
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
        record.state.hedging.params[1] = Some(Decimal::from(entry_bps));
        record.execution.max_order_notional = Decimal::from(100);
    }
    replies(&mut fixture, Reply::Accept, Reply::Accept).await;
    fixture
}

async fn replies(fixture: &mut OpeningFixture, a: Reply, b: Reply) {
    ports(fixture, a, b, OpeningBalancePolicy::ExchangeMargin).await;
}

async fn ports(fixture: &mut OpeningFixture, a: Reply, b: Reply, b_funds: OpeningBalancePolicy) {
    let (sender, receiver) = mpsc::unbounded_channel();
    for (leg, label, reply, funds) in [
        (&fixture.long, "A", a, OpeningBalancePolicy::ExchangeMargin),
        (&fixture.short, "B", b, b_funds),
    ] {
        let port = Arc::new(ScriptedPort {
            label,
            submissions: sender.clone(),
            reply,
        });
        fixture
            .worker
            .execution
            .register(
                hedging_account_scope(leg),
                leg.market_type,
                AccountExecutionPorts {
                    order_latency: Arc::default(),
                    preparation: port.clone(),
                    execution: port,
                    recovery: None,
                    supervisor: None,
                    history: None,
                    health: None,
                    managed_instruments: None,
                    opening_balance_policy: funds,
                },
            )
            .await;
    }
    fixture.submissions = receiver;
}

/// One evaluation, then every open order ends: filled when `fills` says so, else cancelled.
async fn step(
    fixture: &mut OpeningFixture,
    prices: (i64, i64),
    fills: impl Fn(&str) -> bool,
) -> Sent {
    fixture.publish_bbo(prices.0, prices.1, 0).await;
    fixture.evaluate().await;
    let sent = fixture.submissions();
    for pending in fixture
        .accounts
        .active_strategy_orders("opening-funds")
        .await
    {
        let filled = sent.iter().any(|order| {
            order.order.client_order_id == pending.order.client_order_id && fills(order.label)
        });
        settle(fixture, &pending, filled).await;
    }
    let [a, b] = held(fixture).await;
    for (leg, side, quantity) in [
        (&fixture.long, PositionSide::Long, a),
        (&fixture.short, PositionSide::Short, b),
    ] {
        let mut actual = position(leg, side);
        actual.quantity = quantity;
        actual.observed_at_ns = unix_timestamp_ns().unwrap();
        fixture.accounts.apply_position_frame(actual).await;
    }
    // A pair keeps its worst price. A single leg only closes the difference, at market, except
    // for the first leg of an AB opening.
    let ab = fixture.runtime.record.read().await.execution.ab_first;
    if sent.len() == 2 || ab.is_none() {
        let expected = if sent.len() == 2 {
            OrderType::Limit
        } else {
            OrderType::Market
        };
        assert!(sent.iter().all(|sent| sent.order.order_type == expected));
    }
    sent.iter()
        .map(|sent| (sent.label, sent.order.side, sent.order.quantity))
        .collect()
}

async fn settle(fixture: &OpeningFixture, pending: &crate::PendingOrder, filled: bool) {
    fixture
        .accounts
        .confirm_order(
            &pending.token,
            &arb_domain::OrderState {
                locator: pending.locator.clone(),
                venue_order_id: pending.locator.venue_order_id.clone(),
                status: if filled {
                    OrderStatus::Filled
                } else {
                    OrderStatus::Cancelled
                },
                requested_quantity: pending.order.quantity,
                filled_quantity: if filled {
                    pending.order.quantity
                } else {
                    Decimal::ZERO
                },
                average_fill_price: filled.then_some(pending.order.limit_price),
                source_version: None,
                observed_at_ns: unix_timestamp_ns().unwrap(),
            },
        )
        .await;
}

async fn held(fixture: &OpeningFixture) -> [Decimal; 2] {
    let positions = &fixture.accounts.strategy_positions;
    [
        positions
            .position("opening-funds", &fixture.long, EpisodeLeg::Long)
            .await
            .quantity,
        positions
            .position("opening-funds", &fixture.short, EpisodeLeg::Short)
            .await
            .quantity,
    ]
}

#[tokio::test]
async fn ab_second_leg_is_filled_after_the_market_fell_below_the_average_cost() {
    let mut fixture = fixture((120, 121), 50).await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(5))
        .await;
    fixture.runtime.record.write().await.execution.ab_first = Some(EpisodeLeg::Long);
    let first = step(&mut fixture, (100, 101), |_| true).await;
    let second = step(&mut fixture, (100, 101), |_| true).await;
    assert_eq!((first[0].0, first[0].1), ("A", OrderSide::Buy));
    assert_eq!(second, [("B", OrderSide::Sell, first[0].2)]);
    let [a, b] = held(&fixture).await;
    assert_eq!(a, b);
}

/// The card trades on, but only downwards: this is all a funds refusal may change.
async fn assert_only_opening_is_forbidden(fixture: &OpeningFixture) {
    assert_eq!(
        fixture.runtime.record.read().await.state.hedging.status,
        HedgingStatus::Running
    );
    let card = fixture.runtime.card.lock().await;
    assert!(card.disable_open && !card.stopped && !card.single_leg && !card.pause_to_persist);
}

async fn funds_message(fixture: &OpeningFixture) -> String {
    let card = fixture.runtime.card.lock().await;
    funds_shortage_diagnostic(card.funds_shortage.as_ref().unwrap()).message
}

#[tokio::test]
async fn ab_second_leg_refused_for_funds_undoes_the_first_once_and_opens_again_when_allowed() {
    let mut fixture = fixture((100, 101), 50).await;
    ports(
        &mut fixture,
        Reply::Accept,
        Reply::NoFunds,
        OpeningBalancePolicy::CashAvailable,
    )
    .await;
    // The cache already knows that B is empty. A is naked, so only the venue's answer counts.
    fixture.balance(&fixture.short, Decimal::ZERO).await;
    fixture.runtime.record.write().await.execution.ab_first = Some(EpisodeLeg::Long);
    let mut sent = Sent::new();
    for _ in 0..6 {
        sent.extend(step(&mut fixture, (100, 101), |_| true).await);
    }
    assert_eq!(
        sent.iter().map(|sent| (sent.0, sent.1)).collect::<Vec<_>>(),
        [
            ("A", OrderSide::Buy),
            ("B", OrderSide::Sell),
            ("A", OrderSide::Sell)
        ]
    );
    assert_eq!(held(&fixture).await, [Decimal::ZERO; 2]);
    assert_only_opening_is_forbidden(&fixture).await;

    replies(&mut fixture, Reply::Accept, Reply::Accept).await;
    assert!(step(&mut fixture, (100, 101), |_| true).await.is_empty());
    fixture.runtime.card.lock().await.allow_opening();
    let first = step(&mut fixture, (100, 101), |_| true).await;
    let second = step(&mut fixture, (100, 101), |_| true).await;
    assert_eq!((first[0].0, first[0].1), ("A", OrderSide::Buy));
    assert_eq!(second, [("B", OrderSide::Sell, first[0].2)]);
    assert!(fixture.runtime.card.lock().await.funds_shortage.is_none());
}

#[tokio::test]
async fn naked_leg_is_offered_to_the_venue_despite_a_cached_margin_shortage() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::Accept, Reply::NoFunds).await;
    fixture.runtime.record.write().await.execution.ab_first = Some(EpisodeLeg::Long);
    margin(&fixture, Decimal::ONE, unix_timestamp_ns().unwrap()).await;
    let mut sent = Sent::new();
    for _ in 0..6 {
        sent.extend(step(&mut fixture, (100, 101), |_| true).await);
    }
    assert_eq!(
        sent.iter().map(|sent| sent.0).collect::<Vec<_>>(),
        ["A", "B", "A"]
    );
    assert_eq!(held(&fixture).await, [Decimal::ZERO; 2]);
    assert_only_opening_is_forbidden(&fixture).await;
}

#[tokio::test]
async fn opening_refused_for_funds_sheds_the_excess_and_still_closes_at_the_exit_and_the_stop() {
    for stop_loss in [None, Some(Decimal::from(-1_000))] {
        let mut fixture = fixture((100, 101), 50).await;
        fixture
            .set_positions(Decimal::from(5), Decimal::from(5))
            .await;
        replies(&mut fixture, Reply::Accept, Reply::NoFunds).await;
        // Legs once handed to the operator must not keep the new excess either.
        fixture.runtime.card.lock().await.single_leg = stop_loss.is_some();
        assert_eq!(step(&mut fixture, (100, 101), |_| true).await.len(), 2);
        let [a, b] = held(&fixture).await;
        assert!(a > b && b == Decimal::from(5));
        assert_only_opening_is_forbidden(&fixture).await;
        assert!(funds_message(&fixture).await.contains("B 做空腿余额不足"));

        // The entry line still holds, yet A is sold back instead of B being filled.
        assert_eq!(
            step(&mut fixture, (100, 101), |_| false).await,
            [("A", OrderSide::Sell, a - b)]
        );
        assert!(funds_message(&fixture).await.contains("正在平掉A 做多腿"));
        assert_eq!(
            step(&mut fixture, (100, 101), |_| true).await,
            [("A", OrderSide::Sell, a - b)]
        );
        assert!(step(&mut fixture, (100, 101), |_| true).await.is_empty());
        assert_eq!(held(&fixture).await, [b; 2]);
        let message = funds_message(&fixture).await;
        assert!(message.contains("已平掉A 做多腿多出的仓位"), "{message}");
        assert!(message.contains("code -2019") && message.contains("取消勾选“禁开”"));

        replies(&mut fixture, Reply::Accept, Reply::Accept).await;
        {
            let mut record = fixture.runtime.record.write().await;
            record.execution.stop_loss = stop_loss;
            if stop_loss.is_none() {
                record.state.hedging.params[1] = Some(Decimal::from(1_000));
                record.state.hedging.params[2] = Some(Decimal::from(500));
            }
        }
        for _ in 0..12 {
            for sent in step(&mut fixture, (100, 101), |_| true).await {
                assert!(matches!(
                    (sent.0, sent.1),
                    ("A", OrderSide::Sell) | ("B", OrderSide::Buy)
                ));
            }
        }
        assert_eq!(held(&fixture).await, [Decimal::ZERO; 2]);
        assert!(!fixture.runtime.card.lock().await.stopped);
    }
}

#[tokio::test]
async fn preparation_refused_for_funds_forbids_opening_without_sending_either_leg() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::Accept, Reply::NoFundsToPrepare).await;
    for _ in 0..3 {
        assert!(step(&mut fixture, (100, 101), |_| true).await.is_empty());
    }
    assert_only_opening_is_forbidden(&fixture).await;
    let message = funds_message(&fixture).await;
    assert!(!message.contains("多出的仓位"), "{message}");
}

#[tokio::test]
async fn reduction_refused_for_funds_is_retried_without_stopping_or_opening() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::NoFunds, Reply::Accept).await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(3))
        .await;
    let shed = [("A", OrderSide::Sell, Decimal::TWO)];
    assert_eq!(step(&mut fixture, (100, 101), |_| true).await, shed);
    assert!(step(&mut fixture, (100, 101), |_| true).await.is_empty());
    assert_only_opening_is_forbidden(&fixture).await;
    fixture.runtime.card.lock().await.refused_at_ns =
        Some(unix_timestamp_ns().unwrap() - 1_000_000_000);
    replies(&mut fixture, Reply::Accept, Reply::Accept).await;
    assert_eq!(step(&mut fixture, (100, 101), |_| true).await, shed);
    assert!(step(&mut fixture, (100, 101), |_| true).await.is_empty());
}

#[tokio::test]
async fn another_refusal_still_stops_the_card_even_next_to_a_funds_refusal() {
    for (b, disable_open) in [(Reply::Accept, false), (Reply::NoFunds, true)] {
        let mut fixture = fixture((100, 101), 50).await;
        replies(&mut fixture, Reply::Refuse, b).await;
        step(&mut fixture, (100, 101), |_| true).await;
        let card = fixture.runtime.card.lock().await;
        assert!(card.stopped && card.execution_error.is_some());
        assert_eq!(card.disable_open, disable_open);
    }
}

/// Earlier versions stored a funds shortage as Disabled, the same as a card the operator disabled.
#[tokio::test]
async fn card_disabled_by_an_earlier_version_waits_and_sheds_its_excess_once_enabled() {
    let mut fixture = fixture((100, 101), 500).await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(3))
        .await;
    fixture.runtime.record.write().await.state.hedging.status = HedgingStatus::Disabled;
    assert!(step(&mut fixture, (100, 101), |_| true).await.is_empty());
    fixture.runtime.record.write().await.state.hedging.status = HedgingStatus::Running;
    assert_eq!(
        step(&mut fixture, (100, 101), |_| true).await,
        [("A", OrderSide::Sell, Decimal::TWO)]
    );
}

#[tokio::test]
async fn naked_ratio_leg_is_filled_after_the_signal_and_closed_by_stop_loss() {
    for stop_loss in [None, Some(Decimal::new(105, 2))] {
        let mut fixture = fixture((100, 101), 50).await;
        {
            let mut record = fixture.runtime.record.write().await;
            record.state.hedging.strategy = FUTURES_RATIO_STRATEGY_ID.into();
            record.execution.min_order_notional = Decimal::from(1000);
            record.execution.max_order_notional = Decimal::from(1000);
            record.state.hedging.params = FuturesRatioConfig {
                entry_ratio: Decimal::ONE,
                exit_ratio: Decimal::TWO,
                position_value_ratio: Decimal::ONE,
                regression_ratio: None,
            }
            .params(Decimal::from(5000));
        }
        assert_eq!(
            step(&mut fixture, (100, 101), |leg| leg == "A").await.len(),
            2
        );
        fixture.runtime.record.write().await.execution.stop_loss = stop_loss;
        // The entry signal is gone at this price.
        tokio::time::sleep(Duration::from_millis(25)).await;
        let sent = step(&mut fixture, (102, 101), |_| true).await;
        assert_eq!(sent.len(), 1, "{:?}", fixture.observation().await);
        assert_eq!(sent[0].1, OrderSide::Sell);
        let [a, b] = held(&fixture).await;
        if stop_loss.is_some() {
            assert_eq!((sent[0].0, a, b), ("A", Decimal::ZERO, Decimal::ZERO));
        } else {
            assert_eq!(sent[0].0, "B");
            assert!(a > Decimal::ZERO && b > Decimal::ZERO);
        }
    }
}

#[tokio::test]
async fn fill_settling_during_an_evaluation_is_not_ordered_again() {
    let mut fixture = fixture((100, 101), 50).await;
    fixture.runtime.record.write().await.execution.ab_first = Some(EpisodeLeg::Long);
    step(&mut fixture, (100, 101), |_| true).await;
    fixture.publish_bbo(100, 101, 0).await;
    fixture.evaluate().await;
    assert_eq!(fixture.submissions().len(), 1);
    // The snapshot is taken while B is unknown; B fills before the decision runs.
    let mut context = fixture.context().await;
    let [a, b] = held(&fixture).await;
    context.long_actual.quantity = a;
    context.short_actual.quantity = b;
    for pending in fixture
        .accounts
        .active_strategy_orders("opening-funds")
        .await
    {
        settle(&fixture, &pending, true).await;
    }
    let observation = Box::pin(fixture.worker.execute_card(context))
        .await
        .unwrap();
    assert!(matches!(observation, HedgingTickObservation::PendingIntent));
    assert!(fixture.submissions().is_empty());
}

#[tokio::test]
async fn ioc_that_met_no_order_is_retried_without_stopping_the_card() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::Accept, Reply::NotFilled).await;
    step(&mut fixture, (100, 101), |leg| leg == "A").await;
    let [a, b] = held(&fixture).await;
    assert!(a > Decimal::ZERO && b.is_zero());
    {
        let card = fixture.runtime.card.lock().await;
        assert!(!card.stopped && card.execution_error.is_none());
    }
    let retry = step(&mut fixture, (100, 101), |_| true).await;
    assert_eq!(retry, [("B", OrderSide::Sell, a)]);
}

#[tokio::test]
async fn unknown_reduction_of_an_abnormal_card_is_tried_again_after_a_zero_fill() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::Unknown, Reply::Accept).await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(3))
        .await;
    fixture.runtime.card.lock().await.stopped = true;
    for _ in 0..2 {
        assert_eq!(
            step(&mut fixture, (100, 101), |_| false).await,
            [("A", OrderSide::Sell, Decimal::TWO)]
        );
        assert!(!fixture.runtime.card.lock().await.single_leg);
    }
}

#[tokio::test]
async fn refused_forced_reduction_waits_before_asking_again() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::Refuse, Reply::Refuse).await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(5))
        .await;
    fixture.runtime.record.write().await.execution.stop_loss = Some(Decimal::from(-1_000));
    let mut sent = 0;
    for _ in 0..20 {
        sent += step(&mut fixture, (100, 101), |_| false).await.len();
    }
    assert_eq!(sent, 2);
    // The card is stopped by the refusal, yet its stop loss is still owed.
    assert!(fixture.runtime.card.lock().await.stopped);
    fixture.runtime.card.lock().await.refused_at_ns =
        Some(unix_timestamp_ns().unwrap() - 1_000_000_000);
    replies(&mut fixture, Reply::Accept, Reply::Accept).await;
    let closing = step(&mut fixture, (100, 101), |_| true).await;
    assert_eq!(closing.len(), 2, "{:?}", fixture.observation().await);
}

#[tokio::test]
async fn operator_exposure_is_completed_instead_of_undone() {
    let mut fixture = fixture((100, 101), 500).await;
    fixture.runtime.record.write().await.execution.ab_first = Some(EpisodeLeg::Long);
    fixture.runtime.card.lock().await.manual_open_requested_ns = Some(unix_timestamp_ns().unwrap());
    let first = step(&mut fixture, (100, 101), |_| true).await;
    let second = step(&mut fixture, (100, 101), |_| true).await;
    assert_eq!((first[0].0, first[0].1), ("A", OrderSide::Buy));
    assert_eq!(second, [("B", OrderSide::Sell, first[0].2)]);

    let mut fixture = self::fixture((100, 100), 500).await;
    fixture.set_positions(Decimal::from(5), Decimal::ONE).await;
    fixture.runtime.card.lock().await.rebalance = Some(arb_domain::CardRebalanceMode::Fill);
    for _ in 0..3 {
        let sent = step(&mut fixture, (100, 100), |_| true).await;
        assert!(
            sent.iter()
                .all(|sent| sent.0 == "B" && sent.1 == OrderSide::Sell)
        );
    }
    let [a, b] = held(&fixture).await;
    assert_eq!(a, Decimal::from(5));
    assert!((a - b).abs() < Decimal::new(1, 1), "{b}");
}

#[tokio::test]
async fn evening_uses_native_quantities_and_waits_for_a_forced_fill() {
    for (completion, expected) in [
        (
            LegCompletion::Fill,
            ("B", OrderSide::Sell, Decimal::from(2000)),
        ),
        (LegCompletion::Reduce, ("A", OrderSide::Sell, Decimal::TWO)),
    ] {
        let mut fixture = fixture((1000, 1), -3000).await;
        fixture.runtime.record.write().await.state.hedging.scale = Decimal::from(1000);
        fixture
            .set_positions(Decimal::from(3), Decimal::from(1000))
            .await;
        {
            let mut card = fixture.runtime.card.lock().await;
            card.completion = completion;
            card.forced_fill = true;
        }
        assert!(step(&mut fixture, (1000, 1), |_| true).await.is_empty());
        fixture.runtime.card.lock().await.forced_fill = false;
        assert_eq!(step(&mut fixture, (1000, 1), |_| true).await, [expected]);
    }
}

async fn margin(fixture: &OpeningFixture, available: Decimal, at: i64) {
    fixture
        .accounts
        .apply_risk_frame(arb_domain::AccountRisk {
            account: hedging_account_scope(&fixture.short),
            market_type: fixture.short.market_type,
            liquidation_probability: None,
            risk_metrics: vec![arb_domain::RiskMetric {
                kind: arb_domain::RiskMetricKind::AvailableMargin,
                value: Some(available),
                currency: Some("USDT".into()),
                margin_mode: None,
                observed_at_ns: at,
                reference_observed_at_ns: None,
                source: "test".into(),
            }],
            source_version: None,
            observed_at_ns: at,
            source: "test".into(),
        })
        .await;
}

#[tokio::test]
async fn missing_leg_is_filled_at_any_price_once_the_account_admits_it() {
    let mut fixture = fixture((100, 101), 50).await;
    fixture.runtime.record.write().await.execution.ab_first = Some(EpisodeLeg::Long);
    // B's margin is too old to admit an opening, which is neither a refusal nor a shortage.
    let plenty = Decimal::from(100_000);
    margin(
        &fixture,
        plenty,
        unix_timestamp_ns().unwrap() - 100_000_000_000,
    )
    .await;
    let opened = step(&mut fixture, (100, 101), |_| true).await;
    assert_eq!((opened[0].0, opened[0].1), ("A", OrderSide::Buy));
    // Neither time nor a lost entry line sells A again or stops the card.
    for prices in [(100, 101), (101, 101), (110, 100)] {
        assert!(step(&mut fixture, prices, |_| true).await.is_empty());
    }
    assert!(!fixture.runtime.card.lock().await.stopped);
    margin(&fixture, plenty, unix_timestamp_ns().unwrap()).await;
    fixture.publish_bbo(110, 100, 0).await;
    fixture.evaluate().await;
    let filled = fixture.submissions();
    assert_eq!(filled.len(), 1, "{:?}", fixture.observation().await);
    assert_eq!(
        (filled[0].label, filled[0].order.side),
        ("B", OrderSide::Sell)
    );
    assert_eq!(filled[0].order.quantity, opened[0].2);
    assert_eq!(filled[0].order.order_type, OrderType::Market);
}

#[tokio::test]
async fn difference_below_the_venue_minimum_waits_for_the_next_batch() {
    let mut fixture = fixture((100, 101), 50).await;
    let coarse = metadata_with_step(&fixture.short, Decimal::ONE);
    fixture.worker.markets.apply(coarse).await;
    fixture
        .set_positions(Decimal::new(54, 1), Decimal::from(5))
        .await;
    fixture.runtime.card.lock().await.completion = LegCompletion::Fill;
    // Prices between the entry and exit lines: nothing is sold back.
    for _ in 0..3 {
        assert!(step(&mut fixture, (101, 101), |_| true).await.is_empty());
    }
    fixture
        .set_positions(Decimal::from(6), Decimal::from(5))
        .await;
    fixture.runtime.card.lock().await.completion = LegCompletion::Fill;
    assert_eq!(
        step(&mut fixture, (101, 101), |_| true).await,
        [("B", OrderSide::Sell, Decimal::ONE)]
    );
}

#[tokio::test]
async fn stop_loss_does_not_close_one_leg_while_the_other_venue_refuses() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::Refuse, Reply::Accept).await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(5))
        .await;
    fixture.runtime.record.write().await.execution.stop_loss = Some(Decimal::from(-1_000));
    step(&mut fixture, (100, 101), |_| true).await;
    let [_, after_first] = held(&fixture).await;
    for _ in 0..4 {
        fixture.runtime.card.lock().await.refused_at_ns = None;
        let sent = step(&mut fixture, (100, 101), |leg| leg == "B").await;
        assert!(sent.iter().all(|sent| sent.0 == "A"), "{sent:?}");
    }
    assert_eq!(held(&fixture).await, [Decimal::from(5), after_first]);
    replies(&mut fixture, Reply::Accept, Reply::Accept).await;
    // The larger leg catches up first, then both close together again.
    fixture.runtime.card.lock().await.refused_at_ns = None;
    step(&mut fixture, (100, 101), |_| true).await;
    assert_eq!(held(&fixture).await, [after_first; 2]);
    assert_eq!(step(&mut fixture, (100, 101), |_| true).await.len(), 2);
    let [a, b] = held(&fixture).await;
    assert!(a == b && a < after_first);
}

#[tokio::test]
async fn refused_reduction_of_a_stopped_card_keeps_its_stop_loss() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::Refuse, Reply::Accept).await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(3))
        .await;
    fixture.runtime.card.lock().await.stopped = true;
    assert_eq!(step(&mut fixture, (100, 101), |_| true).await.len(), 1);
    assert!(step(&mut fixture, (100, 101), |_| true).await.is_empty());
    replies(&mut fixture, Reply::Accept, Reply::Accept).await;
    fixture.runtime.record.write().await.execution.stop_loss = Some(Decimal::from(-1_000));
    for _ in 0..12 {
        fixture.runtime.card.lock().await.refused_at_ns = None;
        step(&mut fixture, (100, 101), |_| true).await;
    }
    assert_eq!(held(&fixture).await, [Decimal::ZERO; 2]);
}

#[tokio::test]
async fn manual_fill_blocked_before_sending_leaves_the_card_as_it_was() {
    let mut fixture = fixture((100, 100), 500).await;
    fixture.set_positions(Decimal::from(5), Decimal::ONE).await;
    fixture.runtime.record.write().await.execution.notional = Some(notional(100));
    {
        let mut card = fixture.runtime.card.lock().await;
        card.stopped = true;
        card.single_leg = true;
        card.rebalance = Some(arb_domain::CardRebalanceMode::Fill);
    }
    for _ in 0..3 {
        assert!(step(&mut fixture, (100, 100), |_| true).await.is_empty());
    }
    let card = fixture.runtime.card.lock().await;
    assert!(card.stopped && card.single_leg, "{card:?}");
}

#[tokio::test]
async fn manual_fill_that_cannot_finish_sheds_the_excess_like_an_automatic_opening() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Blocked {
        OpeningsOff,
        Refused,
    }
    for blocked in [Blocked::OpeningsOff, Blocked::Refused] {
        let mut fixture = manual_fill().await;
        // Not filled yet: only the difference is tried again, and A is not sold.
        for _ in 0..2 {
            assert_eq!(step(&mut fixture, (100, 100), |_| false).await[0].0, "B");
        }
        if blocked == Blocked::OpeningsOff {
            let mut record = fixture.runtime.record.write().await;
            record.execution.disable_open = true;
        } else {
            replies(&mut fixture, Reply::Accept, Reply::Refuse).await;
            step(&mut fixture, (100, 100), |_| true).await;
            fixture.runtime.card.lock().await.refused_at_ns = None;
        }
        let shed = step(&mut fixture, (100, 100), |_| true).await;
        assert_eq!(
            shed,
            [("A", OrderSide::Sell, Decimal::from(4))],
            "{blocked:?}"
        );
        assert!(step(&mut fixture, (100, 100), |_| true).await.is_empty());
        assert_eq!(held(&fixture).await, [Decimal::ONE; 2]);
        // Only a refusal for a reason other than funds stops the card, as for any other order.
        let card = fixture.runtime.card.lock().await;
        assert_eq!(card.stopped, blocked == Blocked::Refused);
        assert!(!card.single_leg, "{card:?}");
    }
}

async fn manual_fill() -> OpeningFixture {
    let fixture = fixture((100, 100), 500).await;
    fixture.set_positions(Decimal::from(5), Decimal::ONE).await;
    fixture.runtime.card.lock().await.rebalance = Some(arb_domain::CardRebalanceMode::Fill);
    fixture
}

#[tokio::test]
async fn manual_fill_refused_for_funds_sheds_the_excess_like_an_automatic_opening() {
    // The cached balance is empty too, and even a stopped card is taken over by the command.
    for stopped in [false, true] {
        let mut fixture = manual_fill().await;
        {
            let mut card = fixture.runtime.card.lock().await;
            (card.stopped, card.single_leg) = (stopped, stopped);
        }
        ports(
            &mut fixture,
            Reply::Accept,
            Reply::NoFunds,
            OpeningBalancePolicy::CashAvailable,
        )
        .await;
        fixture.balance(&fixture.short, Decimal::ZERO).await;
        let mut sent = Sent::new();
        for _ in 0..4 {
            sent.extend(step(&mut fixture, (100, 100), |_| true).await);
        }
        assert_eq!(
            sent.iter().map(|sent| (sent.0, sent.1)).collect::<Vec<_>>(),
            [("B", OrderSide::Sell), ("A", OrderSide::Sell)]
        );
        assert_eq!(held(&fixture).await, [Decimal::ONE; 2]);
        assert_only_opening_is_forbidden(&fixture).await;
    }
}

#[tokio::test]
async fn finished_opening_leaves_no_permission_to_buy_later() {
    let mut fixture = fixture((100, 100), 500).await;
    fixture.runtime.card.lock().await.manual_open_requested_ns = Some(unix_timestamp_ns().unwrap());
    assert_eq!(step(&mut fixture, (100, 100), |_| true).await.len(), 2);
    step(&mut fixture, (100, 100), |_| true).await;
    assert_eq!(
        fixture.runtime.card.lock().await.completion,
        LegCompletion::Reduce
    );
}

#[tokio::test]
async fn stop_loss_waits_for_a_close_with_an_unknown_result() {
    let mut fixture = fixture((100, 101), 50).await;
    replies(&mut fixture, Reply::Unknown, Reply::Accept).await;
    fixture
        .set_positions(Decimal::from(5), Decimal::from(5))
        .await;
    fixture.runtime.record.write().await.execution.stop_loss = Some(Decimal::from(-1_000));
    fixture.publish_bbo(100, 101, 0).await;
    fixture.evaluate().await;
    assert_eq!(fixture.submissions().len(), 2);
    let pending = fixture
        .accounts
        .active_strategy_orders("opening-funds")
        .await;
    let (a, b): (Vec<_>, Vec<_>) = pending
        .iter()
        .partition(|order| order.order.side == OrderSide::Sell);
    settle(&fixture, b[0], true).await;
    for _ in 0..3 {
        fixture.publish_bbo(100, 101, 0).await;
        fixture.evaluate().await;
        assert!(fixture.submissions().is_empty());
    }
    // The query finds no fill: A catches up before B shrinks again.
    settle(&fixture, a[0], false).await;
    replies(&mut fixture, Reply::Accept, Reply::Accept).await;
    let sent = step(&mut fixture, (100, 101), |_| true).await;
    assert_eq!((sent.len(), sent[0].0), (1, "A"));
    let [a, b] = held(&fixture).await;
    assert_eq!(a, b);
}

#[tokio::test]
async fn fill_below_the_venue_minimum_leaves_a_stopped_card_stopped() {
    let mut fixture = fixture((100, 100), 500).await;
    let coarse = metadata_with_step(&fixture.short, Decimal::ONE);
    fixture.worker.markets.apply(coarse).await;
    fixture
        .set_positions(Decimal::new(54, 1), Decimal::from(5))
        .await;
    {
        let mut card = fixture.runtime.card.lock().await;
        card.stopped = true;
        card.single_leg = true;
        card.rebalance = Some(arb_domain::CardRebalanceMode::Fill);
    }
    for _ in 0..3 {
        assert!(step(&mut fixture, (100, 100), |_| true).await.is_empty());
    }
    let card = fixture.runtime.card.lock().await;
    assert!(card.stopped && card.single_leg, "{card:?}");
}
