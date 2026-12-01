//! 共享离线交易夹具，建立已归属的卡片仓位并提供空账户产品范围。
//!
//! 输入是测试卡片、方向和目标数量，输出仅内存的订单/成交投影；账户快照由测试另行提供，
//! 空产品工厂仅供离线账户运行时使用。交易所连接、存储与生产任务由调用方装配。

use crate::{AccountMirror, execution_client_order_id, unix_timestamp_ns};
use arb_domain::{
    AccountFact, AccountOrderCause, AccountScope, EpisodeLeg, Hedging, LiquidityRole,
    OrderIntentFact, OrderOwnership, OrderSide, PositionSide, TimeInForce, TradeFill,
};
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
    let client = execution_client_order_id().unwrap();
    let account = AccountScope {
        venue: leg.venue,
        account_id: leg.account_id.clone(),
    };
    let order_side = if delta.is_sign_positive() == (role == EpisodeLeg::Long) {
        OrderSide::Buy
    } else {
        OrderSide::Sell
    };
    let now = unix_timestamp_ns().unwrap();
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

// Offline tests never connect to venues through this factory.
use arb_domain::AccountInstrument;
use arb_ports::account_repository::RuntimeAccount;
use arb_ports::{AccountDataError, AccountPipelineFactory, AccountRuntimePorts};

pub(crate) struct EmptyInstrumentScope;

#[async_trait::async_trait]
impl AccountPipelineFactory for EmptyInstrumentScope {
    async fn market_metadata_ready(&self, _: &RuntimeAccount) -> bool {
        unreachable!()
    }

    async fn build_runtime(
        &self,
        _: &RuntimeAccount,
    ) -> Result<AccountRuntimePorts, AccountDataError> {
        unreachable!()
    }

    async fn runtime_instruments(
        &self,
        _: &RuntimeAccount,
    ) -> Result<Vec<AccountInstrument>, AccountDataError> {
        Ok(Vec::new())
    }

    async fn build_trading_execution(
        &self,
        _: &RuntimeAccount,
        _: &[String],
    ) -> Result<Option<arb_ports::venue_module::ExecutionPorts>, AccountDataError> {
        unreachable!()
    }
}
