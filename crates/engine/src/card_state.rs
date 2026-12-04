//! 活跃 Hedging 的共享内存配置与卡片状态。
//!
//! 控制同步安装配置，Worker 重建复用卡片的盘口样本、pending 等待、AB 第二腿和停止状态；
//! 资金不足时只在内存把运行中卡片切为停用并保留错误，由后台持久化负责写库；
//! 默认比值使用开仓成交更新的卡片比例，缺失时缓存首次平仓比例；全局风控传播至所有卡片，
//! 总持仓以未删除卡片的两腿开仓成本汇总并缓存 8 秒。账本持有审计与分账，输出共享句柄或内存快照。
//! 已判定的事件由本模块转发给 Core v1 事件分发器。
//! 本模块还拥有 Worker 安装状态和独立的后台写入循环，通过控制端口保存卡片检查点与利润。
//! 交易信号、组合锁、Episode 决策和原单修复由各自的运行时负责。

use crate::{
    RatioQuantityRange, SpreadThresholdCyclePhase, hedging_runtime::HedgingTickObservation,
};
use arb_domain::{Hedging, HedgingLeg, HedgingRecord, HedgingStatus, StoredHedging};
use arb_ports::ControlStatePort;
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, MutexGuard, RwLock};
use tokio_util::sync::CancellationToken;

const CARD_PERSISTENCE_INTERVAL: Duration = Duration::from_millis(333);

pub type SharedRuntimeHedgingRecord = Arc<RwLock<HedgingRecord>>;

/// Per-install state. The card handle is reused when a Worker is replaced.
pub(crate) struct RuntimeHedgingState {
    pub(crate) record: SharedRuntimeHedgingRecord,
    pub(crate) spread_cycle_phase: Mutex<Option<SpreadThresholdCyclePhase>>,
    pub(crate) ratio_ranges: Mutex<(Option<RatioQuantityRange>, Option<RatioQuantityRange>)>,
    pub(crate) card: Arc<Mutex<crate::CardState>>,
    pub(crate) observation: Mutex<Option<HedgingTickObservation>>,
}

pub(crate) type SharedRuntimeHedging = Arc<RuntimeHedgingState>;

#[derive(Clone)]
struct ClosingRatio {
    long: HedgingLeg,
    short: HedgingLeg,
    scale: rust_decimal::Decimal,
}

/// 单进程内所有活跃 Hedging 的当前配置与动态目标。
#[derive(Default)]
pub struct RuntimeHedgingStore {
    // Control commands and background settings writes serialize here. Tick does not acquire it.
    settings: Mutex<()>,
    events: std::sync::OnceLock<crate::core_events::EventPublisher>,
    pub positions: Arc<crate::StrategyPositions>,
    records: RwLock<HashMap<String, SharedRuntimeHedgingRecord>>,
    closing_ratios: RwLock<HashMap<String, ClosingRatio>>,
    cards: RwLock<HashMap<String, Arc<Mutex<crate::CardState>>>>,
    rate_windows: Mutex<HashMap<(arb_domain::Venue, arb_domain::RateBucket), VecDeque<i64>>>,
    started_at_ns: std::sync::OnceLock<i64>,
    global_settings: RwLock<Option<arb_domain::CardGlobalSettings>>,
    held_cost: Mutex<Option<(i64, rust_decimal::Decimal)>>,
}

// Windows are shared across accounts and keyed by venue and the policy bucket.
fn rate_key(leg: &HedgingLeg) -> ((arb_domain::Venue, arb_domain::RateBucket), usize) {
    let policy = arb_domain::product_execution_policy(leg.venue, leg.market_type).rate_limit;
    ((leg.venue, policy.bucket), policy.max_in_window)
}

