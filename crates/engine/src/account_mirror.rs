//! 单一账户产品的权威快照、增量事实、订单生命周期与乐观仓位 Intent 内存镜像。
//!
//! 输入是归一化账户快照/事件和本地下单 Intent，输出版本准入后的仓位、余额、风险与订单查询状态；
//! 发单前绑定客户端订单身份，未知订单只能由匹配身份的 ACK 或订单终态确认；仓位帧不清除未知订单。
//! 现货卖出腿读取已确认卖出减买回的策略数量，不把钱包余额当作卖出仓位。
//! 成交确认后的仓位差保留到权威仓位覆盖；同一粗粒度时间戳按接收顺序更新，严格更旧增量丢弃。
//! 全量快照按精确覆盖确认缺失方向为零并退役旧模式键；稀疏增量不推断其他方向的仓位。
//! 账户风险属于快照覆盖的仓位或余额产品，不要求产品拥有独立钱包。
//! 私有协议连接、快照调度、下单传输、跨账户聚合和持久化审计不属于本模块。

use arb_domain::{
    AccountBalance, AccountEvent, AccountFact, AccountOrderKey, AccountOrderUpdate,
    AccountPosition, AccountRisk, AccountScope, AccountSnapshot, AccountSnapshotRequest,
    BalanceKey, HedgingLeg, InstrumentMetadata, MarketType, OrderAcknowledgement, OrderLocator,
    OrderSide, OrderState, PairMarketKind, PositionKey, PositionSide, SubmitOrder,
};
use arb_ports::{AccountDataError, AccountEventSink, AccountSnapshotPort};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};
use tokio::{
    sync::{RwLock, mpsc, watch},
    time::Instant,
};

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AccountUpdate {
    pub account: AccountScope,
    pub revision: u64,
}

#[derive(Debug, Clone, Hash, Eq, PartialEq)]
pub struct PositionIntentToken {
    key: PositionKey,
    id: u64,
}

#[derive(Debug, Clone)]
pub struct ReconcileCheckpoint {
    account: AccountScope,
    born_before: u64,
    /// Wall-clock start of the REST request; see `cover_resolved_intents`.
    started_at: Instant,
    positions: HashMap<PositionKey, Admission>,
    balances: HashMap<BalanceKey, BalanceAdmission>,
    risks: HashMap<(AccountScope, MarketType), BalanceAdmission>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Admission {
    intent_revision: u64,
    authority_revision: u64,
    version: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default)]
struct BalanceAdmission {
    authority_revision: u64,
    version: Option<u64>,
}

#[derive(Debug, Clone)]
struct PendingIntent {
    id: u64,
    delta: Decimal,
    seed: AccountPosition,
    born_at: u64,
    cover_at: Option<u64>,
    order: PendingOrder,
}

/// Process-local card order registration. Account snapshots cannot resolve an unknown order.
#[derive(Debug, Clone)]
pub struct PendingOrder {
    pub token: PositionIntentToken,
    pub order: SubmitOrder,
    pub locator: OrderLocator,
    pub started_at: Instant,
    pub queried: bool,
    last_query_at: Option<Instant>,
    /// Consecutive original-order queries the venue answered with "no such order".
    not_found_streak: u32,
    pub resolved: bool,
    resolved_at: Option<Instant>,
    /// Submission attempts include the original order. Superseded identities remain
    /// queryable for audit, but no longer own the card's active pending descriptor.
    pub attempts: u32,
    pub superseded: bool,
}

impl PendingOrder {
    #[must_use]
    pub const fn account(&self) -> &AccountScope {
        &self.token.key.account
    }
}

#[derive(Debug, Clone, Default)]
struct PositionRecord {
    confirmed_spot_sold: Decimal,
    authoritative: Option<AccountPosition>,
    pending: Vec<PendingIntent>,
    intent_revision: u64,
    authority_revision: u64,
}

#[derive(Debug, Clone)]
struct BalanceRecord {
    authoritative: AccountBalance,
    authority_revision: u64,
}

#[derive(Debug, Clone)]
struct OrderRecord {
    authoritative: AccountOrderUpdate,
    authority_revision: u64,
}

#[derive(Default)]
struct MirrorState {
    positions: HashMap<PositionKey, PositionRecord>,
    balances: HashMap<BalanceKey, BalanceRecord>,
    risks: HashMap<(AccountScope, MarketType), RiskRecord>,
    orders: HashMap<AccountOrderKey, OrderRecord>,
    clock: u64,
    next_intent_id: u64,
    account_revisions: HashMap<AccountScope, u64>,
    account_fact_revisions: HashMap<AccountScope, u64>,
    update_senders: HashMap<AccountScope, watch::Sender<AccountUpdate>>,
}

#[derive(Debug, Clone, Copy)]
enum AccountUpdateSource {
    LocalIntent,
    AuthoritativeFact,
}

#[derive(Debug, Clone)]
struct RiskRecord {
    authoritative: AccountRisk,
    authority_revision: u64,
}

/// Process-local account truth with order-bound optimistic intents and guarded REST reconcile.
///
/// Private stream frames update authoritative values immediately. Before an order is submitted,
/// the execution service installs an intent so another convergence iteration observes the
/// expected exposure. A full REST snapshot is admitted only when no newer intent/authority change
/// invalidated the request while it was in flight.
pub struct AccountMirror {
    pub strategy_positions: std::sync::Arc<crate::StrategyPositions>,
    pub forced_closes: crate::CardForcedCloses,
    state: RwLock<MirrorState>,
    fact_sender: mpsc::Sender<AccountFact>,
}

impl AccountMirror {
    #[must_use]
    pub fn new(fact_sender: mpsc::Sender<AccountFact>) -> Self {
        Self {
            strategy_positions: std::sync::Arc::default(),
            forced_closes: crate::CardForcedCloses::default(),
            state: RwLock::new(MirrorState::default()),
            fact_sender,
        }
    }

    #[must_use]
    pub fn with_strategy_positions(
        mut self,
        positions: std::sync::Arc<crate::StrategyPositions>,
    ) -> Self {
        self.strategy_positions = positions;
        self
    }

    pub async fn strategy_position(
        &self,
        id: &str,
        leg: &HedgingLeg,
        side: PositionSide,
    ) -> Option<AccountPosition> {
        self.strategy_position_for_transfer(id, leg, side, None)
            .await
    }

    pub async fn strategy_position_for_transfer(
        &self,
        id: &str,
        leg: &HedgingLeg,
        side: PositionSide,
        transfer: Option<arb_domain::CardTransferMode>,
    ) -> Option<AccountPosition> {
        self.strategy_position_for_transfer_with_capabilities(id, leg, side, transfer, None)
            .await
    }

    /// Maps a strategy leg using the discovered native instrument kind. This matters for products
    /// that share a market type but use a different exchange position mode, such as Bybit dated
    /// linear delivery contracts using one-way positions.
    pub async fn strategy_position_for_transfer_with_metadata(
        &self,
        id: &str,
        leg: &HedgingLeg,
        side: PositionSide,
        transfer: Option<arb_domain::CardTransferMode>,
        metadata: &InstrumentMetadata,
    ) -> Option<AccountPosition> {
        self.strategy_position_for_transfer_with_capabilities(
            id,
            leg,
            side,
            transfer,
            arb_domain::arbitern_market_capabilities_for_instrument(metadata),
        )
        .await
    }

