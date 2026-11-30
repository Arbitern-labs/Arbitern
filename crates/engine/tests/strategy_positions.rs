//! Strategy-card position projection regressions for order identity, replay, and fees.

use arb_domain::{
    AccountFact, AccountOrderCause, AccountPosition, AccountScope, ClientOrderId, EpisodeLeg,
    FundingPayment, HedgingLeg, LedgerEvent, LedgerFact, LiquidityRole, MarketType,
    OrderAcknowledgement, OrderIntentFact, OrderOwnership, OrderSide, OrderStateFact, OrderStatus,
    PositionKey, PositionSide, TimeInForce, TradeFill, Venue,
};
use arb_engine_core::StrategyPositions;
use rust_decimal::Decimal;
use std::str::FromStr;

fn d(value: &str) -> Decimal {
    Decimal::from_str(value).expect("valid test decimal")
}

fn account(account_id: &str) -> AccountScope {
    AccountScope {
        venue: Venue::Binance,
        account_id: account_id.into(),
    }
}

fn leg(account_id: &str) -> HedgingLeg {
    leg_for(account_id, MarketType::Spot)
}

fn leg_for(account_id: &str, market_type: MarketType) -> HedgingLeg {
    HedgingLeg {
        venue: Venue::Binance,
        market_type,
        instrument: "BTCUSDT".into(),
        account_id: account_id.into(),
    }
}

fn ownership(id: &str, side: EpisodeLeg, opening: bool, base_asset: &str) -> OrderOwnership {
    ownership_for(id, side, opening, base_asset, MarketType::Spot)
}

fn ownership_for(
    id: &str,
    side: EpisodeLeg,
    opening: bool,
    base_asset: &str,
    market_type: MarketType,
) -> OrderOwnership {
    OrderOwnership {
        transfer: None,
        hedging: id.into(),
        long: leg_for("main", market_type),
        short: leg_for("main", market_type),
        leg: side,
        opening,
        scale: Decimal::ONE,
        base_asset: base_asset.into(),
    }
}

fn intent(
    client_order_id: &str,
    owner: OrderOwnership,
    account_id: &str,
    side: OrderSide,
    quantity: &str,
) -> OrderIntentFact {
    intent_for(
        client_order_id,
        owner,
        account_id,
        side,
        quantity,
        MarketType::Spot,
    )
}

fn intent_for(
    client_order_id: &str,
    owner: OrderOwnership,
    account_id: &str,
    side: OrderSide,
    quantity: &str,
    market_type: MarketType,
) -> OrderIntentFact {
    OrderIntentFact {
        order_type: arb_domain::OrderType::Limit,
        quote_quantity: None,
        account: account(account_id),
        intent_id: client_order_id.into(),
        strategy_id: None,
        ownership: Some(owner),
        market_type,
        instrument: "BTCUSDT".into(),
        side,
        position_side: PositionSide::Long,
        quantity: d(quantity),
        limit_price: d("100"),
        time_in_force: TimeInForce::Ioc,
        reduce_only: side == OrderSide::Sell,
        client_order_id: ClientOrderId::new(client_order_id).expect("valid client order id"),
    }
}

fn acknowledgement(client_order_id: &str, venue_order_id: &str) -> OrderAcknowledgement {
    OrderAcknowledgement {
        venue: Venue::Binance,
        market_type: MarketType::Spot,
        instrument: "BTCUSDT".into(),
        venue_order_id: venue_order_id.into(),
        client_order_id: ClientOrderId::new(client_order_id).expect("valid client order id"),
        immediately_filled: Decimal::ZERO,
    }
}

#[allow(clippy::too_many_arguments)] // Explicit native fill identity and fee fixture.
fn fill(
    account_id: &str,
    fill_id: &str,
    venue_order_id: &str,
    client_order_id: Option<&str>,
    quantity: &str,
    price: &str,
    fee_asset: Option<&str>,
    fee: Option<&str>,
) -> TradeFill {
    fill_for_market(
        account_id,
        fill_id,
        venue_order_id,
        client_order_id,
        quantity,
        price,
        fee_asset,
        fee,
        MarketType::Spot,
    )
}