impl RuntimeHedgingStore {
    pub(crate) async fn lock_settings(&self) -> MutexGuard<'_, ()> {
        self.settings.lock().await
    }

    pub(crate) async fn install_worker(
        &self,
        id: &str,
        record: HedgingRecord,
    ) -> SharedRuntimeHedging {
        Arc::new(RuntimeHedgingState {
            record: self.install(record).await,
            spread_cycle_phase: Mutex::new(None),
            ratio_ranges: Mutex::new((None, None)),
            card: self.card(id).await,
            observation: Mutex::new(None),
        })
    }

    /// Installs the producer before starting the card workers.
    ///
    /// # Panics
    /// Panics if a publisher has already been installed on this store.
    pub fn install_event_publisher(&self, publisher: crate::core_events::EventPublisher) {
        assert!(
            self.events.set(publisher).is_ok(),
            "event publisher already installed"
        );
    }

    pub(crate) fn publishes_events(&self) -> bool {
        self.event_publisher().is_some()
    }

    pub(crate) fn publish_judgement(
        &self,
        id: &str,
        make: impl FnOnce() -> crate::core_events::Judgement,
    ) {
        if let Some(events) = self.event_publisher() {
            events.card(id, make());
        }
    }

    pub(crate) fn publish_judgement_with_notification(
        &self,
        id: &str,
        make: impl FnOnce() -> crate::core_events::Judgement,
        lines: &[String],
    ) {
        if let Some(events) = self.event_publisher() {
            events.publish_with_notification(
                crate::core_events::EventSubject::Card { card_id: id.into() },
                make(),
                Some(lines.to_vec()),
            );
        }
    }

    pub(crate) fn publish_judgements(
        &self,
        id: &str,
        judgements: Vec<crate::core_events::Judgement>,
    ) {
        for judgement in judgements {
            self.publish_judgement(id, || judgement);
        }
    }

    pub(crate) fn event_publisher(&self) -> Option<&crate::core_events::EventPublisher> {
        self.events.get()
    }

    pub async fn set_global_settings(&self, settings: Option<arb_domain::CardGlobalSettings>) {
        *self.global_settings.write().await = settings;
        *self.held_cost.lock().await = None;
    }

    pub async fn global_settings(&self) -> Option<arb_domain::CardGlobalSettings> {
        *self.global_settings.read().await
    }

    pub async fn effective_execution(
        &self,
        execution: arb_domain::HedgingExecutionSettings,
    ) -> arb_domain::HedgingExecutionSettings {
        self.global_settings()
            .await
            .map_or(execution, |settings| settings.execution(execution))
    }

    /// Compares the max-hold limit against twice the held cost: the sum of both legs' costs.
    /// Paused cards remain included; deleting a card removes it from the next cached snapshot.
    pub async fn held_cost(&self, now_ns: i64) -> rust_decimal::Decimal {
        let mut cached = self.held_cost.lock().await;
        if let Some((at, cost)) = *cached
            && now_ns.saturating_sub(at) < 8_000_000_000
        {
            return cost;
        }
        let mut cost = rust_decimal::Decimal::ZERO;
        for record in self.snapshot().await {
            let h = &record.state.hedging;
            let summary = self.positions.card_profit_summary(h).await;
            for (leg, side, average) in [
                (
                    &h.long,
                    arb_domain::EpisodeLeg::Long,
                    summary.long_open_average,
                ),
                (
                    &h.short,
                    arb_domain::EpisodeLeg::Short,
                    summary.short_open_average,
                ),
            ] {
                let position = self.positions.position(&h.id, leg, side).await;
                cost += position.quantity * average.unwrap_or_default();
            }
        }
        *cached = Some((now_ns, cost));
        cost
    }

    pub async fn allows_opening(&self, now_ns: i64) -> bool {
        let Some(settings) = self.global_settings().await else {
            return true;
        };
        settings.max_hold.is_zero() || self.held_cost(now_ns).await <= settings.max_hold
    }

    #[must_use]
    pub fn new() -> Self {
        let store = Self::default();
        let _ = store
            .started_at_ns
            .set(crate::strategy_positions::timestamp_ns());
        store
    }

    /// Checking never reserves a slot: rate windows record only after the trade call returns.
    pub async fn allows_trades(&self, legs: &[&HedgingLeg], now_ns: i64) -> bool {
        let windows = self.rate_windows.lock().await;
        legs.iter().all(|leg| {
            let (key, burst) = rate_key(leg);
            windows.get(&key).is_none_or(|window| {
                window.len() < burst
                    || window
                        .front()
                        .is_none_or(|first| now_ns.saturating_sub(*first) >= 1_000_000_000)
            })
        })
    }

    pub async fn record_trades(&self, legs: &[&HedgingLeg], now_ns: i64) {
        let mut windows = self.rate_windows.lock().await;
        for leg in legs {
            let (key, burst) = rate_key(leg);
            let window = windows.entry(key).or_default();
            if window.len() == burst {
                window.pop_front();
            }
            window.push_back(now_ns);
        }
    }

    /// 安装一份控制面快照，并返回该 Worker 独占生命周期内使用的共享记录。
    pub async fn install(&self, record: HedgingRecord) -> SharedRuntimeHedgingRecord {
        let id = record.state.hedging.id.clone();
        let record = Arc::new(RwLock::new(record));
        self.records.write().await.insert(id, Arc::clone(&record));
        record
    }

    pub async fn remove(&self, id: &str) {
        self.records.write().await.remove(id);
    }

    pub async fn clear(&self) {
        self.records.write().await.clear();
        self.closing_ratios.write().await.clear();
        self.cards.write().await.clear();
        *self.held_cost.lock().await = None;
    }

    /// Per-card state survives control-plane worker rebuilds; startup starts with empty card maps.
    pub async fn card(&self, id: &str) -> Arc<Mutex<crate::CardState>> {
        Arc::clone(
            self.cards
                .write()
                .await
                .entry(id.to_owned())
                .or_insert_with(|| {
                    Arc::new(Mutex::new(crate::CardState {
                        started_at_ns: Some(
                            *self
                                .started_at_ns
                                .get_or_init(crate::strategy_positions::timestamp_ns),
                        ),
                        ..crate::CardState::default()
                    }))
                }),
        )
    }

    /// Read a confirmed close ratio or propose the current ratio without caching it. Signal
    /// waits, quantity noops and prepare failures must not freeze a future close's starting ratio.
    pub async fn closing_ratio(
        &self,
        hedging: &Hedging,
        long: rust_decimal::Decimal,
        short: rust_decimal::Decimal,
    ) -> Option<rust_decimal::Decimal> {
        use rust_decimal::Decimal;
        if !arb_domain::is_ratio_strategy(&hedging.strategy)
            || long <= Decimal::ZERO
            || short <= Decimal::ZERO
        {
            return None;
        }
        if let Some(rate) = self
            .positions
            .position_rate(&hedging.id, &hedging.long, &hedging.short)
            .await
        {
            return Some(rate);
        }
        self.closing_ratios
            .read()
            .await
            .get(&hedging.id)
            .filter(|ratio| ratio.long == hedging.long && ratio.short == hedging.short)
            .map(|ratio| ratio.scale)
            .or_else(|| long.checked_div(short))
    }

    /// Commit only after a default-FR close reached place and was accepted or remains unknown.
    /// The first effective close owns this ratio until the existing round boundary clears it.
    pub async fn commit_closing_ratio(&self, hedging: &Hedging, scale: rust_decimal::Decimal) {
        let mut ratios = self.closing_ratios.write().await;
        if ratios
            .get(&hedging.id)
            .is_some_and(|ratio| ratio.long == hedging.long && ratio.short == hedging.short)
        {
            return;
        }
        ratios.insert(
            hedging.id.clone(),
            ClosingRatio {
                long: hedging.long.clone(),
                short: hedging.short.clone(),
                scale,
            },
        );
    }

    pub async fn clear_closing_ratio(&self, id: &str) {
        self.closing_ratios.write().await.remove(id);
        *self.held_cost.lock().await = None;
    }

    /// Funds shortage on a running card: switch the in-memory status to Disabled, keep the
    /// message as the card error and let the background owner persist Disabled. Memory only;
    /// manual close and already paused cards are left untouched.
    pub async fn pause_for_funds(&self, id: &str, message: String) -> bool {
        self.pause_for_funds_transition(id, message).await.0
    }

    pub(crate) async fn pause_for_funds_transition(
        &self,
        id: &str,
        message: String,
    ) -> (bool, bool) {
        let Some(record) = self.shared(id).await else {
            return (false, false);
        };
        {
            let mut record = record.write().await;
            if record.state.hedging.status != arb_domain::HedgingStatus::Running {
                return (false, false);
            }
            record.state.hedging.status = arb_domain::HedgingStatus::Disabled;
        }
        let card = self.card(id).await;
        let mut card = card.lock().await;
        let changed = !std::mem::replace(&mut card.stopped, true);
        card.funds_paused = true;
        card.execution_error = Some(message);
        card.pause_to_persist = true;
        (true, changed)
    }

    pub async fn shared(&self, id: &str) -> Option<SharedRuntimeHedgingRecord> {
        self.records.read().await.get(id).cloned()
    }

    /// 当前已安装卡片的 ID；只读内存，供后台诊断等巡检使用。
    pub async fn ids(&self) -> Vec<String> {
        self.records.read().await.keys().cloned().collect()
    }

    pub async fn current(&self, id: &str) -> Option<HedgingRecord> {
        let record = self.shared(id).await?;
        Some(record.read().await.clone())
    }

    pub async fn snapshot(&self) -> Vec<HedgingRecord> {
        let records = self
            .records
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut snapshot = Vec::with_capacity(records.len());
        for record in records {
            snapshot.push(record.read().await.clone());
        }
        snapshot
    }

    /// 把成交投影已原子落库的风险减仓结果覆盖到同一运行快照。
    pub async fn apply_persisted_state(&self, state: StoredHedging) -> bool {
        let Some(record) = self.shared(&state.hedging.id).await else {
            return false;
        };
        record.write().await.state = state;
        true
    }
}