    async fn strategy_position_for_transfer_with_capabilities(
        &self,
        id: &str,
        leg: &HedgingLeg,
        side: PositionSide,
        transfer: Option<arb_domain::CardTransferMode>,
        capabilities: Option<arb_domain::MarketCapabilities>,
    ) -> Option<AccountPosition> {
        let account = AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        };
        if self.account_fact_revision(&account).await == 0 {
            return None;
        }
        let mut position = self
            .strategy_positions
            .position(
                id,
                leg,
                if side == PositionSide::Short {
                    arb_domain::EpisodeLeg::Short
                } else {
                    arb_domain::EpisodeLeg::Long
                },
            )
            .await;
        let side = transfer.map_or(side, arb_domain::CardTransferMode::position_side);
        position.key.side = side;
        let requires_hedge = capabilities
            .or_else(|| arb_domain::arbitern_market_capabilities(leg.venue, leg.market_type))
            .is_some_and(|capability| capability.requires_hedge_mode);
        if !requires_hedge {
            position.key.side = PositionSide::OneWay;
            position.net_side = Some(if side == PositionSide::Short {
                OrderSide::Sell
            } else {
                OrderSide::Buy
            });
        }
        Some(position)
    }

    /// Reinstall only original unresolved identities; the ordinary repair scanner queries them
    /// after product initialization. No replacement client ID or inferred card assignment is made.
    pub async fn restore_owned_order_intents(&self) {
        for (account, order, venue_order_id) in self.strategy_positions.unresolved_orders().await {
            let Some(owner) = self.strategy_positions.order_owner(&account, &order).await else {
                continue;
            };
            let increasing =
                if PairMarketKind::from_market_type(order.market_type) == PairMarketKind::Spot {
                    order.side == OrderSide::Buy
                } else {
                    owner.opening
                };
            let delta = if increasing {
                order.quantity
            } else {
                -order.quantity
            };
            let seed = AccountPosition {
                key: PositionKey {
                    account,
                    market_type: order.market_type,
                    instrument: order.instrument.clone(),
                    side: order.position_side,
                },
                quantity: Decimal::ZERO,
                net_side: None,
                entry_price: None,
                liquidation_price: None,
                leverage: None,
                risk_metrics: Vec::new(),
                source_version: None,
                observed_at_ns: 0,
                source: "restored-order-ownership".into(),
            };
            if let Some(token) = self.begin_order_intent(seed, delta, order, None).await
                && let Some(pending) = pending_order_mut(&mut *self.state.write().await, &token)
            {
                pending.locator.venue_order_id = venue_order_id;
            }
        }
    }

    /// Account availability and card ownership are separate quantities. Reserve the other cards'
    /// confirmed shares before reducing this card; unexplained account deficits are not reassigned.
    pub async fn account_leg_quantity(
        &self,
        leg: &HedgingLeg,
        side: PositionSide,
        base_asset: &str,
    ) -> Decimal {
        let account = AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        };
        if PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot
            && side == PositionSide::Long
            && let Some(balance) = self.balances(&account).await.into_iter().find(|balance| {
                balance.key.market_type == leg.market_type
                    && balance.key.asset.eq_ignore_ascii_case(base_asset)
            })
        {
            return balance.available;
        }
        self.positions(&account)
            .await
            .into_iter()
            .filter(|position| {
                position.key.market_type == leg.market_type
                    && position.key.instrument == leg.instrument
                    && (position.key.side == side || position.key.side == PositionSide::OneWay)
                    && position.matches_direction(side)
            })
            .map(|position| position.quantity)
            .sum()
    }

    pub async fn subscribe(&self, account: &AccountScope) -> watch::Receiver<AccountUpdate> {
        let mut state = self.state.write().await;
        let revision = *state.account_revisions.get(account).unwrap_or(&0);
        state
            .update_senders
            .entry(account.clone())
            .or_insert_with(|| {
                let (sender, _receiver) = watch::channel(AccountUpdate {
                    account: account.clone(),
                    revision,
                });
                sender
            })
            .subscribe()
    }

    /// Latest admitted account revision; zero means no snapshot or private frame has arrived.
    pub async fn account_revision(&self, account: &AccountScope) -> u64 {
        *self
            .state
            .read()
            .await
            .account_revisions
            .get(account)
            .unwrap_or(&0)
    }

    /// Latest authoritative account-fact revision, excluding local optimistic Intent changes.
    ///
    /// Event-driven convergence uses this generation to distinguish a private/REST fact that can
    /// change the next decision from its own `begin_order_intent`/settlement notifications.
    pub async fn account_fact_revision(&self, account: &AccountScope) -> u64 {
        *self
            .state
            .read()
            .await
            .account_fact_revisions
            .get(account)
            .unwrap_or(&0)
    }

    /// Publishes a durable external fact that changed downstream Hedging state without directly
    /// replacing a mirrored position/balance/order row (for example a projected liquidation Fill).
    pub async fn notify_authoritative_fact(&self, account: &AccountScope) {
        let mut state = self.state.write().await;
        publish_update(&mut state, account, AccountUpdateSource::AuthoritativeFact);
    }

    /// Confirmed strategy sales minus buybacks, independent of wallet inventory. Unknown orders
    /// remain fenced by the existing pending Intent; only a terminal confirmation changes this
    /// quantity. The `OneWay` key is retained so wallet authority can cover the original Intent.
    pub async fn spot_sold_position(&self, leg: &HedgingLeg) -> Option<AccountPosition> {
        if PairMarketKind::from_market_type(leg.market_type) != PairMarketKind::Spot {
            return None;
        }
        let key = spot_position_key(leg);
        let state = self.state.read().await;
        if state
            .account_revisions
            .get(&key.account)
            .copied()
            .unwrap_or(0)
            == 0
        {
            return None;
        }
        let record = state.positions.get(&key);
        let authority = record.and_then(|record| record.authoritative.as_ref());
        Some(AccountPosition {
            key,
            quantity: record.map_or(Decimal::ZERO, |record| record.confirmed_spot_sold),
            net_side: None,
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            risk_metrics: Vec::new(),
            source_version: authority.and_then(|position| position.source_version),
            observed_at_ns: authority.map_or(0, |position| position.observed_at_ns),
            source: "confirmed-spot-sales".into(),
        })
    }

    /// Seed the process-local sold amount from the existing Open Episode before workers start.
    /// Ordinary account snapshots must never replace it with the remaining wallet balance.
    pub async fn restore_spot_sold(&self, leg: &HedgingLeg, quantity: Decimal) {
        if PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot {
            self.state
                .write()
                .await
                .positions
                .entry(spot_position_key(leg))
                .or_default()
                .confirmed_spot_sold = quantity.max(Decimal::ZERO);
        }
    }

    /// Returns venue-authoritative quantity plus all unsettled local order intents.
    pub async fn position(&self, key: &PositionKey) -> Option<AccountPosition> {
        let state = self.state.read().await;
        effective_position(state.positions.get(key))
    }

    pub async fn authoritative_position(&self, key: &PositionKey) -> Option<AccountPosition> {
        self.state
            .read()
            .await
            .positions
            .get(key)
            .and_then(|record| record.authoritative.clone())
    }

    /// Returns only venue-authoritative positions for one account, excluding optimistic intents.
    pub async fn authoritative_positions(&self, account: &AccountScope) -> Vec<AccountPosition> {
        self.state
            .read()
            .await
            .positions
            .iter()
            .filter(|(key, _)| &key.account == account)
            .filter_map(|(_, record)| record.authoritative.clone())
            .collect()
    }

    /// Reports whether any local order intent still owns exposure for an exact account product and
    /// instrument. Pair-lock release uses this broader instrument scope so hedge-mode side aliases
    /// cannot make an in-flight order look settled.
    pub async fn has_pending_position_intents(
        &self,
        account: &AccountScope,
        market_type: MarketType,
        instrument: &str,
    ) -> bool {
        self.any_position_intent(account, market_type, instrument, |_| true)
            .await
    }

    /// Orders without a terminal result only. A resolved intent merely awaits account coverage
    /// and must not block a caller that sizes its orders independently of this mirror.
    pub async fn has_unresolved_position_intents(
        &self,
        account: &AccountScope,
        market_type: MarketType,
        instrument: &str,
    ) -> bool {
        self.any_position_intent(account, market_type, instrument, |order| !order.resolved)
            .await
    }

    async fn any_position_intent(
        &self,
        account: &AccountScope,
        market_type: MarketType,
        instrument: &str,
        matches: impl Fn(&PendingOrder) -> bool,
    ) -> bool {
        self.state
            .read()
            .await
            .positions
            .iter()
            .any(|(key, record)| {
                &key.account == account
                    && key.market_type == market_type
                    && key.instrument == instrument
                    && record.pending.iter().any(|intent| matches(&intent.order))
            })
    }

    pub async fn has_pending_strategy_intents(&self, id: &str) -> bool {
        let orders: Vec<_> = self
            .state
            .read()
            .await
            .positions
            .iter()
            .flat_map(|(key, record)| {
                record
                    .pending
                    .iter()
                    .map(|intent| (key.account.clone(), intent.order.order.clone()))
            })
            .collect();
        for (account, order) in orders {
            if self
                .strategy_positions
                .order_owner(&account, &order)
                .await
                .is_some_and(|owner| owner.hedging == id)
            {
                return true;
            }
        }
        false
    }

    pub async fn positions(&self, account: &AccountScope) -> Vec<AccountPosition> {
        self.state
            .read()
            .await
            .positions
            .iter()
            .filter(|(key, _)| &key.account == account)
            .filter_map(|(_, record)| effective_position(Some(record)))
            .collect()
    }

    pub async fn balances(&self, account: &AccountScope) -> Vec<AccountBalance> {
        self.state
            .read()
            .await
            .balances
            .iter()
            .filter(|(key, _)| &key.account == account)
            .map(|(_, record)| record.authoritative.clone())
            .collect()
    }

    /// Returns the latest authoritative available balance for one account product and asset.
    /// Asset comparison is case-insensitive because catalog and private-account APIs do not all
    /// preserve the same symbol casing.
    pub async fn available_balance(
        &self,
        account: &AccountScope,
        market_type: MarketType,
        asset: &str,
    ) -> Option<Decimal> {
        self.state
            .read()
            .await
            .balances
            .iter()
            .find(|(key, _)| {
                &key.account == account
                    && key.market_type == market_type
                    && key.asset.eq_ignore_ascii_case(asset)
            })
            .map(|(_, record)| record.authoritative.available.max(Decimal::ZERO))
    }

    /// Returns native risk observations without the legacy Formula signal's clamping.
    pub async fn account_risk(
        &self,
        account: &AccountScope,
        market_type: MarketType,
    ) -> Option<AccountRisk> {
        self.state
            .read()
            .await
            .risks
            .get(&(account.clone(), market_type))
            .map(|record| record.authoritative.clone())
    }

    /// Product shutdown drops only presentation metadata, never positions or pending Intents.
    pub async fn invalidate_risk_metrics(&self, account: &AccountScope, market_type: MarketType) {
        let mut state = self.state.write().await;
        for (key, record) in &mut state.positions {
            if &key.account == account
                && key.market_type == market_type
                && let Some(position) = record.authoritative.as_mut()
            {
                position.risk_metrics.clear();
            }
        }
        if let Some(risk) = state.risks.get_mut(&(account.clone(), market_type)) {
            risk.authoritative.risk_metrics.clear();
        }
    }

    /// A native funds refusal disproves the cached capacity. Background account refresh is
    /// the only owner that can replenish it; reducing positions never consumes this budget.
    pub async fn invalidate_available_margin(&self, account: &AccountScope) {
        let mut state = self.state.write().await;
        for ((scope, _), risk) in &mut state.risks {
            if scope == account {
                risk.authority_revision = risk.authority_revision.saturating_add(1);
                for metric in &mut risk.authoritative.risk_metrics {
                    if metric.kind == arb_domain::RiskMetricKind::AvailableMargin {
                        metric.value = None;
                    }
                }
            }
        }
    }

    /// Legacy Formula compatibility signal; presentation must use the unclamped risk metrics.
    pub async fn account_liquidation_probability(
        &self,
        account: &AccountScope,
        market_type: MarketType,
    ) -> Option<Decimal> {
        self.state
            .read()
            .await
            .risks
            .get(&(account.clone(), market_type))
            .and_then(|record| record.authoritative.liquidation_probability)
    }

    pub async fn order(&self, key: &AccountOrderKey) -> Option<AccountOrderUpdate> {
        self.state
            .read()
            .await
            .orders
            .get(key)
            .map(|record| record.authoritative.clone())
    }

    pub async fn orders(&self, account: &AccountScope) -> Vec<AccountOrderUpdate> {
        self.state
            .read()
            .await
            .orders
            .iter()
            .filter(|(key, _)| &key.account == account)
            .map(|(_, record)| record.authoritative.clone())
            .collect()
    }

    /// Registers before submission. A card retry replaces the active descriptor while keeping
    /// the previous identity queryable; late facts still reconcile the original order.
    pub async fn begin_order_intent(
        &self,
        seed: AccountPosition,
        delta: Decimal,
        order: SubmitOrder,
        retry: Option<&PositionIntentToken>,
    ) -> Option<PositionIntentToken> {
        let mut state = self.state.write().await;
        let attempts = if let Some(previous) = retry {
            if previous.key != seed.key {
                return None;
            }
            let pending = pending_order_mut(&mut state, previous)?;
            if pending.resolved
                || pending.superseded
                || pending.order.client_order_id == order.client_order_id
            {
                return None;
            }
            pending.superseded = true;
            pending.attempts.saturating_add(1)
        } else {
            1
        };
        state.clock = state.clock.saturating_add(1);
        state.next_intent_id = state.next_intent_id.saturating_add(1);
        let token = PositionIntentToken {
            key: seed.key.clone(),
            id: state.next_intent_id,
        };
        let born_at = state.clock;
        let locator = OrderLocator {
            venue: order.venue,
            market_type: order.market_type,
            instrument: order.instrument.clone(),
            client_order_id: order.client_order_id.clone(),
            venue_order_id: None,
        };
        let record = state.positions.entry(seed.key.clone()).or_default();
        record.pending.push(PendingIntent {
            id: token.id,
            delta,
            seed: seed.clone(),
            born_at,
            cover_at: None,
            order: PendingOrder {
                token: token.clone(),
                order,
                locator,
                started_at: Instant::now(),
                queried: false,
                last_query_at: None,
                not_found_streak: 0,
                resolved: false,
                resolved_at: None,
                attempts,
                superseded: false,
            },
        });
        record.intent_revision = record.intent_revision.saturating_add(1);
        publish_update(
            &mut state,
            &token.key.account,
            AccountUpdateSource::LocalIntent,
        );
        Some(token)
    }

    /// Original pending resources survive card disable/removal and remain queryable.
    pub async fn pending_order_legs(&self) -> Vec<HedgingLeg> {
        self.state
            .read()
            .await
            .positions
            .iter()
            .filter(|(_, record)| !record.pending.is_empty())
            .map(|(key, _)| HedgingLeg {
                venue: key.account.venue,
                account_id: key.account.account_id.clone(),
                market_type: key.market_type,
                instrument: key.instrument.clone(),
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    }

    pub async fn pending_orders(
        &self,
        account: &AccountScope,
        market: MarketType,
        instrument: &str,
    ) -> Vec<PendingOrder> {
        self.state
            .read()
            .await
            .positions
            .iter()
            .filter(|(key, _)| {
                &key.account == account && key.market_type == market && key.instrument == instrument
            })
            .flat_map(|(_, record)| record.pending.iter().map(|intent| intent.order.clone()))
            .collect()
    }

    /// Only unresolved, current descriptors block the next card calculation. Confirmed
    /// fill deltas awaiting account coverage and superseded requests remain accounting facts.
    pub async fn active_strategy_orders(&self, id: &str) -> Vec<PendingOrder> {
        let pending: Vec<_> = self
            .state
            .read()
            .await
            .positions
            .values()
            .flat_map(|record| record.pending.iter())
            .filter(|intent| !intent.order.resolved && !intent.order.superseded)
            .map(|intent| intent.order.clone())
            .collect();
        let mut owned = Vec::new();
        for pending in pending {
            if self
                .strategy_positions
                .order_owner(&pending.token.key.account, &pending.order)
                .await
                .is_some_and(|owner| owner.hedging == id)
            {
                owned.push(pending);
            }
        }
        owned
    }

    /// Remove only identities explicitly retired after a verified manual liquidation.
    /// Ordinary account snapshots never call this operation.
    pub async fn retire_strategy_orders(&self, orders: &[PendingOrder]) {
        let mut state = self.state.write().await;
        for order in orders {
            if let Some(record) = state.positions.get_mut(&order.token.key) {
                record.pending.retain(|intent| intent.id != order.token.id);
            }
        }
    }

    /// Risk recovery clears active card descriptors once, while old identities stay queryable.
    pub async fn supersede_strategy_orders(&self, orders: &[PendingOrder]) {
        let mut state = self.state.write().await;
        for order in orders {
            if let Some(pending) = pending_order_mut(&mut state, &order.token) {
                pending.superseded = true;
            }
        }
    }

    /// Rate-limit original-order queries on the existing repair scanner. Confirmed fills request
    /// an account refresh per check interval until covered; an unknown response is queried again
    /// without replacing its identity.
    pub async fn claim_order_query(
        &self,
        token: &PositionIntentToken,
        expected_resolved: bool,
    ) -> bool {
        let mut state = self.state.write().await;
        let Some(order) = pending_order_mut(&mut state, token) else {
            return false;
        };
        // A resolved intent keeps asking for a snapshot until one covers it: the first request
        // may start before the venue's REST position reflects the fill.
        if order.resolved != expected_resolved
            || (order.queried
                && order.last_query_at.is_some_and(|last| {
                    last.elapsed()
                        < crate::card_order_check_delay(order.order.venue, order.order.market_type)
                }))
        {
            return false;
        }
        order.queried = true;
        order.last_query_at = Some(Instant::now());
        true
    }

    /// Records one original-order query answer and returns how many consecutive answers were
    /// the venue's "no such order". Any other answer, including a transport error, resets it.
    pub async fn note_order_lookup(&self, token: &PositionIntentToken, not_found: bool) -> u32 {
        let mut state = self.state.write().await;
        let Some(order) = pending_order_mut(&mut state, token) else {
            return 0;
        };
        order.not_found_streak = if not_found {
            order.not_found_streak.saturating_add(1)
        } else {
            0
        };
        order.not_found_streak
    }

    pub async fn acknowledge_order(&self, token: &PositionIntentToken, ack: &OrderAcknowledgement) {
        let mut state = self.state.write().await;
        let Some(order) = pending_order_mut(&mut state, token) else {
            return;
        };
        if order.order.venue != ack.venue
            || order.order.market_type != ack.market_type
            || order.order.instrument != ack.instrument
            || order.order.client_order_id != ack.client_order_id
            || !order.order.order_type.accepts_filled_quantity(
                order.order.quantity,
                order.order.quote_quantity,
                ack.immediately_filled,
            )
        {
            return;
        }
        order.locator.venue_order_id =
            (!ack.venue_order_id.is_empty()).then(|| ack.venue_order_id.clone());
        self.strategy_positions
            .acknowledge(
                &token.key.account,
                ack,
                crate::strategy_positions::timestamp_ns(),
            )
            .await;
        // A positive partial ACK is not a terminal order state. Full fills can be settled directly.
        if ack.immediately_filled >= order.order.quantity {
            settle_intent(&mut state, token, ack.immediately_filled, None);
        }
    }

    pub async fn confirm_order(&self, token: &PositionIntentToken, order: &OrderState) {
        if order.filled_quantity < Decimal::ZERO {
            return;
        }
        let valid = self
            .state
            .read()
            .await
            .positions
            .get(&token.key)
            .and_then(|record| record.pending.iter().find(|intent| intent.id == token.id))
            .is_some_and(|intent| {
                !intent.order.resolved
                    && intent.order.locator.venue == order.locator.venue
                    && intent.order.locator.market_type == order.locator.market_type
                    && intent.order.locator.instrument == order.locator.instrument
                    && intent.order.locator.client_order_id == order.locator.client_order_id
                    && intent
                        .order
                        .locator
                        .venue_order_id
                        .as_ref()
                        .is_none_or(|known| order.locator.venue_order_id.as_ref() == Some(known))
                    && intent.order.order.order_type.accepts_filled_quantity(
                        intent.order.order.quantity,
                        intent.order.order.quote_quantity,
                        order.filled_quantity,
                    )
            });
        if valid {
            self.strategy_positions
                .confirm(
                    arb_domain::OrderStateFact::from_recovery(
                        token.key.account.clone(),
                        order.clone(),
                    ),
                    crate::strategy_positions::timestamp_ns(),
                )
                .await;
            if order.status.is_terminal() {
                self.settle_position_intent(token, order.filled_quantity, order.source_version)
                    .await;
            }
        }
    }

    /// Settles a submitted intent with the amount known to have executed.
    ///
    /// If `cover_version` is present and the mirror already contains that version (or newer), the
    /// intent is removed immediately. Otherwise the optimistic delta remains at the clipped filled
    /// amount until a private event or REST frame covers it.
    pub async fn settle_position_intent(
        &self,
        token: &PositionIntentToken,
        executed_quantity: Decimal,
        cover_version: Option<u64>,
    ) {
        let mut state = self.state.write().await;
        settle_intent(&mut state, token, executed_quantity, cover_version);
    }

    /// Captures the admission generations immediately before a REST snapshot request.
    pub async fn begin_reconcile(&self, account: &AccountScope) -> ReconcileCheckpoint {
        let state = self.state.read().await;
        let positions = state
            .positions
            .iter()
            .filter(|(key, _)| &key.account == account)
            .map(|(key, record)| {
                (
                    key.clone(),
                    Admission {
                        intent_revision: record.intent_revision,
                        authority_revision: record.authority_revision,
                        version: record
                            .authoritative
                            .as_ref()
                            .and_then(|position| position.source_version),
                    },
                )
            })
            .collect();
        let balances = state
            .balances
            .iter()
            .filter(|(key, _)| &key.account == account)
            .map(|(key, record)| {
                (
                    key.clone(),
                    BalanceAdmission {
                        authority_revision: record.authority_revision,
                        version: record.authoritative.source_version,
                    },
                )
            })
            .collect();
        let risks = state
            .risks
            .iter()
            .filter(|((scope, _), _)| scope == account)
            .map(|(key, record)| {
                (
                    key.clone(),
                    BalanceAdmission {
                        authority_revision: record.authority_revision,
                        version: record.authoritative.source_version,
                    },
                )
            })
            .collect();
        ReconcileCheckpoint {
            account: account.clone(),
            born_before: state.clock,
            started_at: Instant::now(),
            positions,
            balances,
            risks,
        }
    }

    /// Fetches and applies one full REST account set under a pre-fetch admission checkpoint.
    ///
    /// # Errors
    ///
    /// Returns an Adapter query error or a snapshot/account identity validation error.
    pub async fn reconcile_from(
        &self,
        port: &dyn AccountSnapshotPort,
        request: &AccountSnapshotRequest,
    ) -> Result<(), AccountDataError> {
        let checkpoint = self.begin_reconcile(&request.account).await;
        let snapshot = port.fetch_snapshot(request).await?;
        self.reconcile_snapshot(checkpoint, snapshot).await
    }

    /// Applies a complete snapshot, clearing missing values only when the in-flight request is
    /// still admissible for that individual key.
    ///
    /// # Errors
    ///
    /// Returns [`AccountDataError::InvalidRequest`] when the snapshot contains another account.
    #[allow(clippy::too_many_lines)]
    pub async fn reconcile_snapshot(
        &self,
        checkpoint: ReconcileCheckpoint,
        snapshot: AccountSnapshot,
    ) -> Result<(), AccountDataError> {
        if checkpoint.account != snapshot.account {
            return Err(AccountDataError::InvalidRequest(
                "snapshot account does not match reconcile checkpoint".into(),
            ));
        }
        let covered_positions: HashSet<_> = snapshot.covered_positions.iter().cloned().collect();
        let covered_balance_markets: HashSet<_> =
            snapshot.covered_balance_markets.iter().copied().collect();
        if covered_positions.is_empty() && covered_balance_markets.is_empty() {
            return Err(AccountDataError::InvalidRequest(
                "snapshot must declare position or balance coverage".into(),
            ));
        }
        let mut state = self.state.write().await;
        let mut seen_positions = HashSet::new();
        let mut rest_quantities = HashMap::new();
        for position in snapshot.positions {
            if position.key.account != checkpoint.account {
                return Err(AccountDataError::InvalidRequest(
                    "snapshot contains a position for another account".into(),
                ));
            }
            let position_coverage = arb_domain::AccountInstrumentKey {
                market_type: position.key.market_type,
                instrument: position.key.instrument.clone(),
            };
            if !covered_positions.contains(&position_coverage) {
                return Err(AccountDataError::InvalidRequest(
                    "snapshot position is outside declared market coverage".into(),
                ));
            }
            seen_positions.insert(position.key.clone());
            rest_quantities.insert(position.key.clone(), position.quantity);
            if position_admitted(&state, &checkpoint, &position.key, position.source_version) {
                apply_authoritative_position(&mut state, position, checkpoint.born_before);
            }
        }

        let mut missing_positions: HashSet<_> = state
            .positions
            .keys()
            .filter(|key| {
                key.account == checkpoint.account
                    && covered_positions.contains(&arb_domain::AccountInstrumentKey {
                        market_type: key.market_type,
                        instrument: key.instrument.clone(),
                    })
                    && !seen_positions.contains(*key)
            })
            .cloned()
            .collect();
        // Full instrument coverage also confirms an absent hedge side on the first snapshot.
        // Do not create directional aliases for a one-way ledger, or infer absence from a WS
        // delta. The same checkpoint admission below protects these zeros from in-flight facts.
        for key in &seen_positions {
            let side = match key.side {
                PositionSide::Long => PositionSide::Short,
                PositionSide::Short => PositionSide::Long,
                PositionSide::OneWay => continue,
            };
            let missing = PositionKey {
                side,
                ..key.clone()
            };
            let net = PositionKey {
                side: PositionSide::OneWay,
                ..key.clone()
            };
            if !seen_positions.contains(&missing) && !seen_positions.contains(&net) {
                missing_positions.insert(missing);
            }
        }
        for key in missing_positions {
            rest_quantities.insert(key.clone(), Decimal::ZERO);
            if !position_admitted(&state, &checkpoint, &key, None) {
                continue;
            }
            let obsolete_ledger = match key.side {
                PositionSide::OneWay => {
                    [PositionSide::Long, PositionSide::Short]
                        .into_iter()
                        .any(|side| {
                            seen_positions.contains(&PositionKey {
                                side,
                                ..key.clone()
                            })
                        })
                }
                PositionSide::Long | PositionSide::Short => seen_positions.contains(&PositionKey {
                    side: PositionSide::OneWay,
                    ..key.clone()
                }),
            };
            apply_authoritative_position(
                &mut state,
                AccountPosition {
                    key: key.clone(),
                    net_side: None,
                    quantity: Decimal::ZERO,
                    entry_price: None,
                    liquidation_price: None,
                    leverage: None,
                    risk_metrics: Vec::new(),
                    source_version: None,
                    observed_at_ns: snapshot.observed_at_ns,
                    source: snapshot.source.clone(),
                },
                checkpoint.born_before,
            );
            // A new net ledger must not be hidden behind a retired directional zero (or vice
            // versa). Only retire an absent alias after its normal full-set admission/settlement.
            if obsolete_ledger
                && state
                    .positions
                    .get(&key)
                    .is_some_and(|record| record.pending.is_empty())
            {
                if let Some(position) = state
                    .positions
                    .get(&key)
                    .and_then(|record| record.authoritative.as_ref())
                {
                    self.strategy_positions.observe_position(position).await;
                }
                state.positions.remove(&key);
            }
        }
        cover_resolved_intents(&mut state, &checkpoint, &rest_quantities);

        let mut seen_balances = HashSet::new();
        for balance in snapshot.balances {
            if balance.key.account != checkpoint.account {
                return Err(AccountDataError::InvalidRequest(
                    "snapshot contains a balance for another account".into(),
                ));
            }
            if !covered_balance_markets.contains(&balance.key.market_type) {
                return Err(AccountDataError::InvalidRequest(
                    "snapshot balance is outside declared market coverage".into(),
                ));
            }
            seen_balances.insert(balance.key.clone());
            if balance_admitted(&state, &checkpoint, &balance.key, balance.source_version) {
                apply_authoritative_balance(&mut state, balance);
            }
        }
        let existing_balances: Vec<_> = state
            .balances
            .keys()
            .filter(|key| {
                key.account == checkpoint.account
                    && covered_balance_markets.contains(&key.market_type)
                    && !seen_balances.contains(*key)
            })
            .cloned()
            .collect();
        for key in existing_balances {
            if !balance_admitted(&state, &checkpoint, &key, None) {
                continue;
            }
            if let Some(record) = state.balances.get_mut(&key) {
                record.authoritative.total = Decimal::ZERO;
                record.authoritative.available = Decimal::ZERO;
                record.authoritative.source_version = None;
                record.authoritative.observed_at_ns = snapshot.observed_at_ns;
                record.authoritative.source.clone_from(&snapshot.source);
                record.authority_revision = record.authority_revision.saturating_add(1);
            }
        }
        for risk in snapshot.risks {
            if risk.account != checkpoint.account {
                return Err(AccountDataError::InvalidRequest(
                    "snapshot contains account risk for another account".into(),
                ));
            }
            if !covered_balance_markets.contains(&risk.market_type)
                && !covered_positions
                    .iter()
                    .any(|key| key.market_type == risk.market_type)
            {
                return Err(AccountDataError::InvalidRequest(
                    "snapshot account risk is outside declared market coverage".into(),
                ));
            }
            let key = (risk.account.clone(), risk.market_type);
            if risk_admitted(&state, &checkpoint, &key, risk.source_version) {
                apply_authoritative_risk(&mut state, risk);
            }
        }
        publish_update(
            &mut state,
            &checkpoint.account,
            AccountUpdateSource::AuthoritativeFact,
        );
        for position in state
            .positions
            .values()
            .filter_map(|record| record.authoritative.as_ref())
            .filter(|position| position.key.account == checkpoint.account)
        {
            self.strategy_positions.observe_position(position).await;
        }
        Ok(())
    }

    pub async fn apply_position_frame(&self, position: AccountPosition) {
        let account = position.key.account.clone();
        let key = position.key.clone();
        let mut state = self.state.write().await;
        let born_before = state.clock;
        apply_authoritative_position(&mut state, position, born_before);
        if let Some(position) = state
            .positions
            .get(&key)
            .and_then(|record| record.authoritative.as_ref())
        {
            self.strategy_positions.observe_position(position).await;
        }
        publish_update(&mut state, &account, AccountUpdateSource::AuthoritativeFact);
    }

    pub async fn apply_balance_frame(&self, balance: AccountBalance) {
        let account = balance.key.account.clone();
        let mut state = self.state.write().await;
        apply_authoritative_balance(&mut state, balance);
        publish_update(&mut state, &account, AccountUpdateSource::AuthoritativeFact);
    }

    pub async fn apply_risk_frame(&self, risk: AccountRisk) {
        let account = risk.account.clone();
        let mut state = self.state.write().await;
        apply_authoritative_risk(&mut state, risk);
        publish_update(&mut state, &account, AccountUpdateSource::AuthoritativeFact);
    }

    pub async fn apply_order_frame(&self, order: AccountOrderUpdate) {
        self.strategy_positions
            .observe(&AccountFact::Order(order.clone()))
            .await;
        if order.requested_quantity < Decimal::ZERO
            || order.filled_quantity < Decimal::ZERO
            || order.filled_quantity > order.requested_quantity
        {
            return;
        }
        let account = order.key.account.clone();
        let mut state = self.state.write().await;
        let should_apply = state.orders.get(&order.key).is_none_or(|current| {
            !matches!(
                (order.source_version, current.authoritative.source_version),
                (Some(new), Some(old)) if new < old
            )
        });
        if !should_apply {
            return;
        }
        let authority_revision = state
            .orders
            .get(&order.key)
            .map_or(1, |record| record.authority_revision.saturating_add(1));
        let matching_intents = state
            .positions
            .iter()
            .filter(|(key, _)| {
                key.account == account
                    && key.market_type == order.key.market_type
                    && key.instrument == order.key.instrument
            })
            .flat_map(|(_, record)| record.pending.iter())
            .filter_map(|intent| {
                let pending = &intent.order;
                let identity_matches = order.client_order_id.as_deref()
                    == Some(pending.order.client_order_id.as_str())
                    || pending.locator.venue_order_id.as_ref() == Some(&order.key.venue_order_id);
                identity_matches.then(|| {
                    (
                        pending.token.clone(),
                        pending.order.order_type.accepts_filled_quantity(
                            pending.order.quantity,
                            pending.order.quote_quantity,
                            order.filled_quantity,
                        ),
                        pending.resolved,
                    )
                })
            })
            .collect::<Vec<_>>();
        if matching_intents.iter().any(|(_, accepted, _)| !accepted) {
            return;
        }
        let terminal = (order.status.is_terminal()
            && !retains_zero_fill_terminal(
                order.key.account.venue,
                order.key.market_type,
                order.filled_quantity,
            ))
        .then(|| {
            matching_intents
                .into_iter()
                .filter_map(|(token, _, resolved)| (!resolved).then_some(token))
                .collect::<Vec<_>>()
        });
        let filled = order.filled_quantity;
        let version = order.source_version;
        state.orders.insert(
            order.key.clone(),
            OrderRecord {
                authoritative: order,
                authority_revision,
            },
        );
        publish_update(&mut state, &account, AccountUpdateSource::AuthoritativeFact);
        for token in terminal.into_iter().flatten() {
            settle_intent(&mut state, &token, filled, version);
        }
    }
}

// Preserve terminal zero-fill orders on Binance Spot so retry callbacks can observe them.
fn retains_zero_fill_terminal(
    venue: arb_domain::Venue,
    market: MarketType,
    filled: Decimal,
) -> bool {
    arb_domain::product_execution_policy(venue, market).retain_zero_fill_terminal
        && filled <= Decimal::ZERO
}

fn spot_position_key(leg: &HedgingLeg) -> PositionKey {
    PositionKey {
        account: AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        },
        market_type: leg.market_type,
        instrument: leg.instrument.clone(),
        side: PositionSide::OneWay,
    }
}