#[allow(clippy::too_many_arguments)] // Exercise product-scoped identity with the same fixture.
fn fill_for_market(
    account_id: &str,
    fill_id: &str,
    venue_order_id: &str,
    client_order_id: Option<&str>,
    quantity: &str,
    price: &str,
    fee_asset: Option<&str>,
    fee: Option<&str>,
    market_type: MarketType,
) -> TradeFill {
    TradeFill {
        account: account(account_id),
        market_type,
        instrument: "BTCUSDT".into(),
        fill_id: fill_id.into(),
        venue_order_id: venue_order_id.into(),
        client_order_id: client_order_id.map(str::to_owned),
        signed_quantity: d(quantity),
        price: d(price),
        fee_asset: fee_asset.map(str::to_owned),
        fee: fee.map(d),
        liquidity: LiquidityRole::Taker,
        cause: AccountOrderCause::Regular,
        timestamp_ns: 10,
        source: "test".into(),
    }
}

fn account_position(side: PositionSide, quantity: &str, observed_at_ns: i64) -> AccountPosition {
    AccountPosition {
        risk_metrics: Vec::new(),
        net_side: None,
        key: PositionKey {
            account: account("main"),
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            side,
        },
        quantity: d(quantity),
        entry_price: None,
        liquidation_price: None,
        leverage: None,
        source_version: None,
        observed_at_ns,
        source: "test".into(),
    }
}

fn funding(payment_id: &str, amount: &str, timestamp_ns: i64) -> FundingPayment {
    FundingPayment {
        account: account("main"),
        market_type: MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        payment_id: payment_id.into(),
        asset: "USDT".into(),
        amount: d(amount),
        timestamp_ns,
        source: "test".into(),
    }
}

fn state(
    account_id: &str,
    client_order_id: Option<&str>,
    venue_order_id: &str,
    filled_quantity: &str,
    average_fill_price: Option<&str>,
) -> OrderStateFact {
    OrderStateFact {
        account: account(account_id),
        market_type: MarketType::Spot,
        instrument: "BTCUSDT".into(),
        venue_order_id: Some(venue_order_id.into()),
        client_order_id: client_order_id.map(str::to_owned),
        status: OrderStatus::PartiallyFilled,
        requested_quantity: d("1"),
        filled_quantity: d(filled_quantity),
        average_fill_price: average_fill_price.map(d),
        cause: Some(AccountOrderCause::Regular),
        reason: None,
        source_version: Some(1),
    }
}

async fn position_quantity(
    positions: &StrategyPositions,
    hedging: &str,
    account_id: &str,
    side: EpisodeLeg,
) -> Decimal {
    positions
        .position(hedging, &leg(account_id), side)
        .await
        .quantity
}

#[tokio::test]
async fn quote_budget_market_fill_preserves_actual_base_quantity_and_replays() {
    let positions = StrategyPositions::default();
    let mut buy = intent(
        "quote-buy",
        ownership("card", EpisodeLeg::Long, true, "BTC"),
        "main",
        OrderSide::Buy,
        "1",
    );
    buy.order_type = arb_domain::OrderType::Market;
    buy.quote_quantity = Some(d("100.16"));
    positions.register(buy, 1).await;
    let mut terminal = state("main", Some("quote-buy"), "venue-quote", "1.01", Some("99"));
    terminal.status = OrderStatus::Filled;
    terminal.requested_quantity = d("1.01");
    positions.confirm(terminal, 2).await;
    assert_eq!(
        position_quantity(&positions, "card", "main", EpisodeLeg::Long).await,
        d("1.01")
    );
    assert!(positions.unresolved_orders().await.is_empty());
    let restored = StrategyPositions::default();
    for event in positions.pending_events().await {
        restored.replay(&event).await;
    }
    assert_eq!(
        position_quantity(&restored, "card", "main", EpisodeLeg::Long).await,
        d("1.01")
    );
}