/// Acknowledged checkpoints for the background writer and its final flush.
#[derive(Default)]
pub(crate) struct CardPersistence {
    saved_cards: Mutex<HashMap<String, arb_domain::CardCheckpoint>>,
}

impl CardPersistence {
    /// The background owner saves card cache and consumed configuration; Tick only mutates memory.
    /// Persists dirty card state through the configured control port.
    ///
    /// # Errors
    /// Returns the first persistence error.
    pub(crate) async fn persist_card_state(
        &self,
        runtime_hedgings: &RuntimeHedgingStore,
        positions: &crate::StrategyPositions,
        state: Option<&dyn ControlStatePort>,
    ) -> anyhow::Result<()> {
        let _persistence = runtime_hedgings.lock_settings().await;
        let Some(state) = state else {
            return Ok(());
        };
        for record in runtime_hedgings.snapshot().await {
            let h = &record.state.hedging;
            let card = runtime_hedgings.card(&h.id).await;
            let (single_leg, disable_open, stop_loss, adjustment, pause) = {
                let card = card.lock().await;
                (
                    card.single_leg,
                    card.disable_open,
                    (card.stop_loss_closing, card.stop_loss_at_ms),
                    card.adjustment_to_persist,
                    card.pause_to_persist,
                )
            };
            if pause {
                if h.status == HedgingStatus::Disabled {
                    state.pause_card(&h.id).await?;
                }
                card.lock().await.pause_to_persist = false;
            }
            if let Some(at_ms) = adjustment {
                state.apply_card_adjustment(&h.id, at_ms).await?;
                let mut card = card.lock().await;
                if card.adjustment_to_persist == Some(at_ms) {
                    card.adjustment_to_persist = None;
                }
            }
            let checkpoint = arb_domain::CardCheckpoint {
                single_leg,
                disable_open,
                position_rate: positions.position_rate(&h.id, &h.long, &h.short).await,
                stop_loss_closing: stop_loss.0,
                stop_loss_at_ms: stop_loss.1,
            };
            if self.saved_cards.lock().await.get(&h.id) != Some(&checkpoint) {
                state.save_card_checkpoint(&h.id, checkpoint).await?;
                self.saved_cards
                    .lock()
                    .await
                    .insert(h.id.clone(), checkpoint);
            }
        }
        let profits = positions.pending_profits().await;
        for profit in &profits {
            state.insert_card_profit(profit.clone()).await?;
        }
        positions.profits_persisted(profits.len()).await;
        Ok(())
    }