fn settle_intent(
    state: &mut MirrorState,
    token: &PositionIntentToken,
    executed_quantity: Decimal,
    cover_version: Option<u64>,
) {
    state.clock = state.clock.saturating_add(1);
    let state_clock = state.clock;
    let Some(record) = state.positions.get_mut(&token.key) else {
        return;
    };
    let Some(index) = record
        .pending
        .iter()
        .position(|intent| intent.id == token.id)
    else {
        return;
    };
    if record.pending[index].order.resolved {
        return;
    }
    let original = record.pending[index].delta;
    let submitted = &record.pending[index].order.order;
    let clipped = if submitted.order_type == arb_domain::OrderType::Market
        && submitted.quote_quantity.is_some()
    {
        executed_quantity.abs()
    } else {
        executed_quantity.abs().min(original.abs())
    };
    let settled = if original.is_sign_negative() {
        -clipped
    } else {
        clipped
    };
    let order = &record.pending[index].order.order;
    // A Short opening is Sell/+delta; its buyback is Buy/-delta. Long Spot orders use the
    // opposite pairing and must not change the sold-leg quantity.
    if PairMarketKind::from_market_type(order.market_type) == PairMarketKind::Spot
        && matches!(
            (order.side, original.is_sign_positive()),
            (OrderSide::Sell, true) | (OrderSide::Buy, false)
        )
    {
        record.confirmed_spot_sold = (record.confirmed_spot_sold + settled).max(Decimal::ZERO);
    }
    record.pending[index].order.resolved = true;
    record.pending[index].order.resolved_at = Some(Instant::now());
    record.pending[index].order.queried = false;
    // A snapshot begun before this terminal fact must not erase its confirmed delta.
    record.pending[index].born_at = state_clock;
    record.intent_revision = record.intent_revision.saturating_add(1);
    if let Some(version) = cover_version {
        record.pending[index].cover_at = Some(version);
        if record
            .authoritative
            .as_ref()
            .and_then(|position| position.source_version)
            .is_some_and(|current| current >= version)
        {
            record.pending.remove(index);
            record.intent_revision = record.intent_revision.saturating_add(1);
            publish_update(state, &token.key.account, AccountUpdateSource::LocalIntent);
            return;
        }
    }

    if settled != original {
        if settled.is_zero() {
            record.pending.remove(index);
        } else {
            record.pending[index].delta = settled;
        }
        record.intent_revision = record.intent_revision.saturating_add(1);
    }
    publish_update(state, &token.key.account, AccountUpdateSource::LocalIntent);
}

