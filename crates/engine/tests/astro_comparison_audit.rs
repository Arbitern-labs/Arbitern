//! Astro 对照审计的场景验证：通过生产公开 API 固定盘口定量、周期重建与账户归属边界。
//! 输入均为合成离线数据，输出是行为断言；同时固定原始回归单位与旧显示倍率隔离。
//! 不模拟交易所、不发单，也不定义第二套执行算法。

use arb_domain::{
    AccountPosition, AccountScope, AstroCardOptions, MarketType, PositionKey, PositionSide, Venue,
};
use arb_engine_core::{
    AccountMirror, AstroPriceAlertInput, AstroPriceAlertState, PairLegLockKey, PairLockRegistry,
    PositionBatchSignal, PositionBatchSignalInput, bbo_order_quantity, evaluate_astro_price_alerts,
    position_batch_signal,
};
use rust_decimal::Decimal;
use tokio::sync::mpsc;

#[test]
fn regression_alert_contract_uses_raw_units_with_legacy_multiplier() {
    let options = AstroCardOptions {
        greater_price_alert: Some(Decimal::new(465, 1)),
        less_price_alert: Some(Decimal::new(46, 0)),
        ..AstroCardOptions::default()
    };
    let input = AstroPriceAlertInput {
        is_ratio: true,
        open_point: Some(Decimal::new(462, 1)),
        close_point: Some(Decimal::new(458, 1)),
        regression: Some(Decimal::new(462, 1)),
        now_ms: 1,
        ..AstroPriceAlertInput::default()
    };
    let baseline = evaluate_astro_price_alerts(&options, AstroPriceAlertState::default(), input);
    let legacy = evaluate_astro_price_alerts(
        &AstroCardOptions {
            rate_multiply: Decimal::from(1000),
            ..options
        },
        AstroPriceAlertState::default(),
        input,
    );
    assert_eq!(baseline.display.open, Some(Decimal::ZERO));
    assert_eq!(legacy, baseline);
}

#[test]
fn batch_signal_rechecks_current_metrics_without_latched_cycle_state() {
    let input = PositionBatchSignalInput {
        ratio: false,
        open_metric: Decimal::from(250),
        close_metric: Decimal::from(10),
        entry: Decimal::from(200),
        exit: Decimal::ZERO,
        position_limit: Decimal::TEN,
        held_notional: Decimal::ZERO,
        reserve_notional: Decimal::ZERO,
        close_held_notional: Decimal::ZERO,
        ladder: None,
    };
    assert_eq!(
        position_batch_signal(input, |_| true),
        PositionBatchSignal::Open {
            position_limit: Decimal::TEN
        }
    );
    assert_eq!(
        position_batch_signal(
            PositionBatchSignalInput {
                open_metric: Decimal::from(100),
                ..input
            },
            |_| true
        ),
        PositionBatchSignal::Idle
    );
    assert_eq!(
        position_batch_signal(
            PositionBatchSignalInput {
                open_metric: Decimal::from(100),
                close_metric: Decimal::from(-10),
                held_notional: Decimal::TEN,
                ..input
            },
            |_| true
        ),
        PositionBatchSignal::Close {
            reduce_notional: None
        }
    );
    assert_eq!(
        position_batch_signal(
            PositionBatchSignalInput {
                open_metric: Decimal::from(100),
                held_notional: Decimal::TEN,
                ..input
            },
            |_| true
        ),
        PositionBatchSignal::Idle
    );
}

#[test]
fn depth_sizing_has_an_exchange_minimum_but_no_astro_user_maximum() {
    assert_eq!(
        bbo_order_quantity(Decimal::ONE, Decimal::TWO),
        Some(Decimal::TWO)
    );
    assert_eq!(
        bbo_order_quantity(Decimal::from(100), Decimal::TWO),
        Some(Decimal::from(100))
    );
    assert_eq!(
        bbo_order_quantity(Decimal::from(7), Decimal::TWO),
        Some(Decimal::from(6))
    );
}

fn position() -> AccountPosition {
    AccountPosition {
        key: PositionKey {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "audit-account".into(),
            },
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            side: PositionSide::Long,
        },
        quantity: Decimal::from(3),
        entry_price: None,
        liquidation_price: None,
        leverage: None,
        net_side: None,
        risk_metrics: Vec::new(),
        source_version: Some(1),
        observed_at_ns: 1,
        source: "offline audit".into(),
    }
}

#[tokio::test]
async fn shared_leg_lock_serializes_execution_but_does_not_allocate_strategy_positions() {
    let locks = PairLockRegistry::new();
    let p = position();
    let shared = PairLegLockKey::from(&p.key);
    let mut peer_b = shared.clone();
    peer_b.instrument = "ETHUSDT".into();
    let mut peer_c = shared.clone();
    peer_c.instrument = "SOLUSDT".into();
    let first = locks
        .try_acquire("strategy-a", shared.clone(), peer_b)
        .await
        .unwrap();
    assert!(
        locks
            .try_acquire("strategy-b", shared.clone(), peer_c.clone())
            .await
            .is_none()
    );
    assert!(locks.release(&first).await);
    assert!(
        locks
            .try_acquire("strategy-b", shared, peer_c)
            .await
            .is_some()
    );
    let (sender, _receiver) = mpsc::channel(8);
    let mirror = AccountMirror::new(sender);
    mirror.apply_position_frame(p.clone()).await;
    // Both owners read the same account position; there is no Hedging id in the lookup.
    assert_eq!(
        mirror
            .authoritative_position(&p.key)
            .await
            .unwrap()
            .quantity,
        Decimal::from(3)
    );
}