    pub(crate) async fn run_card_persistence(
        &self,
        runtime_hedgings: &RuntimeHedgingStore,
        positions: &crate::StrategyPositions,
        state: Option<&dyn ControlStatePort>,
        shutdown: &CancellationToken,
    ) {
        let mut interval = tokio::time::interval(CARD_PERSISTENCE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = interval.tick() => {
                    if let Err(error) = self.persist_card_state(runtime_hedgings, positions, state).await {
                        tracing::warn!(target: "arb_engine::repair_runtime", %error, "card persistence failed; retrying independently of order queries");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::FUTURES_RATIO_STRATEGY_ID;
    use arb_domain::{
        Hedging, HedgingExecutionSettings, HedgingLeg, HedgingStatus, MarketType, Venue,
    };
    use rust_decimal::Decimal;

    fn record() -> HedgingRecord {
        let leg = |venue, account: &str| HedgingLeg {
            venue,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: account.into(),
        };
        HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: "hedging-1".into(),
                    long: leg(Venue::Binance, "long"),
                    short: leg(Venue::Bybit, "short"),
                    scale: Decimal::ONE,
                    quantity: Decimal::ONE,
                    status: HedgingStatus::Running,
                    strategy: "none".into(),
                    params: Vec::default(),
                    position_ladder: None,
                    created_at_ns: 1,
                },
                display_name: "Hedging 1".into(),
                keyword: "btc".into(),
                written_notional: Some(Decimal::from(100_u32)),
            },
            execution: HedgingExecutionSettings::default(),
        }
    }

    #[tokio::test]
    async fn card_order_windows_share_accounts_but_separate_products_and_expire_inclusively() {
        let store = RuntimeHedgingStore::new();
        let mut leg = record().state.hedging.long;
        for _ in 0..10 {
            store.record_trades(&[&leg], 0).await;
        }
        leg.account_id = "another-account".into();
        assert!(!store.allows_trades(&[&leg], 999_999_999).await);
        assert!(store.allows_trades(&[&leg], 1_000_000_000).await);
        leg.market_type = MarketType::Spot;
        assert!(store.allows_trades(&[&leg], 0).await);
        leg.market_type = MarketType::Stock;
        store.record_trades(&[&leg, &leg], 0).await;
        assert!(!store.allows_trades(&[&leg], 0).await);
        leg.venue = Venue::GateCrossEx;
        for _ in 0..10 {
            store.record_trades(&[&leg], 0).await;
        }
        leg.market_type = MarketType::Futures;
        assert!(!store.allows_trades(&[&leg], 0).await);
    }

    #[tokio::test]
    async fn funds_pause_disables_running_card_once_and_reenable_resumes() {
        let store = RuntimeHedgingStore::new();
        store.install(record()).await;
        assert!(store.pause_for_funds("hedging-1", "余额不足".into()).await);
        assert_eq!(
            store
                .current("hedging-1")
                .await
                .unwrap()
                .state
                .hedging
                .status,
            HedgingStatus::Disabled
        );
        assert!(!store.pause_for_funds("hedging-1", "再次不足".into()).await);
        let card = store.card("hedging-1").await;
        let mut card = card.lock().await;
        assert!(card.stopped && card.funds_paused && card.pause_to_persist);
        assert_eq!(card.execution_error.as_deref(), Some("余额不足"));
        assert!(card.resume_after_funds_pause());
        assert!(!card.stopped && !card.funds_paused && card.execution_error.is_none());
        card.stopped = true;
        assert!(!card.resume_after_funds_pause());
        assert!(card.stopped);
    }

    #[tokio::test]
    async fn card_state_survives_worker_rebuilds() {
        let store = RuntimeHedgingStore::new();
        let card = store.card("hedging-1").await;
        card.lock().await.stopped = true;
        store.install(record()).await;
        store.remove("hedging-1").await;
        store.install(record()).await;
        let restored = store.card("hedging-1").await;
        assert!(Arc::ptr_eq(&card, &restored));
        assert!(restored.lock().await.stopped);
    }

    #[tokio::test]
    async fn global_cost_includes_paused_cards_caches_eight_seconds_and_propagates_risk() {
        let store = RuntimeHedgingStore::new();
        let mut record = record();
        record.state.hedging.status = HedgingStatus::Disabled;
        let h = record.state.hedging.clone();
        store.install(record).await;
        store
            .positions
            .reset_card(
                &h,
                [(
                    rust_decimal::Decimal::TWO,
                    Some(rust_decimal::Decimal::from(100)),
                ); 2],
                0,
            )
            .await;
        let settings = arb_domain::CardGlobalSettings {
            max_hold: rust_decimal::Decimal::from(399),
            mmr_forbid_open: rust_decimal::Decimal::from(20),
            ..Default::default()
        };
        store.set_global_settings(Some(settings)).await;
        assert_eq!(store.held_cost(0).await, rust_decimal::Decimal::from(400));
        assert!(!store.allows_opening(0).await);
        let execution = store
            .effective_execution(HedgingExecutionSettings::default())
            .await;
        assert_eq!(execution.mmr_forbid_open, rust_decimal::Decimal::from(20));
        store.remove(&h.id).await;
        assert!(!store.allows_opening(7_999_999_999).await);
        assert!(store.allows_opening(8_000_000_000).await);
        assert!(
            !arb_domain::CardGlobalSettings {
                max_hold: -rust_decimal::Decimal::ONE,
                ..settings
            }
            .is_valid()
        );
    }

    #[tokio::test]
    async fn close_ratio_survives_edits_without_changing_opening_scale() {
        let store = RuntimeHedgingStore::new();
        let mut config = record();
        config.state.hedging.strategy = FUTURES_RATIO_STRATEGY_ID.into();
        let hedging = config.state.hedging.clone();
        assert_eq!(
            store
                .closing_ratio(&hedging, Decimal::TWO, Decimal::ONE)
                .await,
            Some(Decimal::TWO)
        );
        // A discarded candidate must not affect the next real close.
        assert_eq!(
            store
                .closing_ratio(&hedging, Decimal::ONE, Decimal::ONE)
                .await,
            Some(Decimal::ONE)
        );
        let market = crate::StrategistMarketInput {
            max_quantity: None,
            last_price: Decimal::from(100),
            lot_size: Decimal::new(1, 2),
            min_quantity: Decimal::new(1, 2),
            min_notional: Decimal::new(1, 2),
        };
        let range = crate::RatioQuantityRange::refresh(
            None,
            Decimal::from(100),
            market,
            Decimal::new(1, 2),
            Decimal::from(1000),
        )
        .unwrap();
        let batch = crate::futures_ratio_close_batch(crate::FuturesRatioBatchInput {
            bbo: crate::PairNotionalBbo {
                long_price: Decimal::from(100),
                short_price: Decimal::from(100),
                long_size: Decimal::ONE,
                short_size: Decimal::ONE,
            },
            long_quantity: Decimal::from(5),
            short_quantity: Decimal::from(5),
            long_cost_price: Decimal::from(110),
            short_cost_price: Decimal::from(100),
            long_range: range,
            short_range: range,
            position_limit: Decimal::from(1000),
            reduce_notional: None,
            cold: false,
            value_ratio: Decimal::ONE,
            position_rate: store
                .closing_ratio(&hedging, Decimal::from(5), Decimal::from(5))
                .await,
        });
        assert_eq!(
            batch,
            Some((Decimal::ONE, Decimal::new(5, 1))),
            "discarded 4/2 signal must not turn a later 5/5 close into 2.5/1"
        );
        store.commit_closing_ratio(&hedging, Decimal::TWO).await;
        store.install(config.clone()).await;
        store.remove(&hedging.id).await;
        let shared = store.install(config).await;
        assert_eq!(shared.read().await.state.hedging.scale, Decimal::ONE);
        assert_eq!(
            store
                .closing_ratio(&hedging, Decimal::ONE, Decimal::ONE)
                .await,
            Some(Decimal::TWO)
        );
        store.clear_closing_ratio(&hedging.id).await;
        assert_eq!(
            store
                .closing_ratio(&hedging, Decimal::ONE, Decimal::ONE)
                .await,
            Some(Decimal::ONE)
        );
    }

    #[tokio::test]
    async fn persisted_fill_reduction_updates_the_existing_worker_record() {
        let store = RuntimeHedgingStore::new();
        let shared = store.install(record()).await;
        let mut reduced = shared.read().await.state.clone();
        reduced.hedging.quantity = Decimal::new(5, 1);
        reduced.hedging.status = HedgingStatus::ReduceOnly;
        reduced.written_notional = None;

        assert!(store.apply_persisted_state(reduced.clone()).await);
        assert_eq!(shared.read().await.state, reduced);
    }
}