fn pending_order_mut<'a>(
    state: &'a mut MirrorState,
    token: &PositionIntentToken,
) -> Option<&'a mut PendingOrder> {
    state
        .positions
        .get_mut(&token.key)?
        .pending
        .iter_mut()
        .find(|intent| intent.id == token.id)
        .map(|intent| &mut intent.order)
}

#[async_trait]
impl AccountEventSink for AccountMirror {
    async fn apply_account_event(&self, event: AccountEvent) -> Result<(), AccountDataError> {
        match event {
            AccountEvent::Position(position) => self.apply_position_frame(position).await,
            AccountEvent::Balance(balance) => self.apply_balance_frame(balance).await,
            AccountEvent::Risk(risk) => self.apply_risk_frame(risk).await,
            AccountEvent::Order(order) => {
                self.apply_order_frame(order.clone()).await;
                self.fact_sender
                    .send(AccountFact::Order(order))
                    .await
                    .map_err(|_| AccountDataError::FactConsumerUnavailable)?;
            }
            AccountEvent::Fill(fill) => {
                self.forced_closes.observe(&fill).await;
                self.strategy_positions
                    .observe(&AccountFact::Fill(fill.clone()))
                    .await;
                self.fact_sender
                    .send(AccountFact::Fill(fill))
                    .await
                    .map_err(|_| AccountDataError::FactConsumerUnavailable)?;
            }
            AccountEvent::Funding(funding) => self
                .fact_sender
                .send(AccountFact::Funding(funding))
                .await
                .map_err(|_| AccountDataError::FactConsumerUnavailable)?,
        }
        Ok(())
    }
}