#[tokio::test]
async fn restart_requires_account_reconciliation_and_cannot_restore_an_in_memory_order() {
    use arb_domain::{ClientOrderId, OrderSide, SubmitOrder, TimeInForce};
    let (sender, _receiver) = mpsc::channel(8);
    let mirror = AccountMirror::new(sender);
    let p = position();
    mirror.apply_position_frame(p.clone()).await;
    mirror
        .begin_order_intent(
            p.clone(),
            Decimal::ONE,
            SubmitOrder {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                venue: p.key.account.venue,
                market_type: p.key.market_type,
                instrument: p.key.instrument.clone(),
                side: OrderSide::Buy,
                position_side: p.key.side,
                quantity: Decimal::ONE,
                limit_price: Decimal::from(100),
                time_in_force: TimeInForce::Ioc,
                reduce_only: false,
                client_order_id: ClientOrderId::new("audit-unconfirmed").unwrap(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        mirror
            .pending_orders(&p.key.account, p.key.market_type, &p.key.instrument)
            .await
            .len(),
        1
    );
    drop(mirror);
    let (sender, _receiver) = mpsc::channel(8);
    let restarted = AccountMirror::new(sender);
    restarted.apply_position_frame(p.clone()).await;
    assert!(
        restarted
            .pending_orders(&p.key.account, p.key.market_type, &p.key.instrument)
            .await
            .is_empty()
    );
    assert_eq!(
        restarted
            .authoritative_position(&p.key)
            .await
            .unwrap()
            .quantity,
        Decimal::from(3)
    );
}

#[tokio::test]
async fn hyperliquid_wire_identity_before_ack_needs_recovery_but_after_ack_matches_venue_id() {
    use arb_domain::{
        AccountOrderCause, AccountOrderKey, AccountOrderUpdate, ClientOrderId,
        OrderAcknowledgement, OrderSide, OrderState, OrderStatus, SubmitOrder, TimeInForce,
    };
    // Wire value independently checked against the adapter's Keccak256 cloid conversion.
    let internal = ClientOrderId::new("q0123456789abcdef012345").unwrap();
    let wire = "0xd8cb953d2a6d8379e6d6332178d4e8e9";
    for ws_first in [true, false] {
        let (sender, _receiver) = mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let mut p = position();
        p.key.account.venue = Venue::Hyperliquid;
        p.key.instrument = "BTC".into();
        let token = mirror
            .begin_order_intent(
                p.clone(),
                Decimal::from(3),
                SubmitOrder {
                    order_type: arb_domain::OrderType::Limit,
                    quote_quantity: None,
                    venue: p.key.account.venue,
                    market_type: p.key.market_type,
                    instrument: p.key.instrument.clone(),
                    side: OrderSide::Buy,
                    position_side: p.key.side,
                    quantity: Decimal::from(3),
                    limit_price: Decimal::from(100),
                    time_in_force: TimeInForce::Ioc,
                    reduce_only: false,
                    client_order_id: internal.clone(),
                },
                None,
            )
            .await
            .unwrap();
        let ack = OrderAcknowledgement {
            venue: p.key.account.venue,
            market_type: p.key.market_type,
            instrument: p.key.instrument.clone(),
            venue_order_id: "12345".into(),
            client_order_id: internal.clone(),
            immediately_filled: Decimal::ONE,
        };
        if !ws_first {
            mirror.acknowledge_order(&token, &ack).await;
        }
        mirror
            .apply_order_frame(AccountOrderUpdate {
                key: AccountOrderKey {
                    account: p.key.account.clone(),
                    market_type: p.key.market_type,
                    instrument: p.key.instrument.clone(),
                    venue_order_id: ack.venue_order_id.clone(),
                },
                client_order_id: Some(wire.into()),
                side: OrderSide::Buy,
                position_side: p.key.side,
                status: OrderStatus::Cancelled,
                requested_quantity: Decimal::from(3),
                filled_quantity: Decimal::ONE,
                average_fill_price: Some(Decimal::from(100)),
                cause: AccountOrderCause::Regular,
                reason: None,
                source_version: Some(2),
                observed_at_ns: 2,
                source: "offline normalized Hyperliquid event".into(),
            })
            .await;
        if ws_first {
            mirror.acknowledge_order(&token, &ack).await;
        }
        let pending = mirror
            .pending_orders(&p.key.account, p.key.market_type, &p.key.instrument)
            .await;
        assert_eq!(pending[0].resolved, !ws_first);
        if ws_first {
            mirror
                .confirm_order(
                    &token,
                    &OrderState {
                        locator: pending[0].locator.clone(),
                        venue_order_id: Some(ack.venue_order_id),
                        status: OrderStatus::Cancelled,
                        requested_quantity: Decimal::from(3),
                        filled_quantity: Decimal::ONE,
                        average_fill_price: Some(Decimal::from(100)),
                        source_version: Some(2),
                        observed_at_ns: 2,
                    },
                )
                .await;
            assert!(
                mirror
                    .pending_orders(&p.key.account, p.key.market_type, &p.key.instrument)
                    .await[0]
                    .resolved
            );
        }
    }
}