#[tokio::test]
async fn same_account_and_direction_cards_keep_close_on_the_original_card() {
    let positions = StrategyPositions::default();
    let first = intent(
        "card-a-open",
        ownership("card-a", EpisodeLeg::Long, true, "BTC"),
        "main",
        OrderSide::Buy,
        "0.1",
    );
    let second = intent(
        "card-b-open",
        ownership("card-b", EpisodeLeg::Long, true, "BTC"),
        "main",
        OrderSide::Buy,
        "0.2",
    );
    let first_close = intent(
        "card-a-close",
        ownership("card-a", EpisodeLeg::Long, false, "BTC"),
        "main",
        OrderSide::Sell,
        "0.1",
    );
    positions.register(first, 1).await;
    positions.register(second, 2).await;
    positions.register(first_close, 3).await;
    positions
        .observe(&AccountFact::Fill(fill(
            "main",
            "fill-a-open",
            "venue-a-open",
            Some("card-a-open"),
            "0.1",
            "100",
            None,
            None,
        )))
        .await;
    positions
        .observe(&AccountFact::Fill(fill(
            "main",
            "fill-b-open",
            "venue-b-open",
            Some("card-b-open"),
            "0.2",
            "100",
            None,
            None,
        )))
        .await;
    let second_before_close = positions
        .position("card-b", &leg("main"), EpisodeLeg::Long)
        .await;
    positions
        .observe(&AccountFact::Fill(fill(
            "main",
            "fill-a-close",
            "venue-a-close",
            Some("card-a-close"),
            "-0.1",
            "100",
            None,
            None,
        )))
        .await;

    assert_eq!(
        position_quantity(&positions, "card-a", "main", EpisodeLeg::Long).await,
        d("0")
    );
    let second_after_close = positions
        .position("card-b", &leg("main"), EpisodeLeg::Long)
        .await;
    assert_eq!(second_before_close.quantity, d("0.2"));
    assert_eq!(second_before_close.entry_price, Some(d("100")));
    assert_eq!(second_after_close.quantity, second_before_close.quantity);
    assert_eq!(
        second_after_close.entry_price,
        second_before_close.entry_price
    );
}

#[tokio::test]
async fn acknowledgement_fill_and_repeated_rest_cumulative_are_idempotent() {
    let positions = StrategyPositions::default();
    positions
        .register(
            intent(
                "order-1",
                ownership("card", EpisodeLeg::Long, true, "BTC"),
                "main",
                OrderSide::Buy,
                "1",
            ),
            1,
        )
        .await;
    positions
        .acknowledge(&account("main"), &acknowledgement("order-1", "venue-1"), 2)
        .await;
    let first_fill = fill(
        "main",
        "fill-1",
        "venue-1",
        Some("order-1"),
        "0.2",
        "100",
        None,
        None,
    );
    positions
        .observe(&AccountFact::Fill(first_fill.clone()))
        .await;
    positions.observe(&AccountFact::Fill(first_fill)).await;
    positions
        .confirm(
            state("main", Some("order-1"), "venue-1", "0.5", Some("101")),
            4,
        )
        .await;
    positions
        .confirm(
            state("main", Some("order-1"), "venue-1", "0.5", Some("101")),
            5,
        )
        .await;

    assert_eq!(
        position_quantity(&positions, "card", "main", EpisodeLeg::Long).await,
        d("0.5")
    );
}