fn effective_position(record: Option<&PositionRecord>) -> Option<AccountPosition> {
    let record = record?;
    let mut value = record
        .authoritative
        .clone()
        .or_else(|| record.pending.first().map(|intent| intent.seed.clone()))?;
    value.quantity += record
        .pending
        .iter()
        .filter(|intent| !intent.order.superseded || intent.order.resolved)
        .map(|intent| intent.delta)
        .sum::<Decimal>();
    Some(value)
}

fn position_admitted(
    state: &MirrorState,
    checkpoint: &ReconcileCheckpoint,
    key: &PositionKey,
    incoming_version: Option<u64>,
) -> bool {
    let captured = checkpoint.positions.get(key).copied().unwrap_or_default();
    let current = state
        .positions
        .get(key)
        .map_or_else(Admission::default, |record| Admission {
            intent_revision: record.intent_revision,
            authority_revision: record.authority_revision,
            version: record
                .authoritative
                .as_ref()
                .and_then(|position| position.source_version),
        });
    if current.intent_revision != captured.intent_revision {
        return false;
    }
    current.authority_revision == captured.authority_revision
        || matches!((incoming_version, current.version), (Some(new), Some(old)) if new > old)
}

fn balance_admitted(
    state: &MirrorState,
    checkpoint: &ReconcileCheckpoint,
    key: &BalanceKey,
    incoming_version: Option<u64>,
) -> bool {
    let captured = checkpoint.balances.get(key).copied().unwrap_or_default();
    let current = state
        .balances
        .get(key)
        .map_or_else(BalanceAdmission::default, |record| BalanceAdmission {
            authority_revision: record.authority_revision,
            version: record.authoritative.source_version,
        });
    current.authority_revision == captured.authority_revision
        || matches!((incoming_version, current.version), (Some(new), Some(old)) if new > old)
}

fn risk_admitted(
    state: &MirrorState,
    checkpoint: &ReconcileCheckpoint,
    key: &(AccountScope, MarketType),
    incoming_version: Option<u64>,
) -> bool {
    let captured = checkpoint.risks.get(key).copied().unwrap_or_default();
    let current = state
        .risks
        .get(key)
        .map_or_else(BalanceAdmission::default, |record| BalanceAdmission {
            authority_revision: record.authority_revision,
            version: record.authoritative.source_version,
        });
    current.authority_revision == captured.authority_revision
        || matches!((incoming_version, current.version), (Some(new), Some(old)) if new > old)
}

fn apply_authoritative_position(
    state: &mut MirrorState,
    mut position: AccountPosition,
    born_before: u64,
) {
    let key = position.key.clone();
    let incoming_version = position.source_version;
    let record = state.positions.entry(key).or_default();
    let current_version = record
        .authoritative
        .as_ref()
        .and_then(|value| value.source_version);
    if matches!((incoming_version, current_version), (Some(new), Some(old)) if new < old) {
        return;
    }
    // Legacy adapters already supply liquidation price. Preserve its own observation when a
    // sparse WS position frame omits it; never refresh it with the new frame's timestamp.
    if !position
        .risk_metrics
        .iter()
        .any(|metric| metric.kind == arb_domain::RiskMetricKind::LiquidationPrice)
        && let Some(price) = position.liquidation_price
    {
        position.risk_metrics.push(arb_domain::RiskMetric::new(
            arb_domain::RiskMetricKind::LiquidationPrice,
            (price > Decimal::ZERO).then_some(price),
            position.observed_at_ns,
            &position.source,
        ));
    }
    if position.quantity.is_zero() {
        position.risk_metrics.clear();
    } else if let Some(old) = record.authoritative.as_ref()
        && !old.quantity.is_zero()
        && old.net_side == position.net_side
    {
        crate::account_risk::merge_risk_metrics(&mut position.risk_metrics, &old.risk_metrics);
    }
    record.authoritative = Some(position);
    record.authority_revision = record.authority_revision.saturating_add(1);
    // Repeated versions may carry new position truth but cannot cover a confirmed local delta.
    // Unknown orders are retained even on advance; only already-confirmed fills can be pruned.
    if !matches!((incoming_version, current_version), (Some(new), Some(old)) if new == old) {
        prune_covered_intents(record, incoming_version, born_before);
    }
}

/// REST coverage for confirmed deltas that no later position frame will cover.
///
/// Venue position versions are not comparable across sources: Binance/Aster REST rows carry the
/// position `updateTime`, which never exceeds the private-stream event time, so a fill whose
/// position frame arrived before its order result would stay pending until the position moved
/// again. A snapshot instead covers a resolved intent when (1) no intent on the key changed while
/// the request was in flight, (2) the request started at least one order-check interval after the
/// result was confirmed, so the venue's REST view includes the fill, and (3) the snapshot agrees
/// with the authoritative quantity. Unknown orders are never touched.
fn cover_resolved_intents(
    state: &mut MirrorState,
    checkpoint: &ReconcileCheckpoint,
    rest_quantities: &HashMap<PositionKey, Decimal>,
) {
    for (key, rest_quantity) in rest_quantities {
        let captured = checkpoint.positions.get(key).copied().unwrap_or_default();
        let Some(record) = state.positions.get_mut(key) else {
            continue;
        };
        if record.intent_revision != captured.intent_revision
            || record
                .authoritative
                .as_ref()
                .is_none_or(|position| position.quantity != *rest_quantity)
        {
            continue;
        }
        let before = record.pending.len();
        record.pending.retain(|intent| {
            let order = &intent.order;
            !(order.resolved
                && order.resolved_at.is_some_and(|at| {
                    checkpoint.started_at.saturating_duration_since(at)
                        >= crate::card_order_check_delay(order.order.venue, order.order.market_type)
                }))
        });
        if record.pending.len() != before {
            record.intent_revision = record.intent_revision.saturating_add(1);
        }
    }
}

fn prune_covered_intents(
    record: &mut PositionRecord,
    incoming_version: Option<u64>,
    born_before: u64,
) {
    let before = record.pending.len();
    record.pending.retain(|intent| {
        if !intent.order.resolved {
            return true;
        }
        match (intent.cover_at, incoming_version) {
            (Some(cover), Some(version)) => version < cover,
            _ => intent.born_at > born_before,
        }
    });
    if record.pending.len() != before {
        record.intent_revision = record.intent_revision.saturating_add(1);
    }
}

fn apply_authoritative_balance(state: &mut MirrorState, balance: AccountBalance) {
    let key = balance.key.clone();
    if let Some(current) = state.balances.get(&key)
        && matches!(
            (balance.source_version, current.authoritative.source_version),
            (Some(new), Some(old)) if new < old
        )
    {
        return;
    }
    let revision = state
        .balances
        .get(&key)
        .map_or(1, |record| record.authority_revision.saturating_add(1));
    state.balances.insert(
        key,
        BalanceRecord {
            authoritative: balance,
            authority_revision: revision,
        },
    );
}

fn apply_authoritative_risk(state: &mut MirrorState, mut risk: AccountRisk) {
    let key = (risk.account.clone(), risk.market_type);
    if let Some(current) = state.risks.get(&key)
        && matches!(
            (risk.source_version, current.authoritative.source_version),
            (Some(new), Some(old)) if new < old
        )
    {
        return;
    }
    let revision = state
        .risks
        .get(&key)
        .map_or(1, |record| record.authority_revision.saturating_add(1));
    if let Some(old) = state.risks.get(&key) {
        crate::account_risk::merge_risk_metrics(
            &mut risk.risk_metrics,
            &old.authoritative.risk_metrics,
        );
    }
    state.risks.insert(
        key,
        RiskRecord {
            authoritative: risk,
            authority_revision: revision,
        },
    );
}

