//! 共享离线交易夹具：用明确归属的订单成交建立卡片初始仓位。
//!
//! 输入是测试卡片、方向和目标数量，输出仅内存的订单/成交投影；账户快照由测试另行提供，
//! 不把账户变动自动归属给卡片，不连接交易所、不写数据库或控制生产生命周期。

use arb_domain::{
    AccountFact, AccountOrderCause, AccountScope, EpisodeLeg, Hedging, LiquidityRole,
    OrderIntentFact, OrderOwnership, OrderSide, PositionSide, TimeInForce, TradeFill,
};
use arb_engine_core::AccountMirror;
use rust_decimal::Decimal;

pub(crate) async fn seed_owned_position(
    accounts: &AccountMirror,
    hedging: &Hedging,
    side: PositionSide,
    quantity: Decimal,
    price: Decimal,
) {
    let role = if side == PositionSide::Long {
        EpisodeLeg::Long
    } else {
        EpisodeLeg::Short
    };
    let leg = if role == EpisodeLeg::Long {
        &hedging.long
    } else {
        &hedging.short
    };
    let current = accounts
        .strategy_positions
        .position(&hedging.id, leg, role)
        .await
        .quantity;
    let delta = quantity - current;
    if delta.is_zero() {
        return;
    }
    let client = crate::runtime_support::execution_client_order_id().unwrap();
    let account = AccountScope {
        venue: leg.venue,
        account_id: leg.account_id.clone(),
    };
    let order_side = if delta.is_sign_positive() == (role == EpisodeLeg::Long) {
        OrderSide::Buy
    } else {
        OrderSide::Sell
    };
    let now = crate::runtime_support::unix_timestamp_ns().unwrap();
    accounts
        .strategy_positions
        .register(
            OrderIntentFact {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                account: account.clone(),
                intent_id: client.to_string(),
                strategy_id: None,
                ownership: Some(OrderOwnership {
                    transfer: None,
                    hedging: hedging.id.clone(),
                    long: hedging.long.clone(),
                    short: hedging.short.clone(),
                    leg: role,
                    opening: delta.is_sign_positive(),
                    scale: hedging.scale,
                    base_asset: "test-base".into(),
                }),
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                side: order_side,
                position_side: side,
                quantity: delta.abs(),
                limit_price: price,
                time_in_force: TimeInForce::Ioc,
                reduce_only: delta.is_sign_negative(),
                client_order_id: client.clone(),
            },
            now,
        )
        .await;
    accounts
        .strategy_positions
        .observe(&AccountFact::Fill(TradeFill {
            account,
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
            fill_id: client.to_string(),
            venue_order_id: client.to_string(),
            client_order_id: Some(client.to_string()),
            signed_quantity: if order_side == OrderSide::Buy {
                delta.abs()
            } else {
                -delta.abs()
            },
            price,
            fee_asset: None,
            fee: None,
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::Regular,
            timestamp_ns: now,
            source: "attributed-test-fill".into(),
        }))
        .await;
}