#[tokio::test]
async fn venue_id_fallback_is_scoped_to_account_market_and_instrument() {
    let positions = StrategyPositions::default();
    positions
        .register(
            intent(
                "order-1",
                ownership("card", EpisodeLeg::Long, true, "BTC"),
                "main",
                OrderSide::Buy,
                "1",
            ),
            1,
        )
        .await;
    positions
        .acknowledge(&account("main"), &acknowledgement("order-1", "venue-1"), 2)
        .await;

    let attributed = fill("main", "fill-1", "venue-1", None, "0.4", "100", None, None);
    assert_eq!(
        positions.fill_owner(&attributed).await.unwrap().hedging,
        "card"
    );
    assert!(
        positions
            .fill_owner(&fill(
                "other", "fill-2", "venue-1", None, "0.4", "100", None, None
            ))
            .await
            .is_none()
    );
    let mut wrong_product = fill("main", "fill-3", "venue-1", None, "0.4", "100", None, None);
    wrong_product.market_type = MarketType::Swap;
    assert!(positions.fill_owner(&wrong_product).await.is_none());
}

#[tokio::test]
async fn spot_base_asset_fee_reduces_owned_quantity_without_changing_average_cost() {
    let positions = StrategyPositions::default();
    positions
        .register(
            intent(
                "spot-buy",
                ownership("card", EpisodeLeg::Long, true, "BTC"),
                "main",
                OrderSide::Buy,
                "1",
            ),
            1,
        )
        .await;
    positions
        .observe(&AccountFact::Fill(fill(
            "main",
            "fill-1",
            "venue-1",
            Some("spot-buy"),
            "1",
            "100",
            Some("BTC"),
            Some("-0.01"),
        )))
        .await;

    let position = positions
        .position("card", &leg("main"), EpisodeLeg::Long)
        .await;
    assert_eq!(position.quantity, d("0.99"));
    assert_eq!(position.entry_price, Some(d("100")));
}

#[tokio::test]
async fn pending_events_can_be_drained_and_raw_fill_replayed_after_restart() {
    let positions = StrategyPositions::default();
    let order = intent(
        "replay-order",
        ownership("card", EpisodeLeg::Long, true, "BTC"),
        "main",
        OrderSide::Buy,
        "0.3",
    );
    positions.register(order.clone(), 1).await;
    let pending = positions.pending_events().await;
    assert_eq!(pending.len(), 1);
    assert!(matches!(pending[0].fact, LedgerFact::OrderIntent(_)));
    positions.persisted(1).await;
    assert!(positions.pending_events().await.is_empty());

    let restored = StrategyPositions::default();
    restored
        .replay(&LedgerEvent {
            event_id: "intent-replay".into(),
            occurred_at_ns: 1,
            recorded_at_ns: 1,
            source: "test".into(),
            fact: LedgerFact::OrderIntent(order),
        })
        .await;
    restored
        .replay(&LedgerEvent {
            event_id: "fill-replay".into(),
            occurred_at_ns: 2,
            recorded_at_ns: 2,
            source: "test".into(),
            fact: LedgerFact::Fill(fill(
                "main",
                "fill-replay",
                "venue-replay",
                Some("replay-order"),
                "0.3",
                "100",
                None,
                None,
            )),
        })
        .await;

    assert_eq!(
        position_quantity(&restored, "card", "main", EpisodeLeg::Long).await,
        d("0.3")
    );
}

#[tokio::test]
async fn replay_preserves_unknown_order_identity_and_drops_stale_average() {
    let positions = StrategyPositions::default();
    let order = intent(
        "original-client",
        ownership("card", EpisodeLeg::Long, true, "BTC"),
        "main",
        OrderSide::Buy,
        "3",
    );
    positions.register(order, 1).await;
    positions
        .acknowledge(
            &account("main"),
            &acknowledgement("original-client", "original-venue"),
            2,
        )
        .await;
    positions
        .confirm(
            state(
                "main",
                Some("original-client"),
                "original-venue",
                "1",
                Some("100"),
            ),
            3,
        )
        .await;

    let pending = positions.pending_events().await;
    let restored = StrategyPositions::default();
    for event in pending {
        restored.replay(&event).await;
    }

    let unresolved = restored.unresolved_orders().await;
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].1.client_order_id.as_str(), "original-client");
    assert_eq!(unresolved[0].2.as_deref(), Some("original-venue"));

    restored
        .confirm(
            state("main", Some("original-client"), "original-venue", "2", None),
            4,
        )
        .await;

    let unresolved = restored.unresolved_orders().await;
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].1.client_order_id.as_str(), "original-client");
    assert_eq!(unresolved[0].2.as_deref(), Some("original-venue"));
    let position = restored
        .position("card", &leg("main"), EpisodeLeg::Long)
        .await;
    assert_eq!(position.quantity, d("2"));
    assert_eq!(position.entry_price, None);
}