fn publish_update(state: &mut MirrorState, account: &AccountScope, source: AccountUpdateSource) {
    let revision = state
        .account_revisions
        .entry(account.clone())
        .and_modify(|value| *value = value.saturating_add(1))
        .or_insert(1);
    if matches!(source, AccountUpdateSource::AuthoritativeFact) {
        state
            .account_fact_revisions
            .entry(account.clone())
            .and_modify(|value| *value = value.saturating_add(1))
            .or_insert(1);
    }
    if let Some(sender) = state.update_senders.get(account) {
        sender.send_replace(AccountUpdate {
            account: account.clone(),
            revision: *revision,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountOrderCause, MarketType, OrderSide, OrderStatus, PositionSide, Venue};

    fn account() -> AccountScope {
        AccountScope {
            venue: Venue::Binance,
            account_id: "main".into(),
        }
    }

    fn position(quantity: i64, version: Option<u64>) -> AccountPosition {
        AccountPosition {
            risk_metrics: Vec::new(),
            net_side: None,
            key: PositionKey {
                account: account(),
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                side: PositionSide::Long,
            },
            quantity: Decimal::new(quantity, 0),
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: version,
            observed_at_ns: 1,
            source: "test".into(),
        }
    }

    fn snapshot(positions: Vec<AccountPosition>) -> AccountSnapshot {
        AccountSnapshot {
            account: account(),
            covered_positions: vec![arb_domain::AccountInstrumentKey {
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
            }],
            covered_balance_markets: vec![MarketType::UsdmFutures],
            positions,
            balances: Vec::new(),
            risks: vec![AccountRisk {
                account: account(),
                market_type: MarketType::UsdmFutures,
                liquidation_probability: None,
                risk_metrics: Vec::new(),
                source_version: None,
                observed_at_ns: 2,
                source: "REST test".into(),
            }],
            observed_at_ns: 2,
            source: "REST test".into(),
        }
    }

    fn risk(probability: Option<Decimal>, version: Option<u64>) -> AccountRisk {
        AccountRisk {
            account: account(),
            market_type: MarketType::UsdmFutures,
            liquidation_probability: probability,
            risk_metrics: Vec::new(),
            source_version: version,
            observed_at_ns: version.map_or(1, |value| i64::try_from(value).unwrap()),
            source: "test private stream".into(),
        }
    }

    #[tokio::test]
    async fn risk_metadata_is_scoped_sparse_and_cleared_on_close_or_product_stop() {
        use arb_domain::{RiskMetric, RiskMetricKind};
        let (sender, _receiver) = mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let mut first = position(2, Some(1));
        first.liquidation_price = Some(Decimal::from(80));
        first.risk_metrics = vec![RiskMetric::new(
            RiskMetricKind::AdlRank1To5,
            Some(Decimal::from(3)),
            1,
            "REST",
        )];
        let key = first.key.clone();
        mirror.apply_position_frame(first.clone()).await;
        let mut other = first.clone();
        other.key.account.account_id = "second".into();
        mirror.apply_position_frame(other.clone()).await;
        mirror.apply_position_frame(position(3, Some(2))).await;
        let sparse = mirror.authoritative_position(&key).await.unwrap();
        assert_eq!(sparse.risk_metrics.len(), 2);
        assert!(
            sparse
                .risk_metrics
                .iter()
                .all(|metric| metric.observed_at_ns == 1)
        );
        mirror
            .invalidate_risk_metrics(&account(), MarketType::UsdmFutures)
            .await;
        assert!(
            mirror
                .authoritative_position(&key)
                .await
                .unwrap()
                .risk_metrics
                .is_empty()
        );
        assert_eq!(
            mirror
                .authoritative_position(&other.key)
                .await
                .unwrap()
                .risk_metrics
                .len(),
            2
        );
        assert_eq!(
            mirror.authoritative_position(&key).await.unwrap().quantity,
            Decimal::from(3)
        );
        mirror.apply_position_frame(first).await; // older source version cannot resurrect metadata
        assert!(
            mirror
                .authoritative_position(&key)
                .await
                .unwrap()
                .risk_metrics
                .is_empty()
        );
        other.quantity = Decimal::ZERO;
        mirror.apply_position_frame(other.clone()).await;
        assert!(
            mirror
                .authoritative_position(&other.key)
                .await
                .unwrap()
                .risk_metrics
                .is_empty()
        );
    }

    fn order(status: OrderStatus, filled_quantity: i64, version: u64) -> AccountOrderUpdate {
        AccountOrderUpdate {
            key: AccountOrderKey {
                account: account(),
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                venue_order_id: "venue-order-1".into(),
            },
            client_order_id: Some("client-order-1".into()),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            status,
            requested_quantity: Decimal::new(3, 0),
            filled_quantity: Decimal::new(filled_quantity, 0),
            average_fill_price: Some(Decimal::new(100, 0)),
            cause: AccountOrderCause::Regular,
            reason: None,
            source_version: Some(version),
            observed_at_ns: i64::try_from(version).unwrap(),
            source: "test private stream".into(),
        }
    }

    fn spot_order(status: OrderStatus, filled_quantity: i64, version: u64) -> AccountOrderUpdate {
        AccountOrderUpdate {
            key: AccountOrderKey {
                account: account(),
                market_type: MarketType::Spot,
                instrument: "BTCUSDT".into(),
                venue_order_id: "spot-venue-order-1".into(),
            },
            client_order_id: Some("spot-client-order-1".into()),
            side: OrderSide::Sell,
            position_side: PositionSide::OneWay,
            status,
            requested_quantity: Decimal::new(3, 0),
            filled_quantity: Decimal::new(filled_quantity, 0),
            average_fill_price: None,
            cause: AccountOrderCause::Regular,
            reason: None,
            source_version: Some(version),
            observed_at_ns: i64::try_from(version).unwrap(),
            source: "test Binance Spot private stream".into(),
        }
    }

    fn mirror() -> AccountMirror {
        let (sender, _receiver) = mpsc::channel(8);
        AccountMirror::new(sender)
    }

    impl AccountMirror {
        async fn test_order_intent(
            &self,
            seed: AccountPosition,
            delta: Decimal,
        ) -> PositionIntentToken {
            let mut order = submitted_order("client-order-1");
            order.venue = seed.key.account.venue;
            order.market_type = seed.key.market_type;
            order.instrument.clone_from(&seed.key.instrument);
            order.position_side = seed.key.side;
            order.quantity = delta.abs();
            self.begin_order_intent(seed, delta, order, None)
                .await
                .unwrap()
        }
    }

    fn submitted_order(id: &str) -> SubmitOrder {
        SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::Long,
            quantity: Decimal::from(3),
            limit_price: Decimal::from(100),
            time_in_force: arb_domain::TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new(id).unwrap(),
        }
    }

    #[tokio::test]
    async fn quote_budget_market_ack_and_rest_keep_base_fill_above_estimate() {
        for use_ack in [true, false] {
            let mirror = mirror();
            let mut submitted = submitted_order("quote-buy");
            submitted.order_type = arb_domain::OrderType::Market;
            submitted.quote_quantity = Some(Decimal::from(300));
            let token = mirror
                .begin_order_intent(
                    position(0, None),
                    submitted.quantity,
                    submitted.clone(),
                    None,
                )
                .await
                .unwrap();
            let filled = Decimal::new(301, 2);
            if use_ack {
                mirror
                    .acknowledge_order(
                        &token,
                        &OrderAcknowledgement {
                            venue: submitted.venue,
                            market_type: submitted.market_type,
                            instrument: submitted.instrument.clone(),
                            venue_order_id: "quote-venue".into(),
                            client_order_id: submitted.client_order_id,
                            immediately_filled: filled,
                        },
                    )
                    .await;
            } else {
                let pending = mirror
                    .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                    .await;
                mirror
                    .confirm_order(
                        &token,
                        &OrderState {
                            locator: pending[0].locator.clone(),
                            venue_order_id: Some("quote-venue".into()),
                            status: OrderStatus::Filled,
                            requested_quantity: filled,
                            filled_quantity: filled,
                            average_fill_price: Some(Decimal::from(99)),
                            source_version: None,
                            observed_at_ns: 1,
                        },
                    )
                    .await;
            }
            assert_eq!(mirror.position(&token.key).await.unwrap().quantity, filled);
            assert!(
                mirror
                    .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                    .await[0]
                    .resolved
            );
        }
    }

    #[tokio::test]
    async fn card_unconfirmed_order_survives_advanced_unversioned_and_missing_positions() {
        let mirror = mirror();
        mirror.apply_position_frame(position(0, Some(1))).await;
        let token = mirror
            .begin_order_intent(
                position(0, Some(1)),
                Decimal::from(3),
                submitted_order("client-order-1"),
                None,
            )
            .await
            .unwrap();
        for rows in [vec![position(0, Some(2))], vec![position(0, None)], vec![]] {
            let checkpoint = mirror.begin_reconcile(&account()).await;
            mirror
                .reconcile_snapshot(checkpoint, snapshot(rows))
                .await
                .unwrap();
            let pending = mirror
                .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await;
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].token, token);
            assert!(!pending[0].resolved);
        }
        mirror.apply_position_frame(position(3, Some(3))).await;
        assert!(
            mirror
                .has_pending_position_intents(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
        );
        mirror
            .apply_order_frame(order(OrderStatus::Filled, 3, 3))
            .await;
        assert!(
            !mirror
                .has_pending_position_intents(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
        );
        assert_eq!(
            mirror.position(&token.key).await.unwrap().quantity,
            Decimal::from(3)
        );
    }

    #[tokio::test]
    async fn card_terminal_fact_is_bound_to_identity_and_fences_an_inflight_snapshot() {
        let mirror = mirror();
        mirror.apply_position_frame(position(0, Some(1))).await;
        let original = submitted_order("client-order-1");
        let token = mirror
            .begin_order_intent(
                position(0, Some(1)),
                Decimal::from(3),
                original.clone(),
                None,
            )
            .await
            .unwrap();
        let checkpoint = mirror.begin_reconcile(&account()).await;
        let mut other = order(OrderStatus::Filled, 3, 2);
        other.key.account.account_id = "other-account".into();
        mirror.apply_order_frame(other).await;
        assert!(
            !mirror
                .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await[0]
                .resolved
        );
        mirror
            .apply_order_frame(order(OrderStatus::Cancelled, 1, 2))
            .await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(vec![position(0, None)]))
            .await
            .unwrap();
        let pending = mirror
            .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
            .await;
        assert_eq!(pending.len(), 1);
        assert!(pending[0].resolved);
        assert!(!mirror.claim_order_query(&token, false).await);
        assert!(mirror.claim_order_query(&token, true).await);
        // A late ACK cannot replace a partial terminal fact; retry tokens are rejected.
        mirror
            .acknowledge_order(
                &token,
                &OrderAcknowledgement {
                    venue: original.venue,
                    market_type: original.market_type,
                    instrument: original.instrument,
                    venue_order_id: "venue-order-1".into(),
                    client_order_id: original.client_order_id,
                    immediately_filled: Decimal::from(3),
                },
            )
            .await;
        assert_eq!(
            mirror.position(&token.key).await.unwrap().quantity,
            Decimal::ONE
        );
        assert!(
            mirror
                .begin_order_intent(
                    position(0, None),
                    Decimal::from(3),
                    submitted_order("retry"),
                    Some(&token)
                )
                .await
                .is_none()
        );
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(vec![position(1, None)]))
            .await
            .unwrap();
        assert!(
            !mirror
                .has_pending_position_intents(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
        );
    }

    #[tokio::test]
    async fn retry_replaces_active_descriptor_and_late_original_fill_stays_accounted() {
        let mirror = mirror();
        let token = mirror
            .begin_order_intent(
                position(0, None),
                Decimal::from(3),
                submitted_order("client-order-1"),
                None,
            )
            .await
            .unwrap();
        let replacement = mirror
            .begin_order_intent(
                position(0, None),
                Decimal::from(3),
                submitted_order("retry"),
                Some(&token),
            )
            .await
            .unwrap();
        let pending = mirror
            .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
            .await;
        assert_eq!(pending.len(), 2);
        assert!(pending[0].superseded);
        assert_eq!(pending[1].attempts, 2);
        assert_eq!(
            mirror.position(&token.key).await.unwrap().quantity,
            Decimal::from(3)
        );
        mirror
            .apply_order_frame(order(OrderStatus::Cancelled, 1, 2))
            .await;
        let pending = mirror
            .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
            .await;
        assert!(
            pending
                .iter()
                .any(|p| p.token == replacement && !p.resolved)
        );
        assert_eq!(
            mirror.position(&token.key).await.unwrap().quantity,
            Decimal::from(4)
        );
    }

    #[tokio::test]
    async fn matching_zero_fill_terminal_releases_intent() {
        let mirror = mirror();
        let token = mirror
            .begin_order_intent(
                position(0, None),
                Decimal::from(3),
                submitted_order("client-order-1"),
                None,
            )
            .await
            .unwrap();
        mirror
            .apply_order_frame(order(OrderStatus::Cancelled, 0, 2))
            .await;
        assert!(
            mirror
                .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
                .is_empty()
        );
        assert!(mirror.authoritative_position(&token.key).await.is_none());
    }

    #[tokio::test]
    async fn binance_spot_ws_zero_fill_terminal_retains_pending_intent() {
        let mirror = mirror();
        let mut seed = position(0, None);
        seed.key.market_type = MarketType::Spot;
        seed.key.side = PositionSide::OneWay;
        let mut submitted = submitted_order("spot-client-order-1");
        submitted.market_type = MarketType::Spot;
        submitted.side = OrderSide::Sell;
        submitted.position_side = PositionSide::OneWay;
        let token = mirror
            .begin_order_intent(seed, Decimal::from(3), submitted, None)
            .await
            .unwrap();

        mirror
            .apply_order_frame(spot_order(OrderStatus::Cancelled, 0, 2))
            .await;

        let pending = mirror
            .pending_orders(&account(), MarketType::Spot, "BTCUSDT")
            .await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].token, token);
        assert!(!pending[0].resolved);
    }

    #[tokio::test]
    async fn binance_spot_rest_zero_fill_terminal_clears_pending_intent() {
        let mirror = mirror();
        let mut seed = position(0, None);
        seed.key.market_type = MarketType::Spot;
        seed.key.side = PositionSide::OneWay;
        let mut submitted = submitted_order("spot-client-order-1");
        submitted.market_type = MarketType::Spot;
        submitted.side = OrderSide::Sell;
        submitted.position_side = PositionSide::OneWay;
        let token = mirror
            .begin_order_intent(seed, Decimal::from(3), submitted, None)
            .await
            .unwrap();
        let locator = mirror
            .pending_orders(&account(), MarketType::Spot, "BTCUSDT")
            .await[0]
            .locator
            .clone();

        mirror
            .confirm_order(
                &token,
                &OrderState {
                    locator,
                    venue_order_id: Some("spot-venue-order-1".into()),
                    status: OrderStatus::Cancelled,
                    requested_quantity: Decimal::from(3),
                    filled_quantity: Decimal::ZERO,
                    average_fill_price: None,
                    source_version: Some(2),
                    observed_at_ns: 2,
                },
            )
            .await;

        assert!(
            mirror
                .pending_orders(&account(), MarketType::Spot, "BTCUSDT")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn crossex_queries_repeat_after_600ms_without_affecting_standard_delay() {
        for (market, expected) in [
            (MarketType::CrossExFutures, true),
            (MarketType::UsdmFutures, false),
        ] {
            let mirror = mirror();
            let mut seed = position(0, None);
            seed.key.market_type = market;
            let mut order = submitted_order("query-delay");
            order.market_type = market;
            let token = mirror
                .begin_order_intent(seed, Decimal::ONE, order, None)
                .await
                .unwrap();
            assert!(mirror.claim_order_query(&token, false).await);
            pending_order_mut(&mut *mirror.state.write().await, &token)
                .unwrap()
                .last_query_at = Some(Instant::now() - std::time::Duration::from_millis(601));
            assert_eq!(mirror.claim_order_query(&token, false).await, expected);
        }
    }

    #[tokio::test]
    async fn unknown_queries_repeat_without_replacing_original_identity() {
        let mirror = mirror();
        let token = mirror
            .begin_order_intent(
                position(0, None),
                Decimal::from(3),
                submitted_order("client-order-1"),
                None,
            )
            .await
            .unwrap();
        assert!(mirror.claim_order_query(&token, false).await);
        assert!(!mirror.claim_order_query(&token, false).await);
        {
            let mut state = mirror.state.write().await;
            pending_order_mut(&mut state, &token).unwrap().last_query_at =
                Some(Instant::now() - crate::CARD_ORDER_CHECK_DELAY);
        }
        assert!(mirror.claim_order_query(&token, false).await);
        let mut locator = mirror
            .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
            .await[0]
            .locator
            .clone();
        locator.venue_order_id = Some("discovered-by-query".into());
        mirror
            .confirm_order(
                &token,
                &OrderState {
                    locator,
                    venue_order_id: Some("discovered-by-query".into()),
                    status: OrderStatus::Cancelled,
                    requested_quantity: Decimal::from(3),
                    filled_quantity: Decimal::ZERO,
                    average_fill_price: None,
                    source_version: None,
                    observed_at_ns: 2,
                },
            )
            .await;
        assert!(
            mirror
                .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn matching_zero_fill_query_releases_intent() {
        let mirror = mirror();
        let token = mirror
            .begin_order_intent(
                position(0, None),
                Decimal::from(3),
                submitted_order("client-order-1"),
                None,
            )
            .await
            .unwrap();
        let locator = mirror
            .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
            .await[0]
            .locator
            .clone();
        mirror
            .confirm_order(
                &token,
                &OrderState {
                    locator,
                    venue_order_id: Some("venue-order-1".into()),
                    status: OrderStatus::Cancelled,
                    requested_quantity: Decimal::from(3),
                    filled_quantity: Decimal::ZERO,
                    average_fill_price: None,
                    source_version: Some(2),
                    observed_at_ns: 2,
                },
            )
            .await;
        assert!(
            mirror
                .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn partial_terminal_fill_waits_for_authoritative_cover() {
        let mirror = mirror();
        mirror.apply_position_frame(position(0, Some(1))).await;
        let token = mirror
            .begin_order_intent(
                position(0, Some(1)),
                Decimal::from(3),
                submitted_order("client-order-1"),
                None,
            )
            .await
            .unwrap();
        mirror
            .apply_order_frame(order(OrderStatus::Cancelled, 1, 2))
            .await;
        let pending = mirror
            .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
            .await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].token, token);
        assert!(pending[0].resolved);
        assert_eq!(
            mirror.position(&token.key).await.unwrap().quantity,
            Decimal::ONE
        );
        mirror.apply_position_frame(position(1, Some(2))).await;
        assert!(
            mirror
                .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn wrong_identity_cannot_clear_intent_or_acknowledge_fill() {
        let mirror = mirror();
        let token = mirror
            .begin_order_intent(
                position(0, None),
                Decimal::from(3),
                submitted_order("client-order-1"),
                None,
            )
            .await
            .unwrap();
        let mut wrong = order(OrderStatus::Cancelled, 3, 2);
        wrong.key.venue_order_id = "other-order".into();
        wrong.client_order_id = Some("other-client".into());
        mirror.apply_order_frame(wrong).await;
        assert!(
            !mirror
                .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await[0]
                .resolved
        );

        mirror
            .acknowledge_order(
                &token,
                &OrderAcknowledgement {
                    venue: Venue::Binance,
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                    venue_order_id: "venue-order-1".into(),
                    client_order_id: arb_domain::ClientOrderId::new("other-client").unwrap(),
                    immediately_filled: Decimal::from(3),
                },
            )
            .await;
        let pending = mirror
            .pending_orders(&account(), MarketType::UsdmFutures, "BTCUSDT")
            .await;
        assert_eq!(pending.len(), 1);
        assert!(!pending[0].resolved);
        assert!(pending[0].locator.venue_order_id.is_none());
    }

    #[tokio::test]
    async fn available_balance_uses_product_and_case_insensitive_asset_identity() {
        let mirror = mirror();
        mirror
            .apply_balance_frame(AccountBalance {
                key: BalanceKey {
                    account: account(),
                    market_type: MarketType::UsdmFutures,
                    asset: "USDT".into(),
                },
                total: Decimal::from(40),
                available: Decimal::from(30),
                source_version: Some(1),
                observed_at_ns: 1,
                source: "test".into(),
            })
            .await;

        assert_eq!(
            mirror
                .available_balance(&account(), MarketType::UsdmFutures, "usdt")
                .await,
            Some(Decimal::from(30))
        );
        assert_eq!(
            mirror
                .available_balance(&account(), MarketType::Spot, "USDT")
                .await,
            None
        );
    }

    #[tokio::test]
    async fn optimistic_intent_is_visible_and_failed_submit_rolls_back() {
        let mirror = mirror();
        mirror.apply_position_frame(position(2, Some(1))).await;
        let token = mirror
            .test_order_intent(position(0, None), Decimal::new(3, 0))
            .await;
        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::new(5, 0)
        );

        mirror
            .settle_position_intent(&token, Decimal::ZERO, None)
            .await;
        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::new(2, 0)
        );
    }

    #[tokio::test]
    async fn partial_fill_keeps_only_confirmed_optimistic_exposure() {
        let mirror = mirror();
        mirror.apply_position_frame(position(2, Some(1))).await;
        let token = mirror
            .test_order_intent(position(0, None), Decimal::new(3, 0))
            .await;
        mirror
            .settle_position_intent(&token, Decimal::ONE, None)
            .await;
        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::new(3, 0)
        );
    }

    #[tokio::test]
    async fn stale_rest_snapshot_cannot_erase_intent_created_during_fetch() {
        let mirror = mirror();
        mirror.apply_position_frame(position(2, Some(1))).await;
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .test_order_intent(position(0, None), Decimal::new(3, 0))
            .await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(vec![position(2, Some(1))]))
            .await
            .unwrap();
        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::new(5, 0)
        );
    }

    #[tokio::test]
    async fn newer_private_frame_wins_over_inflight_rest_response() {
        let mirror = mirror();
        mirror.apply_position_frame(position(2, Some(1))).await;
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror.apply_position_frame(position(4, Some(3))).await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(vec![position(3, Some(2))]))
            .await
            .unwrap();
        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::new(4, 0)
        );
    }

    #[tokio::test]
    async fn same_source_version_uses_private_stream_receive_order() {
        let mirror = mirror();
        mirror.apply_position_frame(position(115, Some(7))).await;
        mirror.apply_position_frame(position(130, Some(7))).await;
        mirror.apply_position_frame(position(1, Some(6))).await;

        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::new(130, 0),
            "a same-millisecond follow-up must win while a strictly older frame stays rejected"
        );
    }

    #[tokio::test]
    async fn same_version_updates_authority_without_covering_pending_intent() {
        let mirror = mirror();
        mirror.apply_position_frame(position(2, Some(7))).await;
        mirror
            .test_order_intent(position(0, None), Decimal::ONE)
            .await;
        for quantity in [2, 3] {
            mirror
                .apply_position_frame(position(quantity, Some(7)))
                .await;
            assert_eq!(
                mirror
                    .authoritative_position(&position(0, None).key)
                    .await
                    .unwrap()
                    .quantity,
                Decimal::from(quantity)
            );
            assert!(
                mirror
                    .has_pending_position_intents(&account(), MarketType::UsdmFutures, "BTCUSDT")
                    .await
            );
        }
        mirror.apply_position_frame(position(3, Some(8))).await;
        assert!(
            mirror
                .has_pending_position_intents(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
        );
    }

    #[tokio::test]
    async fn same_version_rest_redelivery_retains_pending_intent() {
        let mirror = mirror();
        mirror.apply_position_frame(position(2, Some(7))).await;
        mirror
            .test_order_intent(position(0, None), Decimal::ONE)
            .await;
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(vec![position(2, Some(7))]))
            .await
            .unwrap();
        assert!(
            mirror
                .has_pending_position_intents(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
        );
        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::from(3)
        );
    }

    /// Regression (prod 2026-11-12, Binance): the position frame preceded the full-fill ACK and
    /// the REST row's `updateTime` never exceeds the stream event time.
    #[tokio::test]
    async fn rest_snapshot_covers_confirmed_fill_when_no_newer_position_frame_arrives() {
        let mirror = &mirror();
        mirror.apply_position_frame(position(3, Some(1_000))).await;
        let token = mirror
            .begin_order_intent(
                position(0, Some(1)),
                Decimal::from(3),
                submitted_order("client-order-1"),
                None,
            )
            .await
            .unwrap();
        mirror
            .settle_position_intent(&token, Decimal::from(3), None)
            .await;
        let has_pending = || async {
            mirror
                .has_pending_position_intents(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
        };
        let reconcile = async |quantity| {
            let checkpoint = mirror.begin_reconcile(&account()).await;
            mirror
                .reconcile_snapshot(checkpoint, snapshot(vec![position(quantity, Some(998))]))
                .await
                .unwrap();
        };
        assert!(has_pending().await);
        assert!(
            !mirror
                .has_unresolved_position_intents(&account(), MarketType::UsdmFutures, "BTCUSDT")
                .await
        );
        reconcile(3).await;
        assert!(
            has_pending().await,
            "a request begun too early may predate the fill"
        );
        mirror
            .state
            .write()
            .await
            .positions
            .get_mut(&token.key)
            .unwrap()
            .pending[0]
            .order
            .resolved_at = Some(Instant::now() - crate::CARD_ORDER_CHECK_DELAY);
        reconcile(0).await;
        assert!(has_pending().await, "a disagreeing snapshot covers nothing");
        reconcile(3).await;
        assert!(!has_pending().await);
        assert_eq!(
            mirror.position(&token.key).await.unwrap().quantity,
            Decimal::from(3)
        );
    }

    #[tokio::test]
    async fn position_only_snapshot_accepts_product_risk_without_clearing_wallets() {
        let mirror = mirror();
        let balance = AccountBalance {
            key: BalanceKey {
                account: account(),
                market_type: MarketType::Spot,
                asset: "USDT".into(),
            },
            total: Decimal::from(100),
            available: Decimal::from(80),
            source_version: Some(1),
            observed_at_ns: 1,
            source: "test private stream".into(),
        };
        mirror.apply_balance_frame(balance.clone()).await;
        let mut rest = snapshot(vec![position(3, Some(2))]);
        rest.covered_balance_markets.clear();
        rest.risks = vec![risk(Some(Decimal::new(4, 1)), Some(2))];
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .reconcile_snapshot(checkpoint, rest.clone())
            .await
            .unwrap();
        assert_eq!(
            mirror
                .account_risk(&account(), MarketType::UsdmFutures)
                .await,
            rest.risks.first().cloned()
        );
        assert_eq!(mirror.balances(&account()).await, vec![balance]);

        rest.risks[0].market_type = MarketType::Stock;
        let checkpoint = mirror.begin_reconcile(&account()).await;
        assert!(matches!(
            mirror.reconcile_snapshot(checkpoint, rest).await,
            Err(AccountDataError::InvalidRequest(_))
        ));
        assert!(
            mirror
                .account_risk(&account(), MarketType::Stock)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn newer_private_risk_wins_over_inflight_rest_response() {
        let mirror = mirror();
        mirror
            .apply_risk_frame(risk(Some(Decimal::new(2, 1)), Some(1)))
            .await;
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .apply_risk_frame(risk(Some(Decimal::new(7, 1)), Some(3)))
            .await;
        let mut rest = snapshot(vec![position(3, Some(2))]);
        rest.risks = vec![risk(Some(Decimal::new(4, 1)), Some(2))];
        mirror.reconcile_snapshot(checkpoint, rest).await.unwrap();

        assert_eq!(
            mirror
                .account_liquidation_probability(&account(), MarketType::UsdmFutures)
                .await,
            Some(Decimal::new(7, 1))
        );
    }

    #[tokio::test]
    async fn full_snapshot_confirms_missing_hedge_side_for_every_venue() {
        for venue in [
            Venue::Binance,
            Venue::Bitget,
            Venue::Bybit,
            Venue::Hyperliquid,
            Venue::Okx,
            Venue::Gate,
            Venue::Aster,
            Venue::Kraken,
        ] {
            for reported_side in [PositionSide::Long, PositionSide::Short] {
                let mirror = mirror();
                let mut reported = position(12, Some(1));
                reported.key.account.venue = venue;
                reported.key.side = reported_side;
                let scope = reported.key.account.clone();
                let missing = PositionKey {
                    side: if reported_side == PositionSide::Long {
                        PositionSide::Short
                    } else {
                        PositionSide::Long
                    },
                    ..reported.key.clone()
                };
                mirror.apply_position_frame(reported.clone()).await;
                assert!(
                    mirror.authoritative_position(&missing).await.is_none(),
                    "a sparse private frame must not invent the opposite side"
                );
                let mut full = snapshot(vec![reported.clone()]);
                full.account = scope.clone();
                full.risks.clear();
                let checkpoint = mirror.begin_reconcile(&scope).await;
                mirror.reconcile_snapshot(checkpoint, full).await.unwrap();
                let zero = mirror.authoritative_position(&missing).await.unwrap();
                assert_eq!(zero.quantity, Decimal::ZERO);
                assert_eq!(zero.observed_at_ns, 2);
                assert_eq!(zero.source, "REST test");
                assert!(zero.entry_price.is_none() && zero.liquidation_price.is_none());
                assert!(zero.risk_metrics.is_empty());
                assert_eq!(
                    mirror.authoritative_position(&reported.key).await,
                    Some(reported)
                );
                let outside = PositionKey {
                    instrument: "OTHERUSDT".into(),
                    ..missing
                };
                assert!(mirror.authoritative_position(&outside).await.is_none());
            }
        }
    }

    #[tokio::test]
    async fn missing_hedge_side_zero_cannot_overwrite_inflight_frame_or_intent() {
        for with_intent in [false, true] {
            let mirror = mirror();
            let checkpoint = mirror.begin_reconcile(&account()).await;
            let mut short = position(3, Some(2));
            short.key.side = PositionSide::Short;
            if with_intent {
                let mut seed = short.clone();
                seed.quantity = Decimal::ZERO;
                mirror.test_order_intent(seed, short.quantity).await;
            } else {
                mirror.apply_position_frame(short.clone()).await;
            }
            mirror
                .reconcile_snapshot(checkpoint, snapshot(vec![position(1, Some(1))]))
                .await
                .unwrap();
            assert_eq!(
                mirror.position(&short.key).await.unwrap().quantity,
                short.quantity
            );
            if with_intent {
                assert!(mirror.authoritative_position(&short.key).await.is_none());
            }
        }
    }

    #[tokio::test]
    async fn one_way_snapshot_does_not_create_directional_zero_aliases() {
        let mirror = mirror();
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(vec![position(1, Some(1))]))
            .await
            .unwrap();
        let mut net = position(4, Some(1));
        net.key.side = PositionSide::OneWay;
        net = net.with_net_quantity(Decimal::from(-4));
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(vec![net.clone()]))
            .await
            .unwrap();
        assert_eq!(mirror.authoritative_positions(&account()).await, vec![net]);
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(vec![position(2, Some(2))]))
            .await
            .unwrap();
        let rows = mirror.authoritative_positions(&account()).await;
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.key.side != PositionSide::OneWay));
        assert!(mirror.strategy_positions.pending_events().await.iter().any(|event| matches!(&event.fact, arb_domain::LedgerFact::PositionSnapshot(position) if position.key.side == PositionSide::OneWay && position.quantity.is_zero())), "retired account modes must leave a zero checkpoint for bill-time allocation");
    }

    #[tokio::test]
    async fn full_set_snapshot_clears_missing_position() {
        let mirror = mirror();
        let mut old = position(2, Some(1));
        old.entry_price = Some(Decimal::from(100));
        old.liquidation_price = Some(Decimal::from(80));
        mirror.apply_position_frame(old).await;
        let checkpoint = mirror.begin_reconcile(&account()).await;
        mirror
            .reconcile_snapshot(checkpoint, snapshot(Vec::new()))
            .await
            .unwrap();
        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::ZERO
        );
        let zero = mirror
            .authoritative_position(&position(0, None).key)
            .await
            .unwrap();
        assert!(zero.entry_price.is_none() && zero.liquidation_price.is_none());
        assert!(zero.net_side.is_none() && zero.risk_metrics.is_empty());
    }

    #[tokio::test]
    async fn authoritative_frame_covers_an_older_settled_intent() {
        let mirror = mirror();
        mirror.apply_position_frame(position(2, Some(1))).await;
        let token = mirror
            .test_order_intent(position(0, None), Decimal::new(3, 0))
            .await;
        mirror
            .settle_position_intent(&token, Decimal::new(3, 0), Some(2))
            .await;
        mirror.apply_position_frame(position(5, Some(2))).await;
        assert_eq!(
            mirror
                .position(&position(0, None).key)
                .await
                .unwrap()
                .quantity,
            Decimal::new(5, 0),
            "covered intent must not be counted twice"
        );
    }

    #[tokio::test]
    async fn order_lifecycle_is_versioned_published_and_forwarded_as_a_fact() {
        let (sender, mut receiver) = mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let mut updates = mirror.subscribe(&account()).await;

        mirror
            .apply_account_event(AccountEvent::Order(order(OrderStatus::Open, 0, 1)))
            .await
            .unwrap();
        updates.changed().await.unwrap();
        let open_revision = updates.borrow().revision;
        assert!(matches!(
            receiver.recv().await,
            Some(AccountFact::Order(value)) if value.status == OrderStatus::Open
        ));

        mirror
            .apply_account_event(AccountEvent::Order(order(
                OrderStatus::PartiallyFilled,
                1,
                2,
            )))
            .await
            .unwrap();
        updates.changed().await.unwrap();
        assert!(updates.borrow().revision > open_revision);
        assert_eq!(
            mirror.order(&order(OrderStatus::Open, 0, 1).key).await,
            Some(order(OrderStatus::PartiallyFilled, 1, 2))
        );

        mirror
            .apply_account_event(AccountEvent::Order(order(OrderStatus::Cancelled, 1, 1)))
            .await
            .unwrap();
        assert_eq!(
            mirror
                .order(&order(OrderStatus::Open, 0, 1).key)
                .await
                .unwrap()
                .status,
            OrderStatus::PartiallyFilled,
            "stale private order frames must not replace newer state"
        );

        mirror
            .apply_account_event(AccountEvent::Order(order(OrderStatus::Filled, 3, 3)))
            .await
            .unwrap();
        assert_eq!(
            mirror.orders(&account()).await[0].status,
            OrderStatus::Filled
        );
    }

    #[tokio::test]
    async fn terminal_order_update_wins_at_the_same_source_version() {
        let mirror = mirror();
        mirror
            .apply_order_frame(order(OrderStatus::Open, 0, 7))
            .await;
        mirror
            .apply_order_frame(order(OrderStatus::Filled, 3, 7))
            .await;

        let stored = mirror
            .order(&order(OrderStatus::Open, 0, 7).key)
            .await
            .unwrap();
        assert_eq!(stored.status, OrderStatus::Filled);
        assert_eq!(stored.filled_quantity, Decimal::new(3, 0));
    }
}