#[tokio::test]
async fn pre_ack_fill_is_bound_once_and_exposed_for_projection_after_ack() {
    let positions = StrategyPositions::default();
    positions
        .register(
            intent(
                "pre-ack-order",
                ownership("card", EpisodeLeg::Long, true, "BTC"),
                "main",
                OrderSide::Buy,
                "1",
            ),
            1,
        )
        .await;

    let pre_ack_fill = fill(
        "main",
        "pre-ack-fill",
        "venue-pre-ack",
        None,
        "0.4",
        "100",
        None,
        None,
    );
    positions
        .observe(&AccountFact::Fill(pre_ack_fill.clone()))
        .await;
    assert_eq!(
        position_quantity(&positions, "card", "main", EpisodeLeg::Long).await,
        d("0")
    );

    positions
        .acknowledge(
            &account("main"),
            &acknowledgement("pre-ack-order", "venue-pre-ack"),
            2,
        )
        .await;

    assert_eq!(
        position_quantity(&positions, "card", "main", EpisodeLeg::Long).await,
        d("0.4")
    );
    let ready = positions.ready_fills().await;
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].fill_id, pre_ack_fill.fill_id);
    positions.projected_fills(ready.len()).await;
    assert!(positions.ready_fills().await.is_empty());
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Shared setup verifies allocation, remainder, ambiguity and deficit.
async fn funding_proposal_is_proportional_and_rejects_ambiguous_or_insufficient_positions() {
    let positions = StrategyPositions::default();
    positions
        .observe_position(&account_position(PositionSide::Long, "0.3", 50))
        .await;
    for (id, order_id, quantity, observed_at_ns) in [
        ("card-a", "funding-a", "0.1", 1),
        ("card-b", "funding-b", "0.2", 2),
    ] {
        positions
            .register(
                intent_for(
                    order_id,
                    ownership_for(id, EpisodeLeg::Long, true, "USDT", MarketType::UsdmFutures),
                    "main",
                    OrderSide::Buy,
                    quantity,
                    MarketType::UsdmFutures,
                ),
                observed_at_ns,
            )
            .await;
        positions
            .observe(&AccountFact::Fill(fill_for_market(
                "main",
                &format!("{order_id}-fill"),
                &format!("{order_id}-venue"),
                Some(order_id),
                quantity,
                "100",
                None,
                None,
                MarketType::UsdmFutures,
            )))
            .await;
    }

    let allocation = positions
        .propose_funding_allocation(&funding("bill-1", "-0.9", 100))
        .await
        .expect("single long direction can be allocated");
    assert_eq!(allocation.shares.len(), 2);
    assert_eq!(allocation.shares[0].hedging, "card-a");
    assert_eq!(allocation.shares[0].amount, d("-0.3"));
    assert_eq!(allocation.shares[1].hedging, "card-b");
    assert_eq!(allocation.shares[1].amount, d("-0.6"));
    assert_eq!(allocation.unallocated_amount, Decimal::ZERO);
    let mut event = LedgerEvent {
        event_id: "allocation-contract".into(),
        occurred_at_ns: 100,
        recorded_at_ns: 100,
        source: "test".into(),
        fact: LedgerFact::FundingAllocation(allocation.clone()),
    };
    assert!(event.is_valid());
    if let LedgerFact::FundingAllocation(value) = &mut event.fact {
        value.shares[0].amount += Decimal::ONE;
    }
    assert!(
        !event.is_valid(),
        "allocations must conserve the actual bill"
    );
    let allocated: Decimal = allocation.shares.iter().map(|share| share.amount).sum();
    assert_eq!(
        allocated + allocation.unallocated_amount,
        allocation.payment.amount
    );

    positions
        .observe_position(&account_position(PositionSide::Long, "0.4", 60))
        .await;
    let remainder = positions
        .propose_funding_allocation(&funding("bill-2", "-0.9", 100))
        .await
        .expect("account remainder can stay unallocated");
    assert_eq!(remainder.shares[0].amount, d("-0.225"));
    assert_eq!(remainder.shares[1].amount, d("-0.45"));
    assert_eq!(remainder.unallocated_amount, d("-0.225"));
    let allocated: Decimal = remainder.shares.iter().map(|share| share.amount).sum();
    assert_eq!(
        allocated + remainder.unallocated_amount,
        remainder.payment.amount
    );

    positions
        .observe_position(&account_position(PositionSide::Short, "0.1", 70))
        .await;
    assert!(
        positions
            .propose_funding_allocation(&funding("bill-mixed", "-0.9", 100))
            .await
            .is_none()
    );

    let insufficient = StrategyPositions::default();
    insufficient
        .observe_position(&account_position(PositionSide::Long, "0.2", 50))
        .await;
    for (id, order_id) in [("small-a", "small-a-order"), ("small-b", "small-b-order")] {
        insufficient
            .register(
                intent_for(
                    order_id,
                    ownership_for(id, EpisodeLeg::Long, true, "USDT", MarketType::UsdmFutures),
                    "main",
                    OrderSide::Buy,
                    "0.2",
                    MarketType::UsdmFutures,
                ),
                1,
            )
            .await;
        insufficient
            .observe(&AccountFact::Fill(fill_for_market(
                "main",
                &format!("{order_id}-fill"),
                &format!("{order_id}-venue"),
                Some(order_id),
                "0.2",
                "100",
                None,
                None,
                MarketType::UsdmFutures,
            )))
            .await;
    }
    assert!(
        insufficient
            .propose_funding_allocation(&funding("bill-short", "-0.9", 100))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn funding_waits_for_known_execution_history_before_freezing_shares() {
    let positions = StrategyPositions::default();
    positions
        .observe_position(&account_position(PositionSide::Long, "0.1", 50))
        .await;
    positions
        .register(
            intent_for(
                "late-fill",
                ownership_for(
                    "card",
                    EpisodeLeg::Long,
                    true,
                    "BTC",
                    MarketType::UsdmFutures,
                ),
                "main",
                OrderSide::Buy,
                "0.1",
                MarketType::UsdmFutures,
            ),
            1,
        )
        .await;
    let mut ack = acknowledgement("late-fill", "late-venue");
    ack.market_type = MarketType::UsdmFutures;
    ack.immediately_filled = d("0.1");
    positions.acknowledge(&account("main"), &ack, 2).await;
    let bill = funding("late-bill", "-0.9", 100);
    assert!(positions.propose_funding_allocation(&bill).await.is_none());
    positions
        .observe(&AccountFact::Fill(fill_for_market(
            "main",
            "late-trade",
            "late-venue",
            Some("late-fill"),
            "0.1",
            "100",
            None,
            None,
            MarketType::UsdmFutures,
        )))
        .await;
    let allocation = positions.propose_funding_allocation(&bill).await.unwrap();
    assert_eq!(allocation.shares[0].hedging, "card");
    assert_eq!(allocation.shares[0].amount, bill.amount);
    assert_eq!(allocation.unallocated_amount, Decimal::ZERO);
}
